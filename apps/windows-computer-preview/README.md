# Windows Computer Preview Helper

Standalone x64 C++/WinRT helper (`nex-computer-preview.exe`) that captures live, read-only preview frames of a single target window on Windows using Windows Graphics Capture (WGC), D3D11, and WIC JPEG encoding.

## Requirements

- Windows 10 version 1903 (build 18362) or later, x64 (Windows 10/11)
- MSVC v143+ toolset (`cl.exe`, `mt.exe`) and a Windows 10/11 SDK with C++/WinRT headers (`<winrt/...>`)
- Compiler flags: `/std:c++20 /EHsc /O2 /W4 /DUNICODE /D_UNICODE /utf-8 /MD`
- Linked libraries: `d3d11.lib dxgi.lib dwmapi.lib wtsapi32.lib windowscodecs.lib ole32.lib bcrypt.lib crypt32.lib user32.lib advapi32.lib windowsapp.lib`
- Embedded manifest: `app.manifest` (`asInvoker`, Windows 10/11 compatibility, `PerMonitorV2` DPI awareness)

## Build

```bash
node scripts/build-windows-computer-preview.mjs
```

## Security Guarantees

- **Single-window WGC only**: Uses `IGraphicsCaptureItemInterop::CreateForWindow` with a warm `Direct3D11CaptureFramePool::CreateFreeThreaded` session. Never captures full desktops or monitors, and never invokes legacy window-copy APIs or alters window focus/visibility.
- **No persistence or logging of media/titles**: Frames stay strictly in memory, never touch disk, and neither JPEG bytes nor window titles are read for logging or written to `stderr`. Pixel, JPEG, hash, base64, and image-bearing response buffers are wiped with `SecureZeroMemory` before release.
- **Fail-closed session lock checks**: Before and after acquiring every frame, verifies `WTSConnectState == WTSActive`, `WTSSessionInfoEx` `Level == 1` with `SessionFlags == WTS_SESSIONSTATE_UNLOCK`, and that the active input desktop (`OpenInputDesktop`) is `Default`. Any failure resets the capture session and returns `screen_locked`.
- **Pre- and post-capture target verification**: Validates that `hwnd` is a visible, non-minimized, non-cloaked top-level window with non-empty bounds belonging to `pid` in the same session, tracks `(hwnd, pid, sessionId, creationTime)` against HWND reuse, fails closed on `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` `ERROR_ACCESS_DENIED` (elevated/protected/PPL processes), rejects windows with display affinity other than `WDA_NONE`, rejects self/ancestor PIDs (up to 64 hops) and excluded application/system/shell processes and window classes, and resets cached state on any `generation` change or validation failure.
- **Bounded work & payloads**: At most one `frame/capture` runs at a time on a dedicated worker thread so `cancel` and `shutdown` interrupt waits immediately. Incoming stdin lines are capped at 1 MiB (exceeding the cap or reaching EOF exits cleanly after releasing resources). Encoded JPEGs are bounded to `1..1_500_000` bytes and capped at `320..1600` px longest edge.

## Stdio NDJSON Protocol

Messages are UTF-8 newline-delimited JSON objects over binary `stdin`/`stdout` (`stdout` is unbuffered and serialized; `stderr` is unused).

### `ping`

Request:
```json
{"id":1,"method":"ping","params":{}}
```

Response (when WGC, D3D11, and WIC initialize cleanly; otherwise `capabilities` omits `"frame/capture"`):
```json
{"id":1,"result":{"protocol_version":1,"version":"0.1.0","pid":1234,"platform":"windows","backend":"wgc","capabilities":["frame/capture","cancel","shutdown"]}}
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
- `generation` (optional): non-negative safe integer; changing it resets the warm session and skips hash deduplication across generations

Response (when changed; `mime_type` and `jpeg` are omitted when `unchanged` is `true`):
```json
{"id":2,"result":{"hash":"0123456789abcdef01234567","unchanged":false,"width":960,"height":540,"frame":{"x":100,"y":100,"width":1920,"height":1080},"captured_at":1700000000000,"mime_type":"image/jpeg","jpeg":"<base64>"}}
```

`hash` is the lowercase hex encoding of the first 12 bytes (24 hex characters) of the JPEG's SHA-256 digest.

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

Error codes: `parse_error`, `invalid_request`, `method_not_found`, `too_many_requests`, `screen_locked`, `window_not_found`, `window_owner_pid_mismatch`, `self_target`, `permission_denied`, `window_not_visible`, `user_aborted`, `timeout`, `capture_failed`, `internal_error`.
