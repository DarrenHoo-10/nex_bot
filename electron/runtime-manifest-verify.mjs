// Trusted main-bundle runtime manifest verifier & atomic stager (S2.25 / R11).
// Lives INSIDE the signed Electron ASAR bundle so `nex-client-main.mjs` verifies
// `$INSTDIR/resources/client-executor/runtime-manifest.json` BEFORE dynamically importing
// any module from `resources/client-executor`!
import { createHash, randomBytes } from "node:crypto";
import {
  copyFileSync,
  existsSync,
  lstatSync,
  mkdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const RUNTIME_MANIFEST_FILENAME = "runtime-manifest.json";
export const RUNTIME_ANCHOR_FILENAME = "runtime-manifest.anchor.json";

function resolveNearestExistingRealpath(targetPath) {
  const abs = path.resolve(targetPath);
  const tail = [];
  let cur = abs;
  for (;;) {
    try {
      const real = realpathSync(cur);
      return tail.length > 0 ? path.join(real, ...tail.reverse()) : real;
    } catch (error) {
      if (error?.code !== "ENOENT") throw error;
      const parent = path.dirname(cur);
      if (parent === cur) return abs;
      tail.push(path.basename(cur));
      cur = parent;
    }
  }
}

/** Loads the ASAR-bundled trusted runtime anchor written at build time (S2.25 / S2.26). */
export function loadTrustedRuntimeAnchor(anchorPath) {
  const target = anchorPath
    ? path.resolve(anchorPath)
    : path.join(path.dirname(fileURLToPath(import.meta.url)), RUNTIME_ANCHOR_FILENAME);
  if (!existsSync(target)) {
    return { ok: false, error: `Missing trusted ${RUNTIME_ANCHOR_FILENAME}` };
  }
  let parsed;
  try {
    parsed = JSON.parse(readFileSync(target, "utf8"));
  } catch (error) {
    return { ok: false, error: `Invalid ${RUNTIME_ANCHOR_FILENAME}: ${error instanceof Error ? error.message : String(error)}` };
  }
  if (
    !parsed ||
    typeof parsed !== "object" ||
    parsed.version !== 1 ||
    typeof parsed.appVersion !== "string" ||
    typeof parsed.platform !== "string" ||
    typeof parsed.arch !== "string" ||
    typeof parsed.rootDigest !== "string" ||
    !/^[a-f0-9]{64}$/.test(parsed.rootDigest) ||
    typeof parsed.signed !== "boolean"
  ) {
    return { ok: false, error: `Malformed ${RUNTIME_ANCHOR_FILENAME}` };
  }
  return { ok: true, anchor: parsed };
}

function sha256File(filePath) {
  return createHash("sha256").update(readFileSync(filePath)).digest("hex");
}

function computeRootDigest(files) {
  const canonical = Object.keys(files)
    .sort()
    .map((key) => [key, files[key].sha256, files[key].size]);
  return createHash("sha256").update(JSON.stringify(canonical)).digest("hex");
}

function normalizeRelPath(rel) {
  const normalized = String(rel || "").replace(/\\/g, "/");
  if (!normalized || normalized.startsWith("/") || normalized.includes("\0")) return null;
  const parts = normalized.split("/");
  if (parts.some((p) => !p || p === "." || p === "..")) return null;
  return normalized;
}

function isSubPathOrSame(parentDir, childDir) {
  const parent = resolveNearestExistingRealpath(parentDir);
  const child = resolveNearestExistingRealpath(childDir);
  const normParent = process.platform === "win32" || process.platform === "darwin" ? parent.toLowerCase() : parent;
  const normChild = process.platform === "win32" || process.platform === "darwin" ? child.toLowerCase() : child;
  const rel = path.relative(normParent, normChild);
  return rel === "" || (!rel.startsWith("..") && !path.isAbsolute(rel));
}

function isContainedInRoot(rootReal, filePath) {
  const fileReal = realpathSync(filePath);
  const rel = path.relative(rootReal, fileReal);
  return rel === "" || (!rel.startsWith("..") && !path.isAbsolute(rel));
}

export function requiredRuntimeFilesForPlatform(platform = process.platform) {
  const common = [
    "client-node/desktop-daemon.js",
    "client-node/client-node.js",
    "client-node/node-schema.sql",
    "package.json",
  ];
  if (platform === "win32") {
    return [
      ...common,
      "node.exe",
      "win-helper/nexbot-win-ipc.exe",
      "win-helper/nexbot-win-helper.exe",
      "herdr-core/herdr-core.exe",
    ];
  }
  return common;
}

/**
 * Verifies `runtimeDir/runtime-manifest.json` and EVERY file listed inside it before any code
 * is imported or executed from `runtimeDir`.
 */
export function verifyRuntimeDirectoryTrusted(runtimeDir, options = {}) {
  const resolvedDir = path.resolve(runtimeDir);
  const manifestPath = path.join(resolvedDir, RUNTIME_MANIFEST_FILENAME);
  if (!existsSync(manifestPath)) {
    return { ok: false, error: `Missing ${RUNTIME_MANIFEST_FILENAME}` };
  }
  try {
    if (lstatSync(resolvedDir).isSymbolicLink()) {
      return { ok: false, error: "Runtime directory must not be a symlink" };
    }
    if (lstatSync(manifestPath).isSymbolicLink()) {
      return { ok: false, error: `${RUNTIME_MANIFEST_FILENAME} must not be a symlink` };
    }
  } catch (error) {
    return { ok: false, error: `Failed to stat manifest: ${error instanceof Error ? error.message : String(error)}` };
  }

  let parsed;
  try {
    parsed = JSON.parse(readFileSync(manifestPath, "utf8"));
  } catch (error) {
    return { ok: false, error: `Invalid ${RUNTIME_MANIFEST_FILENAME}: ${error instanceof Error ? error.message : String(error)}` };
  }
  if (
    !parsed ||
    typeof parsed !== "object" ||
    parsed.version !== 1 ||
    typeof parsed.appVersion !== "string" ||
    typeof parsed.platform !== "string" ||
    typeof parsed.arch !== "string" ||
    typeof parsed.rootDigest !== "string" ||
    !/^[a-f0-9]{64}$/.test(parsed.rootDigest) ||
    !parsed.files ||
    typeof parsed.files !== "object" ||
    Array.isArray(parsed.files)
  ) {
    return { ok: false, error: `Malformed ${RUNTIME_MANIFEST_FILENAME}` };
  }

  if (options.expectedPlatform && parsed.platform !== options.expectedPlatform) {
    return { ok: false, error: `Runtime manifest platform mismatch: expected ${options.expectedPlatform}, got ${parsed.platform}` };
  }
  if (options.expectedArch && parsed.arch !== options.expectedArch) {
    return { ok: false, error: `Runtime manifest arch mismatch: expected ${options.expectedArch}, got ${parsed.arch}` };
  }

  const files = {};
  for (const [rawKey, entry] of Object.entries(parsed.files)) {
    const rel = normalizeRelPath(rawKey);
    if (!rel) return { ok: false, error: `Illegal manifest path: ${rawKey}` };
    if (
      !entry ||
      typeof entry !== "object" ||
      typeof entry.sha256 !== "string" ||
      !/^[a-f0-9]{64}$/.test(entry.sha256) ||
      typeof entry.size !== "number" ||
      !Number.isInteger(entry.size) ||
      entry.size < 0
    ) {
      return { ok: false, error: `Malformed manifest entry: ${rel}` };
    }
    files[rel] = { sha256: entry.sha256, size: entry.size };
  }

  const recomputedRoot = computeRootDigest(files);
  if (recomputedRoot !== parsed.rootDigest) {
    return { ok: false, error: "Runtime manifest rootDigest mismatch" };
  }
  if (options.expectedRootDigest && recomputedRoot !== options.expectedRootDigest) {
    return { ok: false, error: "Runtime manifest rootDigest does not match trusted anchor" };
  }

  const requiredFiles = options.requiredFiles ?? requiredRuntimeFilesForPlatform(options.expectedPlatform ?? process.platform);
  for (const req of requiredFiles) {
    const clean = normalizeRelPath(req);
    if (!clean || !files[clean]) {
      return { ok: false, error: `Required runtime file missing from manifest: ${req}` };
    }
  }

  const rootReal = realpathSync(resolvedDir);
  for (const [rel, entry] of Object.entries(files)) {
    const full = path.join(resolvedDir, ...rel.split("/"));
    if (!existsSync(full)) {
      return { ok: false, error: `Manifest file missing on disk: ${rel}` };
    }
    const lst = lstatSync(full);
    if (lst.isSymbolicLink() || !lst.isFile()) {
      return { ok: false, error: `Manifest file must be a regular file (no symlinks): ${rel}` };
    }
    if (!isContainedInRoot(rootReal, full)) {
      return { ok: false, error: `Manifest file escaped runtime root: ${rel}` };
    }
    const st = statSync(full);
    if (st.size !== entry.size) {
      return { ok: false, error: `Size mismatch for ${rel}: expected ${entry.size}, got ${st.size}` };
    }
    const actualHash = sha256File(full);
    if (actualHash !== entry.sha256) {
      return { ok: false, error: `SHA-256 mismatch for ${rel}` };
    }
  }

  return {
    ok: true,
    manifest: {
      version: 1,
      appVersion: parsed.appVersion,
      platform: parsed.platform,
      arch: parsed.arch,
      generatedAt: parsed.generatedAt,
      files,
      rootDigest: recomputedRoot,
    },
  };
}

/**
 * Stages ONLY manifest-verified files from `sourceDir` into an external `targetDir` strictly outside `$INSTDIR` (S2.25).
 */
export function stageRuntimeAtomicallyTrusted(sourceDir, targetDir, options = {}) {
  const src = path.resolve(sourceDir);
  const dst = path.resolve(targetDir);
  const assertSeparateFromInstall = () => {
    if (!options.installDir) return;
    const inst = resolveNearestExistingRealpath(options.installDir);
    if (isSubPathOrSame(inst, dst) || isSubPathOrSame(dst, inst)) {
      throw new Error(`Refusing to stage runtime inside or overlapping the installation directory (${inst})`);
    }
  };
  assertSeparateFromInstall();
  const verifiedSource = verifyRuntimeDirectoryTrusted(src, {
    expectedRootDigest: options.expectedRootDigest,
    expectedPlatform: options.expectedPlatform,
    expectedArch: options.expectedArch,
    requiredFiles: options.requiredFiles,
  });
  if (!verifiedSource.ok || !verifiedSource.manifest) {
    throw new Error(`Source runtime integrity check failed: ${verifiedSource.error}`);
  }
  const expectedDigest = options.expectedRootDigest ?? verifiedSource.manifest.rootDigest;
  if (existsSync(dst)) {
    assertSeparateFromInstall();
    const existing = verifyRuntimeDirectoryTrusted(dst, {
      expectedRootDigest: expectedDigest,
      expectedPlatform: options.expectedPlatform,
      expectedArch: options.expectedArch,
      requiredFiles: options.requiredFiles,
    });
    if (existing.ok && existing.manifest) {
      return { stagedDir: dst, reused: true, manifest: existing.manifest };
    }
  }

  const parent = path.dirname(dst);
  mkdirSync(parent, { recursive: true, mode: 0o700 });
  assertSeparateFromInstall();
  const nonce = randomBytes(6).toString("hex");
  const tempStage = path.join(parent, `${path.basename(dst)}.stage-${process.pid}-${nonce}`);
  const backupDir = path.join(parent, `${path.basename(dst)}.prev-${process.pid}-${nonce}`);

  try {
    mkdirSync(tempStage, { recursive: true, mode: 0o700 });
    for (const rel of Object.keys(verifiedSource.manifest.files)) {
      const srcFile = path.join(src, ...rel.split("/"));
      const dstFile = path.join(tempStage, ...rel.split("/"));
      mkdirSync(path.dirname(dstFile), { recursive: true, mode: 0o700 });
      copyFileSync(srcFile, dstFile);
    }
    writeFileSync(
      path.join(tempStage, RUNTIME_MANIFEST_FILENAME),
      `${JSON.stringify(verifiedSource.manifest, null, 2)}\n`,
      { mode: 0o600 },
    );

    const verifiedTemp = verifyRuntimeDirectoryTrusted(tempStage, {
      expectedRootDigest: expectedDigest,
      expectedPlatform: options.expectedPlatform,
      expectedArch: options.expectedArch,
      requiredFiles: options.requiredFiles,
    });
    if (!verifiedTemp.ok || !verifiedTemp.manifest) {
      throw new Error(`Staged runtime failed post-copy verification: ${verifiedTemp.error}`);
    }
    // Re-verify realpath separation right before publishing `dst` (S2.25).
    assertSeparateFromInstall();

    let movedExisting = false;
    if (existsSync(dst)) {
      renameSync(dst, backupDir);
      movedExisting = true;
    }
    try {
      renameSync(tempStage, dst);
    } catch (swapErr) {
      if (movedExisting && existsSync(backupDir) && !existsSync(dst)) {
        try { renameSync(backupDir, dst); } catch { /* best-effort rollback */ }
      }
      throw swapErr;
    }
    if (movedExisting) {
      try { rmSync(backupDir, { recursive: true, force: true }); } catch { /* ignore */ }
    }
    return { stagedDir: dst, reused: false, manifest: verifiedTemp.manifest };
  } catch (error) {
    try { rmSync(tempStage, { recursive: true, force: true }); } catch { /* ignore */ }
    throw error;
  }
}
