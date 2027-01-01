#!/bin/bash
#
# Creates a minimal placeholder .component bundle, for builds that must not
# (CI) or cannot (no plug-in at hand) use the real Audio Unit:
#
#   * The Rust build only needs Contents/Info.plist to derive the app name.
#   * The build copies the bundle into the app and code-signs the result.
#
# The stub executable is a real Mach-O (so signing/deep verification sees a
# well-formed nested binary), but it exports no AU factory: it is NOT a
# loadable Audio Unit, and the built app will report that it cannot create
# the plug-in instance. It exists so build + bundle + tests can run where
# the proprietary plug-in cannot be present (it is gitignored). For a
# working standalone app, put the real .component in assets/ instead.
#
# Usage: make-stub-component.sh [destination-bundle-path]
# Default destination: assets/StubAmp.component (gitignored, like
# every real plug-in bundle). Refuses any destination not named
# StubAmp.component, so it can never delete a real plug-in bundle by
# accident.

set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DEST="${1:-$ROOT/assets/StubAmp.component}"

case "$(basename "$DEST")" in
    StubAmp.component) ;;
    *)
        echo "refusing to touch a bundle not named StubAmp.component: $DEST" >&2
        exit 1
        ;;
esac

rm -rf "$DEST"
mkdir -p "$DEST/Contents/MacOS"

cat > "$DEST/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>StubAmp</string>
    <key>CFBundleDisplayName</key>
    <string>StubAmp</string>
    <key>CFBundleIdentifier</key>
    <string>com.standalone_au.stubamp</string>
    <key>CFBundleExecutable</key>
    <string>StubAmp</string>
    <key>CFBundlePackageType</key>
    <string>BNDL</string>
    <key>CFBundleShortVersionString</key>
    <string>1.0</string>
    <key>CFBundleVersion</key>
    <string>1</string>
    <key>AudioComponents</key>
    <array>
        <dict>
            <key>type</key>
            <string>aufx</string>
            <key>subtype</key>
            <string>STUB</string>
            <key>manufacturer</key>
            <string>STUB</string>
            <key>name</key>
            <string>StubAmp</string>
            <key>description</key>
            <string>StubAmp (CI stub, not a loadable Audio Unit)</string>
            <key>factoryFunction</key>
            <string>StubAUFactory</string>
            <key>version</key>
            <integer>1</integer>
        </dict>
    </array>
</dict>
</plist>
PLIST

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
cat > "$TMP/stub.c" <<'C'
int main (void) { return 0; }
C

CLANG="${CLANG:-clang}"
if ! command -v "$CLANG" >/dev/null 2>&1; then
    CLANG=cc
fi
"$CLANG" -mmacosx-version-min=12.0 -o "$DEST/Contents/MacOS/StubAmp" "$TMP/stub.c"

# Ad-hoc sign the nested executable so `codesign --verify --deep` on the
# host app sees a well-formed nested binary. Non-fatal: the host app's own
# signature (produced by the build) is what CI verifies.
if ! /usr/bin/codesign --force --sign - "$DEST/Contents/MacOS/StubAmp" >/dev/null 2>&1; then
    echo "warning: could not ad-hoc sign the stub executable" >&2
fi

echo "Created stub .component at $DEST (compile/sign fixture only, not a loadable AU)"
