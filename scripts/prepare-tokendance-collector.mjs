// Stage the headless `tokendance-collector` sidecar binary for NexBot desktop clients
// (Windows x64 and macOS arm64/x64 ONLY — mobile clients never bundle it).
//
// Resolution order:
//   1. NEX_SKIP_TOKENDANCE_COLLECTOR=1 -> skip
//   2. NEX_TOKENDANCE_COLLECTOR_BIN -> copy explicit prebuilt executable
//   3. NEX_TOKENDANCE_COLLECTOR_CACHE_DIR/<platform>-<arch>/<exe> -> copy prebuilt
//   4. Already staged dist-native/tokendance-collector/<platform>-<arch>/<exe> matching pinned commit
//   5. Persistent per-commit user cache ~/.cache/nexbot/tokendance-collector/<commit>/<platform>-<arch>/<exe>
//   6. Build via Cargo from a local TokenDance checkout (NEX_TOKENDANCE_REPO, ../TokenDance, ~/TokenDance, etc.)
//   7. Shallow-clone TokenDance at the pinned commit into a temporary cache dir and build via Cargo
//
// Usage: node scripts/prepare-tokendance-collector.mjs [--root DIR]

import { spawnSync } from "node:child_process";
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

export const TOKENDANCE_COLLECTOR_COMMIT = "e0c52325917e3d855e42223babaec8c6d1178ed7";
export const TOKENDANCE_DEFAULT_GIT_URL = "https://github.com/DarrenHoo-10/token_dance.git";

const SUPPORTED_TARGETS = new Set(["win32-x64", "darwin-arm64", "darwin-x64"]);

export function collectorExecutableName(platform = process.platform) {
  return platform === "win32" ? "tokendance-collector.exe" : "tokendance-collector";
}

function resolveCargoBin(platform = process.platform) {
  const exe = platform === "win32" ? "cargo.exe" : "cargo";
  const homeBin = path.join(os.homedir(), ".cargo", "bin", exe);
  if (existsSync(homeBin)) return homeBin;
  const probe = spawnSync(exe, ["--version"], { stdio: "ignore" });
  if (probe.status === 0) return exe;
  return null;
}

function findLocalTokenDanceRepo(root, env = process.env) {
  const candidates = [
    env.NEX_TOKENDANCE_REPO,
    path.resolve(root, "..", "TokenDance"),
    path.resolve(root, "..", "token_dance"),
    path.join(os.homedir(), "TokenDance"),
    path.join(os.homedir(), "token_dance"),
    path.join(os.homedir(), "ProgrammingProjects", "TokenDance"),
    path.join(os.homedir(), "ProgrammingProjects", "token_dance"),
  ].filter((p) => Boolean(p && p.trim()));

  for (const dir of candidates) {
    const manifest = path.join(dir, "collector", "Cargo.toml");
    if (existsSync(manifest)) return dir;
  }
  return null;
}

function userCacheBinaryPath(platform, arch, commit = TOKENDANCE_COLLECTOR_COMMIT) {
  const cacheRoot = path.join(os.homedir(), ".cache", "nexbot", "tokendance-collector", commit, `${platform}-${arch}`);
  return path.join(cacheRoot, collectorExecutableName(platform));
}

function copyExecutable(src, dest, platform) {
  mkdirSync(path.dirname(dest), { recursive: true });
  copyFileSync(src, dest);
  if (platform !== "win32") chmodSync(dest, 0o755);
}

function buildFromCollectorDir(collectorDir, platform, cargoBin) {
  const manifest = path.join(collectorDir, "Cargo.toml");
  console.log(`[tokendance-collector] Building release binary from ${collectorDir} ...`);
  const res = spawnSync(
    cargoBin,
    ["build", "--release", "--manifest-path", manifest, "--bin", "tokendance-collector"],
    { cwd: collectorDir, stdio: "inherit" },
  );
  if (res.status !== 0) {
    throw new Error(`cargo build tokendance-collector failed with exit code ${res.status ?? 1}`);
  }
  const built = path.join(collectorDir, "target", "release", collectorExecutableName(platform));
  if (!existsSync(built)) {
    throw new Error(`Expected built binary not found at ${built}`);
  }
  return built;
}

function cloneAndBuildPinned(platform, arch, cargoBin, env = process.env) {
  const gitUrl = (env.NEX_TOKENDANCE_GIT_URL || TOKENDANCE_DEFAULT_GIT_URL).trim();
  const baseCache = path.join(os.homedir(), ".cache", "nexbot");
  mkdirSync(baseCache, { recursive: true });
  const tempRepo = mkdtempSync(path.join(baseCache, `tokendance-src-${TOKENDANCE_COLLECTOR_COMMIT.slice(0, 8)}-`));
  try {
    console.log(`[tokendance-collector] Fetching TokenDance @ ${TOKENDANCE_COLLECTOR_COMMIT.slice(0, 8)} ...`);
    const init = spawnSync("git", ["init", "-q"], { cwd: tempRepo, stdio: "inherit" });
    if (init.status !== 0) throw new Error("git init failed");
    const addRemote = spawnSync("git", ["remote", "add", "origin", gitUrl], { cwd: tempRepo, stdio: "inherit" });
    if (addRemote.status !== 0) throw new Error("git remote add failed");
    const fetchArgs = ["fetch", "--depth", "1", "origin", TOKENDANCE_COLLECTOR_COMMIT];
    const fetchRes = spawnSync("git", fetchArgs, { cwd: tempRepo, stdio: "inherit" });
    if (fetchRes.status !== 0) {
      throw new Error(`git fetch ${gitUrl} ${TOKENDANCE_COLLECTOR_COMMIT} failed`);
    }
    const checkout = spawnSync("git", ["checkout", "-q", "FETCH_HEAD"], { cwd: tempRepo, stdio: "inherit" });
    if (checkout.status !== 0) throw new Error("git checkout FETCH_HEAD failed");

    const built = buildFromCollectorDir(path.join(tempRepo, "collector"), platform, cargoBin);
    const cached = userCacheBinaryPath(platform, arch);
    copyExecutable(built, cached, platform);
    return cached;
  } finally {
    rmSync(tempRepo, { recursive: true, force: true });
  }
}

export async function prepareTokenDanceCollector({
  root,
  platform = process.platform,
  arch = process.arch,
  required,
  env = process.env,
} = {}) {
  const target = `${platform}-${arch}`;
  if (!SUPPORTED_TARGETS.has(target)) {
    return { staged: false, reason: `unsupported-target:${target}` };
  }
  if (env.NEX_SKIP_TOKENDANCE_COLLECTOR === "1") {
    console.log("[tokendance-collector] Skipped via NEX_SKIP_TOKENDANCE_COLLECTOR=1");
    return { staged: false, reason: "skipped" };
  }

  const exeName = collectorExecutableName(platform);
  const stageDir = path.join(root, "dist-native", "tokendance-collector", target);
  const stageBin = path.join(stageDir, exeName);
  const versionFile = path.join(stageDir, ".version");

  const finalize = (src, sourceTag) => {
    if (path.resolve(src) !== path.resolve(stageBin)) {
      copyExecutable(src, stageBin, platform);
    } else if (platform !== "win32") {
      chmodSync(stageBin, 0o755);
    }
    writeFileSync(versionFile, `${TOKENDANCE_COLLECTOR_COMMIT}\n`);
    console.log(`[tokendance-collector] Staged ${stageBin} (${sourceTag})`);
    return { staged: true, binaryPath: stageBin, stageDir, source: sourceTag };
  };

  // 1. Explicit single binary override
  const explicit = env.NEX_TOKENDANCE_COLLECTOR_BIN?.trim();
  if (explicit && existsSync(explicit)) {
    return finalize(explicit, "env:NEX_TOKENDANCE_COLLECTOR_BIN");
  }

  // 2. Prebuilt cache directory override
  const cacheDir = env.NEX_TOKENDANCE_COLLECTOR_CACHE_DIR?.trim();
  if (cacheDir) {
    const cachedCandidate = path.join(cacheDir, target, exeName);
    if (existsSync(cachedCandidate)) {
      return finalize(cachedCandidate, "env:NEX_TOKENDANCE_COLLECTOR_CACHE_DIR");
    }
  }

  // 3. Already staged in dist-native matching pinned commit
  if (existsSync(stageBin) && existsSync(versionFile)) {
    const stagedCommit = readFileSync(versionFile, "utf8").trim();
    if (stagedCommit === TOKENDANCE_COLLECTOR_COMMIT) {
      return finalize(stageBin, "staged-reuse");
    }
  }

  // 4. Persistent user cache for this exact pinned commit
  const userCached = userCacheBinaryPath(platform, arch);
  if (existsSync(userCached)) {
    return finalize(userCached, "user-cache");
  }

  const mustStage = required ?? (env.NEX_REQUIRE_TOKENDANCE_COLLECTOR === "1" || env.CI !== "true");
  const cargoBin = resolveCargoBin(platform);
  if (!cargoBin) {
    const msg = "Rust cargo toolchain not found; cannot build tokendance-collector. Install Rust or set NEX_TOKENDANCE_COLLECTOR_BIN.";
    if (mustStage) throw new Error(msg);
    console.warn(`[tokendance-collector] ${msg} (continuing in CI)`);
    return { staged: false, reason: "no-cargo" };
  }

  try {
    // 5. Local TokenDance checkout
    const localRepo = findLocalTokenDanceRepo(root, env);
    if (localRepo) {
      const built = buildFromCollectorDir(path.join(localRepo, "collector"), platform, cargoBin);
      copyExecutable(built, userCached, platform);
      return finalize(built, `local-build:${localRepo}`);
    }

    // 6. Clone pinned commit from GitHub and cache
    const cachedBuilt = cloneAndBuildPinned(platform, arch, cargoBin, env);
    return finalize(cachedBuilt, `git-build:${TOKENDANCE_COLLECTOR_COMMIT.slice(0, 8)}`);
  } catch (error) {
    const detail = error instanceof Error ? error.message : String(error);
    if (mustStage) throw new Error(`[tokendance-collector] Failed to prepare sidecar for ${target}: ${detail}`);
    console.warn(`[tokendance-collector] Unavailable in CI (${detail}); skipping bundled collector.`);
    return { staged: false, reason: "ci-skip" };
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href) {
  const rootIdx = process.argv.indexOf("--root");
  const root = rootIdx >= 0 && process.argv[rootIdx + 1]
    ? path.resolve(process.argv[rootIdx + 1])
    : path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
  await prepareTokenDanceCollector({ root });
}
