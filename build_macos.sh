#!/bin/bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
DIST_DIR="${ROOT}/dist"
BUNDLE_ID="com.standalone_au.app"

# Only an emptiness pre-check with a friendly message.
shopt -s nullglob
AU_BUNDLES=("${ROOT}"/assets/*.component)
shopt -u nullglob

if [ ${#AU_BUNDLES[@]} -eq 0 ]; then
    echo "No .component bundle found in assets/. Copy your AUv2 plug-in bundle there first." >&2
    echo "(For a build without the real plug-in, run scripts/make-stub-component.sh.)" >&2
    exit 1
fi

# The single .component in assets/ is the source of truth for the app
# name, icon and hosted plug-in. If several are present the first
# (sorted) wins, matching the build script's generated config.
AU_BUNDLE="${AU_BUNDLES[0]}"
if [ ${#AU_BUNDLES[@]} -gt 1 ]; then
    echo "warning: multiple .component bundles in assets/; using ${AU_BUNDLE}" >&2
fi
AU_BUNDLE_NAME="$(basename "$AU_BUNDLE")"

plist_string()
{
    # plist_string <key> <plist> -> value or empty
    plutil -extract "$1" raw -o - "$2" 2>/dev/null || true
}

APP_NAME="$(plist_string CFBundleName "${AU_BUNDLE}/Contents/Info.plist")"
if [ -z "$APP_NAME" ]; then
    APP_NAME="$(plist_string CFBundleDisplayName "${AU_BUNDLE}/Contents/Info.plist")"
fi
if [ -z "$APP_NAME" ]; then
    APP_NAME="${AU_BUNDLE_NAME%.component}"
fi
# Control characters would break the generated Info.plist below.
APP_NAME="${APP_NAME//$'\r'/ }"
APP_NAME="${APP_NAME//$'\n'/ }"
APP_NAME="${APP_NAME//$'\t'/ }"

VERSION="$(plist_string CFBundleShortVersionString "${AU_BUNDLE}/Contents/Info.plist")"
if [ -z "$VERSION" ]; then
    VERSION="1.0.0"
fi

xml_escape()
{
    printf '%s' "$1" | sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g'
}

APP_PATH="${DIST_DIR}/${APP_NAME}.app"

export MACOSX_DEPLOYMENT_TARGET="12.0"
cargo build --release --manifest-path "${ROOT}/Cargo.toml"

# Assemble the app bundle. Stale apps from a previously hosted
# plug-in are purged first so a swapped plug-in can never launch
# the wrong host. The app being built is kept so its embedded plug-in
# can be synced in place instead of copied again (~250 MB).
for stale in "${DIST_DIR}"/*.app; do
    [ -e "$stale" ] || continue
    [ "$stale" = "$APP_PATH" ] || rm -rf "$stale"
done
mkdir -p "${APP_PATH}/Contents/MacOS" "${APP_PATH}/Contents/Resources/assets"

cp "${ROOT}/target/release/standalone_au" "${APP_PATH}/Contents/MacOS/${APP_NAME}"

# Bundle the plug-in inside the app's Resources. Sync in place when
# possible: rsync skips unchanged files, and drops any previous
# component with a different bundle name.
ASSETS_DEST="${APP_PATH}/Contents/Resources/assets"
PLUGIN_DEST="${ASSETS_DEST}/${AU_BUNDLE_NAME}"
for old in "${ASSETS_DEST}"/*.component; do
    [ -e "$old" ] || continue
    [ "$old" = "$PLUGIN_DEST" ] || rm -rf "$old"
done
if command -v rsync >/dev/null 2>&1; then
    mkdir -p "$PLUGIN_DEST"
    rsync -a --delete "${AU_BUNDLE}/" "${PLUGIN_DEST}/"
else
    rm -rf "$PLUGIN_DEST"
    cp -R "${AU_BUNDLE}" "${PLUGIN_DEST}"
fi

# Icon: prefer the plug-in bundle's icon, else assets/app-icon.*.
ICON_FILE=""
ICON_SRC=""
PLUGIN_ICON_NAME="$(plist_string CFBundleIconFile "${AU_BUNDLE}/Contents/Info.plist")"
if [ -n "$PLUGIN_ICON_NAME" ]; then
    case "$PLUGIN_ICON_NAME" in
        *.icns|*.png|*.jpg|*.jpeg) ;;
        *) PLUGIN_ICON_NAME="${PLUGIN_ICON_NAME}.icns" ;;
    esac
    if [ -f "${AU_BUNDLE}/Contents/Resources/${PLUGIN_ICON_NAME}" ]; then
        ICON_SRC="${AU_BUNDLE}/Contents/Resources/${PLUGIN_ICON_NAME}"
    fi
fi
if [ -z "$ICON_SRC" ]; then
    for candidate in "${ROOT}"/assets/app-icon.icns "${ROOT}"/assets/app-icon.png; do
        if [ -f "$candidate" ]; then
            ICON_SRC="$candidate"
            break
        fi
    done
fi
if [ -n "$ICON_SRC" ]; then
    case "$ICON_SRC" in
        *.icns)
            # Drop byte-identical duplicate ICNS chunks (some plug-in
            # icons repeat the same 1024px image); fall back to a plain
            # copy if the icon is malformed or python3 is unavailable.
            if ! /usr/bin/python3 "${ROOT}/scripts/prune-icns.py" \
                "$ICON_SRC" "${APP_PATH}/Contents/Resources/AppIcon.icns"; then
                cp "$ICON_SRC" "${APP_PATH}/Contents/Resources/AppIcon.icns"
            fi
            ICON_FILE="AppIcon"
            ;;
        *.png|*.jpg|*.jpeg)
            # Best effort: modern sips can often write icns directly.
            if sips -s format icns "$ICON_SRC" --out "${APP_PATH}/Contents/Resources/AppIcon.icns" >/dev/null 2>&1; then
                ICON_FILE="AppIcon"
            else
                rm -f "${APP_PATH}/Contents/Resources/AppIcon.icns"
            fi
            ;;
    esac
fi

ICON_PLIST=""
if [ -n "$ICON_FILE" ]; then
    ICON_PLIST="    <key>CFBundleIconFile</key>
    <string>${ICON_FILE}</string>
"
fi

cat > "${APP_PATH}/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>$(xml_escape "$APP_NAME")</string>
    <key>CFBundleDisplayName</key>
    <string>$(xml_escape "$APP_NAME")</string>
    <key>CFBundleIdentifier</key>
    <string>${BUNDLE_ID}</string>
    <key>CFBundleExecutable</key>
    <string>$(xml_escape "$APP_NAME")</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$(xml_escape "$VERSION")</string>
    <key>CFBundleVersion</key>
    <string>$(xml_escape "$VERSION")</string>
${ICON_PLIST}    <key>LSMinimumSystemVersion</key>
    <string>12.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSMicrophoneUsageDescription</key>
    <string>Allow access to audio input.</string>
</dict>
</plist>
PLIST

# Create the stable local signing identity once (best effort; the
# sign script falls back to ad-hoc signing without it, which makes
# macOS re-ask for microphone permission after each rebuild).
"${ROOT}/scripts/ensure-signing-identity.sh" >/dev/null || true

# Signing must run last, after the plug-in is embedded: sealing
# before the copy would leave a bundle with missing resources.
"${ROOT}/scripts/sign-app-bundle.sh" "$APP_PATH" "$BUNDLE_ID"

# The microphone permission is keyed to this signature, so a broken
# one means macOS will ask again on every launch. Warn, don't fail.
if ! codesign --verify --deep --strict "$APP_PATH" >/dev/null 2>&1; then
    echo "warning: ${APP_PATH} has an invalid code signature; microphone permission may be re-asked." >&2
fi

echo "Built ${APP_PATH}"

if [ "${1:-}" != "--no-open" ] && [ "${NO_OPEN:-0}" != "1" ]; then
    open "$APP_PATH"
fi
