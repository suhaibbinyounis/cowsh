#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SOURCES_DIR="$ROOT/macos/Sources"
OUT_APP="$ROOT/dist/Cowsh.app"
OUT_DMG="$ROOT/dist/Cowsh-darwin-arm64.dmg"
BUILD_TMP="$(mktemp -d "${TMPDIR:-/tmp}/cowsh-app-build.XXXXXX")"
STAGE_APP="$BUILD_TMP/Cowsh.app"
trap 'rm -rf "$BUILD_TMP"' EXIT

INSTALL=0
OPEN_AFTER=0
MAKE_DMG=0
CLI_BIN="${COWSH_BIN_PATH:-}"

while [[ $# -gt 0 ]]; do
    case "$1" in
        --install) INSTALL=1 ;;
        --open) OPEN_AFTER=1 ;;
        --dmg) MAKE_DMG=1 ;;
        --cli-bin)
            if [[ $# -lt 2 || -z "${2:-}" ]]; then
                echo "error: --cli-bin requires a path" >&2
                exit 1
            fi
            shift
            CLI_BIN="$1"
            ;;
        -h|--help)
            echo "Usage: $0 [--dmg] [--cli-bin PATH] [--install] [--open]"
            echo "  --dmg            Also create dist/Cowsh-darwin-arm64.dmg + .sha256"
            echo "  --cli-bin PATH   Path to cowsh CLI binary to bundle inside Cowsh.app"
            echo "  --install        Copy dist/Cowsh.app to /Applications/Cowsh.app"
            echo "  --open           Launch the app after building/installing"
            exit 0
            ;;
        *)
            echo "Unknown argument: $1" >&2
            exit 1
            ;;
    esac
    shift
done

VERSION="$(awk -F'"' '/^version = / { print $2; exit }' "$ROOT/Cargo.toml")"
VERSION="${VERSION:-0.1.0}"

# Resolve cowsh CLI binary to bundle (makes Cowsh.app self-contained)
if [[ -z "$CLI_BIN" ]]; then
    if [[ -x "$ROOT/target/release/cowsh" ]]; then
        CLI_BIN="$ROOT/target/release/cowsh"
    elif command -v cowsh >/dev/null 2>&1; then
        CLI_BIN="$(command -v cowsh)"
    fi
fi

echo "Building Cowsh.app ($VERSION)..."

mkdir -p "$STAGE_APP/Contents/MacOS" "$STAGE_APP/Contents/Resources"

# Compile SwiftUI + AppKit native binary (Apple Silicon, macOS 15+)
swiftc \
    -O \
    -parse-as-library \
    -target arm64-apple-macosx15.0 \
    -framework SwiftUI \
    -framework AppKit \
    -framework Foundation \
    -framework ServiceManagement \
    -framework UserNotifications \
    "$SOURCES_DIR"/*.swift \
    -o "$STAGE_APP/Contents/MacOS/Cowsh"

# Bundle signed cowsh CLI inside Resources so DMG users need zero Rust/Homebrew setup
if [[ -n "$CLI_BIN" && -x "$CLI_BIN" ]]; then
    echo "Bundling cowsh CLI from: $CLI_BIN"
    cp "$CLI_BIN" "$STAGE_APP/Contents/Resources/cowsh"
    chmod +x "$STAGE_APP/Contents/Resources/cowsh"
    codesign --force --sign - --entitlements "$ROOT/entitlements.plist" "$STAGE_APP/Contents/Resources/cowsh"
else
    echo "Warning: cowsh CLI binary not found; building Cowsh.app without bundled CLI." >&2
fi

# Generate AppIcon.icns from assets/logo.png if present
LOGO="$ROOT/assets/logo.png"
if [[ -f "$LOGO" ]]; then
    ICON_DIR="$BUILD_TMP/icons"
    mkdir -p "$ICON_DIR"
    for size in 32 64 128 256 512 1024; do
        sips -s format png -z "$size" "$size" "$LOGO" --out "$ICON_DIR/${size}.png" >/dev/null
    done
    python3 - "$ICON_DIR" "$STAGE_APP/Contents/Resources/AppIcon.icns" <<'PY'
import os, struct, sys

icon_dir, out_path = sys.argv[1], sys.argv[2]
entries = [
    (b"ic11", "32.png"),
    (b"ic12", "64.png"),
    (b"ic07", "128.png"),
    (b"ic08", "256.png"),
    (b"ic13", "256.png"),
    (b"ic09", "512.png"),
    (b"ic14", "512.png"),
    (b"ic10", "1024.png"),
]
chunks = []
for tag, filename in entries:
    with open(os.path.join(icon_dir, filename), "rb") as f:
        data = f.read()
    chunks.append(tag + struct.pack(">I", 8 + len(data)) + data)

body = b"".join(chunks)
with open(out_path, "wb") as f:
    f.write(b"icns" + struct.pack(">I", 8 + len(body)) + body)
PY
fi

cat > "$STAGE_APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>Cowsh</string>
    <key>CFBundleExecutable</key>
    <string>Cowsh</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
    <key>CFBundleIdentifier</key>
    <string>in.suhaib.cowsh.app</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>Cowsh</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>${VERSION}</string>
    <key>CFBundleVersion</key>
    <string>${VERSION}</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.developer-tools</string>
    <key>LSMinimumSystemVersion</key>
    <string>15.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSPrincipalClass</key>
    <string>NSApplication</string>
</dict>
</plist>
EOF

# Sign outer app bundle WITHOUT --deep so the bundled cowsh binary retains its hypervisor entitlement
codesign --force --sign - "$STAGE_APP"
codesign --verify --deep --strict "$STAGE_APP"

# Atomically replace dist/Cowsh.app from staging
mkdir -p "$ROOT/dist"
DIST_SWAP="$(mktemp -d "$ROOT/dist/.cowsh-swap.XXXXXX")"
DIST_NEW="$DIST_SWAP/Cowsh.app"
DIST_OLD="$DIST_SWAP/Cowsh.app.old"
cleanup_swap() { rm -rf "$DIST_SWAP"; }
ditto "$STAGE_APP" "$DIST_NEW"
if [[ -e "$OUT_APP" ]]; then
    mv "$OUT_APP" "$DIST_OLD"
fi
if ! mv "$DIST_NEW" "$OUT_APP"; then
    if [[ -e "$DIST_OLD" ]]; then
        mv "$DIST_OLD" "$OUT_APP" || true
    fi
    cleanup_swap
    echo "error: failed to replace $OUT_APP" >&2
    exit 1
fi
cleanup_swap
echo "Built: $OUT_APP"

if [[ "$MAKE_DMG" -eq 1 ]]; then
    echo "Packaging DMG installer: $OUT_DMG..."
    DMG_STAGE="$BUILD_TMP/dmg-stage"
    mkdir -p "$DMG_STAGE"
    ditto "$OUT_APP" "$DMG_STAGE/Cowsh.app"
    ln -s /Applications "$DMG_STAGE/Applications"
    TMP_DMG="$BUILD_TMP/Cowsh-darwin-arm64.dmg"
    hdiutil create \
        -volname "Cowsh ${VERSION}" \
        -srcfolder "$DMG_STAGE" \
        -ov \
        -format UDZO \
        "$TMP_DMG" >/dev/null
    mv -f "$TMP_DMG" "$OUT_DMG"
    (cd "$ROOT/dist" && shasum -a 256 "$(basename "$OUT_DMG")" > "$(basename "$OUT_DMG").sha256")
    echo "Built: $OUT_DMG"
fi

# Exclude dist/ from Spotlight so local builds never appear as duplicate Cowsh.app entries
touch "$ROOT/dist/.metadata_never_index"

if [[ "$INSTALL" -eq 1 ]]; then
    TARGET="/Applications/Cowsh.app"
    TARGET_DIR="$(dirname "$TARGET")"
    if [[ ! -d "$TARGET_DIR" || ! -w "$TARGET_DIR" ]]; then
        echo "error: $TARGET_DIR is not writable; copy $OUT_APP manually or check permissions" >&2
        exit 1
    fi
    APP_SWAP="$(mktemp -d "$TARGET_DIR/.cowsh-swap.XXXXXX")"
    APP_NEW="$APP_SWAP/Cowsh.app"
    APP_OLD="$APP_SWAP/Cowsh.app.old"
    ditto "$OUT_APP" "$APP_NEW"
    if [[ -e "$TARGET" ]]; then
        if ! mv "$TARGET" "$APP_OLD"; then
            rm -rf "$APP_SWAP"
            echo "error: failed to move existing $TARGET aside (check permissions or quit Cowsh first)" >&2
            exit 1
        fi
    fi
    if ! mv "$APP_NEW" "$TARGET"; then
        if [[ -e "$APP_OLD" ]]; then
            mv "$APP_OLD" "$TARGET" || true
        fi
        rm -rf "$APP_SWAP"
        echo "error: failed to install $TARGET" >&2
        exit 1
    fi
    rm -rf "$APP_SWAP"
    if [[ "$MAKE_DMG" -eq 0 ]]; then
        rm -rf "$OUT_APP"
    fi
    echo "Installed: $TARGET"
    if [[ "$OPEN_AFTER" -eq 1 ]]; then
        open "$TARGET"
    fi
elif [[ "$OPEN_AFTER" -eq 1 ]]; then
    open "$OUT_APP"
fi
