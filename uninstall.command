#!/bin/bash
# uninstall.command — Quoth uninstaller for macOS
# Double-click this file in Finder to run.

set -e

QUOTH_DATA_DIR="${QUOTH_DATA_DIR:-$HOME/.local/share/quoth}"
QUOTH_BIN_DIR="${QUOTH_BIN_DIR:-$HOME/.local/bin}"
export QUOTH_DATA_DIR QUOTH_BIN_DIR

# Guard Terminal.app-specific AppleScript (user may use iTerm2, Warp, etc.)
_IS_TERMINAL_APP=false
[ "$TERM_PROGRAM" = "Apple_Terminal" ] && _IS_TERMINAL_APP=true

# ── Capture Terminal window ID for cleanup ────────────────────────
_TERM_WINDOW_ID=""
if $_IS_TERMINAL_APP; then
    _TERM_WINDOW_ID=$(osascript -e 'tell application "Terminal" to id of front window' 2>/dev/null || true)
fi

# ── Cleanup ───────────────────────────────────────────────────────
cleanup() {
    if $_IS_TERMINAL_APP && [ -n "$_TERM_WINDOW_ID" ]; then
        osascript -e "tell application \"Terminal\" to close (every window whose id is $_TERM_WINDOW_ID)" 2>/dev/null &
    fi
}
trap cleanup EXIT

result=$(osascript -e 'button returned of (display dialog "This will completely remove Quoth:\n\n  • Stop and remove the menu bar app\n  • Remove Accessibility and Microphone permissions\n  • Remove the helper scripts\n  • Remove the Services workflow\n  • Remove settings and config\n  • Remove the local TTS environment\n  • Remove the login item (if set)" with title "Quoth" buttons {"Cancel", "Uninstall"} default button "Cancel" with icon caution)' 2>/dev/null || true)
[ "$result" = "Uninstall" ] || exit 0

printf '\033[2J\033[H'
printf '\n'
printf '  \033[1mQuoth\033[0m — Uninstalling\n'
printf '  ───────────────────────\n\n'

step() { printf '  \033[32m✓\033[0m  %s\n' "$1"; }

# ── Quit the menu bar app ─────────────────────────────────────────
pkill -x "Quoth" 2>/dev/null || true
pkill -x "quoth" 2>/dev/null || true  # lowercase Tauri product-name variant
pkill -x "QuothSettings" 2>/dev/null || true  # legacy binary name
sleep 0.5
step "Menu bar app stopped"

# ── Remove Accessibility permission ───────────────────────────────
tccutil reset Accessibility com.quoth.app 2>/dev/null || true
tccutil reset Accessibility com.quoth.settings 2>/dev/null || true  # legacy bundle ID
tccutil reset Microphone com.quoth.app 2>/dev/null || true
tccutil reset Microphone com.quoth.settings 2>/dev/null || true  # legacy bundle ID
step "Accessibility and Microphone permissions removed"

# ── Remove the app bundle ─────────────────────────────────────────
rm -rf "$HOME/Applications/Quoth.app"
rm -rf "$HOME/Applications/Quoth Settings.app"  # legacy name
# /Applications commonly requires administrator privileges.  A failed removal
# must not abort the rest of the uninstaller under set -e; leave a clear warning
# so the user can remove the remaining bundle manually.
rm -rf "/Applications/Quoth.app" 2>/dev/null || \
    printf '  Warning: could not remove /Applications/Quoth.app; remove it manually if necessary.\n' >&2
rm -rf "/Applications/Quoth Settings.app" 2>/dev/null || \
    printf '  Warning: could not remove /Applications/Quoth Settings.app; remove it manually if necessary.\n' >&2
step "App bundles removed"

# ── Remove scripts ────────────────────────────────────────────────
rm -f "$QUOTH_BIN_DIR/speak.sh"
rm -f "$QUOTH_BIN_DIR/tts_server.py"
rm -f "$QUOTH_BIN_DIR/stt_server.py"
rm -f "$QUOTH_BIN_DIR/stt_clean.py"
rm -f "$QUOTH_BIN_DIR/normalize.py"
rm -f "$QUOTH_BIN_DIR/install-local.sh"
rm -f "$QUOTH_BIN_DIR/uninstall.command"
rm -f "$QUOTH_BIN_DIR/quoth-audio"
rm -f "$QUOTH_BIN_DIR/quoth-pasteboard"
rm -f "$QUOTH_BIN_DIR/.bundle-version"
step "Scripts removed"

# ── Remove the Services workflow ──────────────────────────────────
rm -rf "$HOME/Library/Services/Speak Selection.workflow"
step "Quick Action removed"

# ── Remove config directory ───────────────────────────────────────
# Keep the password for the code-signing identity, which this uninstaller leaves
# in place. Without it, updates could no longer be signed to match installed apps.
_CONFIG_DIR="$HOME/.config/quoth"
if [ -d "$_CONFIG_DIR" ]; then
    find "$_CONFIG_DIR" -mindepth 1 -maxdepth 1 ! -name 'signing-*-password' -exec rm -rf {} +
    rmdir "$_CONFIG_DIR" 2>/dev/null || true
fi
step "Config removed"

# ── Kill TTS daemon if running ───────────────────────────────────
if [ -f "$QUOTH_DATA_DIR/tts_server.pid" ]; then
    _daemon_pid=$(cat "$QUOTH_DATA_DIR/tts_server.pid" 2>/dev/null)
    if [ -n "$_daemon_pid" ] && kill -0 "$_daemon_pid" 2>/dev/null; then
        if ps -p "$_daemon_pid" -o args= 2>/dev/null | grep -q tts_server; then
            kill "$_daemon_pid" 2>/dev/null || true
        fi
    fi
fi

# ── Remove local TTS data (venv, daemon, standalone Python) ────
rm -rf "$QUOTH_DATA_DIR"
step "Local TTS data removed"

# ── Remove login item ────────────────────────────────────────────
osascript -e 'tell application "System Events" to delete (every login item whose name is "Quoth")' 2>/dev/null || true
osascript -e 'tell application "System Events" to delete (every login item whose name is "Quoth Settings")' 2>/dev/null || true
step "Login item removed"

# ── Remove installer lock if stale ────────────────────────────────
rmdir /tmp/quoth_install.lock 2>/dev/null || rm -rf /tmp/quoth_install.lock 2>/dev/null || true

printf '\n  \033[32mQuoth has been removed.\033[0m\n\n'

# ── Done ──────────────────────────────────────────────────────────
osascript -e 'display dialog "Quoth has been removed.\n\nIf you assigned a Services keyboard shortcut, remove it manually:\nSystem Settings → Keyboard → Keyboard Shortcuts → Services" with title "Quoth" buttons {"Done"} default button "Done" with icon note' 2>/dev/null || true
