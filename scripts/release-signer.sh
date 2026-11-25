#!/usr/bin/env bash
# The signer of Luxtable's releases: ReleaseSigners.current in
# app/Sources/LuxtableMac/Updates/ReleaseSigners.swift, the one installed copies accept
# updates from (docs/RELEASING.md, "The signing certificate"). Read from that file, so the
# app and the release script can't disagree.
#
#   scripts/release-signer.sh requirement <bundle id>   print the code requirement a release of
#                                                       that app must satisfy
#   scripts/release-signer.sh check <app>               fail unless <app> is validly signed and
#                                                       satisfies it (scripts/release.sh, before
#                                                       it publishes); warns when the
#                                                       certificate expires within 180 days
#   scripts/release-signer.sh identity                  print the keychain identity (its SHA-1)
#                                                       of the pinned signer; fail when no valid
#                                                       one is there
#
# `-f <file>` before the command reads the signer from another file of the same shape (tests).
set -euo pipefail

FILE="$(cd "$(dirname "$0")/.." && pwd)/app/Sources/LuxtableMac/Updates/ReleaseSigners.swift"
if [ "${1:-}" = -f ]; then
  FILE="${2:-}"
  shift 2
fi
die() { echo "release-signer: $*" >&2; exit 1; }
usage() { echo "usage: scripts/release-signer.sh [-f <file>] requirement <bundle id> | check <app> | identity" >&2; exit 2; }
[ -f "$FILE" ] || die "no $FILE"

# `static let current = UpdateSigner.certificate(sha1: "…", sha256: "…")` or `.developerID(team: "…")`.
decl="$(tr '\n' ' ' <"$FILE" | /usr/bin/sed -n 's/.*static let current = UpdateSigner\.\([A-Za-z]*([^)]*)\).*/\1/p')"
value() { printf '%s' "$decl" | /usr/bin/sed -n "s/.*[( ]$1: *\"\([^\"]*\)\".*/\1/p"; }
sha1="" sha256="" team=""
case "$decl" in
  certificate\(*)
    sha1="$(value sha1)" sha256="$(value sha256)"
    [[ "$sha1" =~ ^[0-9a-f]{40}$ && "$sha256" =~ ^[0-9a-f]{64}$ ]] || die "can't read the certificate's hashes from $FILE"
    signer="certificate leaf = H\"$sha1\""
    ;;
  developerID\(*)
    team="$(value team)"
    [[ "$team" =~ ^[A-Z0-9]{10}$ ]] || die "can't read the Developer ID team from $FILE"
    signer="anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists"
    signer="$signer and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"$team\""
    ;;
  *) die "can't read ReleaseSigners.current from $FILE" ;;
esac
# The same text as ReleaseSigners.requirement(identifier:signers:) with the one signer.
requirement() { echo "identifier \"$1\" and (($signer))"; }

case "${1:-}" in
  requirement)
    [ $# -eq 2 ] || usage
    requirement "$2"
    ;;
  check)
    [ $# -eq 2 ] || usage
    app="$2"
    id="$(/usr/bin/plutil -extract CFBundleIdentifier raw -o - "$app/Contents/Info.plist" 2>/dev/null)" \
      || die "$app has no readable Info.plist"
    /usr/bin/codesign --verify --deep --strict --all-architectures -R="$(requirement "$id")" "$app" \
      || die "$app isn't signed by the release signer in ${FILE##*/} (ad hoc, another certificate, or a broken signature). Installed copies would refuse it: see docs/RELEASING.md, \"The signing certificate\"."
    if [ -n "$sha256" ]; then
      work="$(mktemp -d)"
      trap '/bin/rm -rf "$work"' EXIT
      /usr/bin/codesign -d --extract-certificates="$work/cert" "$app" 2>/dev/null
      [ "$(/usr/bin/shasum -a 256 <"$work/cert0" | cut -d' ' -f1)" = "$sha256" ] \
        || die "the SHA-256 of $app's certificate isn't the one in ${FILE##*/}"
      if ! /usr/bin/openssl x509 -inform DER -in "$work/cert0" -noout -checkend $((180 * 86400)) >/dev/null; then
        end="$(/usr/bin/openssl x509 -inform DER -in "$work/cert0" -noout -enddate | cut -d= -f2)"
        echo "release-signer: warning: the signing certificate expires $end. Start the rotation now (docs/RELEASING.md, \"Replacing the certificate\"): once it has expired no release can be signed with it, and copies that never learned the next one stop updating." >&2
      fi
    fi
    echo "$app is signed by the release signer"
    ;;
  identity)
    [ $# -eq 1 ] || usage
    valid="$(/usr/bin/security find-identity -v -p codesigning)"
    if [ -n "$sha1" ]; then
      found="$(printf '%s\n' "$valid" | awk -v h="$(printf '%s' "$sha1" | tr a-f A-F)" '$2 == h { print $2 }' | head -1)"
    else
      found="$(printf '%s\n' "$valid" | { /usr/bin/grep -F "\"Developer ID Application: " || true; } \
        | { /usr/bin/grep -F "($team)\"" || true; } | awk '{ print $2 }' | head -1)"
    fi
    [ -n "$found" ] || die "the keychain has no valid identity for the release signer in ${FILE##*/} (expired, or made on another Mac?). See docs/RELEASING.md, \"The signing certificate\"."
    echo "$found"
    ;;
  *) usage ;;
esac
