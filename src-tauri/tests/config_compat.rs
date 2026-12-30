//! Standalone config-compatibility contract scaffold.
//!
//! This intentionally has no backend imports: it can be run with
//! `rustc --test src-tauri/tests/config_compat.rs` before the Rust app exists.

use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
struct Config {
    local_voice: String,
    local_speed: f64,
    sentence_pause: i32,
    stt_model: String,
    stt_language: String,
    stt_cleanup: bool,
    stt_ai_cleanup: bool,
    stt_cleanup_model: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            local_voice: "bf_lily".into(),
            local_speed: 1.0,
            sentence_pause: 400,
            stt_model: "parakeet-v3".into(),
            stt_language: "en".into(),
            stt_cleanup: true,
            stt_ai_cleanup: false,
            stt_cleanup_model: "mlx-community/gemma-3-12b-it-qat-4bit".into(),
        }
    }
}

impl Config {
    fn apply(&mut self, key: &str, value: &str) {
        match key {
            "LOCAL_VOICE" => self.local_voice = value.into(),
            "LOCAL_SPEED" => {
                if let Ok(parsed) = value.parse() {
                    self.local_speed = parsed;
                }
            }
            "SENTENCE_PAUSE" => {
                if let Ok(parsed) = value.parse() {
                    self.sentence_pause = parsed;
                }
            }
            "STT_MODEL" => self.stt_model = value.into(),
            "STT_LANGUAGE" => self.stt_language = value.into(),
            "STT_CLEANUP" => {
                self.stt_cleanup = matches!(value, "on" | "true" | "1");
            }
            "STT_AI_CLEANUP" => {
                self.stt_ai_cleanup = matches!(value, "on" | "true" | "1");
            }
            "STT_CLEANUP_MODEL" => self.stt_cleanup_model = value.into(),
            _ => {} // Unknown and legacy cloud keys are ignored.
        }
    }
}

fn unquote(value: &str) -> &str {
    let value = value.trim();
    if value.len() >= 2
        && ((value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\'')))
    {
        &value[1..value.len() - 1]
    } else {
        value
    }
}

fn parse(input: &str) -> Config {
    let mut config = Config::default();
    for line in input.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        config.apply(key.trim(), unquote(value));
    }
    config
}

fn with_environment(mut config: Config, environment: &BTreeMap<String, String>) -> Config {
    for (key, value) in environment {
        config.apply(key, value);
    }
    config
}

#[test]
fn defaults_match_the_legacy_contract() {
    let config = Config::default();
    assert_eq!(config.local_voice, "bf_lily");
    assert_eq!(config.local_speed, 1.0);
    assert_eq!(config.sentence_pause, 400);
    assert_eq!(config.stt_model, "parakeet-v3");
    assert!(config.stt_cleanup);
    assert!(!config.stt_ai_cleanup);
}

#[test]
fn reads_quoted_legacy_config_and_ignores_unknown_keys() {
    let config = parse(
        "# comment\nLOCAL_VOICE='am_adam'\nLOCAL_SPEED=\"1.25\"\n\
         STT_MODEL=parakeet-v2\nSTT_CLEANUP=off\nSTT_AI_CLEANUP=1\n\
         TTS_BACKEND=\"legacy-cloud\"\nLLM_CLEANUP=\"on\"\n",
    );
    assert_eq!(config.local_voice, "am_adam");
    assert_eq!(config.local_speed, 1.25);
    assert_eq!(config.stt_model, "parakeet-v2");
    assert!(!config.stt_cleanup);
    assert!(config.stt_ai_cleanup);
    assert_eq!(config.sentence_pause, 400);
}

#[test]
fn environment_has_priority_over_the_file() {
    let file = parse("LOCAL_SPEED=1.25\nSTT_LANGUAGE=en\n");
    let environment = BTreeMap::from([
        ("LOCAL_SPEED".to_string(), "1.50".to_string()),
        ("STT_LANGUAGE".to_string(), "auto".to_string()),
    ]);
    let config = with_environment(file, &environment);
    assert_eq!(config.local_speed, 1.50);
    assert_eq!(config.stt_language, "auto");
}

#[test]
fn invalid_numbers_do_not_replace_valid_values() {
    let mut config = parse("LOCAL_SPEED=1.25\nSENTENCE_PAUSE=250\n");
    config.apply("LOCAL_SPEED", "fast");
    config.apply("SENTENCE_PAUSE", "soon");
    assert_eq!(config.local_speed, 1.25);
    assert_eq!(config.sentence_pause, 250);
}
