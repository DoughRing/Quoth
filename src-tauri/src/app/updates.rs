//! Checking for, offering, and installing new releases.
//!
//! Version rules, signature checks, and the swap itself are in
//! [`crate::updater`]; this module decides when to run them and what to say.

use super::{dialogs, read_aloud, settings, AppState};
use crate::config::Config;
use crate::updater::{self, Release, UpdateCandidate, UpdateCheck};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Manager, Wry};

const DEFAULT_UPDATE_URL: &str = "https://api.github.com/repos/DoughRing/Quoth/releases/latest";
const SKIPPED_VERSION_KEY: &str = "QUOTH_SKIPPED_UPDATE_VERSION";
const LAST_CHECK_KEY: &str = "QUOTH_LAST_UPDATE_CHECK";
const AUTOMATIC_KEY: &str = "QUOTH_AUTO_UPDATE_CHECK";
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const TITLE: &str = "Quoth Update";

pub(super) fn automatic_checks_enabled(config: &Config) -> bool {
    config.extra().get(AUTOMATIC_KEY).map(String::as_str) != Some("off")
}

pub(super) fn toggle_automatic_checks(config: &mut Config) {
    let value = if automatic_checks_enabled(config) {
        "off"
    } else {
        "on"
    };
    config.apply(AUTOMATIC_KEY, value);
}

/// The Swift app kept this choice in its preferences. Respect anyone who had
/// turned automatic checks off there.
pub(super) fn adopt_legacy_preference(app: &AppHandle<Wry>) {
    let config = app.state::<AppState>().config();
    if config.extra().contains_key(AUTOMATIC_KEY) {
        return;
    }
    let disabled = Command::new("/usr/bin/defaults")
        .args(["read", "com.quoth.app", "AutoUpdateCheck"])
        .output()
        .is_ok_and(|output| output.status.success() && output.stdout.trim_ascii() == b"0");
    if disabled {
        settings::change_or_alert(app, |config| config.apply(AUTOMATIC_KEY, "off"));
    }
}

pub(super) fn start_automatic_checks(app: &AppHandle<Wry>) {
    let app = app.clone();
    let spawned = std::thread::Builder::new()
        .name("quoth-update-scheduler".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_secs(4));
            loop {
                if automatic_check_due(&app) {
                    check(&app, false);
                }
                // Hourly, so a Mac that sleeps still checks about once a day.
                std::thread::sleep(Duration::from_secs(60 * 60));
            }
        });
    if let Err(error) = spawned {
        eprintln!("quoth: could not start automatic update checks: {error}");
    }
}

fn automatic_check_due(app: &AppHandle<Wry>) -> bool {
    let config = app.state::<AppState>().config();
    if !automatic_checks_enabled(&config) {
        return false;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let last = config
        .extra()
        .get(LAST_CHECK_KEY)
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    if now.saturating_sub(last) < CHECK_INTERVAL.as_secs() {
        return false;
    }
    if let Err(error) = settings::change(app, |config| {
        config.apply(LAST_CHECK_KEY, &now.to_string());
    }) {
        eprintln!("quoth: could not record the update check: {error}");
    }
    true
}

/// Look for an update in the background. Automatic checks stay silent unless
/// there is something to install.
pub(super) fn check(app: &AppHandle<Wry>, user_initiated: bool) {
    if app
        .state::<AppState>()
        .updating
        .swap(true, Ordering::AcqRel)
    {
        if user_initiated {
            dialogs::alert(TITLE, "An update check is already running.");
        }
        return;
    }
    let worker = app.clone();
    let spawned = std::thread::Builder::new()
        .name("quoth-update-check".into())
        .spawn(move || {
            run(&worker, user_initiated);
            finished(&worker);
        });
    if let Err(error) = spawned {
        finished(app);
        eprintln!("quoth: could not start the update check: {error}");
    }
}

fn finished(app: &AppHandle<Wry>) {
    app.state::<AppState>()
        .updating
        .store(false, Ordering::Release);
}

fn run(app: &AppHandle<Wry>, user_initiated: bool) {
    let current = current_version(app);
    let skipped = app
        .state::<AppState>()
        .config()
        .extra()
        .get(SKIPPED_VERSION_KEY)
        .cloned();
    let result = fetch_latest_release().and_then(|release| {
        updater::check_for_update(&current, &release, skipped.as_deref(), user_initiated)
            .map_err(|error| error.to_string())
    });
    match result {
        Ok(UpdateCheck::Available(candidate)) => offer(app, &candidate, &current),
        Ok(UpdateCheck::UpToDate) if user_initiated => {
            dialogs::alert(TITLE, format!("Quoth {current} is the latest version."));
        }
        Ok(UpdateCheck::UpToDate | UpdateCheck::Skipped(_)) => {}
        Err(error) if user_initiated => dialogs::alert(TITLE, error),
        Err(error) => eprintln!("quoth: automatic update check failed: {error}"),
    }
}

fn offer(app: &AppHandle<Wry>, candidate: &UpdateCandidate, current: &str) {
    const INSTALL: &str = "Install Update";
    const SKIP: &str = "Skip This Version";
    let mut message = format!("You have Quoth {current}.");
    let notes = candidate.release.body.as_deref().unwrap_or_default().trim();
    if !notes.is_empty() {
        message.push_str("\n\n");
        message.extend(notes.chars().take(700));
    }
    if let Some(url) = &candidate.release.html_url {
        message.push_str("\n\nRelease notes: ");
        message.push_str(url);
    }
    let title = format!("Quoth {} is available", candidate.version);
    match dialogs::ask(&title, &message, &["Later", SKIP, INSTALL]).as_deref() {
        Some(INSTALL) => {
            // The user asked for this, so a failure is always shown.
            if let Err(error) = install(app, candidate) {
                dialogs::alert(TITLE, error);
            }
        }
        Some(SKIP) => settings::change_or_alert(app, |config| {
            config.apply(SKIPPED_VERSION_KEY, &candidate.version);
        }),
        _ => {}
    }
}

fn fetch_latest_release() -> Result<Release, String> {
    let endpoint = std::env::var("QUOTH_UPDATE_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_UPDATE_URL.into());
    let response = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(concat!("Quoth/", env!("CARGO_PKG_VERSION")))
        .build()
        .and_then(|client| {
            client
                .get(endpoint)
                .header(reqwest::header::ACCEPT, "application/vnd.github+json")
                .send()
        })
        .map_err(|error| format!("Could not check for updates: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("The update server returned {}.", response.status()));
    }
    response
        .json()
        .map_err(|error| format!("Could not read the update information: {error}"))
}

fn install(app: &AppHandle<Wry>, candidate: &UpdateCandidate) -> Result<(), String> {
    let running_app = running_app_bundle()?;
    read_aloud::stop(app);
    let work_dir = updater::default_update_work_dir();
    let dmg = work_dir.join("quoth.dmg");
    updater::download_asset(&candidate.asset, &dmg)
        .map_err(|error| format!("Could not download the update: {error}"))?;
    // Releases must carry the running app's certificate. Ad-hoc local builds
    // have none, and use the legacy policy.
    let staged = updater::stage_dmg_update_with_signing(
        &dmg,
        &running_app,
        &work_dir,
        &candidate.version,
        &updater::SystemCodeSign,
        updater::signing_policy_for_running_app(&running_app),
    )
    .map_err(|error| format!("Could not verify the update: {error}"))?;
    staged
        .spawn_relaunch_helper(std::process::id())
        .map_err(|error| format!("Could not start the update: {error}"))?;
    app.exit(0);
    Ok(())
}

fn running_app_bundle() -> Result<PathBuf, String> {
    let executable = std::env::current_exe()
        .map_err(|error| format!("Could not locate the running application: {error}"))?;
    executable
        .ancestors()
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("app"))
        })
        .map(PathBuf::from)
        .ok_or_else(|| {
            format!(
                "Quoth isn’t running from an app bundle: {}",
                executable.display()
            )
        })
}

fn current_version(app: &AppHandle<Wry>) -> String {
    running_app_bundle()
        .ok()
        .and_then(|bundle| std::fs::read_to_string(bundle.join("Contents/Info.plist")).ok())
        .and_then(|plist| {
            ["CFBundleShortVersionString", "CFBundleVersion"]
                .iter()
                .find_map(|key| crate::deployment::plist_string(&plist, key))
        })
        .unwrap_or_else(|| app.package_info().version.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_checks_default_to_on_and_survive_a_save() {
        let mut config = Config::default();
        assert!(automatic_checks_enabled(&config));
        toggle_automatic_checks(&mut config);
        assert!(!automatic_checks_enabled(&config));

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config");
        config.save_to(&path).unwrap();
        let mut loaded = Config::load_from(&path).unwrap();
        assert!(!automatic_checks_enabled(&loaded));
        toggle_automatic_checks(&mut loaded);
        assert!(automatic_checks_enabled(&loaded));
    }
}
