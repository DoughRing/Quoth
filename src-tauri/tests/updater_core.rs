//! Focused tests for the provider-neutral updater core.

use quoth::updater::{
    self, check_for_update, parse_certificate_leaf_hash, select_dmg_asset, signing_policy_with,
    verify_update_signature_with, CodeSign, Release, ReleaseAsset, SigningPolicy, StagedUpdate,
    ToolOutput, UpdateCheck, UpdaterError,
};
use std::path::{Path, PathBuf};

fn asset(name: &str) -> ReleaseAsset {
    ReleaseAsset::new(name, format!("https://example.invalid/{name}"))
}

#[test]
fn asset_selection_prefers_versioned_and_falls_back_to_stable() {
    let release = Release::new(
        "v1.2.0",
        vec![asset("quoth.dmg"), asset("quoth-v1.2.0.dmg")],
    );
    assert_eq!(
        select_dmg_asset(&release, "1.2.0").unwrap().name,
        "quoth-v1.2.0.dmg"
    );

    let stable_only = Release::new("v1.2.0", vec![asset("quoth.dmg")]);
    assert_eq!(
        select_dmg_asset(&stable_only, "v1.2.0").unwrap().name,
        "quoth.dmg"
    );
}

#[test]
fn version_and_skip_policy_distinguish_automatic_and_manual_checks() {
    let release = Release::new("v1.10.0", vec![asset("quoth.dmg")]);
    assert!(updater::version_is_newer("v1.10.0", "1.9.9"));
    assert!(!updater::version_is_newer("1.2.0", "1.10.0"));
    assert!(updater::version_is_newer("1.2.0", "1.2.0-dev3"));

    let automatic = check_for_update("1.9.9", &release, Some("v1.10.0"), false).unwrap();
    assert!(matches!(
        automatic,
        UpdateCheck::Skipped(candidate) if candidate.version == "1.10.0"
    ));
    let manual = check_for_update("1.9.9", &release, Some("1.10.0"), true).unwrap();
    assert!(matches!(manual, UpdateCheck::Available(_)));
    assert!(matches!(
        check_for_update("1.10.0", &release, None, false).unwrap(),
        UpdateCheck::UpToDate
    ));
}

const RUNNING_REQUIREMENT: &str =
    "identifier \"com.quoth.app\" and certificate leaf[h] <H\"running-leaf\">";

struct FakeCodesign {
    candidate_leaf: &'static str,
}

impl FakeCodesign {
    fn new(candidate_leaf: &'static str) -> Self {
        Self { candidate_leaf }
    }
}

fn fake_output(success: bool, stderr: String) -> ToolOutput {
    ToolOutput {
        success,
        stdout: String::new(),
        stderr,
    }
}

impl CodeSign for FakeCodesign {
    fn run(&self, args: &[String]) -> Result<ToolOutput, UpdaterError> {
        let is_candidate = args
            .last()
            .is_some_and(|argument| argument.contains("candidate"));
        if args.iter().any(|argument| argument == "-r-") {
            let leaf = if is_candidate {
                self.candidate_leaf
            } else {
                "running-leaf"
            };
            return Ok(fake_output(
                true,
                format!("designated => identifier \"com.quoth.app\" and certificate leaf[h] <H\"{leaf}\">\n"),
            ));
        }
        if args.iter().any(|argument| argument == "-dvvv") {
            return Ok(fake_output(
                true,
                "Signature=size=1\nAuthority=Quoth Code Signing\n".into(),
            ));
        }
        if args.iter().any(|argument| argument == "--verify") {
            // Structural verification succeeds; the designated-requirement
            // check models codesign rejecting a different certificate.
            let structural = args.iter().any(|argument| argument == "--deep");
            let satisfies_requirement = args
                .iter()
                .any(|argument| argument == &format!("-R={RUNNING_REQUIREMENT}"));
            return Ok(fake_output(
                structural || !is_candidate || satisfies_requirement,
                String::new(),
            ));
        }
        Ok(fake_output(false, "unexpected codesign arguments".into()))
    }
}

struct AdHocCodesign;

impl CodeSign for AdHocCodesign {
    fn run(&self, args: &[String]) -> Result<ToolOutput, UpdaterError> {
        if args.iter().any(|argument| argument == "-dvvv") {
            return Ok(fake_output(true, "Signature=adhoc\n".into()));
        }
        Ok(fake_output(
            true,
            "designated => identifier \"com.quoth.app\"\n".into(),
        ))
    }
}

#[test]
fn ad_hoc_running_app_uses_the_legacy_policy() {
    assert_eq!(
        signing_policy_with(&AdHocCodesign, Path::new("running/Quoth.app")),
        SigningPolicy::AllowAdHoc
    );
    assert_eq!(
        signing_policy_with(
            &FakeCodesign::new("running-leaf"),
            Path::new("running/Quoth.app")
        ),
        SigningPolicy::RequireStableIdentity
    );
}

#[test]
fn certificate_leaf_parser_accepts_both_codesign_formats() {
    assert_eq!(
        parse_certificate_leaf_hash("certificate leaf = H\"real-leaf\"").as_deref(),
        Some("real-leaf")
    );
    assert_eq!(
        parse_certificate_leaf_hash("certificate leaf[h] <H\"bracketed-leaf\">").as_deref(),
        Some("bracketed-leaf")
    );
}

#[test]
fn same_certificate_is_accepted() {
    let backend = FakeCodesign::new("running-leaf");
    verify_update_signature_with(
        &backend,
        Path::new("running/Quoth.app"),
        Path::new("candidate/Quoth.app"),
        SigningPolicy::RequireStableIdentity,
    )
    .unwrap();
}

#[test]
fn differently_signed_candidate_is_rejected() {
    let backend = FakeCodesign::new("different-leaf");
    let error = verify_update_signature_with(
        &backend,
        Path::new("running/Quoth.app"),
        Path::new("candidate/Quoth.app"),
        SigningPolicy::RequireStableIdentity,
    )
    .unwrap_err();
    assert!(matches!(error, UpdaterError::SignatureMismatch(_)));
}

#[test]
fn relaunch_script_waits_for_the_running_app_and_swaps_the_staged_bundle() {
    let update = StagedUpdate {
        version: "1.2.0".into(),
        staged_app: PathBuf::from("work/Quoth.app"),
        destination_app: PathBuf::from("Applications/Quoth.app"),
        dmg_path: PathBuf::from("work/quoth.dmg"),
        work_dir: PathBuf::from("work"),
        mount_path: PathBuf::from("work/mnt"),
    };
    let script = update.relaunch_script(42);
    assert!(script.contains("kill -0 42"));
    assert!(script.contains("/usr/bin/ditto"));
    assert!(script.contains(".quoth-backup-$$"));
    assert!(script.contains("/usr/bin/open"));
}

#[test]
fn relaunch_script_handles_spaces_apostrophes_and_swap_status() {
    let temp = tempfile::tempdir().unwrap();
    let update = StagedUpdate {
        version: "1.2.0".into(),
        staged_app: temp.path().join("Quoth's Staged.app"),
        destination_app: PathBuf::from("/Applications/Quoth's App.app"),
        dmg_path: temp.path().join("quoth update.dmg"),
        work_dir: temp.path().to_path_buf(),
        mount_path: temp.path().join("mnt"),
    };
    let script = update.relaunch_script(42);
    assert!(script.contains("_swap_status=$?"));
    let path = temp.path().join("swap.sh");
    std::fs::write(&path, script).unwrap();
    let status = std::process::Command::new("/bin/bash")
        .arg("-n")
        .arg(path)
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn a_source_build_is_never_older_than_the_latest_release() {
    // Otherwise a fresh build would offer to replace itself with that release.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let changelog = std::fs::read_to_string(root.join("../CHANGELOG.md")).unwrap();
    let released = changelog
        .lines()
        .find_map(|line| line.strip_prefix("## v"))
        .expect("a released version in CHANGELOG.md");
    let config = std::fs::read_to_string(root.join("tauri.conf.json")).unwrap();
    let config: serde_json::Value = serde_json::from_str(&config).unwrap();
    let built = config["version"].as_str().unwrap();
    assert_eq!(built, env!("CARGO_PKG_VERSION"));
    assert!(
        !updater::version_is_newer(released, built),
        "{released} is newer than {built}"
    );
}
