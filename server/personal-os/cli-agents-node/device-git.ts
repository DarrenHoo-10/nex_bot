// Git on the device that owns the repository (workbench plan section 2, P7).
// Core never runs git: the executor answers the `git` op for a session's cwd
// with a status snapshot, and creates an independent worktree for the
// new-session dialog. Every call is `git --no-optional-locks -C <dir>` with an
// argument array. Checkout paths refer to the device's filesystem.
import { createHash } from "node:crypto";
import { execFile } from "node:child_process";
import { existsSync } from "node:fs";
import { lstat, readFile, stat } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import {
  CLI_BRANCH_LIMIT,
  CLI_LIMITS,
  CLI_WORKTREE_LIMIT,
  classifyWorktreePath,
  isAbsoluteCwd,
  isCliBranchName,
  isGitObjectId,
  isSafeCliArg,
  normalizeWorktreePathKey,
} from "../../../shared/cli-agents.ts";
import type { CliGitBranches, CliGitInfo, CliGitWorktree } from "../../../shared/cli-agents.ts";

export interface DeviceGitOptions {
  platform?: NodeJS.Platform;
  env?: NodeJS.ProcessEnv;
  timeoutMs?: number;
  /** test seam */
  run?: (cwd: string, args: string[]) => Promise<string>;
}

const DEFAULT_TIMEOUT = 8000;

function worktreePriority(treePath: string, ownNexbotPrefix: string): number {
  const classification = classifyWorktreePath(treePath);
  if (classification.kind === "tool") return 2;
  if (ownNexbotPrefix) {
    const key = normalizeWorktreePathKey(treePath);
    if (key.startsWith(ownNexbotPrefix) && !key.slice(ownNexbotPrefix.length).includes("/")) {
      return 0;
    }
  }
  return 1;
}

function listedWorktrees(porcelain: string): { worktrees: CliGitWorktree[]; truncated: boolean } {
  const all: CliGitWorktree[] = [];
  for (const record of porcelain.split("\0\0")) {
    const fields = record.split("\0");
    if (!fields[0].startsWith("worktree ") || fields.includes("bare")) continue;
    const checkout = path.normalize(fields[0].slice("worktree ".length));
    if (!isAbsoluteCwd(checkout) || !existsSync(path.join(checkout, ".git"))) continue;
    if (fields.some((field) => field === "prunable" || field.startsWith("prunable "))) continue;
    const prefix = "branch refs/heads/";
    const branch = fields.find((field) => field.startsWith(prefix))?.slice(prefix.length, prefix.length + CLI_LIMITS.gitBranch);
    all.push({ path: checkout, ...(branch ? { branch } : {}) });
  }
  if (all.length <= 1) return { worktrees: all, truncated: false };
  // Keep the main checkout at index 0 (`repoRoot`), then prioritize this repository's
  // direct `.nexbot-worktrees/<repo>/` checkouts over other local trees and tool trees.
  const [main, ...linked] = all;
  const mainKey = normalizeWorktreePathKey(main.path);
  const slash = mainKey.lastIndexOf("/");
  const parent = slash > 0 ? mainKey.slice(0, slash) : "";
  const repo = slash >= 0 ? mainKey.slice(slash + 1) : mainKey;
  const ownNexbotPrefix = repo ? `${parent}/.nexbot-worktrees/${repo}/` : "";
  linked.sort((a, b) => worktreePriority(a.path, ownNexbotPrefix) - worktreePriority(b.path, ownNexbotPrefix));
  const ordered = [main, ...linked];
  const truncated = ordered.length > CLI_WORKTREE_LIMIT;
  return { worktrees: truncated ? ordered.slice(0, CLI_WORKTREE_LIMIT) : ordered, truncated };
}

function sanitizedEnv(options: DeviceGitOptions): NodeJS.ProcessEnv {
  // the same guards the review fixture uses: no user hooks, no system config
  return {
    ...options.env,
    GIT_CONFIG_NOSYSTEM: "1",
  };
}

const GIT_MISSING = "找不到 git";

/** git could not be started at all (not installed or not on PATH), as opposed
 * to git running and refusing. */
function isGitMissing(error: unknown): boolean {
  return (error as { code?: unknown } | null)?.code === "ENOENT";
}

export function gitRunner(options: DeviceGitOptions): (cwd: string, args: string[]) => Promise<string> {
  return (
    options.run ??
    ((cwd, args) =>
      new Promise((resolve, reject) => {
        execFile(
          "git",
          ["--no-optional-locks", "-C", cwd, ...args],
          {
            timeout: options.timeoutMs ?? DEFAULT_TIMEOUT,
            windowsHide: true,
            encoding: "utf8",
            maxBuffer: 4 * 1024 * 1024,
            env: sanitizedEnv(options),
          },
          (error, stdout) => (error ? reject(error) : resolve(String(stdout))),
        );
      }))
  );
}

export class DeviceGit {
  private readonly run: (cwd: string, args: string[]) => Promise<string>;

  constructor(private readonly options: DeviceGitOptions = {}) {
    this.run = gitRunner(options);
  }

  /** The status snapshot of `cwd`, or `source: "none"` when it is not a
   * repository. A failing git answers `source: "failed"` with a short reason. */
  async info(cwd: string, base?: string, fingerprint = false): Promise<CliGitInfo> {
    if (base !== undefined && !isGitObjectId(base)) return { source: "failed", error: "无效的基线提交" };
    let incomplete = false;
    const diff = ["diff", "--no-ext-diff", "--no-textconv", "--no-renames", "--numstat", "-z"];
    const teamFile = (name: string) => /(?:^|\/)\.nex-team\//.test(name);
    const counts = (rows: string) => {
      let added = 0, removed = 0, files = 0;
      for (const line of rows.split("\0")) {
        if (!line || teamFile(line.replace(/^[^\t]*\t[^\t]*\t/, ""))) continue;
        files++;
        const match = /^(\d+)\t(\d+)\t/.exec(line);
        if (!match) { incomplete = true; continue; } // Binary files have no line counts.
        added += Number(match[1]);
        removed += Number(match[2]);
      }
      if (added > 1_000_000 || removed > 1_000_000) incomplete = true;
      return { files, added: Math.min(added, 1_000_000), removed: Math.min(removed, 1_000_000) };
    };
    // git refusing (not a repository, no commits yet) is an answer; git not
    // starting at all is a failure the user can act on
    const soft = (work: Promise<string>): Promise<string> =>
      work.catch((error) => {
        if (isGitMissing(error)) throw error;
        return "";
      });
    try {
      const [head, branch, changes, stats, toplevel, commonDir, committedStats] = await Promise.all([
        soft(this.run(cwd, ["rev-parse", "--short", "HEAD"])),
        soft(this.run(cwd, ["branch", "--show-current"])),
        this.run(cwd, ["status", "--porcelain=v1", "--no-renames", "-z", "--untracked-files=all"]).catch(() => undefined),
        this.run(cwd, [...diff, "HEAD", "--"]).catch(() => undefined),
        soft(this.run(cwd, ["rev-parse", "--show-toplevel"])),
        soft(this.run(cwd, ["rev-parse", "--path-format=absolute", "--git-common-dir"])),
        base ? this.run(cwd, [...diff, base, "HEAD", "--"]).catch(() => undefined) : undefined,
      ]);
      if (!head && !branch) return { source: "none" };
      const rawEntries = changes?.split("\0").filter(Boolean);
      const entries = rawEntries?.filter(entry => !teamFile(entry.slice(3)));
      const work = stats === undefined ? undefined : counts(stats);
      const committed = committedStats === undefined ? undefined : counts(committedStats);
      if (!entries || !work || (base && !committed)) incomplete = true;
      const platform = this.options.platform ?? process.platform;
      const pathApi = platform === "win32" ? path.win32 : path.posix;
      const worktree = toplevel.trim() || cwd;
      let project: string | undefined = toplevel.trim() || undefined;
      const commonRaw = commonDir.trim();
      if (commonRaw) {
        const resolvedCommon = pathApi.isAbsolute(commonRaw) ? pathApi.normalize(commonRaw) : pathApi.resolve(worktree, commonRaw);
        if (/^\.git$/i.test(pathApi.basename(resolvedCommon))) project = pathApi.dirname(resolvedCommon);
      }
      // Only gate transitions request this. Keep patches on the device. Bound untracked probes
      // and never open their contents (a worktree may contain secrets, symlinks or special files).
      let marker: string | undefined;
      if (fingerprint && rawEntries && head) {
        const untracked = rawEntries.filter(e => e.startsWith("?? "));
        if (untracked.length <= 500) {
          try {
            const patch = await this.run(cwd, ["diff", "--binary", "--no-ext-diff", "--no-textconv", "--no-renames", "HEAD", "--"]);
            const digest = createHash("sha256").update(JSON.stringify([head, changes, patch]));
            for (const entry of untracked) {
              const meta = await lstat(pathApi.join(worktree, entry.slice(3)));
              digest.update(JSON.stringify([meta.size, meta.mtimeMs, meta.ctimeMs]));
            }
            marker = digest.digest("hex");
          } catch { /* Older devices and oversized patches fall back to the summary marker. */ }
        }
      }
      return {
        source: "worktree",
        ...(marker && { fingerprint: marker }),
        worktree,
        ...(project ? { project } : {}),
        branch: branch.trim() || "分离 HEAD",
        ...(head ? { head: head.trim() } : {}),
        ...(entries && {
          files: entries.slice(0, 500).map(entry => entry.slice(3)),
          fileStatuses: entries.slice(0, 500).map(entry => ({
            status: entry.slice(0, 2).trim() || "M",
            path: entry.slice(3),
          })),
          fileCount: entries.length,
          untracked: entries.filter(entry => entry.startsWith("?? ")).length,
        }),
        ...(work && { added: work.added, removed: work.removed }),
        ...(committed && { committed }),
        ...(incomplete && { incomplete }),
      };
    } catch (error) {
      return { source: "failed", error: shortReason(error) };
    }
  }

  /** Local branches and working-tree cleanliness of `cwd`, for the new-session options panel. */
  async branches(cwd: string): Promise<CliGitBranches> {
    const soft = (work: Promise<string>): Promise<string> =>
      work.catch((error) => {
        if (isGitMissing(error)) throw error;
        return "";
      });
    try {
      const [inside, currentRaw, refsRaw, statusRaw, treesRaw] = await Promise.all([
        soft(this.run(cwd, ["rev-parse", "--is-inside-work-tree"])),
        soft(this.run(cwd, ["branch", "--show-current"])),
        soft(this.run(cwd, ["for-each-ref", "--sort=-committerdate", "--format=%(refname:short)", "refs/heads"])),
        soft(this.run(cwd, ["status", "--porcelain=v1", "--no-renames", "--untracked-files=all"])),
        soft(this.run(cwd, ["worktree", "list", "--porcelain", "-z"])),
      ]);
      if (inside.trim() !== "true") return { git: false, branches: [] };
      const current = isCliBranchName(currentRaw.trim()) ? currentRaw.trim() : undefined;
      const rawNames = refsRaw.split(/\r?\n/).map((line) => line.trim()).filter(isCliBranchName);
      const ordered: string[] = [];
      const add = (name: string | undefined) => {
        if (name && !ordered.includes(name) && ordered.length < CLI_BRANCH_LIMIT) ordered.push(name);
      };
      if (current && rawNames.includes(current)) add(current);
      for (const preferred of ["main", "master"]) if (rawNames.includes(preferred)) add(preferred);
      for (const name of rawNames) add(name);
      const listed = listedWorktrees(treesRaw);
      return {
        git: true,
        ...(current ? { current } : {}),
        ...(statusRaw.trim() ? { dirty: true } : {}),
        branches: ordered,
        worktrees: listed.worktrees,
        ...(listed.truncated ? { worktreesTruncated: true } : {}),
      };
    } catch {
      return { git: false, branches: [] };
    }
  }

  /** Switches `cwd` to a local branch (or creates & switches with `create: true`).
   * `dirty` decides what happens to uncommitted changes: the default refuses to
   * switch, "discard" wipes them (`reset --hard` + `clean -fd`), "keep" lets git
   * carry them over (it fails on a conflicting change). Already being on `branch`
   * is a no-op either way. */
  async switchBranch(cwd: string, branch: string, dirty?: "discard" | "keep", create = false): Promise<{ ok: true } | { ok: false; error: string }> {
    if (!isCliBranchName(branch) || !isSafeCliArg(branch)) return { ok: false, error: "分支名不合法" };
    if (dirty !== undefined && dirty !== "discard" && dirty !== "keep") return { ok: false, error: "未提交改动处理方式不合法" };
    try {
      const current = (await this.run(cwd, ["branch", "--show-current"]).catch((error) => {
        if (isGitMissing(error)) throw error;
        return "";
      })).trim();
      if (current === branch) return { ok: true };
      const status = await this.run(cwd, ["status", "--porcelain=v1", "--no-renames", "--untracked-files=all"]);
      if (status.trim()) {
        if (dirty === "discard") {
          await this.run(cwd, ["reset", "--hard"]);
          await this.run(cwd, ["clean", "-fd"]);
        } else if (dirty !== "keep") {
          return { ok: false, error: "当前目录有未提交改动，请先提交或改用 Worktree" };
        }
      }
      const exists = await this.run(cwd, ["show-ref", "--verify", "--quiet", `refs/heads/${branch}`]).then(
        () => true,
        (error) => {
          if (isGitMissing(error)) throw error;
          return false;
        },
      );
      if (!exists) {
        if (!create) return { ok: false, error: `找不到本地分支 ${branch}` };
        await this.run(cwd, ["switch", "-c", branch]);
        return { ok: true };
      }
      await this.run(cwd, ["switch", branch]);
      return { ok: true };
    } catch (error) {
      const stderr = typeof (error as { stderr?: unknown } | null)?.stderr === "string" ? (error as { stderr: string }).stderr : "";
      const detail = `${error instanceof Error ? error.message : String(error)}\n${stderr}`;
      if (/already (?:used by worktree|checked out at)/i.test(detail)) {
        return { ok: false, error: `分支 ${branch} 已在其他工作树中检出，请改用其他分支或新建 Worktree` };
      }
      if (dirty === "keep" && /would be overwritten|local changes|conflict/i.test(detail)) {
        return { ok: false, error: "未提交改动与目标分支冲突，请提交、丢弃或改用 Worktree" };
      }
      return { ok: false, error: shortReason(error) };
    }
  }

  /** Creates an independent worktree of the repository at `repoCwd`, deduped
   * by requestId: a retry returns the tree the first attempt built. The trees
   * live next to the repository under `.nexbot-worktrees/<repo>/`. */
  async worktree(repoCwd: string, branch: string, requestId: string, options: { platform?: NodeJS.Platform; baseBranch?: string } = {}): Promise<CliGitInfo> {
    const pathApi = (options.platform ?? this.options.platform ?? process.platform) === "win32" ? path.win32 : path.posix;
    if (!isCliBranchName(branch) || !isSafeCliArg(branch)) return { source: "failed", error: "分支名不合法" };
    if (options.baseBranch !== undefined && (!isCliBranchName(options.baseBranch) || !isSafeCliArg(options.baseBranch))) {
      return { source: "failed", error: "基准分支名不合法" };
    }
    if (!/^[A-Za-z0-9-]{8,64}$/.test(requestId)) return { source: "failed", error: "创建请求无效" };
    const base = pathApi.join(pathApi.dirname(repoCwd), ".nexbot-worktrees", pathApi.basename(repoCwd));
    const slug = branch.replace(/[^a-zA-Z0-9._-]/g, "-").slice(0, 60);
    const target = pathApi.join(base, `${slug}-${requestId.slice(0, 8)}`);
    try {
      // an explicitly chosen base branch wins; the default is the repository's
      // own main branch (never a feature HEAD): HEAD only where main is absent
      const startPoint = options.baseBranch
        ? `refs/heads/${options.baseBranch}`
        : (await this.run(repoCwd, ["show-ref", "--verify", "--quiet", "refs/heads/main"]).then(
            () => "refs/heads/main",
            (error) => {
              if (isGitMissing(error)) throw error;
              return "HEAD";
            },
          ));
      if (!existsSync(target)) {
        try {
          // -b: the branch must not exist yet; a taken name is retried with it
          await this.run(repoCwd, ["worktree", "add", "-b", branch, target, startPoint]);
        } catch {
          if (options.baseBranch) {
            const baseExists = await this.run(repoCwd, ["show-ref", "--verify", "--quiet", startPoint]).then(
              () => true,
              (error) => {
                if (isGitMissing(error)) throw error;
                return false;
              },
            );
            if (!baseExists) return { source: "failed", error: `找不到基准分支 ${options.baseBranch}` };
          }
          // the branch already exists (a retry with a new requestId): git
          // refuses to check a branch out twice, so the tree attaches detached
          await this.run(repoCwd, ["worktree", "add", "--detach", target, branch]);
        }
      }
      return await this.info(target);
    } catch (error) {
      return { source: "failed", error: shortReason(error) };
    }
  }
}

const ROOT_TTL_MS = 10 * 60_000;
/** a miss (not a repository, directory gone, git missing) is looked at again sooner */
const ROOT_MISS_TTL_MS = 2 * 60_000;
const ROOT_CACHE_MAX = 2000;
const ROOT_PARALLEL = 8;
/** how many folders up a lookup walks before it gives up */
const ROOT_MAX_DEPTH = 64;

export interface RepoRootsOptions {
  platform?: NodeJS.Platform;
  now?: () => number;
  /** the user's home folder: it, and any folder above it, is no project */
  home?: string;
}

/** The main-worktree path of the repository a directory belongs to, for grouping
 * sessions by project (a linked worktree such as `.claude/worktrees/<name>`
 * reports the checkout it was made from). It reads the repository's own files and
 * runs no git: the nearest `.git` going up from the directory is either the main
 * checkout's folder, or a linked worktree's file whose `gitdir` (and that folder's
 * `commondir`) leads back to the main checkout's `.git`; a submodule's file leads
 * elsewhere, and its own folder is the project. The home folder, or one above it,
 * is no project. Answers are cached per directory. */
/** What discovery needs of a repository-root lookup (a fake in tests). */
export interface RepoRootLookup {
  peek(cwd: string): string | null | undefined;
  warm(cwds: Iterable<string>): Promise<void>;
}

export class RepoRoots implements RepoRootLookup {
  private readonly cache = new Map<string, { root: string | null; at: number }>();
  private readonly inflight = new Map<string, Promise<string | null>>();

  constructor(private readonly options: RepoRootsOptions = {}) {}

  private now(): number {
    return (this.options.now ?? Date.now)();
  }

  /** The cached answer: a path, null for a known miss, undefined when never asked or expired. */
  peek(cwd: string): string | null | undefined {
    const hit = this.cache.get(cwd);
    if (!hit) return undefined;
    return this.now() - hit.at < (hit.root ? ROOT_TTL_MS : ROOT_MISS_TTL_MS) ? hit.root : undefined;
  }

  /** Resolves every directory that has no fresh answer, a few at a time. Never rejects. */
  async warm(cwds: Iterable<string>): Promise<void> {
    const todo = [...new Set(cwds)].filter((cwd) => cwd && this.peek(cwd) === undefined);
    for (let i = 0; i < todo.length; i += ROOT_PARALLEL) {
      await Promise.all(todo.slice(i, i + ROOT_PARALLEL).map((cwd) => this.resolve(cwd)));
    }
  }

  /** The repository root of `cwd`, or null. Never rejects. */
  resolve(cwd: string): Promise<string | null> {
    const fresh = this.peek(cwd);
    if (fresh !== undefined) return Promise.resolve(fresh);
    const pending = this.inflight.get(cwd);
    if (pending) return pending;
    const work = this.lookup(cwd)
      .catch(() => null)
      .then((root) => {
        if (this.cache.size >= ROOT_CACHE_MAX) this.cache.delete(this.cache.keys().next().value as string);
        this.cache.set(cwd, { root, at: this.now() });
        return root;
      })
      .finally(() => this.inflight.delete(cwd));
    this.inflight.set(cwd, work);
    return work;
  }

  private async lookup(cwd: string): Promise<string | null> {
    const platform = this.options.platform ?? process.platform;
    const pathApi = platform === "win32" ? path.win32 : path.posix;
    const bare = cwd.replace(/^\\\\\?\\(?!UNC\\)/i, "");
    if (!bare || !pathApi.isAbsolute(bare)) return null;
    let dir = pathApi.normalize(bare);
    for (let depth = 0; depth < ROOT_MAX_DEPTH; depth++) {
      const dotGit = pathApi.join(dir, ".git");
      const info = await stat(dotGit).catch(() => null);
      if (info?.isDirectory()) return this.project(dir, pathApi);
      if (info?.isFile()) {
        const pointer = /^gitdir:\s*(.+?)\s*$/m.exec(await readFile(dotGit, "utf8").catch(() => ""));
        if (pointer) {
          const gitdir = pathApi.resolve(dir, pointer[1]);
          const commondir = (await readFile(pathApi.join(gitdir, "commondir"), "utf8").catch(() => "")).trim();
          if (commondir) {
            const common = pathApi.resolve(gitdir, commondir);
            if (/^\.git$/i.test(pathApi.basename(common))) return this.project(pathApi.dirname(common), pathApi);
          }
        }
        // a submodule, or a layout this does not know: its own folder is the project
        return this.project(dir, pathApi);
      }
      const parent = pathApi.dirname(dir);
      if (parent === dir) return null;
      dir = parent;
    }
    return null;
  }

  /** `root`, unless it is the home folder or one above it. */
  private project(root: string, pathApi: typeof path.posix): string | null {
    const home = pathApi.normalize(this.options.home ?? os.homedir());
    const fold = (value: string) => (pathApi === path.win32 ? value.toLowerCase() : value);
    const relative = pathApi.relative(fold(root), fold(home));
    // home is root itself or inside it
    if (relative === "" || (!relative.startsWith("..") && !pathApi.isAbsolute(relative))) return null;
    return root;
  }
}

function shortReason(error: unknown): string {
  if (isGitMissing(error)) return GIT_MISSING;
  const message = error instanceof Error ? error.message : String(error);
  const first = message.split(/\r?\n/).find((line) => line.trim());
  return (first ?? "git 执行失败").slice(0, 200);
}
