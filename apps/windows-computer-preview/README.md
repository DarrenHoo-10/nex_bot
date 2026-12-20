# Windows Computer Preview Helper

Standalone x64 C++/WinRT helper (`nex-computer-preview.exe`) that captures live, read-only preview frames of a single target window on Windows using Windows Graphics Capture (WGC), D3D11, and WIC JPEG encoding.

## Requirements

- Windows 10 version 1903 (build 18362) or later, x64 (Windows 10/11)
- MSVC v143+ toolset (`cl.exe`, `mt.exe`) and a Windows 10/11 SDK with C++/WinRT headers (`<winrt/...>`)
- Compiler flags: `/std:c++20 /EHsc /O2 /W4 /DUNICODE /D_UNICODE /utf-8 /MD`
- Linked libraries: `d3d11.lib dxgi.lib dwmapi.lib wtsapi32.lib windowscodecs.lib ole32.lib bcrypt.lib crypt32.lib user32.lib advapi32.lib windowsapp.lib`
- Embedded manifest: `app.manifest` (`asInvoker`, Windows 10/11 compatibility, `PerMonitorV2` DPI awareness)

## Build & Signing

```bash
node scripts/build-windows-computer-preview.mjs
```

This compiles `dist-native/computer-preview/win32-x64/nex-computer-preview.exe` and writes its SHA-256 digest to `dist-native/computer-preview/win32-x64/nex-computer-preview.sha256`.

### Runtime SHA-256 verification

Before spawning the helper, the Node preview driver verifies that the binary path is an absolute, regular file without symlinks or reparse points (`realpathSync` matches the resolved path) and checks its SHA-256 digest in constant time against the trusted expected digest resolved from:

1. An explicit `expectedSha256` option
2. The SHA-256 digest embedded into `client-node.js` by `scripts/build-client-executor.mjs`
3. `preview-helper-manifest.json` in the client executor root (outside `computer-native/`)

Missing or mismatched digests fail closed as `unsupported` without spawning the helper.

If Authenticode or release code-signing modifies `nex-computer-preview.exe` after compilation, update `dist-native/computer-preview/win32-x64/nex-computer-preview.sha256` with the signed binary's digest and re-run:

```bash
node scripts/build-client-executor.mjs --reuse-preview-helper
```

so both `preview-helper-manifest.json` and the digest embedded in `client-node.js` stay in sync with the signed executable.

## Security Guarantees

- **Single-window WGC only**: Uses `IGraphicsCaptureItemInterop::CreateForWindow` with a warm `Direct3D11CaptureFramePool::CreateFreeThreaded` session. Never captures full desktops or monitors, and never invokes legacy window-copy APIs or alters window focus/visibility.
- **No persistence or logging of media/titles**: Frames stay strictly in memory, never touch disk, and neither JPEG bytes nor window titles are read for logging or written to `stderr`. Pixel, staging texture, JPEG, hash, base64, and image-bearing response buffers are wiped with `SecureZeroMemory` before release.
- **Fail-closed session lock checks**: Before and after acquiring every frame—and again immediately after encoding before writing to `stdout`—verifies `WTSConnectState == WTSActive`, `WTSSessionInfoEx` `Level == 1` with `SessionFlags == WTS_SESSIONSTATE_UNLOCK`, and that the active input desktop (`OpenInputDesktop`) is `Default`. Any failure resets the capture session, wipes any encoded payload, and returns `screen_locked`.
- **Pre- and post-capture target verification & `generation` binding**: Validates that `hwnd` is a visible, non-minimized, non-cloaked top-level window with non-empty bounds belonging to `pid` in the same session, fails closed on `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` `ERROR_ACCESS_DENIED` (elevated/protected/PPL processes), rejects self/ancestor PIDs (up to 64 hops) and excluded application/system/shell processes and window classes, and enforces `GetWindowDisplayAffinity` (see below). `generation` is strictly monotonic: the first validated capture for a `generation` binds it to `(hwnd, pid, sessionId, creationTime)`. Any regression below the highest seen `generation`, identity mismatch against the bound target, `GraphicsCaptureItem.Closed` event, or `window_not_found`/`window_owner_pid_mismatch` validation failure on a bound generation permanently invalidates that generation (returning `window_gone` without silently restarting WGC). For calls without `generation`, a closed session or identity mismatch against the active session is also never silently restarted and returns `window_gone`.
- **`GetWindowDisplayAffinity` compatibility**: Rejects any window returning `affinity != WDA_NONE` or `ERROR_ACCESS_DENIED` as `permission_denied`, and `ERROR_INVALID_WINDOW_HANDLE` as `window_not_found`. Because `GetWindowDisplayAffinity` is only guaranteed by Windows for layered windows while DWM composition is enabled, ordinary non-layered Win32 windows (`(GWL_EXSTYLE & WS_EX_LAYERED) == 0`, with DWM composition enabled and `IsWindow(hwnd)` true) returning `FALSE` with `ERROR_INVALID_PARAMETER`, `ERROR_NOT_SUPPORTED`, or `ERROR_SUCCESS` are permitted to proceed into WGC `CreateForWindow`; WGC still enforces OS display-affinity protection and the helper never falls back to desktop capture. All other `GetWindowDisplayAffinity` failures fail closed as `capture_failed`.
- **Pre-write cancellation & state serialization**: After JPEG/base64 encoding finishes, the worker re-checks session lock, full target validation, bound identity, and WGC item closure, then acquires the state mutex before `stdout` (strict lock order: state mutex -> stdout writer mutex) to re-check `cancel`, `release`, `shutdown`, WGC item closure, window existence/PID, visibility, and DWM cloaking atomically with writing the response and clearing the active capture ID. If `cancel` returns `cancelled: true` or `release`/`shutdown` is requested first, image bytes are wiped and never written (`user_aborted` is returned instead).
- **Bounded work, payloads & session lifetime**: At most one `frame/capture` runs at a time on a dedicated worker thread so `cancel`, `release`, and `shutdown` interrupt waits immediately. Held WGC sessions (session, frame pool, capture item, staging texture, and deduplication state) are closed explicitly via `release` or automatically after `35000` ms (35 s) with no `frame/capture` activity, while retaining `generation` binding and invalidation state. Incoming stdin lines are capped at 1 MiB (exceeding the cap or reaching EOF exits cleanly after releasing resources). Encoded JPEGs are bounded to `1..1_500_000` bytes and capped at `320..1600` px longest edge.

## Stdio NDJSON Protocol

Messages are UTF-8 newline-delimited JSON objects over binary `stdin`/`stdout` (`stdout` is unbuffered and serialized; `stderr` is unused).

### `ping`

Request:
```json
{"id":1,"method":"ping","params":{}}
```

Response (when WGC, D3D11, and WIC initialize cleanly; otherwise `capabilities` is `["release","cancel","shutdown"]`):
```json
{"id":1,"result":{"protocol_version":1,"version":"0.1.0","pid":1234,"platform":"windows","backend":"wgc","capabilities":["frame/capture","release","cancel","shutdown"]}}
```

### `frame/capture`

Request:
```json
{"id":2,"method":"frame/capture","params":{"pid":4321,"window_id":65812,"max_dimension":960,"quality":0.55,"previous_hash":"0123456789abcdef01234567","generation":1}}
```

- `pid` (required): positive 32-bit safe integer (`1..0xFFFFFFFF`)
- `window_id` (required): positive safe integer (`1..2^53-1`) representing `HWND`
- `max_dimension` (optional): safe integer, default `960`, clamped to `[320, 1600]`
- `quality` (optional): finite number, default `0.55`, clamped to `[0.3, 0.9]`
- `previous_hash` (optional): string, max 128 bytes
- `generation` (optional): non-negative safe integer (`0..2^53-1`), strictly monotonic; advancing it resets the warm session, clears deduplication state, and binds the new generation to the first validated `(hwnd, pid, sessionId, creationTime)`. Values below the highest seen generation or belonging to an invalidated generation return `window_gone`.

Response (when changed; `mime_type` and `jpeg` are omitted when `unchanged` is `true`):
```json
{"id":2,"result":{"hash":"0123456789abcdef01234567","unchanged":false,"width":960,"height":540,"frame":{"x":100,"y":100,"width":1920,"height":1080},"captured_at":1700000000000,"mime_type":"image/jpeg","jpeg":"<base64>"}}
```

`hash` is the lowercase hex encoding of the first 12 bytes (24 hex characters) of the JPEG's SHA-256 digest.

### `release`

Request (`params` may be omitted or `{}`):
```json
{"id":3,"method":"release","params":{}}
```

Cancels any in-flight `frame/capture` (emitting `user_aborted` for it), waits for the worker thread to close the held `GraphicsCaptureSession` and `Direct3D11CaptureFramePool`, release the `GraphicsCaptureItem`, wipe and release the staging texture, and clear deduplication state, then replies while keeping the helper process alive for future `frame/capture` calls. `generation` identity binding and invalidation state are preserved (and if the held `GraphicsCaptureItem` already emitted `Closed`, its generation is marked invalidated before reset).

The same session cleanup runs automatically after `35000` ms (35 s) of idle time with no new `frame/capture`.

Response:
```json
{"id":3,"result":{"released":true}}
```

### `cancel`

Request:
```json
{"id":3,"method":"cancel","params":{"id":2}}
```

Response:
```json
{"id":3,"result":{"cancelled":true}}
```

### `shutdown`

Request:
```json
{"id":4,"method":"shutdown"}
```

Cancels any in-flight capture, joins the worker thread, releases WGC/D3D11/WIC resources, emits the response, and exits `0`:
```json
{"id":4,"result":{"ok":true}}
```

### Errors

```json
{"id":2,"error":{"code":"window_not_visible","message":"window is minimized"}}
```

Error codes: `parse_error`, `invalid_request`, `method_not_found`, `too_many_requests`, `screen_locked`, `window_not_found`, `window_gone`, `window_owner_pid_mismatch`, `self_target`, `permission_denied`, `window_not_visible`, `user_aborted`, `timeout`, `capture_failed`, `internal_error`.
