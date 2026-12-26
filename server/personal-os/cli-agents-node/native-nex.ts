// Login-scoped native collaboration installation & logout cleanup:
// - `~/.nexbot/bin/nex(.cmd)` launcher (pinned strictly to installed node; no NEXBOT_HOOK_NODE override)
//   + `<binDir>/native.json` (0600, no tokens elsewhere)
// - Native collaboration skill (`nexbot-team`, team-only) in existing trusted personal config roots
// - Codex `<CODEX_HOME>/config.toml` `[mcp_servers.nexbot_native]` (smol-toml + SHA-256 verified)
// - Codex `<CODEX_HOME>/hooks.json` & Claude `<CLAUDE_CONFIG_DIR>/settings.json` `UserPromptSubmit` hooks
// - Cleanup of stale NexBot-managed `nex-open` skills and safe takeover of legacy wrappers.
import { lstatSync, unlinkSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { getEnvVar } from "./account-env.ts";
import {
  MAX_SMALL_FILE_BYTES,
  atomicWriteExclusive,
  claimInstallationLease,
  ensureSafeSubdirs,
  hasForbiddenPathChars,
  isActiveLease,
  isOwnedSafePosixStat,
  isSafeExistingDir,
  isStrictAbsolutePath,
  normalizeFsPathKey,
  readSafeExistingFile,
  releaseInstallationLease,
} from "./native-nex-fs.ts";
import { installPromptHook, posixShellQuote } from "./native-nex-hooks.ts";
import { LEGACY_NEX_OPEN_MARKER, installNativeSkill, removeStaleNexOpenSkill } from "./native-nex-skill.ts";
import { NATIVE_MCP_SERVER, hasManagedNativeMcp, installCodexNativeMcp } from "./native-nex-toml.ts";

export { NATIVE_MCP_SERVER, hasManagedNativeMcp };

const LAUNCHER_MARKER = "NexBot managed native-nex launcher";
const FALSE_SWITCH_VALUES = new Set(["0", "false", "off", "no"]);

export interface PublishNativeNexOptions {
  home: string;
  binDir: string;
  node: string;
  platform: NodeJS.Platform;
  pipe: string;
  httpUrl: string | null;
  token: string;
  claudeDirs?: readonly string[];
  codexHomes?: readonly string[];
  /** Optional environment override (defaults to `process.env`, isolated when `home !== os.homedir()`). */
  env?: NodeJS.ProcessEnv;
  /** Optional AGY config root overrides (defaults to `~/.gemini/config` + `$GEMINI_HOME/config`). */
  agyConfigDirs?: readonly string[];
  /** Optional ZCode CLI home overrides (defaults to `~/.zcode/cli` + `$ZCODE_CLI_HOME`). */
  zcodeHomes?: readonly string[];
  /** Optional Pi agent directory overrides (defaults to `~/.pi/agent` + `$PI_CODING_AGENT_DIR`). */
  piDirs?: readonly string[];
}

function isSwitchEnabled(env: NodeJS.ProcessEnv, name: string, platform: NodeJS.Platform): boolean {
  const raw = getEnvVar(env, name, platform)?.trim().toLowerCase();
  if (!raw) return true;
  return !FALSE_SWITCH_VALUES.has(raw);
}

function isInsideHostDir(root: string, target: string): boolean {
  const fold = (p: string) => (process.platform === "win32" || process.platform === "darwin" ? p.toLowerCase() : p);
  const rel = path.relative(fold(path.resolve(root)), fold(path.resolve(target)));
  return rel === "" || (!rel.startsWith("..") && !path.isAbsolute(rel));
}

/** Reads an optional custom config dir from env, strictly rejecting relative paths and
 * preventing isolated temp-home runs from leaking into the host user's real profile. */
function readEnvConfigDir(
  options: PublishNativeNexOptions,
  env: NodeJS.ProcessEnv,
  varName: string,
): string | undefined {
  const raw = getEnvVar(env, varName, options.platform)?.trim();
  if (!raw || !isStrictAbsolutePath(raw)) return undefined;
  const resolved = path.resolve(raw);
  if (options.env !== undefined) return resolved;
  const sameAsRealHome =
    normalizeFsPathKey(options.home, process.platform) === normalizeFsPathKey(os.homedir(), process.platform);
  if (sameAsRealHome) return resolved;
  return isInsideHostDir(options.home, resolved) ? resolved : undefined;
}

/** Deduplicates candidate config roots while strictly rejecting relative or unsafe paths
 * before `path.resolve` could anchor them to `process.cwd()`. */
function dedupeAbsoluteDirs(dirs: readonly string[], platform: NodeJS.Platform): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const dir of dirs) {
    const trimmed = dir.trim();
    if (!trimmed || !isStrictAbsolutePath(trimmed)) continue;
    const resolved = path.resolve(trimmed);
    const key = normalizeFsPathKey(resolved, platform);
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(resolved);
  }
  return out;
}

function hasNonAsciiChar(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    if (value.charCodeAt(i) > 0x7e) return true;
  }
  return false;
}

/** Native Windows launcher pinned strictly to the installed `node` binary (ignores `NEXBOT_HOOK_NODE`). */
function nativeWindowsCmdWrapper(nodePath: string, scriptPath: string): string {
  const safeNode = nodePath.replace(/%/g, "%%");
  const safeScript = scriptPath.replace(/%/g, "%%");
  if (hasNonAsciiChar(nodePath) || hasNonAsciiChar(scriptPath)) {
    return [
      "@echo off",
      `rem ${LAUNCHER_MARKER}`,
      "setlocal DisableDelayedExpansion",
      "for /f \"tokens=2 delims=:\" %%A in ('chcp 2^>nul') do set \"_NEX_CP=%%A\"",
      "chcp 65001 >nul 2>&1",
      'set "ELECTRON_RUN_AS_NODE=1"',
      `"${safeNode}" "${safeScript}" %*`,
      'set "_NEX_EC=%ERRORLEVEL%"',
      "if defined _NEX_CP chcp %_NEX_CP% >nul 2>&1",
      "exit /b %_NEX_EC%",
      "",
    ].join("\r\n");
  }
  return [
    "@echo off",
    `rem ${LAUNCHER_MARKER}`,
    "setlocal DisableDelayedExpansion",
    'set "ELECTRON_RUN_AS_NODE=1"',
    `"${safeNode}" "${safeScript}" %*`,
    "exit /b %ERRORLEVEL%",
    "",
  ].join("\r\n");
}

/** Native POSIX launcher pinned strictly to the installed `node` binary (ignores `NEXBOT_HOOK_NODE`). */
function nativePosixWrapper(nodePath: string, scriptPath: string): string {
  return [
    "#!/usr/bin/env sh",
    `# ${LAUNCHER_MARKER}`,
    `SCRIPT=${posixShellQuote(scriptPath)}`,
    "if command -v cygpath >/dev/null 2>&1; then",
    '  SCRIPT="$(cygpath -w "$SCRIPT")"',
    "fi",
    `NODE_BIN=${posixShellQuote(nodePath)}`,
    'ELECTRON_RUN_AS_NODE=1 exec "$NODE_BIN" "$SCRIPT" "$@"',
    "",
  ].join("\n");
}

function isOwnedWrapper(content: string, windows: boolean): boolean {
  const line2 = content.split(/\r?\n/, 2)[1];
  if (!line2) return false;
  if (windows) {
    return line2 === `rem ${LAUNCHER_MARKER}` || line2 === `rem ${LEGACY_NEX_OPEN_MARKER}`;
  }
  return line2 === `# ${LAUNCHER_MARKER}` || line2 === `# ${LEGACY_NEX_OPEN_MARKER}`;
}

function installLauncherFile(options: {
  home: string;
  fileName: string;
  text: string;
  windowsCmd: boolean;
  platform: NodeJS.Platform;
}): (() => void) | undefined {
  const { home, fileName, text, windowsCmd, platform } = options;
  const ensured = ensureSafeSubdirs(home, [".nexbot", "bin"]);
  if (!ensured.ok) return;

  const file = path.join(ensured.dir, fileName);
  const read = readSafeExistingFile(file, MAX_SMALL_FILE_BYTES);
  if (read.status === "unsafe") return;
  if (read.status === "ok") {
    if (read.content !== text) {
      if (!isOwnedWrapper(read.content, windowsCmd)) return;
      atomicWriteExclusive(file, text, 0o700);
    }
  } else {
    atomicWriteExclusive(file, text, 0o700);
  }

  let installed: ReturnType<typeof lstatSync>;
  try {
    installed = lstatSync(file);
    if (installed.isSymbolicLink() || !installed.isFile() || !isOwnedSafePosixStat(installed)) return;
  } catch {
    return;
  }

  const leaseKey = `launcher:${file}`;
  const lease = claimInstallationLease(leaseKey, platform);
  let cleaned = false;

  return () => {
    if (cleaned) return;
    cleaned = true;
    if (!isActiveLease(leaseKey, lease, platform)) return;
    releaseInstallationLease(leaseKey, lease, platform);
    try {
      const current = readSafeExistingFile(file, MAX_SMALL_FILE_BYTES);
      if (
        current.status === "ok" &&
        current.stat.dev === installed.dev &&
        current.stat.ino === installed.ino &&
        current.stat.size === installed.size &&
        current.content === text
      ) {
        unlinkSync(file);
      }
    } catch {
      // Already removed or no longer accessible.
    }
  };
}

function cleanupStaleOpenJson(binDir: string): void {
  const legacyEndpoint = path.join(path.resolve(binDir), "open.json");
  const read = readSafeExistingFile(legacyEndpoint, MAX_SMALL_FILE_BYTES);
  if (read.status !== "ok") return;
  try {
    const parsed = JSON.parse(read.content) as unknown;
    if (
      parsed &&
      typeof parsed === "object" &&
      !Array.isArray(parsed) &&
      typeof (parsed as Record<string, unknown>).pipe === "string" &&
      typeof (parsed as Record<string, unknown>).token === "string"
    ) {
      unlinkSync(legacyEndpoint);
    }
  } catch {
    // Do not remove unknown non-legacy files.
  }
}

export function publishNativeNex(options: PublishNativeNexOptions): () => void {
  const { home, binDir, node, platform, pipe, httpUrl, token } = options;
  const env = options.env ?? process.env;

  if (!isSwitchEnabled(env, "NEXBOT_NATIVE_NEX", platform)) {
    return () => {};
  }
  if (!isStrictAbsolutePath(home) || !isStrictAbsolutePath(binDir) || hasForbiddenPathChars(node)) {
    throw new Error("NexAgent launcher path unavailable");
  }
  if (!isSafeExistingDir(binDir)) {
    throw new Error("NexAgent bin directory unavailable");
  }

  const resolvedHome = path.resolve(home);
  const resolvedBinDir = path.resolve(binDir);
  const script = path.join(resolvedBinDir, "nex.mjs");
  const mcpScript = path.join(resolvedBinDir, "nex-mcp.mjs");
  const windows = platform === "win32";

  const cmdWrapper = nativeWindowsCmdWrapper(node, script);
  const shWrapper = nativePosixWrapper(node, script);

  const primaryName = windows ? "nex.cmd" : "nex";
  const removePrimaryWrapper = installLauncherFile({
    home: resolvedHome,
    fileName: primaryName,
    text: windows ? cmdWrapper : shWrapper,
    windowsCmd: windows,
    platform,
  });
  if (!removePrimaryWrapper) throw new Error("NexAgent launcher path unavailable");

  const cleanup: Array<() => void> = [removePrimaryWrapper];

  // On Windows, also publish the POSIX `nex` shim for Git Bash; skip silently if user-owned.
  if (windows) {
    try {
      const removePosixShim = installLauncherFile({
        home: resolvedHome,
        fileName: "nex",
        text: shWrapper,
        windowsCmd: false,
        platform,
      });
      if (removePosixShim) cleanup.push(removePosixShim);
    } catch {
      // Best effort for secondary shim.
    }
  }

  const endpoint = path.join(resolvedBinDir, "native.json");
  const credentials = JSON.stringify({ pipe, httpUrl, token });
  try {
    const existingEndpoint = readSafeExistingFile(endpoint, MAX_SMALL_FILE_BYTES);
    if (existingEndpoint.status === "unsafe") {
      throw new Error("NexAgent native endpoint path unsafe");
    }
    atomicWriteExclusive(endpoint, credentials, 0o600);
  } catch (error) {
    for (const remove of cleanup) remove();
    throw error;
  }

  const endpointLeaseKey = `endpoint:${endpoint}`;
  const endpointLease = claimInstallationLease(endpointLeaseKey, platform);

  try {
    cleanupStaleOpenJson(resolvedBinDir);
  } catch {
    // Best effort.
  }

  const envClaudeDir = readEnvConfigDir(options, env, "CLAUDE_CONFIG_DIR");
  const envCodexHome = readEnvConfigDir(options, env, "CODEX_HOME");
  const envGeminiHome = readEnvConfigDir(options, env, "GEMINI_HOME");
  const envAgyCliDir = readEnvConfigDir(options, env, "ANTIGRAVITY_CLI_CONFIG_DIR");
  const envZcodeHome = readEnvConfigDir(options, env, "ZCODE_CLI_HOME");
  const envPiDir = readEnvConfigDir(options, env, "PI_CODING_AGENT_DIR");

  const resolvedClaudeDirs = options.claudeDirs !== undefined
    ? dedupeAbsoluteDirs(options.claudeDirs, platform)
    : dedupeAbsoluteDirs([path.join(resolvedHome, ".claude"), ...(envClaudeDir ? [envClaudeDir] : [])], platform);

  const resolvedCodexHomes = options.codexHomes !== undefined
    ? dedupeAbsoluteDirs(options.codexHomes, platform)
    : dedupeAbsoluteDirs([path.join(resolvedHome, ".codex"), ...(envCodexHome ? [envCodexHome] : [])], platform);

  const resolvedAgyDirs = options.agyConfigDirs !== undefined
    ? dedupeAbsoluteDirs(options.agyConfigDirs, platform)
    : dedupeAbsoluteDirs(
        [
          path.join(resolvedHome, ".gemini", "config"),
          ...(envGeminiHome ? [path.join(envGeminiHome, "config")] : []),
          ...(envAgyCliDir ? [path.join(path.dirname(envAgyCliDir), "config")] : []),
        ],
        platform,
      );

  const resolvedZcodeHomes = options.zcodeHomes !== undefined
    ? dedupeAbsoluteDirs(options.zcodeHomes, platform)
    : dedupeAbsoluteDirs([path.join(resolvedHome, ".zcode", "cli"), ...(envZcodeHome ? [envZcodeHome] : [])], platform);

  const resolvedPiDirs = options.piDirs !== undefined
    ? dedupeAbsoluteDirs(options.piDirs, platform)
    : dedupeAbsoluteDirs([path.join(resolvedHome, ".pi", "agent"), ...(envPiDir ? [envPiDir] : [])], platform);

  const agentsRoot = path.join(resolvedHome, ".agents");

  // 1. Clean stale NexBot-managed `nex-open` skills across default & custom roots without touching user files.
  const staleRoots = dedupeAbsoluteDirs(
    [
      agentsRoot,
      path.join(resolvedHome, ".claude"),
      path.join(resolvedHome, ".codex"),
      path.join(resolvedHome, ".gemini", "config"),
      path.join(resolvedHome, ".zcode", "cli"),
      path.join(resolvedHome, ".pi", "agent"),
      ...resolvedClaudeDirs,
      ...resolvedCodexHomes,
      ...resolvedAgyDirs,
      ...resolvedZcodeHomes,
      ...resolvedPiDirs,
    ],
    platform,
  );
  for (const rootDir of staleRoots) {
    try {
      removeStaleNexOpenSkill({ rootDir, home: resolvedHome });
    } catch {
      // Best effort.
    }
  }

  // 2. Install native collaboration skill (`nexbot-team`) in existing trusted personal roots.
  if (isSwitchEnabled(env, "NEXBOT_NATIVE_SKILLS", platform)) {
    const skillRoots = dedupeAbsoluteDirs(
      [agentsRoot, ...resolvedClaudeDirs, ...resolvedCodexHomes, ...resolvedAgyDirs, ...resolvedZcodeHomes, ...resolvedPiDirs],
      platform,
    );
    for (const rootDir of skillRoots) {
      try {
        const removeSkill = installNativeSkill({ rootDir, home: resolvedHome, platform });
        if (removeSkill) cleanup.push(removeSkill);
      } catch {
        // Skip individual root on error without aborting others.
      }
    }
  }

  // 3. Inject `[mcp_servers.nexbot_native]` into existing trusted Codex homes' `config.toml`.
  if (isSwitchEnabled(env, "NEXBOT_NATIVE_CODEX_MCP", platform)) {
    for (const codexHome of resolvedCodexHomes) {
      try {
        const removeMcp = installCodexNativeMcp({ codexHome, home: resolvedHome, node, mcpScript, platform });
        if (removeMcp) cleanup.push(removeMcp);
      } catch {
        // Skip individual Codex home on error.
      }
    }
  }

  // 4. Merge `hooks.UserPromptSubmit` into existing trusted Codex `hooks.json` & Claude `settings.json`.
  const launcherPath = path.join(resolvedHome, ".nexbot", "bin", primaryName);
  if (isSwitchEnabled(env, "NEXBOT_NATIVE_HOOKS", platform)) {
    for (const codexHome of resolvedCodexHomes) {
      try {
        const removeHook = installPromptHook({ configDir: codexHome, home: resolvedHome, engine: "codex", launcherPath, platform });
        if (removeHook) cleanup.push(removeHook);
      } catch {
        // Skip individual Codex home on error.
      }
    }
    for (const claudeDir of resolvedClaudeDirs) {
      try {
        const removeHook = installPromptHook({ configDir: claudeDir, home: resolvedHome, engine: "claude", launcherPath, platform });
        if (removeHook) cleanup.push(removeHook);
      } catch {
        // Skip individual Claude dir on error.
      }
    }
  }

  let cleaned = false;
  return () => {
    if (cleaned) return;
    cleaned = true;

    // If a newer publish in this process superseded us, skip ALL cleanup immediately.
    if (!isActiveLease(endpointLeaseKey, endpointLease, platform)) return;
    releaseInstallationLease(endpointLeaseKey, endpointLease, platform);

    // Cross-process owner check: if another process (e.g. overlapping client update/restart)
    // replaced `native.json` with different credentials, skip ALL cleanup so we never delete
    // launchers, skills, MCP tables, or hooks actively owned by the new process.
    const currentEndpoint = readSafeExistingFile(endpoint, MAX_SMALL_FILE_BYTES);
    if (currentEndpoint.status === "unsafe") return;
    if (currentEndpoint.status === "ok") {
      if (currentEndpoint.content !== credentials) return;
      try {
        unlinkSync(endpoint);
      } catch {
        // The hook server revokes the capability independently of disk cleanup.
      }
    }

    for (const remove of cleanup) {
      try {
        remove();
      } catch {
        // Best effort.
      }
    }
  };
}
