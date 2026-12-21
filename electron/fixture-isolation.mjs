import { existsSync, lstatSync, mkdirSync, mkdtempSync, readdirSync, realpathSync, writeFileSync } from "node:fs";
import { isIP } from "node:net";
import path from "node:path";

export const FIXTURE_MARKER = ".nexbot-fixture-marker";

const foldPath = (p, platform = process.platform) => (platform === "win32" || platform === "darwin" ? p.toLowerCase() : p);

export function resolveRealOrAncestor(targetPath) {
  const abs = path.resolve(targetPath);
  try {
    return realpathSync(abs);
  } catch {
    /* walk up to nearest existing ancestor */
  }
  const tail = [];
  let cur = abs;
  while (true) {
    const parent = path.dirname(cur);
    if (parent === cur) return abs;
    tail.unshift(path.basename(cur));
    cur = parent;
    try {
      return path.join(realpathSync(cur), ...tail);
    } catch {
      /* keep walking */
    }
  }
}

export function isPrivateOrigin(value) {
  try {
    const u = new URL(value);
    return (
      ["127.0.0.1", "localhost", "[::1]"].includes(u.hostname) ||
      (isIP(u.hostname) === 4 && /^(127\.|10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/.test(u.hostname))
    );
  } catch {
    return false;
  }
}

/**
 * Checks every path segment from `baseDir` down to `childPath` using `lstatSync` WITHOUT following symlinks,
 * so dangling symlinks or non-ENOENT errors fail closed before any read/write/create (P0.04).
 */
export function assertFixtureChildPathSafe(baseDir, childPath, { allowEqual = false, platform = process.platform } = {}) {
  const realBase = resolveRealOrAncestor(baseDir);
  const absChild = path.resolve(childPath);
  const rel = path.relative(realBase, absChild);
  if ((!allowEqual && !rel) || rel.startsWith("..") || path.isAbsolute(rel)) {
    throw new Error(`Fixture mode refused: path escapes isolated fixture directory (${path.basename(childPath)})`);
  }
  let cur = realBase;
  for (const part of rel.split(path.sep)) {
    if (!part || part === ".") continue;
    cur = path.join(cur, part);
    try {
      const st = lstatSync(cur);
      if (st.isSymbolicLink()) {
        throw new Error(`Fixture mode refused: symlinked path component is disallowed (${part})`);
      }
    } catch (error) {
      if (error?.message?.startsWith("Fixture mode refused")) throw error;
      if (error?.code !== "ENOENT") {
        throw new Error(`Fixture mode refused: cannot verify path component (${part}: ${error?.code ?? "error"})`);
      }
      break;
    }
  }
  const realChild = resolveRealOrAncestor(absChild);
  const foldedBase = foldPath(realBase, platform);
  const foldedChild = foldPath(realChild, platform);
  if ((allowEqual && foldedChild === foldedBase) || foldedChild.startsWith(foldedBase + path.sep)) {
    return;
  }
  throw new Error(`Fixture mode refused: path resolves outside isolated fixture directory (${path.basename(childPath)})`);
}

/** Recursively verifies an existing fixture directory subtree contains zero symlinks (incl. dangling symlinks, P0.04). */
export function assertFixtureTreeSafe(rootDir, maxEntries = 2000) {
  let visited = 0;
  const walk = (dir) => {
    let entries;
    try {
      entries = readdirSync(dir);
    } catch (error) {
      if (error?.code === "ENOENT") return;
      throw new Error(`Fixture mode refused: cannot inspect fixture directory (${error?.code ?? "error"})`);
    }
    for (const name of entries) {
      if (++visited > maxEntries) {
        throw new Error("Fixture mode refused: fixture directory exceeds safe entry limit");
      }
      const full = path.join(dir, name);
      const st = lstatSync(full);
      if (st.isSymbolicLink()) {
        throw new Error(`Fixture mode refused: symlink detected inside fixture directory (${name})`);
      }
      if (st.isDirectory()) walk(full);
    }
  };
  walk(rootDir);
}

/**
 * Resolves and prepares the isolated userData directory for `--fixture` / `NEXBOT_FIXTURE=1` (P0.04):
 * - When `profile` is omitted: creates a unique directory directly under verified `tmpDir` via `mkdtempSync`
 *   (NEVER reusing a fixed parent directory that could have been symlinked outside `tmpDir`) and verifies
 *   its real path before writing `.nexbot-fixture-marker`.
 * - When `profile` is specified: verifies every segment from `tmpDir` down to `profile` and key files
 *   without following symlinks, rejects any symlink in the subtree, refuses overlap with `appData` or
 *   pre-existing non-fixture credentials/devices, and creates/preserves `.nexbot-fixture-marker`.
 */
export function resolveFixtureUserData({ profile, tmpDir, appDataDir, pid = process.pid, platform = process.platform }) {
  const realTmpDir = resolveRealOrAncestor(tmpDir);
  const realAppData = resolveRealOrAncestor(appDataDir);
  const foldedTmp = foldPath(realTmpDir, platform);
  const foldedAppData = foldPath(realAppData, platform);

  if (!profile) {
    if (foldedTmp === foldedAppData || foldedTmp.startsWith(foldedAppData + path.sep)) {
      throw new Error("Fixture mode refused: OS temp directory overlaps appData directory");
    }
    const createdDir = mkdtempSync(path.join(realTmpDir, "nexbot-client-fixture-"));
    assertFixtureChildPathSafe(realTmpDir, createdDir, { platform });
    const foldedCreated = foldPath(resolveRealOrAncestor(createdDir), platform);
    if (!foldedCreated.startsWith(foldedTmp + path.sep) || foldedCreated === foldedAppData || foldedCreated.startsWith(foldedAppData + path.sep)) {
      throw new Error("Fixture mode refused: generated fixture directory resolved outside OS temp root");
    }
    writeFileSync(path.join(createdDir, FIXTURE_MARKER), JSON.stringify({ fixture: true, pid }), { mode: 0o600 });
    return { effectiveUserData: createdDir, fixtureHadMarker: false };
  }

  const realChosen = resolveRealOrAncestor(profile);
  const foldedChosen = foldPath(realChosen, platform);
  const insideTmp = foldedChosen.startsWith(foldedTmp + path.sep);
  const overlapsAppData = foldedChosen === foldedAppData || foldedChosen.startsWith(foldedAppData + path.sep);
  if (!insideTmp || overlapsAppData) {
    throw new Error("Fixture mode refused: --profile must resolve inside the OS temp directory and never overlap appData or production profiles.");
  }

  const markerPath = path.join(realChosen, FIXTURE_MARKER);
  assertFixtureChildPathSafe(realTmpDir, path.resolve(profile), { platform });
  for (const child of [
    markerPath,
    path.join(realChosen, "connection.bin"),
    path.join(realChosen, "devices"),
    path.join(realChosen, "client-instance-id"),
  ]) {
    assertFixtureChildPathSafe(realChosen, child, { platform });
  }
  assertFixtureTreeSafe(realChosen);

  const fixtureHadMarker = existsSync(markerPath);
  if (!fixtureHadMarker && (existsSync(path.join(realChosen, "connection.bin")) || existsSync(path.join(realChosen, "devices")))) {
    throw new Error("Fixture mode refused: target profile contains existing non-fixture credentials or devices.");
  }
  mkdirSync(realChosen, { recursive: true });
  if (!fixtureHadMarker) {
    writeFileSync(markerPath, JSON.stringify({ fixture: true, pid }), { mode: 0o600 });
  }
  return { effectiveUserData: realChosen, fixtureHadMarker };
}
