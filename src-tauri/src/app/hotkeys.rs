//! Turning global key events into actions.

use super::{dialogs, dictation, lock, panel, Action, AppState};
use crate::hotkey_tap::HotkeyEvent;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, Wry};

/// Decode one event-tap event into at most one action. The return value tells
/// CoreGraphics whether to consume the original key event.
///
/// This runs inside the system-wide event tap, so it must stay quick: every
/// keystroke on the Mac waits for it.
pub(crate) fn handle_hotkey_event(app: &AppHandle<Wry>, event: HotkeyEvent) -> bool {
    let state = app.state::<AppState>();
    let hotkeys = lock(&state.config).hotkeys.clone();

    if !event.key_down {
        // Match the physical key, not the current modifiers: releasing Option
        // or Shift first must still stop the recording.
        let released = {
            let mut dictation = lock(&state.dictation);
            let released = dictation.held_key == Some(event.key_code);
            if released {
                dictation.held_key = None;
            }
            released
        };
        if released {
            state.queue(Action::DictateUp);
        }
        return released;
    }

    if state.hotkeys_editing.load(Ordering::Acquire) {
        return false;
    }
    let action = if hotkeys.dictate.matches(event.key_code, event.modifiers) {
        lock(&state.dictation).held_key = Some(event.key_code);
        Action::DictateDown
    } else if hotkeys.speak.matches(event.key_code, event.modifiers) {
        Action::ToggleReading
    } else if hotkeys.pause.matches(event.key_code, event.modifiers)
        // ⌥Space must keep typing a non-breaking space when nothing is playing.
        && lock(&state.reading).is_active()
    {
        Action::TogglePause
    } else {
        return false;
    };
    if !event.autorepeat {
        state.queue(action);
    }
    true
}

pub(super) fn dictation_down(app: &AppHandle<Wry>) {
    if let Err(error) = panel::show(app) {
        dialogs::alert("Quoth couldn’t open the dictation panel", error);
        return;
    }
    let Some(request) = lock(&app.state::<AppState>().dictation).request_hotkey_start() else {
        return;
    };
    // The panel answers with its current text, so edits made a moment ago are
    // not lost. The request number makes late answers from earlier holds
    // harmless.
    let _ = app.emit(
        "dictation_hotkey_requested",
        serde_json::json!({ "request": request }),
    );
    // A panel that is still loading, or failed to load, must not stop the
    // hotkey from working. This does nothing once the panel has answered.
    let app = app.clone();
    let fallback = std::thread::Builder::new()
        .name("quoth-hotkey-fallback".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_millis(750));
            if let Err(error) = dictation::start_from_hotkey(&app, request, None) {
                dictation::report_error(&app, &error);
            }
        });
    if let Err(error) = fallback {
        eprintln!("quoth: could not start the hotkey fallback: {error}");
    }
}

pub(super) fn dictation_up(app: &AppHandle<Wry>) {
    lock(&app.state::<AppState>().dictation).withdraw_start();
    // The session's own events report the outcome to the panel.
    let _ = dictation::stop(app);
}
