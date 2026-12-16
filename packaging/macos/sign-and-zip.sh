#!/bin/bash
# Signs the app bundle, has Apple notarize it, and zips it for download.
# Usage: sign-and-zip.sh "Query Desk.app" output.zip
#
# With none of these variables set, the app is only signed ad hoc, and macOS
# blocks the downloaded app until someone approves it. Otherwise all are needed:
#   MACOS_CERTIFICATE_P12       Developer ID Application certificate and key (.p12), base64
#   MACOS_CERTIFICATE_PASSWORD  password of the .p12
#   APPLE_API_KEY_P8            App Store Connect team API key (.p8), base64
#   APPLE_API_KEY_ID            ID of that key
#   APPLE_API_ISSUER_ID         issuer ID shown above the list of keys
set -euo pipefail

APP="$1"
ZIP="$2"

missing=()
given=0
for name in MACOS_CERTIFICATE_P12 MACOS_CERTIFICATE_PASSWORD \
            APPLE_API_KEY_P8 APPLE_API_KEY_ID APPLE_API_ISSUER_ID; do
  if [ -n "${!name:-}" ]; then given=$((given + 1)); else missing+=("$name"); fi
done

if [ "$given" -eq 0 ]; then
  echo "::warning::No signing secrets for this build: the Mac app is signed ad hoc and not notarized."
  codesign --force --sign - "$APP"
  ditto -c -k --keepParent "$APP" "$ZIP"
  exit 0
fi
if [ "${#missing[@]}" -gt 0 ]; then
  echo "::error::Missing signing secrets: ${missing[*]}"
  exit 1
fi

WORK=$(mktemp -d)
KEYCHAIN="$WORK/signing.keychain-db"
cleanup() {
  security delete-keychain "$KEYCHAIN" 2>/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT

# The certificate goes into a temporary keychain that only this script uses.
KEYCHAIN_PASSWORD=$(openssl rand -hex 24)
printf '%s' "$MACOS_CERTIFICATE_P12" | base64 --decode > "$WORK/cert.p12"
printf '%s' "$APPLE_API_KEY_P8" | base64 --decode > "$WORK/key.p8"
security create-keychain -p "$KEYCHAIN_PASSWORD" "$KEYCHAIN"
security set-keychain-settings -lut 3600 "$KEYCHAIN"
security unlock-keychain -p "$KEYCHAIN_PASSWORD" "$KEYCHAIN"
security import "$WORK/cert.p12" -k "$KEYCHAIN" -P "$MACOS_CERTIFICATE_PASSWORD" -T /usr/bin/codesign
security set-key-partition-list -S apple-tool:,apple: -s -k "$KEYCHAIN_PASSWORD" "$KEYCHAIN" > /dev/null

# codesign only finds certificates in keychains on the search list.
keychains=()
while IFS= read -r line; do
  line="${line#*\"}"
  keychains+=("${line%\"*}")
done < <(security list-keychains -d user)
security list-keychains -d user -s "$KEYCHAIN" ${keychains[@]+"${keychains[@]}"}

IDENTITY=$(security find-identity -v -p codesigning "$KEYCHAIN" \
  | awk '/"Developer ID Application:/ { print $2; exit }')
if [ -z "$IDENTITY" ]; then
  echo "::error::The .p12 holds no valid \"Developer ID Application\" certificate with its private key."
  exit 1
fi

# Notarization requires the hardened runtime and a secure timestamp.
codesign --force --options runtime --timestamp --keychain "$KEYCHAIN" --sign "$IDENTITY" "$APP"
codesign --verify --strict --verbose=2 "$APP"

API_KEY=(--key "$WORK/key.p8" --key-id "$APPLE_API_KEY_ID" --issuer "$APPLE_API_ISSUER_ID")
ditto -c -k --keepParent "$APP" "$WORK/upload.zip"
submitted=0
xcrun notarytool submit "$WORK/upload.zip" "${API_KEY[@]}" \
  --wait --timeout 30m --output-format json > "$WORK/result.json" || submitted=$?
cat "$WORK/result.json"
echo
status=$(plutil -extract status raw -o - "$WORK/result.json" 2>/dev/null || true)
if [ "$submitted" -ne 0 ] || [ "$status" != "Accepted" ]; then
  if id=$(plutil -extract id raw -o - "$WORK/result.json" 2>/dev/null); then
    xcrun notarytool log "$id" "${API_KEY[@]}" || true
  fi
  echo "::error::Apple did not notarize the app (status: ${status:-none})."
  exit 1
fi

# Attach the ticket, so the first start also works offline, then zip that copy.
xcrun stapler staple "$APP"
spctl --assess --type execute --verbose=2 "$APP"
ditto -c -k --keepParent "$APP" "$ZIP"
