//! Saved settings, and the panel's Settings and Hotkeys editors.

use super::{dialogs, lock, panel, tray, AppState};
use crate::config::Config;
use crate::hotkeys::{Hotkey, HotkeyConfig};
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Emitter, Manager, State, Wry};

/// The configuration exposed by the dictation panel. The camelCase names are
/// part of the frontend contract.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Settings {
    model: String,
    language: String,
    clean_fillers: bool,
    hotkey: String,
}

/// The three global shortcuts edited by **Hotkeys…**.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct HotkeySettings {
    speak: String,
    pause: String,
    dictate: String,
}

impl HotkeySettings {
    fn from_config(config: &Config) -> Self {
        Self {
            speak: config.hotkeys.speak.to_config_string(),
            pause: config.hotkeys.pause.to_config_string(),
            dictate: config.hotkeys.dictate.to_config_string(),
        }
    }

    fn parse(&self) -> Result<HotkeyConfig, String> {
        let parse = |name: &str, value: &str| {
            Hotkey::parse(value).map_err(|error| format!("invalid {name} hotkey: {error}"))
        };
        let hotkeys = HotkeyConfig {
            speak: parse("read-aloud", &self.speak)?,
            pause: parse("pause", &self.pause)?,
            dictate: parse("dictation", &self.dictate)?,
        };
        hotkeys.validate()?;
        Ok(hotkeys)
    }
}

/// Use edits made to the config file while Quoth is running.
pub(super) fn reload(app: &AppHandle<Wry>) {
    let changed = {
        let state = app.state::<AppState>();
        // Locked before reading, so this cannot undo a change being saved.
        let mut config = lock(&state.config);
        let latest = Config::load();
        let changed = *config != latest;
        *config = latest;
        changed
    };
    if changed {
        tray::update_checks(app);
    }
}

/// Change and save one setting. The change is applied to the file rather than
/// to the settings in memory, so it cannot undo edits made by hand or make an
/// environment override permanent.
pub(super) fn change(app: &AppHandle<Wry>, change: impl FnOnce(&mut Config)) -> Result<(), String> {
    {
        // Held throughout, so two changes cannot overwrite each other.
        let state = app.state::<AppState>();
        let mut config = lock(&state.config);
        let mut saved = Config::load_saved().map_err(|error| error.to_string())?;
        change(&mut saved);
        saved.save().map_err(|error| error.to_string())?;
        *config = Config::load();
    }
    tray::update_checks(app);
    Ok(())
}

/// Like [`change`], for menu actions that have nowhere to return an error.
pub(super) fn change_or_alert(app: &AppHandle<Wry>, apply: impl FnOnce(&mut Config)) {
    if let Err(error) = change(app, apply) {
        dialogs::alert("Quoth couldn’t save that setting", error);
    }
}

#[tauri::command]
pub(super) fn get_settings(app: AppHandle) -> Settings {
    reload(&app);
    let config = app.state::<AppState>().config();
    Settings {
        hotkey: config.hotkeys.dictate.to_config_string(),
        model: config.stt_model,
        language: config.stt_language,
        clean_fillers: config.stt_cleanup,
    }
}

#[tauri::command]
pub(super) fn save_settings(settings: Settings, app: AppHandle) -> Result<(), String> {
    if settings.model.trim().is_empty() {
        return Err("transcription model cannot be empty".into());
    }
    if settings.language.trim().is_empty() {
        return Err("dictation language cannot be empty".into());
    }
    let hotkey = Hotkey::parse(&settings.hotkey)
        .map_err(|error| format!("invalid dictation hotkey: {error}"))?;
    change(&app, |config| {
        config.stt_model = settings.model;
        config.stt_language = settings.language;
        config.stt_cleanup = settings.clean_fillers;
        config.hotkeys.dictate = hotkey;
    })
}

pub(super) fn open_hotkeys(app: &AppHandle<Wry>) {
    if let Err(error) = panel::show(app) {
        dialogs::alert("Quoth couldn’t open the hotkey settings", error);
        return;
    }
    reload(app);
    let state = app.state::<AppState>();
    let hotkeys = HotkeySettings::from_config(&state.config());
    // A panel that is still loading has no event listeners yet, so also keep a
    // copy for it to collect once it is ready.
    *lock(&state.pending_hotkeys) = Some(hotkeys.clone());
    let _ = app.emit("hotkeys_requested", hotkeys);
}

/// Return a pending **Hotkeys…** request once.
#[tauri::command]
pub(super) fn take_hotkeys_request(state: State<'_, AppState>) -> Option<HotkeySettings> {
    lock(&state.pending_hotkeys).take()
}

#[tauri::command]
pub(super) fn save_hotkeys(settings: HotkeySettings, app: AppHandle) -> Result<(), String> {
    let hotkeys = settings.parse()?;
    change(&app, |config| config.hotkeys = hotkeys)?;
    lock(&app.state::<AppState>().pending_hotkeys).take();
    Ok(())
}

/// Let shortcuts be typed into the editor instead of triggering their action.
#[tauri::command]
pub(super) fn set_hotkeys_editing(editing: bool, state: State<'_, AppState>) {
    state.hotkeys_editing.store(editing, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_editor_validates_and_preserves_all_three_shortcuts() {
        let settings = HotkeySettings {
            speak: "control+option+s".into(),
            pause: "option+space".into(),
            dictate: "control+option+d".into(),
        };
        let parsed = settings.parse().unwrap();
        assert_eq!(parsed.speak.key_code, 1);
        assert_eq!(parsed.pause.key_code, 49);
        assert_eq!(parsed.dictate.key_code, 2);

        let duplicate = HotkeySettings {
            pause: "control+option+s".into(),
            ..settings
        };
        assert!(duplicate.parse().is_err());
    }
}
