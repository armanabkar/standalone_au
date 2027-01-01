#!/bin/bash
#
# Seals an app bundle's code signature. Called as the very last build step,
# after the bundled .component has been copied into Contents/Resources.
#
# Two things depend on this signature:
#
#   * macOS's microphone permission. TCC stores the app's designated
#     requirement and only reuses the grant when it still matches.
#   * Bundle validity. A bare linker signature leaves `Info.plist=not bound`
#     and `Sealed Resources=none`, `codesign --verify` fails, and TCC cannot
#     persist the grant at all - so the permission is re-asked on every launch.
#
# Signs with the stable local certificate when it exists (so rebuilds do not
# change the designated requirement), otherwise falls back to ad-hoc.

# No `set -e` here, deliberately: a failed primary signing attempt must fall
# through to the ad-hoc retry below instead of aborting the build.
set -uo pipefail

APP="${1:?usage: sign-app-bundle.sh <app-bundle> [bundle-id]}"
BUNDLE_ID="${2:-com.standalone_au.app}"
IDENTITY="standalone_au Local Signing"
KEYCHAIN="$HOME/Library/Keychains/login.keychain-db"

# Absolute paths: the build invokes this script with minimal PATH.
SECURITY=/usr/bin/security
CODESIGN=/usr/bin/codesign

SIGN=(--force --timestamp=none --identifier "$BUNDLE_ID")

if "$SECURITY" find-identity -p codesigning "$KEYCHAIN" 2>/dev/null \
    | grep -F "\"$IDENTITY\"" >/dev/null; then
    SIGN+=(--sign "$IDENTITY")
else
    SIGN+=(--sign -)
fi

if "$CODESIGN" "${SIGN[@]}" "$APP"; then
    exit 0
fi

echo "warning: signing with '$IDENTITY' failed; re-signing ad-hoc" >&2
"$CODESIGN" --force --sign - --timestamp=none --identifier "$BUNDLE_ID" "$APP"
