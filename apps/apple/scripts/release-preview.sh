#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p build/release
VERSION=$(sed -n 's/^ *MARKETING_VERSION: "\(.*\)"$/\1/p' project.yml | head -1)
test -n "$VERSION"
# Stage the device executor from this checkout; Xcode only copies apps/apple/build/Executor as it is.
if [ "${RENDER_ONLY:-false}" != true ]; then node ../../scripts/build-mac-executor.mjs; fi
# MiSans VF and Inter (git-ignored, downloaded and checksum-verified); a release always bundles them.
(cd ../.. && node scripts/fetch-apple-fonts.mjs)
test -f Shared/Fonts/MiSansVF.ttf && test -f Shared/Fonts/InterVariable.ttf
NEED_RENDER=false
if [ "${RENDER_ONLY:-false}" = true ] || [ "${RENDER_TESTS:-false}" = true ]; then NEED_RENDER=true; fi
NEED_SIM=false
if [ "$NEED_RENDER" = true ] || [ "${BUILD_IOS_SIMULATOR:-false}" = true ]; then NEED_SIM=true; fi
DERIVED_DATA_PATH="${DERIVED_DATA_PATH:-build/native}"
if [ "${PARALLEL_XCODEBUILD:-false}" = true ]; then
  MAC_DD="$DERIVED_DATA_PATH/mac"
  IOS_DD="$DERIVED_DATA_PATH/ios"
else
  MAC_DD="$DERIVED_DATA_PATH"
  IOS_DD="$DERIVED_DATA_PATH"
fi
xcodegen generate
if [ "$NEED_RENDER" = true ]; then
  xcodegen generate --spec Testing/project.yml --project Testing
fi
if [ "$NEED_SIM" = true ]; then
  SIM_ID=${SIM_ID:-$(xcrun simctl list devices available -j | python3 -c 'import json,sys; d=json.load(sys.stdin); print(next(x["udid"] for k,v in d["devices"].items() if "iOS" in k for x in v if "iPhone" in x["name"]))')}
fi
failures=0
check() { if "$@"; then return 0; else failures=$((failures + 1)); fi; }
MAC_ARCHS="${MAC_ARCHS:-arm64}"
if [ "${RENDER_ONLY:-false}" != true ]; then
  if [ "${PARALLEL_XCODEBUILD:-false}" = true ]; then
    xcodebuild -project NexBot.xcodeproj -scheme NexBotMac -configuration Release -derivedDataPath "$MAC_DD" -destination 'platform=macOS' ARCHS="$MAC_ARCHS" build CODE_SIGN_IDENTITY=- > build/release/mac-build.log 2>&1 &
    mac_pid=$!
    xcodebuild -project NexBot.xcodeproj -scheme NexBotiOS -configuration Release -derivedDataPath "$IOS_DD" -sdk iphoneos -destination 'generic/platform=iOS' build CODE_SIGNING_ALLOWED=NO > build/release/ios-build.log 2>&1 &
    ios_pid=$!
    if ! wait "$mac_pid"; then cat build/release/mac-build.log; failures=$((failures + 1)); fi
    if ! wait "$ios_pid"; then cat build/release/ios-build.log; failures=$((failures + 1)); fi
  else
    check xcodebuild -project NexBot.xcodeproj -scheme NexBotMac -configuration Release -derivedDataPath "$MAC_DD" -destination 'platform=macOS' ARCHS="$MAC_ARCHS" build CODE_SIGN_IDENTITY=-
    check xcodebuild -project NexBot.xcodeproj -scheme NexBotiOS -configuration Release -derivedDataPath "$IOS_DD" -sdk iphoneos -destination 'generic/platform=iOS' build CODE_SIGNING_ALLOWED=NO
  fi
  if [ "$NEED_SIM" = true ]; then
    check xcodebuild -project NexBot.xcodeproj -scheme NexBotiOS -configuration Debug -derivedDataPath "$IOS_DD" -destination "platform=iOS Simulator,id=$SIM_ID" build CODE_SIGN_IDENTITY=-
  fi
fi
# Releases build and package only (AGENTS.md: static checks before deploying); the
# render tests run when asked for, or in RENDER_ONLY mode, which exists for them.
if [ "${RENDER_ONLY:-false}" = true ] || [ "${RENDER_TESTS:-false}" = true ]; then
  check xcodebuild -project Testing/NexRenderFixture.xcodeproj -scheme RenderMac -derivedDataPath build/render -destination 'platform=macOS' -parallel-testing-enabled NO -resultBundlePath build/mac-render.xcresult test CODE_SIGN_IDENTITY=-
  xcrun simctl boot "$SIM_ID" || true
  check xcrun simctl bootstatus "$SIM_ID" -b
  check xcodebuild -project Testing/NexRenderFixture.xcodeproj -scheme RenderiOS -derivedDataPath build/render -destination "platform=iOS Simulator,id=$SIM_ID" -parallel-testing-enabled NO -resultBundlePath build/ios-render.xcresult test CODE_SIGN_IDENTITY=-
  for platform in mac ios; do
    if [ -d "build/$platform-render.xcresult" ]; then
      mkdir -p "build/release/$platform-screenshots"
      check xcrun xcresulttool export attachments --path "build/$platform-render.xcresult" --output-path "build/release/$platform-screenshots"
      check xcrun xcresulttool get test-results summary --path "build/$platform-render.xcresult" > "build/release/$platform-tests.json"
    fi
  done
fi
test "$failures" -eq 0
if [ "${RENDER_ONLY:-false}" = true ]; then exit 0; fi
MAC_APP="$MAC_DD/Build/Products/Release/NexBot.app"
test -x "$MAC_APP/Contents/Resources/Executor/node"
codesign --verify --deep --strict "$MAC_APP"
python3 Executor/runtime-manifest.py verify "$MAC_APP/Contents/Resources/Executor"
# Start from empty staging folders, so files from an earlier run never end up in these packages.
rm -rf build/dmg build/ipa
mkdir -p build/dmg build/ipa/Payload
ditto "$MAC_APP" build/dmg/NexBot.app
ln -s /Applications build/dmg/Applications
hdiutil create -volname NexBot -srcfolder build/dmg -ov -format UDZO build/release/NexBot-$VERSION-mac-arm64.dmg
ditto "$IOS_DD/Build/Products/Release-iphoneos/NexBot.app" build/ipa/Payload/NexBot.app
(cd build/ipa && zip -qry ../release/NexBot-$VERSION-ios-unsigned.ipa Payload)
(cd build/release && shasum -a 256 *.dmg > SHA256SUMS-mac.txt && shasum -a 256 *.ipa > SHA256SUMS-ios.txt)
