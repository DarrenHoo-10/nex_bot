// Stage the headless `tokendance-collector` sidecar binary for NexBot desktop clients
// (Windows x64, macOS arm64/x64) and the Linux node (x64/arm64). Mobile clients never bundle it.
// A source build only produces the host's own target; any other target needs a prebuilt binary.
//
// Resolution order:
//   1. NEX_SKIP_TOKENDANCE_COLLECTOR=1 -> skip
//   2. Prebuilt executable (NEX_TOKENDANCE_COLLECTOR_BIN, cache dir or staged) with matching sibling .version
//   3. Persistent cache for the pinned commit and NexBot patch
//   4. Check out the pinned commit from local git objects or the upstream remote, apply the patch and build
//
// Usage: node scripts/prepare-tokendance-collector.mjs [--root DIR]

import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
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

export const TOKENDANCE_COLLECTOR_COMMIT = "4aa8fde86b145148db3b07141d934bc2ce7841ad";
export const TOKENDANCE_DEFAULT_GIT_URL = "https://github.com/DarrenHoo-10/token_dance.git";
const collectorPatches = ["quota-windows.patch", "codex-activity.patch"].map((name) =>
  fileURLToPath(new URL(`../third_party/tokendance-collector/${name}`, import.meta.url)));
const patchHash = createHash("sha256");
for (const patch of collectorPatches) patchHash.update(readFileSync(patch));
const collectorRevision = `${TOKENDANCE_COLLECTOR_COMMIT}-${patchHash.digest("hex").slice(0, 16)}`;

const SUPPORTED_TARGETS = new Set(["win32-x64", "darwin-arm64", "darwin-x64", "linux-x64", "linux-arm64"]);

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
    if (existsSync(manifest) && spawnSync("git", ["-C", dir, "cat-file", "-e", `${TOKENDANCE_COLLECTOR_COMMIT}^{commit}`], { stdio: "ignore" }).status === 0) {
      return path.resolve(dir);
    }
  }
  return null;
}

function userCacheBinaryPath(platform, arch) {
  const cacheRoot = path.join(os.homedir(), ".cache", "nexbot", "tokendance-collector", collectorRevision, `${platform}-${arch}`);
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

function cloneAndBuildPinned(platform, arch, cargoBin, gitUrl) {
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
      throw new Error(`git fetch of TokenDance commit ${TOKENDANCE_COLLECTOR_COMMIT} failed`);
    }
    const checkout = spawnSync("git", ["-c", "core.autocrlf=false", "checkout", "-q", "FETCH_HEAD"], { cwd: tempRepo, stdio: "inherit" });
    if (checkout.status !== 0) throw new Error("git checkout FETCH_HEAD failed");
    const patch = spawnSync("git", ["-c", "core.autocrlf=false", "apply", "--whitespace=error", ...collectorPatches], { cwd: tempRepo, stdio: "inherit" });
    if (patch.status !== 0) throw new Error("Failed to apply the NexBot collector patches");
    const built = buildFromCollectorDir(path.join(tempRepo, "collector"), platform, cargoBin);
    const cached = userCacheBinaryPath(platform, arch);
    copyExecutable(built, cached, platform);
    writeFileSync(path.join(path.dirname(cached), ".version"), `${collectorRevision}\n`);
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
    writeFileSync(versionFile, `${collectorRevision}\n`);
    console.log(`[tokendance-collector] Staged ${stageBin} (${sourceTag})`);
    return { staged: true, binaryPath: stageBin, stageDir, versionFile, source: sourceTag };
  };

  // Older release scripts may point to the previous installer. Fall through to source for unstamped binaries.
  const matchesRevision = (binary) => {
    const stamp = path.join(path.dirname(binary), ".version");
    return existsSync(binary) && existsSync(stamp) && readFileSync(stamp, "utf8").trim() === collectorRevision;
  };
  const explicit = env.NEX_TOKENDANCE_COLLECTOR_BIN?.trim();
  if (explicit && matchesRevision(explicit)) {
    return finalize(explicit, "env:NEX_TOKENDANCE_COLLECTOR_BIN");
  }

  // 2. Prebuilt cache directory override
  const cacheDir = env.NEX_TOKENDANCE_COLLECTOR_CACHE_DIR?.trim();
  if (cacheDir) {
    const cachedCandidate = path.join(cacheDir, target, exeName);
    if (matchesRevision(cachedCandidate)) {
      return finalize(cachedCandidate, "env:NEX_TOKENDANCE_COLLECTOR_CACHE_DIR");
    }
  }

  // 3. Already staged in dist-native for this patched source revision
  if (matchesRevision(stageBin)) {
    return finalize(stageBin, "staged-reuse");
  }

  // 4. Persistent user cache for this patched source revision
  const userCached = userCacheBinaryPath(platform, arch);
  if (matchesRevision(userCached)) {
    return finalize(userCached, "user-cache");
  }

  const mustStage = required ?? (env.NEX_REQUIRE_TOKENDANCE_COLLECTOR === "1" || env.CI !== "true");
  // cargo builds for the machine it runs on; a Windows build would hand the Linux node a .exe.
  if (target !== `${process.platform}-${process.arch}`) {
    const msg = `Cannot build tokendance-collector for ${target} on ${process.platform}-${process.arch}. Build it on ${target} and pass NEX_TOKENDANCE_COLLECTOR_BIN or NEX_TOKENDANCE_COLLECTOR_CACHE_DIR.`;
    if (mustStage) throw new Error(msg);
    console.warn(`[tokendance-collector] ${msg}`);
    return { staged: false, reason: "cross-target" };
  }
  const cargoBin = resolveCargoBin(platform);
  if (!cargoBin) {
    const msg = "Rust cargo toolchain not found. Install Rust or point NEX_TOKENDANCE_COLLECTOR_BIN to a binary with a matching sibling .version.";
    if (mustStage) throw new Error(msg);
    console.warn(`[tokendance-collector] ${msg} (continuing in CI)`);
    return { staged: false, reason: "no-cargo" };
  }

  try {
    const localRepo = findLocalTokenDanceRepo(root, env);
    const source = localRepo ?? (env.NEX_TOKENDANCE_GIT_URL || TOKENDANCE_DEFAULT_GIT_URL).trim();
    const cachedBuilt = cloneAndBuildPinned(platform, arch, cargoBin, source);
    return finalize(cachedBuilt, `git-build:${collectorRevision}`);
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
