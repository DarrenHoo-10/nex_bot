import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import type { CliEngine, CliHarnessUpgradeResult } from "../../../shared/cli-agents.ts";
import { newerVersion } from "../client-updates.ts";
import { defaultRunner, type CommandRunner } from "./liveness.ts";

const release = /^\d{1,8}\.\d{1,8}\.\d{1,8}$/;

/** Unknown versions must not turn into either an upgrade offer or a green check. */
export function harnessUpdateAvailable(current?: string, latest?: string): boolean | undefined {
  if (!current || !latest || !release.test(current) || !release.test(latest)) return undefined;
  return newerVersion(latest, current);
}

async function claudeChannel(env: NodeJS.ProcessEnv): Promise<"stable" | "latest"> {
  const dir = env.CLAUDE_CONFIG_DIR || path.join(os.homedir(), ".claude");
  try {
    const settings = JSON.parse(await readFile(path.join(dir, "settings.json"), "utf8"));
    return settings?.autoUpdatesChannel === "stable" ? "stable" : "latest";
  } catch {
    return "latest";
  }
}

/** Read the same public channels as the native installers. No device details or credentials in the request. */
export async function latestHarnessVersion(engine: CliEngine, env: NodeJS.ProcessEnv, run: CommandRunner = defaultRunner): Promise<string | undefined> {
  try {
    let url: string;
    switch (engine) {
      case "claude":
        url = `https://downloads.claude.ai/claude-code-releases/${await claudeChannel(env)}`;
        break;
      case "codex":
        url = "https://releases.openai.com/codex/channels/latest";
        break;
      case "agy": {
        const osName = process.platform === "win32" ? "windows" : process.platform;
        const arch = process.arch === "x64" ? "amd64" : process.arch;
        const musl = osName === "linux" && (existsSync("/lib/libc.musl-x86_64.so.1") || existsSync("/lib/libc.musl-aarch64.so.1"));
        url = `https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/${osName}_${arch}${musl ? "_musl" : ""}.json`;
        break;
      }
      case "pi":
        url = "https://pi.dev/api/latest-version";
        break;
      default: return undefined;
    }
    const curl = process.platform === "win32" ? path.join(env.SystemRoot || env.SYSTEMROOT || "C:\\Windows", "System32", "curl.exe") : "/usr/bin/curl";
    const { code, stdout } = await run(curl, [
      "-q", "-fsSL", "--proto", "=https", "--proto-redir", "=https", "--max-time", "4", "--max-filesize", "1048576", url,
    ], { env, timeoutMs: 4500 });
    if (code !== 0) return undefined;
    const version = engine === "claude" ? stdout.trim() : engine === "codex"
      ? JSON.parse(stdout).tag_name?.replace(/^rust-v/, "") : JSON.parse(stdout).version;
    return typeof version === "string" && release.test(version) ? version : undefined;
  } catch {
    return undefined;
  }
}

/** A successful process exit does not prove that the executable on PATH was upgraded. */
export function verifyHarnessUpdate(engine: CliEngine, previousVersion?: string, version?: string, latest?: string): CliHarnessUpgradeResult {
  const versions = { engine, ...(previousVersion ? { previousVersion } : {}), ...(version ? { version } : {}) };
  const available = harnessUpdateAvailable(version, latest);
  const advanced = harnessUpdateAvailable(previousVersion, version);
  if (available === true) {
    return { ...versions, ok: false, upgraded: false, error: `当前生效版本仍为 v${version}，未升级至 v${latest}，请检查是否安装了多个版本` };
  }
  if (advanced === true || (available === false && (!previousVersion || previousVersion === version))) {
    return { ...versions, ok: true, upgraded: advanced === true, ...(available === false ? { current: true } : {}) };
  }
  const error = version && version === previousVersion ? "版本未变，无法确认是否已是最新" : "无法确认升级后的版本，请刷新后重试";
  return { ...versions, ok: false, upgraded: false, error };
}
