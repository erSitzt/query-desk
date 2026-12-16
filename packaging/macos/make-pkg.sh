#!/bin/bash
# Wraps the signed app bundle in an installer package for MDM (Intune: "macOS app (PKG)").
# The package installs the app into /Applications. It is not signed: an MDM installs
# unsigned packages, a double-click in Finder does not.
# Usage: make-pkg.sh "Query Desk.app" output.pkg
set -euo pipefail

APP="$1"
PKG="$2"
PLIST="$APP/Contents/Info.plist"
IDENTIFIER=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$PLIST")
VERSION=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$PLIST")

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
mkdir "$WORK/root"
ditto "$APP" "$WORK/root/$(basename "$APP")"

# By default the installer looks for an app with the same bundle ID anywhere on the disk
# (an older copy in Downloads, say) and replaces that one: always install to /Applications.
pkgbuild --analyze --root "$WORK/root" "$WORK/components.plist"
/usr/libexec/PlistBuddy -c 'Set :0:BundleIsRelocatable false' "$WORK/components.plist"

pkgbuild --root "$WORK/root" --component-plist "$WORK/components.plist" \
  --identifier "$IDENTIFIER" --version "$VERSION" --install-location /Applications "$PKG"
pkgutil --payload-files "$PKG"
