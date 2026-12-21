import { execFile } from "node:child_process";
import path from "node:path";
import { promisify } from "node:util";
import { DaemonError } from "./codex-daemon.ts";

const exec = promisify(execFile);
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const ACK = /^Queued message (\S+) for thread ([\da-f-]+)\.$/i;
// clap may wrap the usage, reorder options or list them only under Options.
// Require the queue command itself and both value-taking flags, not a mention
// of `queue` in another subcommand's help.
export const CODEX_QUEUE_HELP = /^[ \t]*(?:Usage:\s*)?codex(?:\.exe)?\s+queue(?=\s|$)(?=[\s\S]*(?:\s|\[)--thread\s+<THREAD(?:_ID)?>)(?=[\s\S]*(?:\s|\[)--message\s+<(?:TEXT|MESSAGE)>)/im;

export interface CodexQueueTarget {
  file: string;
  home: string;
  threadId: string;
  text: string;
  cwd?: string;
  platform: NodeJS.Platform;
  env?: NodeJS.ProcessEnv;
}

type Run = (file: string, args: string[], options: { cwd?: string; env: NodeJS.ProcessEnv; timeout: number; maxBuffer: number; windowsHide: boolean; shell: false }) => Promise<{ stdout: string }>;
const run: Run = (file, args, options) => exec(file, args, options);

function queueOptions(target: CodexQueueTarget, timeout: number) {
  const env = { ...(target.env ?? process.env) };
  for (const key of Object.keys(env)) if (key.toUpperCase() === "CODEX_HOME") delete env[key];
  env.CODEX_HOME = target.home;
  return { cwd: target.cwd, env, timeout, maxBuffer: 64 * 1024, windowsHide: true, shell: false as const };
}

export async function enqueueCodexText(target: CodexQueueTarget, execute: Run = run, timeout = 8_000): Promise<string> {
  if (!UUID.test(target.threadId) || !target.text || target.text.includes("\0")) throw new DaemonError("invalid", "Codex 队列消息无效");
  // CreateProcess quotes argv in at most 32767 UTF-16 units. Never hand the text to cmd.exe.
  if (target.platform === "win32" && 2 * (target.text.length + target.file.length) + 256 >= 32767) throw new DaemonError("too_large", "消息超出 Codex 队列长度限制");
  try {
    const { stdout } = await execute(target.file, ["queue", "--thread", target.threadId, "--message=" + target.text], queueOptions(target, timeout));
    return stdout;
  } catch {
    // The queue entry can be durable before the command exits or prints its receipt.
    throw new DaemonError("unknown", "Codex 队列的投递结果待确认");
  }
}

/** Older runtimes can store a queue entry without watching for external writers. */
export function canConsumeCodexQueue(version: string | undefined): boolean {
  const parsed = /^(\d+)\.(\d+)\.\d+(?:-[0-9A-Za-z.-]+)?$/.exec(version ?? "");
  if (!parsed) return false;
  const major = Number(parsed[1]), minor = Number(parsed[2]);
  const isPrerelease = (version ?? "").includes("-");
  return major > 0 || minor > 172 || (minor === 172 && !isPrerelease);
}

type QueueFallback = "target" | "probe" | "version" | "unsupported";

export async function tryManagedCodexQueue(target: CodexQueueTarget & { version: string; onFallback?: (reason: QueueFallback) => void }, beforeWrite: () => Promise<number>, execute: Run = run): Promise<boolean> {
  const unavailable = (reason: QueueFallback) => {
    target.onFallback?.(reason);
    return false;
  };
  const paths = target.platform === "win32" ? path.win32 : path.posix;
  if (!UUID.test(target.threadId) || !paths.isAbsolute(target.home) || !paths.isAbsolute(target.file) ||
    (target.platform === "win32" && !target.file.toLowerCase().endsWith(".exe"))) return unavailable("target");
  const options = queueOptions(target, 3_000);
  // A synchronous spawn failure must not leave the other probe outside Promise.all.
  const probe = async (args: string[]) => (await execute(target.file, args, options)).stdout;
  let version: string, help: string;
  try {
    [version, help] = await Promise.all([probe(["--version"]), probe(["queue", "--help"])]);
  } catch { return unavailable("probe"); }
  // The session row can retain the version from the process that created the
  // thread. The installed executable is authoritative for this write. This
  // also lets an upgraded Codex app serve older NexAgent sessions.
  if (!canConsumeCodexQueue(version.trim().replace(/^codex-cli\s+/i, ""))) return unavailable("version");
  if (!CODEX_QUEUE_HELP.test(help)) return unavailable("unsupported");
  const timeout = await beforeWrite();
  const stdout = await enqueueCodexText(target, execute, timeout);
  if (ACK.exec(stdout.trim())?.[2] !== target.threadId) throw new DaemonError("unknown", "Codex 未确认目标会话的队列收件");
  return true;
}
