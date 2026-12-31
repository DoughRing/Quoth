use std::env;
use std::fs;
use std::path::Path;

use quoth::deployment::{
    deploy_bundled_helpers_from, deploy_helpers, DeploymentReport, OPTIONAL_HELPERS,
    REQUIRED_HELPERS, VERSION_STAMP_FILE,
};
use tempfile::TempDir;

fn resources(root: &Path, include_audio: bool) {
    fs::create_dir_all(root).unwrap();
    for name in REQUIRED_HELPERS {
        fs::write(root.join(name), format!("resource: {name}")).unwrap();
    }
    if include_audio {
        for name in OPTIONAL_HELPERS {
            fs::write(root.join(name), format!("resource: {name}")).unwrap();
        }
    }
}

fn assert_executable(path: &Path) {
    assert!(path.is_file(), "missing deployed file: {}", path.display());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_ne!(
            fs::metadata(path).unwrap().permissions().mode() & 0o111,
            0,
            "not executable: {}",
            path.display()
        );
    }
}

fn deploy(resources: &Path, bin: &Path, data: &Path, version: &str) -> DeploymentReport {
    deploy_helpers(resources, bin, data, version).unwrap()
}

#[test]
fn deploys_required_and_optional_helpers_with_executable_permissions() {
    let temp = TempDir::new().unwrap();
    let resources_dir = temp.path().join("resources");
    let bin = temp.path().join("configured-bin");
    let data = temp.path().join("configured-data");
    resources(&resources_dir, true);

    let report = deploy(&resources_dir, &bin, &data, "1.2.3");

    assert_eq!(
        report.deployed.len(),
        REQUIRED_HELPERS.len() + OPTIONAL_HELPERS.len()
    );
    assert!(report.missing_required.is_empty());
    assert!(report.missing_optional.is_empty());
    assert!(report.stamped);
    assert!(data.is_dir());
    assert_eq!(
        fs::read_to_string(bin.join(VERSION_STAMP_FILE)).unwrap(),
        "1.2.3\n"
    );
    for name in REQUIRED_HELPERS.iter().chain(OPTIONAL_HELPERS.iter()) {
        let path = bin.join(name);
        assert_executable(&path);
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            format!("resource: {name}")
        );
    }
}

#[test]
fn same_version_preserves_installed_files_and_new_version_redeploys() {
    let temp = TempDir::new().unwrap();
    let resources_dir = temp.path().join("resources");
    let bin = temp.path().join("bin");
    let data = temp.path().join("data");
    resources(&resources_dir, false);

    deploy(&resources_dir, &bin, &data, "1.0.0");
    let speak = bin.join("speak.sh");
    fs::write(&speak, "local edit").unwrap();

    let current = deploy(&resources_dir, &bin, &data, "1.0.0");
    assert!(current.already_current);
    assert!(current.deployed.is_empty());
    assert_eq!(fs::read_to_string(&speak).unwrap(), "local edit");

    let updated = deploy(&resources_dir, &bin, &data, "1.1.0");
    assert!(!updated.already_current);
    assert_eq!(fs::read_to_string(&speak).unwrap(), "resource: speak.sh");
    assert_eq!(
        fs::read_to_string(bin.join(VERSION_STAMP_FILE)).unwrap(),
        "1.1.0\n"
    );
}

#[test]
fn missing_resources_are_reported_without_deleting_or_stamping_partial_deployment() {
    let temp = TempDir::new().unwrap();
    let resources_dir = temp.path().join("resources");
    let bin = temp.path().join("bin");
    let data = temp.path().join("data");
    fs::create_dir_all(&resources_dir).unwrap();
    fs::write(resources_dir.join("speak.sh"), "new speak").unwrap();
    fs::create_dir_all(&bin).unwrap();
    fs::write(bin.join("normalize.py"), "keep installed file").unwrap();
    // Simulate an older complete deployment whose stamp survived a partial
    // update.  The next complete attempt must not trust that old stamp.
    fs::write(bin.join(VERSION_STAMP_FILE), "2.0.0\n").unwrap();

    let partial = deploy(&resources_dir, &bin, &data, "2.0.0");

    assert!(!partial.stamped);
    assert!(partial
        .missing_required
        .contains(&"normalize.py".to_string()));
    assert!(partial
        .missing_optional
        .contains(&"quoth-audio".to_string()));
    assert_eq!(
        fs::read_to_string(bin.join("normalize.py")).unwrap(),
        "keep installed file"
    );
    assert!(!bin.join(VERSION_STAMP_FILE).exists());
    assert_executable(&bin.join("speak.sh"));

    // A later launch with a complete resource set retries the same version,
    // even when the old stamp and an executable destination already exist.
    resources(&resources_dir, false);
    fs::write(resources_dir.join("normalize.py"), "restored normalize").unwrap();
    let complete = deploy(&resources_dir, &bin, &data, "2.0.0");
    assert!(complete.stamped);
    assert!(complete.missing_required.is_empty());
    assert!(bin.join(VERSION_STAMP_FILE).is_file());
    assert_eq!(
        fs::read_to_string(bin.join("normalize.py")).unwrap(),
        "restored normalize"
    );
}

#[test]
fn configured_entry_point_honors_bin_and_data_overrides() {
    let temp = TempDir::new().unwrap();
    let resources_dir = temp.path().join("resources");
    let bin = temp.path().join("override-bin");
    let data = temp.path().join("override-data");
    resources(&resources_dir, false);

    let previous_bin = env::var_os("QUOTH_BIN_DIR");
    let previous_data = env::var_os("QUOTH_DATA_DIR");
    env::set_var("QUOTH_BIN_DIR", &bin);
    env::set_var("QUOTH_DATA_DIR", &data);
    let result = deploy_bundled_helpers_from(&resources_dir, "3.0.0");
    match previous_bin {
        Some(value) => env::set_var("QUOTH_BIN_DIR", value),
        None => env::remove_var("QUOTH_BIN_DIR"),
    }
    match previous_data {
        Some(value) => env::set_var("QUOTH_DATA_DIR", value),
        None => env::remove_var("QUOTH_DATA_DIR"),
    }

    let report = result.unwrap();
    assert_eq!(report.deployed.len(), REQUIRED_HELPERS.len());
    assert!(bin.join("speak.sh").is_file());
    assert!(data.is_dir());
    assert!(bin.join(VERSION_STAMP_FILE).is_file());
}
