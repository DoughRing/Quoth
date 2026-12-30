use crate::config::{helper_path, venv_python, Config};
use crate::dictation::{DictationRequest, DictationSession, SessionEvent};
use crate::hotkey_tap::{self, HotkeyEvent};
use crate::hotkeys::Hotkey;
use crate::preprocess::PreprocessPipeline;
use crate::transcript::TranscriptBuffer;
use crate::tts::{CancellationToken, HttpProvider, ProviderRegistry, TtsAudio, TtsRequest};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::menu::{Menu, MenuBuilder, SubmenuBuilder};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder, Wry};

const DICTATION_WINDOW: &str = "dictation";
const TRAY_ID: &str = "quoth-tray";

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

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DictationResult {
    text: String,
    message: String,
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
}

#[derive(Default)]
struct TtsState {
    cancel: Option<CancellationToken>,
    generation: u64,
    active: bool,
    paused: bool,
    installing: bool,
}

/// State shared by invoke commands and native menu callbacks.
pub struct AppState {
    config: Mutex<Config>,
    dictation: Mutex<DictationState>,
    tts: Mutex<TtsState>,
}

impl AppState {
    fn new() -> Self {
        let config = Config::load();
        Self {
            config: Mutex::new(config),
            dictation: Mutex::new(DictationState::default()),
            tts: Mutex::new(TtsState::default()),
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
            get_dictation_text,
            dictation_start,
            dictation_stop,
            dictation_cancel,
            dictation_clean,
            copy_and_close,
            paste_text
        ])
        .setup(|app| {
            let handle = app.handle();
            let menu = build_tray_menu(handle)?;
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
fn save_settings(settings: Settings, state: State<'_, AppState>) -> Result<(), String> {
    if settings.model.trim().is_empty() {
        return Err("transcription model cannot be empty".into());
    }
    if settings.language.trim().is_empty() {
        return Err("dictation language cannot be empty".into());
    }
    let hotkey = Hotkey::parse(&settings.hotkey)
        .map_err(|error| format!("invalid dictation hotkey: {error}"))?;

    let mut config = state
        .config
        .lock()
        .map_err(|_| "settings lock is poisoned".to_string())?;
    config.stt_model = settings.model;
    config.stt_language = settings.language;
    config.stt_cleanup = settings.clean_fillers;
    config.hotkeys.dictate = hotkey;
    config.save().map_err(|error| error.to_string())
}

#[tauri::command]
fn get_dictation_text(state: State<'_, AppState>) -> Result<String, String> {
    let dictation = state
        .dictation
        .lock()
        .map_err(|_| "dictation lock is poisoned".to_string())?;
    Ok(dictation.buffer.text())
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
    )
}

#[tauri::command]
fn dictation_stop(app: AppHandle) -> Result<DictationResult, String> {
    stop_dictation(&app)
}

#[tauri::command]
fn dictation_cancel(app: AppHandle) -> Result<(), String> {
    cancel_dictation(&app)
}

fn start_dictation(
    app: &AppHandle<Wry>,
    model: String,
    language: String,
    clean_fillers: bool,
    text: String,
) -> Result<DictationResult, String> {
    if let Err(error) = crate::dictation::validate_environment() {
        let _ = app.emit("dictation_error", error.clone());
        return Err(error);
    }
    let state = app.state::<AppState>();
    let mut dictation = state
        .dictation
        .lock()
        .map_err(|_| "dictation lock is poisoned".to_string())?;
    if dictation.recording || dictation.session.is_some() {
        return Err("a dictation is already active".into());
    }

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
    };
    let app_handle = app.clone();
    match crate::dictation::spawn(request, move |event| {
        handle_dictation_event(app_handle.clone(), generation, event);
    }) {
        Ok(session) => {
            dictation.session = Some(session);
            Ok(DictationResult {
                text: String::new(),
                message: "Recording started · starting microphone and transcription…".into(),
            })
        }
        Err(error) => {
            dictation.generation = dictation.generation.wrapping_add(1);
            dictation.recording = false;
            dictation.buffer.error(error.clone());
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
        if !dictation.recording {
            return Ok(DictationResult {
                text: String::new(),
                message: "No active recording.".into(),
            });
        }
        let session = dictation
            .session
            .clone()
            .ok_or_else(|| "the transcription session is unavailable".to_string())?;
        (session, dictation.generation)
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
            })
        }
        Err(error) => {
            abort_dictation(app, generation, &error);
            Err(error)
        }
    }
}

fn cancel_dictation(app: &AppHandle<Wry>) -> Result<(), String> {
    let state = app.state::<AppState>();
    let session = {
        let mut dictation = state
            .dictation
            .lock()
            .map_err(|_| "dictation lock is poisoned".to_string())?;
        dictation.generation = dictation.generation.wrapping_add(1);
        dictation.recording = false;
        dictation.buffer.cancel_dictation();
        dictation.session.take()
    };
    if let Some(session) = session {
        let _ = session.cancel();
    }
    let _ = app.emit(
        "dictation_status",
        serde_json::json!({ "active": false, "message": "Recording cancelled." }),
    );
    Ok(())
}

fn abort_dictation(app: &AppHandle<Wry>, generation: u64, message: &str) {
    let state = app.state::<AppState>();
    let session = {
        let Ok(mut dictation) = state.dictation.lock() else {
            return;
        };
        if dictation.generation != generation || dictation.session.is_none() {
            return;
        }
        dictation.generation = dictation.generation.wrapping_add(1);
        dictation.recording = false;
        dictation.buffer.error(message);
        dictation.session.take()
    };
    if let Some(session) = session {
        let _ = session.cancel();
    }
    let _ = app.emit("dictation_error", message);
    let _ = app.emit(
        "dictation_status",
        serde_json::json!({ "active": false, "message": message }),
    );
}

fn handle_dictation_event(app: AppHandle<Wry>, generation: u64, event: SessionEvent) {
    match event {
        SessionEvent::Status(message) => {
            let _ = app.emit(
                "dictation_status",
                serde_json::json!({ "active": true, "message": message }),
            );
        }
        SessionEvent::Partial { stable, tentative } => {
            let state = app.state::<AppState>();
            let transcript = {
                let Ok(mut dictation) = state.dictation.lock() else {
                    return;
                };
                if dictation.generation != generation || !dictation.recording {
                    return;
                }
                dictation.buffer.update_live(&stable, &tentative);
                dictation.buffer.text()
            };
            let _ = app.emit(
                "dictation_partial",
                serde_json::json!({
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
                if dictation.generation != generation {
                    return;
                }
                dictation.buffer.finish_recording(&text);
                dictation.recording = false;
                dictation.session = None;
                dictation.buffer.text()
            };
            let message = if text.trim().is_empty() {
                "No speech detected."
            } else {
                "Transcription complete."
            };
            let _ = app.emit(
                "dictation_final",
                serde_json::json!({
                    "text": text,
                    "transcript": transcript,
                    "message": message,
                }),
            );
            let _ = app.emit(
                "dictation_status",
                serde_json::json!({ "active": false, "message": message }),
            );
        }
        SessionEvent::Error(message) => {
            let state = app.state::<AppState>();
            let transcript = {
                let Ok(mut dictation) = state.dictation.lock() else {
                    return;
                };
                if dictation.generation != generation {
                    return;
                }
                dictation.buffer.error(message.clone());
                dictation.recording = false;
                dictation.session = None;
                dictation.buffer.text()
            };
            let _ = app.emit("dictation_error", message.clone());
            let _ = app.emit(
                "dictation_status",
                serde_json::json!({ "active": false, "message": message }),
            );
            let _ = app.emit(
                "dictation_partial",
                serde_json::json!({
                    "text": transcript,
                    "stable": "",
                    "tentative": "",
                }),
            );
        }
        SessionEvent::Cancelled => {
            let state = app.state::<AppState>();
            if let Ok(mut dictation) = state.dictation.lock() {
                if dictation.generation == generation {
                    dictation.recording = false;
                    dictation.session = None;
                    dictation.buffer.cancel_dictation();
                }
            }
            let _ = app.emit(
                "dictation_status",
                serde_json::json!({ "active": false, "message": "Recording cancelled." }),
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
    Ok(DictationResult {
        text: cleaned,
        message: "Transcript cleaned.".into(),
    })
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
    let model = SubmenuBuilder::new(app, "Model")
        .text("model-parakeet-v3", "Parakeet v3")
        .text("model-parakeet-v2", "Parakeet v2")
        .text("model-whisper-large-v3", "Whisper large-v3")
        .text("model-whisper-large-v3-turbo", "Whisper large-v3-turbo")
        .build()?;
    let language = SubmenuBuilder::new(app, "Language")
        .text("language-en", "English")
        .text("language-auto", "Auto-detect (Whisper)")
        .build()?;
    let dictation = SubmenuBuilder::new(app, "Dictation")
        .text("dictate", "Dictate…")
        .separator()
        .item(&model)
        .item(&language)
        .separator()
        .text("dictation-cleanup", "Deterministic Cleanup")
        .text("dictation-ai-cleanup", "Dictation AI Cleanup")
        .build()?;

    let speed = SubmenuBuilder::new(app, "Speech Speed")
        .text("speed-0.5", "0.5×")
        .text("speed-0.75", "0.75×")
        .text("speed-0.9", "0.9×")
        .text("speed-1", "1×")
        .text("speed-1.1", "1.1×")
        .text("speed-1.25", "1.25×")
        .text("speed-1.5", "1.5×")
        .text("speed-2", "2×")
        .build()?;
    let text_to_speech = SubmenuBuilder::new(app, "Text to Speech")
        .text("read-selection", "Read Selection")
        .text("stop-speaking", "Stop Speaking")
        .separator()
        .item(&speed)
        .separator()
        .text("install-local-tts", "Install Local TTS…")
        .text("voice-mixer", "Voice Mixer…")
        .text("sentence-pause", "Sentence Pause…")
        .build()?;

    MenuBuilder::new(app)
        .item(&dictation)
        .item(&text_to_speech)
        .separator()
        .text("hotkeys", "Hotkeys…")
        .separator()
        .text("quit", "Quit")
        .build()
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

fn update_config(app: &AppHandle<Wry>, update: impl FnOnce(&mut Config)) {
    let state = app.state::<AppState>();
    if let Ok(mut config) = state.config.lock() {
        update(&mut config);
        if let Err(error) = config.save() {
            let _ = app.emit("settings_error", error.to_string());
        }
    };
}

fn open_hotkeys(app: &AppHandle<Wry>) {
    if let Err(error) = show_dictation_window(app) {
        let _ = app.emit("dictation_error", error);
        return;
    }
    let state = app.state::<AppState>();
    match state.config.lock() {
        Ok(config) => {
            let _ = app.emit(
                "hotkeys_requested",
                serde_json::json!({
                    "speak": config.hotkeys.speak.to_config_string(),
                    "pause": config.hotkeys.pause.to_config_string(),
                    "dictate": config.hotkeys.dictate.to_config_string(),
                }),
            );
        }
        Err(_) => {
            let _ = app.emit("settings_error", "settings lock is poisoned");
        }
    };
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
    let provider_id = config.tts.provider_id.clone();
    let mut registry = ProviderRegistry::new();
    if provider_id.eq_ignore_ascii_case("http") {
        let http = HttpProvider::from_app_config(&config).map_err(|error| error.to_string())?;
        registry.register("http", http);
    }
    registry.set_default(provider_id.clone());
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
    let app_handle = app.clone();
    drop(tauri::async_runtime::spawn_blocking(move || {
        let result = (|| -> Result<(), String> {
            let normalized = PreprocessPipeline::from_environment()
                .preprocess(&request.text, &request.language)
                .map_err(|error| error.to_string())?;
            let mut request = request.clone();
            request.text = normalized;
            let audio = registry
                .synthesize(Some(&provider_id), &request, &cancel)
                .map_err(|error| error.to_string())?;
            play_audio(&audio, &cancel)
        })();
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
        if !tts.active {
            return;
        }
        let paused = tts.paused;
        if !paused {
            tts.generation = tts.generation.wrapping_add(1);
            if let Some(cancel) = tts.cancel.take() {
                cancel.cancel();
            }
            tts.paused = true;
        }
        paused
    };
    if paused {
        if let Err(error) = start_read_aloud(app) {
            let _ = app.emit(
                "tts_status",
                serde_json::json!({ "active": false, "message": error }),
            );
        } else {
            let _ = app.emit(
                "tts_status",
                serde_json::json!({ "active": true, "paused": false, "message": "Resumed reading." }),
            );
        }
    } else {
        let _ = app.emit(
            "tts_status",
            serde_json::json!({ "active": true, "paused": true, "message": "Paused reading." }),
        );
    }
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
            dictation.hotkey_held = true;
            dictation.hotkey_key_code = Some(event.key_code);
            consume = true;
            if !event.autorepeat {
                action = Some(HotkeyAction::DictateDown);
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

    if action.is_none() && event.key_down && hotkeys.speak.matches(event.key_code, event.modifiers)
    {
        consume = true;
        if !event.autorepeat {
            action = Some(HotkeyAction::Speak);
        }
    }
    if action.is_none() && event.key_down && hotkeys.pause.matches(event.key_code, event.modifiers)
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
        let app_handle = app.clone();
        let spawned = std::thread::Builder::new()
            .name("quoth-hotkey-action".into())
            .spawn(move || match action {
                HotkeyAction::Speak => toggle_read_aloud(&app_handle),
                HotkeyAction::Pause => toggle_pause(&app_handle),
                HotkeyAction::DictateDown => dictation_hotkey_down(&app_handle),
                HotkeyAction::DictateUp => dictation_hotkey_up(&app_handle),
            });
        if let Err(error) = spawned {
            let _ = app.emit("hotkey_error", error.to_string());
        }
    }
    consume
}

fn dictation_hotkey_down(app: &AppHandle<Wry>) {
    if let Err(error) = show_dictation_window(app) {
        let _ = app.emit("dictation_error", error);
        return;
    }
    let state = app.state::<AppState>();
    let (model, language, clean_fillers, text) = {
        let config = match state.config.lock() {
            Ok(config) => config.clone(),
            Err(_) => return,
        };
        let dictation = match state.dictation.lock() {
            Ok(dictation) => dictation,
            Err(_) => return,
        };
        if dictation.recording {
            return;
        }
        (
            config.stt_model,
            config.stt_language,
            config.stt_cleanup,
            dictation.buffer.text(),
        )
    };
    if let Err(error) = start_dictation(app, model, language, clean_fillers, text) {
        let _ = app.emit("dictation_error", error);
    }
}

fn dictation_hotkey_up(app: &AppHandle<Wry>) {
    match stop_dictation(app) {
        Ok(result) => {
            let _ = app.emit("dictation_final", result);
        }
        Err(error) => {
            let _ = app.emit("dictation_error", error);
        }
    }
}

fn play_audio(audio: &TtsAudio, cancel: &CancellationToken) -> Result<(), String> {
    play_audio_native(audio, cancel)
}

#[cfg(target_os = "macos")]
fn play_audio_native(audio: &TtsAudio, cancel: &CancellationToken) -> Result<(), String> {
    if cancel.is_cancelled() {
        return Err("cancelled".into());
    }
    let extension = audio
        .format
        .chars()
        .take_while(|character| character.is_ascii_alphanumeric())
        .collect::<String>();
    let extension = if extension.is_empty() {
        "audio"
    } else {
        &extension
    };
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "quoth-tts-{}-{nonce}.{extension}",
        std::process::id()
    ));
    std::fs::write(&path, audio.bytes()).map_err(|error| error.to_string())?;
    let mut child = Command::new("afplay")
        .arg(&path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|error| format!("could not start audio playback: {error}"))?;
    let result = loop {
        if cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            break Err("cancelled".to_string());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                break if status.success() {
                    Ok(())
                } else {
                    Err(format!("afplay exited with {status}"))
                };
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(format!("audio playback failed: {error}"));
            }
        }
    };
    let _ = std::fs::remove_file(path);
    result
}

#[cfg(not(target_os = "macos"))]
fn play_audio_native(_audio: &TtsAudio, _cancel: &CancellationToken) -> Result<(), String> {
    Err("native audio playback is only available on macOS".into())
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
