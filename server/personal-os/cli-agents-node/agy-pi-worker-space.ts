import { createHash } from "node:crypto";
import { lstat, mkdir } from "node:fs/promises";
import path from "node:path";
import { normalizeFsKey } from "./codex-shadow-home.ts";
import { isOwnedSafePosixStat } from "./native-nex-fs.ts";

// Use the same identity as account matching. Never derive a filesystem component
// from a team name, run id, login credential or an untrusted transcript.
export function workerAccountRoot(dataDir: string, engine: "agy" | "pi", account: string, platform: NodeJS.Platform, identity?: string) {
  const key = createHash("sha256").update(JSON.stringify([normalizeFsKey(account, platform), identity])).digest("hex").slice(0, 32);
  const api = platform === "win32" ? path.win32 : path.posix;
  return api.resolve(dataDir, "workers", engine, key);
}

// A junction at any level must not redirect scans or writes to a real profile.
// Discovery is read-only, including on devices which have never hosted workers.
export async function workerDirectory(dataDir: string, dir: string, create = false): Promise<boolean> {
  const relative = path.relative(dataDir, dir);
  const parts = relative.split(path.sep);
  if (parts[0] !== "workers" || path.isAbsolute(relative) || parts.includes("..")) return false;
  let current = path.resolve(dataDir);
  if (create) await mkdir(current, { recursive: true, mode: 0o700 });
  for (const part of parts) {
    current = path.join(current, part);
    if (create) {
      try { await mkdir(current, { mode: 0o700 }); }
      catch (error) { if ((error as NodeJS.ErrnoException).code !== "EEXIST") throw error; }
    }
    try {
      const info = await lstat(current);
      if (!info.isDirectory() || !isOwnedSafePosixStat(info)) return false;
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === "ENOENT") return false;
      throw error;
    }
  }
  return true;
}
