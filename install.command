#!/bin/bash
# install.command — Quoth installer for macOS
# Double-click this file in Finder to run.

set -e

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

QUOTH_DATA_DIR="${QUOTH_DATA_DIR:-$HOME/.local/share/quoth}"
QUOTH_BIN_DIR="${QUOTH_BIN_DIR:-$HOME/.local/bin}"
export QUOTH_DATA_DIR QUOTH_BIN_DIR
_VENV_DIR="$QUOTH_DATA_DIR/venv"
export VENV_DIR="$_VENV_DIR"

# Strip macOS quarantine flag from downloaded files.  Without this,
# xcrun swiftc may fail to read source files in protected directories
# like ~/Downloads (macOS tags everything from a .zip with quarantine).
xattr -dr com.apple.quarantine "$SCRIPT_DIR" 2>/dev/null || true

INSTALL_DIR="$QUOTH_BIN_DIR"
SERVICES_DIR="$HOME/Library/Services"
WORKFLOW_NAME="Speak Selection.workflow"

# Guard Terminal.app-specific AppleScript (user may use iTerm2, Warp, etc.)
_IS_TERMINAL_APP=false
[ "$TERM_PROGRAM" = "Apple_Terminal" ] && _IS_TERMINAL_APP=true

# Keep Terminal in front during installation (behind dialogs, which are modal).
_focus_terminal() {
    $_IS_TERMINAL_APP && osascript -e 'tell application "Terminal" to activate' 2>/dev/null || true
}

# ── Single-instance guard ─────────────────────────────────────────
_LOCKDIR="/tmp/quoth_install.lock"
if ! mkdir "$_LOCKDIR" 2>/dev/null; then
    _holder_pid=$(cat "$_LOCKDIR/pid" 2>/dev/null)
    if [ -n "$_holder_pid" ] && kill -0 "$_holder_pid" 2>/dev/null; then
        osascript -e 'display dialog "The Quoth installer is already running." with title "Quoth" buttons {"OK"} default button "OK" with icon caution' 2>/dev/null || true
        exit 0
    fi
    # Stale lock — previous installer crashed. Remove and continue.
    rm -rf "$_LOCKDIR"
    mkdir "$_LOCKDIR" 2>/dev/null || exit 1
fi
echo "$$" > "$_LOCKDIR/pid"

# ── Capture Terminal window ID for cleanup ────────────────────────
_TERM_WINDOW_ID=""
if $_IS_TERMINAL_APP; then
    _TERM_WINDOW_ID=$(osascript -e 'tell application "Terminal" to id of front window' 2>/dev/null || true)
fi

# ── Cleanup ───────────────────────────────────────────────────────
_spinner_pid=""

cleanup() {
    tput cnorm 2>/dev/null || true
    [ -n "$_spinner_pid" ] && kill "$_spinner_pid" 2>/dev/null || true
    wait 2>/dev/null || true
    rmdir "$_LOCKDIR" 2>/dev/null || rm -rf "$_LOCKDIR" 2>/dev/null || true
    if $_IS_TERMINAL_APP && [ -n "$_TERM_WINDOW_ID" ]; then
        osascript -e "tell application \"Terminal\" to close (every window whose id is $_TERM_WINDOW_ID)" 2>/dev/null &
    fi
}
trap cleanup EXIT

# ── Progress helpers ──────────────────────────────────────────────

header() {
    printf '\033[2J\033[H'
    printf '\n'
    printf '  \033[1mQuoth\033[0m\n'
    printf '  ─────────────────\n\n'
}

step() { printf '  \033[32m✓\033[0m  %s\n' "$1"; }

# Patch one value in an existing plist without discarding Tauri's metadata.
_set_plist() {
    local plist="$1" key="$2" type="$3" value="$4"
    plutil -replace "$key" "-$type" "$value" "$plist" 2>/dev/null ||
        plutil -insert "$key" "-$type" "$value" "$plist"
}

# Check every spelling accepted for a setting by the Rust config parser.  An
# alias must suppress the canonical default just as a canonical key does.
_config_has_any() {
    local config_file="$1"
    shift
    local key
    for key in "$@"; do
        if grep -q -E "^[[:space:]]*(export[[:space:]]+)?${key}[[:space:]]*=" "$config_file"; then
            return 0
        fi
    done
    return 1
}

# Locate the app produced by a standard Tauri v2 build.
_find_tauri_app() {
    local root="$1" target candidate
    local targets=()
    if [ -n "${CARGO_TARGET_DIR:-}" ]; then
        targets+=("$CARGO_TARGET_DIR")
    fi
    targets+=("$root/src-tauri/target" "$root/target")
    for target in "${targets[@]}"; do
        case "$target" in
            /*) ;;
            *) target="$root/$target" ;;
        esac
        for candidate in \
            "$target/release/bundle/macos/Quoth.app" \
            "$target/release/bundle/macos/quoth.app"; do
            if [ -d "$candidate" ]; then
                printf '%s\n' "$candidate"
                return 0
            fi
        done
    done
    find "$root/src-tauri/target/release/bundle/macos" \
         "$root/target/release/bundle/macos" \
         -maxdepth 1 -type d -name '*.app' -print 2>/dev/null | head -1 || true
}

spin() {
    tput civis 2>/dev/null || true
    (
        trap '' INT
        s='⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏'; i=0
        while true; do
            printf '\r  \033[36m%s\033[0m  %s' "${s:i%10:1}" "$1"
            i=$((i+1)); sleep 0.08
        done
    ) &
    _spinner_pid=$!
}

unspin() {
    [ -n "$_spinner_pid" ] && kill "$_spinner_pid" 2>/dev/null && \
        wait "$_spinner_pid" 2>/dev/null || true
    _spinner_pid=""
    printf '\r\033[K'
    tput cnorm 2>/dev/null || true
}

# ── Welcome ───────────────────────────────────────────────────────
result=$(osascript -e 'button returned of (display dialog "Welcome to Quoth!\n\nThis installer will:\n  • Copy the helper scripts into ~/.local/bin\n  • Build a menu bar app that registers ⌥⇧/ as a global hotkey\n  • Install local TTS (Kokoro, ~350 MB) for natural offline speech; dictation models download on demand (Apple Silicon)" with title "Quoth" buttons {"Quit", "Continue"} default button "Continue" with icon note)' 2>/dev/null || true)
[ "$result" = "Quit" ] && exit 0
_focus_terminal

# ── Architecture detection ───────────────────────────────────────
IS_ARM64=false
[ "$(uname -m)" = "arm64" ] && IS_ARM64=true

if ! $IS_ARM64; then
    osascript -e 'display dialog "Quoth requires an Apple Silicon Mac (M1 or later).\n\nQuoth uses local TTS only — there is no cloud fallback." with title "Quoth" buttons {"OK"} default button "OK" with icon stop' 2>/dev/null || true
    exit 1
fi

# ── Settings app choice (ask before work begins) ─────────────────
settings_result=$(osascript -e 'button returned of (display dialog "Install the Quoth app?\n\nAdds a waveform icon to your menu bar to change voice, model, and speed without editing any files." with title "Quoth" buttons {"Skip", "Install"} default button "Install" with icon note)' 2>/dev/null || true)
_focus_terminal

header

# ── Log file ─────────────────────────────────────────────────────
_LOG_DIR="$QUOTH_DATA_DIR"
_LOG_FILE="$_LOG_DIR/install.log"
mkdir -p "$_LOG_DIR"
# Append to existing log (preserves previous run errors for debugging).
# Truncate only if over 1 MB to prevent unbounded growth.
if [ -f "$_LOG_FILE" ] && [ "$(stat -f%z "$_LOG_FILE" 2>/dev/null || echo 0)" -gt 1048576 ]; then
    tail -500 "$_LOG_FILE" > "$_LOG_FILE.tmp" && mv "$_LOG_FILE.tmp" "$_LOG_FILE"
fi
printf '\n══ Install run: %s ══\n\n' "$(date)" >> "$_LOG_FILE"

# The CoreAudio helper is optional in the Rust/Tauri rewrite. When its Swift
# source is present, keep the existing CLT setup for that helper.
if [ -f "$SCRIPT_DIR/quoth-audio.swift" ]; then

# ── Ensure Xcode Command Line Tools match macOS version ──────────
_os_major=$(sw_vers -productVersion | cut -d. -f1)
_clt_major=$(pkgutil --pkg-info=com.apple.pkg.CLTools_Executables 2>/dev/null \
    | awk '/version:/{print $2}' | cut -d. -f1)

if [ -z "$_clt_major" ] || [ "$_clt_major" != "$_os_major" ]; then
    spin "Checking for Command Line Tools update…"
    touch /tmp/.com.apple.dt.CommandLineTools.installondemand.in-progress 2>/dev/null || true
    _clt_label=$(softwareupdate --list 2>&1 \
        | grep -o 'Label: Command Line Tools[^,]*' | sed 's/Label: //' | head -1)
    unspin

    if [ -n "$_clt_label" ]; then
        spin "Installing $_clt_label (this may take a few minutes)…"
        if osascript -e "do shell script \"softwareupdate --install \\\"$_clt_label\\\"\" with prompt \"Quoth needs to update Command Line Tools to compile the audio helper.\" with administrator privileges" \
            >> "$_LOG_FILE" 2>&1; then
            :
        fi
        unspin
        _focus_terminal
    fi

    rm -f /tmp/.com.apple.dt.CommandLineTools.installondemand.in-progress 2>/dev/null || true

    _clt_major=$(pkgutil --pkg-info=com.apple.pkg.CLTools_Executables 2>/dev/null \
        | awk '/version:/{print $2}' | cut -d. -f1)
    if [ "$_clt_major" = "$_os_major" ]; then
        step "Command Line Tools updated"
    elif [ "${settings_result:-}" = "Install" ]; then
        printf '  \033[33m⚠\033[0m  Command Line Tools could not be updated\n'
        printf '      The audio helper may fail to compile.\n'
    fi
fi

# ── Verify swiftc is reachable via xcrun ─────────────────────────
# xcode-select may point to a missing Xcode.app even when CLT is installed.
# Reset to the CLT path if it has swiftc but xcrun can't find it.
if ! xcrun swiftc --version >/dev/null 2>&1; then
    if [ -x /Library/Developer/CommandLineTools/usr/bin/swiftc ]; then
        osascript -e 'do shell script "xcode-select --switch /Library/Developer/CommandLineTools" with prompt "Quoth needs to configure the Swift compiler." with administrator privileges' 2>>"$_LOG_FILE" || true
        _focus_terminal
    fi
fi

fi  # quoth-audio.swift

# ── Install mlx-audio (local TTS) ────────────────────────────────
spin "Installing local TTS (Kokoro) — downloads ~350 MB, may take a few minutes…"
if bash "$SCRIPT_DIR/install-local.sh" >> "$_LOG_FILE" 2>&1; then
    mlx_ok=0
else
    mlx_ok=$?
fi
unspin
if [ $mlx_ok -eq 0 ]; then
    step "Local TTS installed"
else
    printf '  \033[31m✗\033[0m  mlx-audio installation failed\n'
    _mlx_err=$(grep -iE '(^ERROR|^fatal|exception|failed|not found|no matching)' "$_LOG_FILE" \
        | tail -3 | tr '"\\' "'/" | head -c 500)
    [ -z "$_mlx_err" ] && _mlx_err=$(tail -3 "$_LOG_FILE" 2>/dev/null | tr '"\\' "'/")
    osascript -e "display dialog \"Could not install local TTS.\n\n${_mlx_err:-An internet connection is required for the first install.}\n\nFull log: ~/.local/share/quoth/install.log\" with title \"Quoth\" buttons {\"OK\"} default button \"OK\" with icon stop" 2>/dev/null || true
    exit 1
fi

# ── Ensure ftfy is available for text normalization ───────────────
# ftfy fixes mojibake (encoding errors) in text copied from PDFs.
# If the local-TTS venv exists, ftfy is already installed.  Otherwise
# create a lightweight venv with just ftfy.
_VENV_DIR="$QUOTH_DATA_DIR/venv"
if [ ! -d "$_VENV_DIR" ]; then
    if command -v python3 >/dev/null 2>&1; then
        spin "Setting up text normalization…"
        python3 -m venv "$_VENV_DIR" >> "$_LOG_FILE" 2>&1 && \
            "$_VENV_DIR/bin/pip" install --upgrade pip >> "$_LOG_FILE" 2>&1 && \
            "$_VENV_DIR/bin/pip" install ftfy pylatexenc >> "$_LOG_FILE" 2>&1 && \
            step "Text normalization ready" || \
            printf '  \033[33m⚠\033[0m  Could not install text normalization (non-fatal)\n'
        unspin
    fi
elif ! "$_VENV_DIR/bin/python3" -c "import ftfy; import pylatexenc" 2>/dev/null; then
    "$_VENV_DIR/bin/pip" install ftfy pylatexenc >> "$_LOG_FILE" 2>&1 || true
    step "Text normalization updated"
fi

# ── Install speak.sh ──────────────────────────────────────────────
mkdir -p "$INSTALL_DIR"
cp -f "$SCRIPT_DIR/speak.sh" "$INSTALL_DIR/speak.sh"
cp -f "$SCRIPT_DIR/normalize.py" "$INSTALL_DIR/normalize.py"
cp -f "$SCRIPT_DIR/tts_server.py" "$INSTALL_DIR/tts_server.py"
cp -f "$SCRIPT_DIR/stt_server.py" "$INSTALL_DIR/stt_server.py"
cp -f "$SCRIPT_DIR/stt_clean.py" "$INSTALL_DIR/stt_clean.py"
cp -f "$SCRIPT_DIR/install-local.sh" "$INSTALL_DIR/install-local.sh"
if [ -f "$SCRIPT_DIR/uninstall.command" ]; then
    cp -f "$SCRIPT_DIR/uninstall.command" "$INSTALL_DIR/uninstall.command"
    chmod +x "$INSTALL_DIR/uninstall.command"
fi
chmod +x "$INSTALL_DIR/speak.sh" "$INSTALL_DIR/install-local.sh"
# Install quoth-audio (fast mute check via CoreAudio, replaces osascript).
# Prefer the existing Swift helper, but accept a prebuilt/Rust helper too.
if [ -f "$SCRIPT_DIR/quoth-audio.swift" ]; then
    xcrun swiftc "$SCRIPT_DIR/quoth-audio.swift" -o "$INSTALL_DIR/quoth-audio" -O -target arm64-apple-macosx13.0 2>>"$_LOG_FILE" || true
elif [ -f "$SCRIPT_DIR/quoth-audio" ]; then
    cp -f "$SCRIPT_DIR/quoth-audio" "$INSTALL_DIR/quoth-audio"
elif [ -f "$SCRIPT_DIR/src-tauri/target/release/quoth-audio" ]; then
    cp -f "$SCRIPT_DIR/src-tauri/target/release/quoth-audio" "$INSTALL_DIR/quoth-audio"
fi
if [ -f "$INSTALL_DIR/quoth-audio" ]; then
    chmod +x "$INSTALL_DIR/quoth-audio"
fi
# AppKit pasteboard helper used by the Rust dictation panel.  Keep the plain
# pbcopy/⌘V fallback when a development install cannot compile it.
if [ -f "$SCRIPT_DIR/quoth-pasteboard.swift" ]; then
    xcrun swiftc "$SCRIPT_DIR/quoth-pasteboard.swift" -o "$INSTALL_DIR/quoth-pasteboard" -O -target arm64-apple-macosx13.0 2>>"$_LOG_FILE" || true
elif [ -f "$SCRIPT_DIR/quoth-pasteboard" ]; then
    cp -f "$SCRIPT_DIR/quoth-pasteboard" "$INSTALL_DIR/quoth-pasteboard"
fi
if [ -f "$INSTALL_DIR/quoth-pasteboard" ]; then
    chmod +x "$INSTALL_DIR/quoth-pasteboard"
fi
step "Scripts copied to ~/.local/bin"

# ── Install Automator Quick Action ────────────────────────────────
mkdir -p "$SERVICES_DIR/$WORKFLOW_NAME/Contents"

cat > "$SERVICES_DIR/$WORKFLOW_NAME/Contents/Info.plist" << 'END_INFO'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>Speak Selection</string>
</dict>
</plist>
END_INFO

cat > "$SERVICES_DIR/$WORKFLOW_NAME/Contents/document.wflow" << 'END_WFLOW'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>AMApplicationBuild</key>
    <string>521.1</string>
    <key>AMApplicationVersion</key>
    <string>2.10</string>
    <key>AMDocumentVersion</key>
    <string>2</string>
    <key>actions</key>
    <array>
        <dict>
            <key>action</key>
            <dict>
                <key>AMAccepts</key>
                <dict>
                    <key>Container</key>
                    <string>List</string>
                    <key>Optional</key>
                    <true/>
                    <key>Types</key>
                    <array>
                        <string>com.apple.cocoa.string</string>
                    </array>
                </dict>
                <key>AMActionVersion</key>
                <string>2.0.3</string>
                <key>AMApplication</key>
                <array>
                    <string>Automator</string>
                </array>
                <key>AMParameterProperties</key>
                <dict>
                    <key>COMMAND_STRING</key>
                    <dict/>
                    <key>CheckedForUserDefaultShell</key>
                    <dict/>
                    <key>inputMethod</key>
                    <dict/>
                    <key>shell</key>
                    <dict/>
                    <key>source</key>
                    <dict/>
                </dict>
                <key>AMProvides</key>
                <dict>
                    <key>Container</key>
                    <string>List</string>
                    <key>Types</key>
                    <array>
                        <string>com.apple.cocoa.string</string>
                    </array>
                </dict>
                <key>ActionBundlePath</key>
                <string>/System/Library/Automator/Run Shell Script.action</string>
                <key>ActionName</key>
                <string>Run Shell Script</string>
                <key>ActionParameters</key>
                <dict>
                    <key>COMMAND_STRING</key>
                    <string>~/.local/bin/speak.sh</string>
                    <key>CheckedForUserDefaultShell</key>
                    <true/>
                    <key>inputMethod</key>
                    <integer>0</integer>
                    <key>shell</key>
                    <string>/bin/bash</string>
                    <key>source</key>
                    <string></string>
                </dict>
                <key>BundleIdentifier</key>
                <string>com.apple.RunShellScript</string>
                <key>CFBundleVersion</key>
                <string>2.0.3</string>
                <key>CanShowSelectedItemsWhenRun</key>
                <false/>
                <key>CanShowWhenRun</key>
                <true/>
                <key>Category</key>
                <array>
                    <string>AMCategoryUtilities</string>
                </array>
                <key>Class Name</key>
                <string>RunShellScriptAction</string>
                <key>InputUUID</key>
                <string>60C3B7C0-5F50-4654-B57F-8B4A5BB21BD8</string>
                <key>Keywords</key>
                <array>
                    <string>Shell</string>
                    <string>Script</string>
                    <string>Command</string>
                    <string>Run</string>
                    <string>Unix</string>
                </array>
                <key>OutputUUID</key>
                <string>A0E8DB74-D54F-454E-BA0C-3D9C4F4E2501</string>
                <key>UUID</key>
                <string>86D36B84-D6AC-4D92-B7A4-C18A89D99C32</string>
                <key>UnlocalizedApplications</key>
                <array>
                    <string>Automator</string>
                </array>
                <key>arguments</key>
                <dict>
                    <key>0</key>
                    <dict>
                        <key>default value</key>
                        <integer>0</integer>
                        <key>name</key>
                        <string>inputMethod</string>
                        <key>required</key>
                        <string>0</string>
                        <key>type</key>
                        <string>0</string>
                        <key>uuid</key>
                        <string>0</string>
                    </dict>
                    <key>1</key>
                    <dict>
                        <key>default value</key>
                        <string></string>
                        <key>name</key>
                        <string>source</string>
                        <key>required</key>
                        <string>0</string>
                        <key>type</key>
                        <string>0</string>
                        <key>uuid</key>
                        <string>1</string>
                    </dict>
                    <key>2</key>
                    <dict>
                        <key>default value</key>
                        <string></string>
                        <key>name</key>
                        <string>COMMAND_STRING</string>
                        <key>required</key>
                        <string>0</string>
                        <key>type</key>
                        <string>0</string>
                        <key>uuid</key>
                        <string>2</string>
                    </dict>
                    <key>3</key>
                    <dict>
                        <key>default value</key>
                        <string>/bin/sh</string>
                        <key>name</key>
                        <string>shell</string>
                        <key>required</key>
                        <string>0</string>
                        <key>type</key>
                        <string>0</string>
                        <key>uuid</key>
                        <string>3</string>
                    </dict>
                </dict>
                <key>isViewVisible</key>
                <true/>
                <key>location</key>
                <string>309.000000:253.000000</string>
                <key>nibPath</key>
                <string>/System/Library/Automator/Run Shell Script.action/Contents/Resources/English.lproj/main.nib</string>
            </dict>
            <key>isViewVisible</key>
            <true/>
        </dict>
    </array>
    <key>connectors</key>
    <dict/>
    <key>workflowMetaData</key>
    <dict>
        <key>applicationBundleIDsByPath</key>
        <dict/>
        <key>applicationPathsByUUID</key>
        <dict/>
        <key>inputTypeIdentifier</key>
        <string>com.apple.Automator.text</string>
        <key>outputTypeIdentifier</key>
        <string>com.apple.Automator.nothing</string>
        <key>presentationMode</key>
        <integer>11</integer>
        <key>processesInput</key>
        <false/>
        <key>serviceInputTypeIdentifier</key>
        <string>com.apple.Automator.text</string>
        <key>serviceOutputTypeIdentifier</key>
        <string>com.apple.Automator.nothing</string>
        <key>serviceProcessesInput</key>
        <false/>
        <key>systemImageName</key>
        <string>NSActionTemplate</string>
        <key>useAutomaticInputType</key>
        <false/>
        <key>workflowTypeIdentifier</key>
        <string>com.apple.Automator.servicesMenu</string>
    </dict>
</dict>
</plist>
END_WFLOW

step "Quick Action created"

# ── Write config (before building the app — avoids first-run race) ─
# install-local.sh may have created a partial config earlier;
# this ensures the local + STT keys exist.
# Keep new config files and their parent directory private to the user.
umask 077
mkdir -p "$HOME/.config/quoth"
chmod 700 "$HOME/.config/quoth"

_EXISTING_CONFIG="$HOME/.config/quoth/config"
if [ -f "$_EXISTING_CONFIG" ]; then
    # Re-install: strip legacy cloud-backend and unused TTS cleanup-model keys,
    # preserve user customizations, and ensure the local + STT keys exist.
    _TMPCONF=$(mktemp)
    _has_local_voice=false
    _has_local_speed=false
    _has_sentence_pause=false
    _has_stt_model=false
    _has_stt_language=false
    _has_stt_cleanup=false
    _has_stt_ai_cleanup=false
    _has_stt_cleanup_model=false
    while IFS= read -r line; do
        # Never carry legacy plaintext API credentials into the rewritten
        # config.  The reference aliases below remain the only persisted form.
        if [[ "$line" =~ ^[[:space:]]*(export[[:space:]]+)?(TTS_API_KEY|LEGACY_CLOUD_API_KEY)[[:space:]]*= ]]; then
            continue
        fi
        # Normalize only the key for matching.  The original line is retained
        # so export/whitespace forms survive a reinstall unchanged.
        _config_key=""
        if [[ "$line" =~ ^[[:space:]]*(export[[:space:]]+)?([A-Za-z_][A-Za-z0-9_]*)[[:space:]]*= ]]; then
            _config_key="${BASH_REMATCH[2]}"
        fi
        case "$_config_key" in
            TTS_BACKEND|TTS_BACKENDS_INSTALLED|VOICE_ID|MODEL_ID|STABILITY|SIMILARITY_BOOST|STYLE|USE_SPEAKER_BOOST|SPEED|LLM_*|OLLAMA_*)
                ;;
            LOCAL_VOICE)       _has_local_voice=true;       printf '%s\n' "$line" ;;
            LOCAL_SPEED)       _has_local_speed=true;       printf '%s\n' "$line" ;;
            SENTENCE_PAUSE)    _has_sentence_pause=true;    printf '%s\n' "$line" ;;
            STT_MODEL)         _has_stt_model=true;         printf '%s\n' "$line" ;;
            STT_LANGUAGE)      _has_stt_language=true;      printf '%s\n' "$line" ;;
            STT_CLEANUP)       _has_stt_cleanup=true;       printf '%s\n' "$line" ;;
            STT_AI_CLEANUP)    _has_stt_ai_cleanup=true;    printf '%s\n' "$line" ;;
            STT_CLEANUP_MODEL) _has_stt_cleanup_model=true; printf '%s\n' "$line" ;;
            *)                   printf '%s\n' "$line" ;;
        esac
    done < "$_EXISTING_CONFIG" > "$_TMPCONF"
    $_has_local_voice       || printf 'LOCAL_VOICE="bf_lily"\n' >> "$_TMPCONF"
    $_has_local_speed       || printf 'LOCAL_SPEED="1.0"\n' >> "$_TMPCONF"
    $_has_sentence_pause    || printf 'SENTENCE_PAUSE="400"\n' >> "$_TMPCONF"
    $_has_stt_model         || printf 'STT_MODEL="parakeet-v3"\n' >> "$_TMPCONF"
    $_has_stt_language      || printf 'STT_LANGUAGE="en"\n' >> "$_TMPCONF"
    $_has_stt_cleanup       || printf 'STT_CLEANUP="on"\n' >> "$_TMPCONF"
    $_has_stt_ai_cleanup    || printf 'STT_AI_CLEANUP="off"\n' >> "$_TMPCONF"
    $_has_stt_cleanup_model || printf 'STT_CLEANUP_MODEL="mlx-community/gemma-3-12b-it-qat-4bit"\n' >> "$_TMPCONF"
    # Backfill Rust provider and hotkey settings without replacing user values.
    # Alias groups mirror canonical_key in src-tauri/src/config.rs; in
    # particular, TTS_MODEL/TTS_ENDPOINT and the credential-reference aliases
    # must not be followed by a different canonical default.
    _config_has_any "$_TMPCONF" READ_HOTKEY SPEAK_HOTKEY SPEECH_HOTKEY || \
        printf 'READ_HOTKEY="44:655360"\n' >> "$_TMPCONF"
    _config_has_any "$_TMPCONF" PAUSE_HOTKEY || \
        printf 'PAUSE_HOTKEY="49:524288"\n' >> "$_TMPCONF"
    _config_has_any "$_TMPCONF" DICTATE_HOTKEY || \
        printf 'DICTATE_HOTKEY="39:655360"\n' >> "$_TMPCONF"
    _config_has_any "$_TMPCONF" TTS_PROVIDER TTS_PROVIDER_ID || \
        printf 'TTS_PROVIDER="kokoro"\n' >> "$_TMPCONF"
    _config_has_any "$_TMPCONF" TTS_LANGUAGE || \
        printf 'TTS_LANGUAGE="en"\n' >> "$_TMPCONF"
    _config_has_any "$_TMPCONF" TTS_ENDPOINT TTS_API_ENDPOINT || \
        printf 'TTS_API_ENDPOINT="http://127.0.0.1:8080/v1/audio/speech"\n' >> "$_TMPCONF"
    _config_has_any "$_TMPCONF" TTS_MODEL TTS_API_MODEL || \
        printf 'TTS_API_MODEL="default"\n' >> "$_TMPCONF"
    _config_has_any "$_TMPCONF" TTS_CREDENTIAL_REF TTS_API_KEY_REF \
        TTS_SECURE_CREDENTIAL_REF TTS_API_KEY_ENV || \
        printf 'TTS_API_KEY_ENV="QUOTH_TTS_API_KEY"\n' >> "$_TMPCONF"
    mv "$_TMPCONF" "$_EXISTING_CONFIG"
    step "Config updated (existing settings preserved)"
else
    cat > "$_EXISTING_CONFIG" << CFGEOF
LOCAL_VOICE="bf_lily"
LOCAL_SPEED="1.0"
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
CFGEOF
    step "Default config created"
fi
chmod 600 "$_EXISTING_CONFIG"

# ── Build and install the Rust/Tauri menu bar app ─────────────────
if [ "$settings_result" = "Install" ]; then
    APP_BUNDLE="$HOME/Applications/Quoth.app"
    APP_BINARY="$APP_BUNDLE/Contents/MacOS/Quoth"

    spin "Building Quoth with Tauri…"
    if (
        set -e
        cd "$SCRIPT_DIR"
        for _tool in node npm npx cargo; do
            command -v "$_tool" >/dev/null 2>&1 || {
                echo "Missing $_tool; install Node.js, Rust, and the Tauri v2 CLI." >&2
                exit 1
            }
        done
        if [ -f package.json ]; then
            _PROJECT_DIR="$PWD"
        elif [ -f frontend/package.json ]; then
            _PROJECT_DIR="$PWD/frontend"
        else
            echo "package.json not found at the repository root or in frontend/." >&2
            exit 1
        fi
        cd "$_PROJECT_DIR"
        if [ -f package-lock.json ]; then
            npm ci --no-audit --no-fund
        else
            npm install --no-audit --no-fund
        fi
        # Tauri's beforeBuildCommand builds the frontend. The config path is
        # explicit for the frontend/package.json layout.
        if [ -f "$PWD/src-tauri/tauri.conf.json" ]; then
            npx tauri build --bundles app
        elif [ -f "$PWD/../src-tauri/tauri.conf.json" ]; then
            npx tauri build --config "$PWD/../src-tauri/tauri.conf.json" --bundles app
        else
            echo "src-tauri/tauri.conf.json not found." >&2
            exit 1
        fi
    ) >>"$_LOG_FILE" 2>&1; then
        compile_ok=0
    else
        compile_ok=$?
    fi
    unspin

    if [ $compile_ok -ne 0 ]; then
        printf '  \033[31m✗\033[0m  Build failed\n'
        printf '\n'
        _build_err=$(grep -iE '(^error|^fatal|cannot|undefined|no such|missing)' "$_LOG_FILE" \
            | tail -3 | tr '"\\' "'/" | head -c 500)
        [ -z "$_build_err" ] && _build_err=$(tail -3 "$_LOG_FILE" 2>/dev/null | tr '"\\' "'/")
        osascript -e "display dialog \"Could not build the Quoth app.\n\n${_build_err:-Unknown error.}\n\nInstall Node.js, Rust, and the Tauri v2 CLI, then re-run the installer.\n\nFull log: ~/.local/share/quoth/install.log\" with title \"Quoth\" buttons {\"OK\"} default button \"OK\" with icon caution" 2>/dev/null || true
        _focus_terminal
    else
        _BUILT_APP=$(_find_tauri_app "$SCRIPT_DIR")
        if [ -z "$_BUILT_APP" ] || [ ! -d "$_BUILT_APP" ]; then
            printf '  \033[31m✗\033[0m  Tauri did not produce a macOS app bundle\n'
            osascript -e 'display dialog "Tauri completed without producing Quoth.app. See ~/.local/share/quoth/install.log for details." with title "Quoth" buttons {"OK"} default button "OK" with icon caution' 2>/dev/null || true
            exit 1
        fi

        # Replace the old bundle only after a successful build.
        rm -rf "$APP_BUNDLE"
        mkdir -p "$HOME/Applications"
        cp -R "$_BUILT_APP" "$APP_BUNDLE"
        # Use a temporary name so the executable's case changes correctly on
        # case-insensitive macOS volumes as well as case-sensitive filesystems.
        if [ -x "$APP_BUNDLE/Contents/MacOS/quoth" ]; then
            mv "$APP_BUNDLE/Contents/MacOS/quoth" "$APP_BUNDLE/Contents/MacOS/quoth.rename-tmp"
            mv "$APP_BUNDLE/Contents/MacOS/quoth.rename-tmp" "$APP_BINARY"
        fi
        if [ ! -x "$APP_BINARY" ]; then
            printf '  \033[31m✗\033[0m  The Tauri bundle has no Quoth executable\n'
            exit 1
        fi

        # Keep the Python MLX helper runtime beside the app as well as in
        # ~/.local/bin, so first-launch deployment remains self-contained.
        mkdir -p "$APP_BUNDLE/Contents/Resources"
        for f in speak.sh normalize.py tts_server.py stt_server.py stt_clean.py install-local.sh; do
            cp -f "$SCRIPT_DIR/$f" "$APP_BUNDLE/Contents/Resources/$f"
        done
        chmod +x "$APP_BUNDLE/Contents/Resources/speak.sh" \
                 "$APP_BUNDLE/Contents/Resources/install-local.sh"
        if [ -f "$INSTALL_DIR/quoth-audio" ]; then
            cp -f "$INSTALL_DIR/quoth-audio" "$APP_BUNDLE/Contents/Resources/quoth-audio"
        elif [ -f "$SCRIPT_DIR/quoth-audio" ]; then
            cp -f "$SCRIPT_DIR/quoth-audio" "$APP_BUNDLE/Contents/Resources/quoth-audio"
        elif [ -f "$SCRIPT_DIR/quoth-audio.swift" ]; then
            xcrun swiftc "$SCRIPT_DIR/quoth-audio.swift" \
                -o "$APP_BUNDLE/Contents/Resources/quoth-audio" -O -target arm64-apple-macosx13.0 2>>"$_LOG_FILE" || true
        fi
        if [ -f "$APP_BUNDLE/Contents/Resources/quoth-audio" ]; then
            chmod +x "$APP_BUNDLE/Contents/Resources/quoth-audio"
        fi
        if [ -f "$INSTALL_DIR/quoth-pasteboard" ]; then
            cp -f "$INSTALL_DIR/quoth-pasteboard" "$APP_BUNDLE/Contents/Resources/quoth-pasteboard"
        elif [ -f "$SCRIPT_DIR/quoth-pasteboard" ]; then
            cp -f "$SCRIPT_DIR/quoth-pasteboard" "$APP_BUNDLE/Contents/Resources/quoth-pasteboard"
        elif [ -f "$SCRIPT_DIR/quoth-pasteboard.swift" ]; then
            xcrun swiftc "$SCRIPT_DIR/quoth-pasteboard.swift" \
                -o "$APP_BUNDLE/Contents/Resources/quoth-pasteboard" -O -target arm64-apple-macosx13.0 2>>"$_LOG_FILE" || true
        fi
        if [ -f "$APP_BUNDLE/Contents/Resources/quoth-pasteboard" ]; then
            chmod +x "$APP_BUNDLE/Contents/Resources/quoth-pasteboard"
        fi
        step "App built and installed"

        # Patch Tauri's plist instead of replacing it, preserving its metadata.
        _set_plist "$APP_BUNDLE/Contents/Info.plist" CFBundleExecutable string Quoth
        _set_plist "$APP_BUNDLE/Contents/Info.plist" CFBundleIdentifier string com.quoth.app
        _set_plist "$APP_BUNDLE/Contents/Info.plist" CFBundleName string Quoth
        _set_plist "$APP_BUNDLE/Contents/Info.plist" CFBundleDisplayName string Quoth
        _set_plist "$APP_BUNDLE/Contents/Info.plist" LSMinimumSystemVersion string 13.0
        _set_plist "$APP_BUNDLE/Contents/Info.plist" LSUIElement bool true
        _set_plist "$APP_BUNDLE/Contents/Info.plist" NSHighResolutionCapable bool true
        _set_plist "$APP_BUNDLE/Contents/Info.plist" NSMicrophoneUsageDescription string "Quoth records your voice to transcribe dictation on this Mac."
        _set_plist "$APP_BUNDLE/Contents/Info.plist" CFBundleIconFile string AppIcon

        # Use the checked-in icon; Tauri may already have bundled its own.
        if [ -f "$SCRIPT_DIR/AppIcon.icns" ]; then
            cp -f "$SCRIPT_DIR/AppIcon.icns" "$APP_BUNDLE/Contents/Resources/AppIcon.icns"
        fi
        # Ship the required third-party notices in locally built apps too.
        cp -f "$SCRIPT_DIR/THIRD_PARTY_NOTICES.md" \
            "$APP_BUNDLE/Contents/Resources/THIRD_PARTY_NOTICES.md"
        mkdir -p "$APP_BUNDLE/Contents/Resources/third_party"
        cp -R "$SCRIPT_DIR/third_party/." "$APP_BUNDLE/Contents/Resources/third_party/"
        step "App icon ready"

        # ── Stable code signing ──────────────────────────────────
        # Sign with a reusable self-signed identity so macOS keeps the
        # Accessibility grant across rebuilds.  Ad-hoc signing changes the
        # code hash every build and silently voids the grant (the ⌥⇧/ hotkey
        # then stops working though System Settings still shows it enabled).
        # The cert + dedicated keychain are created once (first install only).
        SIGN_KEYCHAIN="$HOME/Library/Keychains/quoth-signing.keychain-db"
        # Keep the reusable keychain password outside the public repository.
        # A local 0600 file preserves the identity across installs; CI/users can
        # instead provide QUOTH_SIGNING_KEYCHAIN_PASSWORD explicitly.
        SIGN_KC_PW="${QUOTH_SIGNING_KEYCHAIN_PASSWORD:-}"
        _SIGN_PW_FILE="$HOME/.config/quoth/signing-keychain-password"
        # Repair an older password file before reading it, even when an
        # environment password is in use or the old mode denied reading.
        if [ -f "$_SIGN_PW_FILE" ]; then
            chmod 600 "$_SIGN_PW_FILE"
        fi
        if [ -z "$SIGN_KC_PW" ] && [ -f "$_SIGN_PW_FILE" ]; then
            SIGN_KC_PW=$(cat "$_SIGN_PW_FILE")
        fi
        if [ -z "$SIGN_KC_PW" ]; then
            SIGN_KC_PW=$(od -An -N16 -tx1 /dev/urandom | tr -d ' \n')
            [ -n "$SIGN_KC_PW" ] || SIGN_KC_PW="quoth-$$"
            umask 077
            printf '%s\n' "$SIGN_KC_PW" > "$_SIGN_PW_FILE"
            chmod 600 "$_SIGN_PW_FILE"
        fi
        SIGN_CN="Quoth Code Signing"
        _cert_created=0

        _sign_in_search_list() {
            local existing
            existing=$(security list-keychains -d user | sed 's/[" ]//g')
            echo "$existing" | grep -q "quoth-signing" || \
                security list-keychains -d user -s "$SIGN_KEYCHAIN" $existing >/dev/null 2>&1
        }

        ensure_signing_cert() {
            if [ -f "$SIGN_KEYCHAIN" ] && \
               security find-identity -v -p codesigning "$SIGN_KEYCHAIN" 2>/dev/null \
                   | grep -q "$SIGN_CN"; then
                _sign_in_search_list
                return 0
            fi
            command -v openssl >/dev/null 2>&1 || return 1
            _cert_created=1
            local cnf key crt
            cnf=$(mktemp); key=$(mktemp); crt=$(mktemp)
            cat > "$cnf" <<'CNF'
[req]
distinguished_name = dn
x509_extensions = v3
prompt = no
[dn]
CN = Quoth Code Signing
[v3]
basicConstraints = critical, CA:false
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
CNF
            openssl req -x509 -newkey rsa:2048 -sha256 -days 3650 -nodes \
                -keyout "$key" -out "$crt" -config "$cnf" >/dev/null 2>&1
            [ -f "$SIGN_KEYCHAIN" ] || security create-keychain -p "$SIGN_KC_PW" "$SIGN_KEYCHAIN"
            security set-keychain-settings "$SIGN_KEYCHAIN"
            security unlock-keychain -p "$SIGN_KC_PW" "$SIGN_KEYCHAIN"
            security import "$crt" -k "$SIGN_KEYCHAIN" -A -T /usr/bin/codesign >/dev/null 2>&1
            security import "$key" -k "$SIGN_KEYCHAIN" -A -T /usr/bin/codesign >/dev/null 2>&1
            security set-key-partition-list -S apple-tool:,apple:,codesign: \
                -s -k "$SIGN_KC_PW" "$SIGN_KEYCHAIN" >/dev/null 2>&1
            _sign_in_search_list
            # One-time trust for code signing (prompts for the login password).
            security add-trusted-cert -r trustRoot -p codeSign \
                -k "$SIGN_KEYCHAIN" "$crt" >/dev/null 2>&1
            rm -f "$cnf" "$key" "$crt"
        }

        ensure_signing_cert || true
        security unlock-keychain -p "$SIGN_KC_PW" "$SIGN_KEYCHAIN" 2>/dev/null || true
        if [ -f "$APP_BUNDLE/Contents/Resources/quoth-pasteboard" ]; then
            codesign --force --sign "$SIGN_CN" "$APP_BUNDLE/Contents/Resources/quoth-pasteboard" 2>/dev/null || true
        fi
        if security find-identity -v -p codesigning 2>/dev/null | grep -q "$SIGN_CN" && \
           codesign --force --sign "$SIGN_CN" --identifier com.quoth.app "$APP_BUNDLE" 2>/dev/null; then
            step "App signed (stable identity — Accessibility persists across updates)"
        else
            if [ -f "$APP_BUNDLE/Contents/Resources/quoth-pasteboard" ]; then
                codesign --force --sign - "$APP_BUNDLE/Contents/Resources/quoth-pasteboard" 2>/dev/null || true
            fi
            codesign --force --sign - "$APP_BUNDLE" 2>/dev/null || true
            _cert_created=1   # ad-hoc grant won't persist → reset below
            step "App signed (ad-hoc fallback)"
        fi

        printf '\n  \033[32mInstallation complete.\033[0m\n\n'

        # Offer login item (skip if already added from a previous install)
        _has_login_item=$(osascript -e 'tell application "System Events" to get the name of every login item' 2>/dev/null | grep -c "Quoth" || true)
        if [ "$_has_login_item" -eq 0 ] 2>/dev/null; then
            login_result=$(osascript -e 'button returned of (display dialog "Launch Quoth automatically at login?" with title "Quoth" buttons {"Not Now", "Yes"} default button "Yes" with icon note)' 2>/dev/null || true)
            if [ "$login_result" = "Yes" ]; then
                osascript -e "tell application \"System Events\" to make login item at end with properties {path:\"$APP_BUNDLE\", hidden:true}" 2>/dev/null || true
            fi
            _focus_terminal
        fi

        # Reset the Accessibility grant only when the signing identity just
        # changed — first install / cert creation, or an ad-hoc fallback.  With
        # the stable identity in place the grant is keyed to the certificate and
        # persists across updates, so a normal reinstall does NOT disturb it.
        if [ "${_cert_created:-0}" = 1 ]; then
            tccutil reset Accessibility com.quoth.app >/dev/null 2>&1 || true
            step "Accessibility reset — grant once when prompted (persists after this)"
        fi

        open "$APP_BUNDLE" || true
    fi
fi

# ── Done ──────────────────────────────────────────────────────────
if [ "${settings_result:-}" = "Install" ] && [ "${compile_ok:-1}" -eq 0 ]; then
    _DONE_MSG="Quoth is installed!\n\n⌥⇧/ (Option + Shift + /) speaks your selection anywhere — including Electron apps like Beeper, Slack, and VS Code.\n\nThe ⊶ icon in your menu bar lets you change voice, model, and speed.\n\nFirst use (and after any reinstall): grant Accessibility access when Quoth prompts — or enable it in System Settings → Privacy & Security → Accessibility — so the ⌥⇧/ hotkey works."
    if [ "${mlx_ok:-1}" -eq 0 ]; then
        _DONE_MSG="$_DONE_MSG\n\nLocal TTS is ready — the Kokoro voice model has been downloaded."
    fi
    osascript -e "display dialog \"$_DONE_MSG\" with title \"Quoth\" buttons {\"Done\"} default button \"Done\" with icon note" 2>/dev/null || true
elif [ "${settings_result:-}" = "Install" ] && [ "${compile_ok:-1}" -ne 0 ]; then
    printf '\n  \033[32mInstallation complete (without settings app).\033[0m\n\n'
    result=$(osascript -e 'button returned of (display dialog "Quoth is installed, but the menu bar app could not be built.\n\nYou can still use Quoth by assigning a keyboard shortcut:\n\n1. System Settings will open\n2. Go to Keyboard Shortcuts → Services → Text\n3. Find \"Speak Selection\" and assign a shortcut\n\nSuggested: ⌃⌥S (Control+Option+S)\n\nTo get the menu bar app, install Node.js, Rust, and the Tauri v2 CLI, then re-run the installer." with title "Quoth" buttons {"Done", "Open System Settings"} default button "Open System Settings" with icon caution)' 2>/dev/null || true)
    if [ "${result:-}" = "Open System Settings" ]; then
        open "x-apple.systempreferences:com.apple.preference.keyboard?Shortcuts"
    fi
else
    printf '\n  \033[32mInstallation complete.\033[0m\n\n'
    result=$(osascript -e 'button returned of (display dialog "Quoth is installed!\n\nOne last step: assign a keyboard shortcut.\n\n1. System Settings will open\n2. Go to Keyboard Shortcuts → Services → Text\n3. Find \"Speak Selection\" and double-click to assign a shortcut\n\nSuggested: ⌃⌥S (Control+Option+S)" with title "Quoth" buttons {"Done", "Open System Settings"} default button "Open System Settings" with icon note)' 2>/dev/null || true)
    if [ "${result:-}" = "Open System Settings" ]; then
        open "x-apple.systempreferences:com.apple.preference.keyboard?Shortcuts"
    fi
fi
