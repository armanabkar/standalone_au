#!/bin/bash
#
# Creates (once) and reuses a self-signed code-signing certificate, then prints
# its name on stdout.
#
# Why this exists: macOS keys the microphone permission (and every other TCC
# grant) to the app's *designated requirement*. An ad-hoc signature reports
# `cdhash H"..."`, which changes every time the binary is relinked, so TCC
# treats each build as a brand-new app and re-asks for the microphone on every
# launch. Signing with a long-lived certificate makes the requirement
# `identifier "..." and certificate leaf = H"..."`, which is identical across
# rebuilds, so the grant sticks permanently.
#
# The certificate lives outside every build directory (those get wiped) so the
# identity survives `rm -rf build*`. It is a throwaway local identity: nobody
# trusts it and it grants no privileges.
#
# Exits 0 and prints the identity name on success. Exits 1 if the identity
# could not be created; callers fall back to ad-hoc signing.

set -euo pipefail

IDENTITY="standalone_au Local Signing"
KEYCHAIN="$HOME/Library/Keychains/login.keychain-db"

# Absolute paths: the build invokes this script with a minimal
# PATH where /usr/bin may be missing, and `security` only lives there.
SECURITY=/usr/bin/security

identity_exists()
{
    # find-identity checks for both the certificate and its private key; -v is
    # deliberately omitted because this local certificate is not trusted.
    "$SECURITY" find-identity -p codesigning "$KEYCHAIN" 2>/dev/null \
        | grep -F "\"$IDENTITY\"" >/dev/null
}

if identity_exists; then
    echo "$IDENTITY"
    exit 0
fi

# A certificate without a usable private key cannot sign. Remove such a stale
# certificate so importing a fresh identity does not leave an ambiguous match.
if "$SECURITY" find-certificate -c "$IDENTITY" "$KEYCHAIN" >/dev/null 2>&1; then
    "$SECURITY" delete-certificate -c "$IDENTITY" "$KEYCHAIN" >/dev/null 2>&1 || true
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# A config file instead of -addext: macOS ships LibreSSL/OpenSSL builds that do
# not all implement OpenSSL's -addext.
cat > "$TMP/openssl.cnf" <<'CNF'
[req]
distinguished_name = dn
x509_extensions     = ext
prompt              = no

[dn]
CN = standalone_au Local Signing

[ext]
basicConstraints       = critical,CA:FALSE
keyUsage               = critical,digitalSignature
extendedKeyUsage       = critical,codeSigning
subjectKeyIdentifier   = hash
CNF

if [ -x /usr/bin/openssl ]; then
    OPENSSL=/usr/bin/openssl
else
    OPENSSL=openssl
fi

# Output is suppressed on purpose (progress chatter), but say so if it fails:
# under `set -e` a bare failure here would exit silently with no clue why the
# build fell back to ad-hoc signing.
if ! "$OPENSSL" req -x509 -newkey rsa:2048 -nodes -sha256 -days 3650 \
    -keyout "$TMP/key.pem" -out "$TMP/cert.pem" \
    -config "$TMP/openssl.cnf" >/dev/null 2>&1; then
    echo "warning: could not generate the local code-signing certificate; the app will be ad-hoc signed" >&2
    exit 1
fi

# PEM, not PKCS#12: macOS `security import` rejects the modern MAC that
# OpenSSL 3/4 writes into a .p12 ("MAC verification failed during PKCS12
# import"), while plain PEM imports cleanly.
#
# -T scopes the private key's ACL to /usr/bin/codesign so signing never pops a
# "wants to use your key in your keychain" dialog in the middle of a build.
if ! "$SECURITY" import "$TMP/cert.pem" -k "$KEYCHAIN" >/dev/null 2>&1 \
   || ! "$SECURITY" import "$TMP/key.pem" -k "$KEYCHAIN" -T /usr/bin/codesign >/dev/null 2>&1; then
    echo "warning: could not install the local code-signing certificate; the app will be ad-hoc signed" >&2
    exit 1
fi

if ! identity_exists; then
    echo "warning: the local code-signing identity is not usable; the app will be ad-hoc signed" >&2
    exit 1
fi

echo "$IDENTITY"
