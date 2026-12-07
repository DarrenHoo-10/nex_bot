# NexBot native clients (macOS + iOS)

SwiftUI clients for Core's client protocol v1. Design: `docs/plans/2026-10-17-native-mac-ios-clients.md`.

```
Packages/NexClientKit/   SwiftPM library: protocol DTOs, CoreClient, SSE, login, sync stores
Packages/NexMarkdown/    GFM parsing and static HTML filtering shared by Mac/iOS
NexBotMac/  NexBotiOS/   app targets (SwiftUI)
project.yml              XcodeGen spec; NexBot.xcodeproj is generated and gitignored
```

Requirements: Xcode 16.4+, `brew install xcodegen`. Deployment targets are macOS 14 and iOS 17.

## Build and test

```sh
node scripts/build-mac-executor.mjs                             # stages apps/apple/build/Executor (bundled device executor), see below
swift test --package-path apps/apple/Packages/NexClientKit     # unit tests (URLProtocol stubs)
swift test --package-path apps/apple/Packages/NexMarkdown      # isolated GFM parser regressions
apps/apple/scripts/generate.sh                                  # writes apps/apple/NexBot.xcodeproj
xcodebuild -project apps/apple/NexBot.xcodeproj -scheme NexBotMac -destination 'platform=macOS' \
  -derivedDataPath /tmp/nexbot-dd build CODE_SIGNING_ALLOWED=NO
xcodebuild -project apps/apple/NexBot.xcodeproj -scheme NexBotiOS \
  -destination 'platform=iOS Simulator,name=iPhone 16 Pro' -derivedDataPath /tmp/nexbot-dd-ios build
```

Keep signing on for iOS (the project's ad-hoc identity works in the Simulator): an unsigned iOS build has no
Keychain entitlement and login fails with `钥匙串错误 (-34018)`. Install the runtime with `xcodebuild -downloadPlatform iOS`.

If Xcode reports "iOS 18.5 is not installed" (no iOS platform/simulator runtime on the machine), run
`apps/apple/scripts/check-ios.sh` instead. It builds the package and type-checks the iOS sources against the simulator SDK.

The built Mac app is `/tmp/nexbot-dd/Build/Products/Debug/NexBot.app`. The Mac app is not sandboxed.

### Mac & iOS signing, notarization and TestFlight/App Store

`Config/Mac.xcconfig` and `Config/iOS.xcconfig` sign ad-hoc by default so local builds and simulator tests work without an Apple Developer team. On macOS, ad-hoc signing makes every rebuild look like a new app and prompts for the login keychain password before reading saved credentials. For a stable local dev identity, copy `Config/Signing.local.xcconfig.example` to `Config/Signing.local.xcconfig` (git-ignored) and set `DEVELOPMENT_TEAM`.

For formal distribution with a paid Apple Developer account:

1. Copy `Config/Release.local.env.example` to `Config/Release.local.env` (git-ignored) on the Mac build host and fill in `APPLE_TEAM_ID`, your `Developer ID Application` identity, and your App Store Connect API Key (`APPLE_ASC_KEY_PATH` / `APPLE_ASC_KEY_ID` / `APPLE_ASC_ISSUER_ID`).
2. Verify tools, opaque RGB iOS `AppIcon.png`, privacy manifests (`PrivacyInfo.xcprivacy`), certificates and credentials:
   ```sh
   apps/apple/scripts/release-signed.sh --check-only
   ```
3. Build, sign and notarize the Mac DMG (`Developer ID Application` + `notarytool` + `stapler` + `spctl`), and/or archive and upload iOS to TestFlight / App Store Connect:
   ```sh
   apps/apple/scripts/release-signed.sh --mac-only
   apps/apple/scripts/release-signed.sh --ios-only
   ```
   TestFlight / App Store builds set `NEXBOT_DISTRIBUTION_CHANNEL=appstore`, which disables in-app external `.ipa` update prompts (`AboutSettingsView.swift`, `ConnectedView.swift`). Pass `BUILD_NUMBER=<n>` to increment `CURRENT_PROJECT_VERSION` when uploading another TestFlight build for the same version.

## Device executor (macOS)

The Mac app bundles the same device runtime as the Electron client, so a signed-in Mac becomes a Core device that can
read files and run commands (macOS has no window control yet). `LocalDeviceController` (`NexBotMac/LocalDevice.swift`)
spawns `Contents/Resources/Executor/node executor-host.mjs <dataDir>` and talks newline-delimited JSON over stdin/stdout
(protocol in the header of `Executor/executor-host.mjs`). The host reuses `electron/nex-client-device.mjs` and
`dist-personal/client-executor` unchanged.

Run `node scripts/build-mac-executor.mjs` before building (needs `pnpm install` and network the first time). It builds the
client executor (`scripts/build-client-executor.mjs`; `--reuse-executor` skips that), downloads the official Node
binary matching the Node that runs the script, verifies it against `SHASUMS256.txt`, caches it in `apps/apple/build/cache`
and stages `apps/apple/build/Executor` (about 160 MB; git-ignored). Xcode's "Bundle device executor" phase
(`Executor/bundle-executor.sh`) copies it into the app and signs `node` (hardened runtime plus the JIT entitlements in
`Executor/node.entitlements`) and every `.node` library with the target's signing identity. Without the staged directory the
app still builds and reports the executor as unavailable. Test the host protocol with
`node --test apps/apple/Executor/executor-host.node-test.mjs`.

Data lives in `~/Library/Application Support/NexBot/<profile or default>/devices` (0700). Its 32-byte encryption key is a
Keychain item (service `com.nexbot.client`, account `executor-key:<profile>`); remove both when deleting a fixture profile.
The host is stopped without revoking when the app quits (or dies: stdin EOF), and revoked on logout.
The home directory is the read boundary and default working directory of commands; it is not a sandbox.

## Launch options

| Flag | Environment | Effect |
| --- | --- | --- |
| `--profile=NAME` | `NEXBOT_PROFILE` | Keychain account for the login record (default `default`). Use a throwaway name for fixtures. |
| `--origin=URL` | `NEXBOT_CORE_ORIGIN` | Pre-fills the origin and re-points a saved login. Resume then verifies the Core ID before sending the token. |

The origin must be a root URL: `https://…`, or `http://` only for localhost, `[::1]`, 127/8, 10/8, 172.16/12, 192.168/16.
The default is `https://bot.nexorai.com.cn`. The login record lives in the Keychain (service `com.nexbot.client`).
Remove a fixture record with `security delete-generic-password -s com.nexbot.client -a <profile>`.

```sh
open /tmp/nexbot-dd/Build/Products/Debug/NexBot.app --args --profile=fixture-1 --origin=http://127.0.0.1:PORT
```

## Fixture

Chart messages use the same renderer as web/Android, bundled in NexMarkdown.
After changing `shared/chat-charts*.ts`, run `node scripts/build-chat-charts.mjs`
from the repository root and commit the regenerated package resource with the
source. `node scripts/build-chat-charts.mjs --check` verifies parity. See
`docs/verification/apple-chart-release.md` for native build and acceptance records.

`scripts/fixture-native-client.mjs` (repo root) starts an isolated Core with a fake identity and model, and prints the
origin, account and password. Point the app at it with the flags above. Never use the live account or Core for verification.

## Model picker and memory (Mac)

`NexBotMac/ModelPicker.swift` is the shared searchable picker (default model, per-assistant chat model from the composer's ＋ menu, memory model). Settings › 模型 includes 显示的模型; Settings › 长期记忆 is the unified account-wide memory page. On Mac and iOS the sidebar field searches message text across assistants (`ConversationSearch`; Mac `ConversationSearchResults.swift`, iOS `ConversationSearchRows.swift`) ; a hit opens the window around it (`WorkspaceStore.openSearchResult`, `ConversationStore.focusedMessageID`), with 返回最新消息 to leave; DEBUG `search <text>`, `searchopen <text>|<n>`, `latest`. DEBUG commands on `$NEXBOT_DEBUG_COMMAND_FILE` (`modelmenu`, `setmodel <id|->`) and `.b` (`mp ...`, `mv ...`, `mm ...`, `md open|scroll`) drive them for screenshots.

## Glass workspace (Mac and iOS)

Both apps follow the web "glass" layout (`src/personal/glass.css`): a layered sky behind translucent panels (`Shared/WorkspaceSurface.swift`, `Shared/Glass.swift`; Reduce Transparency swaps the material for opaque fills), card bubbles, the user bubble in the Agent colour, long replies as a document card, and the tool capsule. The rules that must match the web live in NexClientKit and are tested there: `ReplyLayout` (document card, from `long-reply.ts`), `MessageGrouping` and `ToolActivity` (`Support/ChatPresentation.swift`). The Mac sidebar collapses to an avatar dock; `UIState.railOpen` persists under `nexbot.rail` ("0" = collapsed). DEBUG on `$NEXBOT_DEBUG_COMMAND_FILE` (Mac): `rail [open|close]`, `window <w> <h>`, `snapshot <path>` (the window as PNG, no screen-recording permission needed).
