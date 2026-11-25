#!/usr/bin/env bash
# Create a stable, self-signed code-signing identity "Luxtable Dev" in the login
# keychain, so every build has the same designated requirement and macOS privacy
# (TCC) grants survive rebuilds. Ad-hoc signatures change the cdhash per build,
# which silently drops grants such as Removable Volumes and Local Network.
#
# A self-signed identity, trusted for code signing on this Mac alone. A contributor's own
# is for development only. The maintainer's also signs the releases until they move to a
# Developer ID: installed copies accept updates from that one certificate
# (docs/RELEASING.md, "The signing certificate").
#
# Run once, interactively (macOS may ask for your login keychain password):
#   scripts/make-signing-identity.sh            "Luxtable Dev": build-app.sh picks it up
#   scripts/make-signing-identity.sh "<name>"   under another name: the next release
#                                               certificate, next to the current one
#                                               (docs/RELEASING.md, "Replacing the certificate")
# It prints the certificate's fingerprints and expiry date.
set -euo pipefail
NAME="${1:-Luxtable Dev}"
[[ "$NAME" =~ ^[A-Za-z0-9][A-Za-z0-9\ ._-]*$ ]] || { echo "usage: scripts/make-signing-identity.sh [<name>]" >&2; exit 2; }
KEYCHAIN="$HOME/Library/Keychains/login.keychain-db"

if security find-identity -p codesigning "$KEYCHAIN" | grep -q "\"$NAME\""; then
  echo "\"$NAME\" already exists:"
  security find-identity -p codesigning "$KEYCHAIN" | grep "\"$NAME\""
  exit 0
fi

# The private key exists outside the keychain only in this folder, which nobody else can
# open, and only encrypted; the folder goes on every way out, an interrupt included.
umask 077
WORK="$(mktemp -d)"
chmod 700 "$WORK"
trap '/bin/rm -rf "$WORK"' EXIT
trap 'exit 130' INT TERM HUP
cat >"$WORK/openssl.cnf" <<EOF
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = $NAME
[ext]
basicConstraints = critical,CA:false
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
EOF

# One throwaway password encrypts the key file and the PKCS#12. It reaches openssl through
# the environment, not argv. (`security import` below has no such option; by then it only
# guards a file in $WORK.)
PASS="$(/usr/bin/openssl rand -hex 16)"
export PASS
/usr/bin/openssl req -x509 -newkey rsa:2048 -passout "env:PASS" -days 730 -config "$WORK/openssl.cnf" \
  -keyout "$WORK/key.pem" -out "$WORK/cert.pem" 2>/dev/null
/usr/bin/openssl pkcs12 -export -inkey "$WORK/key.pem" -passin "env:PASS" -in "$WORK/cert.pem" -name "$NAME" \
  -passout "env:PASS" -out "$WORK/id.p12" -legacy 2>/dev/null \
  || /usr/bin/openssl pkcs12 -export -inkey "$WORK/key.pem" -passin "env:PASS" -in "$WORK/cert.pem" -name "$NAME" \
       -passout "env:PASS" -out "$WORK/id.p12"

# -T: codesign, and nothing else, may use the key without a prompt on every build (never
# -A, which would let any program use it).
security import "$WORK/id.p12" -k "$KEYCHAIN" -P "$PASS" -T /usr/bin/codesign
# Trust the certificate for code signing (asks for your password).
security add-trusted-cert -r trustRoot -p codeSign -k "$KEYCHAIN" "$WORK/cert.pem"

der() { /usr/bin/openssl x509 -in "$WORK/cert.pem" -outform DER; }
echo "Created \"$NAME\":"
security find-identity -p codesigning "$KEYCHAIN" | grep "\"$NAME\"" || true
echo "  SHA-1    $(der | /usr/bin/shasum -a 1 | cut -d' ' -f1)"
echo "  SHA-256  $(der | /usr/bin/shasum -a 256 | cut -d' ' -f1)"
echo "  expires  $(/usr/bin/openssl x509 -in "$WORK/cert.pem" -noout -enddate | cut -d= -f2)"
echo "Rebuild with scripts/build-app.sh; the first launch re-asks for permissions once, then they stick."
