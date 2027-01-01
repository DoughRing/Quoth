use crate::config::{helper_path, local_tts_installed, venv_python, Config};
use crate::dictation::{DictationRequest, DictationSession, SessionEvent};
use crate::hotkey_tap::{self, HotkeyEvent};
use crate::hotkeys::{Hotkey, HotkeyConfig};
use crate::preprocess::PreprocessPipeline;
use crate::transcript::TranscriptBuffer;
use crate::tts::pipeline::{AfplayPlayback, SimpleSentenceSplitter, TtsPipeline};
use crate::tts::{CancellationToken, ProviderRegistry, TtsRequest};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::menu::{CheckMenuItem, Menu, MenuBuilder, MenuItem, Submenu, SubmenuBuilder};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder, Wry};

const DICTATION_WINDOW: &str = "dictation";
const TRAY_ID: &str = "quoth-tray";
const DEFAULT_UPDATE_URL: &str = "https://api.github.com/repos/DoughRing/Quoth/releases/latest";
const UPDATE_SKIPPED_VERSION_KEY: &str = "QUOTH_SKIPPED_UPDATE_VERSION";
const UPDATE_LAST_CHECK_KEY: &str = "QUOTH_LAST_UPDATE_CHECK";
const UPDATE_CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

// Menu options are kept in one place so their IDs, values, labels, and checked
// states cannot drift apart. Each model/language entry is (menu ID, value, label).
const STT_MODEL_OPTIONS: &[(&str, &str, &str)] = &[
    ("model-parakeet-v3", "parakeet-v3", "Parakeet v3"),
    ("model-parakeet-v2", "parakeet-v2", "Parakeet v2"),
    (
        "model-whisper-large-v3",
        "whisper-large-v3",
        "Whisper large-v3",
    ),
    (
        "model-whisper-large-v3-turbo",
        "whisper-large-v3-turbo",
        "Whisper large-v3 Turbo",
    ),
];
const STT_LANGUAGE_OPTIONS: &[(&str, &str, &str)] = &[
    ("language-en", "en", "English"),
    ("language-auto", "auto", "Auto-detect (Whisper)"),
    ("language-fr", "fr", "French"),
    ("language-de", "de", "German"),
    ("language-es", "es", "Spanish"),
    ("language-it", "it", "Italian"),
    ("language-pt", "pt", "Portuguese"),
    ("language-nl", "nl", "Dutch"),
    ("language-ja", "ja", "Japanese"),
    ("language-zh", "zh", "Chinese"),
];
const SPEECH_SPEED_OPTIONS: &[(&str, &str, f64)] = &[
    ("speed-0.5", "0.5×", 0.5),
    ("speed-0.75", "0.75×", 0.75),
    ("speed-0.9", "0.9×", 0.9),
    ("speed-1", "1×", 1.0),
    ("speed-1.1", "1.1×", 1.1),
    ("speed-1.25", "1.25×", 1.25),
    ("speed-1.5", "1.5×", 1.5),
    ("speed-2", "2×", 2.0),
];

/// The subset of the on-disk configuration exposed by the dictation panel.
/// Serde's camelCase names are part of the frontend invoke contract.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    model: String,
    language: String,
    clean_fillers: bool,
    hotkey: String,
}

impl Settings {
    fn from_config(config: &Config) -> Self {
        Self {
            model: config.stt_model.clone(),
            language: config.stt_language.clone(),
            clean_fillers: config.stt_cleanup,
            hotkey: config.hotkeys.dictate.to_config_string(),
        }
    }
}

/// The three global shortcuts edited by the native **Hotkeys…** panel.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HotkeySettings {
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
        let hotkeys = HotkeyConfig {
            speak: Hotkey::parse(&self.speak)
                .map_err(|error| format!("invalid read-aloud hotkey: {error}"))?,
            pause: Hotkey::parse(&self.pause)
                .map_err(|error| format!("invalid pause hotkey: {error}"))?,
            dictate: Hotkey::parse(&self.dictate)
                .map_err(|error| format!("invalid dictation hotkey: {error}"))?,
        };
        hotkeys.validate()?;
        Ok(hotkeys)
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DictationResult {
    text: String,
    message: String,
    generation: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct ActionResult {
    message: String,
}

#[derive(Default)]
struct DictationState {
    buffer: TranscriptBuffer,
    recording: bool,
    session: Option<DictationSession>,
    generation: u64,
    hotkey_held: bool,
    hotkey_key_code: Option<u16>,
    hotkey_request_pending: bool,
    hotkey_request_id: u64,
}

impl DictationState {
    fn accepts_event(&self, generation: u64) -> bool {
        self.generation == generation && self.recording
    }

    fn finish_event(&mut self, generation: u64, text: &str) -> Option<String> {
        if !self.accepts_event(generation) {
            return None;
        }
        self.buffer.finish_recording(text);
        self.recording = false;
        self.session = None;
        Some(self.buffer.text())
    }

    fn error_event(&mut self, generation: u64, message: &str) -> Option<String> {
        if !self.accepts_event(generation) {
            return None;
        }
        self.buffer.error(message);
        self.recording = false;
        self.session = None;
        Some(self.buffer.text())
    }

    fn cancel_event(&mut self, generation: u64) -> Option<String> {
        if !self.accepts_event(generation) {
            return None;
        }
        self.recording = false;
        self.session = None;
        self.buffer.cancel_dictation();
        Some(self.buffer.text())
    }
}

#[derive(Default)]
struct TtsState {
    cancel: Option<CancellationToken>,
    generation: u64,
    active: bool,
    paused: bool,
    installing: bool,
}

impl TtsState {
    /// Toggle pause without replacing the request or its generation. In
    /// particular, Resume must not call `start_read_aloud`: that function copies
    /// the current selection and starts a new synthesis from the beginning.
    fn toggle_pause(&mut self) -> Option<bool> {
        if !self.active {
            return None;
        }
        let paused = !self.paused;
        self.paused = paused;
        if let Some(cancel) = &self.cancel {
            if paused {
                cancel.pause();
            } else {
                cancel.resume();
            }
        }
        Some(paused)
    }
}

#[derive(Default)]
struct UpdateState {
    in_progress: bool,
}

/// State shared by invoke commands and native menu callbacks.
pub struct AppState {
    config: Mutex<Config>,
    dictation: Mutex<DictationState>,
    tts: Mutex<TtsState>,
    tray_menu: Mutex<Option<Menu<Wry>>>,
    hotkey_action_sender: Sender<HotkeyAction>,
    hotkey_action_receiver: Mutex<Option<Receiver<HotkeyAction>>>,
    pending_hotkeys: Mutex<Option<HotkeySettings>>,
    hotkeys_editing: AtomicBool,
    update: Mutex<UpdateState>,
}

impl AppState {
    fn new() -> Self {
        let config = Config::load();
        let (hotkey_action_sender, hotkey_action_receiver) = std::sync::mpsc::channel();
        Self {
            config: Mutex::new(config),
            dictation: Mutex::new(DictationState::default()),
            tts: Mutex::new(TtsState::default()),
            tray_menu: Mutex::new(None),
            hotkey_action_sender,
            hotkey_action_receiver: Mutex::new(Some(hotkey_action_receiver)),
            pending_hotkeys: Mutex::new(None),
            hotkeys_editing: AtomicBool::new(false),
            update: Mutex::new(UpdateState::default()),
        }
    }
}

/// Build the application shell, native global hotkeys, and tray integration.
pub fn run() {
    tauri::Builder::default()
        .manage(AppState::new())
        .invoke_handler(tauri::generate_handler![
            get_settings,
            save_settings,
            take_hotkeys_request,
            save_hotkeys,
            set_hotkeys_editing,
            get_dictation_text,
            get_dictation_hotkey_request,
            dictation_start,
            dictation_hotkey_start,
            dictation_stop,
            dictation_cancel,
            dictation_clean,
            dictation_set_text,
            copy_and_close,
            paste_text
        ])
        .setup(|app| {
            let handle = app.handle();
            // LSUIElement keeps the bundle out of the Dock at launch, but
            // Tauri/Wry otherwise defaults to a regular activation policy when
            // it creates the dictation window.  Set the runtime policy too so
            // opening that window cannot promote Quoth to a Dock application.
            #[cfg(target_os = "macos")]
            if let Err(error) = handle.set_activation_policy(tauri::ActivationPolicy::Accessory) {
                eprintln!("quoth: could not set accessory activation policy: {error}");
            }
            if let Err(error) = crate::deployment::deploy_bundled_helpers(handle) {
                eprintln!("quoth: bundled helper deployment failed: {error}");
            }
            let hotkey_action_receiver = {
                let state = handle.state::<AppState>();
                let mut receiver = state
                    .hotkey_action_receiver
                    .lock()
                    .map_err(|_| "hotkey action lock is poisoned")?;
                receiver.take()
            };
            if let Some(receiver) = hotkey_action_receiver {
                let hotkey_app = handle.clone();
                std::thread::Builder::new()
                    .name("quoth-hotkey-actions".into())
                    .spawn(move || {
                        while let Ok(action) = receiver.recv() {
                            match action {
                                HotkeyAction::Speak => toggle_read_aloud(&hotkey_app),
                                HotkeyAction::Pause => toggle_pause(&hotkey_app),
                                HotkeyAction::DictateDown => dictation_hotkey_down(&hotkey_app),
                                HotkeyAction::DictateUp => dictation_hotkey_up(&hotkey_app),
                            }
                        }
                    })?;
            }
            let menu = build_tray_menu(handle)?;
            if let Ok(mut tray_menu) = handle.state::<AppState>().tray_menu.lock() {
                *tray_menu = Some(menu.clone());
            }
            TrayIconBuilder::<Wry>::with_id(TRAY_ID)
                .icon_templated(tray_icon())
                .tooltip("Quoth")
                .menu(&menu)
                .show_menu_on_left_click(true)
                .on_menu_event(handle_menu_event)
                .build(app)?;
            if let Err(error) = hotkey_tap::start(handle.clone()) {
                let _ = handle.emit("hotkey_error", error);
            }
            start_automatic_update_check(handle.clone());
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Quoth");
}

#[tauri::command]
fn get_settings(state: State<'_, AppState>) -> Result<Settings, String> {
    let config = state
        .config
        .lock()
        .map_err(|_| "settings lock is poisoned".to_string())?;
    Ok(Settings::from_config(&config))
}

#[tauri::command]
fn save_settings(
    settings: Settings,
    state: State<'_, AppState>,
    app: AppHandle,
) -> Result<(), String> {
    if settings.model.trim().is_empty() {
        return Err("transcription model cannot be empty".into());
    }
    if settings.language.trim().is_empty() {
        return Err("dictation language cannot be empty".into());
    }
    let hotkey = Hotkey::parse(&settings.hotkey)
        .map_err(|error| format!("invalid dictation hotkey: {error}"))?;

    {
        let mut config = state
            .config
            .lock()
            .map_err(|_| "settings lock is poisoned".to_string())?;
        let previous = config.clone();
        config.stt_model = settings.model;
        config.stt_language = settings.language;
        config.stt_cleanup = settings.clean_fillers;
        config.hotkeys.dictate = hotkey;
        if let Err(error) = config.save() {
            *config = previous;
            return Err(error.to_string());
        }
    }
    update_tray_menu_checks(&app);
    Ok(())
}

/// Return a pending Hotkeys… request once, covering events emitted while the
/// webview was still loading.  The event remains the fast path for an open panel.
#[tauri::command]
fn take_hotkeys_request(state: State<'_, AppState>) -> Result<Option<HotkeySettings>, String> {
    let mut pending = state
        .pending_hotkeys
        .lock()
        .map_err(|_| "hotkeys lock is poisoned".to_string())?;
    Ok(pending.take())
}

#[tauri::command]
fn save_hotkeys(
    settings: HotkeySettings,
    state: State<'_, AppState>,
    app: AppHandle,
) -> Result<(), String> {
    let hotkeys = settings.parse()?;
    {
        let mut config = state
            .config
            .lock()
            .map_err(|_| "settings lock is poisoned".to_string())?;
        let previous = config.clone();
        config.hotkeys = hotkeys;
        if let Err(error) = config.save() {
            *config = previous;
            return Err(error.to_string());
        }
    }
    if let Ok(mut pending) = state.pending_hotkeys.lock() {
        *pending = None;
    }
    update_tray_menu_checks(&app);
    Ok(())
}

/// The global event tap is allowed to deliver ordinary keystrokes while the
/// Hotkeys editor has focus, rather than triggering an action under the editor.
#[tauri::command]
fn set_hotkeys_editing(editing: bool, state: State<'_, AppState>) -> Result<(), String> {
    state.hotkeys_editing.store(editing, Ordering::Release);
    Ok(())
}

#[tauri::command]
fn get_dictation_text(state: State<'_, AppState>) -> Result<String, String> {
    let dictation = state
        .dictation
        .lock()
        .map_err(|_| "dictation lock is poisoned".to_string())?;
    Ok(dictation.buffer.text())
}

/// A hotkey request can be emitted before the webview has installed its event
/// listeners.  Return the pending request without consuming it; the start
/// command consumes it when the frontend supplies the synchronized text.
#[tauri::command]
fn get_dictation_hotkey_request(state: State<'_, AppState>) -> Result<Option<u64>, String> {
    let dictation = state
        .dictation
        .lock()
        .map_err(|_| "dictation lock is poisoned".to_string())?;
    Ok(dictation
        .hotkey_request_pending
        .then_some(dictation.hotkey_request_id))
}

#[tauri::command]
fn dictation_hotkey_start(text: String, request: u64, app: AppHandle) -> Result<(), String> {
    start_hotkey_dictation(&app, request, Some(text))
}

#[tauri::command]
fn dictation_start(
    model: String,
    language: String,
    clean_fillers: bool,
    text: Option<String>,
    app: AppHandle,
) -> Result<DictationResult, String> {
    start_dictation(
        &app,
        model,
        language,
        clean_fillers,
        text.unwrap_or_default(),
        false,
    )
}

#[tauri::command]
fn dictation_stop(app: AppHandle) -> Result<DictationResult, String> {
    stop_dictation(&app)
}

#[tauri::command]
fn dictation_cancel(app: AppHandle) -> Result<DictationResult, String> {
    cancel_dictation(&app)
}

fn start_dictation(
    app: &AppHandle<Wry>,
    model: String,
    language: String,
    clean_fillers: bool,
    text: String,
    require_hotkey_held: bool,
) -> Result<DictationResult, String> {
    if let Err(error) = crate::dictation::validate_environment() {
        let _ = app.emit("dictation_error", error.clone());
        return Err(error);
    }
    // Cleanup policy belongs to the saved configuration, not to the editable
    // panel's settings copy.  This also covers hotkey-started dictation and
    // menu toggles made while the panel is open.
    let (ai_cleanup, cleanup_model) = {
        let config = app
            .state::<AppState>()
            .config
            .lock()
            .map_err(|_| "settings lock is poisoned".to_string())?
            .clone();
        (config.stt_ai_cleanup, config.stt_cleanup_model)
    };
    let state = app.state::<AppState>();
    let mut dictation = state
        .dictation
        .lock()
        .map_err(|_| "dictation lock is poisoned".to_string())?;
    if dictation.recording || dictation.session.is_some() {
        return Err("a dictation is already active".into());
    }
    if require_hotkey_held && !dictation.hotkey_held {
        dictation.hotkey_request_pending = false;
        return Ok(DictationResult {
            text: dictation.buffer.text(),
            message: "Dictation hotkey released.".into(),
            generation: dictation.generation,
        });
    }
    dictation.hotkey_request_pending = false;

    dictation.generation = dictation.generation.wrapping_add(1);
    let generation = dictation.generation;
    // The frontend sends its current editable text. Keep it as the preserved
    // base and use `appended` only for this recording's provisional/final text.
    dictation.buffer = TranscriptBuffer::new(text);
    dictation.buffer.begin();
    dictation.recording = true;
    let request = DictationRequest {
        model,
        language,
        clean_fillers,
        ai_cleanup,
        cleanup_model,
    };
    let app_handle = app.clone();
    match crate::dictation::spawn(request, move |event| {
        handle_dictation_event(app_handle.clone(), generation, event);
    }) {
        Ok(session) => {
            dictation.session = Some(session);
            let transcript = dictation.buffer.text();
            let message = "Recording started · starting microphone and transcription…".to_string();
            let _ = app.emit(
                "dictation_status",
                serde_json::json!({
                    "active": true,
                    "generation": generation,
                    "message": message,
                    "transcript": transcript,
                }),
            );
            drop(dictation);
            Ok(DictationResult {
                text: String::new(),
                message,
                generation,
            })
        }
        Err(error) => {
            dictation.generation = dictation.generation.wrapping_add(1);
            dictation.recording = false;
            dictation.buffer.error(error.clone());
            let transcript = dictation.buffer.text();
            drop(dictation);
            let _ = app.emit(
                "dictation_error",
                serde_json::json!({
                    "message": error,
                    "generation": generation,
                    "transcript": transcript,
                }),
            );
            let _ = app.emit(
                "dictation_status",
                serde_json::json!({
                    "active": false,
                    "generation": generation,
                    "message": error,
                    "transcript": transcript,
                }),
            );
            Err(error)
        }
    }
}

fn stop_dictation(app: &AppHandle<Wry>) -> Result<DictationResult, String> {
    let state = app.state::<AppState>();
    let (session, generation) = {
        let dictation = state
            .dictation
            .lock()
            .map_err(|_| "dictation lock is poisoned".to_string())?;
        let generation = dictation.generation;
        if !dictation.recording {
            return Ok(DictationResult {
                text: dictation.buffer.text(),
                message: "No active recording.".into(),
                generation,
            });
        }
        let session = dictation
            .session
            .clone()
            .ok_or_else(|| "the transcription session is unavailable".to_string())?;
        (session, generation)
    };
    if let Err(error) = session.stop() {
        abort_dictation(app, generation, &error);
        return Err(error);
    }
    match session.wait_for_final() {
        Ok(final_text) => {
            let message = if final_text.trim().is_empty() {
                "No speech detected.".to_string()
            } else {
                "Transcription complete.".to_string()
            };
            let transcript = {
                let dictation = state
                    .dictation
                    .lock()
                    .map_err(|_| "dictation lock is poisoned".to_string())?;
                if dictation.generation != generation {
                    return Err("dictation was cancelled.".into());
                }
                // The final event has already committed the new segment. Return
                // the complete editable transcript, not just that segment.
                dictation.buffer.text()
            };
            Ok(DictationResult {
                text: transcript,
                message,
                generation,
            })
        }
        Err(error) => {
            abort_dictation(app, generation, &error);
            Err(error)
        }
    }
}

fn cancel_dictation(app: &AppHandle<Wry>) -> Result<DictationResult, String> {
    let state = app.state::<AppState>();
    let (session, generation, transcript) = {
        let mut dictation = state
            .dictation
            .lock()
            .map_err(|_| "dictation lock is poisoned".to_string())?;
        let generation = dictation.generation;
        if !dictation.recording && dictation.session.is_none() {
            return Ok(DictationResult {
                text: dictation.buffer.text(),
                message: "No active recording.".into(),
                generation,
            });
        }
        // Invalidate callbacks from this session before cancelling it. The
        // terminal event uses the old generation so the panel can apply it.
        dictation.generation = dictation.generation.wrapping_add(1);
        dictation.recording = false;
        dictation.buffer.cancel_dictation();
        let session = dictation.session.take();
        let transcript = dictation.buffer.text();
        (session, generation, transcript)
    };
    if let Some(session) = session {
        let _ = session.cancel();
    }
    let message = "Recording cancelled.";
    let _ = app.emit(
        "dictation_status",
        serde_json::json!({
            "active": false,
            "generation": generation,
            "message": message,
            "transcript": transcript,
        }),
    );
    Ok(DictationResult {
        text: transcript,
        message: message.into(),
        generation,
    })
}

fn abort_dictation(app: &AppHandle<Wry>, generation: u64, message: &str) {
    let state = app.state::<AppState>();
    let (session, transcript) = {
        let Ok(mut dictation) = state.dictation.lock() else {
            return;
        };
        if dictation.generation != generation || dictation.session.is_none() {
            return;
        }
        dictation.generation = dictation.generation.wrapping_add(1);
        dictation.recording = false;
        dictation.buffer.error(message);
        let session = dictation.session.take();
        let transcript = dictation.buffer.text();
        (session, transcript)
    };
    if let Some(session) = session {
        let _ = session.cancel();
    }
    let _ = app.emit(
        "dictation_error",
        serde_json::json!({
            "message": message,
            "generation": generation,
            "transcript": transcript,
        }),
    );
    let _ = app.emit(
        "dictation_status",
        serde_json::json!({
            "active": false,
            "generation": generation,
            "message": message,
            "transcript": transcript,
        }),
    );
}

fn handle_dictation_event(app: AppHandle<Wry>, generation: u64, event: SessionEvent) {
    match event {
        SessionEvent::Status(message) => {
            let state = app.state::<AppState>();
            let transcript = {
                let Ok(dictation) = state.dictation.lock() else {
                    return;
                };
                if !dictation.accepts_event(generation) {
                    return;
                }
                dictation.buffer.text()
            };
            let _ = app.emit(
                "dictation_status",
                serde_json::json!({
                    "active": true,
                    "generation": generation,
                    "message": message,
                    "transcript": transcript,
                }),
            );
        }
        SessionEvent::Partial { stable, tentative } => {
            let state = app.state::<AppState>();
            let transcript = {
                let Ok(mut dictation) = state.dictation.lock() else {
                    return;
                };
                if !dictation.accepts_event(generation) {
                    return;
                }
                dictation.buffer.update_live(&stable, &tentative);
                dictation.buffer.text()
            };
            let _ = app.emit(
                "dictation_partial",
                serde_json::json!({
                    "generation": generation,
                    "text": transcript,
                    "stable": stable,
                    "tentative": tentative,
                }),
            );
        }
        SessionEvent::Final { text } => {
            let state = app.state::<AppState>();
            let transcript = {
                let Ok(mut dictation) = state.dictation.lock() else {
                    return;
                };
                let Some(transcript) = dictation.finish_event(generation, &text) else {
                    return;
                };
                transcript
            };
            let message = if text.trim().is_empty() {
                "No speech detected."
            } else {
                "Transcription complete."
            };
            let _ = app.emit(
                "dictation_final",
                serde_json::json!({
                    "generation": generation,
                    "text": text,
                    "transcript": transcript,
                    "message": message,
                }),
            );
            let _ = app.emit(
                "dictation_status",
                serde_json::json!({
                    "active": false,
                    "generation": generation,
                    "message": message,
                    "transcript": transcript,
                }),
            );
        }
        SessionEvent::Error(message) => {
            let state = app.state::<AppState>();
            let transcript = {
                let Ok(mut dictation) = state.dictation.lock() else {
                    return;
                };
                let Some(transcript) = dictation.error_event(generation, &message) else {
                    return;
                };
                transcript
            };
            let _ = app.emit(
                "dictation_error",
                serde_json::json!({
                    "message": message,
                    "generation": generation,
                    "transcript": transcript,
                }),
            );
            let _ = app.emit(
                "dictation_status",
                serde_json::json!({
                    "active": false,
                    "generation": generation,
                    "message": message,
                    "transcript": transcript,
                }),
            );
        }
        SessionEvent::Cancelled => {
            let state = app.state::<AppState>();
            let transcript = {
                let Ok(mut dictation) = state.dictation.lock() else {
                    return;
                };
                let Some(transcript) = dictation.cancel_event(generation) else {
                    return;
                };
                transcript
            };
            let _ = app.emit(
                "dictation_status",
                serde_json::json!({
                    "active": false,
                    "generation": generation,
                    "message": "Recording cancelled.",
                    "transcript": transcript,
                }),
            );
        }
    }
}

#[tauri::command]
fn dictation_clean(text: String, state: State<'_, AppState>) -> Result<DictationResult, String> {
    let config = state
        .config
        .lock()
        .map_err(|_| "settings lock is poisoned".to_string())?
        .clone();
    let cleaned = clean_transcript(&text, &config)?;
    let generation = {
        let mut dictation = state
            .dictation
            .lock()
            .map_err(|_| "dictation lock is poisoned".to_string())?;
        if dictation.recording || dictation.session.is_some() {
            return Err("cannot clean a transcript while dictation is active".into());
        }
        dictation.buffer.set_text(cleaned.clone());
        dictation.generation
    };
    Ok(DictationResult {
        text: cleaned,
        message: "Transcript cleaned.".into(),
        generation,
    })
}

#[tauri::command]
fn dictation_set_text(text: String, state: State<'_, AppState>) -> Result<(), String> {
    let mut dictation = state
        .dictation
        .lock()
        .map_err(|_| "dictation lock is poisoned".to_string())?;
    if dictation.recording || dictation.session.is_some() {
        return Err("cannot edit a transcript while dictation is active".into());
    }
    dictation.buffer.set_text(text);
    Ok(())
}

#[tauri::command]
fn copy_and_close(
    text: String,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<ActionResult, String> {
    if text.trim().is_empty() {
        return Err("cannot copy an empty transcript".into());
    }
    write_clipboard(&text)?;
    let session = if let Ok(mut dictation) = state.dictation.lock() {
        dictation.generation = dictation.generation.wrapping_add(1);
        dictation.recording = false;
        dictation.buffer.set_text(text.clone());
        let _ = dictation.buffer.copy_and_close();
        dictation.session.take()
    } else {
        None
    };
    if let Some(session) = session {
        let _ = session.cancel();
    }
    close_dictation_window(&app);
    Ok(ActionResult {
        message: "Copied to clipboard and closed.".into(),
    })
}

#[tauri::command]
fn paste_text(text: String, _state: State<'_, AppState>) -> Result<ActionResult, String> {
    if text.trim().is_empty() {
        return Err("cannot paste an empty transcript".into());
    }
    #[cfg(target_os = "macos")]
    match paste_with_native_helper(&text) {
        Ok(Some(message)) => return Ok(ActionResult { message }),
        Ok(None) => {}
        Err(error) => {
            // A missing executable, spawn failure, or nonzero helper exit must
            // not make Paste unavailable.  The helper restores its snapshot on
            // write failure; the legacy path remains a safe fallback.
            eprintln!("quoth: pasteboard helper failed; using fallback: {error}");
        }
    }
    write_clipboard(&text)?;
    paste_clipboard()?;
    Ok(ActionResult {
        message: "Transcript copied and paste command sent.".into(),
    })
}

fn clean_transcript(text: &str, config: &Config) -> Result<String, String> {
    let python = venv_python();
    let script = helper_path("stt_clean.py");
    if !python.is_file() || !script.is_file() {
        return Err(
            "dictation cleanup helper is unavailable; install the local TTS/STT environment".into(),
        );
    }
    let mode = if config.stt_ai_cleanup {
        "clean-llm"
    } else {
        "clean-fillers"
    };
    let output = Command::new(python)
        .arg(script)
        .arg(mode)
        .arg(text)
        .env("STT_CLEANUP_MODEL", &config.stt_cleanup_model)
        .output()
        .map_err(|error| format!("could not run dictation cleanup: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "dictation cleanup failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .trim_end_matches(['\r', '\n'])
        .to_string())
}

fn build_tray_menu(app: &AppHandle<Wry>) -> tauri::Result<Menu<Wry>> {
    let config = app
        .state::<AppState>()
        .config
        .lock()
        .map(|config| config.clone())
        .unwrap_or_else(|_| Config::default());
    let local_installed = local_tts_installed();

    // Keep the two groups visible in the tray menu itself. Disabled header
    // items provide the section labels without adding the outer submenus.
    // Model, Language, and Speech Speed remain nested selection submenus.
    let mut menu = MenuBuilder::new(app);
    menu = menu.item(&MenuItem::with_id(
        app,
        "dictation-header",
        "Dictation",
        false,
        None::<&str>,
    )?);
    menu = menu.text("dictate", "Dictate…");

    let mut model = SubmenuBuilder::new(app, "Model");
    for &(id, value, label) in STT_MODEL_OPTIONS {
        let item = CheckMenuItem::with_id(
            app,
            id,
            label,
            true,
            config.stt_model.as_str() == value,
            None::<&str>,
        )?;
        model = model.item(&item);
    }
    menu = menu.item(&model.build()?);

    let mut language = SubmenuBuilder::new(app, "Language");
    for &(id, value, label) in STT_LANGUAGE_OPTIONS {
        let item = CheckMenuItem::with_id(
            app,
            id,
            label,
            true,
            config.stt_language.as_str() == value,
            None::<&str>,
        )?;
        language = language.item(&item);
    }
    menu = menu.item(&language.build()?);
    let deterministic = CheckMenuItem::with_id(
        app,
        "dictation-cleanup",
        "Deterministic Cleanup",
        true,
        config.stt_cleanup,
        None::<&str>,
    )?;
    menu = menu.item(&deterministic);
    let ai_cleanup = CheckMenuItem::with_id(
        app,
        "dictation-ai-cleanup",
        "Dictation AI Cleanup",
        true,
        config.stt_ai_cleanup,
        None::<&str>,
    )?;
    menu = menu.item(&ai_cleanup);

    menu = menu.separator().item(&MenuItem::with_id(
        app,
        "tts-header",
        "Text to Speech",
        false,
        None::<&str>,
    )?);
    menu = menu
        .text("read-selection", "Read Selection")
        .text("stop-speaking", "Stop Speaking");
    if local_installed {
        let mut speed = SubmenuBuilder::new(app, "Speech Speed");
        for &(id, label, value) in SPEECH_SPEED_OPTIONS {
            let item = CheckMenuItem::with_id(
                app,
                id,
                label,
                true,
                speed_is_selected(config.local_speed, value),
                None::<&str>,
            )?;
            speed = speed.item(&item);
        }
        menu = menu.item(&speed.build()?);
        menu = menu
            .separator()
            .text("voice-mixer", "Voice Mixer…")
            .text("sentence-pause", "Sentence Pause…");
    } else {
        menu = menu
            .separator()
            .text("install-local-tts", "Install Local TTS…");
    }
    menu = menu
        .separator()
        .text("hotkeys", "Hotkeys…")
        .separator()
        .text("check-for-updates", "Check for Updates…")
        .separator()
        .text("quit", "Quit");
    menu.build()
}

fn speed_is_selected(configured: f64, candidate: f64) -> bool {
    // Configuration is decimal text, while the menu values are Rust floats.
    // A tiny tolerance avoids losing the checkmark after a save/reload cycle.
    (configured - candidate).abs() < 0.000001
}

fn set_menu_item_checked(menu: &Menu<Wry>, id: &str, checked: bool) {
    if let Some(item) = menu.get(id) {
        if let Some(item) = item.as_check_menuitem() {
            let _ = item.set_checked(checked);
        }
        return;
    }
    if let Ok(items) = menu.items() {
        for item in items {
            if let Some(submenu) = item.as_submenu() {
                set_submenu_item_checked(submenu, id, checked);
            }
        }
    }
}

fn set_submenu_item_checked(menu: &Submenu<Wry>, id: &str, checked: bool) {
    if let Some(item) = menu.get(id) {
        if let Some(item) = item.as_check_menuitem() {
            let _ = item.set_checked(checked);
        }
        return;
    }
    if let Ok(items) = menu.items() {
        for item in items {
            if let Some(submenu) = item.as_submenu() {
                set_submenu_item_checked(submenu, id, checked);
            }
        }
    }
}

fn update_tray_menu_checks(app: &AppHandle<Wry>) {
    // Tauri's menu setters wait for the main thread. Menu events are already
    // being handled there, so perform the updates on a worker instead of
    // deadlocking the event loop. The tray_menu lock serializes workers; each
    // worker reads the latest config after acquiring it, preventing stale
    // checkmarks when several selections happen in quick succession.
    let app = app.clone();
    let _ = std::thread::Builder::new()
        .name("quoth-menu-checks".into())
        .spawn(move || {
            let state = app.state::<AppState>();
            let Ok(menu_guard) = state.tray_menu.lock() else {
                return;
            };
            let config = {
                let Ok(config) = state.config.lock() else {
                    return;
                };
                config.clone()
            };
            let Some(menu) = (*menu_guard).clone() else {
                return;
            };

            for &(id, value, _) in STT_MODEL_OPTIONS {
                set_menu_item_checked(&menu, id, config.stt_model.as_str() == value);
            }
            for &(id, value, _) in STT_LANGUAGE_OPTIONS {
                set_menu_item_checked(&menu, id, config.stt_language.as_str() == value);
            }
            for &(id, _, value) in SPEECH_SPEED_OPTIONS {
                set_menu_item_checked(&menu, id, speed_is_selected(config.local_speed, value));
            }
            set_menu_item_checked(&menu, "dictation-cleanup", config.stt_cleanup);
            set_menu_item_checked(&menu, "dictation-ai-cleanup", config.stt_ai_cleanup);
        });
}

/// Rebuild the tray menu when the set of available items changes, such as
/// after a successful local TTS installation. The worker keeps Tauri's main
/// thread responsive while native menu objects are created and replaced.
fn refresh_tray_menu(app: &AppHandle<Wry>) {
    let app = app.clone();
    let _ = std::thread::Builder::new()
        .name("quoth-menu-refresh".into())
        .spawn(move || {
            let state = app.state::<AppState>();
            // Use the same mutex as update_tray_menu_checks.  Otherwise a
            // check-update worker can retain the old menu while the tray is
            // already showing a newly built one, leaving stale checkmarks.
            let Ok(mut tray_menu) = state.tray_menu.lock() else {
                return;
            };
            let Ok(menu) = build_tray_menu(&app) else {
                return;
            };
            if let Some(tray) = app.tray_by_id(TRAY_ID) {
                if tray.set_menu(Some(menu.clone())).is_err() {
                    return;
                }
            }
            *tray_menu = Some(menu);
        });
}

fn handle_menu_event(app: &AppHandle<Wry>, event: tauri::menu::MenuEvent) {
    let id = event.id();
    if id == "dictate" {
        if let Err(error) = show_dictation_window(app) {
            let _ = app.emit("dictation_error", error);
        }
    } else if id == "read-selection" {
        read_selection(app);
    } else if id == "stop-speaking" {
        stop_read_aloud(app);
    } else if id == "hotkeys" {
        open_hotkeys(app);
    } else if id == "install-local-tts" || id == "install-local" {
        install_local_tts(app);
    } else if id == "voice-mixer" {
        report_unavailable(
            app,
            "Voice Mixer…",
            "Voice Mixer is not available in the Rust/Tauri frontend yet.",
        );
    } else if id == "sentence-pause" {
        prompt_sentence_pause(app);
    } else if id == "check-for-updates" {
        check_for_updates(app, true);
    } else if id == "quit" {
        app.exit(0);
    } else if let Some(value) = id.as_ref().strip_prefix("speed-") {
        if let Ok(speed) = value.parse::<f64>() {
            update_config(app, |config| config.local_speed = speed);
        }
    } else if let Some(value) = id.as_ref().strip_prefix("model-") {
        let model = value;
        update_config(app, |config| config.stt_model = model.into());
    } else if let Some(value) = id.as_ref().strip_prefix("language-") {
        update_config(app, |config| config.stt_language = value.into());
    } else if id == "dictation-cleanup" {
        update_config(app, |config| config.stt_cleanup = !config.stt_cleanup);
    } else if id == "dictation-ai-cleanup" {
        update_config(app, |config| config.stt_ai_cleanup = !config.stt_ai_cleanup);
    }
}

fn begin_update(app: &AppHandle<Wry>) -> bool {
    let state = app.state::<AppState>();
    let Ok(mut update) = state.update.lock() else {
        return false;
    };
    if update.in_progress {
        return false;
    }
    update.in_progress = true;
    true
}

fn finish_update(app: &AppHandle<Wry>) {
    if let Ok(mut update) = app.state::<AppState>().update.lock() {
        update.in_progress = false;
    }
}

fn emit_update_status(app: &AppHandle<Wry>, active: bool, message: impl Into<String>) {
    let _ = app.emit(
        "update_status",
        serde_json::json!({ "active": active, "message": message.into() }),
    );
}

fn emit_update_error(app: &AppHandle<Wry>, message: String) {
    let _ = app.emit(
        "update_error",
        serde_json::json!({ "message": message.clone() }),
    );
    emit_update_status(app, false, message);
}

fn check_for_updates(app: &AppHandle<Wry>, user_initiated: bool) {
    if !begin_update(app) {
        if user_initiated {
            emit_update_error(app, "An update check is already running.".into());
        }
        return;
    }

    emit_update_status(app, true, "Checking for updates…");
    let app_handle = app.clone();
    let thread_name = if user_initiated {
        "quoth-update-check"
    } else {
        "quoth-auto-update-check"
    };
    let spawned = std::thread::Builder::new()
        .name(thread_name.into())
        .spawn(move || {
            run_update_check(&app_handle, user_initiated);
            finish_update(&app_handle);
        });
    if let Err(error) = spawned {
        finish_update(app);
        emit_update_error(app, format!("could not start update check: {error}"));
    }
}

fn run_update_check(app: &AppHandle<Wry>, user_initiated: bool) {
    let result = (|| -> Result<(), String> {
        let release = fetch_latest_release()?;
        let current_version = current_app_version(app);
        let skipped_version = update_setting(app, UPDATE_SKIPPED_VERSION_KEY);
        let check = crate::updater::check_for_update(
            &current_version,
            &release,
            skipped_version.as_deref(),
            user_initiated,
        )
        .map_err(|error| error.to_string())?;

        match check {
            crate::updater::UpdateCheck::UpToDate => {
                let message = format!("Quoth {current_version} is the latest version.");
                emit_update_status(app, false, message.clone());
                if user_initiated {
                    show_update_alert("You’re up to date", &message);
                }
                Ok(())
            }
            crate::updater::UpdateCheck::Skipped(candidate) => {
                emit_update_status(
                    app,
                    false,
                    format!("Quoth {} was skipped.", candidate.version),
                );
                Ok(())
            }
            crate::updater::UpdateCheck::Available(candidate) => {
                let _ = app.emit(
                    "update_available",
                    serde_json::json!({
                        "version": candidate.version.clone(),
                        "releaseNotes": candidate.release.body.clone(),
                        "releaseUrl": candidate.release.html_url.clone(),
                    }),
                );
                match prompt_for_update(&candidate, &current_version)? {
                    UpdatePrompt::Install => install_update(app, &candidate),
                    UpdatePrompt::Later => {
                        emit_update_status(app, false, "Update deferred.");
                        Ok(())
                    }
                    UpdatePrompt::Skip => {
                        set_update_setting(app, UPDATE_SKIPPED_VERSION_KEY, &candidate.version)?;
                        emit_update_status(
                            app,
                            false,
                            format!("Quoth {} will be skipped.", candidate.version),
                        );
                        Ok(())
                    }
                }
            }
        }
    })();

    if let Err(error) = result {
        emit_update_error(app, error.clone());
        if user_initiated {
            show_update_alert("Update", &error);
        }
    }
}

fn fetch_latest_release() -> Result<crate::updater::Release, String> {
    let endpoint = std::env::var("QUOTH_UPDATE_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_UPDATE_URL.into());
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(concat!("Quoth/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| format!("could not create update client: {error}"))?;
    let response = client
        .get(endpoint)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .map_err(|error| format!("could not check for updates: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("update server returned {}", response.status()));
    }
    response
        .json::<crate::updater::Release>()
        .map_err(|error| format!("could not decode update metadata: {error}"))
}

fn install_update(
    app: &AppHandle<Wry>,
    candidate: &crate::updater::UpdateCandidate,
) -> Result<(), String> {
    let running_app = running_app_bundle()?;
    stop_read_aloud(app);
    emit_update_status(
        app,
        true,
        format!("Downloading Quoth {}…", candidate.version),
    );

    let work_dir = crate::updater::default_update_work_dir();
    let dmg_path = work_dir.join("quoth.dmg");
    crate::updater::download_asset(&candidate.asset, &dmg_path)
        .map_err(|error| format!("could not download update: {error}"))?;

    emit_update_status(app, true, "Verifying and staging update…");
    // Mount the image, verify the appropriate signing policy, copy Quoth.app
    // out, and detach the image before returning.  Ad-hoc local builds use the
    // legacy policy; stable releases still require the running certificate.
    let policy = crate::updater::signing_policy_for_running_app(&running_app);
    let staged = crate::updater::stage_dmg_update_with_signing(
        &dmg_path,
        &running_app,
        &work_dir,
        &candidate.version,
        &crate::updater::SystemCodeSign,
        policy,
    )
    .map_err(|error| format!("could not verify or stage update: {error}"))?;

    emit_update_status(app, true, "Installing update and relaunching…");
    let _helper = staged
        .spawn_relaunch_helper(std::process::id())
        .map_err(|error| format!("could not start relaunch helper: {error}"))?;
    app.exit(0);
    Ok(())
}

fn running_app_bundle() -> Result<PathBuf, String> {
    let executable = std::env::current_exe()
        .map_err(|error| format!("could not locate the running application: {error}"))?;
    for ancestor in executable.ancestors() {
        if ancestor
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("app"))
        {
            return Ok(ancestor.to_path_buf());
        }
    }
    Err(format!(
        "Quoth isn’t running from an app bundle: {}",
        executable.display()
    ))
}

fn current_app_version(app: &AppHandle<Wry>) -> String {
    if let Ok(bundle) = running_app_bundle() {
        if let Ok(contents) = std::fs::read_to_string(bundle.join("Contents/Info.plist")) {
            for key in ["CFBundleShortVersionString", "CFBundleVersion"] {
                if let Some(version) = plist_string(&contents, key) {
                    return version;
                }
            }
        }
    }
    app.package_info().version.to_string()
}

fn plist_string(contents: &str, key: &str) -> Option<String> {
    let key = format!("<key>{key}</key>");
    let after_key = contents.split_once(key.as_str())?.1;
    let after_string = after_key.split_once("<string>")?.1;
    let (value, _) = after_string.split_once("</string>")?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

#[derive(Clone, Copy)]
enum UpdatePrompt {
    Install,
    Later,
    Skip,
}

fn prompt_for_update(
    candidate: &crate::updater::UpdateCandidate,
    current_version: &str,
) -> Result<UpdatePrompt, String> {
    #[cfg(target_os = "macos")]
    {
        let notes = candidate.release.body.as_deref().unwrap_or_default().trim();
        let notes = notes.chars().take(700).collect::<String>();
        let mut message = format!("You have Quoth {current_version}.");
        if !notes.is_empty() {
            message.push_str("\n\n");
            message.push_str(&notes);
        }
        let release_url = candidate
            .release
            .html_url
            .as_deref()
            .unwrap_or(DEFAULT_UPDATE_URL);
        message.push_str("\n\nRelease notes: ");
        message.push_str(release_url);
        let response = run_update_dialog(
            &format!("Quoth {} is available", candidate.version),
            &message,
            &["Later", "Skip This Version", "Install Update"],
        )?;
        Ok(match response.as_str() {
            "Install Update" => UpdatePrompt::Install,
            "Skip This Version" => UpdatePrompt::Skip,
            _ => UpdatePrompt::Later,
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (candidate, current_version);
        Ok(UpdatePrompt::Later)
    }
}

fn show_update_alert(title: &str, message: &str) {
    #[cfg(target_os = "macos")]
    {
        if let Err(error) = run_update_dialog(title, message, &["OK"]) {
            eprintln!("quoth: could not show update alert: {error}");
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (title, message);
    }
}

#[cfg(target_os = "macos")]
fn run_update_dialog(title: &str, message: &str, buttons: &[&str]) -> Result<String, String> {
    let default_button = buttons.last().copied().unwrap_or("OK");
    let buttons = buttons
        .iter()
        .map(|button| format!("\"{}\"", applescript_literal(button)))
        .collect::<Vec<_>>()
        .join(", ");
    let script = format!(
        "tell application \"System Events\" to display dialog \"{}\" with title \"{}\" buttons {{{}}} default button \"{}\"",
        applescript_literal(message),
        applescript_literal(title),
        buttons,
        applescript_literal(default_button),
    );
    let output = Command::new("osascript")
        .arg("-e")
        .arg(script)
        .output()
        .map_err(|error| format!("could not open update dialog: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "update dialog failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let output = String::from_utf8_lossy(&output.stdout);
    Ok(output
        .lines()
        .find_map(|line| {
            line.strip_prefix("button returned:")
                .map(|button| button.trim().to_string())
        })
        .unwrap_or_default())
}

#[cfg(target_os = "macos")]
fn applescript_literal(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn update_setting(app: &AppHandle<Wry>, key: &str) -> Option<String> {
    let state = app.state::<AppState>();
    let config = state.config.lock().ok()?;
    config.extra().get(key).cloned()
}

fn set_update_setting(app: &AppHandle<Wry>, key: &str, value: &str) -> Result<(), String> {
    let state = app.state::<AppState>();
    let mut config = state
        .config
        .lock()
        .map_err(|_| "settings lock is poisoned".to_string())?;
    let previous = config.clone();
    config.apply(key, value);
    if let Err(error) = config.save() {
        *config = previous;
        return Err(error.to_string());
    }
    Ok(())
}

fn automatic_update_due(app: &AppHandle<Wry>) -> bool {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let last = update_setting(app, UPDATE_LAST_CHECK_KEY)
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    if last > 0 && now.saturating_sub(last) < UPDATE_CHECK_INTERVAL.as_secs() {
        return false;
    }
    if let Err(error) = set_update_setting(app, UPDATE_LAST_CHECK_KEY, &now.to_string()) {
        eprintln!("quoth: could not record automatic update check: {error}");
    }
    true
}

fn start_automatic_update_check(app: AppHandle<Wry>) {
    let spawned = std::thread::Builder::new()
        .name("quoth-update-scheduler".into())
        .spawn(move || {
            let mut initial_delay = true;
            loop {
                let delay = if initial_delay {
                    Duration::from_secs(4)
                } else {
                    UPDATE_CHECK_INTERVAL
                };
                std::thread::sleep(delay);
                initial_delay = false;
                if automatic_update_due(&app) {
                    check_for_updates(&app, false);
                }
            }
        });
    if let Err(error) = spawned {
        eprintln!("quoth: could not start automatic update check: {error}");
    }
}

fn update_config(app: &AppHandle<Wry>, update: impl FnOnce(&mut Config)) {
    let state = app.state::<AppState>();
    {
        if let Ok(mut config) = state.config.lock() {
            let previous = config.clone();
            update(&mut config);
            if let Err(error) = config.save() {
                *config = previous;
                let _ = app.emit("settings_error", error.to_string());
                return;
            }
        }
    }
    update_tray_menu_checks(app);
}

fn open_hotkeys(app: &AppHandle<Wry>) {
    if let Err(error) = show_dictation_window(app) {
        let _ = app.emit("dictation_error", error);
        return;
    }
    let state = app.state::<AppState>();
    let settings = match state.config.lock() {
        Ok(config) => HotkeySettings::from_config(&config),
        Err(_) => {
            let _ = app.emit("settings_error", "settings lock is poisoned");
            return;
        }
    };
    // Keep a pending copy until the frontend acknowledges it.  A newly created
    // webview cannot receive an event emitted before its JavaScript listeners
    // are installed, so the menu action must not depend on event timing.
    match state.pending_hotkeys.lock() {
        Ok(mut pending) => *pending = Some(settings.clone()),
        Err(_) => {
            let _ = app.emit("settings_error", "hotkeys lock is poisoned");
            return;
        }
    }
    let _ = app.emit("hotkeys_requested", settings);
}

fn report_unavailable(app: &AppHandle<Wry>, action: &str, message: &str) {
    let _ = app.emit(
        "tts_status",
        serde_json::json!({ "active": false, "message": message }),
    );
    let _ = app.emit("settings_error", format!("{action}: {message}"));
}

fn install_local_tts(app: &AppHandle<Wry>) {
    let script = helper_path("install-local.sh");
    if !script.is_file() {
        report_unavailable(
            app,
            "Install Local TTS…",
            "The install-local.sh helper is not installed.",
        );
        return;
    }
    let state = app.state::<AppState>();
    {
        let Ok(mut tts) = state.tts.lock() else {
            report_unavailable(app, "Install Local TTS…", "TTS lock is poisoned.");
            return;
        };
        if tts.installing {
            report_unavailable(
                app,
                "Install Local TTS…",
                "An installation is already running.",
            );
            return;
        }
        tts.installing = true;
    }
    let app_handle = app.clone();
    let spawned = std::thread::Builder::new()
        .name("quoth-installer".into())
        .spawn(move || {
            let result = Command::new("/bin/bash")
                .arg(&script)
                .status()
                .map_err(|error| format!("could not run installer: {error}"))
                .and_then(|status| {
                    if status.success() {
                        Ok(())
                    } else {
                        Err(format!("installer exited with {status}"))
                    }
                });
            let message = match &result {
                Ok(()) => "Local TTS installation finished.".to_string(),
                Err(error) => error.clone(),
            };
            if let Ok(mut tts) = app_handle.state::<AppState>().tts.lock() {
                tts.installing = false;
            }
            let _ = app_handle.emit(
                "install_status",
                serde_json::json!({ "active": false, "message": message }),
            );
            if result.is_ok() {
                refresh_tray_menu(&app_handle);
            }
            if let Err(error) = result {
                let _ = app_handle.emit("settings_error", error);
            }
        });
    if let Err(error) = spawned {
        if let Ok(mut tts) = state.tts.lock() {
            tts.installing = false;
        }
        report_unavailable(
            app,
            "Install Local TTS…",
            &format!("could not start installer: {error}"),
        );
        return;
    }
    let _ = app.emit(
        "install_status",
        serde_json::json!({ "active": true, "message": "Installing local TTS…" }),
    );
}

fn prompt_sentence_pause(app: &AppHandle<Wry>) {
    #[cfg(not(target_os = "macos"))]
    {
        report_unavailable(
            app,
            "Sentence Pause…",
            "The native sentence-pause prompt is only available on macOS.",
        );
        return;
    }
    #[cfg(target_os = "macos")]
    {
        let current = {
            let state = app.state::<AppState>();
            let current = match state.config.lock() {
                Ok(config) => config.sentence_pause,
                Err(_) => {
                    report_unavailable(app, "Sentence Pause…", "settings lock is poisoned.");
                    return;
                }
            };
            current
        };
        let app_handle = app.clone();
        let spawned = std::thread::Builder::new()
            .name("quoth-sentence-pause".into())
            .spawn(move || {
                let script = format!(
                    "tell application \"System Events\" to display dialog \"Sentence pause (milliseconds):\" default answer \"{current}\" buttons {{\"Cancel\", \"OK\"}} default button \"OK\" with title \"Quoth\""
                );
                let result = Command::new("osascript")
                    .arg("-e")
                    .arg(&script)
                    .output()
                    .map_err(|error| format!("could not open sentence-pause prompt: {error}"))
                    .and_then(|output| {
                        if !output.status.success() {
                            return Err(format!(
                                "sentence-pause prompt failed: {}",
                                String::from_utf8_lossy(&output.stderr).trim()
                            ));
                        }
                        let output = String::from_utf8_lossy(&output.stdout);
                        let answer = output.lines().find_map(|line| {
                            line.strip_prefix("text returned:")
                                .map(str::trim)
                                .map(str::to_string)
                        });
                        match answer {
                            Some(value) => value
                                .parse::<i32>()
                                .ok()
                                .filter(|value| *value >= 0)
                                .map(Some)
                                .ok_or_else(|| "sentence pause must be a non-negative integer".into()),
                            None => Ok(None),
                        }
                    });
                match result {
                    Ok(Some(value)) => {
                        update_config(&app_handle, |config| config.sentence_pause = value);
                        let _ = app_handle.emit(
                            "sentence_pause_updated",
                            serde_json::json!({ "milliseconds": value }),
                        );
                    }
                    Ok(None) => {}
                    Err(error) => {
                        let _ = app_handle.emit("settings_error", error);
                    }
                }
            });
        if let Err(error) = spawned {
            report_unavailable(
                app,
                "Sentence Pause…",
                &format!("could not start sentence-pause prompt: {error}"),
            );
        }
    }
}

fn show_dictation_window(app: &AppHandle<Wry>) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(DICTATION_WINDOW) {
        window.show().map_err(|error| error.to_string())?;
        return Ok(());
    }
    let window =
        WebviewWindowBuilder::new(app, DICTATION_WINDOW, WebviewUrl::App("index.html".into()))
            .title("Quoth · Dictation")
            .inner_size(560.0, 680.0)
            .min_inner_size(420.0, 480.0)
            .focused(false)
            .build()
            .map_err(|error| error.to_string())?;
    // A non-focusable macOS window behaves like the original non-activating
    // dictation panel, leaving the target application in front.
    #[cfg(target_os = "macos")]
    {
        let _ = window.set_focusable(false);
        let _ = window.set_always_on_top(true);
        let _ = window.set_visible_on_all_workspaces(true);
    }
    window.show().map_err(|error| error.to_string())
}

fn close_dictation_window(app: &AppHandle<Wry>) {
    app.state::<AppState>()
        .hotkeys_editing
        .store(false, Ordering::Release);
    if let Some(window) = app.get_webview_window(DICTATION_WINDOW) {
        let _ = window.close();
    }
}

fn read_selection(app: &AppHandle<Wry>) {
    if let Err(error) = start_read_aloud(app) {
        let _ = app.emit(
            "tts_status",
            serde_json::json!({ "active": false, "message": error }),
        );
    }
}

fn start_read_aloud(app: &AppHandle<Wry>) -> Result<(), String> {
    let text = copy_selection()?;
    let state = app.state::<AppState>();
    let config = state
        .config
        .lock()
        .map_err(|_| "settings lock is poisoned".to_string())?
        .clone();
    let provider = ProviderRegistry::from_config(&config)
        .and_then(|registry| registry.provider_optional(None))
        .map_err(|error| error.to_string())?;
    let sentence_pause = Duration::from_millis(config.sentence_pause.max(0) as u64);
    let cancel = CancellationToken::new();
    let generation = {
        let mut tts = state
            .tts
            .lock()
            .map_err(|_| "TTS lock is poisoned".to_string())?;
        if let Some(previous) = tts.cancel.take() {
            previous.cancel();
        }
        tts.generation = tts.generation.wrapping_add(1);
        tts.cancel = Some(cancel.clone());
        tts.active = true;
        tts.paused = false;
        tts.generation
    };
    let request = TtsRequest::new(
        text,
        config.local_voice,
        config.local_speed,
        config.tts.language,
    );
    // The pipeline owns preprocessing. In particular, do not normalize the
    // selection here and then run the same preprocessing stages again inside
    // the pipeline.
    let pipeline = TtsPipeline::new(
        PreprocessPipeline::from_environment(),
        Arc::new(SimpleSentenceSplitter),
        provider,
        Arc::new(AfplayPlayback),
    )
    .with_sentence_pause(sentence_pause);
    let app_handle = app.clone();
    drop(tauri::async_runtime::spawn_blocking(move || {
        let result = pipeline
            .speak(&request, &cancel)
            .map_err(|error| error.to_string());
        let message = match result {
            Ok(()) => "Finished reading selection.".to_string(),
            Err(error) if error == "cancelled" => "Stopped reading.".to_string(),
            Err(error) => error,
        };
        let finished = {
            let tts_state = app_handle.state::<AppState>();
            let Ok(mut tts) = tts_state.tts.lock() else {
                return;
            };
            if tts.generation == generation {
                tts.cancel = None;
                tts.active = false;
                tts.paused = false;
                true
            } else {
                false
            }
        };
        if finished {
            let _ = app_handle.emit(
                "tts_status",
                serde_json::json!({ "active": false, "message": message }),
            );
        }
    }));
    Ok(())
}

fn stop_read_aloud(app: &AppHandle<Wry>) {
    let state = app.state::<AppState>();
    if let Ok(mut tts) = state.tts.lock() {
        tts.generation = tts.generation.wrapping_add(1);
        if let Some(cancel) = tts.cancel.take() {
            cancel.cancel();
        }
        tts.active = false;
        tts.paused = false;
    };
    let _ = app.emit(
        "tts_status",
        serde_json::json!({ "active": false, "message": "Stopped reading." }),
    );
}

fn toggle_read_aloud(app: &AppHandle<Wry>) {
    let active = app
        .state::<AppState>()
        .tts
        .lock()
        .map(|tts| tts.active)
        .unwrap_or(false);
    if active {
        stop_read_aloud(app);
    } else if let Err(error) = start_read_aloud(app) {
        let _ = app.emit(
            "tts_status",
            serde_json::json!({ "active": false, "message": error }),
        );
    }
}

fn toggle_pause(app: &AppHandle<Wry>) {
    let state = app.state::<AppState>();
    let paused = {
        let Ok(mut tts) = state.tts.lock() else {
            return;
        };
        let Some(paused) = tts.toggle_pause() else {
            return;
        };
        paused
    };
    let message = if paused {
        "Paused reading."
    } else {
        "Resumed reading."
    };
    let _ = app.emit(
        "tts_status",
        serde_json::json!({ "active": true, "paused": paused, "message": message }),
    );
}

#[derive(Clone, Copy)]
enum HotkeyAction {
    Speak,
    Pause,
    DictateDown,
    DictateUp,
}

/// Decode one event-tap event into at most one action. The return value tells
/// CoreGraphics whether to consume the original key event.
pub(crate) fn handle_hotkey_event(app: &AppHandle<Wry>, event: HotkeyEvent) -> bool {
    let state = app.state::<AppState>();
    let editing = state.hotkeys_editing.load(Ordering::Acquire);
    let hotkeys = match state.config.lock() {
        Ok(config) => config.hotkeys.clone(),
        Err(_) => return false,
    };
    let mut action = None;
    let mut consume = false;

    {
        let Ok(mut dictation) = state.dictation.lock() else {
            return false;
        };
        if event.key_down && hotkeys.dictate.matches(event.key_code, event.modifiers) {
            if !editing {
                dictation.hotkey_held = true;
                dictation.hotkey_key_code = Some(event.key_code);
                consume = true;
                if !event.autorepeat {
                    action = Some(HotkeyAction::DictateDown);
                }
            }
        } else if !event.key_down
            && dictation.hotkey_held
            && dictation.hotkey_key_code == Some(event.key_code)
        {
            // Match the physical key, not the current modifiers: releasing
            // Option/Shift first must still consume this key-up and stop STT.
            dictation.hotkey_held = false;
            dictation.hotkey_key_code = None;
            consume = true;
            action = Some(HotkeyAction::DictateUp);
        }
    }

    if !editing
        && action.is_none()
        && event.key_down
        && hotkeys.speak.matches(event.key_code, event.modifiers)
    {
        consume = true;
        if !event.autorepeat {
            action = Some(HotkeyAction::Speak);
        }
    }
    if !editing
        && action.is_none()
        && event.key_down
        && hotkeys.pause.matches(event.key_code, event.modifiers)
    {
        let active = state.tts.lock().map(|tts| tts.active).unwrap_or(false);
        if active {
            consume = true;
            if !event.autorepeat {
                action = Some(HotkeyAction::Pause);
            }
        }
    }

    if let Some(action) = action {
        // The event tap can deliver key-down and key-up on different threads.
        // A single FIFO worker keeps start before stop even when their native
        // callbacks arrive close together.
        if let Err(error) = state.hotkey_action_sender.send(action) {
            let _ = app.emit("hotkey_error", error.to_string());
        }
    }
    consume
}

fn start_hotkey_dictation(
    app: &AppHandle<Wry>,
    request: u64,
    text: Option<String>,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    let config = state
        .config
        .lock()
        .map_err(|_| "settings lock is poisoned".to_string())?
        .clone();
    let mut dictation = state
        .dictation
        .lock()
        .map_err(|_| "dictation lock is poisoned".to_string())?;
    if !dictation.hotkey_request_pending
        || dictation.hotkey_request_id != request
        || !dictation.hotkey_held
    {
        return Ok(());
    }
    if dictation.recording || dictation.session.is_some() {
        dictation.hotkey_request_pending = false;
        return Ok(());
    }
    dictation.hotkey_request_pending = false;
    let model = config.stt_model;
    let language = config.stt_language;
    let clean_fillers = config.stt_cleanup;
    let text = text.unwrap_or_else(|| dictation.buffer.text());
    drop(dictation);
    start_dictation(app, model, language, clean_fillers, text, true).map(|_| ())
}

fn dictation_hotkey_down(app: &AppHandle<Wry>) {
    if let Err(error) = show_dictation_window(app) {
        let _ = app.emit("dictation_error", error);
        return;
    }
    let state = app.state::<AppState>();
    let request = {
        let Ok(mut dictation) = state.dictation.lock() else {
            return;
        };
        if dictation.recording || dictation.session.is_some() {
            dictation.hotkey_request_pending = false;
            return;
        }
        dictation.hotkey_request_id = dictation.hotkey_request_id.wrapping_add(1);
        dictation.hotkey_request_pending = true;
        dictation.hotkey_request_id
    };
    // The frontend flushes queued editor input and supplies the current text.
    // The request ID makes late events from an earlier hold harmless.
    let _ = app.emit(
        "dictation_hotkey_requested",
        serde_json::json!({ "request": request }),
    );
    let app_handle = app.clone();
    let spawned = std::thread::Builder::new()
        .name("quoth-hotkey-dictation-fallback".into())
        .spawn(move || {
            // A webview that never loads still gets a working global hotkey.
            // The pending request is cleared by the frontend fast path, so this
            // fallback cannot overwrite a newer synchronized start.
            std::thread::sleep(Duration::from_millis(750));
            if let Err(error) = start_hotkey_dictation(&app_handle, request, None) {
                let _ = app_handle.emit("dictation_error", error);
            }
        });
    if let Err(error) = spawned {
        if let Ok(mut dictation) = state.dictation.lock() {
            dictation.hotkey_request_pending = false;
        }
        let _ = app.emit(
            "dictation_error",
            format!("could not start dictation fallback: {error}"),
        );
    }
}

fn dictation_hotkey_up(app: &AppHandle<Wry>) {
    // Cancel a request that has not reached the frontend yet.  If the start
    // command is already in flight, start_dictation re-checks hotkey_held.
    if let Ok(mut dictation) = app.state::<AppState>().dictation.lock() {
        dictation.hotkey_request_pending = false;
    }
    // The session callback owns the one final event for this generation.
    // Emitting the stop result here as well duplicated hotkey finals and let
    // an inactive stop replace the visible transcript with an empty string.
    let _ = stop_dictation(app);
}

fn copy_selection() -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation};
        use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};

        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
            .map_err(|_| "could not create a keyboard event source".to_string())?;
        let down = CGEvent::new_keyboard_event(source.clone(), 8, true)
            .map_err(|_| "could not create Command-C key-down event".to_string())?;
        let up = CGEvent::new_keyboard_event(source, 8, false)
            .map_err(|_| "could not create Command-C key-up event".to_string())?;
        down.set_flags(CGEventFlags::CGEventFlagCommand);
        up.set_flags(CGEventFlags::CGEventFlagCommand);
        down.post(CGEventTapLocation::HID);
        std::thread::sleep(Duration::from_millis(3));
        up.post(CGEventTapLocation::HID);
        std::thread::sleep(Duration::from_millis(150));
    }
    read_clipboard()
}

fn read_clipboard() -> Result<String, String> {
    let output = Command::new("pbpaste")
        .output()
        .map_err(|error| format!("could not read the clipboard: {error}"))?;
    if !output.status.success() {
        return Err("could not read the clipboard".into());
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if text.is_empty() {
        return Err("no text is selected".into());
    }
    Ok(text)
}

fn write_clipboard(text: &str) -> Result<(), String> {
    let mut child = Command::new("pbcopy")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not write the clipboard: {error}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(text.as_bytes())
            .map_err(|error| format!("could not write the clipboard: {error}"))?;
    }
    let status = child
        .wait()
        .map_err(|error| format!("could not finish writing the clipboard: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err("pbcopy exited unsuccessfully".into())
    }
}

/// Run the AppKit pasteboard promise helper when it is installed.  The helper
/// snapshots every pasteboard item, restores it after a read receipt, and leaves
/// the transcript in place when no target application reads it.
#[cfg(target_os = "macos")]
fn paste_with_native_helper(text: &str) -> Result<Option<String>, String> {
    let helper = helper_path("quoth-pasteboard");
    if !helper.is_file() {
        return Ok(None);
    }
    let mut child = Command::new(helper)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not run pasteboard helper: {error}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(text.as_bytes())
            .map_err(|error| format!("could not write pasteboard helper input: {error}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|error| format!("could not finish pasteboard helper: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "pasteboard helper failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let message = String::from_utf8_lossy(&output.stdout)
        .lines()
        .last()
        .filter(|line| !line.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| "Transcript copied and paste command sent.".into());
    Ok(Some(message))
}

#[cfg(target_os = "macos")]
fn paste_clipboard() -> Result<(), String> {
    let output = Command::new("osascript")
        .args([
            "-e",
            "tell application \"System Events\" to keystroke \"v\" using command down",
        ])
        .output()
        .map_err(|error| format!("could not send paste command: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "paste command failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

#[cfg(not(target_os = "macos"))]
fn paste_clipboard() -> Result<(), String> {
    Ok(())
}

/// A small embedded waveform avoids adding an image dependency just for the
/// tray icon; the bundle's AppIcon.icns remains the application icon.
fn tray_icon() -> tauri::image::Image<'static> {
    let mut rgba = vec![0_u8; 32 * 32 * 4];
    for (x, y, height) in [
        (7, 16, 5),
        (12, 16, 11),
        (17, 16, 8),
        (22, 16, 13),
        (27, 16, 6),
    ] {
        for offset in 0..height {
            let y = y - height / 2 + offset;
            let index = (y * 32 + x) * 4;
            rgba[index] = 255;
            rgba[index + 1] = 255;
            rgba[index + 2] = 255;
            rgba[index + 3] = 255;
        }
    }
    tauri::image::Image::new_owned(rgba, 32, 32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_resume_keeps_the_same_request_and_generation() {
        let cancel = CancellationToken::new();
        let mut state = TtsState {
            cancel: Some(cancel.clone()),
            generation: 42,
            active: true,
            ..TtsState::default()
        };

        assert_eq!(state.toggle_pause(), Some(true));
        assert!(state.paused);
        assert!(cancel.is_paused());
        assert!(!cancel.is_cancelled());
        assert!(state.active);
        assert_eq!(state.generation, 42);

        assert_eq!(state.toggle_pause(), Some(false));
        assert!(!state.paused);
        assert!(!cancel.is_paused());
        assert!(!cancel.is_cancelled());
        assert!(state.active);
        assert_eq!(state.generation, 42);
    }

    #[test]
    fn pause_is_ignored_when_nothing_is_active() {
        let mut state = TtsState::default();
        assert_eq!(state.toggle_pause(), None);
        assert!(!state.paused);
    }

    #[test]
    fn speech_speed_selection_tracks_the_configured_value() {
        assert!(speed_is_selected(1.25, 1.25));
        assert!(speed_is_selected(1.25 + f64::EPSILON, 1.25));
        assert!(!speed_is_selected(1.25, 1.0));
        assert!(!speed_is_selected(f64::NAN, 1.0));
    }

    #[test]
    fn reads_the_version_patched_into_the_running_bundle() {
        let contents = "<plist><dict><key>CFBundleShortVersionString</key><string>2.4.0</string><key>CFBundleVersion</key><string>2.4.0-build</string></dict></plist>";
        assert_eq!(
            plist_string(contents, "CFBundleShortVersionString").as_deref(),
            Some("2.4.0")
        );
        assert_eq!(
            plist_string(contents, "CFBundleVersion").as_deref(),
            Some("2.4.0-build")
        );
        assert_eq!(plist_string(contents, "Missing"), None);
    }

    fn recording_state(generation: u64) -> DictationState {
        let mut state = DictationState {
            generation,
            recording: true,
            ..DictationState::default()
        };
        state.buffer = TranscriptBuffer::new("Existing");
        state.buffer.begin();
        state.buffer.update_live("provisional", "");
        state
    }

    #[test]
    fn dictation_final_is_generation_scoped_and_idempotent() {
        let mut state = recording_state(7);
        assert_eq!(state.finish_event(6, "stale"), None);
        assert_eq!(state.buffer.text(), "Existing provisional");

        assert_eq!(
            state.finish_event(7, "Final words"),
            Some("Existing Final words".into())
        );
        assert!(!state.recording);
        assert_eq!(state.finish_event(7, "duplicate"), None);
        assert_eq!(state.buffer.text(), "Existing Final words");
    }

    #[test]
    fn dictation_error_and_cancel_discard_only_provisional_text() {
        let mut error_state = recording_state(9);
        assert_eq!(
            error_state.error_event(9, "failed"),
            Some("Existing".into())
        );
        assert!(!error_state.recording);
        assert_eq!(error_state.buffer.text(), "Existing");

        let mut cancel_state = recording_state(9);
        assert_eq!(cancel_state.cancel_event(9), Some("Existing".into()));
        assert!(!cancel_state.recording);
        assert_eq!(cancel_state.buffer.text(), "Existing");
    }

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
            speak: "control+option+s".into(),
            pause: "control+option+s".into(),
            dictate: "control+option+d".into(),
        };
        assert!(duplicate.parse().is_err());
    }
}
