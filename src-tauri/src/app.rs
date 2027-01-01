//! The application shell: shared state, startup, and shutdown.
//!
//! Each feature lives in its own module. Native menu and hotkey callbacks only
//! queue an [`Action`], so the event tap and the main thread never wait for the
//! clipboard, a dialog, or a model. Reading and dictation each have a worker
//! that runs their actions in order: finishing a dictation can take a while, and
//! must not hold up Pause or Stop.

mod clipboard;
mod dialogs;
mod dictation;
mod hotkeys;
mod install;
mod panel;
mod read_aloud;
mod settings;
mod tray;
mod updates;

pub(crate) use hotkeys::handle_hotkey_event;

use crate::config::Config;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tauri::menu::Menu;
use tauri::{AppHandle, Manager, RunEvent, WindowEvent, Wry};

/// State shared by invoke commands and native callbacks.
pub struct AppState {
    config: Mutex<Config>,
    dictation: Mutex<dictation::DictationState>,
    reading: Mutex<read_aloud::ReadingState>,
    /// Playback workers still running, so Quit can wait for them to clean up.
    active_readers: Arc<AtomicUsize>,
    installing: AtomicBool,
    updating: AtomicBool,
    tray_menu: Mutex<Option<Menu<Wry>>>,
    reading_actions: Sender<Action>,
    dictation_actions: Sender<Action>,
    pending_hotkeys: Mutex<Option<settings::HotkeySettings>>,
    hotkeys_editing: AtomicBool,
    /// Process ID of the app that was in front when the panel opened.
    paste_target: AtomicI32,
}

impl AppState {
    fn new() -> (Self, [Receiver<Action>; 2]) {
        let (reading_actions, reading) = std::sync::mpsc::channel();
        let (dictation_actions, dictation) = std::sync::mpsc::channel();
        let state = Self {
            config: Mutex::new(Config::load()),
            dictation: Mutex::default(),
            reading: Mutex::default(),
            active_readers: Arc::default(),
            installing: AtomicBool::new(false),
            updating: AtomicBool::new(false),
            tray_menu: Mutex::new(None),
            reading_actions,
            dictation_actions,
            pending_hotkeys: Mutex::new(None),
            hotkeys_editing: AtomicBool::new(false),
            paste_target: AtomicI32::new(0),
        };
        (state, [reading, dictation])
    }

    fn config(&self) -> Config {
        lock(&self.config).clone()
    }

    fn queue(&self, action: Action) {
        let worker = match action {
            Action::ToggleReading
            | Action::ReadSelection
            | Action::StopReading
            | Action::TogglePause => &self.reading_actions,
            Action::DictateDown | Action::DictateUp => &self.dictation_actions,
        };
        // The workers live as long as the process.
        let _ = worker.send(action);
    }
}

/// Lock shared state. A panic elsewhere must not disable a feature until the
/// app is restarted, and every guarded value stays valid between statements.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Work requested by a hotkey or the tray menu.
#[derive(Clone, Copy, Debug)]
enum Action {
    /// Start reading the selection, or stop if something is being read.
    ToggleReading,
    ReadSelection,
    StopReading,
    TogglePause,
    DictateDown,
    DictateUp,
}

fn run_actions(app: &AppHandle<Wry>, actions: &Receiver<Action>) {
    while let Ok(action) = actions.recv() {
        match action {
            Action::ToggleReading => read_aloud::toggle(app),
            Action::ReadSelection => read_aloud::start(app),
            Action::StopReading => read_aloud::stop(app),
            Action::TogglePause => read_aloud::toggle_pause(app),
            Action::DictateDown => hotkeys::dictation_down(app),
            Action::DictateUp => hotkeys::dictation_up(app),
        }
    }
}

/// Build and run the menu-bar application.
pub fn run() {
    let (state, actions) = AppState::new();
    tauri::Builder::default()
        // Launching, such as at login, must not take focus from another app.
        .activate_ignoring_other_apps(false)
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            settings::get_settings,
            settings::save_settings,
            settings::take_hotkeys_request,
            settings::save_hotkeys,
            settings::set_hotkeys_editing,
            dictation::get_dictation_text,
            dictation::get_dictation_hotkey_request,
            dictation::dictation_start,
            dictation::dictation_hotkey_start,
            dictation::dictation_stop,
            dictation::dictation_cancel,
            dictation::dictation_clean,
            dictation::dictation_set_text,
            dictation::copy_and_close,
            dictation::paste_text,
            dictation::dismiss_panel,
            panel::resize_panel,
        ])
        .on_window_event(|window, event| {
            // The title-bar close button hides the panel, like Esc.
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                dictation::dismiss(window.app_handle());
            }
        })
        .setup(move |app| {
            let handle = app.handle();
            // LSUIElement keeps the bundle out of the Dock at launch, but Tauri
            // otherwise switches to a regular activation policy when it creates
            // the dictation window.
            #[cfg(target_os = "macos")]
            if let Err(error) = handle.set_activation_policy(tauri::ActivationPolicy::Accessory) {
                eprintln!("quoth: could not set accessory activation policy: {error}");
            }
            if let Err(error) = crate::deployment::deploy_bundled_helpers(handle) {
                eprintln!("quoth: bundled helper deployment failed: {error}");
            }
            updates::adopt_legacy_preference(handle);
            tray::create(handle)?;
            for actions in actions {
                let app = handle.clone();
                std::thread::Builder::new()
                    .name("quoth-actions".into())
                    .spawn(move || run_actions(&app, &actions))?;
            }
            crate::hotkey_tap::start(handle.clone())?;
            updates::start_automatic_checks(handle);
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while starting Quoth")
        .run(|app, event| match event {
            // Tauri quits when its last window closes. Quoth lives in the menu
            // bar, so only an explicit exit, which carries a code, goes ahead.
            // ⌘Q does not come through here: macOS ends the app directly.
            RunEvent::ExitRequested {
                code: None, api, ..
            } => api.prevent_exit(),
            RunEvent::Exit => read_aloud::shutdown(app),
            _ => {}
        });
}
