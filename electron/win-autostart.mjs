// Per-user Windows interactive login autostart via HKCU\...\Run (v4 plan Stage 3 §4.1).
//
// Invariants:
// - Strictly per-user HKCU\Software\Microsoft\Windows\CurrentVersion\Run — NEVER Session 0 Windows Services!
// - Always launches with `--auto-relaunch` so `stopped_by_user` / `logged_out` / `revoked` profiles are NEVER revived (R03).
// - Only the canonical normalized default profile (no `--profile` or trimmed case-insensitive `default`) in packaged,
//   non-fixture mode may write the real registry; fixture mode and unpackaged dev runs strictly refuse registry writes!
// - Real uninstall (`build/nexbot-installer.nsh` and `--uninstall-stop`) removes the `NexBot` value cleanly.
import { execFileSync } from "node:child_process";
import path from "node:path";

export const WIN_AUTOSTART_REG_KEY = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run";
export const WIN_AUTOSTART_VALUE_NAME = "NexBot";

/**
 * Returns true ONLY for the sole canonical default profile (no `--profile`, empty, or
 * whitespace-trimmed case-insensitive `"default"`), and ALWAYS false in fixture mode.
 */
export function isNormalizedDefaultProfile(profileArg, { fixtureMode = false } = {}) {
  if (fixtureMode) return false;
  if (profileArg === undefined || profileArg === null) return true;
  if (typeof profileArg !== "string") return false;
  const trimmed = profileArg.trim();
  return trimmed === "" || trimmed.toLowerCase() === "default";
}

export function buildWindowsAutostartCommand(exePath) {
  if (typeof exePath !== "string" || !exePath.trim()) {
    throw new Error("Executable path is required for Windows autostart");
  }
  const trimmed = exePath.trim();
  if (/[\r\n\0"]/.test(trimmed)) {
    throw new Error("Unsafe characters in executable path for Windows autostart");
  }
  const resolved = path.win32.isAbsolute(trimmed) ? trimmed : path.resolve(trimmed);
  return `"${resolved}" --auto-relaunch`;
}

function defaultExecReg(file, args) {
  return execFileSync(file, args, {
    encoding: "utf8",
    windowsHide: true,
    timeout: 5_000,
    stdio: ["ignore", "pipe", "pipe"],
  });
}

function checkAutostartScope({
  profileArg,
  fixtureMode = false,
  isPackaged,
  packaged,
  platform = process.platform,
}) {
  if (platform !== "win32") {
    return { allowed: false, reason: "non_windows" };
  }
  if (fixtureMode) {
    return { allowed: false, reason: "fixture_mode_forbidden" };
  }
  const effectivePackaged = isPackaged !== undefined ? Boolean(isPackaged) : Boolean(packaged);
  if (!effectivePackaged) {
    return { allowed: false, reason: "unpackaged_dev_forbidden" };
  }
  if (!isNormalizedDefaultProfile(profileArg, { fixtureMode })) {
    return { allowed: false, reason: "non_default_profile" };
  }
  return { allowed: true };
}

export function enableWindowsAutostart({
  exePath,
  profileArg,
  fixtureMode = false,
  isPackaged,
  packaged,
  platform = process.platform,
  execReg = defaultExecReg,
} = {}) {
  const scope = checkAutostartScope({ profileArg, fixtureMode, isPackaged, packaged, platform });
  if (!scope.allowed) {
    return { ok: false, skipped: true, reason: scope.reason };
  }
  const command = buildWindowsAutostartCommand(exePath);
  try {
    execReg("reg.exe", [
      "add",
      WIN_AUTOSTART_REG_KEY,
      "/v",
      WIN_AUTOSTART_VALUE_NAME,
      "/t",
      "REG_SZ",
      "/d",
      command,
      "/f",
    ]);
    return {
      ok: true,
      skipped: false,
      key: WIN_AUTOSTART_REG_KEY,
      valueName: WIN_AUTOSTART_VALUE_NAME,
      command,
    };
  } catch (error) {
    return {
      ok: false,
      skipped: false,
      reason: "reg_add_failed",
      error: error instanceof Error ? error.message : String(error),
    };
  }
}

export function disableWindowsAutostart({
  profileArg,
  fixtureMode = false,
  isPackaged,
  packaged,
  platform = process.platform,
  execReg = defaultExecReg,
} = {}) {
  const scope = checkAutostartScope({ profileArg, fixtureMode, isPackaged, packaged, platform });
  if (!scope.allowed) {
    return { ok: false, skipped: true, reason: scope.reason, removed: false };
  }
  try {
    execReg("reg.exe", ["delete", WIN_AUTOSTART_REG_KEY, "/v", WIN_AUTOSTART_VALUE_NAME, "/f"]);
    return { ok: true, skipped: false, removed: true };
  } catch (error) {
    const stderr = String(error?.stderr ?? "");
    const message = `${error instanceof Error ? error.message : String(error)} ${stderr}`;
    if (/unable to find|cannot find|找不到|not found/i.test(message) || error?.status === 1) {
      return { ok: true, skipped: false, removed: false };
    }
    return {
      ok: false,
      skipped: false,
      removed: false,
      reason: "reg_delete_failed",
      error: error instanceof Error ? error.message : String(error),
    };
  }
}

export function queryWindowsAutostart({
  profileArg,
  fixtureMode = false,
  isPackaged,
  packaged,
  platform = process.platform,
  execReg = defaultExecReg,
} = {}) {
  const scope = checkAutostartScope({ profileArg, fixtureMode, isPackaged, packaged, platform });
  if (!scope.allowed) {
    return { ok: false, skipped: true, enabled: false, command: null, reason: scope.reason };
  }
  try {
    const out = String(
      execReg("reg.exe", ["query", WIN_AUTOSTART_REG_KEY, "/v", WIN_AUTOSTART_VALUE_NAME]) ?? "",
    );
    const match = /\bREG_SZ\s+(.+)$/im.exec(out);
    if (!match) return { ok: true, skipped: false, enabled: false, command: null };
    return { ok: true, skipped: false, enabled: true, command: match[1].trim() };
  } catch (error) {
    const stderr = String(error?.stderr ?? "");
    const message = `${error instanceof Error ? error.message : String(error)} ${stderr}`;
    if (/unable to find|cannot find|找不到|not found/i.test(message) || error?.status === 1) {
      return { ok: true, skipped: false, enabled: false, command: null };
    }
    return {
      ok: false,
      skipped: false,
      enabled: false,
      command: null,
      reason: "reg_query_failed",
      error: error instanceof Error ? error.message : String(error),
    };
  }
}
