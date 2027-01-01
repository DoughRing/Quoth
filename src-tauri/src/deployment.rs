//! Deployment of the helper files bundled in the application resources.
//!
//! The DMG packaging step places helpers in `Contents/Resources`, but the Rust
//! application reads them through [`crate::config::helper_path`]. This module
//! copies them to that location on startup and uses a version stamp to avoid
//! replacing the files on every launch. The path-based entry points are kept
//! separate from Tauri so deployments can be tested with temporary directories.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use tauri::{AppHandle, Manager, Wry};

use crate::config::{bin_dir, data_dir};

/// Helpers required by the Rust application and its legacy shell integrations.
pub const REQUIRED_HELPERS: &[&str] = &[
    "speak.sh",
    "normalize.py",
    "tts_server.py",
    "stt_server.py",
    "stt_clean.py",
    "install-local.sh",
];

/// Native helpers are optional; the shell and clipboard fallbacks remain usable
/// when a development bundle does not contain a compiled helper.
pub const OPTIONAL_HELPERS: &[&str] = &["quoth-audio", "quoth-pasteboard"];

/// The stamp name is shared with the legacy Swift deployer and uninstaller.
pub const VERSION_STAMP_FILE: &str = ".bundle-version";

/// A summary of one deployment attempt.
///
/// Missing required resources do not make the attempt fail. They are reported
/// and prevent the version stamp from being written, so a later launch retries
/// the deployment instead of permanently skipping a partially populated bundle.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeploymentReport {
    pub version: String,
    pub deployed: Vec<String>,
    pub missing_required: Vec<String>,
    pub missing_optional: Vec<String>,
    pub already_current: bool,
    pub stamped: bool,
}

/// Deploy resources from the running Tauri application.
///
/// The destination directories come from `config::bin_dir()` and
/// `config::data_dir()`, so `QUOTH_BIN_DIR` and `QUOTH_DATA_DIR` continue to
/// work for portable installations and isolated runs. The caller should log an
/// error rather than aborting application startup when deployment fails.
pub fn deploy_bundled_helpers(app: &AppHandle<Wry>) -> Result<DeploymentReport, String> {
    let resources_dir = app
        .path()
        .resource_dir()
        .map_err(|error| format!("could not locate bundled resources: {error}"))?;
    let version =
        bundle_version(&resources_dir).unwrap_or_else(|| app.package_info().version.to_string());
    deploy_bundled_helpers_from(&resources_dir, &version)
        .map_err(|error| format!("could not deploy bundled helpers: {error}"))
}

/// Deploy bundled resources using the application's configured directories.
pub fn deploy_bundled_helpers_from(
    resources_dir: &Path,
    version: &str,
) -> io::Result<DeploymentReport> {
    deploy_helpers(resources_dir, &bin_dir(), &data_dir(), version)
}

/// Deploy helpers between explicit directories.
///
/// `data_dir` is created as the runtime root used by the installed helpers and
/// their daemons. Helper files themselves are written to `bin_dir`, matching
/// `helper_path()` in `config.rs`. Missing source files are left alone: in
/// particular, an optional audio helper is not an error, and an existing
/// installed file is not deleted when its resource is absent.
pub fn deploy_helpers(
    resources_dir: &Path,
    bin_dir: &Path,
    data_dir: &Path,
    version: &str,
) -> io::Result<DeploymentReport> {
    // Create both directories even when a development bundle has no resources.
    // This keeps the configured runtime layout consistent without touching any
    // existing helper contents.
    fs::create_dir_all(bin_dir)?;
    fs::create_dir_all(data_dir)?;

    let mut report = DeploymentReport {
        version: version.to_owned(),
        ..DeploymentReport::default()
    };
    let mut sources = Vec::with_capacity(REQUIRED_HELPERS.len() + OPTIONAL_HELPERS.len());

    for name in REQUIRED_HELPERS
        .iter()
        .copied()
        .chain(OPTIONAL_HELPERS.iter().copied())
    {
        let present = source_is_file(&resources_dir.join(name))?;
        if !present {
            if REQUIRED_HELPERS.contains(&name) {
                report.missing_required.push(name.to_owned());
            } else {
                report.missing_optional.push(name.to_owned());
            }
        }
        sources.push((name, present));
    }

    let stamp_path = bin_dir.join(VERSION_STAMP_FILE);
    let stamped_version = fs::read_to_string(&stamp_path)
        .ok()
        .map(|contents| contents.trim().to_owned());
    let destinations_current = sources
        .iter()
        .all(|(name, present)| !present || is_executable_file(&bin_dir.join(name)))
        && REQUIRED_HELPERS
            .iter()
            .all(|name| is_executable_file(&bin_dir.join(name)));

    if stamped_version.as_deref() == Some(version)
        && report.missing_required.is_empty()
        && destinations_current
    {
        report.already_current = true;
        return Ok(report);
    }

    // Invalidate the old stamp before copying anything.  A previous partial
    // deployment may have left an old stamp and executable files behind; if
    // this attempt fails, the next launch must retry instead of trusting that
    // stamp and skipping the restored resource.
    match fs::remove_file(&stamp_path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    for (name, present) in sources {
        if !present {
            continue;
        }
        let source = resources_dir.join(name);
        let destination = bin_dir.join(name);
        copy_helper(&source, &destination).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("could not deploy helper {name}: {error}"),
            )
        })?;
        report.deployed.push(name.to_owned());
    }

    // Do not stamp a partial deployment. Besides avoiding a false "current"
    // state, this makes the next launch retry when a resource was temporarily
    // unavailable.
    if report.missing_required.is_empty() {
        write_version_stamp(&stamp_path, version).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("could not write deployment version stamp: {error}"),
            )
        })?;
        report.stamped = true;
    }

    Ok(report)
}

fn bundle_version(resources_dir: &Path) -> Option<String> {
    // build-dmg.sh patches CFBundleVersion after Tauri has built the app. Read
    // that value rather than stamping every release with tauri.conf.json's
    // compile-time version. The package version remains a useful fallback for
    // development bundles and other platforms without an Info.plist.
    let info_plist = resources_dir.parent()?.join("Info.plist");
    let contents = fs::read_to_string(info_plist).ok()?;
    plist_string(&contents, "CFBundleVersion")
}

/// Read one string value from an XML property list.
pub(crate) fn plist_string(contents: &str, key: &str) -> Option<String> {
    let (_, after_key) = contents.split_once(&format!("<key>{key}</key>"))?;
    let (_, after_tag) = after_key.split_once("<string>")?;
    let (value, _) = after_tag.split_once("</string>")?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn source_is_file(path: &Path) -> io::Result<bool> {
    match fs::metadata(path) {
        Ok(metadata) => Ok(metadata.is_file()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn copy_helper(source: &Path, destination: &Path) -> io::Result<()> {
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    let name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("helper");
    let temporary = temporary_path(parent, name);
    let result = (|| {
        fs::copy(source, &temporary)?;
        set_executable(&temporary)?;
        fs::rename(&temporary, destination)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn write_version_stamp(path: &Path, version: &str) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let temporary = temporary_path(parent, "version-stamp");
    let result = (|| {
        fs::write(&temporary, format!("{version}\n"))?;
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

static TEMPORARY_COUNTER: AtomicU64 = AtomicU64::new(0);

fn temporary_path(directory: &Path, name: &str) -> PathBuf {
    let counter = TEMPORARY_COUNTER.fetch_add(1, Ordering::Relaxed);
    directory.join(format!(".{name}.{}.{counter}.tmp", std::process::id()))
}

#[cfg(unix)]
fn set_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions)
}

#[cfg(not(unix))]
fn set_executable(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_version_patched_into_the_app_bundle() {
        let temp = tempfile::tempdir().unwrap();
        let contents = temp.path().join("Contents");
        let resources = contents.join("Resources");
        fs::create_dir_all(&resources).unwrap();
        fs::write(
            contents.join("Info.plist"),
            "<plist><dict><key>CFBundleVersion</key>\n<string>2.4.0</string></dict></plist>",
        )
        .unwrap();

        assert_eq!(bundle_version(&resources).as_deref(), Some("2.4.0"));
    }
}
