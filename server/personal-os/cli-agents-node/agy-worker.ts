import { randomUUID } from "node:crypto";
import { lstatSync } from "node:fs";
import { lstat, mkdir, symlink, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { MAX_SESSIONS } from "../../../shared/cli-agents.ts";
import { workerDirectory } from "./agy-pi-worker-space.ts";
import { AGY_CREDENTIAL_FILES, AGY_UNIFIED_MARKER_FILE, removeDirBestEffort, type AgyTokenFile } from "./agy-profile.ts";
import { isOwnedSafePosixStat, readSafeExistingFile } from "./native-nex-fs.ts";

// AGY stores OAuth files alongside its native history. Give each ACP process a
// disposable app-data directory and project ONLY its history into durable storage.
// Directory junctions work on Windows without file symlink privileges.
const HISTORY = ["brain", "conversations", "annotations", "cache"] as const;
const INDEX = "worker-index.db";

export async function agyWorkerDirectory(dataDir: string, dir: string, create = false) {
  if (!await workerDirectory(dataDir, dir, create)) return false;
  for (const name of HISTORY) {
    const child = path.join(dir, name);
    if (create) await mkdir(child, { recursive: true, mode: 0o700 });
    const info = await lstat(child).catch((error) => {
      if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error;
    });
    if (info && (!info.isDirectory() || !isOwnedSafePosixStat(info))) return false;
  }
  // Never open or update a summary file borrowed from an ordinary profile.
  const db = lstatSync(path.join(dir, "conversation_summaries.db"), { throwIfNoEntry: false });
  if (db && (!db.isFile() || db.nlink !== 1)) return false;
  return true;
}

// A proxy handoff transfers only this random identifier. Never use a path
// from proxy metadata as the target of recursive cleanup.
function tempRoot(id: string): string {
  return path.join(os.tmpdir(), `nexbot-agy-worker-${id}`);
}

export async function removeAgyWorkerProfile(id: string) {
  if (!/^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(id)) return;
  const root = tempRoot(id);
  await removeDirBestEffort(root, AGY_CREDENTIAL_FILES.map(name => path.join(root, "antigravity-cli", name)));
}

export async function createAgyWorkerProfile(dir: string, account: string, token: AgyTokenFile | null) {
  const id = randomUUID();
  const root = tempRoot(id);
  const app = path.join(root, "antigravity-cli");
  await mkdir(root, { mode: 0o700 });
  try {
    await mkdir(app, { mode: 0o700 });
    for (const name of HISTORY) {
      await symlink(path.join(dir, name), path.join(app, name), process.platform === "win32" ? "junction" : "dir");
    }
    // Do not link writable settings or credentials back to the account.
    const settings = readSafeExistingFile(path.join(account, "settings.json"), 4 * 1024 * 1024);
    if (settings.status === "ok") {
      await writeFile(path.join(app, "settings.json"), settings.content, { flag: "wx", mode: 0o600 });
    }
    if (token) await writeFile(path.join(app, token.fileName), token.raw, { flag: "wx", mode: 0o600 });
    // A built-in profile can use the OS keychain and have only the marker.
    if (token?.unified || (!token && (await lstat(path.join(account, AGY_UNIFIED_MARKER_FILE)).catch(() => null))?.isFile())) {
      await writeFile(path.join(app, AGY_UNIFIED_MARKER_FILE), "", { flag: "wx", mode: 0o600 });
    }
    return { id, app };
  } catch (error) {
    await removeAgyWorkerProfile(id);
    throw error;
  }
}

// New AGY releases may publish summaries only in the process-local SQLite
// database. Keep a small independent index for cold discovery without linking
// an open database (and its WAL) across concurrent ACP processes.
function indexFile(dir: string) {
  const file = path.join(dir, INDEX);
  const info = lstatSync(file, { throwIfNoEntry: false });
  if (info && (!info.isFile() || info.nlink !== 1)) throw new Error("Antigravity 工人索引不可用");
  return { file, exists: !!info };
}

export function recordAgyWorker(session: { dir: string; id: string; cwd: string; title: string; at: number }) {
  const db = new DatabaseSync(indexFile(session.dir).file);
  try {
    db.exec("CREATE TABLE IF NOT EXISTS sessions (id TEXT PRIMARY KEY, cwd TEXT, title TEXT, created INTEGER, updated INTEGER)");
    db.prepare(`INSERT INTO sessions VALUES (?, ?, ?, ?, ?) ON CONFLICT(id) DO UPDATE SET
      title = COALESCE(NULLIF(excluded.title, ''), sessions.title), updated = excluded.updated`)
      .run(session.id, session.cwd, session.title, session.at, session.at);
  } finally { db.close(); }
}

export function agyWorkerSummaries(dir: string) {
  const { file, exists } = indexFile(dir);
  if (!exists) return [];
  const db = new DatabaseSync(file, { readOnly: true });
  try {
    return db.prepare(`SELECT id AS conversation_id, json_array(cwd) AS workspace_uris, title,
      strftime('%Y-%m-%dT%H:%M:%fZ', created / 1000.0, 'unixepoch') AS created_time,
      strftime('%Y-%m-%dT%H:%M:%fZ', updated / 1000.0, 'unixepoch') AS last_modified_time
      FROM sessions ORDER BY updated DESC LIMIT ?`).all(MAX_SESSIONS);
  } finally { db.close(); }
}

export function forgetAgyWorker(dir: string, id: string) {
  const { file, exists } = indexFile(dir);
  if (!exists) return;
  const db = new DatabaseSync(file);
  try { db.prepare("DELETE FROM sessions WHERE id = ?").run(id); }
  finally { db.close(); }
}
