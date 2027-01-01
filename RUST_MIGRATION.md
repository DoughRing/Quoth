# Quoth Rust/Tauri migration and test plan

This is the plan for the approved full Rust/Tauri rewrite. The existing Swift,
Python, shell, and release files are the parity baseline; they are not deleted
by this migration-planning change.

## Architecture and feature parity

Rust/Tauri owns the menu-bar UI, global hotkeys, settings, dictation panel,
pasteboard delivery, and managed helper processes. Python remains the MLX
runtime boundary for the default local Kokoro, mlx-audio STT, and optional
dictation LLM paths; the Rust UI must not require MLX or a running Python
process to start.

TTS uses a provider-neutral interface and registry. Kokoro remains the default
local provider. An optional HTTP provider can be registered and configured
with its endpoint, timeout, and optional API credential without leaking
provider-specific types into the UI or dictation code. Selecting that provider
is explicit and may require network access; the default local path needs no
API credential and no cloud request after its one-time model download. Update
checks and on-demand model downloads remain the other explicit network uses.

Before release, demonstrate parity for:

- **Read aloud:** selection copy, PDF/LaTeX/Markdown normalization, local-only
  Kokoro playback, sentence pipeline, stop, pause/resume, respeak/progress,
  voice mixer, mute handling, and daemon fallback. The default local path has
  no cloud TTS, API key, Keychain credential, engine selector, or TTS LLM
  rewrite pass; an explicitly selected HTTP provider may use its optional
  credential and network connection.
- **Dictation:** menu and hold-to-talk entry points, non-activating editable
  panel, live confirmed/tentative text, model/language selection, deterministic
  cleanup, optional dictation AI cleanup with fallback, microphone permission,
  target-app capture, Paste, Copy & Close, Clear, and Escape.
- **Application behavior:** customizable hotkeys, install/local-environment
  flow, helper deployment, update menu, and existing uninstall behavior.

### Not yet at parity

The Rust app does not have these Swift features yet:

- the **Voice Mixer** window (`LOCAL_VOICE` in the config file still accepts a
  voice or a blend);
- the pulsing menu-bar icon and the reading progress percentage;
- respeaking from the current position when the voice or speed changes (changes
  apply from the next reading);
- dimming tentative words in live dictation;
- a **Provider** menu item (set `TTS_PROVIDER` in the config file instead).

## Configuration compatibility

Keep `~/.config/quoth/config` and the `KEY="value"` format readable and writable.
Support blank lines, comments, single- or double-quoted values, unknown/legacy
keys, and atomic saves. Preserve the existing defaults:

```text
LOCAL_VOICE=bf_lily
LOCAL_SPEED=1.0
SENTENCE_PAUSE=400
STT_MODEL=parakeet-v3
STT_LANGUAGE=en
STT_CLEANUP=on
STT_AI_CLEANUP=off
STT_CLEANUP_MODEL=mlx-community/gemma-3-12b-it-qat-4bit
READ_HOTKEY=44:655360
PAUSE_HOTKEY=49:524288
DICTATE_HOTKEY=39:655360
TTS_PROVIDER=kokoro
TTS_LANGUAGE=en
TTS_API_ENDPOINT=http://127.0.0.1:8080/v1/audio/speech
TTS_API_MODEL=default
TTS_API_KEY_ENV=QUOTH_TTS_API_KEY
```

Environment variables retain priority over the file, which retains priority
over defaults. Provider selection and HTTP provider settings follow the same
precedence. HTTP credentials remain optional and are never required by the
default Kokoro path. Preserve voice-mixer specifications and STT model
identifiers; invalid numeric values must not silently replace a valid setting.
Configuration tests must cover both the app and the Python/shell consumers.

## Hotkey and dictation contracts

- Capture key-down and key-up events without blocking the event tap. Defaults
  remain `⌥⇧/` (speak/stop), `⌥Space` (pause/resume), and `⌥⇧'` (hold to
  dictate). Ignore auto-repeat for actions, consume the dictation key-up even
  if modifiers were released first, and consume pause only while playback is
  active. Reinstall the tap after Accessibility is granted or the tap is
  disabled. Selection capture still simulates `⌘C` and waits for the clipboard.
- Keep the existing text in the editor when a new recording starts. Maintain a
  separate provisional dictation segment so live partials never overwrite the
  user's text. A non-empty final transcript replaces only that segment and
  appends it to the preserved text. Cancel, error, empty transcription, and a
  subsequent restart must not erase prior text or user edits.
- Treat an empty/whitespace final transcription as “No speech detected”: keep
  the preserved text, discard only the provisional segment, skip AI cleanup,
  and leave the panel editable with an appropriate status message.
- **Copy & Close** (`⌥⏎` and the copy action) copies the exact non-blank
  transcript and closes the panel. It is distinct from Paste and does not
  synthesize `⌘V` or start pasteboard restoration.
- Paste delivery snapshots every pasteboard item and type, offers the transcript
  through a promise, and uses the provider read as the receipt. Restore the
  snapshot only for the matching generation and unchanged pasteboard change
  count. Ignore stale callbacks and do not overwrite an externally changed
  clipboard. If the target never reads, leave the transcript as a plain string
  and show the existing unread-paste status.

## Python MLX runtime boundary

Rust launches the existing managed Python environment and scripts over the
current Unix-socket protocols. Preserve TTS and STT model registries, lazy
model loading, partial/final/cleaned events, cancellation, managed/idle
lifecycle, logs, and one-time model downloads. Dictation AI cleanup remains
the only LLM cleanup pass and falls back to deterministic/raw text on error or
faithfulness-guard rejection. Bundle all required scripts and the installer;
never make the Tauri frontend depend on Python imports.

## Preprocessing and third-party notices

The Rust pipeline keeps source-specific cleanup separate from spoken-form normalization:

**raw text → `normalize.py --frontend-only` → zyphra-textnorm 0.4.3 → provider request → playback**

The Python helper remains responsible for PDF, LaTeX, Markdown, and scientific compatibility. The native `zyphra-textnorm` crate handles generic spoken forms before any TTS provider, preventing double normalization. Its Rust 1.88 minimum and MIT/Apache-2.0/Unicode-3.0 notices are recorded in `THIRD_PARTY_NOTICES.md` and `third_party/zyphra-textnorm/`.

## Packaging, signing, updater, and public release

Preserve `com.quoth.app`, macOS 13+ Apple Silicon support, accessory
(`LSUIElement`) behavior, icon, microphone usage description, helper resources,
and DMG drag-to-install layout. Tauri's generated bundle metadata must not
lose those settings.

Build and sign with the reusable Quoth identity. The keychain password comes from
`QUOTH_SIGNING_KEYCHAIN_PASSWORD` or a local mode-0600 file under the Quoth config
directory; it is never committed to the repository. The updater must retain the
stable `quoth.dmg` asset plus versioned assets, daily/manual checks, skip-version
behavior, download verification, same-certificate designated-requirement
checks, staged replacement, relaunch, and preservation of permissions/config.

Public-release checks are a gate, not a formality:

1. Run formatting, Clippy, Rust tests, the existing Python/shell tests, and a
   clean Tauri release build.
2. Verify the app and nested helpers with `codesign --verify --deep --strict`;
   mount the DMG and smoke-test a clean install and an update from the same
   signing identity. Check that a differently signed update is rejected.
3. Manually smoke-test hotkeys, microphone/Accessibility permissions, live and
   empty dictation, restart preservation, Copy & Close, paste/read/timeout
   restoration, and update relaunch on macOS. These are not automated GUI
   unit tests.
4. Check release notes and both DMG assets, public documentation links, and
   the repository's secret-scan requirement before the first push outside the
   house GitLab. Run `python3 tests/public_audit.py` as a repeatable check for
   known provider names, local home paths, and signing-password artifacts.
   Public files must contain no committed credentials, local absolute paths,
   unintended cloud TTS configuration, or debug artifacts.

## Test layers

The new files under `src-tauri/tests/` are deliberately backend-independent
contract scaffolds: they use only the Rust standard library and local pure
models, so they can be compiled with `rustc --test` independently of the
backend modules and without a Cargo manifest. They are not a substitute for
backend unit tests; add module-level tests as those modules land.

- `config_compat.rs`: defaults, legacy parsing, unknown keys, numeric fallback,
  and environment precedence.
- `dictation_state.rs`: hotkey reduction, restart preservation, empty final
  transcription, and Copy & Close action selection.
- `pasteboard_state.rs`: read receipt, timeout, stale generation, and external
  clipboard-change decisions.
- `release_contract.rs`: dotted-version/update ordering and release asset
  naming without network or GUI dependencies.
- `tts_provider.rs`: default Kokoro selection, mock provider registration,
  unknown-provider errors, and configurable HTTP settings with optional API
  credentials and explicit network behavior.

Once the Cargo scaffold exists, run `cargo fmt --check`,
`cargo clippy --all-targets -- -D warnings`, and `cargo test`. Keep real event
taps, AppKit pasteboards, microphones, MLX models, and DMG mounting in the
manual macOS smoke layer rather than fragile automated GUI tests.
