# Quoth — Rust/Tauri rewrite and compatibility plan

Status: approved full rewrite. This is the public implementation and compatibility plan; it replaces the earlier internal implementation notes.

## Goals

- Replace the Swift application shell with a full Rust/Tauri rewrite.
- Preserve local Kokoro text to speech as the default provider and Parakeet/Whisper dictation on Apple Silicon, with optional local and HTTP API TTS providers.
- Keep preprocessing provider-independent and preserve the requested menu, hotkey, dictation, and clipboard behavior.
- Retain Python only for MLX inference and text processing.

## Architecture and Python boundary

The Rust/Tauri application shell (`src-tauri/`) owns native macOS integration: the menu bar, global hotkeys, audio capture and playback, the dictation panel, pasteboard delivery, settings, updates, provider selection, and local process/IPC management.

TTS uses a provider-neutral interface. **Kokoro is the default local provider**, backed by the existing Python MLX runtime. Optional local and HTTP API providers implement the same interface without changing preprocessing. HTTP API providers may require network access and securely stored credentials; their text or audio may leave the Mac.

The read-aloud pipeline is:

```text
raw text → existing format/domain front end → zyphra-textnorm → provider-neutral TTS request → provider/Misaki → audio
```

The existing format/domain front end remains `normalize.py` for PDF, LaTeX, Markdown, and scientific compatibility. **zyphra-textnorm 0.4.3** provides the Rust spoken-form normalization stage. Providers should not double-normalize: the selected provider/Misaki performs provider-specific phonemization after the provider-neutral request is created.

Python is not the application shell. It is used only for MLX inference and the existing compatibility text-processing helpers; zyphra-textnorm is a Rust library:

- **MLX inference:** `tts_server.py` for the default Kokoro provider, `stt_server.py` for Parakeet/Whisper STT, and the local LLM cleanup path in `stt_clean.py`.
- **Compatibility text processing:** `normalize.py` remains for PDF, LaTeX, Markdown, and scientific compatibility, with deterministic/LLM transcript cleanup helpers.

The Rust/Tauri layer communicates with local helpers over IPC or Unix sockets and with HTTP providers over HTTPS. Model downloads are one-time network operations; default local speech generation, transcription, and text processing remain on-device.

## Compatibility contracts

- Preserve the existing local configuration keys and defaults, including `LOCAL_VOICE`, `LOCAL_SPEED`, `SENTENCE_PAUSE`, `STT_MODEL`, `STT_LANGUAGE`, `STT_CLEANUP`, `STT_AI_CLEANUP`, and `STT_CLEANUP_MODEL`.
- Preserve the provider-neutral TTS interface, with Kokoro as the default local provider and optional local/HTTP API adapters. Preprocessing must remain provider-independent, and HTTP API credentials must use secure storage.
- Preserve customizable global hotkeys through **Hotkeys…**, with the existing read-aloud, pause/resume, and dictation defaults as initial values.
- Preserve the top-level **Dictation** and **Text to Speech** submenus, **Speech Speed**, voice mixing, sentence pause, and local installation action.
- Preserve dictation's editable, non-activating panel. Existing text is preserved and new dictation is appended; live partials and final cleanup affect only the newly dictated portion.
- Preserve **Copy & Close**, which copies the transcript and closes the panel, along with pasteboard promise/read-receipt delivery and clipboard restoration.
- Preserve local model selection, one-time model downloads, Microphone and Accessibility permissions, secure-input limitations, signing, DMG distribution, and self-update behavior.
- Keep the house repository at `https://git.dromey.ca/CODE/Quoth` and the public GitHub repository at `https://github.com/DoughRing/Quoth`.

## Third-party notices

The preprocessing stage uses [zyphra-textnorm 0.4.3](https://github.com/Zyphra/zyphra-textnorm), whose multi-license notice set is `MIT AND Apache-2.0 AND Unicode-3.0`. Distributions must retain the upstream `LICENSE`, `NOTICE`, and `licenses/` texts, including the NeMo Apache-2.0, sacremoses MIT, and Unicode CLDR Unicode-3.0 notices, with the app and release notices.

## Validation phases

1. **Rust/Tauri build:** compile the application shell and verify native menu-bar, hotkey, audio, window, and IPC integration.
2. **Provider and Python boundary checks:** run the MLX inference and text-processing tests, including TTS/STT protocol, compatibility front-end, zyphra-textnorm pipeline, provider-adapter, and secure-credential checks.
3. **Compatibility checks:** verify configuration defaults, hotkeys, menu labels, dictation preservation, **Copy & Close**, pasteboard behavior, permissions, and uninstall behavior.
4. **End-to-end validation:** exercise default local TTS and dictation plus an optional HTTP API provider, confirm one-time downloads, and verify offline default processing after setup.
5. **Release and documentation checks:** validate signing, updates, DMG contents, repository links, third-party license notices, and the absence of personal paths and legacy vendor references.

Repositories: [house GitLab](https://git.dromey.ca/CODE/Quoth) · [GitHub](https://github.com/DoughRing/Quoth).
