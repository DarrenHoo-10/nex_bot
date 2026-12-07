import { execFile } from "node:child_process";
import { access, readdir } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { promisify } from "node:util";
import { DaemonError } from "./codex-daemon.ts";
import { cliVersion } from "./launch.ts";
import { CODEX_QUEUE_HELP, enqueueCodexText } from "./codex-native-queue.ts";

const exec = promisify(execFile);
const REFRESH_MS = 60_000;
const VERSION = /^codex-cli (\d+\.\d+\.\d+(?:-[a-zA-Z0-9.-]+)?)$/;
const SEMVER = /^(\d+)\.(\d+)\.(\d+)(?:-([a-zA-Z0-9.-]+))?$/;

export interface DesktopQueueOptions {
  platform: NodeJS.Platform;
  env?: NodeJS.ProcessEnv;
  homedir?: string;
  candidates?: () => Promise<string[]>;
  probe?: (file: string) => Promise<{ version: string; queueSupported: boolean } | null>;
  enqueue?: typeof enqueueCodexText;
}

export function compareCodexVersion(a: string, b: string): number | null {
  const ma = SEMVER.exec(a);
  const mb = SEMVER.exec(b);
  if (!ma || !mb) return null;
  for (let i = 1; i <= 3; i += 1) {
    const diff = Number(ma[i]) - Number(mb[i]);
    if (diff !== 0) return diff;
  }
  const pa = ma[4];
  const pb = mb[4];
  if (!pa && !pb) return 0;
  if (!pa) return 1;
  if (!pb) return -1;
  const ia = pa.split(".");
  const ib = pb.split(".");
  const len = Math.min(ia.length, ib.length);
  for (let i = 0; i < len; i += 1) {
    const sa = ia[i]!;
    const sb = ib[i]!;
    if (sa === sb) continue;
    const na = /^\d+$/.test(sa);
    const nb = /^\d+$/.test(sb);
    if (na && nb) return Number(sa) - Number(sb);
    if (na !== nb) return na ? -1 : 1;
    return sa < sb ? -1 : 1;
  }
  return ia.length - ib.length;
}

async function installedDesktopCodex(options: DesktopQueueOptions): Promise<string[]> {
  if (options.platform === "darwin") {
    const home = options.homedir ?? os.homedir();
    return ["/Applications", path.join(home, "Applications")].flatMap((dir) =>
      ["ChatGPT.app", "Codex.app"].map((app) => path.join(dir, app, "Contents", "Resources", "codex")),
    );
  }
  if (options.platform !== "win32") return [];
  const env = options.env ?? process.env;
  const candidates: string[] = [];
  const powershell = path.win32.join(env.SystemRoot ?? "C:\\Windows", "System32", "WindowsPowerShell", "v1.0", "powershell.exe");
  const script = "Get-AppxPackage -Name 'OpenAI.Codex*' | ForEach-Object { $_.InstallLocation }";
  try {
    const { stdout } = await exec(powershell, ["-NoProfile", "-NonInteractive", "-Command", script], {
      env, timeout: 10_000, windowsHide: true, maxBuffer: 16 * 1024,
    });
    for (const line of stdout.split(/\r?\n/).map((entry) => entry.trim()).filter((entry) => path.win32.isAbsolute(entry))) {
      candidates.push(path.win32.join(line, "app", "resources", "codex.exe"));
      candidates.push(path.win32.join(line, "resources", "codex.exe"));
    }
  } catch {
    // Appx lookup can fail or time out; continue with standard per-user install paths.
  }
  const localAppData = env.LOCALAPPDATA?.trim() || (options.homedir ? path.win32.join(options.homedir, "AppData", "Local") : "");
  if (localAppData) {
    for (const folder of ["Codex", "OpenAI Codex"]) {
      candidates.push(path.win32.join(localAppData, "Programs", folder, "app", "resources", "codex.exe"));
      candidates.push(path.win32.join(localAppData, "Programs", folder, "resources", "codex.exe"));
    }
    try {
      const squirrelRoot = path.win32.join(localAppData, "Codex");
      for (const entry of await readdir(squirrelRoot)) {
        if (!/^app-/i.test(entry)) continue;
        candidates.push(path.win32.join(squirrelRoot, entry, "app", "resources", "codex.exe"));
        candidates.push(path.win32.join(squirrelRoot, entry, "resources", "codex.exe"));
      }
    } catch {
      // No Squirrel install present.
    }
  }
  const seen = new Set<string>();
  return candidates.filter((file) => {
    const key = path.win32.normalize(file).toLowerCase();
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
}

async function probeDesktopCodex(file: string, options: DesktopQueueOptions): Promise<{ version: string; queueSupported: boolean } | null> {
  await access(file);
  const [rawVersion, help] = await Promise.all([
    cliVersion(file, options),
    exec(file, ["queue", "--help"], {
      env: options.env ?? process.env,
      timeout: 3_000,
      windowsHide: true,
      maxBuffer: 64 * 1024,
      shell: false,
    }).then((result) => result.stdout).catch(() => ""),
  ]);
  const version = VERSION.exec(rawVersion ?? "")?.[1];
  if (!version) return null;
  return { version, queueSupported: CODEX_QUEUE_HELP.test(help) };
}

/** Codex Desktop consumes its own message queue. Only dispatch through a
 * queue-capable Desktop runtime that is at least as new as the thread's
 * recorded version (so upgraded Apps keep serving earlier threads, while an
 * older CLI never writes without waking a newer App). */
export class CodexDesktopQueue {
  private paths = new Map<string, string>();
  private refreshAt = 0;
  private refreshing: Promise<void> | undefined;

  constructor(private readonly options: DesktopQueueOptions) {}

  refresh(): Promise<void> {
    if (this.refreshing) return this.refreshing;
    if (Date.now() < this.refreshAt) return Promise.resolve();
    this.refreshing = this.read().finally(() => {
      this.refreshAt = Date.now() + REFRESH_MS;
      this.refreshing = undefined;
    });
    return this.refreshing;
  }

  private async read(): Promise<void> {
    // An unavailable or updated package is picked up on the next refresh.
    const paths = await (this.options.candidates ? this.options.candidates() : installedDesktopCodex(this.options)).catch(() => []);
    const probe = this.options.probe ?? ((file: string) => probeDesktopCodex(file, this.options));
    const versions = await Promise.all(paths.map(async (file) => {
      try {
        const probed = await probe(file);
        return probed?.queueSupported ? [probed.version, file] as const : null;
      } catch {
        return null;
      }
    }));
    this.paths = new Map(versions.filter((entry) => entry !== null));
  }

  private resolve(version: string): string | undefined {
    const exact = this.paths.get(version);
    if (exact) return exact;
    let bestVersion: string | null = null;
    let bestFile: string | undefined;
    for (const [installed, file] of this.paths) {
      const cmp = compareCodexVersion(installed, version);
      if (cmp === null || cmp < 0) continue;
      if (!bestVersion || (compareCodexVersion(installed, bestVersion) ?? 0) > 0) {
        bestVersion = installed;
        bestFile = file;
      }
    }
    return bestFile;
  }

  supports(version: string): boolean {
    return this.resolve(version) !== undefined;
  }

  async send(input: { home: string; threadId: string; version: string; text: string }): Promise<void> {
    const file = this.resolve(input.version);
    if (!file) throw new DaemonError("read_only", "此 Codex App 会话没有匹配的本地版本");
    await (this.options.enqueue ?? enqueueCodexText)({ ...input, file, platform: this.options.platform, env: this.options.env });
  }
}
