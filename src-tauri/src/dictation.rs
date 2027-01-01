//! Dictation session lifecycle and the newline-delimited STT socket protocol.
//!
//! A session owns its socket, microphone stream, and worker thread. Tauri
//! commands only send Stop/Cancel messages and wait for the final result, so
//! audio callbacks and partial responses never run on the event-tap thread.

use crate::config::{data_dir, helper_path, venv_python};
use crate::microphone::{CaptureEvent, Microphone};
use base64::Engine as _;
use serde_json::{json, Value};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const SOCKET_READ_TIMEOUT: Duration = Duration::from_millis(10);
const FINAL_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone, Debug)]
pub struct DictationRequest {
    pub model: String,
    pub language: String,
    pub clean_fillers: bool,
    pub ai_cleanup: bool,
    pub cleanup_model: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionEvent {
    Status(String),
    Partial { stable: String, tentative: String },
    Final { text: String },
    Cancelled,
    Error(String),
}

#[derive(Clone)]
pub struct DictationSession {
    commands: Sender<SessionInput>,
    completion: Arc<Completion>,
}

#[derive(Clone, Copy, Debug)]
enum SessionInput {
    Stop,
    Cancel,
}

struct Completion {
    result: Mutex<Option<Result<String, String>>>,
    changed: Condvar,
}

impl Completion {
    fn new() -> Self {
        Self {
            result: Mutex::new(None),
            changed: Condvar::new(),
        }
    }

    fn complete(&self, result: Result<String, String>) {
        if let Ok(mut slot) = self.result.lock() {
            if slot.is_none() {
                *slot = Some(result);
                self.changed.notify_all();
            }
        }
    }
}

impl DictationSession {
    /// A session with no worker behind it, for testing state changes.
    #[cfg(test)]
    pub(crate) fn disconnected() -> Self {
        Self {
            commands: mpsc::channel().0,
            completion: Arc::new(Completion::new()),
        }
    }

    pub fn stop(&self) -> Result<(), String> {
        self.commands
            .send(SessionInput::Stop)
            .map_err(|_| "the transcription session has already ended".to_string())
    }

    pub fn cancel(&self) -> Result<(), String> {
        self.commands
            .send(SessionInput::Cancel)
            .map_err(|_| "the transcription session has already ended".to_string())
    }

    /// Wait for the final text. The caller runs this on a blocking thread;
    /// partial events are delivered independently through `SessionEvent`.
    pub fn wait(&self, timeout: Duration) -> Result<String, String> {
        let deadline = Instant::now() + timeout;
        let mut slot = self
            .completion
            .result
            .lock()
            .map_err(|_| "transcription completion lock is poisoned".to_string())?;
        while slot.is_none() {
            let now = Instant::now();
            if now >= deadline {
                return Err("Transcription timed out; the recording was cancelled.".into());
            }
            let (next, wait) = self
                .completion
                .changed
                .wait_timeout(slot, deadline.duration_since(now))
                .map_err(|_| "transcription completion lock is poisoned".to_string())?;
            slot = next;
            if wait.timed_out() && slot.is_none() {
                return Err("Transcription timed out; the recording was cancelled.".into());
            }
        }
        slot.clone().expect("completion checked above")
    }

    pub fn wait_for_final(&self) -> Result<String, String> {
        self.wait(FINAL_TIMEOUT)
    }
}

/// Check the installed helper and input device before changing panel state.
/// This makes missing dependencies a synchronous, understandable invoke error.
pub fn validate_environment() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let python = venv_python();
        let script = helper_path("stt_server.py");
        if !python.is_file() || !script.is_file() {
            return Err("STT helper is unavailable; install the local TTS/STT environment.".into());
        }
        crate::microphone::check_available()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("Native dictation is only available on macOS.".into())
    }
}

pub fn spawn<F>(request: DictationRequest, on_event: F) -> Result<DictationSession, String>
where
    F: Fn(SessionEvent) + Send + 'static,
{
    let (commands, command_rx) = mpsc::channel();
    let completion = Arc::new(Completion::new());
    let thread_completion = Arc::clone(&completion);
    std::thread::Builder::new()
        .name("quoth-dictation".into())
        .spawn(move || run_session(request, command_rx, thread_completion, on_event))
        .map_err(|error| format!("could not start dictation session: {error}"))?;
    Ok(DictationSession {
        commands,
        completion,
    })
}

fn run_session<F>(
    request: DictationRequest,
    command_rx: Receiver<SessionInput>,
    completion: Arc<Completion>,
    on_event: F,
) where
    F: Fn(SessionEvent) + Send + 'static,
{
    let outcome = run_inner(request, &command_rx, &on_event);
    match outcome {
        Ok(RunOutcome::Final(text)) => {
            on_event(SessionEvent::Final { text: text.clone() });
            completion.complete(Ok(text));
        }
        Ok(RunOutcome::Cancelled) => {
            on_event(SessionEvent::Cancelled);
            completion.complete(Err("cancelled".into()));
        }
        Err(error) => {
            on_event(SessionEvent::Error(error.clone()));
            completion.complete(Err(error));
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RunOutcome {
    Final(String),
    Cancelled,
}

fn run_inner(
    request: DictationRequest,
    command_rx: &Receiver<SessionInput>,
    on_event: &dyn Fn(SessionEvent),
) -> Result<RunOutcome, String> {
    on_event(SessionEvent::Status("Starting transcription…".into()));
    let mut socket = connect_or_spawn()?;
    send_json(
        &mut socket,
        json!({
            "cmd": "start",
            "model": request.model,
            "language": request.language,
            "clean_fillers": request.clean_fillers,
            "ai_cleanup": request.ai_cleanup,
            "cleanup_model": request.cleanup_model,
        }),
    )?;

    let (capture_tx, capture_rx) = mpsc::channel();
    let mut decoder = LineDecoder::default();
    let mut microphone: Option<Microphone> = None;
    let mut ready = false;
    let mut stop_requested = false;
    let mut stop_sent = false;
    let mut commands_closed = false;

    loop {
        loop {
            match command_rx.try_recv() {
                Ok(SessionInput::Stop) => {
                    stop_requested = true;
                    microphone.take();
                    if ready && !stop_sent {
                        send_json(&mut socket, json!({ "cmd": "stop" }))?;
                        stop_sent = true;
                        on_event(SessionEvent::Status("Transcribing…".into()));
                    }
                }
                Ok(SessionInput::Cancel) => {
                    microphone.take();
                    let _ = send_json(&mut socket, json!({ "cmd": "cancel" }));
                    return Ok(RunOutcome::Cancelled);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    commands_closed = true;
                    break;
                }
            }
        }
        if commands_closed {
            let _ = send_json(&mut socket, json!({ "cmd": "cancel" }));
            return Ok(RunOutcome::Cancelled);
        }

        loop {
            match capture_rx.try_recv() {
                Ok(CaptureEvent::Audio(chunk)) => {
                    if ready && !stop_requested {
                        let pcm = base64::engine::general_purpose::STANDARD.encode(chunk.pcm);
                        send_json(
                            &mut socket,
                            json!({
                                "cmd": "audio",
                                "pcm": pcm,
                                "sample_rate": chunk.sample_rate,
                            }),
                        )?;
                    }
                }
                Ok(CaptureEvent::Error(error)) => {
                    microphone.take();
                    let _ = send_json(&mut socket, json!({ "cmd": "cancel" }));
                    return Err(error);
                }
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
            }
        }

        let mut buffer = [0_u8; 8192];
        match socket.read(&mut buffer) {
            Ok(0) => return Err("Transcription daemon disconnected.".into()),
            Ok(count) => {
                for line in decoder.push(&buffer[..count]) {
                    let message: Value = serde_json::from_slice(&line)
                        .map_err(|error| format!("Invalid STT response: {error}"))?;
                    match message.get("type").and_then(Value::as_str) {
                        Some("ready") => {
                            ready = true;
                            if stop_requested {
                                if !stop_sent {
                                    send_json(&mut socket, json!({ "cmd": "stop" }))?;
                                    stop_sent = true;
                                    on_event(SessionEvent::Status("Transcribing…".into()));
                                }
                            } else if microphone.is_none() {
                                match Microphone::start(capture_tx.clone()) {
                                    Ok(stream) => {
                                        microphone = Some(stream);
                                        on_event(SessionEvent::Status("Listening…".into()));
                                    }
                                    Err(error) => {
                                        let _ = send_json(&mut socket, json!({ "cmd": "cancel" }));
                                        return Err(error);
                                    }
                                }
                            }
                        }
                        Some("partial") => {
                            on_event(SessionEvent::Partial {
                                stable: string_field(&message, "stable"),
                                tentative: string_field(&message, "tentative"),
                            });
                        }
                        Some("final") => {
                            return Ok(RunOutcome::Final(string_field(&message, "text")));
                        }
                        Some("cancelled") => return Ok(RunOutcome::Cancelled),
                        Some("error") => {
                            return Err(string_field(&message, "message"));
                        }
                        _ => {}
                    }
                }
            }
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(error) => return Err(format!("STT socket read failed: {error}")),
        }
        // The socket read timeout also prevents a busy loop when no audio or
        // commands are arriving. A short sleep covers the timeout-free case.
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn string_field(message: &Value, field: &str) -> String {
    message
        .get(field)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn send_json(socket: &mut UnixStream, message: Value) -> Result<(), String> {
    let mut encoded = serde_json::to_vec(&message)
        .map_err(|error| format!("could not encode STT request: {error}"))?;
    encoded.push(b'\n');
    socket
        .write_all(&encoded)
        .map_err(|error| format!("STT socket write failed: {error}"))
}

fn connect_or_spawn() -> Result<UnixStream, String> {
    let socket_path = data_dir().join("stt.sock");
    if let Ok(socket) = connect_with_timeout(&socket_path, Duration::from_millis(250)) {
        return Ok(socket);
    }

    let python = venv_python();
    let script = helper_path("stt_server.py");
    if !python.is_file() || !script.is_file() {
        return Err("STT helper is unavailable; install the local TTS/STT environment.".into());
    }
    Command::new(python)
        .arg(script)
        .arg("--managed")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("could not start the STT helper: {error}"))?;
    connect_with_timeout(&socket_path, Duration::from_secs(20)).map_err(|error| {
        format!(
            "could not connect to the STT helper at {}: {error}",
            socket_path.display()
        )
    })
}

fn connect_with_timeout(path: &Path, timeout: Duration) -> std::io::Result<UnixStream> {
    let deadline = Instant::now() + timeout;
    loop {
        match UnixStream::connect(path) {
            Ok(socket) => {
                socket.set_read_timeout(Some(SOCKET_READ_TIMEOUT))?;
                socket.set_write_timeout(Some(Duration::from_secs(5)))?;
                return Ok(socket);
            }
            Err(error) => {
                if Instant::now() >= deadline {
                    return Err(error);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

#[derive(Default)]
struct LineDecoder {
    bytes: Vec<u8>,
}

impl LineDecoder {
    fn push(&mut self, chunk: &[u8]) -> Vec<Vec<u8>> {
        self.bytes.extend_from_slice(chunk);
        let mut lines = Vec::new();
        while let Some(newline) = self.bytes.iter().position(|byte| *byte == b'\n') {
            let remainder = self.bytes.split_off(newline + 1);
            let line = std::mem::replace(&mut self.bytes, remainder);
            lines.push(line[..line.len() - 1].to_vec());
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_decoder_preserves_fragmented_json_messages() {
        let mut decoder = LineDecoder::default();
        assert!(decoder.push(b"{\"type\":").is_empty());
        assert_eq!(
            decoder.push(b"\"ready\"}\n{\"type\":\"partial\"}\n"),
            vec![
                b"{\"type\":\"ready\"}".to_vec(),
                b"{\"type\":\"partial\"}".to_vec(),
            ]
        );
    }

    #[test]
    fn completion_wakes_a_waiter() {
        let completion = Arc::new(Completion::new());
        let (commands, _receiver) = mpsc::channel();
        let session = DictationSession {
            commands,
            completion: Arc::clone(&completion),
        };
        let waiter = session.clone();
        let thread = std::thread::spawn(move || waiter.wait(Duration::from_secs(1)));
        std::thread::sleep(Duration::from_millis(10));
        completion.complete(Ok("hello".into()));
        assert_eq!(thread.join().expect("waiter").expect("result"), "hello");
    }
}
