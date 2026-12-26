#!/usr/bin/env bash
# Formal Apple signing, macOS notarization, and iOS TestFlight / App Store upload.
# Runs on a macOS build host with Apple Developer credentials configured in
# apps/apple/Config/Release.local.env (or environment variables).
#
# Examples:
#   apps/apple/scripts/release-signed.sh --check-only
#   apps/apple/scripts/release-signed.sh --mac-only
#   apps/apple/scripts/release-signed.sh --ios-only
#   BUILD_NUMBER=65 apps/apple/scripts/release-signed.sh --ios-only
#   apps/apple/scripts/release-signed.sh --ios-only --no-upload
set -euo pipefail
export PATH="/opt/homebrew/bin:/usr/local/bin:$PATH"
CALLER_PWD="$PWD"
cd "$(dirname "$0")/.."

DO_MAC=true
DO_IOS=true
CHECK_ONLY=false
SKIP_NOTARIZE=false
FORCE_NO_UPLOAD=false
ENV_FILE=""

usage() {
  cat <<'EOF'
Usage: apps/apple/scripts/release-signed.sh [options]

Options:
  --mac-only        Build, Developer ID sign, and notarize macOS DMG only
  --ios-only        Archive and upload/export iOS build only
  --check-only      Verify local tools, icon, privacy manifests, and credentials only
  --skip-notarize   Sign macOS app & DMG with Developer ID without submitting to notarytool
  --no-upload       Export signed iOS .ipa locally instead of uploading to App Store Connect
  --env-file PATH   Load signing variables from PATH (default: Config/Release.local.env if present)
  -h, --help        Show this help
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --mac-only) DO_IOS=false ;;
    --ios-only) DO_MAC=false ;;
    --check-only) CHECK_ONLY=true ;;
    --skip-notarize) SKIP_NOTARIZE=true ;;
    --no-upload) FORCE_NO_UPLOAD=true ;;
    --env-file) shift; [ $# -gt 0 ] || { echo "Missing value for --env-file" >&2; exit 2; }; ENV_FILE="$1" ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
  shift
done

# Preserve caller-supplied overrides so env file values act as defaults.
_PRE_APPLE_TEAM_ID="${APPLE_TEAM_ID:-}"
_PRE_APPLE_MAC_SIGN_IDENTITY="${APPLE_MAC_SIGN_IDENTITY:-}"
_PRE_APPLE_ASC_KEY_PATH="${APPLE_ASC_KEY_PATH:-}"
_PRE_APPLE_ASC_KEY_ID="${APPLE_ASC_KEY_ID:-}"
_PRE_APPLE_ASC_ISSUER_ID="${APPLE_ASC_ISSUER_ID:-}"
_PRE_APPLE_NOTARY_PROFILE="${APPLE_NOTARY_PROFILE:-}"
_PRE_NEXBOT_MAC_BUNDLE_ID="${NEXBOT_MAC_BUNDLE_ID:-}"
_PRE_NEXBOT_IOS_BUNDLE_ID="${NEXBOT_IOS_BUNDLE_ID:-}"
_PRE_NEXBOT_APP_STORE_URL="${NEXBOT_APP_STORE_URL:-}"
_PRE_NEXBOT_DISTRIBUTION_CHANNEL="${NEXBOT_DISTRIBUTION_CHANNEL:-}"
_PRE_APPLE_IOS_EXPORT_METHOD="${APPLE_IOS_EXPORT_METHOD:-}"
_PRE_APPLE_IOS_UPLOAD="${APPLE_IOS_UPLOAD:-}"
_PRE_APPLE_IOS_ARCHIVE_IDENTITY="${APPLE_IOS_ARCHIVE_IDENTITY:-}"
_PRE_ACTIVITY_PROFILE="${APPLE_IOS_ACTIVITY_PROVISIONING_PROFILE:-}"
_PRE_NOTIFICATION_PROFILE="${APPLE_IOS_NOTIFICATION_PROVISIONING_PROFILE:-}"
_PRE_NOTIFICATION_CONTENT_PROFILE="${APPLE_IOS_NOTIFICATION_CONTENT_PROVISIONING_PROFILE:-}"
_PRE_APPLE_IOS_PROVISIONING_PROFILE="${APPLE_IOS_PROVISIONING_PROFILE:-}"
_PRE_BUILD_NUMBER="${BUILD_NUMBER:-}"
_PRE_KEYCHAIN_PATH="${KEYCHAIN_PATH:-}"
_PRE_KEYCHAIN_PASSWORD="${KEYCHAIN_PASSWORD:-}"

if [ -n "$ENV_FILE" ]; then
  if [ ! -f "$ENV_FILE" ] && [ -f "$CALLER_PWD/$ENV_FILE" ]; then
    ENV_FILE="$CALLER_PWD/$ENV_FILE"
  fi
  [ -f "$ENV_FILE" ] || { echo "Env file not found: $ENV_FILE" >&2; exit 2; }
  # shellcheck disable=SC1090
  set -a; source "$ENV_FILE"; set +a
elif [ -f Config/Release.local.env ]; then
  # shellcheck disable=SC1091
  set -a; source Config/Release.local.env; set +a
fi

[ -n "$_PRE_APPLE_TEAM_ID" ] && APPLE_TEAM_ID="$_PRE_APPLE_TEAM_ID"
[ -n "$_PRE_APPLE_MAC_SIGN_IDENTITY" ] && APPLE_MAC_SIGN_IDENTITY="$_PRE_APPLE_MAC_SIGN_IDENTITY"
[ -n "$_PRE_APPLE_ASC_KEY_PATH" ] && APPLE_ASC_KEY_PATH="$_PRE_APPLE_ASC_KEY_PATH"
[ -n "$_PRE_APPLE_ASC_KEY_ID" ] && APPLE_ASC_KEY_ID="$_PRE_APPLE_ASC_KEY_ID"
[ -n "$_PRE_APPLE_ASC_ISSUER_ID" ] && APPLE_ASC_ISSUER_ID="$_PRE_APPLE_ASC_ISSUER_ID"
[ -n "$_PRE_APPLE_NOTARY_PROFILE" ] && APPLE_NOTARY_PROFILE="$_PRE_APPLE_NOTARY_PROFILE"
[ -n "$_PRE_NEXBOT_MAC_BUNDLE_ID" ] && NEXBOT_MAC_BUNDLE_ID="$_PRE_NEXBOT_MAC_BUNDLE_ID"
[ -n "$_PRE_NEXBOT_IOS_BUNDLE_ID" ] && NEXBOT_IOS_BUNDLE_ID="$_PRE_NEXBOT_IOS_BUNDLE_ID"
[ -n "$_PRE_NEXBOT_APP_STORE_URL" ] && NEXBOT_APP_STORE_URL="$_PRE_NEXBOT_APP_STORE_URL"
[ -n "$_PRE_NEXBOT_DISTRIBUTION_CHANNEL" ] && NEXBOT_DISTRIBUTION_CHANNEL="$_PRE_NEXBOT_DISTRIBUTION_CHANNEL"
[ -n "$_PRE_APPLE_IOS_EXPORT_METHOD" ] && APPLE_IOS_EXPORT_METHOD="$_PRE_APPLE_IOS_EXPORT_METHOD"
[ -n "$_PRE_APPLE_IOS_UPLOAD" ] && APPLE_IOS_UPLOAD="$_PRE_APPLE_IOS_UPLOAD"
[ -n "$_PRE_APPLE_IOS_ARCHIVE_IDENTITY" ] && APPLE_IOS_ARCHIVE_IDENTITY="$_PRE_APPLE_IOS_ARCHIVE_IDENTITY"
[ -n "$_PRE_APPLE_IOS_PROVISIONING_PROFILE" ] && APPLE_IOS_PROVISIONING_PROFILE="$_PRE_APPLE_IOS_PROVISIONING_PROFILE"
[ -n "$_PRE_BUILD_NUMBER" ] && BUILD_NUMBER="$_PRE_BUILD_NUMBER"
[ -n "$_PRE_KEYCHAIN_PATH" ] && KEYCHAIN_PATH="$_PRE_KEYCHAIN_PATH"
[ -n "$_PRE_KEYCHAIN_PASSWORD" ] && KEYCHAIN_PASSWORD="$_PRE_KEYCHAIN_PASSWORD"

if [ "$FORCE_NO_UPLOAD" = true ]; then
  APPLE_IOS_UPLOAD=false
fi

VERSION=$(sed -n 's/^ *MARKETING_VERSION: "\(.*\)"$/\1/p' project.yml | head -1)
DEFAULT_BUILD=$(sed -n 's/^ *CURRENT_PROJECT_VERSION: "\(.*\)"$/\1/p' project.yml | head -1)
BUILD_NUMBER="${BUILD_NUMBER:-$DEFAULT_BUILD}"
MAC_BUNDLE_ID="${NEXBOT_MAC_BUNDLE_ID:-cn.nexorai.nexbot.mac}"
IOS_BUNDLE_ID="${NEXBOT_IOS_BUNDLE_ID:-cn.nexorai.nexbot.ios}"
IOS_EXPORT_METHOD="${APPLE_IOS_EXPORT_METHOD:-app-store-connect}"
IOS_UPLOAD="${APPLE_IOS_UPLOAD:-true}"
IOS_APP_STORE_URL="${NEXBOT_APP_STORE_URL:-}"
IOS_PROVISIONING_PROFILE="${APPLE_IOS_PROVISIONING_PROFILE:-}"
ACTIVITY_PROFILE="${_PRE_ACTIVITY_PROFILE:-${APPLE_IOS_ACTIVITY_PROVISIONING_PROFILE:-}}"
NOTIFICATION_PROFILE="${_PRE_NOTIFICATION_PROFILE:-${APPLE_IOS_NOTIFICATION_PROVISIONING_PROFILE:-}}"
NOTIFICATION_CONTENT_PROFILE="${_PRE_NOTIFICATION_CONTENT_PROFILE:-${APPLE_IOS_NOTIFICATION_CONTENT_PROVISIONING_PROFILE:-}}"
if [ "$DO_IOS" = true ] && [ -n "$IOS_PROVISIONING_PROFILE" ]; then
  # Every embedded extension is its own App ID and needs its own profile.
  [ -n "$ACTIVITY_PROFILE" ] || { echo "Manual signing requires APPLE_IOS_ACTIVITY_PROVISIONING_PROFILE for $IOS_BUNDLE_ID.activity" >&2; exit 1; }
  [ -n "$NOTIFICATION_PROFILE" ] || { echo "Manual signing requires APPLE_IOS_NOTIFICATION_PROVISIONING_PROFILE for $IOS_BUNDLE_ID.notification" >&2; exit 1; }
  [ -n "$NOTIFICATION_CONTENT_PROFILE" ] || { echo "Manual signing requires APPLE_IOS_NOTIFICATION_CONTENT_PROVISIONING_PROFILE for $IOS_BUNDLE_ID.notification-content" >&2; exit 1; }
fi
if [ -n "$IOS_PROVISIONING_PROFILE" ]; then
  IOS_ARCHIVE_IDENTITY="${APPLE_IOS_ARCHIVE_IDENTITY:-Apple Distribution}"
else
  IOS_ARCHIVE_IDENTITY="${APPLE_IOS_ARCHIVE_IDENTITY:-Apple Development}"
fi

if [ -n "${NEXBOT_DISTRIBUTION_CHANNEL:-}" ]; then
  IOS_CHANNEL="$NEXBOT_DISTRIBUTION_CHANNEL"
elif [ "$IOS_EXPORT_METHOD" = "app-store-connect" ]; then
  IOS_CHANNEL="appstore"
else
  IOS_CHANNEL="sideload"
fi

fail() { echo "ERROR: $*" >&2; exit 1; }
require_cmd() { command -v "$1" >/dev/null 2>&1 || fail "Missing required tool: $1"; }

[ "$(uname -s)" = "Darwin" ] || fail "This script must run on macOS."
# App Store Connect requires iOS 26+ SDK (Xcode 26+). When DEVELOPER_DIR is unset and the active
# Xcode is older, prefer /Applications/Xcode.app if it provides a newer compatible iOS SDK.
if [ -z "${DEVELOPER_DIR:-}" ] && [ "$DO_IOS" = true ] && [ -d /Applications/Xcode.app/Contents/Developer ]; then
  active_sdk=$(xcrun --sdk iphoneos --show-sdk-version 2>/dev/null || echo 0)
  active_major="${active_sdk%%.*}"
  if [ "${active_major:-0}" -lt 26 ]; then
    alt_sdk=$(DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer xcrun --sdk iphoneos --show-sdk-version 2>/dev/null || echo 0)
    alt_major="${alt_sdk%%.*}"
    if [ "${alt_major:-0}" -ge 26 ]; then
      export DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer
      echo "Note: active iOS SDK is ${active_sdk} (< 26); switching DEVELOPER_DIR to /Applications/Xcode.app/Contents/Developer (iOS SDK ${alt_sdk})."
    fi
  fi
fi
for tool in xcodebuild xcodegen codesign xcrun plutil python3 hdiutil shasum ditto spctl security; do
  require_cmd "$tool"
done
if [ "$DO_MAC" = true ] && [ "$CHECK_ONLY" != true ]; then
  require_cmd node
fi
[ -n "$VERSION" ] || fail "Could not read MARKETING_VERSION from project.yml"
[ -n "$BUILD_NUMBER" ] || fail "Could not read CURRENT_PROJECT_VERSION from project.yml"

# Optional keychain unlock for non-interactive SSH release sessions.
if [ -n "${KEYCHAIN_PASSWORD:-}" ]; then
  TARGET_KEYCHAIN="${KEYCHAIN_PATH:-$HOME/Library/Keychains/login.keychain-db}"
  EXISTING_KEYCHAINS=()
  while IFS= read -r line; do
    kc=$(printf '%s' "$line" | sed -e 's/^[[:space:]]*"//' -e 's/"[[:space:]]*$//')
    [ -n "$kc" ] && [ "$kc" != "$TARGET_KEYCHAIN" ] && EXISTING_KEYCHAINS+=("$kc")
  done < <(security list-keychains -d user)
  security list-keychains -d user -s "$TARGET_KEYCHAIN" "${EXISTING_KEYCHAINS[@]}"
  security unlock-keychain -p "$KEYCHAIN_PASSWORD" "$TARGET_KEYCHAIN"
fi

# Static asset & plist compliance checks (fast, catch App Store Connect rejections early).
plutil -lint NexBotiOS/PrivacyInfo.xcprivacy >/dev/null
plutil -lint NexBotMac/PrivacyInfo.xcprivacy >/dev/null
plutil -lint NexBotMac/NexBotMac.entitlements >/dev/null
plutil -lint Executor/node.entitlements >/dev/null
python3 - <<'PY'
import struct
with open("NexBotiOS/AppIcon.xcassets/AppIcon.appiconset/AppIcon.png", "rb") as f:
    header = f.read(26)
if header[:8] != b"\x89PNG\r\n\x1a\n":
    raise SystemExit("ERROR: iOS AppIcon.png is not a PNG file")
w, h = struct.unpack(">II", header[16:24])
color_type = header[25]
if (w, h) != (1024, 1024) or color_type in (4, 6):
    raise SystemExit(f"ERROR: iOS AppIcon.png must be 1024x1024 RGB without alpha (got {w}x{h}, colorType={color_type})")
PY

[ -n "${APPLE_TEAM_ID:-}" ] || fail "APPLE_TEAM_ID is required (10-character Apple Developer Team ID)."
[[ "$APPLE_TEAM_ID" =~ ^[A-Z0-9]{10}$ ]] || fail "APPLE_TEAM_ID looks invalid: $APPLE_TEAM_ID"

HAS_ASC_KEY=false
if [ -n "${APPLE_ASC_KEY_PATH:-}" ] || [ -n "${APPLE_ASC_KEY_ID:-}" ] || [ -n "${APPLE_ASC_ISSUER_ID:-}" ]; then
  [ -f "${APPLE_ASC_KEY_PATH:-}" ] || fail "APPLE_ASC_KEY_PATH file not found: ${APPLE_ASC_KEY_PATH:-<empty>}"
  [ -n "${APPLE_ASC_KEY_ID:-}" ] || fail "APPLE_ASC_KEY_ID is required when using an App Store Connect API key."
  [ -n "${APPLE_ASC_ISSUER_ID:-}" ] || fail "APPLE_ASC_ISSUER_ID is required when using an App Store Connect API key."
  HAS_ASC_KEY=true
fi

NOTARY_ARGS=()
if [ -n "${APPLE_NOTARY_PROFILE:-}" ]; then
  NOTARY_ARGS=(--keychain-profile "$APPLE_NOTARY_PROFILE")
elif [ "$HAS_ASC_KEY" = true ]; then
  NOTARY_ARGS=(--key "$APPLE_ASC_KEY_PATH" --key-id "$APPLE_ASC_KEY_ID" --issuer "$APPLE_ASC_ISSUER_ID")
fi

ASC_XCODE_ARGS=()
if [ "$HAS_ASC_KEY" = true ]; then
  ASC_XCODE_ARGS=(-allowProvisioningUpdates -authenticationKeyPath "$APPLE_ASC_KEY_PATH" -authenticationKeyID "$APPLE_ASC_KEY_ID" -authenticationKeyIssuerID "$APPLE_ASC_ISSUER_ID")
else
  ASC_XCODE_ARGS=(-allowProvisioningUpdates)
fi

IDENTITIES=$(security find-identity -v -p codesigning || true)
if [ "$DO_MAC" = true ]; then
  [ -n "${APPLE_MAC_SIGN_IDENTITY:-}" ] || fail "APPLE_MAC_SIGN_IDENTITY is required (Developer ID Application certificate name)."
  case "$APPLE_MAC_SIGN_IDENTITY" in
    "Developer ID Application:"*) ;;
    *) fail "APPLE_MAC_SIGN_IDENTITY must be a 'Developer ID Application: ...' certificate (got: $APPLE_MAC_SIGN_IDENTITY)" ;;
  esac
  printf '%s\n' "$IDENTITIES" | grep -Fq "$APPLE_MAC_SIGN_IDENTITY" || fail "Certificate not found in keychain: $APPLE_MAC_SIGN_IDENTITY"
  if [ "$SKIP_NOTARIZE" != true ] && [ ${#NOTARY_ARGS[@]} -eq 0 ]; then
    fail "Mac notarization requires APPLE_NOTARY_PROFILE or APPLE_ASC_KEY_PATH + APPLE_ASC_KEY_ID + APPLE_ASC_ISSUER_ID (or pass --skip-notarize)."
  fi
fi

if [ "$DO_IOS" = true ] && [ "$IOS_UPLOAD" = true ] && [ "$IOS_EXPORT_METHOD" = "app-store-connect" ] && [ "$HAS_ASC_KEY" != true ]; then
  echo "WARNING: APPLE_ASC_KEY_* is not set; xcodebuild will rely on an active Xcode Apple ID login for App Store Connect upload."
fi

echo "Preflight OK: version=$VERSION ($BUILD_NUMBER) team=$APPLE_TEAM_ID mac=$DO_MAC ($MAC_BUNDLE_ID) ios=$DO_IOS ($IOS_BUNDLE_ID, method=$IOS_EXPORT_METHOD, upload=$IOS_UPLOAD)"
if [ "$CHECK_ONLY" = true ]; then
  exit 0
fi

mkdir -p build/release build/signed
cleanup_generated() {
  rm -f Config/Mac.release.generated.xcconfig Config/iOS.release.generated.xcconfig
}
trap cleanup_generated EXIT
cleanup_generated

write_export_plist() {
  local out="$1"
  shift
  python3 - "$out" "$@" <<'PY'
import json, plistlib, sys
out = sys.argv[1]
data = {}
for item in sys.argv[2:]:
    k, t, v = item.split(":", 2)
    if t == "bool":
        data[k] = v.lower() == "true"
    elif t == "json":
        data[k] = json.loads(v)
    else:
        data[k] = v
with open(out, "wb") as f:
    plistlib.dump(data, f, fmt=plistlib.FMT_XML)
PY
}

notarize_item() {
  local path="$1"
  local log_json="build/signed/notary-$(basename "$path").json"
  if ! xcrun notarytool submit "$path" "${NOTARY_ARGS[@]}" --wait --output-format json >"$log_json"; then
    cat "$log_json" >&2 || true
    local sub_id
    sub_id=$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d.get("id",""))' "$log_json" 2>/dev/null || true)
    if [ -n "$sub_id" ]; then
      echo "Fetching notarization log for submission $sub_id..." >&2
      xcrun notarytool log "$sub_id" "${NOTARY_ARGS[@]}" >&2 || true
    fi
    fail "Notarization failed for $path"
  fi
  local status
  status=$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d.get("status",""))' "$log_json")
  if [ "$status" != "Accepted" ]; then
    cat "$log_json" >&2
    local sub_id
    sub_id=$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d.get("id",""))' "$log_json" 2>/dev/null || true)
    [ -n "$sub_id" ] && xcrun notarytool log "$sub_id" "${NOTARY_ARGS[@]}" >&2 || true
    fail "Notarization status for $path was '$status' (expected Accepted)"
  fi
}

verify_devid_binary() {
  local target="$1"
  local info
  info=$(codesign -dvv "$target" 2>&1)
  printf '%s\n' "$info" | grep -Fq "Authority=Developer ID Application:" || fail "Expected Developer ID signature on $target"
  printf '%s\n' "$info" | grep -Fq "flags=0x10000(runtime)" || fail "Expected hardened runtime on $target"
  printf '%s\n' "$info" | grep -Fq "Timestamp=" || fail "Expected secure timestamp on $target"
}

if [ "$DO_MAC" = true ]; then
  node ../../scripts/build-mac-executor.mjs
fi
xcodegen generate --spec project.yml

if [ "$DO_MAC" = true ]; then
  MAC_ARCH=$(uname -m)
  echo "==> Archiving NexBotMac ($MAC_BUNDLE_ID, $VERSION / $BUILD_NUMBER, arch=$MAC_ARCH)"
  rm -rf build/signed/NexBotMac.xcarchive build/signed/mac-export build/signed/dmg
  # Scope signing overrides to NexBotMac via its xcconfig so SwiftPM resource bundle targets are unaffected.
  # Archive directly with Developer ID so Executor/bundle-executor.sh signs every nested Mach-O
  # binary (node, herdr-core, tokendance-collector, cua-driver, canvas) with Developer ID + runtime + timestamp.
  cat > Config/Mac.release.generated.xcconfig <<EOF
CODE_SIGN_STYLE = Manual
DEVELOPMENT_TEAM = $APPLE_TEAM_ID
CODE_SIGN_IDENTITY = $APPLE_MAC_SIGN_IDENTITY
OTHER_CODE_SIGN_FLAGS = --timestamp
CODE_SIGN_INJECT_BASE_ENTITLEMENTS = NO
NEXBOT_MAC_BUNDLE_ID = $MAC_BUNDLE_ID
ARCHS = $MAC_ARCH
ONLY_ACTIVE_ARCH = YES
EOF
  xcodebuild archive \
    -project NexBot.xcodeproj \
    -scheme NexBotMac \
    -configuration Release \
    -destination 'generic/platform=macOS' \
    -archivePath build/signed/NexBotMac.xcarchive \
    CURRENT_PROJECT_VERSION="$BUILD_NUMBER"

  write_export_plist build/signed/ExportOptions-mac.plist \
    "method:str:developer-id" \
    "signingStyle:str:manual" \
    "signingCertificate:str:$APPLE_MAC_SIGN_IDENTITY" \
    "teamID:str:$APPLE_TEAM_ID"

  xcodebuild -exportArchive \
    -archivePath build/signed/NexBotMac.xcarchive \
    -exportPath build/signed/mac-export \
    -exportOptionsPlist build/signed/ExportOptions-mac.plist

  MAC_APP="build/signed/mac-export/NexBot.app"
  [ -x "$MAC_APP/Contents/Resources/Executor/node" ] || fail "Bundled node executor missing from $MAC_APP"
  # xcodebuild -exportArchive re-signs nested Mach-O binaries inside Resources/Executor,
  # which invalidates the archive-time runtime-manifest.json. Regenerate the manifest from
  # the final signed executor binaries and re-seal ONLY the outer .app bundle (never --deep,
  # so nested Mach-O binaries and their manifest hashes stay untouched).
  python3 Executor/runtime-manifest.py generate "$MAC_APP/Contents/Resources/Executor" "$VERSION" "$MAC_ARCH"
  codesign --force --sign "$APPLE_MAC_SIGN_IDENTITY" --options runtime --timestamp --entitlements NexBotMac/NexBotMac.entitlements "$MAC_APP"
  codesign --verify --deep --strict --verbose=2 "$MAC_APP"
  python3 Executor/runtime-manifest.py verify "$MAC_APP/Contents/Resources/Executor"
  verify_devid_binary "$MAC_APP"
  verify_devid_binary "$MAC_APP/Contents/Resources/Executor/node"
  verify_devid_binary "$MAC_APP/Contents/Resources/Executor/client-executor/mac-helper/mac-activity.node"
  verify_devid_binary "$MAC_APP/Contents/Resources/Executor/client-executor/mac-helper/nexbot-mac-helper"
  if codesign -d --entitlements :- "$MAC_APP" 2>/dev/null | grep -Fq "get-task-allow"; then
    fail "$MAC_APP still contains get-task-allow entitlement"
  fi

  if [ "$SKIP_NOTARIZE" != true ]; then
    echo "==> Notarizing NexBot.app"
    rm -f build/signed/NexBot-notarize.zip
    ditto -c -k --keepParent "$MAC_APP" build/signed/NexBot-notarize.zip
    notarize_item build/signed/NexBot-notarize.zip
    xcrun stapler staple "$MAC_APP"
    xcrun stapler validate "$MAC_APP"
  fi

  echo "==> Packaging and signing macOS DMG"
  DMG="build/release/NexBot-$VERSION-mac-arm64.dmg"
  mkdir -p build/signed/dmg
  ditto "$MAC_APP" build/signed/dmg/NexBot.app
  ln -s /Applications build/signed/dmg/Applications
  hdiutil create -volname NexBot -srcfolder build/signed/dmg -ov -format UDZO "$DMG"
  codesign --force --sign "$APPLE_MAC_SIGN_IDENTITY" --timestamp "$DMG"

  if [ "$SKIP_NOTARIZE" != true ]; then
    echo "==> Notarizing DMG"
    notarize_item "$DMG"
    xcrun stapler staple "$DMG"
    xcrun stapler validate "$DMG"
    spctl -a -t open --context context:primary-signature -vv "$DMG"
    spctl -a -vvv -t exec "$MAC_APP"
  fi

  (cd build/release && shasum -a 256 "NexBot-$VERSION-mac-arm64.dmg" > SHA256SUMS-mac.txt)
  echo "Mac signed release ready: $DMG"
fi

if [ "$DO_IOS" = true ]; then
  echo "==> Archiving NexBotiOS ($IOS_BUNDLE_ID, $VERSION / $BUILD_NUMBER, channel=$IOS_CHANNEL)"
  rm -rf build/signed/NexBotiOS.xcarchive build/signed/ios-export
  # Scope signing overrides to NexBotiOS via its xcconfig so SwiftPM resource bundle targets stay clean.
  if [ -n "$IOS_PROVISIONING_PROFILE" ]; then
    cat > Config/iOS.release.generated.xcconfig <<EOF
CODE_SIGN_STYLE = Manual
DEVELOPMENT_TEAM = $APPLE_TEAM_ID
CODE_SIGN_IDENTITY = $IOS_ARCHIVE_IDENTITY
PROVISIONING_PROFILE_SPECIFIER = $IOS_PROVISIONING_PROFILE
NEXBOT_ACTIVITY_PROFILE = $ACTIVITY_PROFILE
NEXBOT_NOTIFICATION_PROFILE = $NOTIFICATION_PROFILE
NEXBOT_NOTIFICATION_CONTENT_PROFILE = $NOTIFICATION_CONTENT_PROFILE
NEXBOT_IOS_BUNDLE_ID = $IOS_BUNDLE_ID
NEXBOT_DISTRIBUTION_CHANNEL = $IOS_CHANNEL
NEXBOT_APP_STORE_URL = $IOS_APP_STORE_URL
EOF
    xcodebuild archive \
      -project NexBot.xcodeproj \
      -scheme NexBotiOS \
      -configuration Release \
      -sdk iphoneos \
      -destination 'generic/platform=iOS' \
      -archivePath build/signed/NexBotiOS.xcarchive \
      CURRENT_PROJECT_VERSION="$BUILD_NUMBER"
  else
    cat > Config/iOS.release.generated.xcconfig <<EOF
CODE_SIGN_STYLE = Automatic
DEVELOPMENT_TEAM = $APPLE_TEAM_ID
CODE_SIGN_IDENTITY = $IOS_ARCHIVE_IDENTITY
NEXBOT_IOS_BUNDLE_ID = $IOS_BUNDLE_ID
NEXBOT_DISTRIBUTION_CHANNEL = $IOS_CHANNEL
NEXBOT_APP_STORE_URL = $IOS_APP_STORE_URL
EOF
    xcodebuild archive \
      -project NexBot.xcodeproj \
      -scheme NexBotiOS \
      -configuration Release \
      -sdk iphoneos \
      -destination 'generic/platform=iOS' \
      -archivePath build/signed/NexBotiOS.xcarchive \
      CURRENT_PROJECT_VERSION="$BUILD_NUMBER" \
      "${ASC_XCODE_ARGS[@]}"
  fi

  IOS_DEST="export"
  if [ "$IOS_EXPORT_METHOD" = "app-store-connect" ] && [ "$IOS_UPLOAD" = true ]; then
    IOS_DEST="upload"
  fi

  if [ -n "$IOS_PROVISIONING_PROFILE" ]; then
    PROFILES_JSON=$(python3 -c 'import json,sys; i,a,b,c,d=sys.argv[1:]; print(json.dumps({i: a, i+".activity": b, i+".notification": c, i+".notification-content": d}))' "$IOS_BUNDLE_ID" "$IOS_PROVISIONING_PROFILE" "$ACTIVITY_PROFILE" "$NOTIFICATION_PROFILE" "$NOTIFICATION_CONTENT_PROFILE")
    write_export_plist build/signed/ExportOptions-ios.plist \
      "method:str:$IOS_EXPORT_METHOD" \
      "destination:str:$IOS_DEST" \
      "signingStyle:str:manual" \
      "signingCertificate:str:Apple Distribution" \
      "teamID:str:$APPLE_TEAM_ID" \
      "provisioningProfiles:json:$PROFILES_JSON" \
      "uploadSymbols:bool:true" \
      "manageAppVersionAndBuildNumber:bool:false"
  else
    write_export_plist build/signed/ExportOptions-ios.plist \
      "method:str:$IOS_EXPORT_METHOD" \
      "destination:str:$IOS_DEST" \
      "signingStyle:str:automatic" \
      "teamID:str:$APPLE_TEAM_ID" \
      "uploadSymbols:bool:true" \
      "manageAppVersionAndBuildNumber:bool:false"
  fi

  echo "==> Exporting iOS archive (method=$IOS_EXPORT_METHOD, destination=$IOS_DEST)"
  xcodebuild -exportArchive \
    -archivePath build/signed/NexBotiOS.xcarchive \
    -exportPath build/signed/ios-export \
    -exportOptionsPlist build/signed/ExportOptions-ios.plist \
    "${ASC_XCODE_ARGS[@]}"

  if [ "$IOS_DEST" = "export" ]; then
    EXPORTED_IPA=$(find build/signed/ios-export -maxdepth 2 -name '*.ipa' | head -1)
    [ -n "$EXPORTED_IPA" ] || fail "No exported .ipa found in build/signed/ios-export"
    OUT_IPA="build/release/NexBot-$VERSION-ios-signed.ipa"
    cp "$EXPORTED_IPA" "$OUT_IPA"
    (cd build/release && shasum -a 256 "NexBot-$VERSION-ios-signed.ipa" > SHA256SUMS-ios-signed.txt)
    echo "iOS signed IPA ready: $OUT_IPA"
  else
    echo "iOS build $VERSION ($BUILD_NUMBER) uploaded to App Store Connect (TestFlight / App Store)."
  fi
fi
