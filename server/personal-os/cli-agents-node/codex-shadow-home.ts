// Codex shadow-home ("authOverlay") layout.
// Lets multiple Codex accounts share session history, sqlite, skills and locks
// from a single shared CODEX_HOME while isolating auth.json and models_cache*.json.
// On Windows without Developer Mode, directory symlinks fall back to junctions
// (no elevation required) and non-core file symlink failures stay local.
import { lstat, mkdir, readdir, readlink, realpath, rmdir, stat, symlink, unlink } from "node:fs/promises";
import path from "node:path";

export interface CodexHomeLayout {
  readonly mode: "direct" | "authOverlay";
  readonly sharedHomePath: string;
  readonly effectiveHomePath: string;
  readonly continuationKey: string;
}

const KNOWN_SHARED_DIRECTORIES = [
  "sessions",
  "archived_sessions",
  "sqlite",
  "shell_snapshots",
  "worktrees",
  "skills",
  "plugins",
  "cache",
  "logs",
  "mcp-oauth-locks",
  "thread-writer-locks",
] as const;
const KNOWN_SHARED_SET = new Set<string>(KNOWN_SHARED_DIRECTORIES.map((d) => d.toLowerCase()));

// Always match private/local/lock names case-insensitively so case-insensitive filesystems
// (Windows NTFS, default macOS APFS) can never symlink AUTH.JSON or Models_Cache.json.
const PRIVATE_ENTRY_NAMES = new Set(["auth.json", "auth.lock", "models_cache.json"]);
const PARTITIONED_MODELS_CACHE_RE = /^models_cache\.[^.]+\.json$/i;
const SHADOW_LOCAL_ENTRY_NAMES = new Set(["log", "memories", "tmp", ".ds_store"]);
const REPLACEABLE_LOCK_ENTRIES = new Set([
  "mcp-oauth-locks",
  "thread-writer-locks",
  ".sqlite-maintenance.lock",
]);
const BUNDLED_MARKETPLACE = "openai-bundled";

function isPrivateEntry(name: string): boolean {
  const lower = name.toLowerCase();
  return PRIVATE_ENTRY_NAMES.has(lower) || PARTITIONED_MODELS_CACHE_RE.test(lower);
}

function isAuthJsonName(name: string): boolean {
  return name.toLowerCase() === "auth.json";
}

function isShadowLocalEntry(name: string): boolean {
  return SHADOW_LOCAL_ENTRY_NAMES.has(name.toLowerCase());
}

function isReplaceableLockEntry(name: string): boolean {
  return REPLACEABLE_LOCK_ENTRIES.has(name.toLowerCase());
}

export class CodexShadowHomeError extends Error {
  constructor(
    readonly code: "path_conflict" | "private_symlink" | "entry_conflict" | "fs_error",
    message: string,
  ) {
    super(message);
  }
}

export function isCaseInsensitivePlatform(platform: NodeJS.Platform): boolean {
  return platform === "win32" || platform === "darwin";
}

export function normalizeFsKey(value: string, platform: NodeJS.Platform): string {
  const api = platform === "win32" ? path.win32 : path.posix;
  let cleaned = value.trim();
  if (platform === "win32") {
    cleaned = cleaned.replace(/^\\\\\?\\UNC\\/i, "\\\\").replace(/^\\\\\?\\/, "");
  }
  const resolved = api.resolve(cleaned).replace(/[\\/]+$/, "");
  return isCaseInsensitivePlatform(platform) ? resolved.toLowerCase() : resolved;
}

function pathsOverlap(a: string, b: string, platform: NodeJS.Platform): boolean {
  const ka = normalizeFsKey(a, platform);
  const kb = normalizeFsKey(b, platform);
  if (ka === kb) return true;
  const sep = platform === "win32" ? "\\" : "/";
  return ka.startsWith(kb + sep) || kb.startsWith(ka + sep);
}

async function canonicalPath(target: string, platform: NodeJS.Platform): Promise<string> {
  try {
    return await realpath(target);
  } catch {
    return (platform === "win32" ? path.win32 : path.posix).resolve(target);
  }
}

export function resolveCodexHomeLayout(input: {
  sharedHome: string;
  shadowHome?: string;
  platform: NodeJS.Platform;
}): CodexHomeLayout {
  const api = input.platform === "win32" ? path.win32 : path.posix;
  const sharedHomePath = api.resolve(input.sharedHome);
  const shadow = input.shadowHome?.trim() ?? "";
  const continuationKey = `codex:home:${normalizeFsKey(sharedHomePath, input.platform)}`;
  if (!shadow) {
    return { mode: "direct", sharedHomePath, effectiveHomePath: sharedHomePath, continuationKey };
  }
  const effectiveHomePath = api.resolve(shadow);
  if (pathsOverlap(sharedHomePath, effectiveHomePath, input.platform)) {
    throw new CodexShadowHomeError("path_conflict", "凭据目录不能与主目录相同或互相包含");
  }
  return { mode: "authOverlay", sharedHomePath, effectiveHomePath, continuationKey };
}

/** Extra `-c` arg so Codex accepts bundled plugins through the shadow home's `.tmp` link. */
export function codexShadowLaunchArgs(layout: CodexHomeLayout, platform: NodeJS.Platform): string[] {
  if (layout.mode !== "authOverlay") return [];
  const api = platform === "win32" ? path.win32 : path.posix;
  const source = api.join(layout.effectiveHomePath, ".tmp", "bundled-marketplaces", BUNDLED_MARKETPLACE);
  return ["-c", `marketplaces.${BUNDLED_MARKETPLACE}.source=${JSON.stringify(source)}`];
}

type LinkState =
  | { kind: "missing" }
  | { kind: "not_symlink"; isDirectory: boolean; isFile: boolean }
  | { kind: "symlink"; target: string };

async function readLinkState(linkPath: string): Promise<LinkState> {
  let info;
  try {
    info = await lstat(linkPath);
  } catch (error) {
    const code = (error as NodeJS.ErrnoException).code;
    if (code === "ENOENT") return { kind: "missing" };
    throw new CodexShadowHomeError("fs_error", "无法读取目录项");
  }
  if (info.isSymbolicLink()) {
    try {
      const target = await readlink(linkPath);
      return { kind: "symlink", target };
    } catch {
      throw new CodexShadowHomeError("fs_error", "无法读取软链接目标");
    }
  }
  return { kind: "not_symlink", isDirectory: info.isDirectory(), isFile: info.isFile() };
}

async function createEntryLink(target: string, link: string, platform: NodeJS.Platform): Promise<void> {
  try {
    await symlink(target, link);
  } catch (error) {
    if (platform !== "win32") throw error;
    const isDir = await stat(target).then((info) => info.isDirectory()).catch(() => false);
    if (!isDir) throw error;
    await symlink(target, link, "junction");
  }
}

async function checkNoAuthSymlink(shadowHome: string, api: typeof path.posix | typeof path.win32): Promise<void> {
  const names = await readdir(shadowHome);
  for (const name of names) {
    if (isAuthJsonName(name)) {
      const st = await readLinkState(api.join(shadowHome, name));
      if (st.kind === "symlink") {
        throw new CodexShadowHomeError("private_symlink", "凭据文件不能是软链接");
      }
    }
  }
}

async function precheckAndRemoveReplaceable(link: string, entry: string, state: LinkState, target: string, platform: NodeJS.Platform): Promise<"skip" | "link"> {
  const api = platform === "win32" ? path.win32 : path.posix;
  if (state.kind === "missing") return "link";
  if (state.kind === "symlink") {
    const resolvedTarget = api.resolve(api.dirname(link), state.target);
    if (normalizeFsKey(resolvedTarget, platform) === normalizeFsKey(target, platform)) return "skip";
    // Remove only the symlink entry itself, never recurse into its target.
    await unlink(link).catch(async () => {
      if (platform === "win32") await rmdir(link);
      else throw new CodexShadowHomeError("fs_error", `无法替换链接：${entry}`);
    });
    return "link";
  }
  if (!isReplaceableLockEntry(entry)) {
    throw new CodexShadowHomeError("entry_conflict", "目录中已有冲突文件，请使用空目录");
  }
  if (state.isDirectory) {
    let children: string[];
    try {
      children = await readdir(link);
    } catch {
      throw new CodexShadowHomeError("entry_conflict", "无法确认锁目录为空，请使用空目录");
    }
    if (children.length > 0) {
      throw new CodexShadowHomeError("entry_conflict", "目录中已有冲突文件，请使用空目录");
    }
    // Non-recursive removal: fails if another process populates the directory concurrently.
    await rmdir(link);
    return "link";
  }
  if (state.isFile) {
    await unlink(link);
    return "link";
  }
  throw new CodexShadowHomeError("entry_conflict", "目录中已有冲突文件，请使用空目录");
}

export async function materializeCodexShadowHome(layout: CodexHomeLayout, platform: NodeJS.Platform): Promise<void> {
  if (layout.mode !== "authOverlay") return;
  if (pathsOverlap(layout.sharedHomePath, layout.effectiveHomePath, platform)) {
    throw new CodexShadowHomeError("path_conflict", "凭据目录不能与主目录相同或互相包含");
  }
  const api = platform === "win32" ? path.win32 : path.posix;
  await mkdir(layout.sharedHomePath, { recursive: true });
  await mkdir(layout.effectiveHomePath, { recursive: true });

  const [realShared, realShadow] = await Promise.all([
    canonicalPath(layout.sharedHomePath, platform),
    canonicalPath(layout.effectiveHomePath, platform),
  ]);
  if (pathsOverlap(realShared, realShadow, platform)) {
    throw new CodexShadowHomeError("path_conflict", "凭据目录与主目录实际路径重叠");
  }

  await Promise.all(
    KNOWN_SHARED_DIRECTORIES.map((dir) => mkdir(api.join(layout.sharedHomePath, dir), { recursive: true })),
  );

  await checkNoAuthSymlink(layout.effectiveHomePath, api);

  const [sharedNames, shadowNames] = await Promise.all([
    readdir(layout.sharedHomePath),
    readdir(layout.effectiveHomePath),
  ]);

  // Remove accidental symlinks to non-auth private entries (e.g. models_cache.json).
  for (const name of shadowNames) {
    if (!isAuthJsonName(name) && isPrivateEntry(name)) {
      const p = api.join(layout.effectiveHomePath, name);
      if ((await readLinkState(p)).kind === "symlink") {
        await unlink(p).catch(() => {});
      }
    }
  }

  const entries = new Map<string, string>();
  for (const dir of KNOWN_SHARED_DIRECTORIES) entries.set(dir.toLowerCase(), dir);
  for (const name of sharedNames) {
    if (!isPrivateEntry(name) && !isShadowLocalEntry(name)) {
      const key = name.toLowerCase();
      if (!entries.has(key)) entries.set(key, name);
    }
  }

  // Pre-check all entries for non-replaceable conflicts before modifying anything.
  const planned: Array<{ entry: string; target: string; link: string; state: LinkState }> = [];
  for (const entry of entries.values()) {
    if (isPrivateEntry(entry)) continue;
    const target = api.join(layout.sharedHomePath, entry);
    const link = api.join(layout.effectiveHomePath, entry);
    const state = await readLinkState(link);
    if (state.kind === "not_symlink" && !isReplaceableLockEntry(entry)) {
      throw new CodexShadowHomeError("entry_conflict", "目录中已有冲突文件，请使用空目录");
    }
    planned.push({ entry, target, link, state });
  }

  for (const { entry, target, link, state } of planned) {
    const action = await precheckAndRemoveReplaceable(link, entry, state, target, platform);
    if (action === "skip") continue;
    try {
      await createEntryLink(target, link, platform);
    } catch {
      // Without Developer Mode on Windows, linking individual files fails; let Codex keep a local copy.
      if (platform === "win32" && !KNOWN_SHARED_SET.has(entry.toLowerCase())) continue;
      throw new CodexShadowHomeError("fs_error", `无法创建共享链接：${entry}`);
    }
  }

  // Re-verify after linking that no auth.json symlink exists.
  await checkNoAuthSymlink(layout.effectiveHomePath, api);
}
