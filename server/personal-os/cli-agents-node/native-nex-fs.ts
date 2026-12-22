// Filesystem security, trust validation, conflict-aware atomic writes, and
// in-process lease / restoration-snapshot tracking for `native-nex.ts`.
import { isUtf8 } from "node:buffer";
import { randomUUID } from "node:crypto";
import {
  closeSync,
  constants,
  existsSync,
  fchmodSync,
  fstatSync,
  fsyncSync,
  lstatSync,
  mkdirSync,
  openSync,
  readFileSync,
  rmdirSync,
  unlinkSync,
  writeFileSync,
  type Stats,
} from "node:fs";
import path from "node:path";
import { renameWithRetry } from "../../atomic.ts";

export const MAX_CONFIG_FILE_BYTES = 1024 * 1024;
export const MAX_SMALL_FILE_BYTES = 16 * 1024;

const MAX_ATOMIC_RETRIES = 3;
const MACOS_SYSTEM_SYMLINKS = new Set(["/var", "/tmp", "/etc"]);
const POSIX_SYSTEM_ROOTS = new Set(["/etc", "/usr", "/bin", "/sbin", "/lib", "/lib64", "/opt", "/system", "/library", "/proc", "/sys", "/dev"]);
const WINDOWS_SYSTEM_ROOTS = new Set(["windows", "program files", "program files (x86)", "programdata"]);

/** In-process active lease registry keyed by canonical normalized path. */
const activeLeases = new Map<string, symbol>();

/** In-memory original-file snapshot registry (never written to disk) so cleanup can
 * restore the exact pre-install bytes across uninterrupted relink cycles without ever
 * leaking stale baselines across user edits or new owners. */
export interface FileRestorationSnapshot {
  owner: symbol;
  existedBefore: boolean;
  originalContent: string;
  writtenContent: string;
  hadHooksObject?: boolean;
  hadUpsArray?: boolean;
}
const restorationSnapshots = new Map<string, FileRestorationSnapshot>();

export function normalizeFsPathKey(target: string, platform: NodeJS.Platform = process.platform): string {
  const api = platform === "win32" ? path.win32 : path.posix;
  const resolved = api.resolve(target.trim()).replace(/[\\/]+$/, "");
  return platform === "win32" || platform === "darwin" ? resolved.toLowerCase() : resolved;
}

export function claimInstallationLease(target: string, platform: NodeJS.Platform = process.platform): symbol {
  const key = normalizeFsPathKey(target, platform);
  const lease = Symbol(key);
  activeLeases.set(key, lease);
  return lease;
}

export function isActiveLease(target: string, lease: symbol, platform: NodeJS.Platform = process.platform): boolean {
  return activeLeases.get(normalizeFsPathKey(target, platform)) === lease;
}

export function releaseInstallationLease(target: string, lease: symbol, platform: NodeJS.Platform = process.platform): boolean {
  const key = normalizeFsPathKey(target, platform);
  if (activeLeases.get(key) !== lease) return false;
  activeLeases.delete(key);
  return true;
}

export function getRestorationSnapshot(file: string, platform: NodeJS.Platform = process.platform): FileRestorationSnapshot | undefined {
  return restorationSnapshots.get(normalizeFsPathKey(file, platform));
}

/** Records a new restoration snapshot after writing. Inherits the prior snapshot ONLY when
 * the pre-write file bytes matched the prior write verbatim (uninterrupted relink); otherwise
 * uses `cleanBaseline` (which must already exclude any previously crashed NexBot entry). */
export function recordRestorationSnapshot(
  file: string,
  input: {
    owner: symbol;
    existedBefore: boolean;
    beforeWriteContent: string;
    cleanBaseline: string | null;
    writtenContent: string;
    hadHooksObject?: boolean;
    hadUpsArray?: boolean;
  },
  platform: NodeJS.Platform = process.platform,
): void {
  const key = normalizeFsPathKey(file, platform);
  const prev = restorationSnapshots.get(key);
  if (prev && input.existedBefore && input.beforeWriteContent === prev.writtenContent) {
    restorationSnapshots.set(key, {
      ...prev,
      owner: input.owner,
      writtenContent: input.writtenContent,
    });
    return;
  }
  if (input.cleanBaseline === null) {
    restorationSnapshots.delete(key);
    return;
  }
  restorationSnapshots.set(key, {
    owner: input.owner,
    existedBefore: input.existedBefore,
    originalContent: input.cleanBaseline,
    writtenContent: input.writtenContent,
    ...(input.hadHooksObject !== undefined ? { hadHooksObject: input.hadHooksObject } : {}),
    ...(input.hadUpsArray !== undefined ? { hadUpsArray: input.hadUpsArray } : {}),
  });
}

/** Transfers snapshot ownership on an idempotent no-op relink only if disk still matches
 * the snapshot's written bytes; drops any stale snapshot otherwise. */
export function adoptRestorationSnapshot(
  file: string,
  owner: symbol,
  currentContent: string,
  platform: NodeJS.Platform = process.platform,
): void {
  const key = normalizeFsPathKey(file, platform);
  const prev = restorationSnapshots.get(key);
  if (!prev) return;
  if (prev.writtenContent === currentContent) {
    restorationSnapshots.set(key, { ...prev, owner });
  } else {
    restorationSnapshots.delete(key);
  }
}

/** Releases the stored snapshot only when still owned by `owner` (never clears a new owner's snapshot). */
export function clearRestorationSnapshot(
  file: string,
  owner: symbol,
  platform: NodeJS.Platform = process.platform,
): void {
  const key = normalizeFsPathKey(file, platform);
  if (restorationSnapshots.get(key)?.owner === owner) {
    restorationSnapshots.delete(key);
  }
}

export function hasForbiddenPathChars(value: string): boolean {
  return !value || value.includes("\0") || value.includes("\r") || value.includes("\n");
}

/** Rejects relative paths, Windows drive-relative paths (`\foo`, `C:foo`), and UNC/device paths. */
export function isStrictAbsolutePath(value: string, hostPlatform: NodeJS.Platform = process.platform): boolean {
  if (hasForbiddenPathChars(value)) return false;
  if (value.startsWith("\\\\") || value.startsWith("//")) return false;
  if (hostPlatform === "win32") {
    return /^[A-Za-z]:[\\/]/.test(value);
  }
  return value.startsWith("/");
}

function isInsideHostPath(root: string, candidate: string): boolean {
  const fold = (p: string) => (process.platform === "win32" || process.platform === "darwin" ? p.toLowerCase() : p);
  const rel = path.relative(fold(path.resolve(root)), fold(path.resolve(candidate)));
  return rel === "" || (!rel.startsWith("..") && !path.isAbsolute(rel));
}

function sameHostPath(a: string, b: string): boolean {
  const fold = (p: string) => (process.platform === "win32" || process.platform === "darwin" ? p.toLowerCase() : p);
  return fold(path.resolve(a)).replace(/[\\/]+$/, "") === fold(path.resolve(b)).replace(/[\\/]+$/, "");
}

function isSystemDirectory(resolved: string): boolean {
  const parsed = path.parse(resolved);
  if (sameHostPath(resolved, parsed.root)) return true;
  const rel = path.relative(parsed.root, resolved);
  const firstSegment = rel.split(/[\\/]/)[0]?.toLowerCase() ?? "";
  if (!firstSegment) return true;
  if (process.platform === "win32") {
    return WINDOWS_SYSTEM_ROOTS.has(firstSegment);
  }
  return POSIX_SYSTEM_ROOTS.has(`/${firstSegment}`);
}

function isOtherUserHome(resolved: string, home: string): boolean {
  const resolvedHome = path.resolve(home);
  if (isInsideHostPath(resolvedHome, resolved)) return false;
  const homeParent = path.dirname(resolvedHome);
  if (!homeParent || sameHostPath(homeParent, resolvedHome)) return false;
  const parentName = path.basename(homeParent).toLowerCase();
  if (parentName !== "users" && parentName !== "home") return false;
  if (!isInsideHostPath(homeParent, resolved)) return false;
  const rel = path.relative(homeParent, resolved);
  const first = rel.split(/[\\/]/)[0];
  if (!first || first === "." || first === "..") return false;
  const fold = (s: string) => (process.platform === "win32" || process.platform === "darwin" ? s.toLowerCase() : s);
  return fold(first) !== fold(path.basename(resolvedHome));
}

/** Rejects untrusted project-level configs (e.g., `<repo>/.codex` or `<repo>/.claude`)
 * while allowing canonical personal dotfiles directly inside `home` and non-repo custom dirs. */
function isInsideGitRepoOutsideCanonicalHome(resolved: string, home: string): boolean {
  const resolvedHome = path.resolve(home);
  const canonicalRoots = [
    path.join(resolvedHome, ".agents"),
    path.join(resolvedHome, ".claude"),
    path.join(resolvedHome, ".codex"),
    path.join(resolvedHome, ".gemini", "config"),
    path.join(resolvedHome, ".zcode", "cli"),
  ];
  if (canonicalRoots.some((root) => sameHostPath(resolved, root))) return false;

  let cur = resolved;
  while (true) {
    if (sameHostPath(cur, resolvedHome)) return false;
    try {
      lstatSync(path.join(cur, ".git"));
      return true;
    } catch {
      // no .git at this level
    }
    const parent = path.dirname(cur);
    if (!parent || parent === cur) return false;
    cur = parent;
  }
}

export function isOwnedSafePosixStat(stat: Stats): boolean {
  if (process.platform === "win32" || typeof process.getuid !== "function") return true;
  return stat.uid === process.getuid() && (stat.mode & 0o022) === 0;
}

/** Verifies that no component along `targetPath` is a symlink (except macOS root-owned
 * system aliases `/var`, `/tmp`, `/etc`) and no ancestor directory is unsticky world-writable. */
export function isSafePathNoSymlinks(
  targetPath: string,
  options: { allowMissingLeaf?: boolean } = {},
): boolean {
  if (!isStrictAbsolutePath(targetPath)) return false;
  const resolved = path.resolve(targetPath);
  const parsed = path.parse(resolved);
  const rest = path.relative(parsed.root, resolved);
  const parts = rest ? rest.split(/[\\/]/).filter(Boolean) : [];

  let cur = parsed.root;
  for (let i = 0; i < parts.length; i += 1) {
    cur = path.join(cur, parts[i]!);
    const isLeaf = i === parts.length - 1;
    let st: Stats;
    try {
      st = lstatSync(cur);
    } catch (error) {
      if (isLeaf && options.allowMissingLeaf && (error as NodeJS.ErrnoException).code === "ENOENT") {
        return true;
      }
      return false;
    }
    if (st.isSymbolicLink()) {
      const allowedMacAlias =
        process.platform === "darwin" &&
        !isLeaf &&
        MACOS_SYSTEM_SYMLINKS.has(cur) &&
        typeof process.getuid === "function" &&
        st.uid === 0;
      if (!allowedMacAlias) return false;
      continue;
    }
    if (!isLeaf) {
      if (!st.isDirectory()) return false;
      if (process.platform !== "win32" && (st.mode & 0o002) !== 0 && (st.mode & 0o1000) === 0) {
        return false;
      }
    }
  }
  return true;
}

/** Checks that `dir` is an existing, real, non-symlink directory owned by the current user
 * with safe permissions (not group/world-writable). */
export function isSafeExistingDir(dir: string): boolean {
  if (!isSafePathNoSymlinks(dir)) return false;
  try {
    const st = lstatSync(path.resolve(dir));
    return !st.isSymbolicLink() && st.isDirectory() && isOwnedSafePosixStat(st);
  } catch {
    return false;
  }
}

/** Checks that `dir` is an existing, trusted personal harness config root (strictly absolute,
 * never a symlink, never inside a git repo, never another OS user's home, never a system dir,
 * and owned by the current user with safe permissions). */
export function isTrustedUserConfigDir(dir: string, home: string): boolean {
  if (!isStrictAbsolutePath(dir)) return false;
  const resolved = path.resolve(dir);
  if (isSystemDirectory(resolved)) return false;
  if (isOtherUserHome(resolved, home)) return false;
  if (isInsideGitRepoOutsideCanonicalHome(resolved, home)) return false;
  return isSafeExistingDir(resolved);
}

/** Creates missing subdirectories inside an already-trusted `baseDir`, refusing symlinks and
 * unsafe permissions at every step. Returns newly created directories (outermost first). */
export function ensureSafeSubdirs(
  baseDir: string,
  parts: readonly string[],
): { ok: true; dir: string; createdDirs: string[] } | { ok: false } {
  if (!isSafeExistingDir(baseDir)) return { ok: false };
  let dir = path.resolve(baseDir);
  const createdDirs: string[] = [];
  for (const part of parts) {
    if (!part || part === "." || part === ".." || part.includes("/") || part.includes("\\") || hasForbiddenPathChars(part)) {
      return { ok: false };
    }
    dir = path.join(dir, part);
    if (!existsSync(dir)) {
      try {
        mkdirSync(dir, { mode: 0o700 });
        createdDirs.push(dir);
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code !== "EEXIST") return { ok: false };
      }
    }
    try {
      const st = lstatSync(dir);
      if (st.isSymbolicLink() || !st.isDirectory() || !isOwnedSafePosixStat(st)) return { ok: false };
    } catch {
      return { ok: false };
    }
  }
  return { ok: true, dir, createdDirs };
}

/** Best-effort removal of empty directories created by NexBot (innermost first, never recursive). */
export function removeEmptyCreatedDirs(createdDirs: readonly string[]): void {
  for (let i = createdDirs.length - 1; i >= 0; i -= 1) {
    const dir = createdDirs[i]!;
    try {
      const st = lstatSync(dir);
      if (st.isSymbolicLink() || !st.isDirectory() || !isOwnedSafePosixStat(st)) continue;
      rmdirSync(dir);
    } catch {
      // Directory is non-empty or already removed.
    }
  }
}

export type SafeFileReadResult =
  | { status: "ok"; stat: Stats; content: string }
  | { status: "missing" }
  | { status: "unsafe" };

/** Safely reads an existing regular file without following symlinks, enforcing size, nlink,
 * ownership, and non-group/world-writable permissions. */
export function readSafeExistingFile(file: string, maxBytes: number): SafeFileReadResult {
  if (!isSafePathNoSymlinks(file, { allowMissingLeaf: true })) return { status: "unsafe" };
  const resolved = path.resolve(file);
  let fd: number | null = null;
  try {
    if (process.platform === "win32") {
      let lst: Stats;
      try {
        lst = lstatSync(resolved);
      } catch (error) {
        return (error as NodeJS.ErrnoException).code === "ENOENT" ? { status: "missing" } : { status: "unsafe" };
      }
      if (lst.isSymbolicLink() || !lst.isFile() || lst.nlink > 1 || lst.size > maxBytes) return { status: "unsafe" };
      fd = openSync(resolved, constants.O_RDONLY);
    } else {
      try {
        fd = openSync(resolved, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
      } catch (error) {
        return (error as NodeJS.ErrnoException).code === "ENOENT" ? { status: "missing" } : { status: "unsafe" };
      }
    }
    const st = fstatSync(fd);
    if (!st.isFile() || st.nlink > 1 || st.size > maxBytes || !isOwnedSafePosixStat(st)) {
      return { status: "unsafe" };
    }
    const raw = readFileSync(fd);
    if (!isUtf8(raw)) return { status: "unsafe" };
    const content = raw.toString("utf8");
    return { status: "ok", stat: st, content };
  } catch {
    return { status: "unsafe" };
  } finally {
    if (fd !== null) {
      try {
        closeSync(fd);
      } catch {
        // best effort
      }
    }
  }
}

function preservedModeFor(existing: Stats | null, defaultMode: number): number {
  if (!existing || process.platform === "win32") return defaultMode;
  return (existing.mode & 0o644) || defaultMode;
}

function sameFileVersion(a: Stats | null, b: Stats | null): boolean {
  if (!a && !b) return true;
  if (!a || !b) return false;
  return a.dev === b.dev && a.ino === b.ino && a.size === b.size && a.mtimeMs === b.mtimeMs;
}

/** Atomically writes `text` to `file` via a newly created `O_EXCL` sibling temp file,
 * enforcing `mode` on POSIX and retrying transient Windows rename locks. */
export function atomicWriteExclusive(file: string, text: string, mode = 0o600): void {
  const resolved = path.resolve(file);
  const tmp = `${resolved}.${process.pid}.${randomUUID()}.tmp`;
  let fd: number | null = null;
  try {
    fd = openSync(tmp, constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL, 0o600);
    writeFileSync(fd, text, "utf8");
    if (process.platform !== "win32") {
      try {
        fchmodSync(fd, mode);
      } catch {
        // ignore on filesystems without POSIX modes
      }
    }
    fsyncSync(fd);
    closeSync(fd);
    fd = null;
    renameWithRetry(tmp, resolved);
  } catch (error) {
    if (fd !== null) {
      try {
        closeSync(fd);
      } catch {
        // best effort
      }
    }
    try {
      unlinkSync(tmp);
    } catch {
      // best effort
    }
    throw error;
  }
}

export type AtomicModifyDecision<T> =
  | { action: "noop"; meta: T }
  | { action: "write"; content: string; meta: T }
  | { action: "unlink"; meta: T };

/** Conflict-aware atomic read-modify-write for shared user config files (TOML/JSON).
 * Refuses writes that would exceed `maxBytes` (so cleanup can always read back what we wrote),
 * retries up to `MAX_ATOMIC_RETRIES` on concurrent edits, and preserves user file permissions. */
export function atomicModifyConfigFile<T>(
  file: string,
  options: { maxBytes?: number; defaultMode?: number },
  transform: (current: { exists: boolean; content: string; stat: Stats | null }) => AtomicModifyDecision<T>,
): { ok: true; changed: boolean; existedBefore: boolean; meta: T } | { ok: false } {
  const maxBytes = options.maxBytes ?? MAX_CONFIG_FILE_BYTES;
  const defaultMode = options.defaultMode ?? 0o600;
  const resolved = path.resolve(file);

  for (let attempt = 0; attempt < MAX_ATOMIC_RETRIES; attempt += 1) {
    const read = readSafeExistingFile(resolved, maxBytes);
    if (read.status === "unsafe") return { ok: false };
    const existingStat = read.status === "ok" ? read.stat : null;
    const existedBefore = read.status === "ok";
    const currentContent = read.status === "ok" ? read.content : "";
    const decision = transform({ exists: existedBefore, content: currentContent, stat: existingStat });

    if (decision.action === "noop") {
      return { ok: true, changed: false, existedBefore, meta: decision.meta };
    }

    if (decision.action === "unlink") {
      if (!existedBefore) return { ok: true, changed: false, existedBefore, meta: decision.meta };
      try {
        const latest = lstatSync(resolved);
        if (latest.isSymbolicLink() || !latest.isFile() || !isOwnedSafePosixStat(latest)) return { ok: false };
        if (!sameFileVersion(existingStat, latest)) continue;
        unlinkSync(resolved);
        return { ok: true, changed: true, existedBefore, meta: decision.meta };
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code === "ENOENT") {
          return { ok: true, changed: false, existedBefore, meta: decision.meta };
        }
        return { ok: false };
      }
    }

    if (Buffer.byteLength(decision.content, "utf8") > maxBytes) {
      return { ok: false };
    }

    const targetMode = preservedModeFor(existingStat, defaultMode);
    const tmp = `${resolved}.${process.pid}.${randomUUID()}.tmp`;
    let fd: number | null = null;
    try {
      fd = openSync(tmp, constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL, 0o600);
      writeFileSync(fd, decision.content, "utf8");
      if (process.platform !== "win32") {
        try {
          fchmodSync(fd, targetMode);
        } catch {
          // ignore on filesystems without POSIX modes
        }
      }
      fsyncSync(fd);
      closeSync(fd);
      fd = null;

      let latest: Stats | null = null;
      try {
        latest = lstatSync(resolved);
        if (latest.isSymbolicLink() || !latest.isFile() || !isOwnedSafePosixStat(latest)) {
          try { unlinkSync(tmp); } catch { /* best effort */ }
          return { ok: false };
        }
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code !== "ENOENT") {
          try { unlinkSync(tmp); } catch { /* best effort */ }
          return { ok: false };
        }
      }
      if (!sameFileVersion(existingStat, latest)) {
        try { unlinkSync(tmp); } catch { /* best effort */ }
        continue;
      }

      renameWithRetry(tmp, resolved);
      return { ok: true, changed: true, existedBefore, meta: decision.meta };
    } catch {
      if (fd !== null) {
        try { closeSync(fd); } catch { /* best effort */ }
      }
      try { unlinkSync(tmp); } catch { /* best effort */ }
      return { ok: false };
    }
  }
  return { ok: false };
}
