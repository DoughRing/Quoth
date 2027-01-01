//! Persistent application configuration.
//!
//! Quoth's configuration file predates the Rust application and is shared with
//! the shell helpers.  It is a small, line-oriented `KEY="value"` file rather
//! than JSON.  This module deliberately keeps parsing forgiving: a malformed
//! line or an invalid value must not prevent the rest of the file from loading.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use thiserror::Error;

use crate::hotkeys::{Hotkey, HotkeyConfig, Modifiers};

pub const DEFAULT_LOCAL_VOICE: &str = "bf_lily";
pub const DEFAULT_LOCAL_SPEED: f64 = 1.0;
pub const DEFAULT_SENTENCE_PAUSE: i32 = 400;
pub const DEFAULT_STT_MODEL: &str = "parakeet-v3";
pub const DEFAULT_STT_LANGUAGE: &str = "en";
pub const DEFAULT_STT_CLEANUP: bool = true;
pub const DEFAULT_STT_AI_CLEANUP: bool = false;
pub const DEFAULT_STT_CLEANUP_MODEL: &str = "mlx-community/gemma-3-12b-it-qat-4bit";

pub const DEFAULT_TTS_PROVIDER_ID: &str = "kokoro";
pub const DEFAULT_TTS_API_KEY_ENV: &str = "QUOTH_TTS_API_KEY";
pub const DEFAULT_TTS_API_ENDPOINT: &str = "http://127.0.0.1:8080/v1/audio/speech";
/// Default model identifier sent to generic HTTP speech providers.
pub const DEFAULT_TTS_API_MODEL: &str = "default";
/// The model identifier used by the bundled Kokoro runtime.
pub const DEFAULT_TTS_MODEL: &str = "mlx-community/Kokoro-82M-bf16";

/// Provider-neutral text-to-speech settings.
///
/// `credential_ref` is a reference to a credential in the operating system's
/// secure store (for example, a Keychain item), not the credential itself.  An
/// empty endpoint is used by local providers such as Kokoro; HTTP providers set
/// it to their service URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TtsSettings {
    pub provider_id: String,
    pub model: String,
    pub endpoint: String,
    pub language: String,
    pub credential_ref: Option<String>,
}

impl Default for TtsSettings {
    fn default() -> Self {
        Self {
            provider_id: DEFAULT_TTS_PROVIDER_ID.into(),
            model: DEFAULT_TTS_API_MODEL.into(),
            endpoint: String::new(),
            language: "en".into(),
            credential_ref: None,
        }
    }
}

impl TtsSettings {
    /// Construct default settings for the local Kokoro provider.
    pub fn kokoro() -> Self {
        Self::default()
    }

    pub fn is_kokoro(&self) -> bool {
        self.provider_id.eq_ignore_ascii_case("kokoro")
    }

    /// Return the endpoint when this provider uses one.
    pub fn endpoint_url(&self) -> Option<&str> {
        (!self.endpoint.trim().is_empty()).then_some(self.endpoint.as_str())
    }

    /// Return the secure-store reference without exposing a credential value.
    pub fn credential_reference(&self) -> Option<&str> {
        self.credential_ref.as_deref()
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.provider_id.trim().is_empty() {
            return Err("TTS provider ID cannot be empty".into());
        }
        if self.model.trim().is_empty() {
            return Err("TTS model cannot be empty".into());
        }
        Ok(())
    }
}

/// Backwards-friendly name for callers that prefer `TtsConfig`.
pub type TtsConfig = TtsSettings;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("could not access Quoth configuration: {0}")]
    Io(#[from] io::Error),
    #[error("invalid Quoth configuration: {0}")]
    Validation(String),
}

/// Return the canonical key for a recognized setting. Legacy aliases share a
/// group so an installer can backfill a default without replacing an earlier
/// custom value during file parsing.
fn canonical_key(key: &str) -> Option<&'static str> {
    match key.trim() {
        "LOCAL_VOICE" => Some("LOCAL_VOICE"),
        "LOCAL_SPEED" => Some("LOCAL_SPEED"),
        "SENTENCE_PAUSE" => Some("SENTENCE_PAUSE"),
        "STT_MODEL" => Some("STT_MODEL"),
        "STT_LANGUAGE" => Some("STT_LANGUAGE"),
        "STT_CLEANUP" => Some("STT_CLEANUP"),
        "STT_AI_CLEANUP" => Some("STT_AI_CLEANUP"),
        "STT_CLEANUP_MODEL" => Some("STT_CLEANUP_MODEL"),
        "SPEAK_HOTKEY" | "READ_HOTKEY" | "SPEECH_HOTKEY" => Some("SPEAK_HOTKEY"),
        "PAUSE_HOTKEY" => Some("PAUSE_HOTKEY"),
        "DICTATE_HOTKEY" => Some("DICTATE_HOTKEY"),
        "TTS_PROVIDER" | "TTS_PROVIDER_ID" => Some("TTS_PROVIDER"),
        "TTS_API_MODEL" | "TTS_MODEL" => Some("TTS_API_MODEL"),
        "TTS_API_ENDPOINT" | "TTS_ENDPOINT" => Some("TTS_API_ENDPOINT"),
        "TTS_LANGUAGE" => Some("TTS_LANGUAGE"),
        "TTS_API_KEY_ENV"
        | "TTS_CREDENTIAL_REF"
        | "TTS_API_KEY_REF"
        | "TTS_SECURE_CREDENTIAL_REF" => Some("TTS_API_KEY_ENV"),
        _ => None,
    }
}

fn is_ignored_key(key: &str) -> bool {
    matches!(key.trim(), "TTS_API_KEY" | "LEGACY_CLOUD_API_KEY")
}

struct FileValue {
    key: String,
    value: String,
    is_canonical: bool,
    is_default: bool,
}

/// Whether a value is the safe default used by installers when backfilling a
/// missing setting. Default-valued aliases must not hide a custom value merely
/// because they appear later in the file.
fn is_default_value(canonical: &str, value: &str) -> bool {
    match canonical {
        "LOCAL_VOICE" => value == DEFAULT_LOCAL_VOICE,
        "LOCAL_SPEED" => value
            .trim()
            .parse::<f64>()
            .map(|parsed| parsed == DEFAULT_LOCAL_SPEED)
            .unwrap_or(false),
        "SENTENCE_PAUSE" => value
            .trim()
            .parse::<i32>()
            .map(|parsed| parsed == DEFAULT_SENTENCE_PAUSE)
            .unwrap_or(false),
        "STT_MODEL" => value == DEFAULT_STT_MODEL,
        "STT_LANGUAGE" => value == DEFAULT_STT_LANGUAGE,
        "STT_CLEANUP" => parse_bool(value) == Some(DEFAULT_STT_CLEANUP),
        "STT_AI_CLEANUP" => parse_bool(value) == Some(DEFAULT_STT_AI_CLEANUP),
        "STT_CLEANUP_MODEL" => value == DEFAULT_STT_CLEANUP_MODEL,
        "SPEAK_HOTKEY" => parse_hotkey(value)
            .map(|hotkey| hotkey == Hotkey::speak_default())
            .unwrap_or(false),
        "PAUSE_HOTKEY" => parse_hotkey(value)
            .map(|hotkey| hotkey == Hotkey::pause_default())
            .unwrap_or(false),
        "DICTATE_HOTKEY" => parse_hotkey(value)
            .map(|hotkey| hotkey == Hotkey::dictate_default())
            .unwrap_or(false),
        "TTS_PROVIDER" => value == DEFAULT_TTS_PROVIDER_ID,
        "TTS_API_MODEL" => value == DEFAULT_TTS_API_MODEL || value == DEFAULT_TTS_MODEL,
        "TTS_API_ENDPOINT" => value.is_empty() || value == DEFAULT_TTS_API_ENDPOINT,
        "TTS_LANGUAGE" => value == "en",
        "TTS_API_KEY_ENV" => value.is_empty() || value == DEFAULT_TTS_API_KEY_ENV,
        _ => false,
    }
}

/// The complete Quoth configuration.
///
/// Unknown file keys are retained in `extra` and written back on save.  This
/// is important for configurations shared with older shell helpers and for
/// forward-compatible settings added by other tools.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub local_voice: String,
    pub local_speed: f64,
    pub sentence_pause: i32,
    pub stt_model: String,
    pub stt_language: String,
    pub stt_cleanup: bool,
    pub stt_ai_cleanup: bool,
    pub stt_cleanup_model: String,
    pub hotkeys: HotkeyConfig,
    pub tts: TtsSettings,
    /// Selected provider ID, mirrored from `tts.provider_id` for the app shell.
    pub tts_provider: String,
    /// Flat HTTP adapter settings retained for the provider module's existing
    /// `from_app_config` API. These fields mirror the provider-neutral `tts`
    /// values when loading and saving the canonical `TTS_API_*` keys.
    pub tts_api_endpoint: String,
    pub tts_api_model: String,
    pub tts_language: String,
    pub tts_api_key_env: String,
    extra: BTreeMap<String, String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            local_voice: DEFAULT_LOCAL_VOICE.into(),
            local_speed: DEFAULT_LOCAL_SPEED,
            sentence_pause: DEFAULT_SENTENCE_PAUSE,
            stt_model: DEFAULT_STT_MODEL.into(),
            stt_language: DEFAULT_STT_LANGUAGE.into(),
            stt_cleanup: DEFAULT_STT_CLEANUP,
            stt_ai_cleanup: DEFAULT_STT_AI_CLEANUP,
            stt_cleanup_model: DEFAULT_STT_CLEANUP_MODEL.into(),
            hotkeys: HotkeyConfig::default(),
            tts: TtsSettings::default(),
            tts_provider: DEFAULT_TTS_PROVIDER_ID.into(),
            tts_api_endpoint: DEFAULT_TTS_API_ENDPOINT.into(),
            tts_api_model: DEFAULT_TTS_API_MODEL.into(),
            tts_language: "en".into(),
            tts_api_key_env: DEFAULT_TTS_API_KEY_ENV.into(),
            extra: BTreeMap::new(),
        }
    }
}

impl Config {
    /// Parse legacy file contents without consulting the process environment.
    /// Invalid values leave the corresponding default or earlier value intact.
    pub fn parse(input: &str) -> Self {
        let mut config = Self::default();
        config.apply_file(input);
        config
    }

    /// Alias for `parse`, useful at call sites that emphasize the file format.
    pub fn from_legacy(input: &str) -> Self {
        Self::parse(input)
    }

    /// Parse file contents and then overlay environment variables.
    pub fn parse_with_env<I, K, V>(input: &str, environment: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        let mut config = Self::parse(input);
        config.apply_environment(environment);
        config
    }

    /// Load the standard per-user configuration and the process environment.
    /// The app shell uses this infallible entry point. An unreadable or invalid
    /// file must not prevent valid environment overrides from taking effect.
    /// Use `try_load` when the error should be surfaced.
    pub fn load() -> Self {
        let mut config = Self::default();
        if let Ok(input) = fs::read_to_string(default_config_path()) {
            config.apply_file(&input);
        }
        config.apply_environment(env::vars());

        // Keep valid file and environment settings when only the hotkey set is
        // invalid. If another invalid value remains, fall back to a safe config
        // with the environment overlaid rather than bypassing that overlay.
        if config.validate().is_err() {
            config.hotkeys = HotkeyConfig::default();
        }
        if config.validate().is_err() {
            let mut fallback = Self::default();
            fallback.apply_environment(env::vars());
            fallback.hotkeys = HotkeyConfig::default();
            fallback
        } else {
            config
        }
    }

    /// Load only what is in the standard file, as the starting point for a
    /// change that will be saved. Environment overrides are left out so they
    /// are never written to disk, and an unreadable file is an error so it is
    /// never replaced with defaults.
    pub fn load_saved() -> Result<Self, ConfigError> {
        Self::load_saved_from(default_config_path())
    }

    fn load_saved_from(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let mut config = Self::default();
        match fs::read_to_string(path) {
            Ok(input) => config.apply_file(&input),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        // Like `load`, so that conflicting shortcuts in the file can still be
        // repaired from the Hotkeys editor.
        if config.hotkeys.validate().is_err() {
            config.hotkeys = HotkeyConfig::default();
        }
        Ok(config)
    }

    /// Fallible form of `load` for callers that want to report I/O errors.
    pub fn try_load() -> Result<Self, ConfigError> {
        Self::load_from_impl(default_config_path(), env::vars(), false)
    }

    /// Load a configuration file and overlay the process environment.
    /// Unreadable files are treated like missing files so environment settings
    /// still have their documented priority.
    pub fn load_from<P: AsRef<Path>>(path: P) -> Result<Self, ConfigError> {
        Self::load_from_impl(path, env::vars(), true)
    }

    /// Load a configuration file with an explicit environment overlay.
    /// This is useful for tests and for embedding the configuration reader.
    pub fn load_from_with_env<P, I, K, V>(path: P, environment: I) -> Result<Self, ConfigError>
    where
        P: AsRef<Path>,
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        Self::load_from_impl(path, environment, true)
    }

    fn load_from_impl<P, I, K, V>(
        path: P,
        environment: I,
        ignore_io_errors: bool,
    ) -> Result<Self, ConfigError>
    where
        P: AsRef<Path>,
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        let mut config = Self::default();
        match fs::read_to_string(path.as_ref()) {
            Ok(input) => config.apply_file(&input),
            Err(error) if ignore_io_errors || error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        config.apply_environment(environment);
        config.validate().map_err(ConfigError::Validation)?;
        Ok(config)
    }

    /// Apply all lines from a legacy configuration file to this value.
    ///
    /// Installers append missing defaults under either a canonical key or one
    /// of its legacy aliases. Canonical values win explicit conflicts, while a
    /// non-default custom value survives a default-valued backfill in either
    /// file order.
    pub fn apply_file(&mut self, input: &str) {
        let mut selected: BTreeMap<String, FileValue> = BTreeMap::new();
        for line in input.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, raw_value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            // Accept `export KEY=value` as a courtesy to hand-edited files,
            // while continuing to write the original plain KEY=value form.
            let key = key.strip_prefix("export ").unwrap_or(key).trim();
            let Some(value) = parse_value(raw_value) else {
                continue;
            };
            if is_ignored_key(key) {
                continue;
            }
            if let Some(canonical) = canonical_key(key) {
                // Use a clone to determine validity without changing the real
                // config until the complete file has been considered.
                let mut candidate = self.clone();
                if !candidate.apply_checked(key, &value) {
                    continue;
                }
                let is_canonical = key == canonical;
                let is_default = is_default_value(canonical, &value);
                let replace = match selected.get(canonical) {
                    None => true,
                    // Repeated uses of the same key retain the usual
                    // last-valid-wins behavior.
                    Some(current) if current.key == key => true,
                    Some(current) if current.is_canonical != is_canonical => {
                        if is_canonical {
                            // A canonical default is only a backfill when the
                            // legacy value is custom. Otherwise canonical wins.
                            current.is_default || !is_default
                        } else {
                            // Likewise, a later custom legacy value can replace
                            // an earlier canonical default.
                            current.is_default && !is_default
                        }
                    }
                    Some(current) => {
                        // Different aliases with the same canonical status:
                        // prefer a custom value over a default backfill.
                        current.is_default && !is_default
                    }
                };
                if replace {
                    selected.insert(
                        canonical.into(),
                        FileValue {
                            key: key.into(),
                            value,
                            is_canonical,
                            is_default,
                        },
                    );
                }
            } else {
                self.apply(key, &value);
            }
        }
        for (_, selected) in selected {
            self.apply(&selected.key, &selected.value);
        }
    }

    /// Apply one key/value pair.  Unknown keys are retained for a later save.
    /// Invalid values do not replace a valid setting.
    pub fn apply(&mut self, key: &str, value: &str) {
        self.apply_checked(key, value);
    }

    fn apply_checked(&mut self, key: &str, value: &str) -> bool {
        let key = key.trim();
        if key.is_empty() {
            return false;
        }
        match key {
            "LOCAL_VOICE" => {
                if value.trim().is_empty() {
                    return false;
                }
                self.local_voice = value.into();
            }
            "LOCAL_SPEED" => {
                let Ok(parsed) = value.trim().parse::<f64>() else {
                    return false;
                };
                if !parsed.is_finite() || parsed <= 0.0 {
                    return false;
                }
                self.local_speed = parsed;
            }
            "SENTENCE_PAUSE" => {
                let Ok(parsed) = value.trim().parse::<i32>() else {
                    return false;
                };
                if parsed < 0 {
                    return false;
                }
                self.sentence_pause = parsed;
            }
            "STT_MODEL" => {
                if value.trim().is_empty() {
                    return false;
                }
                self.stt_model = value.into();
            }
            "STT_LANGUAGE" => {
                if value.trim().is_empty() {
                    return false;
                }
                self.stt_language = value.into();
            }
            "STT_CLEANUP" => {
                let Some(parsed) = parse_bool(value) else {
                    return false;
                };
                self.stt_cleanup = parsed;
            }
            "STT_AI_CLEANUP" => {
                let Some(parsed) = parse_bool(value) else {
                    return false;
                };
                self.stt_ai_cleanup = parsed;
            }
            "STT_CLEANUP_MODEL" => {
                if value.trim().is_empty() {
                    return false;
                }
                self.stt_cleanup_model = value.into();
            }
            "READ_HOTKEY" | "SPEAK_HOTKEY" | "SPEECH_HOTKEY" => {
                let Ok(parsed) = parse_hotkey(value) else {
                    return false;
                };
                self.hotkeys.speak = parsed;
            }
            "PAUSE_HOTKEY" => {
                let Ok(parsed) = parse_hotkey(value) else {
                    return false;
                };
                self.hotkeys.pause = parsed;
            }
            "DICTATE_HOTKEY" => {
                let Ok(parsed) = parse_hotkey(value) else {
                    return false;
                };
                self.hotkeys.dictate = parsed;
            }
            "TTS_PROVIDER" | "TTS_PROVIDER_ID" => {
                if value.trim().is_empty() {
                    return false;
                }
                self.tts.provider_id = value.into();
                self.tts_provider = self.tts.provider_id.clone();
            }
            "TTS_MODEL" | "TTS_API_MODEL" => {
                if value.trim().is_empty() {
                    return false;
                }
                self.tts.model = value.into();
                self.tts_api_model = self.tts.model.clone();
            }
            "TTS_ENDPOINT" | "TTS_API_ENDPOINT" => {
                self.tts.endpoint = value.into();
                self.tts_api_endpoint = self.tts.endpoint.clone();
            }
            "TTS_LANGUAGE" => {
                if value.trim().is_empty() {
                    return false;
                }
                self.tts.language = value.into();
                self.tts_language = self.tts.language.clone();
            }
            "TTS_CREDENTIAL_REF" | "TTS_API_KEY_REF" | "TTS_SECURE_CREDENTIAL_REF" => {
                self.tts.credential_ref = nonempty(value);
                self.tts_api_key_env = self.tts.credential_ref.clone().unwrap_or_default();
            }
            "TTS_API_KEY_ENV" => {
                self.tts_api_key_env = value.into();
                self.tts.credential_ref = nonempty(value);
            }
            // A legacy API key is a secret, not a secure-store reference. Do
            // not copy it into a newly written configuration file.
            "TTS_API_KEY" | "LEGACY_CLOUD_API_KEY" => {}
            _ => {
                self.extra.insert(key.into(), value.into());
            }
        }
        true
    }

    /// Overlay recognized environment variables.  Unknown environment
    /// variables are intentionally not copied into the persistent file.
    pub fn apply_environment<I, K, V>(&mut self, environment: I)
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        for (key, value) in environment {
            let key = key.as_ref();
            if Self::is_supported_key(key) {
                self.apply(key, value.as_ref());
            }
        }
    }

    /// Whether a key has a defined meaning in the Rust configuration.
    pub fn is_supported_key(key: &str) -> bool {
        canonical_key(key).is_some() || is_ignored_key(key)
    }

    pub fn tts_settings(&self) -> &TtsSettings {
        &self.tts
    }

    pub fn tts_settings_mut(&mut self) -> &mut TtsSettings {
        &mut self.tts
    }

    /// Unknown keys retained from the file, in deterministic order.
    pub fn extra(&self) -> &BTreeMap<String, String> {
        &self.extra
    }

    pub fn validate(&self) -> Result<(), String> {
        self.hotkeys.validate()?;
        self.tts.validate()?;
        if !self.local_speed.is_finite() || self.local_speed <= 0.0 {
            return Err("LOCAL_SPEED must be a finite positive number".into());
        }
        if self.sentence_pause < 0 {
            return Err("SENTENCE_PAUSE cannot be negative".into());
        }
        Ok(())
    }

    /// Serialize in the original shell-compatible format.  Hotkeys use the
    /// legacy raw `keyCode:modifier` representation for Swift compatibility.
    pub fn to_legacy_string(&self) -> String {
        self.serialize(false)
    }

    /// Alias for `to_legacy_string`.
    pub fn to_config_string(&self) -> String {
        self.to_legacy_string()
    }

    /// Serialize with readable hotkey chords.  The reader accepts both this
    /// form and the raw form emitted by `to_legacy_string`.
    pub fn to_readable_string(&self) -> String {
        self.serialize(true)
    }

    fn serialize(&self, readable_hotkeys: bool) -> String {
        let mut lines = vec![
            format!("LOCAL_VOICE=\"{}\"", escape_value(&self.local_voice)),
            format!("LOCAL_SPEED=\"{:.2}\"", self.local_speed),
            format!("SENTENCE_PAUSE=\"{}\"", self.sentence_pause),
            format!("STT_MODEL=\"{}\"", escape_value(&self.stt_model)),
            format!("STT_LANGUAGE=\"{}\"", escape_value(&self.stt_language)),
            format!("STT_CLEANUP=\"{}\"", on_off(self.stt_cleanup)),
            format!("STT_AI_CLEANUP=\"{}\"", on_off(self.stt_ai_cleanup)),
            format!(
                "STT_CLEANUP_MODEL=\"{}\"",
                escape_value(&self.stt_cleanup_model)
            ),
        ];
        let speak = if readable_hotkeys {
            self.hotkeys.speak.to_config_string()
        } else {
            hotkey_to_legacy(&self.hotkeys.speak)
        };
        let pause = if readable_hotkeys {
            self.hotkeys.pause.to_config_string()
        } else {
            hotkey_to_legacy(&self.hotkeys.pause)
        };
        let dictate = if readable_hotkeys {
            self.hotkeys.dictate.to_config_string()
        } else {
            hotkey_to_legacy(&self.hotkeys.dictate)
        };
        lines.push(format!("SPEAK_HOTKEY=\"{}\"", escape_value(&speak)));
        lines.push(format!("DICTATE_HOTKEY=\"{}\"", escape_value(&dictate)));
        lines.push(format!("PAUSE_HOTKEY=\"{}\"", escape_value(&pause)));
        lines.push(format!(
            "TTS_PROVIDER=\"{}\"",
            escape_value(&self.tts.provider_id)
        ));
        lines.push(format!(
            "TTS_API_MODEL=\"{}\"",
            escape_value(&self.tts.model)
        ));
        lines.push(format!(
            "TTS_LANGUAGE=\"{}\"",
            escape_value(&self.tts.language)
        ));
        if !self.tts.endpoint.is_empty() {
            lines.push(format!(
                "TTS_API_ENDPOINT=\"{}\"",
                escape_value(&self.tts.endpoint)
            ));
        }
        if let Some(reference) = &self.tts.credential_ref {
            lines.push(format!("TTS_API_KEY_ENV=\"{}\"", escape_value(reference)));
        }
        for (key, value) in &self.extra {
            if !Self::is_supported_key(key) {
                lines.push(format!("{}=\"{}\"", key, escape_value(value)));
            }
        }
        lines.join("\n") + "\n"
    }

    /// Save to the standard per-user path using an atomic rename.
    pub fn save(&self) -> Result<(), ConfigError> {
        self.save_to(default_config_path())
    }

    /// Atomically save this configuration, creating parent directories as
    /// needed.  The temporary file lives beside the destination so rename is
    /// atomic on the supported filesystems.  Configuration and its containing
    /// directory are owner-only on Unix, including when replacing an existing
    /// file that was created with a more permissive mode.
    pub fn save_to<P: AsRef<Path>>(&self, path: P) -> Result<(), ConfigError> {
        self.validate().map_err(ConfigError::Validation)?;
        let path = path.as_ref();
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
        if let Some(parent) = parent {
            fs::create_dir_all(parent)?;
            set_owner_only_mode(parent, 0o700)?;
        }

        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("config");
        let directory = parent.unwrap_or_else(|| Path::new("."));
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let mut last_error = None;
        let mut temporary = None;
        for counter in 0..100 {
            let candidate = directory.join(format!(
                ".{file_name}.{}.{nonce}.{counter}.tmp",
                std::process::id()
            ));
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(file) => {
                    temporary = Some((candidate, file));
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    last_error = Some(error);
                }
                Err(error) => return Err(error.into()),
            }
        }
        let Some((temporary_path, mut file)) = temporary else {
            return Err(last_error
                .unwrap_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "could not create temporary config",
                    )
                })
                .into());
        };

        let write_result = (|| -> io::Result<()> {
            // Do not inherit a temporary file's umask or the old destination's
            // permissions: either can leave a newly written secret-readable
            // config accessible to group/other users.
            set_owner_only_mode(&temporary_path, 0o600)?;
            file.write_all(self.to_legacy_string().as_bytes())?;
            file.sync_all()?;
            fs::rename(&temporary_path, path)?;
            set_owner_only_mode(path, 0o600)?;
            Ok(())
        })();
        if let Err(error) = write_result {
            let _ = fs::remove_file(&temporary_path);
            return Err(error.into());
        }
        Ok(())
    }
}

#[cfg(unix)]
fn set_owner_only_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_mode(mode);
    fs::set_permissions(path, permissions)
}

#[cfg(not(unix))]
fn set_owner_only_mode(_path: &Path, _mode: u32) -> io::Result<()> {
    Ok(())
}

/// Return `~/.config/quoth/config`, using the home directory from the
/// environment.  The relative fallback keeps the function total in minimal
/// test environments; normal macOS launches always provide `HOME`.
pub fn default_config_path() -> PathBuf {
    home_dir().join(".config/quoth/config")
}

fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// A path from the environment. Like the installer's `${NAME:-default}`, an
/// empty value means unset rather than the current directory.
fn path_override(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Shared Python/MLX data directory. The override is useful for portable
/// installations and isolated tests; normal launches use the legacy path.
pub fn data_dir() -> PathBuf {
    path_override("QUOTH_DATA_DIR").unwrap_or_else(|| home_dir().join(".local/share/quoth"))
}

pub fn bin_dir() -> PathBuf {
    path_override("QUOTH_BIN_DIR").unwrap_or_else(|| home_dir().join(".local/bin"))
}

pub fn venv_python() -> PathBuf {
    path_override("VENV_PYTHON").unwrap_or_else(|| data_dir().join("venv/bin/python3"))
}

/// Whether the shared local TTS environment is actually installed. Checking
/// for `mlx_audio` as well as Python avoids treating an interrupted, bare venv
/// as a completed installation.
pub fn local_tts_installed() -> bool {
    local_tts_installed_at(&venv_python())
}

fn local_tts_installed_at(python: &Path) -> bool {
    if !is_executable_file(python) {
        return false;
    }
    let Some(venv) = python.parent().and_then(Path::parent) else {
        return false;
    };
    let Ok(entries) = fs::read_dir(venv.join("lib")) else {
        return false;
    };
    entries.filter_map(Result::ok).any(|entry| {
        let name = entry.file_name();
        name.to_string_lossy().starts_with("python")
            && entry.path().join("site-packages/mlx_audio").is_dir()
    })
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

pub fn helper_path(name: &str) -> PathBuf {
    bin_dir().join(name)
}

/// Alias for `default_config_path`.
pub fn config_path() -> PathBuf {
    default_config_path()
}

/// Parse either a readable hotkey or a legacy raw `keyCode:modifier` value.
pub fn parse_hotkey(value: &str) -> Result<Hotkey, String> {
    Hotkey::parse(value)
}

/// Encode a hotkey with the lossless raw representation provided by
/// `hotkeys.rs`. The config reader also accepts the NSEvent raw values written
/// by the Swift implementation.
pub fn hotkey_to_legacy(hotkey: &Hotkey) -> String {
    hotkey.to_raw_config_string()
}

/// Convert the compact modifiers used by `hotkeys.rs` to raw modifier bits.
pub fn legacy_modifier_bits(modifiers: Modifiers) -> u64 {
    const NS_CONTROL: u64 = 1 << 18;
    const NS_OPTION: u64 = 1 << 19;
    const NS_SHIFT: u64 = 1 << 17;
    const NS_COMMAND: u64 = 1 << 20;

    let mut raw = 0;
    if modifiers.contains(Modifiers::CONTROL) {
        raw |= NS_CONTROL;
    }
    if modifiers.contains(Modifiers::OPTION) {
        raw |= NS_OPTION;
    }
    if modifiers.contains(Modifiers::SHIFT) {
        raw |= NS_SHIFT;
    }
    if modifiers.contains(Modifiers::COMMAND) {
        raw |= NS_COMMAND;
    }
    raw
}

fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "yes" => Some(true),
        "off" | "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

fn nonempty(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.into())
}

fn on_off(value: bool) -> &'static str {
    if value {
        "on"
    } else {
        "off"
    }
}

/// Strip a comment only when `#` occurs outside quotes and starts a new
/// whitespace-delimited token.  Thus `VALUE=abc#def` remains a literal value.
fn strip_inline_comment(input: &str) -> &str {
    let mut quote = None;
    let mut escaped = false;
    let mut previous_whitespace = true;
    for (index, character) in input.char_indices() {
        if escaped {
            escaped = false;
            previous_whitespace = character.is_whitespace();
            continue;
        }
        if character == '\\' && quote == Some('"') {
            escaped = true;
            previous_whitespace = false;
            continue;
        }
        if let Some(delimiter) = quote {
            if character == delimiter {
                quote = None;
            }
        } else {
            match character {
                '"' | '\'' => quote = Some(character),
                '#' if previous_whitespace => return &input[..index],
                _ => {}
            }
        }
        previous_whitespace = character.is_whitespace();
    }
    input
}

fn parse_value(raw: &str) -> Option<String> {
    let value = strip_inline_comment(raw).trim();
    if value.is_empty() {
        return Some(String::new());
    }
    let first = value.chars().next()?;
    if first == '"' || first == '\'' {
        if value.len() < 2 || !value.ends_with(first) {
            return None;
        }
        let inner = &value[first.len_utf8()..value.len() - first.len_utf8()];
        return Some(if first == '"' {
            unescape_double_quoted(inner)
        } else {
            inner.into()
        });
    }
    Some(value.into())
}

fn unescape_double_quoted(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut characters = input.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            output.push(character);
            continue;
        }
        let Some(escaped) = characters.next() else {
            output.push('\\');
            break;
        };
        match escaped {
            'n' => output.push('\n'),
            'r' => output.push('\r'),
            't' => output.push('\t'),
            '"' => output.push('"'),
            '\\' => output.push('\\'),
            '$' => output.push('$'),
            '`' => output.push('`'),
            other => {
                output.push('\\');
                output.push(other);
            }
        }
    }
    output
}

fn escape_value(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    for character in input.chars() {
        match character {
            '\\' => output.push_str("\\\\"),
            '"' => output.push_str("\\\""),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            '$' => output.push_str("\\$"),
            '`' => output.push_str("\\`"),
            other => output.push(other),
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn defaults_match_the_legacy_contract() {
        let config = Config::default();
        assert_eq!(config.local_voice, "bf_lily");
        assert_eq!(config.local_speed, 1.0);
        assert_eq!(config.sentence_pause, 400);
        assert_eq!(config.stt_model, "parakeet-v3");
        assert_eq!(config.stt_language, "en");
        assert!(config.stt_cleanup);
        assert!(!config.stt_ai_cleanup);
        assert_eq!(config.stt_cleanup_model, DEFAULT_STT_CLEANUP_MODEL);
        assert_eq!(config.hotkeys, HotkeyConfig::default());
        assert_eq!(config.tts, TtsSettings::default());
        assert!(config.tts.is_kokoro());
        assert!(config.tts.credential_ref.is_none());
    }

    #[test]
    fn reads_quotes_comments_and_ignores_bad_numbers() {
        let config = Config::parse(
            "# comment\nLOCAL_VOICE='am_adam'\nLOCAL_SPEED=\"1.25\"\n\
             SENTENCE_PAUSE=250\nSTT_MODEL=parakeet-v2\nSTT_CLEANUP=off\n\
             STT_AI_CLEANUP=1\nTTS_BACKEND=\"legacy-cloud\"\n\
             LOCAL_SPEED=fast\nSENTENCE_PAUSE=soon\n",
        );
        assert_eq!(config.local_voice, "am_adam");
        assert_eq!(config.local_speed, 1.25);
        assert_eq!(config.sentence_pause, 250);
        assert_eq!(config.stt_model, "parakeet-v2");
        assert!(!config.stt_cleanup);
        assert!(config.stt_ai_cleanup);
        assert_eq!(
            config.extra().get("TTS_BACKEND").map(String::as_str),
            Some("legacy-cloud")
        );
    }

    #[test]
    fn environment_has_priority_over_the_file() {
        let environment = BTreeMap::from([
            ("LOCAL_SPEED".to_string(), "1.50".to_string()),
            ("STT_LANGUAGE".to_string(), "auto".to_string()),
            ("TTS_PROVIDER".to_string(), "http".to_string()),
        ]);
        let config = Config::parse_with_env(
            "LOCAL_SPEED=1.25\nSTT_LANGUAGE=en\nTTS_PROVIDER=kokoro\n",
            &environment,
        );
        assert_eq!(config.local_speed, 1.50);
        assert_eq!(config.stt_language, "auto");
        assert_eq!(config.tts.provider_id, "http");
    }

    #[test]
    fn readable_and_legacy_hotkeys_are_accepted() {
        let readable = Config::parse("READ_HOTKEY=\"ctrl+alt+k\"\n");
        assert_eq!(readable.hotkeys.speak.key_code, 40);
        assert!(readable
            .hotkeys
            .speak
            .modifiers
            .contains(Modifiers::CONTROL));
        assert!(readable.hotkeys.speak.modifiers.contains(Modifiers::OPTION));

        // NSEvent option+shift and CGEvent control+option raw values.
        let legacy = Config::parse("READ_HOTKEY=\"44:131074\"\nPAUSE_HOTKEY=\"49:262144\"\n");
        assert_eq!(legacy.hotkeys.speak, Hotkey::speak_default());
        assert!(legacy.hotkeys.pause.modifiers.contains(Modifiers::CONTROL));
        assert_eq!(hotkey_to_legacy(&Hotkey::speak_default()), "44:655360");
    }

    #[test]
    fn invalid_hotkeys_do_not_replace_defaults() {
        let config = Config::parse("READ_HOTKEY=plain\nPAUSE_HOTKEY=\"49:0\"\n");
        assert_eq!(config.hotkeys, HotkeyConfig::default());
    }

    #[test]
    fn tts_settings_use_a_secure_reference_not_a_secret() {
        let config = Config::parse(
            "TTS_PROVIDER=http\nTTS_MODEL=custom-model\n\
             TTS_ENDPOINT=\"https://tts.example.test/v1\"\n\
             TTS_CREDENTIAL_REF=\"keychain:tts\"\nTTS_API_KEY=do-not-copy\n",
        );
        assert_eq!(config.tts.provider_id, "http");
        assert_eq!(config.tts.model, "custom-model");
        assert_eq!(
            config.tts.endpoint_url(),
            Some("https://tts.example.test/v1")
        );
        assert_eq!(config.tts.credential_reference(), Some("keychain:tts"));
        assert!(!config.to_legacy_string().contains("do-not-copy"));
    }

    #[test]
    fn quoted_values_and_unknown_keys_survive_a_save_round_trip() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("nested/config");
        let mut config =
            Config::parse("LOCAL_VOICE=\"am_\\\"adam\\\"\"\nFUTURE_SETTING='keep # this'\n");
        config.tts.credential_ref = Some("keychain:tts".into());
        config.save_to(&path).unwrap();
        let loaded =
            Config::load_from_with_env(&path, std::iter::empty::<(String, String)>()).unwrap();
        assert_eq!(loaded.local_voice, "am_\"adam\"");
        assert_eq!(
            loaded.extra().get("FUTURE_SETTING").map(String::as_str),
            Some("keep # this")
        );
        assert_eq!(loaded.tts.credential_ref, config.tts.credential_ref);
        assert!(fs::read_to_string(path).unwrap().ends_with('\n'));
    }

    #[test]
    fn speak_alias_and_both_raw_hotkey_encodings_are_supported() {
        let readable = Config::parse("SPEAK_HOTKEY=\"ctrl+alt+k\"\n");
        assert_eq!(readable.hotkeys.speak.key_code, 40);

        // CGEvent raw option+shift and the NSEvent encoding written by Swift.
        let cg_event = Config::parse("SPEAK_HOTKEY=\"44:655360\"\n");
        assert_eq!(cg_event.hotkeys.speak, Hotkey::speak_default());
        let ns_event = Config::parse("READ_HOTKEY=\"44:131074\"\n");
        assert_eq!(ns_event.hotkeys.speak, Hotkey::speak_default());
    }

    #[test]
    fn unknown_keys_do_not_duplicate_known_provider_or_hotkey_keys() {
        let config = Config::parse(
            "SPEAK_HOTKEY=\"ctrl+alt+k\"\n\
             TTS_PROVIDER_ID=http\nTTS_API_MODEL=custom-model\n\
             TTS_API_ENDPOINT=\"https://tts.example.test/v1\"\n\
             FUTURE_SETTING=keep\n",
        );
        let output = config.to_legacy_string();
        assert_eq!(output.matches("SPEAK_HOTKEY=").count(), 1);
        assert!(!output.contains("READ_HOTKEY="));
        assert_eq!(output.matches("TTS_PROVIDER=").count(), 1);
        assert!(!output.contains("TTS_PROVIDER_ID="));
        assert_eq!(output.matches("TTS_API_MODEL=").count(), 1);
        assert!(!output.contains("TTS_MODEL="));
        assert_eq!(output.matches("TTS_API_ENDPOINT=").count(), 1);
        assert!(!output.contains("TTS_ENDPOINT="));
        assert!(output.contains("FUTURE_SETTING=\"keep\""));
    }

    #[test]
    fn provider_settings_are_shared_with_the_http_adapter() {
        let config = Config::parse(
            "TTS_PROVIDER_ID=http\nTTS_API_MODEL=custom-model\n\
             TTS_API_ENDPOINT=\"https://tts.example.test/v1\"\n\
             TTS_LANGUAGE=en-GB\nTTS_API_KEY_ENV=QUOTH_TEST_TTS_KEY\n",
        );
        assert_eq!(config.tts_provider, "http");
        assert_eq!(config.tts.provider_id, "http");
        assert_eq!(config.tts_api_model, "custom-model");
        assert_eq!(config.tts_api_endpoint, "https://tts.example.test/v1");
        assert_eq!(config.tts_language, "en-GB");
        assert_eq!(config.tts_api_key_env, "QUOTH_TEST_TTS_KEY");
        assert_eq!(
            config.tts.credential_ref.as_deref(),
            Some("QUOTH_TEST_TTS_KEY")
        );
    }

    #[test]
    fn local_tts_installation_requires_python_and_mlx_audio() {
        let directory = tempfile::tempdir().unwrap();
        let venv = directory.path().join("venv");
        let python = venv.join("bin/python3");
        fs::create_dir_all(python.parent().unwrap()).unwrap();
        fs::write(&python, b"python").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = fs::metadata(&python).unwrap().permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(&python, permissions).unwrap();
        }

        assert!(!local_tts_installed_at(&python));
        fs::create_dir_all(venv.join("lib/python3.12/site-packages/mlx_audio")).unwrap();
        assert!(local_tts_installed_at(&python));
        assert!(!local_tts_installed_at(
            &directory.path().join("missing-python")
        ));
    }

    #[test]
    fn a_change_starts_from_the_file_and_never_from_an_unreadable_one() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config");
        assert_eq!(Config::load_saved_from(&path).unwrap(), Config::default());

        std::fs::write(&path, "LOCAL_VOICE=\"am_eric\"\nFUTURE=\"kept\"\n").unwrap();
        let saved = Config::load_saved_from(&path).unwrap();
        assert_eq!(saved.local_voice, "am_eric");
        assert_eq!(
            saved.extra().get("FUTURE").map(String::as_str),
            Some("kept")
        );

        // A directory in place of the file stands in for any read failure.
        assert!(Config::load_saved_from(directory.path()).is_err());
    }
}
