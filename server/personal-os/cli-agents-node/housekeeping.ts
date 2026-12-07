// Device-side disk housekeeping for Agent mode: attachment copies left in the
// temp folder and NexBot-created git worktrees that are finished with.
// Everything here is conservative: a worktree is only removed when git itself
// agrees (no --force), its HEAD is already merged into the default branch and
// nothing has touched it for two weeks. Errors are swallowed per entry.
import { execFile } from "node:child_process";
import { lstat, readdir, realpath, rm, stat } from "node:fs/promises";
import os from "node:os";
import path from "node:path";

const DAY = 24 * 60 * 60 * 1000;
export const ATTACHMENT_MAX_AGE_MS = 7 * DAY;
export const WORKTREE_MIN_AGE_MS = 14 * DAY;
/** The folder next to a repository that `DeviceGit.worktree` creates trees in. */
export const WORKTREES_DIR = ".nexbot-worktrees";
/** Subfolders of the attachment folder that hold their own dated entries. */
const ATTACHMENT_GROUPS = new Set(["agy-videos", "zcode-videos"]);

export interface HousekeepingSessionRow {
  cwd: string;
  state: string;
  lastActivityAt: number;
  archived?: boolean;
}

export type GitRunner = (cwd: string, args: string[]) => Promise<string>;

function defaultGit(env?: NodeJS.ProcessEnv): GitRunner {
  return (cwd, args) =>
    new Promise((resolve, reject) => {
      execFile(
        "git",
        ["--no-optional-locks", "-C", cwd, ...args],
        { timeout: 30_000, windowsHide: true, encoding: "utf8", maxBuffer: 1024 * 1024, env: { ...(env ?? process.env), GIT_CONFIG_NOSYSTEM: "1" } },
        (error, stdout) => (error ? reject(error) : resolve(String(stdout))),
      );
    });
}

async function removeIfOlder(target: string, cutoff: number): Promise<boolean> {
  try {
    const info = await lstat(target);
    if (info.mtimeMs >= cutoff) return false;
    await rm(target, { recursive: true, force: true });
    return true;
  } catch {
    return false;
  }
}

/** Deletes attachment copies under `<tmpdir>/nexbot-attachments` (and its video
 * subfolders) last modified more than `maxAgeMs` ago. Returns the removed paths. */
export async function cleanTempAttachments(options: { tmpdir?: string; now?: number; maxAgeMs?: number } = {}): Promise<string[]> {
  const root = path.join(options.tmpdir ?? os.tmpdir(), "nexbot-attachments");
  const cutoff = (options.now ?? Date.now()) - (options.maxAgeMs ?? ATTACHMENT_MAX_AGE_MS);
  const removed: string[] = [];
  let entries: string[];
  try {
    entries = await readdir(root);
  } catch {
    return removed;
  }
  for (const name of entries) {
    const target = path.join(root, name);
    if (ATTACHMENT_GROUPS.has(name)) {
      let inner: string[] = [];
      try {
        inner = await readdir(target);
      } catch {
        continue;
      }
      for (const child of inner) {
        const file = path.join(target, child);
        if (await removeIfOlder(file, cutoff)) removed.push(file);
      }
      continue;
    }
    if (await removeIfOlder(target, cutoff)) removed.push(target);
  }
  return removed;
}

function normalized(dir: string, platform: NodeJS.Platform): string {
  const api = platform === "win32" ? path.win32 : path.posix;
  const resolved = api.resolve(dir).replace(/[\\/]+$/, "");
  return platform === "win32" ? resolved.toLowerCase() : resolved;
}

function inside(child: string, parent: string, platform: NodeJS.Platform): boolean {
  const sep = platform === "win32" ? "\\" : "/";
  return child === parent || child.startsWith(parent + sep);
}

/** `<parent>/.nexbot-worktrees/<repo>` folders that the given session folders live in. */
export function worktreeBases(rows: HousekeepingSessionRow[], platform: NodeJS.Platform = process.platform): string[] {
  const api = platform === "win32" ? path.win32 : path.posix;
  const bases = new Map<string, string>();
  for (const row of rows) {
    if (!row.cwd) continue;
    const parts = api.resolve(row.cwd).split(/[\\/]+/);
    const at = parts.findIndex((part) => part === WORKTREES_DIR);
    if (at < 1 || at + 1 >= parts.length) continue;
    const base = parts.slice(0, at + 2).join(platform === "win32" ? "\\" : "/");
    bases.set(normalized(base, platform), base);
  }
  return [...bases.values()];
}

export interface WorktreePruneResult {
  removed: string[];
  skipped: Array<{ dir: string; reason: string }>;
}

/**
 * Removes finished NexBot worktrees under the `.nexbot-worktrees/<repo>` folders
 * the sessions point into. A tree stays when a session that is open, unarchived
 * or active in the last `minAgeMs` lives inside it, when the folder, its HEAD
 * commit or its index changed within `minAgeMs`, when it holds a link at the top
 * level, when HEAD is not merged into the default branch, or when git refuses a
 * plain `worktree remove` (uncommitted or untracked files). Its branch is then
 * deleted with `branch -d`, which git refuses for unmerged work.
 */
export async function pruneWorktrees(options: {
  rows: HousekeepingSessionRow[];
  now?: number;
  minAgeMs?: number;
  platform?: NodeJS.Platform;
  git?: GitRunner;
  env?: NodeJS.ProcessEnv;
  /** extra base folders to look in besides those the rows point into */
  bases?: string[];
}): Promise<WorktreePruneResult> {
  const platform = options.platform ?? process.platform;
  const now = options.now ?? Date.now();
  const minAge = options.minAgeMs ?? WORKTREE_MIN_AGE_MS;
  const cutoff = now - minAge;
  const git = options.git ?? defaultGit(options.env);
  const result: WorktreePruneResult = { removed: [], skipped: [] };
  const keep = options.rows
    .filter((row) => row.cwd && (row.state !== "stopped" || !row.archived || row.lastActivityAt >= cutoff))
    .map((row) => normalized(row.cwd, platform));
  const bases = [...worktreeBases(options.rows, platform), ...(options.bases ?? [])];
  const seen = new Set<string>();
  for (const base of bases) {
    let names: string[];
    try {
      names = await readdir(base);
    } catch {
      continue;
    }
    for (const name of names) {
      const dir = path.join(base, name);
      const key = normalized(dir, platform);
      if (seen.has(key)) continue;
      seen.add(key);
      const reason = await pruneOne(dir, key, { keep, cutoff, platform, git });
      if (reason) result.skipped.push({ dir, reason });
      else result.removed.push(dir);
    }
  }
  return result;
}

async function pruneOne(
  dir: string,
  key: string,
  context: { keep: string[]; cutoff: number; platform: NodeJS.Platform; git: GitRunner },
): Promise<string | null> {
  const { keep, cutoff, platform, git } = context;
  // a short (8.3) or linked spelling of the same folder must still match
  const real = normalized(await realpath(dir).catch(() => dir), platform);
  if (keep.some((cwd) => inside(cwd, key, platform) || inside(cwd, real, platform))) return "in_use";
  try {
    const info = await lstat(dir);
    if (!info.isDirectory()) return "not_a_tree";
    if (info.mtimeMs >= cutoff) return "recent";
    // a junction or symlink (a shared node_modules, say) must never be followed by a recursive delete
    for (const entry of await readdir(dir, { withFileTypes: true })) {
      if (entry.isSymbolicLink()) return "has_link";
    }
  } catch {
    return "unreadable";
  }
  let top: string;
  let common: string;
  try {
    top = (await git(dir, ["rev-parse", "--show-toplevel"])).trim();
    common = (await git(dir, ["rev-parse", "--path-format=absolute", "--git-common-dir"])).trim();
  } catch {
    return "not_a_tree";
  }
  // only the root of a linked worktree, never the main checkout or a plain folder
  const same = async (other: string) => normalized(await realpath(other).catch(() => other), platform) === real;
  if (!(await same(top))) return "not_a_tree";
  const mainRepo = path.dirname(common);
  if (await same(mainRepo)) return "not_a_tree";
  try {
    const headAt = Number((await git(dir, ["log", "-1", "--format=%ct", "HEAD"])).trim()) * 1000;
    if (!Number.isFinite(headAt) || headAt >= cutoff) return "recent";
    const gitDir = (await git(dir, ["rev-parse", "--path-format=absolute", "--git-dir"])).trim();
    const index = await stat(path.join(gitDir, "index")).catch(() => null);
    if (index && index.mtimeMs >= cutoff) return "recent";
  } catch {
    return "recent";
  }
  if (!(await mergedIntoDefault(dir, git))) return "unmerged";
  const branch = await git(dir, ["symbolic-ref", "--quiet", "--short", "HEAD"]).then((out) => out.trim(), () => "");
  try {
    await git(mainRepo, ["worktree", "remove", dir]);
  } catch {
    return "dirty";
  }
  if (branch) await git(mainRepo, ["branch", "-d", branch]).catch(() => undefined);
  return null;
}

/** Whether HEAD is already contained in origin's default branch, main or master. */
async function mergedIntoDefault(dir: string, git: GitRunner): Promise<boolean> {
  const refs: string[] = [];
  const remoteHead = await git(dir, ["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"]).then((out) => out.trim(), () => "");
  if (remoteHead) refs.push(remoteHead);
  refs.push("refs/heads/main", "refs/heads/master");
  for (const ref of refs) {
    const exists = await git(dir, ["show-ref", "--verify", "--quiet", ref]).then(() => true, () => false);
    if (!exists) continue;
    const merged = await git(dir, ["merge-base", "--is-ancestor", "HEAD", ref]).then(() => true, () => false);
    if (merged) return true;
  }
  return false;
}
