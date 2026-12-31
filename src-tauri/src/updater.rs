//! Provider-neutral updater core for Quoth's macOS app bundles.
//!
//! The module deliberately keeps release transport and Tauri menu state outside
//! the update algorithm. An integration supplies release metadata (for example,
//! decoded from GitHub's latest-release response), chooses an asset, downloads
//! it, and calls [`stage_dmg_update`]. After the helper has been spawned, the
//! application should exit so the helper can replace the running bundle and
//! relaunch it.
//!
//! Release assets use the names produced by `release.sh`: `quoth.dmg` is the
//! stable alias and `quoth-v<version>.dmg` is the versioned asset. The versioned
//! asset is preferred when both are present; the stable alias is a fallback for
//! older releases.

use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use thiserror::Error;
use url::Url;

pub const STABLE_DMG_ASSET_NAME: &str = "quoth.dmg";
pub const APP_BUNDLE_NAME: &str = "Quoth.app";

/// The subset of a release asset needed by the updater.
///
/// Extra fields in a provider's JSON response are ignored by Serde.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub browser_download_url: String,
}

impl ReleaseAsset {
    pub fn new(name: impl Into<String>, browser_download_url: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            browser_download_url: browser_download_url.into(),
        }
    }
}

/// Provider-neutral release metadata used for update checks.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Release {
    pub tag_name: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
}

impl Release {
    pub fn new(tag_name: impl Into<String>, assets: Vec<ReleaseAsset>) -> Self {
        Self {
            tag_name: tag_name.into(),
            body: None,
            html_url: None,
            assets,
        }
    }
}

#[derive(Debug, Error)]
pub enum UpdaterError {
    #[error("release does not contain a stable or versioned DMG asset")]
    MissingDmgAsset,
    #[error("invalid DMG asset URL '{url}': {message}")]
    InvalidAssetUrl { url: String, message: String },
    #[error("self-update requires a running .app bundle: {0}")]
    NotAppBundle(PathBuf),
    #[error("the update image does not contain Quoth.app")]
    MissingAppBundle,
    #[error("code signing verification failed: {0}")]
    SignatureVerification(String),
    #[error("update signing identity does not match the running app: {0}")]
    SignatureMismatch(String),
    #[error("the running app has no stable designated requirement")]
    MissingDesignatedRequirement,
    #[error("could not execute {program}: {source}")]
    Command {
        program: String,
        #[source]
        source: io::Error,
    },
    #[error("{program} failed: {message}")]
    CommandFailed { program: String, message: String },
    #[error("update download failed: {0}")]
    Http(String),
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
}

/// Remove one optional leading `v`/`V`, as used by GitHub release tags.
pub fn normalize_version(version: &str) -> String {
    let version = version.trim();
    version
        .strip_prefix('v')
        .or_else(|| version.strip_prefix('V'))
        .unwrap_or(version)
        .to_string()
}

fn numeric_parts(version: &str) -> Vec<u64> {
    normalize_version(version)
        .split('.')
        .map(|part| {
            let digits: String = part
                .chars()
                .take_while(|character| character.is_ascii_digit())
                .collect();
            digits.parse().unwrap_or(0)
        })
        .collect()
}

/// Compare dotted numeric versions using the legacy updater's rules.
///
/// Numeric components are compared from left to right, with missing components
/// treated as zero. Non-numeric suffixes are ignored within a component. When
/// the numeric parts tie, a final release is newer than a local pre-release.
pub fn version_is_newer(remote: &str, local: &str) -> bool {
    let remote_parts = numeric_parts(remote);
    let local_parts = numeric_parts(local);
    let count = remote_parts.len().max(local_parts.len());
    for index in 0..count {
        let remote = remote_parts.get(index).copied().unwrap_or(0);
        let local = local_parts.get(index).copied().unwrap_or(0);
        if remote != local {
            return remote > local;
        }
    }
    local.contains('-') && !remote.contains('-')
}

/// Return the versioned DMG asset for a release, if present.
pub fn versioned_dmg_asset<'a>(release: &'a Release, version: &str) -> Option<&'a ReleaseAsset> {
    let name = format!("quoth-v{}.dmg", normalize_version(version));
    release.assets.iter().find(|asset| asset.name == name)
}

/// Return the stable, version-agnostic DMG alias, if present.
pub fn stable_dmg_asset(release: &Release) -> Option<&ReleaseAsset> {
    release
        .assets
        .iter()
        .find(|asset| asset.name == STABLE_DMG_ASSET_NAME)
}

/// Select a DMG asset, preferring the exact versioned asset and falling back to
/// the stable alias for compatibility with older release providers.
pub fn select_dmg_asset(release: &Release, version: &str) -> Result<ReleaseAsset, UpdaterError> {
    versioned_dmg_asset(release, version)
        .or_else(|| stable_dmg_asset(release))
        .cloned()
        .ok_or(UpdaterError::MissingDmgAsset)
}

/// A release and the exact asset that should be installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateCandidate {
    pub version: String,
    pub release: Release,
    pub asset: ReleaseAsset,
}

/// Result of applying version and skip policy to a release check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateCheck {
    UpToDate,
    Available(UpdateCandidate),
    /// A newer release exists, but an automatic check must not prompt for it.
    /// The candidate is retained so a menu can still offer an explicit install.
    Skipped(UpdateCandidate),
}

impl UpdateCheck {
    pub fn candidate(&self) -> Option<&UpdateCandidate> {
        match self {
            Self::UpToDate => None,
            Self::Available(candidate) | Self::Skipped(candidate) => Some(candidate),
        }
    }

    pub fn is_available(&self) -> bool {
        !matches!(self, Self::UpToDate)
    }
}

/// Apply version comparison and the legacy skip policy.
///
/// Skip versions are honored for automatic checks only. A manual check always
/// offers a newer release, even when that version was previously skipped.
pub fn check_for_update(
    current_version: &str,
    release: &Release,
    skipped_version: Option<&str>,
    user_initiated: bool,
) -> Result<UpdateCheck, UpdaterError> {
    if !version_is_newer(&release.tag_name, current_version) {
        return Ok(UpdateCheck::UpToDate);
    }
    let version = normalize_version(&release.tag_name);
    let asset = select_dmg_asset(release, &version)?;
    let candidate = UpdateCandidate {
        version: version.clone(),
        release: release.clone(),
        asset,
    };
    let skipped = skipped_version
        .map(normalize_version)
        .is_some_and(|skipped| skipped == version);
    if skipped && !user_initiated {
        Ok(UpdateCheck::Skipped(candidate))
    } else {
        Ok(UpdateCheck::Available(candidate))
    }
}

/// Download an asset to a caller-selected path.
///
/// The endpoint is supplied by the integration; no repository or provider URL
/// is hard-coded here.
pub fn download_asset(asset: &ReleaseAsset, destination: &Path) -> Result<(), UpdaterError> {
    let url =
        Url::parse(&asset.browser_download_url).map_err(|error| UpdaterError::InvalidAssetUrl {
            url: asset.browser_download_url.clone(),
            message: error.to_string(),
        })?;
    if url.scheme() != "https" && url.scheme() != "http" {
        return Err(UpdaterError::InvalidAssetUrl {
            url: asset.browser_download_url.clone(),
            message: "only HTTP(S) URLs are supported".into(),
        });
    }
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(120))
        .user_agent(concat!("Quoth/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| UpdaterError::Http(error.to_string()))?;
    let mut response = client
        .get(url)
        .send()
        .map_err(|error| UpdaterError::Http(error.to_string()))?;
    if !response.status().is_success() {
        return Err(UpdaterError::Http(format!(
            "server returned {}",
            response.status()
        )));
    }
    let mut file = fs::File::create(destination)?;
    io::copy(&mut response, &mut file)?;
    Ok(())
}

/// Output from a codesign invocation. Both output streams are retained because
/// macOS `codesign -d` commonly writes its report to stderr.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

impl ToolOutput {
    pub fn combined_output(&self) -> String {
        match (self.stdout.is_empty(), self.stderr.is_empty()) {
            (true, true) => String::new(),
            (false, true) => self.stdout.clone(),
            (true, false) => self.stderr.clone(),
            (false, false) => format!("{}\n{}", self.stdout, self.stderr),
        }
    }
}

/// Abstracts codesign so signature policy can be tested without a signed DMG.
pub trait CodeSign {
    fn run(&self, args: &[String]) -> Result<ToolOutput, UpdaterError>;
}

/// The real macOS codesign backend.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemCodeSign;

impl CodeSign for SystemCodeSign {
    fn run(&self, args: &[String]) -> Result<ToolOutput, UpdaterError> {
        run_tool("/usr/bin/codesign", args)
    }
}

/// Signing policy for an update.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SigningPolicy {
    /// Require the running app to have a designated requirement and require the
    /// candidate to satisfy it. This is the safe release default.
    #[default]
    RequireStableIdentity,
    /// Retain the legacy development behavior for ad-hoc-signed running apps.
    AllowAdHoc,
}

/// Signing facts read from a running or candidate app bundle.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SigningIdentity {
    pub designated_requirement: Option<String>,
    pub certificate_leaf_hash: Option<String>,
    pub authority: Option<String>,
    pub ad_hoc: bool,
}

fn path_arg(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn run_tool(program: &str, args: &[String]) -> Result<ToolOutput, UpdaterError> {
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|source| UpdaterError::Command {
            program: program.into(),
            source,
        })?;
    Ok(ToolOutput {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn command_failure(program: &str, output: &ToolOutput) -> UpdaterError {
    UpdaterError::CommandFailed {
        program: program.into(),
        message: output.combined_output().trim().to_string(),
    }
}

fn parse_designated_requirement(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        line.split_once("designated => ")
            .map(|(_, requirement)| requirement.trim().to_string())
            .filter(|requirement| !requirement.is_empty())
    })
}

pub(crate) fn parse_certificate_leaf_hash(requirement: &str) -> Option<String> {
    let leaf = requirement.find("certificate leaf")?;
    let tail = &requirement[leaf..];
    // codesign emits both `certificate leaf[h] <H"…">` and
    // `certificate leaf = H"…"` across macOS releases.
    let hash_start = tail.find("H\"")? + 2;
    let hash_end = tail[hash_start..].find('"')? + hash_start;
    Some(tail[hash_start..hash_end].to_string())
}

fn parse_authority(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        line.trim()
            .strip_prefix("Authority=")
            .map(str::trim)
            .filter(|authority| !authority.is_empty())
            .map(str::to_string)
    })
}

fn is_ad_hoc(output: &str) -> bool {
    output
        .lines()
        .any(|line| line.trim().starts_with("Signature=adhoc"))
}

/// Read signing identity information through an abstract codesign backend.
pub fn signing_identity_with<B: CodeSign + ?Sized>(
    backend: &B,
    app: &Path,
) -> Result<SigningIdentity, UpdaterError> {
    let app = path_arg(app);
    let requirement = backend.run(&["-d".into(), "-r-".into(), app.clone()])?;
    if !requirement.success {
        return Err(UpdaterError::SignatureVerification(
            requirement.combined_output().trim().to_string(),
        ));
    }
    let details = backend.run(&["-dvvv".into(), app])?;
    if !details.success {
        return Err(UpdaterError::SignatureVerification(
            details.combined_output().trim().to_string(),
        ));
    }
    let requirement_output = requirement.combined_output();
    let details_output = details.combined_output();
    let designated_requirement = parse_designated_requirement(&requirement_output);
    Ok(SigningIdentity {
        certificate_leaf_hash: designated_requirement
            .as_deref()
            .and_then(parse_certificate_leaf_hash),
        designated_requirement,
        authority: parse_authority(&details_output),
        ad_hoc: is_ad_hoc(&details_output),
    })
}

/// Verify a candidate against the running app's signing identity.
///
/// The candidate first gets a structural `--deep --strict` check. For stable
/// releases, the running app's designated requirement is then supplied to
/// `codesign --verify -R=...`; certificate leaf hashes and authorities are also
/// compared when reported, so a look-alike certificate name is not enough.
pub fn verify_update_signature_with<B: CodeSign + ?Sized>(
    backend: &B,
    running_app: &Path,
    candidate_app: &Path,
    policy: SigningPolicy,
) -> Result<(), UpdaterError> {
    let candidate = path_arg(candidate_app);
    let structural = backend.run(&[
        "--verify".into(),
        "--deep".into(),
        "--strict".into(),
        candidate.clone(),
    ])?;
    if !structural.success {
        return Err(UpdaterError::SignatureVerification(
            structural.combined_output().trim().to_string(),
        ));
    }

    let running = signing_identity_with(backend, running_app)?;
    if policy == SigningPolicy::AllowAdHoc
        && (running.ad_hoc || running.designated_requirement.is_none())
    {
        return Ok(());
    }
    if running.ad_hoc || running.designated_requirement.is_none() {
        return Err(UpdaterError::MissingDesignatedRequirement);
    }
    let requirement = running.designated_requirement.clone().unwrap();
    let candidate_identity = signing_identity_with(backend, candidate_app)?;
    if candidate_identity.ad_hoc {
        return Err(UpdaterError::SignatureMismatch(
            "the candidate is ad-hoc signed".into(),
        ));
    }
    if candidate_identity.designated_requirement.is_none() {
        return Err(UpdaterError::SignatureMismatch(
            "the candidate has no designated requirement".into(),
        ));
    }

    if let (Some(expected), Some(actual)) = (
        running.certificate_leaf_hash.as_deref(),
        candidate_identity.certificate_leaf_hash.as_deref(),
    ) {
        if expected != actual {
            return Err(UpdaterError::SignatureMismatch(format!(
                "certificate leaf {actual} does not match {expected}"
            )));
        }
    } else if running.certificate_leaf_hash.is_some() {
        return Err(UpdaterError::SignatureMismatch(
            "the candidate does not report the running certificate leaf".into(),
        ));
    }
    if let (Some(expected), Some(actual)) = (
        running.authority.as_deref(),
        candidate_identity.authority.as_deref(),
    ) {
        if expected != actual {
            return Err(UpdaterError::SignatureMismatch(format!(
                "signing authority {actual} does not match {expected}"
            )));
        }
    }

    let requirement_arg = format!("-R={requirement}");
    let verified = backend.run(&["--verify".into(), requirement_arg.clone(), candidate])?;
    if !verified.success {
        return Err(UpdaterError::SignatureMismatch(
            verified.combined_output().trim().to_string(),
        ));
    }
    Ok(())
}

/// Choose the update policy from the running bundle.  Ad-hoc development builds
/// retain the legacy update behavior; a normally signed build always requires
/// the same stable designated requirement.
pub fn signing_policy_with<B: CodeSign + ?Sized>(backend: &B, running_app: &Path) -> SigningPolicy {
    match signing_identity_with(backend, running_app) {
        Ok(identity) if identity.ad_hoc || identity.designated_requirement.is_none() => {
            SigningPolicy::AllowAdHoc
        }
        _ => SigningPolicy::RequireStableIdentity,
    }
}

pub fn signing_policy_for_running_app(running_app: &Path) -> SigningPolicy {
    signing_policy_with(&SystemCodeSign, running_app)
}

/// Verify with the real macOS codesign tool and the safe release policy.
pub fn verify_update_signature(
    running_app: &Path,
    candidate_app: &Path,
) -> Result<(), UpdaterError> {
    verify_update_signature_with(
        &SystemCodeSign,
        running_app,
        candidate_app,
        SigningPolicy::RequireStableIdentity,
    )
}

/// A verified app bundle copied out of its DMG and ready for replacement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedUpdate {
    pub version: String,
    pub staged_app: PathBuf,
    pub destination_app: PathBuf,
    pub dmg_path: PathBuf,
    pub work_dir: PathBuf,
    pub mount_path: PathBuf,
}

struct MountGuard {
    mount_path: PathBuf,
    attached: bool,
}

impl Drop for MountGuard {
    fn drop(&mut self) {
        if self.attached {
            let args = vec![
                "detach".into(),
                "-quiet".into(),
                "-force".into(),
                path_arg(&self.mount_path),
            ];
            let _ = run_tool("/usr/bin/hdiutil", &args);
        }
    }
}

fn is_app_bundle(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("app"))
}

/// Mount, verify, stage, and detach a DMG update using stable signing policy.
pub fn stage_dmg_update(
    dmg_path: &Path,
    running_app: &Path,
    work_dir: &Path,
    version: &str,
) -> Result<StagedUpdate, UpdaterError> {
    stage_dmg_update_with_signing(
        dmg_path,
        running_app,
        work_dir,
        version,
        &SystemCodeSign,
        SigningPolicy::RequireStableIdentity,
    )
}

/// Staging variant with an explicit signing backend/policy, useful for tests and
/// for development builds that intentionally use ad-hoc signing.
pub fn stage_dmg_update_with_signing<B: CodeSign + ?Sized>(
    dmg_path: &Path,
    running_app: &Path,
    work_dir: &Path,
    version: &str,
    backend: &B,
    policy: SigningPolicy,
) -> Result<StagedUpdate, UpdaterError> {
    if !is_app_bundle(running_app) {
        return Err(UpdaterError::NotAppBundle(running_app.to_path_buf()));
    }
    fs::create_dir_all(work_dir)?;
    let mount_path = work_dir.join("mnt");
    if mount_path.exists() {
        let detach = vec![
            "detach".into(),
            "-quiet".into(),
            "-force".into(),
            path_arg(&mount_path),
        ];
        let _ = run_tool("/usr/bin/hdiutil", &detach);
        fs::remove_dir_all(&mount_path)?;
    }
    fs::create_dir_all(&mount_path)?;
    let attach = vec![
        "attach".into(),
        "-nobrowse".into(),
        "-quiet".into(),
        "-mountpoint".into(),
        path_arg(&mount_path),
        path_arg(dmg_path),
    ];
    let attached = run_tool("/usr/bin/hdiutil", &attach)?;
    if !attached.success {
        return Err(command_failure("/usr/bin/hdiutil", &attached));
    }
    let mut mount_guard = MountGuard {
        mount_path: mount_path.clone(),
        attached: true,
    };
    let candidate = mount_path.join(APP_BUNDLE_NAME);
    if !candidate.is_dir() {
        return Err(UpdaterError::MissingAppBundle);
    }
    verify_update_signature_with(backend, running_app, &candidate, policy)?;

    // Copy out of the image before detaching it; the helper can then replace
    // the running bundle without keeping the DMG mounted.
    let staged_app = work_dir.join(APP_BUNDLE_NAME);
    if staged_app.exists() {
        fs::remove_dir_all(&staged_app)?;
    }
    let ditto = vec![path_arg(&candidate), path_arg(&staged_app)];
    let staged = run_tool("/usr/bin/ditto", &ditto)?;
    if !staged.success {
        return Err(command_failure("/usr/bin/ditto", &staged));
    }
    let quarantine = vec![
        "-dr".into(),
        "com.apple.quarantine".into(),
        path_arg(&staged_app),
    ];
    let _ = run_tool("/usr/bin/xattr", &quarantine);

    let detach = vec![
        "detach".into(),
        "-quiet".into(),
        "-force".into(),
        path_arg(&mount_path),
    ];
    let detached = run_tool("/usr/bin/hdiutil", &detach)?;
    if !detached.success {
        return Err(command_failure("/usr/bin/hdiutil", &detached));
    }
    mount_guard.attached = false;
    Ok(StagedUpdate {
        version: normalize_version(version),
        staged_app,
        destination_app: running_app.to_path_buf(),
        dmg_path: dmg_path.to_path_buf(),
        work_dir: work_dir.to_path_buf(),
        mount_path,
    })
}

fn shell_quote(path: &Path) -> String {
    let value = path.to_string_lossy();
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn applescript_quote(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

impl StagedUpdate {
    /// Build the detached helper script. The helper waits for `pid`, copies the
    /// staged bundle to a sibling path, swaps it into place with rollback, and
    /// relaunches either the new or the preserved old app.
    pub fn relaunch_script(&self, pid: u32) -> String {
        let destination = shell_quote(&self.destination_app);
        let staged = shell_quote(&self.staged_app);
        let dmg = shell_quote(&self.dmg_path);
        let mount = shell_quote(&self.mount_path);
        let parent = self
            .destination_app
            .parent()
            .unwrap_or_else(|| Path::new("."));
        let parent = shell_quote(parent);
        let backup = format!("{}.quoth-backup-$$", shell_quote(&self.destination_app));
        let replacement = format!("{}.quoth-new-$$", shell_quote(&self.destination_app));
        // Keep the operation on one line so it can also be embedded in an
        // AppleScript `do shell script` string for protected /Applications.
        let operation = format!(
            "(rm -rf {backup} {replacement}; _quoth_swap=1; if /usr/bin/ditto {staged} {replacement}; then if mv {destination} {backup}; then if mv {replacement} {destination}; then rm -rf {backup} || true; _quoth_swap=0; else mv {backup} {destination} || true; fi; fi; fi; rm -rf {replacement}; exit $_quoth_swap)"
        );
        let admin_script = format!(
            "do shell script \"{}\" with administrator privileges",
            applescript_quote(&operation)
        );
        // Quote the complete AppleScript for the outer shell.  In particular,
        // the operation's single-quoted paths must not terminate this string.
        let admin_operation = format!(
            "/usr/bin/osascript -e '{}' >/dev/null 2>&1",
            admin_script.replace('\'', "'\\''")
        );
        let script = self.work_dir.join("swap.sh");
        format!(
            "#!/bin/bash\nfor _ in $(seq 1 200); do\n  kill -0 {pid} 2>/dev/null || break\n  sleep 0.1\ndone\nif [ -w {parent} ]; then\n  {operation}\n  _swap_status=$?\nelse\n  {admin_operation}\n  _swap_status=$?\nfi\nif [ \"$_swap_status\" -eq 0 ]; then\n  /usr/bin/xattr -dr com.apple.quarantine {destination} 2>/dev/null || true\n  /usr/bin/open {destination} >/dev/null 2>&1 || true\n  rm -rf {staged} {dmg} {mount}\nelse\n  /usr/bin/open {destination} >/dev/null 2>&1 || true\nfi\nrm -f {}\n",
            shell_quote(&script)
        )
    }

    /// Spawn the swap/relaunch helper. The caller must exit the running app
    /// after this returns successfully; dropping the returned `Child` does not
    /// terminate the helper.
    pub fn spawn_relaunch_helper(&self, pid: u32) -> Result<Child, UpdaterError> {
        let script = self.work_dir.join("swap.sh");
        fs::write(&script, self.relaunch_script(pid))?;
        Command::new("/bin/bash")
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|source| UpdaterError::Command {
                program: "/bin/bash".into(),
                source,
            })
    }
}

/// Default update workspace, using the same neutral data-directory override as
/// the rest of the app. No developer-specific absolute path is embedded here.
pub fn default_update_work_dir() -> PathBuf {
    if let Some(data_dir) = env::var_os("QUOTH_DATA_DIR") {
        return PathBuf::from(data_dir).join(".update");
    }
    let home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".local/share/quoth/.update")
}
