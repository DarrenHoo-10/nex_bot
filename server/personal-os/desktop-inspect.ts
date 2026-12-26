// Live OS-level process identity & desktop window hit/focus inspection for ComputerExecutor
// (closes Stage 0 P0.02 and P1.08: prevents self-window操作 and PID reuse on real desktop hosts).
//
// In Stage 1, native Windows/macOS helpers accelerate these checks; in Stage 0, these portable
// platform probes provide real-time fail-closed inspection out of the box without extra binaries.
import { execFile } from "node:child_process";
import { readlinkSync } from "node:fs";
import type { DesktopFocusSnapshot, WindowInspection } from "./computer.ts";

export type ProbeRunner = (
  file: string,
  args: string[],
  options: { timeoutMs: number; env?: NodeJS.ProcessEnv },
) => Promise<{ code: number; stdout: string }>;

const defaultProbeRunner: ProbeRunner = (file, args, options) =>
  new Promise((resolve) => {
    try {
      execFile(
        file,
        args,
        { timeout: options.timeoutMs, windowsHide: true, env: options.env ?? process.env, maxBuffer: 512 * 1024 },
        (error, stdout) => {
          const code = error ? (typeof (error as { code?: unknown }).code === "number" ? (error as { code: number }).code : 1) : 0;
          resolve({ code, stdout: String(stdout ?? "") });
        },
      );
    } catch {
      resolve({ code: 1, stdout: "" });
    }
  });

const WIN_WINDOW_OWNER_SCRIPT = `
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class NexWinOwner {
  [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern IntPtr GetAncestor(IntPtr hWnd, uint flags);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
}
"@ -ErrorAction SilentlyContinue | Out-Null
$hwnd = [IntPtr]::new([int64]$env:NEX_INSPECT_WIN_ID)
if ($hwnd -eq [IntPtr]::Zero -or -not [NexWinOwner]::IsWindow($hwnd)) { exit 1 }
$root = [NexWinOwner]::GetAncestor($hwnd, 2)
if ($root -ne [IntPtr]::Zero) { $hwnd = $root }
[uint32]$p = 0
[void][NexWinOwner]::GetWindowThreadProcessId($hwnd, [ref]$p)
if ($p -le 1) { exit 1 }
$proc = Get-CimInstance Win32_Process -Filter ("ProcessId=" + $p) -ErrorAction SilentlyContinue
if (-not $proc -or -not $proc.CreationDate) { exit 1 }
@{
  pid = [int]$p
  windowId = [int64]$hwnd.ToInt64()
  processCreateTime = $proc.CreationDate.ToFileTimeUtc().ToString()
  executablePath = if ($proc.ExecutablePath) { [string]$proc.ExecutablePath } else { $null }
} | ConvertTo-Json -Compress
`;

const MAC_WINDOW_OWNER_JXA = `
ObjC.import('AppKit');
ObjC.import('CoreGraphics');
function inspectWindow() {
  var rawId = $.NSProcessInfo.processInfo.environment.objectForKey('NEX_INSPECT_WIN_ID');
  var winId = rawId ? Number(ObjC.unwrap(rawId)) : 0;
  if (!winId || winId <= 0) return '';
  var list = $.CGWindowListCopyWindowInfo($.kCGWindowListOptionIncludingWindow, winId);
  var arr = ObjC.deepUnwrap(list) || [];
  if (arr.length === 0) return '';
  var w = arr[0];
  var wPid = Number(w.kCGWindowOwnerPID || 0);
  var wNum = Number(w.kCGWindowNumber || 0);
  if (wPid <= 1 || wNum !== winId) return '';
  var app = $.NSRunningApplication.runningApplicationWithProcessIdentifier(wPid);
  return JSON.stringify({
    pid: wPid,
    windowId: wNum,
    bundleId: app && app.bundleIdentifier ? ObjC.unwrap(app.bundleIdentifier) : null,
    executablePath: app && app.executableURL ? ObjC.unwrap(app.executableURL.path) : null
  });
}
inspectWindow();
`;

const WIN_DESKTOP_INSPECT_SCRIPT = `
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class NexWinInspect {
  [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X; public int Y; }
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [StructLayout(LayoutKind.Sequential)] public struct GUITHREADINFO {
    public uint cbSize; public uint flags; public IntPtr hwndActive; public IntPtr hwndFocus;
    public IntPtr hwndCapture; public IntPtr hwndMenuOwner; public IntPtr hwndMoveSize;
    public IntPtr hwndCaret; public RECT rcCaret;
  }
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern IntPtr WindowFromPoint(POINT p);
  [DllImport("user32.dll")] public static extern IntPtr GetAncestor(IntPtr hWnd, uint flags);
  [DllImport("user32.dll")] public static extern bool GetCursorPos(out POINT p);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
  [DllImport("user32.dll")] public static extern bool GetGUIThreadInfo(uint idThread, ref GUITHREADINFO lpgui);
}
"@ -ErrorAction SilentlyContinue | Out-Null
function Describe-Win([IntPtr]$hwnd) {
  if ($hwnd -eq [IntPtr]::Zero) { return $null }
  $root = [NexWinInspect]::GetAncestor($hwnd, 2)
  if ($root -ne [IntPtr]::Zero) { $hwnd = $root }
  [uint32]$p = 0
  [void][NexWinInspect]::GetWindowThreadProcessId($hwnd, [ref]$p)
  if ($p -le 1) { return $null }
  $proc = Get-CimInstance Win32_Process -Filter ("ProcessId=" + $p) -ErrorAction SilentlyContinue
  if (-not $proc -or -not $proc.CreationDate) { return $null }
  return @{
    pid = [int]$p
    windowId = [int64]$hwnd.ToInt64()
    processCreateTime = $proc.CreationDate.ToFileTimeUtc().ToString()
    executablePath = if ($proc.ExecutablePath) { [string]$proc.ExecutablePath } else { $null }
  }
}
$fg = [NexWinInspect]::GetForegroundWindow()
$gti = New-Object NexWinInspect+GUITHREADINFO
$gti.cbSize = [uint32][System.Runtime.InteropServices.Marshal]::SizeOf($gti)
# Fail closed: require GetGUIThreadInfo to succeed with an explicit non-zero keyboard hwndFocus matching foreground root (P1.08).
$focusedDesc = $null
if ([NexWinInspect]::GetGUIThreadInfo(0, [ref]$gti) -and $gti.hwndFocus -ne [IntPtr]::Zero -and $fg -ne [IntPtr]::Zero) {
  $fgRoot = [NexWinInspect]::GetAncestor($fg, 2)
  $focusRoot = [NexWinInspect]::GetAncestor($gti.hwndFocus, 2)
  if ($fgRoot -ne [IntPtr]::Zero -and $focusRoot -ne [IntPtr]::Zero -and $fgRoot -eq $focusRoot) {
    $focusedDesc = Describe-Win $focusRoot
  }
}
$hitDesc = $null
if ($env:NEX_INSPECT_NEED_HIT -eq '1') {
  $pt = New-Object NexWinInspect+POINT
  if ($env:NEX_INSPECT_HAS_XY -eq '1') {
    $pt.X = [int]$env:NEX_INSPECT_X
    $pt.Y = [int]$env:NEX_INSPECT_Y
    $hit = [NexWinInspect]::WindowFromPoint($pt)
    $hitDesc = Describe-Win $hit
  } elseif ($env:NEX_INSPECT_ALLOW_CURSOR -eq '1' -and [NexWinInspect]::GetCursorPos([ref]$pt)) {
    $hit = [NexWinInspect]::WindowFromPoint($pt)
    $hitDesc = Describe-Win $hit
  }
}
$hitEndDesc = $null
if ($env:NEX_INSPECT_HAS_END_XY -eq '1') {
  $pt2 = New-Object NexWinInspect+POINT
  $pt2.X = [int]$env:NEX_INSPECT_END_X
  $pt2.Y = [int]$env:NEX_INSPECT_END_Y
  $hit2 = [NexWinInspect]::WindowFromPoint($pt2)
  $hitEndDesc = Describe-Win $hit2
}
@{ hitWindow = $hitDesc; secondaryHitWindow = $hitEndDesc; focusedWindow = $focusedDesc } | ConvertTo-Json -Compress -Depth 4
`;

const MAC_DESKTOP_INSPECT_JXA = `
ObjC.import('AppKit');
ObjC.import('CoreGraphics');
function inspect() {
  var env = $.NSProcessInfo.processInfo.environment;
  function envStr(k) {
    var v = env.objectForKey(k);
    return v ? ObjC.unwrap(v) : null;
  }
  var front = $.NSWorkspace.sharedWorkspace.frontmostApplication;
  var fgPid = front ? Number(front.processIdentifier) : 0;
  var fgBundle = front && front.bundleIdentifier ? ObjC.unwrap(front.bundleIdentifier) : null;
  var fgExe = front && front.executableURL ? ObjC.unwrap(front.executableURL.path) : null;
  var list = $.CGWindowListCopyWindowInfo($.kCGWindowListOptionOnScreenOnly | $.kCGWindowListExcludeDesktopElements, 0);
  var arr = ObjC.deepUnwrap(list) || [];
  var needHit = envStr('NEX_INSPECT_NEED_HIT') === '1';
  var hasXY = envStr('NEX_INSPECT_HAS_XY') === '1';
  var allowCursor = envStr('NEX_INSPECT_ALLOW_CURSOR') === '1';
  var hasEndXY = envStr('NEX_INSPECT_HAS_END_XY') === '1';
  var x = hasXY ? Number(envStr('NEX_INSPECT_X')) : null;
  var y = hasXY ? Number(envStr('NEX_INSPECT_Y')) : null;
  if (needHit && !hasXY && allowCursor) {
    var ev = $.CGEventCreate(null);
    if (ev) {
      var loc = $.CGEventGetLocation(ev);
      x = Number(loc.x);
      y = Number(loc.y);
      $.CFRelease(ev);
    }
  }
  var endX = hasEndXY ? Number(envStr('NEX_INSPECT_END_X')) : null;
  var endY = hasEndXY ? Number(envStr('NEX_INSPECT_END_Y')) : null;
  function describeWin(wPid, wNum) {
    var app = $.NSRunningApplication.runningApplicationWithProcessIdentifier(wPid);
    return {
      pid: wPid,
      windowId: wNum,
      bundleId: app && app.bundleIdentifier ? ObjC.unwrap(app.bundleIdentifier) : null,
      executablePath: app && app.executableURL ? ObjC.unwrap(app.executableURL.path) : null
    };
  }
  function hitAt(px, py) {
    if (px === null || py === null || isNaN(px) || isNaN(py)) return null;
    for (var i = 0; i < arr.length; i++) {
      var w = arr[i];
      var layer = Number(w.kCGWindowLayer || 0);
      if (layer < 0) continue;
      if (w.kCGWindowAlpha !== undefined && Number(w.kCGWindowAlpha) <= 0) continue;
      var wPid = Number(w.kCGWindowOwnerPID || 0);
      var wNum = Number(w.kCGWindowNumber || 0);
      if (wPid <= 1 || wNum <= 0 || !w.kCGWindowBounds) continue;
      var b = w.kCGWindowBounds;
      if (Number(b.Width || 0) <= 0 || Number(b.Height || 0) <= 0) continue;
      if (px >= b.X && px <= b.X + b.Width && py >= b.Y && py <= b.Y + b.Height) {
        return describeWin(wPid, wNum);
      }
    }
    return null;
  }
  // Confirm actual keyboard-focused window via AXFocusedWindow rather than guessing the first z-order window (P1.08).
  var fgWinId = null;
  if (fgPid > 1) {
    try {
      var se = Application('System Events');
      var procs = se.applicationProcesses.whose({ unixId: fgPid });
      if (procs.length > 0) {
        var axWin = procs[0].attributes.byName('AXFocusedWindow').value();
        if (axWin) {
          var pos = axWin.position();
          var sz = axWin.size();
          if (pos && sz && pos.length >= 2 && sz.length >= 2) {
            var matches = [];
            for (var j = 0; j < arr.length; j++) {
              var fw = arr[j];
              var fLayer = Number(fw.kCGWindowLayer || 0);
              if (fLayer < 0) continue;
              if (fw.kCGWindowAlpha !== undefined && Number(fw.kCGWindowAlpha) <= 0) continue;
              var fPid = Number(fw.kCGWindowOwnerPID || 0);
              var fNum = Number(fw.kCGWindowNumber || 0);
              if (fPid !== fgPid || fNum <= 0 || !fw.kCGWindowBounds) continue;
              var fb = fw.kCGWindowBounds;
              if (Math.abs(Number(fb.X) - Number(pos[0])) <= 2 &&
                  Math.abs(Number(fb.Y) - Number(pos[1])) <= 2 &&
                  Math.abs(Number(fb.Width) - Number(sz[0])) <= 2 &&
                  Math.abs(Number(fb.Height) - Number(sz[1])) <= 2) {
                matches.push(fNum);
              }
            }
            if (matches.length === 1) fgWinId = matches[0];
          }
        }
      }
    } catch (e) {
      fgWinId = null;
    }
  }
  var focused = fgPid > 1 && fgWinId ? { pid: fgPid, windowId: fgWinId, bundleId: fgBundle, executablePath: fgExe } : null;
  var hit = needHit ? hitAt(x, y) : null;
  var secondaryHit = hasEndXY ? hitAt(endX, endY) : null;
  return JSON.stringify({ hitWindow: hit, secondaryHitWindow: secondaryHit, focusedWindow: focused });
}
inspect();
`;

function parseWindowInspection(raw: unknown): WindowInspection | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const obj = raw as Record<string, unknown>;
  const pid = typeof obj.pid === "number" && Number.isSafeInteger(obj.pid) && obj.pid > 1 ? obj.pid : undefined;
  const windowId = typeof obj.windowId === "number" && Number.isSafeInteger(obj.windowId) && obj.windowId > 0 ? obj.windowId : undefined;
  const processCreateTime = typeof obj.processCreateTime === "string" && obj.processCreateTime.trim() ? obj.processCreateTime.trim() : undefined;
  const executablePath = typeof obj.executablePath === "string" && obj.executablePath.trim() ? obj.executablePath.trim() : undefined;
  const bundleId = typeof obj.bundleId === "string" && obj.bundleId.trim() ? obj.bundleId.trim() : undefined;
  if (!pid && !executablePath && !bundleId) return null;
  return {
    ...(pid ? { pid } : {}),
    ...(windowId ? { windowId } : {}),
    ...(processCreateTime ? { processCreateTime } : {}),
    ...(executablePath ? { executablePath } : {}),
    ...(bundleId ? { bundleId } : {}),
  };
}

/**
 * Queries a live OS process's creation time, executable path and (on macOS) bundle ID.
 * Returns `null` if the process is gone or cannot be inspected (fail-closed in ComputerExecutor).
 */
export function createPlatformProcessInspector(
  options: { platform?: NodeJS.Platform; run?: ProbeRunner; timeoutMs?: number } = {},
): (pid: number) => Promise<WindowInspection | null> {
  const platform = options.platform ?? process.platform;
  const run = options.run ?? defaultProbeRunner;
  const timeoutMs = options.timeoutMs ?? 2500;

  return async (pid: number): Promise<WindowInspection | null> => {
    if (!Number.isInteger(pid) || pid <= 1) return null;
    if (platform === "win32") {
      const script =
        `$p = Get-CimInstance Win32_Process -Filter 'ProcessId=${pid}' -ErrorAction SilentlyContinue; ` +
        `if (-not $p -or -not $p.CreationDate) { exit 1 }; ` +
        `@{ pid=[int]$p.ProcessId; processCreateTime=$p.CreationDate.ToFileTimeUtc().ToString(); executablePath=$p.ExecutablePath } | ConvertTo-Json -Compress`;
      const out = await run("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", script], { timeoutMs });
      if (out.code !== 0 || !out.stdout.trim()) return null;
      try {
        return parseWindowInspection(JSON.parse(out.stdout.trim()));
      } catch {
        return null;
      }
    }
    const env = { ...process.env, LC_ALL: "C", TZ: "UTC" };
    const psOut = await run("ps", ["-o", "lstart=,comm=", "-p", String(pid)], { timeoutMs, env });
    if (psOut.code !== 0 || !psOut.stdout.trim()) return null;
    const line = psOut.stdout.trim().split(/\r?\n/)[0] ?? "";
    // lstart under LC_ALL=C TZ=UTC has 5 whitespace-separated tokens: "Sun Nov 15 09:00:00 2026"
    const match = /^(\S+\s+\S+\s+\d+\s+\d+:\d+:\d+\s+\d{4})\s+(.+?)\s*$/.exec(line);
    if (!match) return null;
    const processCreateTime = match[1].replace(/\s+/g, " ");
    let executablePath = match[2].trim();
    let bundleId: string | undefined;
    if (platform === "linux") {
      try {
        executablePath = readlinkSync(`/proc/${pid}/exe`);
      } catch {
        // fall back to comm
      }
    } else if (platform === "darwin") {
      const appOut = await run("lsappinfo", ["info", "-only", "bundleid", "-pid", String(pid)], { timeoutMs: 1200, env });
      if (appOut.code === 0 && appOut.stdout) {
        const bMatch = /"CFBundleIdentifier"\s*=\s*"([^"]+)"/.exec(appOut.stdout);
        if (bMatch?.[1]) bundleId = bMatch[1];
      }
    }
    return { pid, processCreateTime, executablePath, ...(bundleId ? { bundleId } : {}) };
  };
}

/**
 * Queries the live OS owner of a specific `windowId` (`HWND` on Windows, `CGWindowNumber` on macOS)
 * including PID, process creation time, executable path and bundle ID (P0.02).
 * Returns `null` if the window no longer exists or cannot be verified.
 */
export function createPlatformWindowOwnerInspector(
  options: { platform?: NodeJS.Platform; run?: ProbeRunner; timeoutMs?: number } = {},
): (windowId: number) => Promise<WindowInspection | null> {
  const platform = options.platform ?? process.platform;
  const run = options.run ?? defaultProbeRunner;
  const timeoutMs = options.timeoutMs ?? 2500;
  const inspectProcess = createPlatformProcessInspector({ platform, run, timeoutMs });

  return async (windowId: number): Promise<WindowInspection | null> => {
    if (!Number.isSafeInteger(windowId) || windowId <= 0) return null;
    const env: NodeJS.ProcessEnv = { ...process.env, NEX_INSPECT_WIN_ID: String(windowId) };
    if (platform === "win32") {
      const out = await run("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", WIN_WINDOW_OWNER_SCRIPT], {
        timeoutMs,
        env,
      });
      if (out.code !== 0 || !out.stdout.trim()) return null;
      try {
        return parseWindowInspection(JSON.parse(out.stdout.trim()));
      } catch {
        return null;
      }
    }
    if (platform === "darwin") {
      const out = await run("osascript", ["-l", "JavaScript", "-e", MAC_WINDOW_OWNER_JXA], { timeoutMs, env });
      if (out.code !== 0 || !out.stdout.trim()) return null;
      try {
        const info = parseWindowInspection(JSON.parse(out.stdout.trim()));
        if (!info?.pid || info.windowId !== windowId) return null;
        const live = await inspectProcess(info.pid);
        if (!live?.processCreateTime) return null;
        return { ...info, ...live, pid: info.pid, windowId };
      } catch {
        return null;
      }
    }
    return null;
  };
}

const KEYBOARD_ONLY_DESKTOP_OPS = new Set(["type_text", "press_key", "hotkey"]);
const CURSOR_RELATIVE_POINTER_OPS = new Set(["scroll"]);

function finiteCoord(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) ? Math.round(value) : undefined;
}

/** Extracts operation-specific hit-test coordinates for single-step desktop operations (P1.08). */
export function extractDesktopTargetCoords(
  operation: string,
  params: Record<string, unknown>,
): { needHit: boolean; allowCursor: boolean; x?: number; y?: number; endX?: number; endY?: number } {
  if (KEYBOARD_ONLY_DESKTOP_OPS.has(operation)) {
    return { needHit: false, allowCursor: false };
  }
  if (operation === "drag") {
    const startX = finiteCoord(params.from_x) ?? finiteCoord(params.start_x) ?? finiteCoord(params.x);
    const startY = finiteCoord(params.from_y) ?? finiteCoord(params.start_y) ?? finiteCoord(params.y);
    const endX = finiteCoord(params.to_x) ?? finiteCoord(params.end_x);
    const endY = finiteCoord(params.to_y) ?? finiteCoord(params.end_y);
    return { needHit: true, allowCursor: false, x: startX, y: startY, endX, endY };
  }
  const x = finiteCoord(params.x);
  const y = finiteCoord(params.y);
  return {
    needHit: true,
    allowCursor: CURSOR_RELATIVE_POINTER_OPS.has(operation),
    x,
    y,
  };
}

/**
 * Queries real-time desktop hit window (for pointer ops, respecting z-order overlays) and
 * keyboard-focused window on Windows/macOS. Returns `null` if unavailable (fail-closed in ComputerExecutor).
 */
export function createPlatformDesktopTargetInspector(
  options: { platform?: NodeJS.Platform; run?: ProbeRunner; timeoutMs?: number } = {},
): (params: Record<string, unknown>, operation: string) => Promise<DesktopFocusSnapshot | null> {
  const platform = options.platform ?? process.platform;
  const run = options.run ?? defaultProbeRunner;
  const timeoutMs = options.timeoutMs ?? 2500;
  const inspectProcess = createPlatformProcessInspector({ platform, run, timeoutMs });

  return async (params: Record<string, unknown>, operation: string): Promise<DesktopFocusSnapshot | null> => {
    const coords = extractDesktopTargetCoords(operation, params);
    const hasXY = coords.x !== undefined && coords.y !== undefined;
    const hasEndXY = coords.endX !== undefined && coords.endY !== undefined;
    const env: NodeJS.ProcessEnv = {
      ...process.env,
      NEX_INSPECT_NEED_HIT: coords.needHit ? "1" : "0",
      NEX_INSPECT_HAS_XY: hasXY ? "1" : "0",
      NEX_INSPECT_ALLOW_CURSOR: coords.allowCursor ? "1" : "0",
      NEX_INSPECT_HAS_END_XY: hasEndXY ? "1" : "0",
      ...(coords.x !== undefined ? { NEX_INSPECT_X: String(coords.x) } : {}),
      ...(coords.y !== undefined ? { NEX_INSPECT_Y: String(coords.y) } : {}),
      ...(coords.endX !== undefined ? { NEX_INSPECT_END_X: String(coords.endX) } : {}),
      ...(coords.endY !== undefined ? { NEX_INSPECT_END_Y: String(coords.endY) } : {}),
    };
    if (platform === "win32") {
      const out = await run("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", WIN_DESKTOP_INSPECT_SCRIPT], {
        timeoutMs,
        env,
      });
      if (out.code !== 0 || !out.stdout.trim()) return null;
      try {
        const parsed = JSON.parse(out.stdout.trim()) as { hitWindow?: unknown; secondaryHitWindow?: unknown; focusedWindow?: unknown };
        return {
          hitWindow: parseWindowInspection(parsed.hitWindow),
          ...(parsed.secondaryHitWindow !== undefined ? { secondaryHitWindow: parseWindowInspection(parsed.secondaryHitWindow) } : {}),
          focusedWindow: parseWindowInspection(parsed.focusedWindow),
        };
      } catch {
        return null;
      }
    }
    if (platform === "darwin") {
      const out = await run("osascript", ["-l", "JavaScript", "-e", MAC_DESKTOP_INSPECT_JXA], { timeoutMs, env });
      if (out.code !== 0 || !out.stdout.trim()) return null;
      try {
        const parsed = JSON.parse(out.stdout.trim()) as { hitWindow?: unknown; secondaryHitWindow?: unknown; focusedWindow?: unknown };
        let hitWindow = parseWindowInspection(parsed.hitWindow);
        let secondaryHitWindow = parseWindowInspection(parsed.secondaryHitWindow);
        let focusedWindow = parseWindowInspection(parsed.focusedWindow);
        const byPid = new Map<number, WindowInspection | null>();
        const enrich = async (win: WindowInspection | null): Promise<WindowInspection | null> => {
          if (!win?.pid) return win;
          if (!byPid.has(win.pid)) byPid.set(win.pid, await inspectProcess(win.pid));
          const live = byPid.get(win.pid);
          if (!live?.processCreateTime) return null;
          return { ...win, ...live, pid: win.pid, windowId: win.windowId };
        };
        hitWindow = await enrich(hitWindow);
        secondaryHitWindow = await enrich(secondaryHitWindow);
        focusedWindow = await enrich(focusedWindow);
        return {
          hitWindow,
          ...(secondaryHitWindow ? { secondaryHitWindow } : {}),
          focusedWindow,
        };
      } catch {
        return null;
      }
    }
    return null;
  };
}
