// Bundle-anchored integrity manifest & atomic runtime staging (v4 plan §3.7 / §4.1 / §4.2, closing P1-01, R02, R11).
//
// Invariants:
// - `runtime-manifest.json` ships inside the signed main installation bundle (`$INSTDIR/resources/client-executor/`
//   or `NexBot.app/Contents/Resources/Executor/`).
// - Starting or reusing ANY writable staged directory MUST verify every runtime file against the manifest
//   anchored in the main installation bundle — NEVER trusting a manifest inside the writable staged directory.
// - Rejects path traversal (`..`), absolute entries, and symlinks anywhere along verified paths.
// - Windows runtime staging refuses overlap/nesting with `$INSTDIR` and replaces corrupted staged dirs atomically.
import { createHash, randomBytes } from "node:crypto";
import {
  cpSync,
  existsSync,
  lstatSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";

export const RUNTIME_MANIFEST_FILENAME = "runtime-manifest.json";

export interface RuntimeManifestEntry {
  sha256: string;
  size: number;
}

export interface RuntimeManifest {
  version: 1;
  appVersion: string;
  platform: string;
  arch: string;
  generatedAt: number;
  files: Record<string, RuntimeManifestEntry>;
  rootDigest: string;
}

export interface VerifyRuntimeResult {
  ok: boolean;
  rootDigest?: string;
  manifest?: RuntimeManifest;
  error?: string;
  failedFile?: string;
}

function foldCase(p: string, platform: NodeJS.Platform): string {
  return platform === "win32" || platform === "darwin" ? p.toLowerCase() : p;
}

function resolveRealOrAncestor(targetPath: string): string {
  const abs = path.resolve(targetPath);
  try {
    return realpathSync(abs);
  } catch {
    /* walk up */
  }
  const tail: string[] = [];
  let cur = abs;
  for (;;) {
    const parent = path.dirname(cur);
    if (parent === cur) return abs;
    tail.unshift(path.basename(cur));
    cur = parent;
    try {
      return path.join(realpathSync(cur), ...tail);
    } catch {
      /* continue */
    }
  }
}

export function pathsOverlapOrNest(dirA: string, dirB: string, platform: NodeJS.Platform = process.platform): boolean {
  const a = foldCase(resolveRealOrAncestor(dirA).replace(/[\\/]+$/, ""), platform);
  const b = foldCase(resolveRealOrAncestor(dirB).replace(/[\\/]+$/, ""), platform);
  const sep = platform === "win32" ? "\\" : "/";
  const normA = a.replace(/[\\/]/g, sep);
  const normB = b.replace(/[\\/]/g, sep);
  return normA === normB || normA.startsWith(normB + sep) || normB.startsWith(normA + sep);
}

function sha256File(filePath: string): { sha256: string; size: number } {
  const bytes = readFileSync(filePath);
  return {
    sha256: createHash("sha256").update(bytes).digest("hex"),
    size: bytes.byteLength,
  };
}

export function computeManifestRootDigest(files: Record<string, RuntimeManifestEntry>): string {
  const sortedEntries = Object.keys(files)
    .sort()
    .map((key) => [key, files[key]!.sha256, files[key]!.size] as const);
  return createHash("sha256").update(JSON.stringify(sortedEntries)).digest("hex");
}

function isSafeRelativeManifestKey(rel: string): boolean {
  if (!rel || rel.startsWith("/") || rel.startsWith("\\") || rel.includes("\0") || rel.includes("\\")) return false;
  if (/^[A-Za-z]:/.test(rel)) return false;
  const parts = rel.split("/");
  return parts.every((seg) => seg !== "" && seg !== "." && seg !== "..");
}

function assertNoSymlinksAlongPath(baseDir: string, relativePosixPath: string): string {
  const segments = relativePosixPath.split("/");
  let cur = path.resolve(baseDir);
  const baseStat = lstatSync(cur);
  if (baseStat.isSymbolicLink() || !baseStat.isDirectory()) {
    throw new Error(`Runtime root is not a real directory: ${baseDir}`);
  }
  for (let i = 0; i < segments.length; i += 1) {
    cur = path.join(cur, segments[i]!);
    const st = lstatSync(cur);
    if (st.isSymbolicLink()) {
      throw new Error(`Symlink rejected in runtime directory: ${relativePosixPath}`);
    }
    if (i < segments.length - 1 && !st.isDirectory()) {
      throw new Error(`Expected directory segment in runtime path: ${relativePosixPath}`);
    }
    if (i === segments.length - 1 && !st.isFile()) {
      throw new Error(`Expected regular file in runtime path: ${relativePosixPath}`);
    }
  }
  return cur;
}

/**
 * Generates a deterministic `runtime-manifest.json` object covering all files under `rootDir`
 * (or only the specified relative roots/files in `include`), rejecting symlinks.
 */
export function buildRuntimeManifest(
  rootDir: string,
  options: {
    appVersion: string;
    platform?: string;
    arch?: string;
    include?: readonly string[];
    excludeNames?: ReadonlySet<string>;
    now?: number;
  },
): RuntimeManifest {
  const resolvedRoot = path.resolve(rootDir);
  const exclude = options.excludeNames ?? new Set([RUNTIME_MANIFEST_FILENAME, ".bundled", "VERSION"]);
  const files: Record<string, RuntimeManifestEntry> = {};

  const walk = (absDir: string, relPrefix: string) => {
    const entries = readdirSync(absDir).sort();
    for (const name of entries) {
      if (exclude.has(name)) continue;
      const full = path.join(absDir, name);
      const rel = relPrefix ? `${relPrefix}/${name}` : name;
      const st = lstatSync(full);
      if (st.isSymbolicLink()) {
        throw new Error(`Cannot include symlink in runtime manifest: ${rel}`);
      }
      if (st.isDirectory()) {
        walk(full, rel);
      } else if (st.isFile()) {
        files[rel] = sha256File(full);
      }
    }
  };

  if (options.include && options.include.length > 0) {
    for (const rawItem of options.include) {
      const normalized = rawItem.replace(/\\/g, "/").replace(/^\/+|\/+$/g, "");
      if (!isSafeRelativeManifestKey(normalized)) {
        throw new Error(`Invalid manifest include path: ${rawItem}`);
      }
      const full = path.join(resolvedRoot, ...normalized.split("/"));
      if (!existsSync(full)) continue;
      const st = lstatSync(full);
      if (st.isSymbolicLink()) throw new Error(`Symlink rejected while building manifest: ${normalized}`);
      if (st.isDirectory()) walk(full, normalized);
      else if (st.isFile()) files[normalized] = sha256File(full);
    }
  } else {
    walk(resolvedRoot, "");
  }

  return {
    version: 1,
    appVersion: options.appVersion,
    platform: options.platform ?? process.platform,
    arch: options.arch ?? process.arch,
    generatedAt: options.now ?? Date.now(),
    files,
    rootDigest: computeManifestRootDigest(files),
  };
}

export function parseRuntimeManifest(raw: unknown): RuntimeManifest | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const r = raw as Record<string, unknown>;
  if (r.version !== 1) return null;
  if (typeof r.appVersion !== "string" || !r.appVersion.trim()) return null;
  if (typeof r.platform !== "string" || !r.platform.trim()) return null;
  if (typeof r.arch !== "string" || !r.arch.trim()) return null;
  if (typeof r.rootDigest !== "string" || !/^[a-f0-9]{64}$/.test(r.rootDigest)) return null;
  if (!r.files || typeof r.files !== "object" || Array.isArray(r.files)) return null;
  const files: Record<string, RuntimeManifestEntry> = {};
  for (const [key, val] of Object.entries(r.files as Record<string, unknown>)) {
    if (!isSafeRelativeManifestKey(key)) return null;
    if (!val || typeof val !== "object" || Array.isArray(val)) return null;
    const entry = val as Record<string, unknown>;
    if (typeof entry.sha256 !== "string" || !/^[a-f0-9]{64}$/.test(entry.sha256)) return null;
    if (typeof entry.size !== "number" || !Number.isInteger(entry.size) || entry.size < 0) return null;
    files[key] = { sha256: entry.sha256, size: entry.size };
  }
  if (Object.keys(files).length === 0) return null;
  return {
    version: 1,
    appVersion: r.appVersion,
    platform: r.platform,
    arch: r.arch,
    generatedAt: typeof r.generatedAt === "number" && Number.isFinite(r.generatedAt) ? r.generatedAt : 0,
    files,
    rootDigest: r.rootDigest,
  };
}

/**
 * Verifies every file listed in a bundle-anchored `trustedManifestPath` against `targetDir`.
 * When `requireExternalTrustRoot` is true (default for staged writable directories), rejects
 * any manifest located inside `targetDir` itself so writable staged manifests are never trusted (R11).
 */
export function verifyRuntimeDirectory(options: {
  trustedManifestPath: string;
  targetDir: string;
  expectedRootDigest?: string;
  requiredFiles?: readonly string[];
  requireExternalTrustRoot?: boolean;
  platform?: NodeJS.Platform;
}): VerifyRuntimeResult {
  const platform = options.platform ?? process.platform;
  const manifestPath = path.resolve(options.trustedManifestPath);
  const targetDir = path.resolve(options.targetDir);

  if (options.requireExternalTrustRoot === true) {
    if (pathsOverlapOrNest(path.dirname(manifestPath), targetDir, platform)) {
      return { ok: false, error: "Trusted manifest must be anchored outside the writable staged directory" };
    }
  }

  try {
    const mst = lstatSync(manifestPath);
    if (mst.isSymbolicLink() || !mst.isFile()) {
      return { ok: false, error: "Trusted runtime manifest is missing or is a symlink" };
    }
  } catch {
    return { ok: false, error: "Trusted runtime manifest not found" };
  }

  let parsed: RuntimeManifest | null;
  try {
    parsed = parseRuntimeManifest(JSON.parse(readFileSync(manifestPath, "utf8")));
  } catch {
    return { ok: false, error: "Trusted runtime manifest is unreadable or invalid JSON" };
  }
  if (!parsed) {
    return { ok: false, error: "Trusted runtime manifest schema is invalid" };
  }
  const computedRoot = computeManifestRootDigest(parsed.files);
  if (computedRoot !== parsed.rootDigest) {
    return { ok: false, error: "Trusted runtime manifest rootDigest mismatch" };
  }
  if (options.expectedRootDigest && parsed.rootDigest !== options.expectedRootDigest) {
    return { ok: false, error: "Runtime manifest rootDigest does not match expected bundle digest" };
  }
  for (const req of options.requiredFiles ?? []) {
    const normalized = req.replace(/\\/g, "/");
    if (!parsed.files[normalized]) {
      return { ok: false, error: `Required runtime file missing from manifest: ${normalized}`, failedFile: normalized };
    }
  }

  for (const [rel, expected] of Object.entries(parsed.files)) {
    let full: string;
    try {
      full = assertNoSymlinksAlongPath(targetDir, rel);
    } catch (error) {
      return { ok: false, error: error instanceof Error ? error.message : String(error), failedFile: rel };
    }
    try {
      const actual = sha256File(full);
      if (actual.size !== expected.size || actual.sha256 !== expected.sha256) {
        return { ok: false, error: `Integrity mismatch for ${rel}`, failedFile: rel };
      }
    } catch (error) {
      return { ok: false, error: `Failed reading ${rel}: ${String(error)}`, failedFile: rel };
    }
  }

  return { ok: true, rootDigest: parsed.rootDigest, manifest: parsed };
}

/**
 * Atomically stages the Windows runtime from `$INSTDIR/resources/client-executor` into
 * `%LOCALAPPDATA%\NexBotClient\runtime\executor-<ver>-<hash>\` (R02 / R11 / §4.1).
 * - Refuses any staging directory that overlaps or nests inside `installDir`.
 * - Verifies source and final staged files strictly against the bundle-anchored `trustedManifestPath`.
 */
export function stageRuntimeAtomically(options: {
  sourceDir: string;
  trustedManifestPath: string;
  stageBaseDir: string;
  installDir: string;
  version: string;
  requiredFiles?: readonly string[];
  platform?: NodeJS.Platform;
}): { stagedDir: string; rootDigest: string; reused: boolean; manifest: RuntimeManifest } {
  const platform = options.platform ?? process.platform;
  const sourceDir = path.resolve(options.sourceDir);
  const stageBaseDir = path.resolve(options.stageBaseDir);
  const installDir = path.resolve(options.installDir);
  const trustedManifestPath = path.resolve(options.trustedManifestPath);

  if (pathsOverlapOrNest(stageBaseDir, installDir, platform)) {
    throw new Error("Refusing to stage runtime inside or overlapping the installation directory");
  }

  const sourceCheck = verifyRuntimeDirectory({
    trustedManifestPath,
    targetDir: sourceDir,
    requiredFiles: options.requiredFiles,
    requireExternalTrustRoot: false,
    platform,
  });
  if (!sourceCheck.ok || !sourceCheck.manifest || !sourceCheck.rootDigest) {
    throw new Error(`Source runtime bundle failed integrity verification: ${sourceCheck.error ?? "unknown"}`);
  }

  const safeVersion = options.version.replace(/[^0-9A-Za-z._-]/g, "_").slice(0, 32) || "0.0.0";
  const shortHash = sourceCheck.rootDigest.slice(0, 12);
  const stagedDir = path.join(stageBaseDir, `executor-${safeVersion}-${shortHash}`);

  if (pathsOverlapOrNest(stagedDir, installDir, platform)) {
    throw new Error("Staged runtime path overlaps installation directory");
  }

  mkdirSync(stageBaseDir, { recursive: true, mode: 0o700 });

  // If already staged, re-verify EVERY file against the bundle-anchored trusted manifest (never trust staged files).
  if (existsSync(stagedDir)) {
    const existingCheck = verifyRuntimeDirectory({
      trustedManifestPath,
      targetDir: stagedDir,
      expectedRootDigest: sourceCheck.rootDigest,
      requiredFiles: options.requiredFiles,
      requireExternalTrustRoot: true,
      platform,
    });
    if (existingCheck.ok) {
      return { stagedDir, rootDigest: sourceCheck.rootDigest, reused: true, manifest: sourceCheck.manifest };
    }
    // Corrupted or tampered staged directory: discard and re-stage cleanly.
    rmSync(stagedDir, { recursive: true, force: true });
  }

  const tempDir = path.join(stageBaseDir, `.staging-${safeVersion}-${shortHash}-${randomBytes(4).toString("hex")}`);
  try {
    mkdirSync(tempDir, { recursive: true, mode: 0o700 });
    for (const rel of Object.keys(sourceCheck.manifest.files)) {
      const srcFile = path.join(sourceDir, ...rel.split("/"));
      const dstFile = path.join(tempDir, ...rel.split("/"));
      mkdirSync(path.dirname(dstFile), { recursive: true, mode: 0o700 });
      cpSync(srcFile, dstFile, { dereference: false, preserveTimestamps: true });
    }

    const tempCheck = verifyRuntimeDirectory({
      trustedManifestPath,
      targetDir: tempDir,
      expectedRootDigest: sourceCheck.rootDigest,
      requiredFiles: options.requiredFiles,
      requireExternalTrustRoot: true,
      platform,
    });
    if (!tempCheck.ok) {
      throw new Error(`Staged runtime verification failed: ${tempCheck.error ?? "unknown"}`);
    }

    try {
      renameSync(tempDir, stagedDir);
    } catch (error) {
      // Another process may have completed staging the identical content-addressed dir concurrently.
      if (existsSync(stagedDir)) {
        const concurrentCheck = verifyRuntimeDirectory({
          trustedManifestPath,
          targetDir: stagedDir,
          expectedRootDigest: sourceCheck.rootDigest,
          requiredFiles: options.requiredFiles,
          requireExternalTrustRoot: true,
          platform,
        });
        if (concurrentCheck.ok) {
          rmSync(tempDir, { recursive: true, force: true });
          return { stagedDir, rootDigest: sourceCheck.rootDigest, reused: true, manifest: sourceCheck.manifest };
        }
      }
      throw error;
    }

    return { stagedDir, rootDigest: sourceCheck.rootDigest, reused: false, manifest: sourceCheck.manifest };
  } catch (error) {
    rmSync(tempDir, { recursive: true, force: true });
    throw error;
  }
}

export function writeRuntimeManifestFile(rootDir: string, manifest: RuntimeManifest): string {
  const filePath = path.join(path.resolve(rootDir), RUNTIME_MANIFEST_FILENAME);
  writeFileSync(filePath, `${JSON.stringify(manifest, null, 2)}\n`, { encoding: "utf8", mode: 0o644 });
  return filePath;
}
