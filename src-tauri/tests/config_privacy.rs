#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::path::Path;

#[cfg(unix)]
use quoth::config::Config;

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
#[test]
fn save_to_enforces_owner_only_permissions() {
    let directory = tempfile::tempdir().unwrap();
    let config_dir = directory.path().join("private");
    fs::create_dir_all(&config_dir).unwrap();
    let path = config_dir.join("config");
    fs::write(&path, "old config").unwrap();

    let mut file_permissions = fs::metadata(&path).unwrap().permissions();
    file_permissions.set_mode(0o644);
    fs::set_permissions(&path, file_permissions).unwrap();
    let mut directory_permissions = fs::metadata(&config_dir).unwrap().permissions();
    directory_permissions.set_mode(0o755);
    fs::set_permissions(&config_dir, directory_permissions).unwrap();

    Config::default().save_to(&path).unwrap();
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(&config_dir), 0o700);

    let new_path = config_dir.join("new-config");
    Config::default().save_to(&new_path).unwrap();
    assert_eq!(mode(&new_path), 0o600);
}
