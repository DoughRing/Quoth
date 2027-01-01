# Quoth — Design Principles

This document defines the working principles that govern the implementation.
Every change must be consistent with these rules.

The current application is **Rust/Tauri**. The Swift/AppKit and Bash
implementation is legacy: those files may remain for migration, tests, or
standalone-helper compatibility, but they are not the current application
architecture.


## Architecture

Quoth has these components:

| Component | Language | Role |
|---|---|---|
| Rust/Tauri application and backend | Rust | Menu-bar application, native OS integration, global hotkeys, playback and dictation state, provider selection/registry, process lifecycle, configuration, and backend IPC. |
| Tauri frontend / UI layer | Tauri frontend | Menu-bar UI, dictation panel, settings and hotkey editor, and error/update dialogs. It communicates with the Rust backend through commands and events. |
| TTS provider interface and registry | Rust | Common synthesis boundary for the default Kokoro provider, other local models, and HTTP API providers. Provider-specific types stay behind this interface. |
| Rust preprocessing pipeline | Rust | Provider-independent compatibility cleanup followed by native `zyphra-textnorm` 0.4.3 spoken-form normalization before synthesis. |
| Python MLX runtime | Python | Persistent local inference daemons: `tts_server.py` for the default Kokoro provider and `stt_server.py` for dictation. |
| Python compatibility text processing | Python | Optional `normalize.py` adapter for existing PDF/LaTeX/Markdown cleanup, plus `stt_clean.py` for deterministic dictation cleanup and the optional dictation LLM guard. |
| Legacy Swift/Bash files | Swift/Bash | Migration, reference, and compatibility helpers only; not the current app or its primary orchestration layer. |

The Rust backend owns application state and native resources. The frontend does
not own model processes, global event taps, audio playback, provider credentials,
or the canonical configuration. Python is a runtime boundary for MLX inference
and compatibility text processing, not a second user-interface application.
Native Rust preprocessing is part of the backend, not a provider-specific stage.

TTS is provider-neutral. **Kokoro remains the default local provider**, backed
by the existing Python MLX runtime. Other local models and HTTP API providers
implement the same provider interface as adapters, so adding one does not change
preprocessing, the UI, dictation, or playback. The data flow is:

```
Tauri frontend -> Rust backend -> preprocessing pipeline -> TTS provider registry -> selected provider
                                                                                                      |
                                                                                                      +-> Kokoro/local adapter -> tts_server.py (default)
                                                                                                      +-> HTTP API adapter -> HTTP(S) endpoint
```

The Rust backend owns cancellation, playback state, credentials, and any status
IPC. Legacy `TEXT_FILE`/`STATUS_FILE` interchange may remain when the shell
helpers are used, but it is not a reason to make Swift or Bash the current
architecture.

Dictation is a deliberate bidirectional exception. The Rust backend opens a
session with `stt_server.py` (start -> audio chunks -> partial events -> stop ->
final), allowing live partials to reach the panel while recording. TTS remains
a one-way generation request from the backend's perspective.


## Provider-neutral TTS and MLX boundary

Quoth's default TTS path is local-only: Kokoro via mlx-audio on Apple Silicon.
Dictation remains local-only through mlx-audio STT models, and the optional
Dictation AI Cleanup pass uses a local LLM through `mlx-lm`.

TTS has four separate stages. Each stage has a provider-neutral boundary:

| Stage | Owner | Contract |
|---|---|---|
| Text preprocessing | Rust preprocessing pipeline; optional `normalize.py` compatibility adapter | Run compatibility cleanup first, then native `zyphra-textnorm` 0.4.3 spoken-form normalization. The result is independent of the selected provider. |
| Synthesis | Provider registry and adapters | Accept preprocessed text and return audio/audio stream through the common provider interface. Kokoro is the default; local-model and HTTP API adapters are optional. |
| Credentials | Rust backend + secure storage/provider config | Resolve optional HTTP API credentials separately from synthesis. The default Kokoro path requires no API credential. |
| Playback | Rust/native audio layer | Play the returned audio without depending on the provider's transport, model, or credential type. |

### Preprocessing order and compatibility boundary

The confirmed native spoken-form stage is **`zyphra-textnorm` 0.4.3**, used as a
Rust dependency with default features disabled and the `lang-en` and `prepass`
features. It implements the `PreprocessStage` boundary and receives the language
explicitly; it does not know which TTS provider will synthesize the result.

The provider-neutral order is fixed:

1. **Compatibility cleanup (optional):** when available, the Rust
   `PythonNormalizer` adapter invokes `normalize.py` through its existing
   stdin/stdout interface. This preserves source-specific PDF/LaTeX/Markdown
   cleanup for legacy consumers. If the helper is absent or fails, the original
   text continues.
2. **Native spoken-form normalization:** `zyphra-textnorm` 0.4.3 processes the
   last successfully cleaned text. Its prepass handles common Markdown and
   mathematical notation before its language grammar runs.
3. **Provider synthesis:** the resulting text enters the same provider registry
   regardless of provider. Credentials and playback remain downstream.

If `zyphra-textnorm` does not support the language or fails, the last
successfully cleaned text is passed downstream rather than losing the utterance.
`normalize.py` is therefore a compatibility boundary, not a mandatory Python
startup dependency or a second provider abstraction. `stt_clean.py` remains
dictation-specific and is not inserted into this TTS ordering.

The Rust application requires **Rust 1.88 or newer** (`rust-version = "1.88"`);
`zyphra-textnorm` 0.4.3 has the same minimum toolchain requirement. Builds with
an older Rust toolchain are unsupported.

`zyphra-textnorm` 0.4.3 is licensed **MIT AND Apache-2.0 AND Unicode-3.0**.
Quoth's Unlicense does not replace its third-party notices. Source and public
release distributions must retain the upstream `LICENSE`, `NOTICE`, and
`licenses/` texts, including the Zyphra, NVIDIA NeMo, sacremoses, and Unicode
CLDR attributions.

- Requires macOS 13+ and Apple Silicon (M1 or later) for the default local MLX
  path.
- If the local TTS environment is missing, **Install Local TTS…** in the
  **Text to Speech** section offers the installer. The installer creates the
  shared Python venv with `mlx-audio` and `mlx-lm`; `mlx-lm` serves Dictation AI
  Cleanup only.
  Legacy `TTS_BACKEND` and `TTS_BACKENDS_INSTALLED` keys may remain as unknown
  compatibility keys, but do not select a provider.
- The default local path makes no cloud request after its one-time model
  download and needs no API credential. An explicitly selected HTTP provider
  may require network access and securely stored credentials; its text or audio
  may leave the Mac.
- Model downloads and release/update checks may use the network. Default local
  speech generation, transcription, and text processing remain on-device;
  optional HTTP synthesis is the explicit exception.

The Rust backend starts, stops, and monitors Python helpers using the shared
venv and communicates with HTTP providers over HTTP(S). It must not require
Python to render the UI, handle hotkeys, or manage the menu bar.


## User-facing contract

### Menu structure

The menu bar has grouped **Dictation** and **Text to Speech** sections, with
selectable options shown as check items. The following entries are part of the
user-facing contract:

- **Dictation**
  - **Dictate…** opens the dictation panel.
  - **Model entries** select the local STT model.
  - **Language entries** select the dictation language hint.
  - **Deterministic Cleanup** controls filler removal.
  - **Dictation AI Cleanup** controls the optional local-LLM post-pass.
- **Text to Speech**
  - **Provider** selects a registered TTS provider. **Kokoro (local, default)**
    remains the initial/default choice; optional local and HTTP API providers
    are available when configured. The Rust app reads this from `TTS_PROVIDER`
    in the config file and has no menu item for it yet.
  - **Voice Mixer…** configures the local Kokoro voice mix (not yet available in
    the Rust app; see `RUST_MIGRATION.md`).
  - **Speech Speed** selects playback speed.
  - **Sentence Pause…** configures the pause between sentences.
  - **Install Local TTS…** appears when the local environment is missing.
- **Hotkeys…** opens the customizable global-hotkey settings.

Update, permission, and quit items may also be present, but must not replace or
obscure the two primary sections.

### Speech Speed

**Speech Speed** is a Text to Speech setting with a supported range of **0.5×
to 2.0×** and a default of **1.0×**. It is persisted as `LOCAL_SPEED`.

Settings take effect without reinstalling the app. Changing voice or speed
while audio is playing respeaks from approximately the current position rather
than restarting the entire text. Rapid changes are debounced so that clicking
through speed options produces one respeak. (Not yet in the Rust app, where a
change applies from the next reading; see `RUST_MIGRATION.md`.)

**Sentence Pause** is persisted as `SENTENCE_PAUSE`, defaults to 400 ms at 1×
speed, and scales inversely with speed. For example, a 400 ms pause at 2× speed
becomes 200 ms. Numeric values are validated and invalid values fall back to
the default.

### Customizable hotkeys

The defaults remain:

| Action | Default | Behavior |
|---|---|---|
| Read aloud / stop | `⌥⇧/` | Toggle read-aloud playback. |
| Pause / resume | `⌥Space` | Toggle pause only while audio is playing or paused; otherwise the key passes through. |
| Dictation | `⌥⇧'` | Hold to record; release to stop. |

**Hotkeys…** makes all three shortcuts customizable. Changes are saved and take
effect without reinstalling the app. A modifier-less global shortcut is not
accepted because it would swallow ordinary typing. Invalid saved values fall
back to the defaults.

Dictation uses key-down/key-up semantics: key-down starts recording, autorepeat
does not restart it, and key-up stops it. Releasing a modifier before the key
still stops an active dictation. The read-aloud and pause shortcuts retain
their toggle behavior.

The current Rust config keys are `SPEAK_HOTKEY`, `DICTATE_HOTKEY`, and
`PAUSE_HOTKEY`; the legacy read-aloud key `READ_HOTKEY` remains a readable
alias. Hotkey values use the persisted keycode/modifier or human-readable
encoding. The Rust implementation must read both established forms compatibly
or provide a lossless migration when changing its internal representation.


## Dictation

Local speech-to-text is opened from **Dictate…** in the **Dictation** section
or by holding the configured dictation hotkey. TTS and dictation share the same menu-bar app but
retain separate playback and recording state.

### Socket session

When the Python STT helper is used, `stt_server.py` is a persistent daemon that
talks to the Rust backend over a bidirectional Unix-socket session:
**start -> audio chunks -> partial events -> stop -> final**. Partial events
stream provisional text to the panel; the final pass is a batch transcription
that replaces the newly dictated live text. This session is the documented
exception to the one-way TTS request rule.

The established newline-delimited JSON protocol includes `start`, `audio`,
`stop`, `cancel`, `clean`, and `llm_clean` commands and `ready`, `partial`,
`final`, `cancelled`, `cleaned`, and `error` events. The Rust backend may use a
native transport internally, but must preserve the helper protocol when it
uses `stt_server.py` directly.

### Models

Transcription is local-only via mlx-audio STT models, downloaded on demand:

- `parakeet-v3` (Parakeet TDT 0.6B v3) — default, quality-first.
- `parakeet-v2` (Parakeet v2) — English.
- `whisper-large-v3`, `whisper-large-v3-turbo` — multilingual.

Selectable from the model entries in the **Dictation** section (`STT_MODEL`).

### Panel invariants

- **Non-activating editable panel.** The panel opens without stealing focus
  from the app the user was in, and its text box is editable before sending.
- **Small and out of the way.** The panel opens as a strip about 400 by 125
  points just above the Dock, grows upward only as far as its content needs, and
  stays where it is dragged until Quoth quits.
- **Capture and re-activate the target app before paste.** The app that was
  frontmost when dictation began is recorded, then re-activated before the
  synthesized `⌘V` paste is delivered.
- **Stable and tentative partials.** Confirmed text is solid; tentative words
  are dimmed (not yet in the Rust app). Live text is provisional until the
  final pass replaces it.
- **Transcript preservation.** Starting a new recording preserves the text
  already in the panel. New dictation is appended, and live partials/final
  cleanup update only the newly dictated portion. Existing transcript text and
  user edits are not discarded by a later recording or final cleanup pass.
- **Buttons and keys.** Paste (`⏎`) pastes into the target app, **Copy & Close
  (`⌥⏎`)** copies the complete current transcript to the pasteboard and closes
  the panel, Clear empties it, Record/Stop controls recording, and `Esc`
  cancels a recording or closes the panel. `⇧⏎` inserts a newline where appropriate.
- **Copy & Close is independent of paste delivery.** It copies the transcript
  even when the target app cannot accept a synthesized paste, including secure
  input fields, and then closes the panel.
- **Pasteboard snapshot, promise, read receipt, restore.** Before Paste, the
  app snapshots the current pasteboard. The transcript is offered as a
  pasteboard promise; when the target app reads it (read receipt), the previous
  clipboard is restored. If unread, the transcript stays on the clipboard and
  the panel says so.
- **Never inject newlines into terminals.** Pasted text must not contain
  newlines when the target is a terminal (a newline would execute the command).
- **Permissions.** Dictation requires Microphone in addition to Accessibility
  (which covers the hotkey and synthesized paste). It does not work in
  secure-input fields; Copy & Close provides the manual copy path.

### Cleanup pipeline

1. **Deterministic pass** (`stt_clean.py`), on by default (`STT_CLEANUP="on"`):
   removes fillers (um/uh), stutters, false starts, and repeated words.
2. **Optional LLM pass** (`STT_AI_CLEANUP="on"`, default off): a local LLM
   (default `mlx-community/gemma-3-12b-it-qat-4bit`, `STT_CLEANUP_MODEL`)
   removes fillers and self-corrections, fixes punctuation/casing, and
   preserves meaning, numbers, and names; it supports a vocabulary list. A
   **faithfulness guard** falls back to the deterministic/raw transcript if the
   model changes content. The LLM pass runs via `mlx-lm` in the shared venv.

TTS has no LLM rewrite pass: **Dictation AI Cleanup** is the only LLM cleanup
pass in the app.


## TTS behavioral invariants

These invariants apply to the Rust implementation regardless of whether a
legacy helper is used to implement a particular stage.

### Sentence-by-sentence pipeline

Text is split into sentences before generation. This is fundamental to how the
app works:

1. **Fast first audio:** Model phonemization/synthesis can be slow on long
   text. Splitting lets the first sentence play while later ones generate.
2. **Clean interruption:** Interrupting stops further generation. Only played
   sentences (plus the one lookahead) are ever generated.
3. **Sequential playback:** The next sentence is not played until the current
   sentence has finished. Generation may overlap playback, but playback may
   not overlap itself.
4. **Interruption bound:** On cancellation, at most `played + 1` generations
   have occurred (the one lookahead). Remaining sentences are never sent to
   the selected TTS provider.

The Python helper's `split_sentences()` compatibility contract is:

- Use pySBD (rule-based sentence boundary disambiguation) when available in the
  venv, falling back to a regex with abbreviation protection.
- The regex fallback does not split on colons or semicolons.
- With Python unavailable, the legacy Bash fallback treats the whole text as a
  single chunk.
- Output is one line per sentence: `offset<TAB>length<TAB>sentence text`.
  `offset` is the character position in the original text and `length` is the
  Python code-point length of the sentence. The whole-text fallback uses
  `0<TAB>${#1}<TAB>$1` in the legacy shell implementation.

### Playback state and respeak

The Rust backend must use generation-guarded playback state so that a stale
completion cannot clear the state of a newer playback request. The legacy Swift
state machine is a useful specification:

```
IDLE --> SPEAKING:    runSpeak() sets flag=true, increments generation
SPEAKING --> IDLE:    task completion (if generation matches saved value)
SPEAKING --> IDLE:    stopSpeaking() (explicit clear, any generation)
SPEAKING --> SPEAKING: respeak() kills old, starts new (generation increments twice)
```

The invariant is: the speaking flag is true if and only if there is a running
playback request from the current generation. A generation counter prevents an
old task completion from leaving the app IDLE while a replacement is starting.

For respeak, the legacy protocol writes the full original text to `TEXT_FILE`
and four lines to `STATUS_FILE`: epoch seconds, audio duration, sentence
character offset, and sentence length. The app computes an approximate resume
position from elapsed/duration and finds the nearest following sentence
boundary. If the status has fewer than four lines, it falls back to
`text.count * ratio`. A Rust implementation may replace these files with native
IPC, but must preserve the approximate-resume and stale-generation behavior.

### Cleanup and failure behavior

- Temporary files/directories use the `quoth_tts_` prefix when the legacy
  pipeline is used. Cleanup removes current and previous files only after
  playback has finished reading them, and is idempotent.
- `STATUS_FILE` persists after cleanup for respeak; stale data is benign because
  the consumer checks its age.
- The Python daemon cleans up orphaned temporary directories on startup.

| Condition | Action |
|---|---|
| First sentence fails | Error dialog: re-run installer / **Install Local TTS…**. |
| Mid-stream failure | Stop silently (already played something). |
| Daemon unavailable | Fallback to `tts_server.py --oneshot` (cold start, slow), when that helper is used. |


## Python helper compatibility

Python remains in the project only at the MLX inference and text-processing
boundary. The following interfaces and behaviors must remain stable even as the
Rust app replaces the Swift/Bash application layer.

### `tts_server.py` (default Kokoro provider)

A persistent Python process keeps the default Kokoro model loaded in GPU
memory. Other providers implement the common interface without changing this
helper's protocol.

- **On-demand mode** (default): starts the daemon, which auto-shuts down after
  5 minutes idle.
- **Managed mode** (`--managed`): the parent app starts the daemon, which shuts
  down when its parent dies (orphan detection via `os.getppid()`).
- **Single-instance guarantee:** `fcntl.flock` on a lock file. A second daemon
  exits 0 and the caller waits for the existing daemon's socket.
- **Thread safety:** `generation_lock` serializes audio generation; each client
  runs in a daemon thread. A new request blocks until the previous generation
  finishes or is cancelled.
- **Cancellation:** when the client is killed, its socket connection drops.
  The daemon detects this via `select()` between generation segments, raises
  `CancelledError`, and cleans up temporary files.
- **Memory management:** after each complete client request, `gc.collect()` and
  `mx.metal.clear_cache()` run once per text, not once per sentence segment.
  Within generation, only `del segments, audio` releases numpy arrays
  immediately.
- **Oneshot fallback:** `tts_server.py --oneshot` uses the same patched model
  path as the daemon; it must not bypass the Kokoro patches.

### `stt_server.py`

A persistent STT daemon mirrors the TTS daemon lifecycle: lazy model loading,
flock, managed-parent shutdown, idle timeout, logging, and cleanup. It uses a
bidirectional Unix-socket session with per-session audio buffering, live
partials, a final batch decode, and optional cleanup commands.

### `stt_clean.py`

Provides deterministic filler removal, the dictation system prompt, the
faithfulness guard, and the optional `mlx-lm` cleanup pass. Cleanup is
idempotent. On a model error, refusal, implausible length change, or failed
faithfulness check, the deterministic (or raw) transcript is used.

### `normalize.py` (compatibility adapter)

`normalize.py` remains the compatibility implementation for source-specific
PDF/LaTeX/Markdown cleanup. Its stdin/stdout interface and the following
architecture must remain stable for existing consumers:

- The Rust app may invoke it as the optional first preprocessing stage when the
  Python helper and venv are available.
- The native `zyphra-textnorm` 0.4.3 stage runs afterward, before provider
  synthesis.
- The helper is not a required frontend dependency and is not part of the TTS
  provider interface.

The legacy architecture is source detection -> front-end -> shared back-end.
Each front-end converts its source format into clean prose; the back-end never
knows the source.

- **Source detection:** score-based heuristics (`_is_latex`, `_is_markdown`)
  with high-confidence guards and negative signals. Detection order is LaTeX
  first, then Markdown, then PDF (default). Detection is logged to stderr.
- **PDF front-end (`_frontend_pdf`):** ftfy mojibake fix, CRLF, invisible
  character stripping, ligature decomposition, subscript/superscript digits,
  Unicode fractions, hyphenated word rejoining, paragraph-aware line joining,
  scientific notation, isotope notation, and bullet/list markers.
- **LaTeX front-end (`_frontend_latex`):** L1 comment/preamble stripping; L2
  custom macro expansion (with `~/.config/quoth/latex_macros.tex` cache); L3
  environment dispatch; L4 text macros; L5 math-to-speech conversion; L6
  pylatexenc accents and residual cleanup. Math-internal environments are
  handled by L5, not L3.
- **Markdown front-end (`_frontend_markdown`):** M1 YAML frontmatter and
  Obsidian comments; M2 code blocks; M3 headings; M4 images; M5 links and
  wikilinks; M6 text formatting; M7 math; M8 block elements; M9 HTML tag
  stripping; M10 cleanup.
- **Shared back-end:** Phase 0 universal typographic normalization; Phase A
  noise removal (chemicals, URLs, citations); Phase B punctuation, abbreviations,
  ranges, and math operators; Phase C scientific symbols, units, Greek letters,
  and Roman numerals; Phase D final cleanup. Dependencies are ftfy and
  pylatexenc in the venv.

Text must pass through `iconv -f UTF-8 -t UTF-8//IGNORE` before being sent to
Kokoro when the legacy shell path is used; PDF text often contains unpaired
surrogates. Always install `phonemizer-fork`, not `phonemizer`, because the
upstream package breaks misaki's EspeakFallback.


## Legacy Swift/Bash compatibility notes

These notes describe behavior worth preserving where old helpers remain in
use. They are not a statement that Swift or Bash is the current app.

- **Configuration priority:** environment variable > config file > hardcoded
  default. The legacy shell saves environment variables before sourcing the
  config and restores them afterward.
- **Config format:** `KEY="value"` lines, with comments starting with `#`.
  Swift, Bash, Rust, and Python helpers must agree on the same format and
  defaults.
- **Separate traps:** legacy Bash uses separate `EXIT`, `INT`, and `TERM`
  traps, with cleanup idempotent and explicit `exit` in the signal handlers.
- **Interruptible waits:** long-running subprocesses run in the background and
  are waited on with `wait`, so SIGTERM can interrupt them.
- **PID ownership:** toggle and cleanup remove a PID file only if it still
  contains their own PID; children are killed before the parent where bash
  3.2 requires it.
- **No top-level `set -e` in `speak.sh`:** cleanup explicitly handles errors.
- **No O(n²) bash substitutions:** avoid character-class replacement such as
  `${VAR//[[:space:]]/}` in bash 3.2; use a regex match when only a boolean is
  needed.
- **Minimize forks:** JSON encoding is pure bash in the legacy path, WAV
  duration uses shell arithmetic where possible, and the fractional epoch is
  cached once. The Rust backend should avoid per-sentence process forks by
  using its persistent backend/daemon boundary.
- **Unix sockets:** macOS's built-in `nc -U` silently drops responses. Python
  socket one-liners or native Rust socket code must be used for two-way Unix
  socket communication.
- **JSON parsing:** parsers must handle optional spaces after colons because
  Python's `json.dumps` emits `"key": "value"`.
- **Mute check:** the legacy three-tier path is in-process CoreAudio, the
  `quoth-audio` CLI, then osascript. `QUOTH_MUTE_CHECKED=1` tells the legacy
  script that the app already checked mute. Rust/native code must preserve the
  mute behavior without making Swift a runtime dependency.
- **Installer behavior:** dialogs must not abort on failure; the installer is
  single-instance, preserves existing config, writes config before launching
  the app, and guards Terminal.app-specific AppleScript.
- **Activation policy:** menu-bar apps use accessory activation. Before showing
  an alert with a text field, temporarily use regular activation and restore
  accessory policy afterward so editing and `⌘V` work.


## Configuration compatibility

Settings remain in `~/.config/quoth/config`. The Rust app and Python helpers
share this file; they must not introduce incompatible parallel config formats.
The format supports blank lines, comments, single- or double-quoted values,
unknown/legacy keys, and atomic saves.

    environment variable > config file > hardcoded default

Provider selection and HTTP provider settings follow the same precedence. HTTP
credentials are resolved separately through secure storage or an environment
variable and are never written as plaintext config values.

The established fields and defaults are:

| Field | Key | Default | Notes |
|---|---|---|---|
| Local voice | `LOCAL_VOICE` | `bf_lily` | Prefix determines language; voice-mixer blends are also stored here. |
| Local speed | `LOCAL_SPEED` | `1.0` | Range: 0.5–2.0. |
| Sentence pause | `SENTENCE_PAUSE` | `400` | ms at 1× speed; scales inversely with speed. |
| TTS provider | `TTS_PROVIDER` | `kokoro` | Registered provider name; Kokoro remains the default local provider. Unknown providers produce an error. |
| TTS language | `TTS_LANGUAGE` | `en` | Provider-neutral synthesis language hint. |
| HTTP API endpoint | `TTS_API_ENDPOINT` | `http://127.0.0.1:8080/v1/audio/speech` | HTTP(S) endpoint used by the HTTP provider adapter. |
| HTTP API model | `TTS_API_MODEL` | `default` | Model identifier passed through the HTTP adapter. |
| HTTP credential environment variable | `TTS_API_KEY_ENV` | `QUOTH_TTS_API_KEY` | Names the credential variable; the credential itself is kept in secure storage or the environment, not in the config file. |
| STT model | `STT_MODEL` | `parakeet-v3` | parakeet-v3, parakeet-v2, whisper-large-v3, whisper-large-v3-turbo. |
| STT language | `STT_LANGUAGE` | `en` | Dictation language hint. |
| STT cleanup | `STT_CLEANUP` | `on` | Deterministic filler removal. |
| STT AI cleanup | `STT_AI_CLEANUP` | `off` | Optional dictation LLM post-pass. |
| STT cleanup model | `STT_CLEANUP_MODEL` | `mlx-community/gemma-3-12b-it-qat-4bit` | MLX model for Dictation AI Cleanup. |
| Read-aloud hotkey | `SPEAK_HOTKEY` (legacy alias: `READ_HOTKEY`) | `⌥⇧/` | Persisted hotkey encoding; both forms remain readable. |
| Dictation hotkey | `DICTATE_HOTKEY` | `⌥⇧'` | Persisted hotkey encoding. |
| Pause hotkey | `PAUSE_HOTKEY` | `⌥Space` | Persisted hotkey encoding. |

All current components and installers must agree on these defaults. Existing
keys must not be renamed or repurposed; new settings are additive. Unknown and
legacy keys are preserved when the Rust app saves and are safely ignored by
consumers that do not understand them. Numeric config values are validated; an
invalid value must not silently replace an already valid setting, and a missing
or invalid initial value uses the safe default. Config writes are atomic where
possible, and reinstalling preserves existing settings while filling in missing
defaults. The config is written before the app launches to avoid a first-run
race.

### Voice -> lang_code derivation

The first character of `LOCAL_VOICE` determines the language:

- `a` prefix (af_heart, am_adam) -> lang_code `a` (American English).
- `b` prefix (bf_lily, bm_george) -> lang_code `b` (British English).

The legacy shell derives this with `${LOCAL_VOICE:0:1}`; the Rust backend must
produce the same value when invoking the Python helper.


## File locations and deployment

| Path | Purpose | Status |
|---|---|---|
| `~/.config/quoth/config` | Shared config file | Current and Python helpers. |
| `~/Applications/Quoth.app` | Compiled Tauri menu-bar app | Current packaging target. |
| `~/.local/bin/tts_server.py` | Installed TTS daemon | Python helper compatibility/deployment. |
| `~/.local/bin/stt_server.py` | Installed dictation daemon | Python helper compatibility/deployment. |
| `~/.local/bin/stt_clean.py` | Installed dictation cleanup / guard | Python helper compatibility/deployment. |
| `~/.local/bin/normalize.py` | Installed text normalizer | Python helper compatibility/deployment. |
| `~/.local/bin/speak.sh` | Legacy read-aloud orchestration script | Compatibility only when retained. |
| `~/.local/bin/quoth-audio` | Legacy CoreAudio CLI | Compatibility only when retained. |
| `~/.local/bin/install-local.sh` | Local TTS/dictation environment installer | Packaging/runtime setup. |
| `~/.local/share/quoth/venv/` | Python venv with mlx-audio and mlx-lm | Shared MLX runtime. |
| `~/.local/share/quoth/tts.sock` | TTS daemon Unix socket | Python helper compatibility. |
| `~/.local/share/quoth/stt.sock` | STT daemon Unix socket | Python helper compatibility. |
| `~/.local/share/quoth/tts_server.pid` | TTS daemon PID file | Python helper compatibility. |
| `~/.local/share/quoth/tts_server.lock` | TTS daemon flock file | Python helper compatibility. |
| `~/.local/share/quoth/tts.log` | Shared log file | Runtime diagnostics. |
| `~/.local/share/quoth/install.log` | Installer error log | Packaging diagnostics. |
| `$TMPDIR/quoth_tts.pid` | Legacy speak.sh PID file | Legacy compatibility. |
| `$TMPDIR/quoth_text` | Legacy full text for respeak | Legacy compatibility. |
| `$TMPDIR/quoth_status` | Legacy playback position for respeak | Legacy compatibility. |
| `~/Library/Services/Speak Selection.workflow` | Optional Automator Quick Action | Legacy/integration compatibility. |

Installed paths are defaults, not hard-coded environment facts. The Rust app
must use configurable paths with neutral defaults and must not depend on a
developer's absolute paths.


## Packaging and public releases

1. **Build the current app with Rust/Tauri.** Use Rust 1.88 or newer. The
   release must contain the Rust binary and Tauri frontend assets, not require
   end users to compile Swift or Bash. A source archive may be published as an
   additional artifact, but is not a substitute for the app package.
2. **Package a macOS app/DMG.** Bundle the app icon, menu-bar plist settings,
   Microphone usage description, frontend assets, and any Python helper
   resources needed by the release. The Python venv and large models are
   installed or downloaded on demand rather than requiring a developer's local
   environment.
3. **Preserve third-party license and notice files.** Include the upstream
   `zyphra-textnorm` 0.4.3 `LICENSE`, `NOTICE`, and `licenses/` texts in the
   source distribution and app/release third-party notices. Do not replace them
   with Quoth's Unlicense or omit the NeMo, sacremoses, or Unicode CLDR notices.
4. **Preserve permissions across updates.** Use the project's stable signing
   identity for public releases. The updater verifies the new build's signing
   identity before replacing the app; a differently signed or tampered build is
   rejected.
5. **Decouple releases from HEAD.** Download links point to a released asset,
   such as `releases/latest/download/quoth.dmg`, not a main-branch archive.
   Build from a tagged, clean commit and publish both a versioned asset and the
   stable `quoth.dmg` asset where the release workflow uses both.
6. **Publish deliberately.** Release notes come from `CHANGELOG.md`; create a
   draft release, review it, and publish manually. Do not include credentials,
   secrets, local absolute paths, or development-only configuration in public
   artifacts or release notes.
7. **Keep public architecture documentation current.** Public documentation
   must describe Rust/Tauri as the current app and must not present the legacy
   Swift/Bash implementation as the active architecture. Legacy provider-specific
   configuration and committed credentials must not reappear in current public
   documentation; optional HTTP provider settings are documented without secrets.


## Testing

Tests are organized by concern, not by file. Each section tests one behavior or
invariant. Simulations and mocks mirror the actual pipeline structure to catch
real bugs.

The Rust/Tauri implementation needs tests for backend state, hotkeys, config
compatibility, provider registration and adapters, preprocessing order and
fallback, secure credential handling, menu actions, dictation transcript
preservation, Copy & Close, and packaging. The existing Python/shell tests
remain useful for helper compatibility, but they do not replace Rust/Tauri
tests.

Pipeline simulations replace real TTS/playback with lightweight stubs:

- `run_tts` writes sentence text to a file (10 ms sleep for generation time).
- `play_audio` logs the sentence and starts a background sleep (simulated
  playback).
- Interrupt tests start the simulation in the background, poll for N plays to
  complete, send SIGTERM, and verify generation count <= played + 1.

What tests verify:

- Config priority (env > file > default), validation, unknown-key preservation,
  and provider-setting round trips.
- Default Kokoro selection, registration of additional local/HTTP providers,
  unknown-provider errors, optional credentials, and explicit network behavior.
- Default-local TTS routing, optional-provider routing, and the
  missing-local-environment install offer.
- Preprocessing order (`normalize.py` compatibility cleanup before
  `zyphra-textnorm`), unsupported-language/error fallback without text loss,
  and golden currency, number, unit, abbreviation, Markdown, and math cases.
- Signal handling, cancellation, and PID-file ownership where legacy helpers
  are used.
- Pipeline ordering (generation/play overlap, sequential playback, and the
  interruption bound).
- Sentence splitting offsets, edge cases, and fallback behavior.
- Playback state generation guards and respeak behavior.
- File lifecycle (temporary files cleaned, status persists).
- Daemon robustness (flock, socket cleanup, cancellation, memory management).
- Dictation deterministic cleanup, LLM faithfulness-guard fallback, STT socket
  session, transcript preservation, pasteboard snapshot/read-receipt/restore,
  and Copy & Close.
- Rust/Tauri frontend/backend wiring, release artifact contents, and
  third-party license/notice presence.

The legacy `tests/test.sh` supports `--fast`, `--list`, and a positional
case-insensitive section filter. When python3 is stubbed in tests, the stub
must guard against `tts_server.py` so the daemon lock-conflict path does not
add 30 seconds per sentence.


## Rules for changes

1. **Rust/Tauri is the current architecture.** Do not reintroduce Swift/AppKit
   or Bash as the primary app, UI, or orchestration layer.
2. **Keep Python at the MLX/text boundary.** Python helpers may provide
   inference and text processing, but not the menu bar, global hotkeys, panel,
   or canonical app state.
3. **Keep TTS provider-neutral.** A common provider interface and registry
   support Kokoro (the default local provider), other local models, and HTTP API
   providers. Preprocessing and playback do not depend on provider-specific
   types.
4. **Keep the four TTS stages separate.** Text preprocessing, synthesis,
   credentials, and playback have distinct boundaries. HTTP credentials use
   secure storage or an environment variable; the default Kokoro path needs no
   credential.
5. **Default values must match** across the Rust app, Python helpers, and any
   installers that write config.
6. **Preserve the sentence pipeline and interruption bound.** Generation may
   overlap playback; playback may not overlap itself.
7. **Guard playback state by generation.** A stale task completion must not
   clear a newer playback state.
8. **Preserve dictation transcript text.** New recordings append to existing
   panel text; final cleanup replaces only the newly dictated portion.
9. **Copy & Close copies and closes.** It copies the complete current
   transcript to the pasteboard and closes the panel without requiring a paste
   into the target app.
10. **Keep hotkeys customizable.** Defaults remain `⌥⇧/`, `⌥Space`, and `⌥⇧'`;
    saved shortcuts use the compatible config keys and encoding.
11. **Keep cleanup idempotent.** All cleanup operations are safe to call multiple
    times (kill dead PIDs, remove missing files).
12. **Validate numeric config values.** Invalid `LOCAL_SPEED`,
    `SENTENCE_PAUSE`, and related values must not silently replace a valid
    setting; safe defaults apply only when no valid value exists.
13. **Use pySBD for sentence splitting when available.** The regex fallback
    must not split on colons or semicolons and must protect common abbreviations.
14. **Use `phonemizer-fork`, not `phonemizer`.** The upstream package breaks
    misaki's EspeakFallback.
15. **Pass text through iconv before TTS** on the legacy shell path.
16. **Use background + wait for interruptible legacy subprocesses.** Any
    long-running subprocess in `speak.sh` runs with `&` then `wait $PID`.
17. **Check PID file ownership before removal.** Another instance may have
    overwritten the file.
18. **Keep dictation paste promise + read receipt.** Snapshot the pasteboard,
    offer the transcript as a promise, re-activate the target app and synthesize
    `⌘V`; restore the snapshot once the read receipt arrives. If unread, leave
    the transcript on the clipboard and say so in the panel.
19. **Never paste newlines into terminals.**
20. **Keep the STT socket session bidirectional.** TTS remains one-way from the
    backend's perspective.
21. **Guard Terminal.app calls in installers.** Skip Terminal.app-specific
    AppleScript when running in another terminal; close the specific window by
    ID, not `front window`.
22. **Releases decouple users from HEAD.** Build and download released assets,
    not a main-branch archive; public releases follow the packaging rules above.
23. **Use the confirmed preprocessing stage.** Run optional `normalize.py`
    compatibility cleanup before native `zyphra-textnorm` 0.4.3, then pass the
    result to the provider-neutral synthesis interface. Preserve the last
    successfully cleaned text when a stage is unavailable or fails.
24. **Require Rust 1.88 or newer.** Do not build the Rust application or its
    `zyphra-textnorm` dependency with an older toolchain.
25. **Preserve third-party license and notice requirements.** Retain the
    `zyphra-textnorm` `LICENSE`, `NOTICE`, and `licenses/` texts in source and
    public release distributions; Quoth's Unlicense does not supersede them.
