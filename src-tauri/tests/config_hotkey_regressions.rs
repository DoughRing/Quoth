use std::fs;

use quoth::config::{Config, ConfigError};
use quoth::hotkeys::{Hotkey, Modifiers};

fn no_environment() -> std::iter::Empty<(String, String)> {
    std::iter::empty()
}

#[test]
fn installer_aliases_do_not_backfill_over_custom_values() {
    let config = Config::parse(
        "SPEAK_HOTKEY=\"ctrl+alt+k\"\n\
         TTS_MODEL=custom-model\n\
         TTS_ENDPOINT=\"https://custom.example.test/speech\"\n\
         TTS_CREDENTIAL_REF=keychain:custom\n\
         READ_HOTKEY=\"44:655360\"\n\
         TTS_API_MODEL=default\n\
         TTS_API_ENDPOINT=\"http://127.0.0.1:8080/v1/audio/speech\"\n\
         TTS_API_KEY_ENV=QUOTH_TTS_API_KEY\n",
    );

    assert_eq!(config.hotkeys.speak.key_code, 40);
    assert_eq!(config.tts.model, "custom-model");
    assert_eq!(config.tts.endpoint, "https://custom.example.test/speech");
    assert_eq!(
        config.tts.credential_ref.as_deref(),
        Some("keychain:custom")
    );

    let output = config.to_legacy_string();
    assert!(output.contains("SPEAK_HOTKEY="));
    assert!(output.contains("TTS_API_MODEL=\"custom-model\""));
    assert!(output.contains("TTS_API_ENDPOINT=\"https://custom.example.test/speech\""));
    assert!(output.contains("TTS_API_KEY_ENV=\"keychain:custom\""));
}

#[test]
fn canonical_conflicts_and_reverse_order_backfills_are_resolved() {
    let canonical = Config::parse("READ_HOTKEY=ctrl+alt+k\nSPEAK_HOTKEY=ctrl+shift+j\n");
    assert_eq!(canonical.hotkeys.speak.key_code, 38);

    let legacy_custom = Config::parse(
        "TTS_API_MODEL=default\n\
         TTS_MODEL=custom-model\n\
         TTS_API_ENDPOINT=http://127.0.0.1:8080/v1/audio/speech\n\
         TTS_ENDPOINT=https://custom.example.test/speech\n\
         TTS_API_KEY_ENV=QUOTH_TTS_API_KEY\n\
         TTS_CREDENTIAL_REF=keychain:custom\n",
    );
    assert_eq!(legacy_custom.tts.model, "custom-model");
    assert_eq!(
        legacy_custom.tts.endpoint,
        "https://custom.example.test/speech"
    );
    assert_eq!(
        legacy_custom.tts.credential_ref.as_deref(),
        Some("keychain:custom")
    );
}

#[test]
fn canonical_serialization_uses_documented_keys_and_defaults() {
    let output = Config::default().to_legacy_string();
    assert!(output.contains("SPEAK_HOTKEY="));
    assert!(output.contains("TTS_API_MODEL=\"default\""));
    assert!(!output.contains("READ_HOTKEY="));
    assert!(!output.contains("TTS_MODEL="));
}

#[test]
fn malformed_environment_values_keep_valid_file_settings() {
    let config = Config::parse_with_env(
        "LOCAL_VOICE=am_adam\nLOCAL_SPEED=1.25\nSENTENCE_PAUSE=250\nSTT_CLEANUP=on\n",
        [
            ("LOCAL_VOICE", ""),
            ("LOCAL_SPEED", "not-a-number"),
            ("SENTENCE_PAUSE", "soon"),
            ("STT_CLEANUP", "perhaps"),
        ],
    );

    assert_eq!(config.local_voice, "am_adam");
    assert_eq!(config.local_speed, 1.25);
    assert_eq!(config.sentence_pause, 250);
    assert!(config.stt_cleanup);

    let zero = Config::parse_with_env("LOCAL_SPEED=1.25\n", [("LOCAL_SPEED", "0")]);
    assert_eq!(zero.local_speed, 1.25);

    let repeated = Config::parse("LOCAL_SPEED=1.0\nLOCAL_SPEED=1.5\n");
    assert_eq!(repeated.local_speed, 1.5);
}

#[test]
fn unreadable_file_still_applies_environment_overrides() {
    let directory = tempfile::tempdir().unwrap();
    // Reading a directory fails on macOS, unlike a missing-file NotFound error.
    let config = Config::load_from_with_env(
        directory.path(),
        [("LOCAL_SPEED", "1.75"), ("STT_LANGUAGE", "auto")],
    )
    .unwrap();

    assert_eq!(config.local_speed, 1.75);
    assert_eq!(config.stt_language, "auto");
}

#[test]
fn production_load_and_save_reject_duplicate_hotkeys_and_zero_speed() {
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("config");
    fs::write(
        &input,
        "SPEAK_HOTKEY=\"ctrl+alt+k\"\nPAUSE_HOTKEY=\"ctrl+alt+k\"\n",
    )
    .unwrap();
    assert!(matches!(
        Config::load_from_with_env(&input, no_environment()),
        Err(ConfigError::Validation(_))
    ));

    let mut duplicate = Config::default();
    duplicate.hotkeys.pause = duplicate.hotkeys.speak.clone();
    assert!(duplicate
        .save_to(directory.path().join("duplicate"))
        .is_err());

    let mut zero = Config::default();
    zero.local_speed = 0.0;
    assert!(zero.save_to(directory.path().join("zero")).is_err());
}

#[test]
fn readable_colon_and_plus_hotkeys_are_accepted() {
    let colon = Hotkey::parse("ctrl+:").unwrap();
    assert_eq!(colon.key_code, 41);
    assert_eq!(colon.key_name, ";");
    assert!(colon.modifiers.contains(Modifiers::CONTROL));
    assert!(colon.modifiers.contains(Modifiers::SHIFT));

    for input in ["ctrl++", "ctrl+plus", "⌥+"] {
        let plus = Hotkey::parse(input).unwrap();
        assert_eq!(plus.key_code, 24, "input: {input}");
        assert_eq!(plus.key_name, "=", "input: {input}");
        assert!(plus.modifiers.contains(Modifiers::SHIFT), "input: {input}");
    }
}

#[test]
fn raw_key_names_have_one_consistent_round_trip_mapping() {
    for code in 0..=127 {
        let input = format!("{code}:262144");
        let raw = Hotkey::parse(&input).unwrap();
        let readable = Hotkey::parse(&raw.to_config_string()).unwrap();
        assert_eq!(readable, raw, "input: {input}");
    }

    let unknown = Hotkey::parse("999:262144").unwrap();
    assert_eq!(Hotkey::parse(&unknown.to_config_string()).unwrap(), unknown);

    let function = Hotkey::parse("105:262144").unwrap();
    assert_eq!(function.key_name, "f13");
}
