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

# Keep the required upstream notices with the app as well as in the DMG root.
# The zyphra-textnorm notice set includes the NeMo, sacremoses, and Unicode CLDR
# licenses; do not replace it with Quoth's own Unlicense.
cp THIRD_PARTY_NOTICES.md "$APP/Contents/Resources/THIRD_PARTY_NOTICES.md"
mkdir -p "$APP/Contents/Resources/third_party"
cp -R third_party/. "$APP/Contents/Resources/third_party/"

# Keep the existing CoreAudio helper when its source is present. A prebuilt
# helper is also accepted; without either, speak.sh retains its afplay fallback.
if [ -f quoth-audio.swift ]; then
    echo "  Compiling the CoreAudio helper…"
    xcrun swiftc quoth-audio.swift -o "$APP/Contents/Resources/quoth-audio" -O -target arm64-apple-macosx13.0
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

# AppKit pasteboard promise helper.  It snapshots and restores the clipboard
# around the synthesized paste command; the Rust app has a plain pbcopy fallback.
if [ -f quoth-pasteboard.swift ]; then
    echo "  Compiling the pasteboard helper…"
    xcrun swiftc quoth-pasteboard.swift -o "$APP/Contents/Resources/quoth-pasteboard" -O -target arm64-apple-macosx13.0
elif [ -f quoth-pasteboard ]; then
    cp quoth-pasteboard "$APP/Contents/Resources/quoth-pasteboard"
elif [ -f src-tauri/target/release/quoth-pasteboard ]; then
    cp src-tauri/target/release/quoth-pasteboard "$APP/Contents/Resources/quoth-pasteboard"
else
    echo "  Warning: quoth-pasteboard not found; using the clipboard fallback."
fi
if [ -f "$APP/Contents/Resources/quoth-pasteboard" ]; then
    chmod +x "$APP/Contents/Resources/quoth-pasteboard"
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
# The app copies its helpers again when this changes. Development builds keep
# one version, so give each its own build number.
BUILD_NUMBER="$VERSION"
case "$VERSION" in
    *-*) BUILD_NUMBER="$VERSION.$(date +%Y%m%d%H%M%S)" ;;
esac
set_plist CFBundleVersion string "$BUILD_NUMBER"
set_plist LSMinimumSystemVersion string 13.0
set_plist LSUIElement bool true
set_plist NSHighResolutionCapable bool true
set_plist NSMicrophoneUsageDescription string "Quoth records your voice to transcribe dictation on this Mac."
set_plist CFBundleIconFile string AppIcon

# 3. Sign with the reusable self-signed identity so the Accessibility grant
#    persists across updates. Direct local builds may use ad-hoc signing, but
#    release.sh sets QUOTH_REQUIRE_STABLE_SIGNING=1 to make a missing identity
#    a hard error rather than silently publishing an ad-hoc build.
SIGN_KC="$HOME/Library/Keychains/quoth-signing.keychain-db"
SIGN_CN="Quoth Code Signing"
SIGN_ID="-"
REQUIRE_STABLE_SIGNING="${QUOTH_REQUIRE_STABLE_SIGNING:-0}"
SIGN_KC_PW="${QUOTH_SIGNING_KEYCHAIN_PASSWORD:-}"
_SIGN_PW_FILE="$HOME/.config/quoth/signing-keychain-password"
# Repair permissions on password files left by older installers before reading
# them, as well as protecting files created by install.command.
if [ -f "$_SIGN_PW_FILE" ]; then
    chmod 600 "$_SIGN_PW_FILE"
fi
if [ -z "$SIGN_KC_PW" ] && [ -f "$_SIGN_PW_FILE" ]; then
    SIGN_KC_PW=$(cat "$_SIGN_PW_FILE")
fi
if [ -f "$SIGN_KC" ]; then
    # An already-unlocked keychain does not need its password supplied again.
    # codesign can use the cached identity; when a password is available,
    # unlock it explicitly before looking for the reusable identity.
    if [ -n "$SIGN_KC_PW" ]; then
        security unlock-keychain -p "$SIGN_KC_PW" "$SIGN_KC" 2>/dev/null || true
    fi
    if security find-identity -v -p codesigning 2>/dev/null | grep -q "$SIGN_CN"; then
        SIGN_ID="$SIGN_CN"
    fi
fi
if [ "$SIGN_ID" = "-" ] && [ "$REQUIRE_STABLE_SIGNING" = "1" ]; then
    echo "Error: Quoth Code Signing identity not found; refusing an ad-hoc release build." >&2
    exit 1
fi

if [ "$REQUIRE_STABLE_SIGNING" = "1" ]; then
    if [ -f "$APP/Contents/Resources/quoth-audio" ]; then
        codesign --force --sign "$SIGN_ID" "$APP/Contents/Resources/quoth-audio" 2>/dev/null
    fi
    if [ -f "$APP/Contents/Resources/quoth-pasteboard" ]; then
        codesign --force --sign "$SIGN_ID" "$APP/Contents/Resources/quoth-pasteboard" 2>/dev/null
    fi
    codesign --force --sign "$SIGN_ID" --identifier com.quoth.app "$APP" 2>/dev/null
else
    if [ -f "$APP/Contents/Resources/quoth-audio" ]; then
        codesign --force --sign "$SIGN_ID" "$APP/Contents/Resources/quoth-audio" 2>/dev/null || true
    fi
    if [ -f "$APP/Contents/Resources/quoth-pasteboard" ]; then
        codesign --force --sign "$SIGN_ID" "$APP/Contents/Resources/quoth-pasteboard" 2>/dev/null || true
    fi
    codesign --force --sign "$SIGN_ID" --identifier com.quoth.app "$APP" 2>/dev/null || true
fi
codesign --verify --deep --strict "$APP"
if [ "$REQUIRE_STABLE_SIGNING" = "1" ]; then
    if codesign -dvvv "$APP" 2>&1 | grep 'Signature=adhoc' >/dev/null; then
        echo "Error: release app is ad-hoc signed; a reusable identity is required." >&2
        exit 1
    fi
fi
echo "  Signed with: $SIGN_ID"

# 4. Package the DMG: the app + an /Applications symlink for drag-to-install.
# Keep the lowercase asset names for compatibility with existing update URLs.
DMG="quoth-v$VERSION.dmg"
STAGE=$(mktemp -d)
cp -R "$APP" "$STAGE/Quoth.app"
cp THIRD_PARTY_NOTICES.md "$STAGE/THIRD_PARTY_NOTICES.md"
mkdir -p "$STAGE/third_party"
cp -R third_party/. "$STAGE/third_party/"
ln -s /Applications "$STAGE/Applications"
rm -f "$DMG"
hdiutil create -volname "Quoth" -srcfolder "$STAGE" -fs HFS+ -format UDZO -ov "$DMG" >/dev/null

rm -rf "$BUILD" "$STAGE"
echo "✅ Built $DMG ($(du -h "$DMG" | cut -f1))"
echo "   Distribute this DMG; users drag Quoth to Applications and right-click → Open the first time."
