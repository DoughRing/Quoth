//! Backend-independent updater and public-release contract scaffold.

fn numeric_parts(version: &str) -> Vec<u64> {
    let version = version
        .strip_prefix('v')
        .or_else(|| version.strip_prefix('V'))
        .unwrap_or(version);
    version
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

fn version_is_newer(remote: &str, local: &str) -> bool {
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

fn release_assets(version: &str) -> (String, String) {
    let version = version.strip_prefix('v').unwrap_or(version);
    (format!("quoth-v{version}.dmg"), "quoth.dmg".to_string())
}

#[test]
fn dotted_versions_compare_numerically() {
    assert!(version_is_newer("v1.10.0", "1.9.9"));
    assert!(!version_is_newer("1.2.0", "1.10.0"));
    assert!(!version_is_newer("1.2.0", "1.2.0"));
}

#[test]
fn final_release_beats_same_numbered_prerelease() {
    assert!(version_is_newer("1.2.0", "1.2.0-dev3"));
    assert!(!version_is_newer("1.2.0-dev3", "1.2.0"));
}

#[test]
fn release_has_versioned_and_stable_dmg_assets() {
    assert_eq!(
        release_assets("v1.2.0"),
        ("quoth-v1.2.0.dmg".to_string(), "quoth.dmg".to_string())
    );
}
