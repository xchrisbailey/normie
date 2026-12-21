#!/usr/bin/env bash
# Build NormieCore.xcframework (device, Release), archive Normie for iOS with the
# real Google OAuth reversed client URL scheme, export an OTA .ipa, verify the
# baked Info.plist, and publish to ~/ota for Tailscale OTA installation.
#
# Usage:
#   scripts/ios-ota.sh [--skip-rust] [--method debugging|release-testing] [--check-only]
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PROJECT_PATH="$REPO_ROOT/ios/Normie/Normie.xcodeproj"
SCHEME="Normie"
TEAM_ID="5U2B7W5F39"
BUILD_DIR="/tmp/ota-build"
OTA_DIR="$HOME/ota"
OTA_URL="https://drone.pufferfish-typhon.ts.net/ota/"

SKIP_RUST=0
EXPORT_METHOD="debugging"
CHECK_ONLY=0

die() {
  echo "ios-ota: $*" >&2
  exit 1
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --skip-rust)
      SKIP_RUST=1
      ;;
    --method)
      shift
      [ "$#" -gt 0 ] || die "--method requires debugging or release-testing"
      EXPORT_METHOD="$1"
      ;;
    --check-only)
      CHECK_ONLY=1
      ;;
    -h|--help)
      sed -n '2,7p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      die "unknown option: $1 (pass --help for usage)"
      ;;
  esac
  shift
done

case "$EXPORT_METHOD" in
  debugging|release-testing) ;;
  *) die "--method must be debugging or release-testing (got: $EXPORT_METHOD)" ;;
esac

validate_oauth_scheme() {
  local raw="$1"
  local source_desc="$2"
  local trimmed
  trimmed="$(printf '%s' "$raw" | tr -d '\r\n' | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')"
  [ -n "$trimmed" ] || die "$source_desc is empty; set IOS_GOOGLE_OAUTH_REVERSED_CLIENT_ID"
  case "$trimmed" in
    *normie-ios-placeholder*)
      die "$source_desc is still the placeholder scheme; set the real Google OAuth reversed client ID"
      ;;
    *'$('*)
      die "$source_desc contains unexpanded Xcode variable syntax"
      ;;
    com.googleusercontent.apps.*)
      ;;
    *)
      die "$source_desc must start with com.googleusercontent.apps."
      ;;
  esac
  printf '%s' "$trimmed"
}

resolve_oauth_scheme() {
  if [ -n "${IOS_GOOGLE_OAUTH_REVERSED_CLIENT_ID:-}" ]; then
    validate_oauth_scheme "$IOS_GOOGLE_OAUTH_REVERSED_CLIENT_ID" "IOS_GOOGLE_OAUTH_REVERSED_CLIENT_ID"
    return 0
  fi
  if [ -n "${GOOGLE_OAUTH_REVERSED_CLIENT_ID:-}" ]; then
    validate_oauth_scheme "$GOOGLE_OAUTH_REVERSED_CLIENT_ID" "GOOGLE_OAUTH_REVERSED_CLIENT_ID"
    return 0
  fi
  command -v gh >/dev/null 2>&1 || die "gh CLI not found and IOS_GOOGLE_OAUTH_REVERSED_CLIENT_ID is unset"
  local from_gh
  from_gh="$(gh variable get IOS_GOOGLE_OAUTH_REVERSED_CLIENT_ID 2>/dev/null || true)"
  validate_oauth_scheme "$from_gh" "gh variable IOS_GOOGLE_OAUTH_REVERSED_CLIENT_ID"
}

OAUTH_SCHEME="$(resolve_oauth_scheme)"

if [ "$CHECK_ONLY" -eq 1 ]; then
  echo "ios-ota: OAuth URL scheme check passed (method=$EXPORT_METHOD)"
  exit 0
fi

trap 'rm -rf "$BUILD_DIR"' EXIT

if [ "$SKIP_RUST" -eq 0 ]; then
  echo "ios-ota: building NormieCore.xcframework (device, release)..."
  bash "$REPO_ROOT/scripts/ios-build-xcframework.sh" --target device --release
fi

rm -rf "$BUILD_DIR"
mkdir -p "$BUILD_DIR"

ARCHIVE_PATH="$BUILD_DIR/Normie.xcarchive"
EXPORT_PATH="$BUILD_DIR/export"
EXPORT_PLIST="$BUILD_DIR/ExportOptions.plist"

cat << EOF > "$EXPORT_PLIST"
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>method</key>
  <string>${EXPORT_METHOD}</string>
  <key>signingStyle</key>
  <string>automatic</string>
  <key>teamID</key>
  <string>${TEAM_ID}</string>
</dict>
</plist>
EOF

echo "ios-ota: archiving $SCHEME (Release, generic/platform=iOS)..."
xcodebuild archive \
  -project "$PROJECT_PATH" \
  -scheme "$SCHEME" \
  -configuration Release \
  -destination "generic/platform=iOS" \
  -archivePath "$ARCHIVE_PATH" \
  GOOGLE_OAUTH_REVERSED_CLIENT_ID="$OAUTH_SCHEME" \
  -allowProvisioningUpdates

echo "ios-ota: exporting .ipa (method=$EXPORT_METHOD)..."
EXPORT_ARGS=(
  -exportArchive
  -archivePath "$ARCHIVE_PATH"
  -exportPath "$EXPORT_PATH"
  -exportOptionsPlist "$EXPORT_PLIST"
)
if [ "$EXPORT_METHOD" = "release-testing" ]; then
  EXPORT_ARGS+=(-allowProvisioningUpdates)
fi
xcodebuild "${EXPORT_ARGS[@]}"

IPA_PATH="$EXPORT_PATH/Normie.ipa"
[ -f "$IPA_PATH" ] || die "expected exported IPA at $IPA_PATH"

BAKED_SCHEME="$(unzip -p "$IPA_PATH" "Payload/Normie.app/Info.plist" | plutil -extract CFBundleURLTypes.0.CFBundleURLSchemes.0 raw -)"
validate_oauth_scheme "$BAKED_SCHEME" "exported Normie.app/Info.plist CFBundleURLSchemes.0" >/dev/null

VERSION="$(unzip -p "$IPA_PATH" "Payload/Normie.app/Info.plist" | plutil -extract CFBundleShortVersionString raw -)"

mkdir -p "$OTA_DIR"
cp "$IPA_PATH" "$OTA_DIR/Normie.ipa"
[ -x "$OTA_DIR/publish.sh" ] || die "missing executable $OTA_DIR/publish.sh"
"$OTA_DIR/publish.sh"

HTTP_CODE="$(curl -s -o /dev/null -w '%{http_code}' "$OTA_URL" || true)"
[ "$HTTP_CODE" = "200" ] || die "OTA server at $OTA_URL returned HTTP $HTTP_CODE (expected 200)"

echo "ios-ota: published Normie v$VERSION -> $OTA_URL"
