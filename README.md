<p align="center">
  <img src="icon.svg" width="96" height="96" alt="Quoth icon">
</p>

<h1 align="center">Quoth</h1>

<p align="center">
  Select text in any app, press <kbd>⌥</kbd><kbd>⇧</kbd><kbd>/</kbd>, hear it read aloud.<br>
  Provider-neutral TTS with local <a href="https://github.com/Blaizzy/mlx-audio">Kokoro</a> by default + local dictation via Parakeet/Whisper (Apple Silicon).<br>
  Runs in your menu bar.
</p>

<p align="center">
  <a href="https://unlicense.org"><img src="https://img.shields.io/badge/license-Unlicense-green" alt="License: Unlicense"></a>
  <img src="https://img.shields.io/badge/platform-macOS%2013%2B-lightgrey" alt="macOS 13+">
  <img src="https://img.shields.io/badge/Apple%20Silicon-M1%2B-lightgrey" alt="Apple Silicon">
</p>

<p align="center">Repository: <a href="https://git.dromey.ca/CODE/Quoth">house GitLab</a> · <a href="https://github.com/DoughRing/Quoth">GitHub mirror</a></p>

---

## Requirements

- macOS Ventura (13) or later
- **Apple Silicon** (M1 or later) — Python is downloaded automatically if needed for the MLX inference and text-processing helpers
- Default local processing — no account or sign-up is required for Kokoro or dictation. Optional HTTP TTS providers may require network access and securely stored credentials. One-time model downloads and release/update checks use the network.

## Installation

1. **[Download the latest release](https://github.com/DoughRing/Quoth/releases/latest/download/quoth.dmg)** (a DMG — a few hundred KB).
2. Open it and **drag Quoth to Applications**.
3. The first time, **right-click Quoth → Open** and click **Open** (it's self-signed rather than App-Store signed, so macOS asks once).
4. The **waveform icon** appears in your menu bar. On first launch macOS asks for **Accessibility** permission — click **Allow** so the `⌥⇧/` hotkey works.
5. Click the icon → **Install Local TTS…** in the **Text to Speech** section to set up local TTS (and dictation) the first time. You only see this item if the local TTS environment is missing.

The download is tiny because local TTS and dictation are **opt-in** — the first time you use each, the app downloads only what it needs: the **Kokoro** voice model (~350 MB) for the default local TTS provider, dictation **STT** models on demand (Parakeet or Whisper) when you first record, and a local **LLM** (~7.5 GB) only if you turn on **Dictation AI Cleanup**. These model downloads are one-time network operations; speech generation and transcription then run on your Mac when using the default local providers.

> **Local TTS note:** Apple Silicon only. If no Python 3.10–3.12 is found, a standalone Python is downloaded automatically.

> **Build from source:** clone the repo, then run `npm install` and `npx tauri build --debug --bundles app` from the repository root. The rewrite requires Rust 1.88+, Tauri's macOS prerequisites, and Xcode Command Line Tools; Python is needed only for the MLX inference and text-processing helpers. The debug app is written under `src-tauri/target/debug/bundle/macos/`.

> **Updating:** Quoth updates itself. It checks for new releases (automatically once a day, or on demand via **Check for Updates…**), and when one is available it offers to download, verify, and install it in place, then relaunch — no re-dragging. The updater verifies the new build carries the same signing certificate before installing, so a tampered download is rejected and your Accessibility grant survives the update. Turn the automatic check off with **Check Automatically**.

### First use

Once installed, the **waveform icon** appears in your menu bar. On first launch the app will ask for Accessibility permission — click **Allow** so it can register the global hotkey.

- **Select any text** in any app → press `⌥⇧/` (the default; customize it with **Hotkeys…**) → audio plays
- **Press `⌥⇧/` again** while audio is playing → stops immediately
- **Press `⌥Space`** while audio is playing → pause; press again → resume (no need to reselect the text; customize with **Hotkeys…**)
- **Hold `⌥⇧'`** (the default; customize it with **Hotkeys…**) → talk, release → stop; the dictation panel opens (or click the menu bar icon → **Dictate…** in the **Dictation** section)

The waveform icon switches to a **pause** symbol while reading is paused. (`⌥Space` only intercepts the key while audio is playing or paused, so it still types a non-breaking space at all other times.)

Text copied from PDFs, LaTeX documents, and Markdown files is automatically cleaned up before reading -- math equations, SI units, Greek letters, citations, and formatting artifacts are converted to natural spoken language.

With the default local providers, text and audio processing stay on your Mac after the one-time model downloads: no accounts or stored credentials are required. Quoth uses the network for one-time model downloads and release/update checks. Optional HTTP TTS providers may send text or audio over the network and may require securely stored credentials.

## Menu bar and settings

Click the **waveform icon** in the menu bar. The menu is organized into grouped **Dictation** and **Text to Speech** sections, with checkmarks showing the active selections. If local TTS isn't installed yet, the **Text to Speech** section includes **Install Local TTS…**. **Hotkeys…** opens customizable settings for the read-aloud, pause/resume, and dictation shortcuts.

### Text to Speech settings

| Setting | Options |
|---------|---------|
| **Provider** | **Kokoro (local, default)**. An optional HTTP API provider can be chosen with `TTS_PROVIDER` in the [config file](#config-file); it may need network access and a securely stored credential. |
| **Voice Mixer…** | Not available in this version yet. Set a voice or a blend with `LOCAL_VOICE` in the [config file](#config-file); see [Kokoro voices](#kokoro-voices). |
| **Speech Speed** | 0.5× to 2× |
| **Sentence Pause** | Milliseconds of silence between sentences (default 400ms). Scales inversely with speed -- at 2× speed, a 400ms pause becomes 200ms. Click the menu item and type any value; set to 0 for no pause. |

Changes apply from the next reading — no restart needed.

### Dictation settings

| Setting | Options |
|---------|---------|
| **Model entries in the Dictation section** | **Parakeet TDT 0.6B v3** (default, quality-first) · **Parakeet v2** (English) · **Whisper large-v3** · **Whisper large-v3-turbo** (multilingual). Models download on demand the first time they are used; each download is a one-time network operation. |
| **Dictation AI Cleanup** | On/off (default off). When on, a local LLM does a post-pass on the transcript: removes fillers and self-corrections, fixes punctuation and casing, and preserves meaning, numbers, and names (with support for a vocabulary list). A faithfulness guard falls back to the deterministic/raw transcript if the model changes content. |
| **Deterministic cleanup** | On by default (`STT_CLEANUP`). Removes fillers (um, uh), stutters, false starts, and repeated words before any LLM pass. |

**Dictation AI Cleanup** is the only LLM cleanup pass (TTS has no rewrite pass). The default dictation cleanup model is `mlx-community/gemma-3-12b-it-qat-4bit` (`STT_CLEANUP_MODEL`), downloaded (~7.5 GB) the first time you turn it on as a one-time network operation; it runs on-device via MLX using `mlx-lm` in the shared Python venv, with a prompt tuned to resolve self-corrections ("send it to Alex, sorry, Jordan" → "Send it to Jordan.") and always capitalize sentence starts. It scored 10/10 on Quoth's dictation cleanup benchmark; `Gemma-4-E4B-it-qat-4bit` is a faster alternative.

## Dictation

Quoth also does speech-to-text, entirely on your Mac after the one-time model downloads.

- **Open the dictation panel** from the menu bar icon → **Dictate…** in the **Dictation** section, or **hold `⌥⇧'`** to talk and release to stop. The shortcut can be changed in **Hotkeys…**.
- The panel is a **small strip just above the Dock**. Drag it by its top edge to move it; it grows upward as the text gets longer. It is a **non-activating editable text box**: it takes your typing while the app you are working in stays in front. Words appear live as you speak, and you can edit the transcript before sending it. Existing text is preserved, and new dictation is appended rather than replacing what is already there. Live text is provisional until the final pass replaces the newly dictated portion.
- **Buttons:** **Paste (⏎)** pastes into the app you were in before opening the panel, **Copy & Close (⌥⏎)** copies the transcript and closes the panel, **Clear** empties it, **Record/Stop** starts and stops recording, and **Esc** cancels a recording or, if nothing is recording, closes the panel. Closing the panel stops the microphone and keeps the text that was already there.
- **Paste safety:** Paste uses a pasteboard promise plus a read receipt and restores your previous clipboard after the target app reads it. If the target app never reads it, the transcript stays on the clipboard and the panel tells you so.
- **Cleanup:** deterministic filler removal (um/uh, stutters, false starts, repeated words) is on by default. Optional **Dictation AI Cleanup** runs a local LLM post-pass with a faithfulness guard that falls back to the deterministic/raw transcript if the model changes content.
- **Models:** transcription uses mlx-audio STT models — Parakeet TDT 0.6B v3 is the default (quality-first), with Whisper large-v3 / large-v3-turbo (multilingual) and Parakeet v2 (English) selectable from the model entries in the **Dictation** section. Models download on demand the first time they are used; those are one-time network operations.
- **Permissions:** Dictation needs **Microphone** permission in addition to Accessibility. It does not work in secure-input fields (such as password prompts or terminals with secure keyboard entry).

## Kokoro voices

| Name | Style |
|------|-------|
| Lily | British, bright (default) |
| Heart | Warm |
| Bella | Soft |
| Nova | Confident |
| Sarah | Gentle |
| Sky | Bright |
| Adam | Deep |
| Echo | Clear |
| Eric | Steady |
| Michael | Warm |
| Emma | British, warm |
| George | British, deep |

To change the voice, set `LOCAL_VOICE` in the [config file](#config-file). It applies from the next reading. Use one voice (`LOCAL_VOICE="am_eric"`) or a weighted blend (`LOCAL_VOICE="am_eric:0.70,af_heart:0.30"`). The **Voice Mixer…** window for doing this with sliders is not available in this version yet.

## Uninstall

1. Quit Quoth (menu bar icon → **Quit**), then drag **Quoth.app** from your Applications folder to the Trash.
2. To also remove its helper scripts, settings, the local Python environment, and the Accessibility/Microphone grants, paste this into Terminal:

   ```bash
   rm -rf ~/.local/bin/{speak.sh,normalize.py,tts_server.py,stt_server.py,stt_clean.py,install-local.sh,uninstall.command,quoth-audio,quoth-pasteboard,.bundle-version} \
          ~/.config/quoth ~/.local/share/quoth
   tccutil reset Accessibility com.quoth.app
   tccutil reset Microphone com.quoth.app
   ```

> The Kokoro, dictation, and dictation-cleanup models live in the shared Hugging Face cache (`~/.cache/huggingface`) and are left in place — delete them there if nothing else uses them.
>
> If you built from source, the repo's **`uninstall.command`** does all of the above for you.

## Troubleshooting

| Symptom | Fix |
|---------|-----|
| `⌥⇧/` does nothing | Grant Accessibility permission when prompted, or check System Settings → Privacy & Security → Accessibility. Hotkeys start working within a second of access being granted |
| Waveform icon not in menu bar | Open **Quoth** from your Applications folder (or Launchpad). If it still doesn't appear, re-download the DMG and replace the app |
| Local TTS won't start | Install it from the menu bar icon → **Install Local TTS…** in the **Text to Speech** section. Quoth sets up a Python environment automatically (downloading a standalone Python if none is found). If it fails, check `~/.local/share/quoth/tts.log` |
| Local TTS is slow | Check `~/.local/share/quoth/tts.log` for errors. The TTS daemon keeps the model loaded and warmed up in memory so requests are near-instant |
| Dictation hotkey or microphone does nothing | Grant Microphone permission when prompted, or check System Settings → Privacy & Security → Microphone → enable **Quoth**. Dictation also relies on Accessibility, already used for the hotkeys; customize the shortcut in **Hotkeys…** |
| Dictation doesn't work in a field | Quoth cannot record or paste into secure-input fields (password prompts, some terminals with secure keyboard entry). Use **Copy & Close (⌥⏎)** from the panel instead |
| Local dictation won't start | The STT model downloads on demand the first time you record as a one-time network operation. If it still fails, re-run **Install Local TTS…** in the **Text to Speech** section and check the logs in `~/.local/share/quoth/` |
| Dictation pasted nothing | If the target app never read the pasteboard, Quoth leaves the transcript on the clipboard and says so in the panel — press `⌘V` to paste it yourself |
| Audio playback issues | Set `QUOTH_NO_QUEUE_PLAYER=1` to fall back to afplay (slower but simpler) |

## Cost

**Free with local providers.** The default Kokoro provider and dictation process text and audio entirely on your Mac, with no accounts, cloud processing, or usage limits. Requires Apple Silicon for local MLX inference. Network access is used for release/update checks and one-time model downloads: ~350 MB for Kokoro, STT models on demand for dictation, and ~7.5 GB only if you turn on Dictation AI Cleanup. Optional HTTP API providers may have separate pricing and may require network access and securely stored credentials.

## License

[Unlicense](LICENSE) — public domain.

Quoth is a fork of [**Speak11**](https://github.com/smcantab/speak11) by [Stefano Martiniani](https://github.com/smcantab), extended with provider-neutral TTS (Kokoro as the default local provider), local dictation, an optional local-LLM dictation cleanup pass, a Kokoro TTS crash fix, stable code signing, and DMG distribution.

### Third-party preprocessing notices

Quoth uses [zyphra-textnorm 0.4.3](https://github.com/Zyphra/zyphra-textnorm) for Rust spoken-form normalization. Its multi-license notice set is `MIT AND Apache-2.0 AND Unicode-3.0`. Quoth distributions must retain the upstream `LICENSE`, `NOTICE`, and `licenses/` texts, including the NeMo Apache-2.0, sacremoses MIT, and Unicode CLDR Unicode-3.0 notices, with the app and release notices. Quoth's Unlicense does not replace those third-party notices.

## Architecture

The approved Rust/Tauri rewrite is intended to replace the Swift application shell. In the rewrite, Rust/Tauri owns the menu bar, global hotkeys, native audio capture and playback, dictation panel, pasteboard delivery, settings, updates, provider selection, and local process/IPC management.

TTS is provider-neutral: a common provider interface separates preprocessing from synthesis. **Kokoro is the default local provider** and uses the existing Python MLX runtime. Optional local and HTTP API providers can be added as adapters without changing preprocessing. API providers may require network access and securely stored credentials; when an HTTP provider is used, text or audio may leave your Mac.

The read-aloud pipeline is:

```text
raw text → existing format/domain front end → zyphra-textnorm → provider-neutral TTS request → provider/Misaki → audio
```

The existing format/domain front end remains `normalize.py` for PDF, LaTeX, Markdown, and scientific compatibility. **zyphra-textnorm 0.4.3** provides the Rust spoken-form normalization stage. Providers should not double-normalize: after the provider-neutral request is created, the selected provider/Misaki performs provider-specific phonemization before audio generation.

Python is retained only for MLX inference and the existing compatibility text-processing helpers; zyphra-textnorm is a Rust library:

- `tts_server.py` and `stt_server.py` provide local Kokoro and Parakeet/Whisper inference.
- `stt_clean.py` provides deterministic and optional local-LLM dictation cleanup.
- `normalize.py` remains for PDF, LaTeX, Markdown, and scientific compatibility.

The Rust/Tauri layer communicates with local helpers over IPC or Unix sockets and with HTTP providers over HTTPS. Model downloads are one-time network operations; default local processing remains on your Mac.

---

<details>
<summary><strong>Advanced</strong></summary>

### Config file

Settings are saved to `~/.config/quoth/config`. You can edit this file directly:

```bash
LOCAL_VOICE="bf_lily"
LOCAL_SPEED="1.00"
SENTENCE_PAUSE="400"
STT_MODEL="parakeet-v3"
STT_LANGUAGE="en"
STT_CLEANUP="on"
STT_AI_CLEANUP="off"
STT_CLEANUP_MODEL="mlx-community/gemma-3-12b-it-qat-4bit"
READ_HOTKEY="44:655360"
PAUSE_HOTKEY="49:524288"
DICTATE_HOTKEY="39:655360"
TTS_PROVIDER="kokoro"
TTS_LANGUAGE="en"
TTS_API_ENDPOINT="http://127.0.0.1:8080/v1/audio/speech"
TTS_API_MODEL="default"
TTS_API_KEY_ENV="QUOTH_TTS_API_KEY"
```

### Environment variables

Environment variables take highest priority and override both the config file and the settings app:

```bash
export LOCAL_VOICE="am_adam"                   # Kokoro voice ID
export LOCAL_SPEED="1.25"                      # 0.5 to 2.0
export SENTENCE_PAUSE="400"                    # inter-sentence pause (ms at 1× speed, default 400)
export QUOTH_IDLE_TIMEOUT="600"                # daemon idle shutdown (seconds, default 300)
export STT_MODEL="parakeet-v3"                 # "parakeet-v3" (default), "parakeet-v2", "whisper-large-v3", "whisper-large-v3-turbo"
export STT_LANGUAGE="en"                       # dictation language hint (default "en")
export STT_CLEANUP="on"                        # deterministic filler removal: "on" or "off" (default on)
export STT_AI_CLEANUP="off"                    # dictation LLM post-pass: "on" or "off" (default off)
export STT_CLEANUP_MODEL="mlx-community/gemma-3-12b-it-qat-4bit"   # MLX model for Dictation AI Cleanup
export TTS_PROVIDER="kokoro"                  # kokoro (default), http, or another registered provider
export TTS_API_ENDPOINT="https://tts.example.com/speak" # optional HTTP provider endpoint
export TTS_API_MODEL="default"                # provider-specific model identifier
export QUOTH_TTS_API_KEY="..."                # optional HTTP credential; never written to config
```

Debug variables (not needed for normal use):

```bash
export QUOTH_TRACE=1                         # print timing trace to stderr
export QUOTH_NO_QUEUE_PLAYER=1               # fall back to afplay (one process per sentence)
export QUOTH_PREFETCH_STT_CLEANUP=1          # pre-fetch the ~7.5 GB Dictation AI Cleanup model during Install Local TTS
export VENV_PYTHON="/path/to/python3"          # override the default venv Python
export QUOTH_SIGNING_KEYCHAIN_PASSWORD="..."   # optional reusable signing-keychain password
```

### Accessibility permission

The global hotkey requires Accessibility access. The app prompts for this on first launch, but if you need to grant it manually:

**System Settings → Privacy & Security → Accessibility** → enable **Quoth**

The hotkey activates automatically once access is granted.

### Microphone permission

Dictation requires Microphone access (in addition to Accessibility). The app prompts for this the first time you record. To grant it manually:

**System Settings → Privacy & Security → Microphone** → enable **Quoth**

Dictation does not work in secure-input fields, and if a field won't accept the synthesized paste, use **Copy & Close (⌥⏎)** in the dictation panel.

### Electron apps (Beeper, Slack, VS Code, etc.)

Electron apps intercept keyboard shortcuts before macOS Services sees them. The Rust/Tauri app registers `⌥⇧/` as a **global hotkey** through native macOS event APIs — it works at the system level and cannot be blocked by any app.

The app simulates `⌘C` to copy the current selection before starting the local inference pipeline, so the hotkey works everywhere — including apps that don't support macOS Services.

### TTS daemon

The default Kokoro provider uses a persistent Python MLX daemon (`tts_server.py`) that keeps the model loaded in memory. The Rust/Tauri app manages the daemon and its local IPC connection; optional local and HTTP API providers implement the same provider interface. The existing format/domain front end remains in Python (`normalize.py`) for PDF, LaTeX, Markdown, and scientific compatibility; zyphra-textnorm performs the subsequent Rust normalization stage, and providers do not double-normalize. HTTP API credentials are stored securely rather than in the config file.

Logs are written to `~/.local/share/quoth/tts.log`.

### Dictation daemon

Dictation uses its own persistent Python MLX daemon (`stt_server.py`) over a Unix socket. The Rust/Tauri app owns the panel and the bidirectional session — start → audio chunks → partial events → stop → final — so live partials can stream into the panel while you speak. The final pass appends the newly dictated text to the existing transcript. A companion script, `stt_clean.py`, handles deterministic filler cleanup and the dictation prompt/faithfulness guard for Dictation AI Cleanup.

### Updating

[Download the latest DMG](https://github.com/DoughRing/Quoth/releases/latest/download/quoth.dmg) and drag the new **Quoth.app** into Applications, replacing the old one. On the next launch the app redeploys its bundled helper scripts automatically (it tracks the bundle version), so the scripts in `~/.local/bin` stay in sync.

</details>
