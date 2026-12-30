#!/bin/bash
# build-dmg.sh — build a signed Rust/Tauri Quoth.app and package it as a DMG.
#
# Run this on a Mac with Node.js, Rust, the Tauri v2 CLI, Xcode Command Line
# Tools (for the optional CoreAudio helper), and the Quoth signing cert (created
# by install.command / the signing setup). End users then just open the DMG and
# drag Quoth to Applications — NO compiling, NO Xcode, NO Python/model downloads
# at install time (those are opt-in from the menu).
#
# Usage: bash build-dmg.sh [version]      (default: latest git tag, else 0.0.0)

set -euo pipefail
cd "$(dirname "$0")"

VERSION="${1:-$(git describe --tags --abbrev=0 2>/dev/null | sed 's/^v//' || echo 0.0.0)}"
echo "Building Quoth v$VERSION"

for _tool in node npm npx cargo; do
    if ! command -v "$_tool" >/dev/null 2>&1; then
        echo "Error: $_tool is required to build the Tauri app." >&2
        exit 1
    fi
done

# Run the standard Tauri v2 build. The Tauri configuration's beforeBuildCommand
# builds the frontend; both the usual root package.json layout and a frontend/
# package.json layout are supported.
run_tauri_build() {
    local project_dir="$PWD"
    if [ ! -f "$project_dir/package.json" ] && [ -f "$project_dir/frontend/package.json" ]; then
        project_dir="$project_dir/frontend"
    fi
    if [ ! -f "$project_dir/package.json" ]; then
        echo "Error: package.json not found (expected at the repository root or in frontend/)." >&2
        return 1
    fi

    echo "  Installing frontend dependencies…"
    (
        set -e
        cd "$project_dir"
        if [ -f package-lock.json ]; then
            npm ci --no-audit --no-fund
        else
            npm install --no-audit --no-fund
        fi

        if [ -f "$PWD/src-tauri/tauri.conf.json" ]; then
            npx tauri build --bundles app
        elif [ -f "$PWD/../src-tauri/tauri.conf.json" ]; then
            npx tauri build --config "$PWD/../src-tauri/tauri.conf.json" --bundles app
        else
            echo "Error: src-tauri/tauri.conf.json not found." >&2
            exit 1
        fi
    )
}

# Tauri writes the app bundle below Cargo's target directory. Prefer the
# standard src-tauri path, while allowing CARGO_TARGET_DIR and a root target/.
find_built_app() {
    local root="$1"
    local target candidate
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

echo "  Building the Rust/Tauri app…"
run_tauri_build

BUILT_APP=$(find_built_app "$PWD")
if [ -z "$BUILT_APP" ] || [ ! -d "$BUILT_APP" ]; then
    echo "Error: Tauri completed without producing a macOS .app bundle." >&2
    exit 1
fi

BUILD=$(mktemp -d)
APP="$BUILD/Quoth.app"
cp -R "$BUILT_APP" "$APP"

# Keep the public app name and executable name stable even if the Tauri config
# used a lowercase product name. Use a temporary name because macOS volumes are
# commonly case-insensitive; a single mv may not change the directory-entry case.
if [ -x "$APP/Contents/MacOS/quoth" ]; then
    mv "$APP/Contents/MacOS/quoth" "$APP/Contents/MacOS/quoth.rename-tmp"
    mv "$APP/Contents/MacOS/quoth.rename-tmp" "$APP/Contents/MacOS/Quoth"
fi
if [ ! -x "$APP/Contents/MacOS/Quoth" ]; then
    echo "Error: the Tauri bundle does not contain Contents/MacOS/Quoth." >&2
    exit 1
fi

# 1. Bundle the Python MLX helper runtime. The app copies these to ~/.local/bin
#    on first launch (see deployBundledScripts in the app).
mkdir -p "$APP/Contents/Resources"
for f in speak.sh normalize.py tts_server.py stt_server.py stt_clean.py install-local.sh; do
    cp "$f" "$APP/Contents/Resources/$f"
done
chmod +x "$APP/Contents/Resources/speak.sh" \
         "$APP/Contents/Resources/install-local.sh"

# Keep the existing CoreAudio helper when its source is present. A prebuilt
# helper is also accepted; without either, speak.sh retains its afplay fallback.
if [ -f quoth-audio.swift ]; then
    echo "  Compiling the CoreAudio helper…"
    xcrun swiftc quoth-audio.swift -o "$APP/Contents/Resources/quoth-audio" -O
elif [ -f quoth-audio ]; then
    cp quoth-audio "$APP/Contents/Resources/quoth-audio"
elif [ -f src-tauri/target/release/quoth-audio ]; then
    cp src-tauri/target/release/quoth-audio "$APP/Contents/Resources/quoth-audio"
else
    echo "  Warning: quoth-audio not found; speak.sh will use afplay."
fi
if [ -f "$APP/Contents/Resources/quoth-audio" ]; then
    chmod +x "$APP/Contents/Resources/quoth-audio"
fi

# 2. Icon and required app metadata. Patch the Tauri-generated plist rather than
#    replacing it, so Tauri's own bundle settings remain intact.
if [ -f AppIcon.icns ]; then
    cp AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"
fi

set_plist() {
    local key="$1" type="$2" value="$3"
    plutil -replace "$key" "-$type" "$value" "$APP/Contents/Info.plist" 2>/dev/null ||
        plutil -insert "$key" "-$type" "$value" "$APP/Contents/Info.plist"
}

set_plist CFBundleExecutable string Quoth
set_plist CFBundleIdentifier string com.quoth.app
set_plist CFBundleName string Quoth
set_plist CFBundleDisplayName string Quoth
set_plist CFBundleShortVersionString string "$VERSION"
set_plist CFBundleVersion string "$VERSION"
set_plist LSMinimumSystemVersion string 13.0
set_plist LSUIElement bool true
set_plist NSHighResolutionCapable bool true
set_plist NSMicrophoneUsageDescription string "Quoth records your voice to transcribe dictation on this Mac."
set_plist CFBundleIconFile string AppIcon

# 3. Sign with the reusable self-signed identity so the Accessibility grant
#    persists across updates (falls back to ad-hoc if the cert isn't present).
SIGN_KC="$HOME/Library/Keychains/quoth-signing.keychain-db"
SIGN_CN="Quoth Code Signing"
SIGN_ID="-"
SIGN_KC_PW="${QUOTH_SIGNING_KEYCHAIN_PASSWORD:-}"
_SIGN_PW_FILE="$HOME/.config/quoth/signing-keychain-password"
if [ -z "$SIGN_KC_PW" ] && [ -f "$_SIGN_PW_FILE" ]; then
    SIGN_KC_PW=$(cat "$_SIGN_PW_FILE")
fi
if [ -f "$SIGN_KC" ] && [ -n "$SIGN_KC_PW" ] && security unlock-keychain -p "$SIGN_KC_PW" "$SIGN_KC" 2>/dev/null \
   && security find-identity -v -p codesigning 2>/dev/null | grep -q "$SIGN_CN"; then
    SIGN_ID="$SIGN_CN"
fi
if [ -f "$APP/Contents/Resources/quoth-audio" ]; then
    codesign --force --sign "$SIGN_ID" "$APP/Contents/Resources/quoth-audio" 2>/dev/null || true
fi
codesign --force --sign "$SIGN_ID" --identifier com.quoth.app "$APP" 2>/dev/null || true
codesign --verify --deep --strict "$APP"
echo "  Signed with: $SIGN_ID"

# 4. Package the DMG: the app + an /Applications symlink for drag-to-install.
# Keep the lowercase asset names for compatibility with existing update URLs.
DMG="quoth-v$VERSION.dmg"
STAGE=$(mktemp -d)
cp -R "$APP" "$STAGE/Quoth.app"
ln -s /Applications "$STAGE/Applications"
rm -f "$DMG"
hdiutil create -volname "Quoth" -srcfolder "$STAGE" -fs HFS+ -format UDZO -ov "$DMG" >/dev/null

rm -rf "$BUILD" "$STAGE"
echo "✅ Built $DMG ($(du -h "$DMG" | cut -f1))"
echo "   Distribute this DMG; users drag Quoth to Applications and right-click → Open the first time."
