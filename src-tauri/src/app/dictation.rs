//! The dictation panel's commands and the recording they control.
//!
//! Commands that wait for a model, a helper, or the target app are marked
//! `async`: Tauri otherwise runs them on the main thread, which would freeze the
//! panel and the menu bar until they finish.

use super::{clipboard, lock, panel, settings, AppState};
use crate::config::{helper_path, venv_python, Config};
use crate::dictation::{DictationRequest, DictationSession, SessionEvent};
use crate::transcript::TranscriptBuffer;
use serde::Serialize;
use serde_json::json;
use std::process::Command;
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Emitter, Manager, State, Wry};

#[derive(Clone, Debug, Serialize)]
pub(super) struct DictationResult {
    text: String,
    message: String,
    generation: u64,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct ActionResult {
    message: String,
}

#[derive(Default)]
pub(super) struct DictationState {
    buffer: TranscriptBuffer,
    /// Present from the start of a recording until its final text arrives.
    session: Option<DictationSession>,
    /// Identifies a recording, so late events from an earlier one are ignored.
    generation: u64,
    /// Key code of the dictation hotkey while it is held down.
    pub(super) held_key: Option<u16>,
    /// A hotkey start the panel has not answered yet.
    pending_request: Option<u64>,
    /// Identifies the latest attempt to start. Starting can wait for the
    /// microphone prompt, and must not go ahead if the panel was closed, the
    /// hotkey released, or another start made in the meantime.
    attempt: u64,
}

impl DictationState {
    fn is_recording(&self) -> bool {
        self.session.is_some()
    }

    fn accepts(&self, generation: u64) -> bool {
        self.is_recording() && self.generation == generation
    }

    /// Register a hotkey start, unless a recording is already running.
    pub(super) fn request_hotkey_start(&mut self) -> Option<u64> {
        if self.is_recording() {
            return None;
        }
        self.pending_request = Some(self.begin_attempt());
        self.pending_request
    }

    fn begin_attempt(&mut self) -> u64 {
        self.withdraw_start();
        self.attempt
    }

    /// Stop any start that has not become a recording yet.
    pub(super) fn withdraw_start(&mut self) {
        self.pending_request = None;
        self.attempt = self.attempt.wrapping_add(1);
    }

    /// End a recording, apply its outcome to the transcript, and return the
    /// full text. Returns `None` if that recording has already ended.
    fn end(
        &mut self,
        generation: u64,
        outcome: impl FnOnce(&mut TranscriptBuffer),
    ) -> Option<(DictationSession, String)> {
        if !self.accepts(generation) {
            return None;
        }
        let session = self.session.take()?;
        outcome(&mut self.buffer);
        Some((session, self.buffer.text()))
    }

    fn result(&self, message: impl Into<String>) -> DictationResult {
        DictationResult {
            text: self.buffer.text(),
            message: message.into(),
            generation: self.generation,
        }
    }
}

#[tauri::command]
pub(super) fn get_dictation_text(state: State<'_, AppState>) -> String {
    lock(&state.dictation).buffer.text()
}

/// A hotkey can be pressed before the panel has installed its listeners, so the
/// panel asks for a waiting request when it is ready. Starting consumes it.
#[tauri::command]
pub(super) fn get_dictation_hotkey_request(state: State<'_, AppState>) -> Option<u64> {
    lock(&state.dictation).pending_request
}

#[tauri::command(async)]
pub(super) fn dictation_hotkey_start(
    text: String,
    request: u64,
    app: AppHandle,
) -> Result<(), String> {
    start_from_hotkey(&app, request, Some(text))
}

#[tauri::command(async)]
pub(super) fn dictation_start(
    model: String,
    language: String,
    clean_fillers: bool,
    text: String,
    app: AppHandle,
) -> Result<DictationResult, String> {
    let attempt = lock(&app.state::<AppState>().dictation).begin_attempt();
    start(&app, (model, language, clean_fillers), text, attempt)?
        .ok_or_else(|| "the recording was cancelled before it started".into())
}

#[tauri::command(async)]
pub(super) fn dictation_stop(app: AppHandle) -> Result<DictationResult, String> {
    stop(&app)
}

#[tauri::command]
pub(super) fn dictation_cancel(app: AppHandle) -> DictationResult {
    cancel(&app)
}

#[tauri::command(async)]
pub(super) fn dictation_clean(
    text: String,
    state: State<'_, AppState>,
) -> Result<DictationResult, String> {
    let cleaned = clean_transcript(&text, &state.config())?;
    let mut dictation = lock(&state.dictation);
    if dictation.is_recording() {
        return Err("cannot clean a transcript while dictation is active".into());
    }
    dictation.buffer = TranscriptBuffer::new(cleaned);
    Ok(dictation.result("Transcript cleaned."))
}

#[tauri::command]
pub(super) fn dictation_set_text(text: String, state: State<'_, AppState>) -> Result<(), String> {
    let mut dictation = lock(&state.dictation);
    if dictation.is_recording() {
        return Err("cannot edit a transcript while dictation is active".into());
    }
    dictation.buffer = TranscriptBuffer::new(text);
    Ok(())
}

#[tauri::command(async)]
pub(super) fn copy_and_close(text: String, app: AppHandle) -> Result<ActionResult, String> {
    if text.trim().is_empty() {
        return Err("cannot copy an empty transcript".into());
    }
    clipboard::write(&text)?;
    dismiss(&app);
    // Reopening the panel shows what was copied.
    lock(&app.state::<AppState>().dictation).buffer = TranscriptBuffer::new(text);
    Ok(ActionResult {
        message: "Copied to the clipboard.".into(),
    })
}

#[tauri::command(async)]
pub(super) fn paste_text(text: String, app: AppHandle) -> Result<ActionResult, String> {
    if text.trim().is_empty() {
        return Err("cannot paste an empty transcript".into());
    }
    clipboard::paste(&app, &text).map(|message| ActionResult { message })
}

#[tauri::command]
pub(super) fn dismiss_panel(app: AppHandle) {
    dismiss(&app);
}

/// Hide the panel. A recording is cancelled, because an invisible panel must
/// never leave the microphone on. Text that was already there is kept.
pub(super) fn dismiss(app: &AppHandle<Wry>) {
    cancel(app);
    app.state::<AppState>()
        .hotkeys_editing
        .store(false, Ordering::Release);
    panel::hide(app);
    let _ = app.emit("panel_dismissed", ());
}

pub(super) fn start_from_hotkey(
    app: &AppHandle<Wry>,
    request: u64,
    text: Option<String>,
) -> Result<(), String> {
    settings::reload(app);
    let state = app.state::<AppState>();
    let config = state.config();
    let text = {
        let mut dictation = lock(&state.dictation);
        if dictation.pending_request != Some(request) {
            return Ok(());
        }
        // The request number is also its attempt number.
        dictation.pending_request = None;
        text.unwrap_or_else(|| dictation.buffer.text())
    };
    let options = (config.stt_model, config.stt_language, config.stt_cleanup);
    start(app, options, text, request).map(|_| ())
}

/// Start recording. Returns `None` if the attempt was withdrawn while waiting
/// for the microphone.
fn start(
    app: &AppHandle<Wry>,
    (model, language, clean_fillers): (String, String, bool),
    text: String,
    attempt: u64,
) -> Result<Option<DictationResult>, String> {
    crate::dictation::validate_environment()?;
    let state = app.state::<AppState>();
    // AI cleanup belongs to the saved settings, not the panel's copy, so a menu
    // change made while the panel is open applies here too.
    let config = state.config();
    let mut dictation = lock(&state.dictation);
    if dictation.is_recording() {
        return Err("a dictation is already active".into());
    }
    if dictation.attempt != attempt {
        return Ok(None);
    }
    dictation.generation = dictation.generation.wrapping_add(1);
    let generation = dictation.generation;
    let request = DictationRequest {
        model,
        language,
        clean_fillers,
        ai_cleanup: config.stt_ai_cleanup,
        cleanup_model: config.stt_cleanup_model,
    };
    let handle = app.clone();
    // The lock is held until the session is stored, so its first event cannot
    // be handled before this recording is registered.
    let session = crate::dictation::spawn(request, move |event| {
        handle_event(&handle, generation, event);
    })?;
    // The panel's text is the base that this recording appends to.
    dictation.buffer = TranscriptBuffer::new(text);
    dictation.session = Some(session);
    let result = DictationResult {
        text: String::new(),
        message: "Starting microphone and transcription…".into(),
        generation,
    };
    // Sent before unlocking, so it cannot arrive after the first live words.
    let transcript = dictation.buffer.text();
    emit_status(app, true, generation, &result.message, &transcript);
    drop(dictation);
    Ok(Some(result))
}

/// Finish the recording and wait for the complete transcript.
pub(super) fn stop(app: &AppHandle<Wry>) -> Result<DictationResult, String> {
    let state = app.state::<AppState>();
    let (session, generation) = {
        let dictation = lock(&state.dictation);
        let Some(session) = dictation.session.clone() else {
            return Ok(dictation.result("No active recording."));
        };
        (session, dictation.generation)
    };
    let outcome = session.stop().and_then(|()| session.wait_for_final());
    match outcome {
        Ok(text) => {
            let dictation = lock(&state.dictation);
            if dictation.generation != generation {
                return Err("dictation was cancelled".into());
            }
            // The final event already added the new words to the transcript.
            Ok(dictation.result(completion_message(&text)))
        }
        Err(error) => {
            // Covers a timeout, where the session itself reports nothing.
            fail(app, generation, &error);
            Err(error)
        }
    }
}

fn cancel(app: &AppHandle<Wry>) -> DictationResult {
    let state = app.state::<AppState>();
    let mut dictation = lock(&state.dictation);
    dictation.withdraw_start();
    let generation = dictation.generation;
    let Some((session, transcript)) = dictation.end(generation, TranscriptBuffer::cancel) else {
        return dictation.result("No active recording.");
    };
    let result = dictation.result("Recording cancelled.");
    // Tells a `stop` that is waiting for this recording that it was cancelled.
    dictation.generation = generation.wrapping_add(1);
    drop(dictation);
    let _ = session.cancel();
    emit_status(app, false, generation, &result.message, &transcript);
    result
}

fn fail(app: &AppHandle<Wry>, generation: u64, message: &str) {
    let ended = lock(&app.state::<AppState>().dictation).end(generation, TranscriptBuffer::cancel);
    if let Some((session, transcript)) = ended {
        let _ = session.cancel();
        let _ = app.emit(
            "dictation_error",
            json!({ "message": message, "generation": generation, "transcript": transcript }),
        );
    }
}

fn handle_event(app: &AppHandle<Wry>, generation: u64, event: SessionEvent) {
    let state = app.state::<AppState>();
    match event {
        SessionEvent::Status(message) => {
            let transcript = {
                let dictation = lock(&state.dictation);
                if !dictation.accepts(generation) {
                    return;
                }
                dictation.buffer.text()
            };
            emit_status(app, true, generation, &message, &transcript);
        }
        SessionEvent::Partial { stable, tentative } => {
            let transcript = {
                let mut dictation = lock(&state.dictation);
                if !dictation.accepts(generation) {
                    return;
                }
                dictation.buffer.update_live(&stable, &tentative);
                dictation.buffer.text()
            };
            let _ = app.emit(
                "dictation_partial",
                json!({ "generation": generation, "text": transcript }),
            );
        }
        SessionEvent::Final { text } => {
            let ended = lock(&state.dictation).end(generation, |buffer| buffer.finish(&text));
            if let Some((_, transcript)) = ended {
                let _ = app.emit(
                    "dictation_final",
                    json!({
                        "generation": generation,
                        "transcript": transcript,
                        "message": completion_message(&text),
                    }),
                );
            }
        }
        SessionEvent::Error(message) => fail(app, generation, &message),
        SessionEvent::Cancelled => {
            let ended = lock(&state.dictation).end(generation, TranscriptBuffer::cancel);
            if let Some((_, transcript)) = ended {
                emit_status(app, false, generation, "Recording cancelled.", &transcript);
            }
        }
    }
}

/// Report a problem that is not tied to a recording.
pub(super) fn report_error(app: &AppHandle<Wry>, message: &str) {
    let _ = app.emit("dictation_error", json!({ "message": message }));
}

fn emit_status(
    app: &AppHandle<Wry>,
    active: bool,
    generation: u64,
    message: &str,
    transcript: &str,
) {
    let _ = app.emit(
        "dictation_status",
        json!({
            "active": active,
            "generation": generation,
            "message": message,
            "transcript": transcript,
        }),
    );
}

fn completion_message(text: &str) -> &'static str {
    if text.trim().is_empty() {
        "No speech detected."
    } else {
        "Transcription complete."
    }
}

fn clean_transcript(text: &str, config: &Config) -> Result<String, String> {
    let python = venv_python();
    let script = helper_path("stt_clean.py");
    if !python.is_file() || !script.is_file() {
        return Err("Dictation is not installed. Choose Install Local TTS… from the menu.".into());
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

#[cfg(test)]
mod tests {
    use super::*;

    fn recording(generation: u64) -> DictationState {
        let mut state = DictationState {
            buffer: TranscriptBuffer::new("Existing"),
            session: Some(DictationSession::disconnected()),
            generation,
            ..DictationState::default()
        };
        state.buffer.update_live("provisional", "");
        state
    }

    #[test]
    fn a_final_transcript_is_applied_once_and_only_to_its_own_recording() {
        let mut state = recording(7);
        let finish = |state: &mut DictationState, generation, text: &str| {
            state
                .end(generation, |buffer| buffer.finish(text))
                .map(|(_, transcript)| transcript)
        };
        assert_eq!(finish(&mut state, 6, "stale"), None);
        assert_eq!(state.buffer.text(), "Existing provisional");
        assert_eq!(
            finish(&mut state, 7, "Final words").as_deref(),
            Some("Existing Final words")
        );
        assert!(!state.is_recording());
        assert_eq!(finish(&mut state, 7, "duplicate"), None);
        assert_eq!(state.buffer.text(), "Existing Final words");
    }

    #[test]
    fn cancelling_discards_only_the_provisional_text() {
        let mut state = recording(9);
        assert!(state.end(9, TranscriptBuffer::cancel).is_some());
        assert_eq!(state.buffer.text(), "Existing");
    }

    #[test]
    fn a_hotkey_request_is_refused_while_recording() {
        assert_eq!(recording(1).request_hotkey_start(), None);
    }

    #[test]
    fn closing_releasing_or_restarting_withdraws_an_earlier_start() {
        let mut state = DictationState::default();
        let first = state.request_hotkey_start().unwrap();
        assert_eq!(state.attempt, first);

        let second = state.request_hotkey_start().unwrap();
        assert_ne!(state.attempt, first);
        assert_eq!(state.pending_request, Some(second));

        state.withdraw_start();
        assert_ne!(state.attempt, second);
        assert_eq!(state.pending_request, None);
    }
}
