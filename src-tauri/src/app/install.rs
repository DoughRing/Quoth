//! Installing the local speech environment from the menu.

use super::{dialogs, tray, AppState};
use crate::config::helper_path;
use std::process::Command;
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Manager, Wry};

pub(super) fn install_local_tts(app: &AppHandle<Wry>) {
    if app
        .state::<AppState>()
        .installing
        .swap(true, Ordering::AcqRel)
    {
        dialogs::alert(
            "Install Local TTS",
            "The installation is already running. Quoth will tell you when it is finished.",
        );
        return;
    }
    let worker = app.clone();
    let spawned = std::thread::Builder::new()
        .name("quoth-installer".into())
        .spawn(move || {
            run(&worker);
            finished(&worker);
        });
    if let Err(error) = spawned {
        finished(app);
        dialogs::alert("Install Local TTS", error.to_string());
    }
}

fn finished(app: &AppHandle<Wry>) {
    app.state::<AppState>()
        .installing
        .store(false, Ordering::Release);
}

fn run(app: &AppHandle<Wry>) {
    const INSTALL: &str = "Install";
    let answer = dialogs::ask(
        "Install Local TTS",
        "This installs mlx-audio (the Kokoro voice and dictation engines) and downloads the \
         Kokoro voice model, about 350 MB. Dictation models download on first use.\n\n\
         It can take several minutes. Quoth will tell you when it is finished.",
        &["Cancel", INSTALL],
    );
    if answer.as_deref() != Some(INSTALL) {
        return;
    }
    match run_installer() {
        Ok(()) => {
            tray::rebuild(app);
            dialogs::alert("Local TTS Installed", "Quoth is ready to read and dictate.");
        }
        Err(error) => dialogs::alert(
            "Installation Failed",
            format!(
                "Could not install local TTS. The first install needs an internet connection; \
                 check yours and try again.\n\n{error}"
            ),
        ),
    }
}

fn run_installer() -> Result<(), String> {
    let output = Command::new("/bin/bash")
        .arg(helper_path("install-local.sh"))
        .output()
        .map_err(|error| format!("Could not run the installer: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let errors = String::from_utf8_lossy(&output.stderr);
    let reason = errors.lines().rev().find(|line| !line.trim().is_empty());
    Err(reason.map_or_else(
        || format!("The installer stopped with {}.", output.status),
        |line| line.trim().to_owned(),
    ))
}
