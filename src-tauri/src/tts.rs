//! Provider-neutral, synchronous text-to-speech adapters.
//!
//! Preprocessing deliberately lives outside this module. A caller runs its
//! [`crate::preprocess::PreprocessPipeline`] (when available) and passes the
//! resulting text to a provider unchanged. The default provider is the local
//! Kokoro/Python runtime; HTTP providers are opt-in and use a generic JSON
//! speech endpoint rather than a vendor-specific API.

pub mod pipeline;
mod playback;

use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use thiserror::Error;
use url::Url;

use std::io::Read;
#[cfg(unix)]
use std::os::unix::net::UnixStream;

pub const DEFAULT_TTS_PROVIDER: &str = "kokoro";
pub const KOKORO_PROVIDER: &str = "kokoro";
pub const HTTP_PROVIDER: &str = "http";
pub const DEFAULT_TTS_API_KEY_ENV: &str = "QUOTH_TTS_API_KEY";
pub const DEFAULT_HTTP_TTS_ENDPOINT: &str = "http://127.0.0.1:8080/v1/audio/speech";

fn normalize_provider_id(name: &str) -> String {
    name.trim().to_ascii_lowercase()
}

/// A small, cloneable request-control flag shared by the pipeline and providers.
///
/// Cancellation ends the request. Pausing is deliberately separate: pausing
/// must not cancel synthesis or playback, because resuming continues the same
/// request at the saved audio position.
#[derive(Clone, Debug)]
pub struct CancellationToken {
    cancelled: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
}

impl CancellationToken {
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            paused: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub fn pause(&self) {
        self.paused.store(true, Ordering::Release);
    }

    pub fn resume(&self) {
        self.paused.store(false, Ordering::Release);
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    /// Wait for a paused request to resume, while still allowing Stop to
    /// interrupt the wait. This is used before starting a new audio process so
    /// a pause requested during synthesis does not briefly play audio.
    pub fn wait_while_paused(&self) {
        while self.is_paused() && !self.is_cancelled() {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn check(&self) -> Result<(), TtsError> {
        if self.is_cancelled() {
            Err(TtsError::Cancelled)
        } else {
            Ok(())
        }
    }
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

/// The input to a text-to-speech provider. Text is passed through unchanged;
/// preprocessing is a separate pipeline stage.
#[derive(Clone, Debug, PartialEq)]
pub struct TtsRequest {
    pub text: String,
    pub voice: String,
    pub speed: f64,
    pub language: String,
}

impl TtsRequest {
    pub fn new(
        text: impl Into<String>,
        voice: impl Into<String>,
        speed: f64,
        language: impl Into<String>,
    ) -> Self {
        Self {
            text: text.into(),
            voice: voice.into(),
            speed,
            language: language.into(),
        }
    }

    /// Construct a request using Kokoro's existing voice default. An empty
    /// language lets an adapter choose its own default.
    pub fn from_text(text: impl Into<String>) -> Self {
        Self::new(text, "bf_lily", 1.0, "")
    }

    pub fn with_voice(mut self, voice: impl Into<String>) -> Self {
        self.voice = voice.into();
        self
    }

    pub fn with_speed(mut self, speed: f64) -> Self {
        self.speed = speed;
        self
    }

    pub fn with_language(mut self, language: impl Into<String>) -> Self {
        self.language = language.into();
        self
    }

    pub fn validate(&self) -> Result<(), TtsError> {
        if self.text.trim().is_empty() {
            return Err(TtsError::InvalidRequest("text must not be empty".into()));
        }
        if !self.speed.is_finite() || self.speed <= 0.0 {
            return Err(TtsError::InvalidRequest(
                "speed must be a finite number greater than zero".into(),
            ));
        }
        Ok(())
    }
}

impl Default for TtsRequest {
    fn default() -> Self {
        Self::from_text("")
    }
}

/// Encoded audio returned by a provider. The owned bytes let playback outlive
/// a provider's temporary files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TtsResponse {
    pub audio: Vec<u8>,
    pub format: String,
}

/// `TtsAudio` is a descriptive alias for the provider response type.
pub type TtsAudio = TtsResponse;

impl TtsResponse {
    pub fn new(audio: impl Into<Vec<u8>>, format: impl Into<String>) -> Self {
        Self {
            audio: audio.into(),
            format: normalize_format(&format.into()),
        }
    }

    pub fn wav(audio: impl Into<Vec<u8>>) -> Self {
        Self::new(audio, "wav")
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, TtsError> {
        let path = path.as_ref();
        let audio = fs::read(path)?;
        if audio.is_empty() {
            return Err(TtsError::EmptyAudio);
        }
        let format = path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(normalize_format)
            .unwrap_or_else(|| "bin".into());
        Ok(Self { audio, format })
    }

    pub fn is_empty(&self) -> bool {
        self.audio.is_empty()
    }

    pub fn bytes(&self) -> &[u8] {
        &self.audio
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.audio
    }

    pub fn mime_type(&self) -> &str {
        match self.format.as_str() {
            "wav" => "audio/wav",
            "mp3" => "audio/mpeg",
            "ogg" => "audio/ogg",
            "flac" => "audio/flac",
            "pcm" => "audio/pcm",
            _ => "application/octet-stream",
        }
    }
}

#[derive(Debug, Error)]
pub enum TtsError {
    #[error("unknown TTS provider: {0}")]
    UnknownProvider(String),
    #[error("invalid TTS request: {0}")]
    InvalidRequest(String),
    #[error("invalid TTS provider configuration: {0}")]
    Configuration(String),
    #[error("TTS I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("TTS JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("TTS base64 error: {0}")]
    Base64(#[from] base64::DecodeError),
    #[error("TTS protocol error: {0}")]
    Protocol(String),
    #[error("TTS HTTP error: {0}")]
    Http(String),
    #[error("TTS HTTP client error: {0}")]
    Reqwest(#[from] reqwest::Error),
    #[error("TTS HTTP endpoint returned status {status}: {message}")]
    HttpStatus { status: u16, message: String },
    #[error("TTS API credential environment variable {0} is not set")]
    MissingCredential(String),
    #[error("TTS provider error: {0}")]
    Provider(String),
    #[error("cancelled")]
    Cancelled,
    #[error("TTS provider returned empty audio")]
    EmptyAudio,
}

/// A provider implements the same request/audio contract regardless of its
/// transport. Synthesis is synchronous, matching reqwest's blocking API.
pub trait TtsProvider: Send + Sync {
    fn name(&self) -> &str;
    fn synthesize(
        &self,
        request: &TtsRequest,
        cancel: &CancellationToken,
    ) -> Result<TtsResponse, TtsError>;
}

impl<T: TtsProvider + ?Sized> TtsProvider for Box<T> {
    fn name(&self) -> &str {
        (**self).name()
    }

    fn synthesize(
        &self,
        request: &TtsRequest,
        cancel: &CancellationToken,
    ) -> Result<TtsResponse, TtsError> {
        (**self).synthesize(request, cancel)
    }
}

impl<T: TtsProvider + ?Sized> TtsProvider for Arc<T> {
    fn name(&self) -> &str {
        (**self).name()
    }

    fn synthesize(
        &self,
        request: &TtsRequest,
        cancel: &CancellationToken,
    ) -> Result<TtsResponse, TtsError> {
        (**self).synthesize(request, cancel)
    }
}

/// A registry of named, shareable providers. `new` installs Kokoro as the
/// default local provider without starting Python or making a request.
pub struct ProviderRegistry {
    default: String,
    providers: BTreeMap<String, Arc<dyn TtsProvider>>,
}

impl ProviderRegistry {
    pub fn new() -> Self {
        let mut registry = Self::empty();
        registry.register(KOKORO_PROVIDER, KokoroProvider::from_environment());
        registry
    }

    /// Build the registry from the application's persisted TTS settings.
    pub fn from_config(config: &crate::config::Config) -> Result<Self, TtsError> {
        let mut registry = Self::new();
        let provider_id = if config.tts.provider_id.trim().is_empty() {
            DEFAULT_TTS_PROVIDER.into()
        } else {
            config.tts.provider_id.clone()
        };
        if normalize_provider_id(&provider_id) == HTTP_PROVIDER {
            registry.register(HTTP_PROVIDER, HttpProvider::from_app_config(config)?);
        }
        registry.set_default(provider_id);
        Ok(registry)
    }

    pub fn empty() -> Self {
        Self {
            default: DEFAULT_TTS_PROVIDER.into(),
            providers: BTreeMap::new(),
        }
    }

    pub fn register<P>(&mut self, name: impl Into<String>, provider: P)
    where
        P: TtsProvider + 'static,
    {
        self.register_arc(name, Arc::new(provider));
    }

    pub fn register_arc(&mut self, name: impl Into<String>, provider: Arc<dyn TtsProvider>) {
        let name = normalize_provider_id(&name.into());
        self.providers.insert(name, provider);
    }

    pub fn register_boxed(&mut self, name: impl Into<String>, provider: Box<dyn TtsProvider>) {
        self.register_arc(name, Arc::from(provider));
    }

    pub fn set_default(&mut self, name: impl Into<String>) {
        // Keep the configured ID for display/API compatibility; lookup keys
        // are normalized independently in provider() and get().
        self.default = name.into();
    }

    pub fn default_provider(&self) -> &str {
        &self.default
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn TtsProvider>> {
        self.providers.get(&normalize_provider_id(name)).cloned()
    }

    pub fn provider(&self, name: impl AsRef<str>) -> Result<Arc<dyn TtsProvider>, TtsError> {
        let name = name.as_ref();
        self.providers
            .get(&normalize_provider_id(name))
            .cloned()
            .ok_or_else(|| TtsError::UnknownProvider(name.into()))
    }

    pub fn provider_optional(&self, name: Option<&str>) -> Result<Arc<dyn TtsProvider>, TtsError> {
        self.provider(name.unwrap_or(&self.default))
    }

    pub fn synthesize(
        &self,
        provider: Option<&str>,
        request: &TtsRequest,
        cancel: &CancellationToken,
    ) -> Result<TtsResponse, TtsError> {
        cancel.check()?;
        self.provider_optional(provider)?
            .synthesize(request, cancel)
    }

    pub fn synthesize_default(
        &self,
        request: &TtsRequest,
        cancel: &CancellationToken,
    ) -> Result<TtsResponse, TtsError> {
        self.synthesize(None, request, cancel)
    }
}

impl Default for ProviderRegistry {
    fn default() -> Self {
        Self::new()
    }
}

pub type TtsRegistry = ProviderRegistry;
pub type TtsProviderRegistry = ProviderRegistry;

/// Paths and process behavior for the existing Kokoro Python runtime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KokoroConfig {
    pub socket_path: PathBuf,
    pub python: PathBuf,
    pub script: PathBuf,
    pub timeout: Duration,
    /// Start `tts_server.py` when the socket is not already available. The
    /// daemon remains responsible for its own idle/managed lifecycle.
    pub start_daemon: bool,
    /// Maximum time to wait for a newly started daemon to create its socket.
    pub daemon_start_timeout: Duration,
}

impl Default for KokoroConfig {
    fn default() -> Self {
        let socket_path = env::var_os("TTS_SOCK")
            .map(PathBuf::from)
            .unwrap_or_else(|| crate::config::data_dir().join("tts.sock"));
        Self {
            socket_path,
            python: crate::config::venv_python(),
            script: crate::config::helper_path("tts_server.py"),
            timeout: Duration::from_secs(120),
            start_daemon: true,
            daemon_start_timeout: Duration::from_secs(30),
        }
    }
}

/// Adapter for `tts_server.py`'s newline-delimited JSON Unix-socket protocol.
/// If the daemon cannot be used, it falls back to the script's `--oneshot`
/// protocol, which accepts text on stdin and writes a WAV to `--out`.
#[derive(Debug)]
pub struct KokoroProvider {
    config: KokoroConfig,
    daemon_child: Mutex<Option<Child>>,
}

impl KokoroProvider {
    pub fn new(config: KokoroConfig) -> Self {
        Self {
            config,
            daemon_child: Mutex::new(None),
        }
    }

    pub fn from_environment() -> Self {
        Self::new(KokoroConfig::default())
    }

    pub fn config(&self) -> &KokoroConfig {
        &self.config
    }

    fn daemon_socket_available(&self) -> bool {
        #[cfg(unix)]
        {
            // A socket file can outlive its daemon. Existence alone is not a
            // readiness check: connecting also verifies that a daemon is
            // actually accepting requests.
            UnixStream::connect(&self.config.socket_path).is_ok()
        }
        #[cfg(not(unix))]
        {
            self.config.socket_path.exists()
        }
    }

    fn remove_stale_socket(&self) -> Result<(), TtsError> {
        if self.config.socket_path.exists() {
            fs::remove_file(&self.config.socket_path).map_err(|error| {
                TtsError::Provider(format!(
                    "cannot remove stale daemon socket {}: {error}",
                    self.config.socket_path.display()
                ))
            })?;
        }
        Ok(())
    }

    fn ensure_daemon(&self, cancel: &CancellationToken) -> Result<(), TtsError> {
        cancel.check()?;
        if self.daemon_socket_available() {
            return Ok(());
        }

        // Serialize startup and retain the child handle so cancellation and
        // startup failures can reap it. The second readiness check closes the
        // race between two callers both observing a stale/missing socket.
        let mut child_slot = self
            .daemon_child
            .lock()
            .map_err(|_| TtsError::Provider("daemon process lock is poisoned".into()))?;
        if self.daemon_socket_available() {
            return Ok(());
        }
        self.remove_stale_socket()?;
        if !self.config.start_daemon {
            return Err(TtsError::Provider(format!(
                "daemon socket {} is unavailable",
                self.config.socket_path.display()
            )));
        }

        // Reap a child left by an earlier failed request. If it is still
        // running, wait for it rather than starting a competing daemon.
        if let Some(child) = child_slot.as_mut() {
            if child.try_wait()?.is_some() {
                *child_slot = None;
            }
        }
        if child_slot.is_none() {
            let child = Command::new(&self.config.python)
                .arg(&self.config.script)
                .env("TTS_SOCK", &self.config.socket_path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            *child_slot = Some(child);
        }

        let deadline = Instant::now() + self.config.daemon_start_timeout;
        let result = (|| -> Result<(), TtsError> {
            loop {
                cancel.check()?;
                if self.daemon_socket_available() {
                    return Ok(());
                }

                let status = child_slot
                    .as_mut()
                    .expect("daemon child was installed before waiting")
                    .try_wait()?;
                if let Some(status) = status {
                    // A second daemon can exit successfully because the lock
                    // is already held. Keep waiting for its socket, but surface
                    // a real startup failure immediately.
                    if !status.success() {
                        return Err(TtsError::Provider(format!(
                            "tts_server.py exited with {status}"
                        )));
                    }
                }

                if Instant::now() >= deadline {
                    return Err(TtsError::Provider(format!(
                        "timed out waiting for Kokoro daemon socket {}",
                        self.config.socket_path.display()
                    )));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        })();

        if result.is_err() {
            if let Some(child) = child_slot.as_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
            *child_slot = None;
        }
        result
    }

    #[cfg(unix)]
    fn request_daemon(
        &self,
        request: &Value,
        cancel: &CancellationToken,
    ) -> Result<TtsAudio, TtsError> {
        cancel.check()?;
        let mut stream = UnixStream::connect(&self.config.socket_path)?;
        // Short socket timeouts let Stop interrupt a blocking read/write. The
        // configured timeout remains the overall request deadline.
        let poll_interval = Duration::from_millis(100);
        stream.set_read_timeout(Some(poll_interval))?;
        stream.set_write_timeout(Some(poll_interval))?;
        let deadline = Instant::now() + self.config.timeout;

        let mut encoded =
            serde_json::to_vec(request).map_err(|error| TtsError::Protocol(error.to_string()))?;
        encoded.push(b'\n');
        let mut written = 0;
        while written < encoded.len() {
            cancel.check()?;
            if Instant::now() >= deadline {
                return Err(TtsError::Provider(
                    "timed out writing Kokoro request".into(),
                ));
            }
            match stream.write(&encoded[written..]) {
                Ok(0) => {
                    return Err(TtsError::Protocol(
                        "daemon closed the connection while writing request".into(),
                    ))
                }
                Ok(count) => written += count,
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(error) => return Err(TtsError::Io(error)),
            }
        }

        let mut response_bytes = Vec::new();
        let mut buffer = [0_u8; 4096];
        loop {
            cancel.check()?;
            if Instant::now() >= deadline {
                return Err(TtsError::Provider(
                    "timed out reading Kokoro response".into(),
                ));
            }
            match stream.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    response_bytes.extend_from_slice(&buffer[..count]);
                    if response_bytes.len() > 1024 * 1024 {
                        return Err(TtsError::Protocol("daemon response exceeded 1 MiB".into()));
                    }
                    if response_bytes.contains(&b'\n') {
                        break;
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(error) => return Err(TtsError::Io(error)),
            }
        }

        let response: DaemonResponse = serde_json::from_slice(&response_bytes)
            .map_err(|error| TtsError::Protocol(format!("invalid daemon response: {error}")))?;
        if response.status == "error" {
            return Err(TtsError::Provider(
                response
                    .message
                    .unwrap_or_else(|| "Kokoro daemon returned an error".into()),
            ));
        }
        if response.status != "ok" {
            return Err(TtsError::Protocol(format!(
                "daemon returned unknown status {:?}",
                response.status
            )));
        }
        let audio_path = response.audio_file.ok_or_else(|| {
            TtsError::Protocol("daemon response did not include audio_file".into())
        })?;
        let result = (|| -> Result<TtsAudio, TtsError> {
            let bytes = fs::read(&audio_path).map_err(|error| {
                TtsError::Provider(format!("cannot read {audio_path}: {error}"))
            })?;
            if bytes.is_empty() {
                return Err(TtsError::EmptyAudio);
            }
            Ok(TtsAudio::wav(bytes))
        })();
        // The Python daemon cannot delete the file immediately after sendall:
        // the Rust reader may not have opened it yet. The reader owns cleanup
        // on both success and failure.
        cleanup_daemon_audio(&audio_path);
        result
    }

    #[cfg(not(unix))]
    fn request_daemon(
        &self,
        _request: &Value,
        _cancel: &CancellationToken,
    ) -> Result<TtsAudio, TtsError> {
        Err(TtsError::Provider(
            "Unix-socket transport is unavailable on this platform".into(),
        ))
    }

    fn oneshot(
        &self,
        request: &TtsRequest,
        voice: &str,
        speed: &str,
        lang_code: &str,
        cancel: &CancellationToken,
    ) -> Result<TtsAudio, TtsError> {
        let output_path = temporary_audio_path("wav");
        let result = (|| -> Result<TtsAudio, TtsError> {
            let mut child = Command::new(&self.config.python)
                .arg(&self.config.script)
                .arg("--oneshot")
                .arg("--voice")
                .arg(voice)
                .arg("--speed")
                .arg(speed)
                .arg("--lang_code")
                .arg(lang_code)
                .arg("--out")
                .arg(&output_path)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()?;

            // Drain stdin/stderr on their own threads while polling the child.
            // This keeps a large request or a verbose failure from filling a
            // pipe and makes cancellation able to kill and reap the process.
            let text = request.text.clone();
            let stdin = child.stdin.take();
            let writer = std::thread::spawn(move || {
                if let Some(mut stdin) = stdin {
                    let _ = stdin.write_all(text.as_bytes());
                }
            });
            let stderr = child.stderr.take();
            let reader = std::thread::spawn(move || {
                let mut bytes = Vec::new();
                if let Some(mut stderr) = stderr {
                    let _ = stderr.read_to_end(&mut bytes);
                }
                bytes
            });

            let status_result = loop {
                if cancel.is_cancelled() {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(TtsError::Cancelled);
                }
                match child.try_wait() {
                    Ok(Some(status)) => break Ok(status),
                    Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                    Err(error) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break Err(TtsError::Io(error));
                    }
                }
            };
            let _ = writer.join();
            let stderr = reader.join().unwrap_or_default();
            let status = status_result?;
            cancel.check()?;
            if !status.success() {
                let detail = String::from_utf8_lossy(&stderr).trim().to_owned();
                let message = if detail.is_empty() {
                    format!("tts_server.py --oneshot exited with {status}")
                } else {
                    detail
                };
                return Err(TtsError::Provider(message));
            }
            let bytes = fs::read(&output_path)?;
            if bytes.is_empty() {
                return Err(TtsError::EmptyAudio);
            }
            Ok(TtsAudio::wav(bytes))
        })();
        let _ = fs::remove_file(&output_path);
        result
    }
}

impl Default for KokoroProvider {
    fn default() -> Self {
        Self::from_environment()
    }
}

impl TtsProvider for KokoroProvider {
    fn name(&self) -> &str {
        KOKORO_PROVIDER
    }

    fn synthesize(
        &self,
        request: &TtsRequest,
        cancel: &CancellationToken,
    ) -> Result<TtsResponse, TtsError> {
        cancel.check()?;
        request.validate()?;
        let voice = if request.voice.is_empty() {
            "bf_lily".to_owned()
        } else {
            request.voice.clone()
        };
        let speed = format!("{:.2}", request.speed);
        let lang_code = kokoro_language_code(&request.language, &voice);
        let daemon_request = json!({
            "text": request.text,
            "voice": voice,
            "speed": speed,
            "lang_code": lang_code,
        });

        let daemon_result = if self.config.socket_path.exists() || self.config.start_daemon {
            self.ensure_daemon(cancel)
                .and_then(|()| self.request_daemon(&daemon_request, cancel))
        } else {
            Err(TtsError::Provider(
                "daemon socket is unavailable and automatic startup is disabled".into(),
            ))
        };

        cancel.check()?;
        match daemon_result {
            Ok(audio) => Ok(audio),
            Err(daemon_error) => {
                if matches!(&daemon_error, TtsError::Cancelled) {
                    return Err(TtsError::Cancelled);
                }
                match self.oneshot(request, &voice, &speed, &lang_code, cancel) {
                    Err(TtsError::Cancelled) => Err(TtsError::Cancelled),
                    result => result.map_err(|oneshot_error| {
                        TtsError::Provider(format!(
                            "daemon: {daemon_error}; one-shot: {oneshot_error}"
                        ))
                    }),
                }
            }
        }
    }
}

#[derive(Debug, Deserialize)]
struct DaemonResponse {
    status: String,
    audio_file: Option<String>,
    message: Option<String>,
}

/// Map a provider-neutral BCP-47-like language to the one-letter language
/// codes used by the existing Kokoro/mlx-audio runtime.
pub fn kokoro_language_code(language: &str, voice: &str) -> String {
    let language = language.trim().to_ascii_lowercase();
    if language.len() == 1
        && language
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_alphabetic())
    {
        return language;
    }
    match language.as_str() {
        "en" | "en-us" | "en_us" => {
            // Preserve the existing default British voice behavior while
            // allowing an explicit American English request.
            if language == "en" && voice.starts_with('b') {
                "b".into()
            } else {
                "a".into()
            }
        }
        "en-gb" | "en_gb" => "b".into(),
        "fr" | "fr-fr" => "c".into(),
        "de" | "de-de" => "d".into(),
        "it" | "it-it" => "e".into(),
        "es" | "es-es" => "f".into(),
        "ja" | "ja-jp" => "j".into(),
        "zh" | "zh-cn" | "zh_cn" => "z".into(),
        _ => voice
            .chars()
            .next()
            .filter(|character| character.is_ascii_alphabetic())
            .map(|character| character.to_string())
            .unwrap_or_else(|| "b".into()),
    }
}

/// Generic HTTP speech-provider settings. The credential reference in
/// `api_key_env` is resolved at synthesis time, so changing the process
/// environment does not require rebuilding the provider. Plain names and
/// `env:` names use environment lookup; `keychain:` uses the existing macOS
/// Keychain helper. An empty reference disables auth.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpProviderSettings {
    pub endpoint: String,
    pub model: String,
    pub language: String,
    pub api_key_env: String,
    pub timeout_ms: u64,
    /// When true, a missing or empty credential is an error before any HTTP
    /// request is made. The default is false for optional-credential APIs.
    pub credential_required: bool,
}

impl HttpProviderSettings {
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            model: "default".into(),
            language: "en".into(),
            api_key_env: DEFAULT_TTS_API_KEY_ENV.into(),
            timeout_ms: 30_000,
            credential_required: false,
        }
    }

    pub fn from_app_config(config: &crate::config::Config) -> Self {
        let endpoint = if config.tts.endpoint.trim().is_empty() {
            config.tts_api_endpoint.as_str()
        } else {
            config.tts.endpoint.as_str()
        };
        let mut settings = Self::new(endpoint);
        settings.model = if config.tts.model.trim().is_empty() {
            config.tts_api_model.clone()
        } else {
            config.tts.model.clone()
        };
        settings.language = if config.tts.language.trim().is_empty() {
            config.tts_language.clone()
        } else {
            config.tts.language.clone()
        };
        settings.api_key_env = config
            .tts
            .credential_ref
            .clone()
            .unwrap_or_else(|| config.tts_api_key_env.clone());
        settings
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    pub fn with_language(mut self, language: impl Into<String>) -> Self {
        self.language = language.into();
        self
    }

    pub fn with_api_key_env(mut self, variable: impl Into<String>) -> Self {
        self.api_key_env = variable.into();
        self
    }

    pub fn with_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = timeout_ms;
        self
    }

    pub fn with_required_credential(mut self, required: bool) -> Self {
        self.credential_required = required;
        self
    }

    /// Look up the credential without exposing it in the settings or config
    /// file. Empty values are treated as absent.
    pub fn api_key(&self) -> Option<String> {
        credential_from_env(&self.api_key_env)
    }

    pub fn requires_network(&self) -> bool {
        true
    }
}

impl Default for HttpProviderSettings {
    fn default() -> Self {
        Self::new(DEFAULT_HTTP_TTS_ENDPOINT)
    }
}

/// A provider-neutral HTTP adapter. It POSTs a generic JSON payload and
/// accepts either raw audio bytes or a JSON response containing base64 audio.
pub struct HttpProvider {
    settings: HttpProviderSettings,
    client: reqwest::blocking::Client,
}

impl HttpProvider {
    pub fn new(settings: HttpProviderSettings) -> Result<Self, TtsError> {
        let endpoint = Url::parse(&settings.endpoint)
            .map_err(|error| TtsError::Configuration(format!("invalid endpoint: {error}")))?;
        if !matches!(endpoint.scheme(), "http" | "https") || endpoint.host_str().is_none() {
            return Err(TtsError::Configuration(
                "endpoint must be an absolute HTTP(S) URL".into(),
            ));
        }
        if settings.model.trim().is_empty() {
            return Err(TtsError::Configuration("model must not be empty".into()));
        }
        if settings.timeout_ms == 0 {
            return Err(TtsError::Configuration(
                "timeout_ms must be greater than zero".into(),
            ));
        }
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_millis(settings.timeout_ms))
            .build()?;
        Ok(Self { settings, client })
    }

    pub fn from_app_config(config: &crate::config::Config) -> Result<Self, TtsError> {
        Self::new(HttpProviderSettings::from_app_config(config))
    }

    pub fn settings(&self) -> &HttpProviderSettings {
        &self.settings
    }

    fn payload(&self, request: &TtsRequest) -> Value {
        let language = if request.language.trim().is_empty() {
            self.settings.language.as_str()
        } else {
            request.language.as_str()
        };
        let mut payload = json!({
            "model": self.settings.model,
            "input": request.text,
            "speed": request.speed,
            "language": language,
            "response_format": "wav",
        });
        if !request.voice.is_empty() {
            payload["voice"] = json!(request.voice);
        }
        payload
    }

    fn decode_response(
        &self,
        body: Vec<u8>,
        content_type: Option<&str>,
    ) -> Result<TtsAudio, TtsError> {
        decode_http_response(body, content_type)
    }

    fn synthesize_http(
        &self,
        request: &TtsRequest,
        cancel: &CancellationToken,
    ) -> Result<TtsResponse, TtsError> {
        cancel.check()?;
        request.validate()?;
        let credential = self.settings.api_key();
        if self.settings.credential_required && credential.is_none() {
            return Err(TtsError::MissingCredential(
                self.settings.api_key_env.clone(),
            ));
        }

        let payload = self.payload(request);
        let client = self.client.clone();
        let endpoint = self.settings.endpoint.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        // reqwest's blocking API cannot be cancelled in place. Run the request
        // on a worker and poll its result so Stop returns promptly even when a
        // server is slow; the configured HTTP timeout still bounds the worker.
        std::thread::spawn(move || {
            let result =
                (|| -> Result<(reqwest::StatusCode, Option<String>, Vec<u8>), TtsError> {
                    let mut builder = client.post(endpoint).json(&payload);
                    if let Some(credential) = credential {
                        builder = builder.bearer_auth(credential);
                    }
                    let response = builder.send()?;
                    let status = response.status();
                    let content_type = response
                        .headers()
                        .get(reqwest::header::CONTENT_TYPE)
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned);
                    let body = response.bytes()?.to_vec();
                    Ok((status, content_type, body))
                })();
            let _ = sender.send(result);
        });

        let (status, content_type, body) = loop {
            if cancel.is_cancelled() {
                return Err(TtsError::Cancelled);
            }
            match receiver.recv_timeout(Duration::from_millis(50)) {
                Ok(result) => break result?,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(TtsError::Provider(
                        "HTTP TTS worker stopped without a response".into(),
                    ))
                }
            }
        };
        cancel.check()?;
        if !status.is_success() {
            let message = String::from_utf8_lossy(&body)
                .trim()
                .chars()
                .take(512)
                .collect();
            return Err(TtsError::HttpStatus {
                status: status.as_u16(),
                message,
            });
        }
        cancel.check()?;
        self.decode_response(body, content_type.as_deref())
    }

    /// Expose the credential lookup for callers that want to display whether
    /// authentication is configured without reading the actual secret.
    pub fn has_credential(&self) -> bool {
        self.settings.api_key().is_some()
    }
}

impl TtsProvider for HttpProvider {
    fn name(&self) -> &str {
        HTTP_PROVIDER
    }

    fn synthesize(
        &self,
        request: &TtsRequest,
        cancel: &CancellationToken,
    ) -> Result<TtsResponse, TtsError> {
        self.synthesize_http(request, cancel)
    }
}

/// Descriptive aliases for the HTTP adapter and its settings.
pub type HttpTtsProvider = HttpProvider;
pub type HttpTtsConfig = HttpProviderSettings;
pub type HttpProviderConfig = HttpProviderSettings;
pub type KokoroTtsProvider = KokoroProvider;
pub type KokoroProviderSettings = KokoroConfig;

fn credential_from_env(reference: &str) -> Option<String> {
    let reference = reference.trim();
    if reference.is_empty() {
        return None;
    }
    if let Some(account) = reference.strip_prefix("keychain:") {
        if account.is_empty() {
            return None;
        }
        let output = Command::new("/usr/bin/security")
            .args([
                "find-generic-password",
                "-a",
                account,
                "-s",
                "Quoth TTS",
                "-w",
            ])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let credential = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        return (!credential.is_empty()).then_some(credential);
    }
    let variable = reference.strip_prefix("env:").unwrap_or(reference);
    env::var(variable).ok().filter(|value| !value.is_empty())
}

fn cleanup_daemon_audio(audio_path: &str) {
    let path = Path::new(audio_path);
    let _ = fs::remove_file(path);
    if let Some(parent) = path.parent() {
        let is_generation_dir = parent
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("quoth_tts_"));
        if is_generation_dir {
            // The daemon creates one directory per generation. It is empty
            // after the WAV is removed, so remove_dir is sufficient and does
            // not recursively delete a caller's files.
            let _ = fs::remove_dir(parent);
        }
    }
}

fn temporary_audio_path(extension: &str) -> PathBuf {
    static NEXT_PATH: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT_PATH.fetch_add(1, Ordering::Relaxed);
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    env::temp_dir().join(format!(
        "quoth-tts-{}-{timestamp}-{sequence}.{extension}",
        std::process::id()
    ))
}

fn normalize_format(format: &str) -> String {
    let format = format.trim().to_ascii_lowercase();
    if let Some(format) = audio_format_from_mime(&format) {
        return format;
    }
    match format.as_str() {
        "" => "bin".into(),
        "wave" => "wav".into(),
        "mpeg" => "mp3".into(),
        "x-wav" => "wav".into(),
        "x-pcm" | "raw" | "l16" | "pcm_s16le" => "pcm".into(),
        other => other.into(),
    }
}

fn audio_format_from_mime(mime: &str) -> Option<String> {
    let mime = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match mime.as_str() {
        "audio/wav" | "audio/x-wav" | "audio/wave" => Some("wav".into()),
        "audio/mpeg" | "audio/mp3" => Some("mp3".into()),
        "audio/ogg" | "application/ogg" => Some("ogg".into()),
        "audio/flac" | "audio/x-flac" => Some("flac".into()),
        "audio/pcm" | "application/pcm" | "audio/x-pcm" | "audio/raw" | "audio/x-raw"
        | "audio/l16" => Some("pcm".into()),
        _ => None,
    }
}

fn detect_audio_format(bytes: &[u8]) -> Option<String> {
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        return Some("wav".into());
    }
    if bytes.starts_with(b"ID3")
        || (bytes.len() >= 2 && bytes[0] == 0xff && bytes[1] & 0xe0 == 0xe0)
    {
        return Some("mp3".into());
    }
    if bytes.starts_with(b"OggS") {
        return Some("ogg".into());
    }
    if bytes.starts_with(b"fLaC") {
        return Some("flac".into());
    }
    None
}

fn looks_like_json(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .find(|byte| !byte.is_ascii_whitespace())
        .is_some_and(|byte| matches!(byte, b'{' | b'['))
}

fn decode_http_response(body: Vec<u8>, content_type: Option<&str>) -> Result<TtsAudio, TtsError> {
    if body.is_empty() {
        return Err(TtsError::EmptyAudio);
    }
    let json_content_type = content_type
        .map(|value| value.to_ascii_lowercase().contains("json"))
        .unwrap_or(false);
    let audio_content_type = content_type.and_then(audio_format_from_mime).is_some();
    // Some HTTP APIs label JSON as text/plain or application/octet-stream.
    // Sniff the body in that case, but never mistake raw PCM (which can start
    // with either '{' or '[') for JSON when an audio content type is explicit.
    let is_json = json_content_type || (looks_like_json(&body) && !audio_content_type);
    if is_json {
        return decode_json_audio(&body);
    }

    // Honor an explicit audio MIME type before magic-byte sniffing. Raw PCM
    // can begin with 0xff 0xe0 and otherwise be misidentified as MP3.
    let format = content_type
        .and_then(audio_format_from_mime)
        .or_else(|| detect_audio_format(&body))
        .unwrap_or_else(|| "bin".into());
    Ok(TtsAudio::new(body, format))
}

fn decode_json_audio(body: &[u8]) -> Result<TtsAudio, TtsError> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|error| TtsError::Protocol(format!("invalid HTTP audio response: {error}")))?;
    let encoded = ["audio_base64", "audio", "data", "audio_data"]
        .iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str));
    let Some(encoded) = encoded else {
        let message = value
            .get("message")
            .or_else(|| value.get("error"))
            .and_then(Value::as_str)
            .unwrap_or("HTTP audio response did not contain base64 audio");
        return Err(TtsError::Protocol(message.into()));
    };

    let (data_uri_format, encoded) = parse_data_uri(encoded)
        .map(|(format, data)| (Some(format), data))
        .unwrap_or_else(|| (None, encoded.to_owned()));
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded.as_bytes())
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(encoded.as_bytes()))
        .map_err(|error| TtsError::Protocol(format!("invalid base64 audio: {error}")))?;
    if bytes.is_empty() {
        return Err(TtsError::EmptyAudio);
    }

    let declared_format = value
        .get("format")
        .or_else(|| value.get("mime_type"))
        .or_else(|| value.get("content_type"))
        .and_then(Value::as_str)
        .map(normalize_format);
    let format = declared_format
        .or(data_uri_format)
        .or_else(|| detect_audio_format(&bytes))
        .unwrap_or_else(|| "bin".into());
    Ok(TtsAudio::new(bytes, format))
}

fn parse_data_uri(value: &str) -> Option<(String, String)> {
    let rest = value.strip_prefix("data:")?;
    let (metadata, data) = rest.split_once(',')?;
    let mime = metadata.split(';').next().unwrap_or("");
    Some((
        audio_format_from_mime(mime).unwrap_or_else(|| "bin".into()),
        data.to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    struct MockProvider;

    impl TtsProvider for MockProvider {
        fn name(&self) -> &str {
            "mock"
        }

        fn synthesize(
            &self,
            request: &TtsRequest,
            _cancel: &CancellationToken,
        ) -> Result<TtsResponse, TtsError> {
            Ok(TtsResponse::new(request.text.as_bytes().to_vec(), "mock"))
        }
    }

    #[test]
    fn kokoro_is_the_default_and_mock_providers_can_replace_it() {
        let mut registry = ProviderRegistry::new();
        registry.register(KOKORO_PROVIDER, MockProvider);
        assert_eq!(registry.default_provider(), "kokoro");
        let audio = registry
            .synthesize_default(&TtsRequest::from_text("hello"), &CancellationToken::new())
            .unwrap();
        assert_eq!(audio.audio, b"hello");
        assert_eq!(audio.format, "mock");
    }

    #[test]
    fn registering_a_mock_does_not_change_the_default() {
        let mut registry = ProviderRegistry::empty();
        registry.register(KOKORO_PROVIDER, MockProvider);
        registry.register("mock", MockProvider);
        registry.set_default("mock");
        assert_eq!(registry.default_provider(), "mock");
        assert_eq!(
            registry
                .synthesize(
                    Some(KOKORO_PROVIDER),
                    &TtsRequest::from_text("local"),
                    &CancellationToken::new(),
                )
                .unwrap()
                .audio,
            b"local"
        );
    }

    #[test]
    fn unknown_provider_is_an_error() {
        let registry = ProviderRegistry::empty();
        let error = registry
            .synthesize(
                Some("missing"),
                &TtsRequest::from_text("hello"),
                &CancellationToken::new(),
            )
            .unwrap_err();
        assert!(matches!(&error, TtsError::UnknownProvider(name) if name == "missing"));
        assert_eq!(error.to_string(), "unknown TTS provider: missing");
    }

    #[test]
    fn provider_ids_are_case_insensitive() {
        let mut registry = ProviderRegistry::empty();
        registry.register("Mock", MockProvider);
        registry.set_default("MOCK");
        assert_eq!(registry.default_provider(), "MOCK");
        assert!(registry.get("mOcK").is_some());
        assert_eq!(
            registry
                .synthesize(
                    Some("MoCk"),
                    &TtsRequest::from_text("hello"),
                    &CancellationToken::new(),
                )
                .unwrap()
                .audio,
            b"hello"
        );
    }

    #[test]
    fn request_validation_does_not_preprocess_text() {
        let request = TtsRequest::from_text("  **keep me**  ");
        let mut registry = ProviderRegistry::empty();
        registry.register("mock", MockProvider);
        let audio = registry
            .synthesize(Some("mock"), &request, &CancellationToken::new())
            .unwrap();
        assert_eq!(audio.audio, b"  **keep me**  ");
        assert!(TtsRequest::from_text(" \n").validate().is_err());
        assert!(TtsRequest::from_text("hello")
            .with_speed(0.0)
            .validate()
            .is_err());
    }

    #[test]
    fn http_settings_are_configurable_and_credentials_are_optional() {
        let variable = format!("QUOTH_TEST_TTS_CREDENTIAL_{}", std::process::id());
        env::remove_var(&variable);
        let mut settings = HttpProviderSettings::new("https://tts.example.test/synthesize")
            .with_model("neutral-model")
            .with_language("fr")
            .with_api_key_env(&variable)
            .with_timeout_ms(2_500);
        assert_eq!(settings.endpoint, "https://tts.example.test/synthesize");
        assert_eq!(settings.model, "neutral-model");
        assert_eq!(settings.language, "fr");
        assert_eq!(settings.timeout_ms, 2_500);
        assert!(settings.requires_network());
        assert_eq!(settings.api_key(), None);

        env::set_var(&variable, "test-token");
        assert_eq!(settings.api_key().as_deref(), Some("test-token"));
        env::remove_var(&variable);
        settings.credential_required = true;
        let provider = HttpProvider::new(settings).unwrap();
        assert!(!provider.has_credential());
        let error = provider
            .synthesize(&TtsRequest::from_text("hello"), &CancellationToken::new())
            .unwrap_err();
        assert!(matches!(error, TtsError::MissingCredential(_)));
    }

    #[test]
    fn http_payload_uses_configured_model_and_language() {
        let settings = HttpProviderSettings::new("https://tts.example.test/synthesize")
            .with_model("neutral-model")
            .with_language("fr");
        let provider = HttpProvider::new(settings).unwrap();
        let payload = provider.payload(&TtsRequest::from_text("bonjour").with_voice(""));
        assert_eq!(payload["model"], "neutral-model");
        assert_eq!(payload["input"], "bonjour");
        assert_eq!(payload["language"], "fr");
        assert!(payload.get("voice").is_none());
    }

    #[test]
    fn http_response_decoder_handles_raw_and_base64_audio() {
        let raw = decode_http_response(b"RIFF\0\0\0\0WAVE".to_vec(), Some("audio/wav")).unwrap();
        assert_eq!(raw.format, "wav");
        assert_eq!(raw.audio, b"RIFF\0\0\0\0WAVE");

        let encoded = base64::engine::general_purpose::STANDARD.encode(b"audio");
        let body = serde_json::json!({"audio_base64": encoded, "format": "mp3"}).to_string();
        let decoded = decode_http_response(body.into_bytes(), Some("application/json")).unwrap();
        assert_eq!(decoded.format, "mp3");
        assert_eq!(decoded.audio, b"audio");
    }

    #[test]
    fn http_response_decoder_handles_pcm_and_mislabeled_json() {
        let pcm =
            decode_http_response(b"\xff\xe0raw-pcm".to_vec(), Some("audio/x-pcm; rate=24000"))
                .unwrap();
        assert_eq!(pcm.format, "pcm");
        assert_eq!(pcm.audio, b"\xff\xe0raw-pcm");

        let encoded = base64::engine::general_purpose::STANDARD.encode(b"pcm-audio");
        let body = serde_json::json!({"audio_base64": encoded, "format": "pcm"}).to_string();
        for content_type in [Some("text/plain"), Some("application/octet-stream"), None] {
            let decoded = decode_http_response(body.clone().into_bytes(), content_type).unwrap();
            assert_eq!(decoded.format, "pcm");
            assert_eq!(decoded.audio, b"pcm-audio");
        }
    }

    #[test]
    fn daemon_audio_cleanup_removes_the_generation_directory() {
        let directory = tempfile::Builder::new()
            .prefix("quoth_tts_")
            .tempdir()
            .unwrap();
        let audio = directory.path().join("quoth.wav");
        std::fs::write(&audio, b"wav").unwrap();
        cleanup_daemon_audio(audio.to_str().unwrap());
        assert!(!directory.path().exists());
    }

    #[test]
    fn kokoro_language_codes_preserve_the_existing_default() {
        assert_eq!(kokoro_language_code("", "bf_lily"), "b");
        assert_eq!(kokoro_language_code("en-us", "am_adam"), "a");
        assert_eq!(kokoro_language_code("fr", "bf_lily"), "c");
        assert_eq!(kokoro_language_code("b", "bf_lily"), "b");
    }

    #[test]
    fn boxed_mock_providers_can_be_registered() {
        let mut registry = ProviderRegistry::empty();
        let provider: Box<dyn TtsProvider> = Box::new(MockProvider);
        registry.register_boxed("mock", provider);
        let audio = registry
            .synthesize(
                Some("mock"),
                &TtsRequest::from_text("boxed"),
                &CancellationToken::new(),
            )
            .unwrap();
        assert_eq!(audio.audio, b"boxed");

        // Keep Arc in the test imports honest about the thread-safe trait
        // bound used by application-owned providers.
        let _: Arc<dyn TtsProvider> = Arc::new(MockProvider);
    }

    #[test]
    fn cancellation_is_reported_without_calling_a_provider() {
        let mut registry = ProviderRegistry::empty();
        registry.register("mock", MockProvider);
        let cancel = CancellationToken::new();
        cancel.cancel();
        let error = registry
            .synthesize(Some("mock"), &TtsRequest::from_text("hello"), &cancel)
            .unwrap_err();
        assert!(matches!(error, TtsError::Cancelled));
    }

    #[cfg(unix)]
    #[test]
    fn stale_socket_is_replaced_when_daemon_starts() {
        use std::os::unix::net::UnixListener;

        if Command::new("python3").arg("--version").output().is_err() {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let socket_path = directory.path().join("tts.sock");
        drop(UnixListener::bind(&socket_path).unwrap());
        let script = directory.path().join("daemon.py");
        std::fs::write(
            &script,
            format!(
                "import socket\nserver = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)\nserver.bind({socket_path:?})\nserver.listen(5)\nwhile True:\n    connection, _ = server.accept()\n    connection.close()\n"
            ),
        )
        .unwrap();
        let config = KokoroConfig {
            socket_path: socket_path.clone(),
            python: PathBuf::from("python3"),
            script,
            start_daemon: true,
            daemon_start_timeout: Duration::from_secs(5),
            ..KokoroConfig::default()
        };
        let provider = KokoroProvider::new(config);
        let result = provider.ensure_daemon(&CancellationToken::new());
        let available = provider.daemon_socket_available();
        if let Ok(mut child_slot) = provider.daemon_child.lock() {
            if let Some(child) = child_slot.as_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
            *child_slot = None;
        }
        result.unwrap();
        assert!(available);
    }

    #[cfg(unix)]
    #[test]
    fn oneshot_cancellation_interrupts_a_blocking_child() {
        let directory = tempfile::tempdir().unwrap();
        let script = directory.path().join("sleep.sh");
        std::fs::write(&script, "exec sleep 30\n").unwrap();
        let config = KokoroConfig {
            python: PathBuf::from("/bin/sh"),
            script,
            start_daemon: false,
            ..KokoroConfig::default()
        };
        let provider = KokoroProvider::new(config);
        let cancel = CancellationToken::new();
        let canceller = cancel.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            canceller.cancel();
        });
        let started = Instant::now();
        let error = provider
            .oneshot(
                &TtsRequest::from_text("hello"),
                "bf_lily",
                "1.00",
                "b",
                &cancel,
            )
            .unwrap_err();
        assert!(matches!(error, TtsError::Cancelled));
        assert!(started.elapsed() < Duration::from_secs(3));
        handle.join().unwrap();
    }

    #[test]
    fn pause_and_resume_do_not_cancel_the_request() {
        let cancel = CancellationToken::new();
        cancel.pause();
        assert!(cancel.is_paused());
        assert!(cancel.check().is_ok());

        cancel.resume();
        assert!(!cancel.is_paused());
        assert!(cancel.check().is_ok());

        cancel.cancel();
        assert!(matches!(cancel.check(), Err(TtsError::Cancelled)));
    }

    #[test]
    fn app_config_keeps_kokoro_as_the_default() {
        let registry = ProviderRegistry::from_config(&crate::config::Config::default()).unwrap();
        assert_eq!(registry.default_provider(), KOKORO_PROVIDER);
    }
}
