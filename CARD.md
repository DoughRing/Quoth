---
name: Quoth
home: CODE
status: active
updated: 2027-01-01
summary: Rust/Tauri macOS menu-bar app for local Kokoro speech and Parakeet/Whisper dictation, with text normalization, customizable hotkeys, and on-device MLX inference.
uses: []
repository: git.dromey.ca/CODE/Quoth
---

# Quoth — Rust/Tauri speech and dictation

## What it is

A macOS (13+) Apple Silicon menu-bar app for reading selected text aloud and dictating locally. The application is being fully rewritten in Rust/Tauri, with a provider-neutral TTS interface: Kokoro remains the default local provider, and other local models or HTTP APIs can be added without changing the UI or playback pipeline. Python remains the runtime for the pinned MLX inference and text-processing helpers. The app supports PDF/LaTeX/Markdown cleanup, deterministic and optional local-LLM dictation cleanup, customizable global hotkeys, and a self-signed DMG with updates.

## Where things are

- **Rust/Tauri application:** `src-tauri/src/` — `app/` has one module per feature (panel, dictation, reading, tray, updates); `tts/` has the pipeline and playback
- **Frontend:** `frontend/`
- **Python MLX runtime:** `tts_server.py`, `stt_server.py`, `stt_clean.py`
- **Text processing and legacy orchestration:** `normalize.py`, `speak.sh`, `quoth-audio.swift`
- **Local environment and packaging:** `install-local.sh`, `install.command`, `build-dmg.sh`, `release.sh`, `uninstall.command`
- **Design and migration records:** `PRINCIPLES.md`, `PLAN.md`, `RUST_MIGRATION.md`, `CHANGELOG.md`
- **Tests and benchmarks:** `tests/`, `src-tauri/tests/`
- **Landing page:** `docs/`

## Status

Active Rust/Tauri rewrite with native tray menus, global hotkeys, microphone/STT dictation, provider-neutral TTS, and frontend event wiring. The Swift implementation remains a behavioral reference.

Next: finish the manual checks that need real hardware (microphone, pasting into other apps, a live update), then cut a release. Features the Rust app still lacks are listed under “Not yet at parity” in `RUST_MIGRATION.md`.
