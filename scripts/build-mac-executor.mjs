// Stages the macOS app's bundled device executor into apps/apple/build/Executor:
//   node                    official Node binary (SHA256 verified), nothing else from the distribution
//   executor-host.mjs       apps/apple/Executor host (stdin/stdout protocol)
//   nex-client-device.mjs   copy of electron/nex-client-device.mjs (the shared lifecycle, not forked)
//   client-executor/        output of scripts/build-client-executor.mjs (includes the cua fallback), plus
//                           computer-native/ (NexComputer), herdr-core/ and cli-agents-plugin/ for Agent mode
// Xcode's "Bundle device executor" phase copies and signs it. Usage: node scripts/build-mac-executor.mjs [--reuse-executor]
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, cpSync, existsSync, lstatSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync, copyFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { prepareHerdrCore } from "./prepare-herdr-core.mjs";
import { prepareTokenDanceCollector } from "./prepare-tokendance-collector.mjs";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const apple = path.join(root, "apps/apple");
const buildDir = path.join(apple, "build");
const cache = process.env.NEXBOT_APPLE_CACHE_DIR ? path.resolve(process.env.NEXBOT_APPLE_CACHE_DIR) : path.join(buildDir, "cache");
const stage = path.join(buildDir, "Executor");
const reuse = process.argv.includes("--reuse-executor");
if (process.platform !== "darwin") { console.error("The macOS executor can only be staged on macOS."); process.exit(2); }
const arch = process.arch === "arm64" ? "arm64" : process.arch === "x64" ? "x64" : undefined;
if (!arch) { console.error("Unsupported CPU: " + process.arch); process.exit(2); }

if (spawnSync("swift", ["--version"], { stdio: "ignore" }).status !== 0) {
  throw new Error("Building NexComputer requires Swift. Install Xcode or the Command Line Tools and check xcode-select.");
}
const scratchPath = process.env.NEXBOT_MAC_COMPUTER_BUILD_DIR ? path.resolve(process.env.NEXBOT_MAC_COMPUTER_BUILD_DIR) : undefined;
const swiftArgs = ["build", "-c", "release", "--package-path", "apps/mac-computer", "--arch", arch === "x64" ? "x86_64" : arch, ...(scratchPath ? ["--scratch-path", scratchPath] : [])];
const swift = spawnSync("swift", [...swiftArgs, "--product", "nex-computer"], { cwd: root, stdio: "inherit" });
if (swift.status !== 0) throw new Error("Failed to build the NexComputer release executable");
const binPath = spawnSync("swift", [...swiftArgs, "--show-bin-path"], { cwd: root, encoding: "utf8" });
if (binPath.status !== 0 || !binPath.stdout.trim()) throw new Error("Swift did not report the NexComputer release directory");
const nexComputer = path.join(binPath.stdout.trim(), "nex-computer");
if (!existsSync(nexComputer)) throw new Error(`NexComputer executable is missing at ${nexComputer}`);

const version = process.version; // pin the Node that builds the bundle (client-node uses node:sqlite)
const executorOut = path.join(root, "dist-personal/client-executor");
if (
  !reuse ||
  !existsSync(path.join(executorOut, "client-node/client-node.js")) ||
  !existsSync(path.join(executorOut, "client-node/desktop-daemon.js")) ||
  !existsSync(path.join(executorOut, "client-node/stdio-proxy-host.js")) ||
  !existsSync(path.join(executorOut, "runtime-manifest.json"))
) {
  // macOS is native SwiftUI and does not bundle dist-personal/client-ui.
  const result = spawnSync(process.execPath, [path.join(root, "scripts/build-client-executor.mjs"), "--no-ui"], { cwd: root, stdio: "inherit" });
  if (result.status !== 0) process.exit(result.status ?? 1);
}

const archive = `node-${version}-darwin-${arch}.tar.gz`;
const base = `https://nodejs.org/dist/${version}`;
const cached = path.join(cache, `node-${version}-darwin-${arch}`);
mkdirSync(cache, { recursive: true });
if (!existsSync(path.join(cached, "node")) || !existsSync(path.join(cached, "include/node/node_api.h"))) {
  const get = async (url) => { const r = await fetch(url, { redirect: "follow", signal: AbortSignal.timeout(300_000) }); if (!r.ok) throw new Error(`${url}: ${r.status}`); return Buffer.from(await r.arrayBuffer()); };
  const sums = (await get(`${base}/SHASUMS256.txt`)).toString("utf8");
  const expected = sums.split("\n").map((l) => l.trim().split(/\s+/)).find(([, name]) => name === archive)?.[0];
  if (!expected) throw new Error(`${archive} is not listed in SHASUMS256.txt`);
  const data = await get(`${base}/${archive}`);
  const actual = createHash("sha256").update(data).digest("hex");
  if (actual !== expected) throw new Error(`SHA256 mismatch for ${archive}: expected ${expected}, got ${actual}`);
  // Untrusted download: extract into its own empty directory and only copy the binary + N-API headers out.
  const work = mkdtempSync(path.join(cache, "extract-"));
  const tarball = path.join(work, archive), out = path.join(work, "out");
  mkdirSync(out); writeFileSync(tarball, data);
  const tar = spawnSync("tar", ["-xzf", tarball, "-C", out, `node-${version}-darwin-${arch}/bin/node`, `node-${version}-darwin-${arch}/include/node`], { stdio: "inherit" });
  if (tar.status !== 0) throw new Error("tar failed");
  mkdirSync(cached, { recursive: true });
  copyFileSync(path.join(out, `node-${version}-darwin-${arch}/bin/node`), path.join(cached, "node.partial"));
  chmodSync(path.join(cached, "node.partial"), 0o755);
  renameSync(path.join(cached, "node.partial"), path.join(cached, "node"));
  rmSync(path.join(cached, "include"), { recursive: true, force: true });
  cpSync(path.join(out, `node-${version}-darwin-${arch}/include`), path.join(cached, "include"), { recursive: true });
  rmSync(work, { recursive: true, force: true });
  console.log(`Downloaded and verified ${archive} (sha256 ${actual})`);
}

const next = stage + ".new";
rmSync(next, { recursive: true, force: true });
mkdirSync(next, { recursive: true });
copyFileSync(path.join(cached, "node"), path.join(next, "node")); chmodSync(path.join(next, "node"), 0o755);
copyFileSync(path.join(apple, "Executor/executor-host.mjs"), path.join(next, "executor-host.mjs"));
copyFileSync(path.join(root, "electron/nex-client-device.mjs"), path.join(next, "nex-client-device.mjs"));
copyFileSync(path.join(root, "electron/fixture-isolation.mjs"), path.join(next, "fixture-isolation.mjs"));
cpSync(executorOut, path.join(next, "client-executor"), { recursive: true });
const nativeDir = path.join(next, "client-executor/computer-native");
mkdirSync(nativeDir, { recursive: true });
copyFileSync(nexComputer, path.join(nativeDir, "nex-computer"));
chmodSync(path.join(nativeDir, "nex-computer"), 0o755);
// Agent mode: the hook plugin is found at client-executor/cli-agents-plugin and herdr-core at
// client-executor/herdr-core, the same places the Windows client uses (locateHookPlugin, locateHerdrCore).
// Only this build's CPU is staged; its pinned digests are verified. NEX_HERDR_CORE_ARCHIVE_DIR is an offline cache.
const plugin = path.join(next, "client-executor/cli-agents-plugin");
if (!existsSync(path.join(plugin, ".claude-plugin/plugin.json"))) {
  rmSync(plugin, { recursive: true, force: true });
  cpSync(path.join(root, "server/personal-os/cli-agents-node/plugin"), plugin, { recursive: true });
}
const [, tdCollector] = await Promise.all([
  prepareHerdrCore({ root, platform: "darwin", arch, current: true }),
  prepareTokenDanceCollector({ root, platform: "darwin", arch }),
]);
const herdrCore = path.join(root, "dist-native/herdr-core", `darwin-${arch}`);
if (!existsSync(path.join(herdrCore, "herdr-core"))) throw new Error(`herdr-core is not staged at ${herdrCore}`);
rmSync(path.join(next, "client-executor/herdr-core"), { recursive: true, force: true });
cpSync(herdrCore, path.join(next, "client-executor/herdr-core"), { recursive: true });
chmodSync(path.join(next, "client-executor/herdr-core/herdr-core"), 0o755);
// Bundled TokenDance headless collector sidecar (macOS desktop only; yields cleanly if standalone TokenDance runs).
const tdDestDir = path.join(next, "client-executor/tokendance-collector");
rmSync(tdDestDir, { recursive: true, force: true });
if (tdCollector.staged && tdCollector.binaryPath) {
  mkdirSync(tdDestDir, { recursive: true });
  const tdDest = path.join(tdDestDir, "tokendance-collector");
  copyFileSync(tdCollector.binaryPath, tdDest);
  copyFileSync(tdCollector.versionFile, path.join(tdDestDir, ".version"));
  chmodSync(tdDest, 0o755);
}
// Build gate: compile native macOS keep-awake / wake / lock-state helper (signed with plain hardened runtime, NO JIT entitlements).
const macHelperSrc = path.join(apple, "Executor/MacPowerHelper.swift");
if (!existsSync(macHelperSrc)) throw new Error(`macOS power helper source missing at ${macHelperSrc}`);
const macHelperDir = path.join(next, "client-executor/mac-helper");
mkdirSync(macHelperDir, { recursive: true });
const macHelperOut = path.join(macHelperDir, "nexbot-mac-helper");
const swiftTarget = `${arch}-apple-macos14.0`;
const swiftc = spawnSync(
  "xcrun",
  [
    "swiftc",
    "-O",
    "-target", swiftTarget,
    "-framework", "Foundation",
    "-framework", "AppKit",
    "-framework", "CoreGraphics",
    "-framework", "IOKit",
    "-framework", "Network",
    macHelperSrc,
    "-o", macHelperOut,
  ],
  { cwd: root, stdio: "inherit" },
);
if (swiftc.status !== 0 || !existsSync(macHelperOut)) {
  throw new Error(`Failed to compile nexbot-mac-helper (exit ${String(swiftc.status)})`);
}
chmodSync(macHelperOut, 0o755);
// Build gate: compile in-process macOS NSProcessInfo activity addon covering the actual Node worker PID (S1.13).
const macActivitySrc = path.join(apple, "Executor/mac-activity.m");
if (!existsSync(macActivitySrc)) throw new Error(`macOS worker activity addon source missing at ${macActivitySrc}`);
const nodeIncludeDir = path.join(cached, "include/node");
if (!existsSync(path.join(nodeIncludeDir, "node_api.h"))) {
  throw new Error(`Pinned Node N-API headers missing at ${nodeIncludeDir}`);
}
const macActivityOut = path.join(macHelperDir, "mac-activity.node");
const clangArch = arch === "arm64" ? "arm64" : "x86_64";
const clang = spawnSync(
  "xcrun",
  [
    "clang",
    "-O2",
    "-arch", clangArch,
    "-mmacosx-version-min=14.0",
    "-bundle",
    "-undefined", "dynamic_lookup",
    "-fobjc-arc",
    `-I${nodeIncludeDir}`,
    "-framework", "Foundation",
    "-framework", "ApplicationServices",
    "-framework", "CoreGraphics",
    "-framework", "Security",
    macActivitySrc,
    "-o", macActivityOut,
  ],
  { cwd: root, stdio: "inherit" },
);
if (clang.status !== 0 || !existsSync(macActivityOut)) {
  throw new Error(`Failed to compile mac-activity.node (exit ${String(clang.status)})`);
}
chmodSync(macActivityOut, 0o755);
// pdf.js is only imported from legacy/build/pdf.mjs (with its worker); drop the browser bundles, viewer, types and source maps.
const pdf = path.join(next, "client-executor/node_modules/pdfjs-dist");
for (const sub of ["build", "web", "types", "image_decoders", "legacy/web", "legacy/image_decoders"]) rmSync(path.join(pdf, sub), { recursive: true, force: true });
for (const name of readdirSync(path.join(pdf, "legacy/build"))) if (/\.map$|\.min\.mjs$|sandbox|\.d\.mts$/.test(name)) rmSync(path.join(pdf, "legacy/build", name));
writeFileSync(path.join(next, "VERSION"), `node ${version}\n`);
// Write initial runtime-manifest.json using the unified schema from `server/personal-os/runtime-manifest.ts`
// (bundle-executor.sh regenerates it right after Mach-O codesign so sealed hashes match).
const pkgVersion = JSON.parse(readFileSync(path.join(root, "package.json"), "utf8")).version || "0.0.0";
const manifestFiles = {};
const walkManifest = (dir, relBase) => {
  for (const name of readdirSync(dir).sort()) {
    const abs = path.join(dir, name);
    const rel = relBase ? `${relBase}/${name}` : name;
    if (rel === "runtime-manifest.json" || rel === ".bundled" || rel === "VERSION") continue;
    const st = lstatSync(abs);
    if (st.isSymbolicLink()) throw new Error(`Refusing symlink in macOS executor runtime: ${rel}`);
    if (st.isDirectory()) walkManifest(abs, rel);
    else if (st.isFile()) {
      const bytes = readFileSync(abs);
      manifestFiles[rel] = { sha256: createHash("sha256").update(bytes).digest("hex"), size: bytes.byteLength };
    }
  }
};
walkManifest(next, "");
const sortedEntries = Object.keys(manifestFiles).sort().map((k) => [k, manifestFiles[k].sha256, manifestFiles[k].size]);
const rootDigest = createHash("sha256").update(JSON.stringify(sortedEntries), "utf8").digest("hex");
writeFileSync(
  path.join(next, "runtime-manifest.json"),
  JSON.stringify({ version: 1, appVersion: pkgVersion, platform: "darwin", arch, generatedAt: Date.now(), files: manifestFiles, rootDigest }, null, 2) + "\n",
);
rmSync(stage, { recursive: true, force: true });
renameSync(next, stage);
const size = spawnSync("du", ["-sh", stage], { encoding: "utf8" }).stdout.split("\t")[0];
console.log(`Staged ${stage} (${size}, Node ${version} darwin-${arch})`);
