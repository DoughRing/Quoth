---
name: Quoth
home: CODE
status: active
updated: 2026-12-30
summary: Rust/Tauri macOS menu-bar app for local Kokoro speech and Parakeet/Whisper dictation, with text normalization, customizable hotkeys, and on-device MLX inference.
uses: []
repository: git.dromey.ca/CODE/Quoth
---

# Quoth — Rust/Tauri speech and dictation

## What it is

A macOS (13+) Apple Silicon menu-bar app for reading selected text aloud and dictating locally. The application is being fully rewritten in Rust/Tauri, with a provider-neutral TTS interface: Kokoro remains the default local provider, and other local models or HTTP APIs can be added without changing the UI or playback pipeline. Python remains the runtime for the pinned MLX inference and text-processing helpers. The app supports PDF/LaTeX/Markdown cleanup, deterministic and optional local-LLM dictation cleanup, customizable global hotkeys, and a self-signed DMG with updates.

## Where things are

- **Rust/Tauri application:** `src-tauri/` (configuration, hotkeys, transcript state, provider and native app integration)
- **Frontend:** `frontend/`
- **Python MLX runtime:** `tts_server.py`, `stt_server.py`, `stt_clean.py`
- **Text processing and legacy orchestration:** `normalize.py`, `speak.sh`, `quoth-audio.swift`
- **Local environment and packaging:** `install-local.sh`, `install.command`, `build-dmg.sh`, `release.sh`, `uninstall.command`
- **Design and migration records:** `PRINCIPLES.md`, `PLAN.md`, `RUST_MIGRATION.md`, `CHANGELOG.md`
- **Tests and benchmarks:** `tests/`, `src-tauri/tests/`
- **Landing page:** `docs/`

## Status

Active Rust/Tauri rewrite with native tray menus, global hotkeys, microphone/STT dictation, provider-neutral TTS, and frontend event wiring. The Swift implementation remains a behavioral reference.

Next: perform manual macOS GUI, microphone, hotkey, updater, and DMG smoke tests, then cut a release. Voice Mixer remains unavailable in the Rust/Tauri frontend; playback pause currently uses the existing stop/restart path.
