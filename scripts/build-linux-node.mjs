// Package the headless Linux node as release/linux-node/nexbot-node-<version>-linux-<arch>.tar.gz:
//   VERSION, SOURCE_COMMIT, package.json, LICENSE.txt
//   node/                   the official Node.js runtime (pinned digest)
//   client-node/            nexbot-node.js: DeviceNode, the NexAgent bridge and the CLI (server/personal-os/linux-node.ts)
//   cli-agents-plugin/      the Claude Code hooks plugin
//   herdr-core/             the pinned herdr-core terminal runtime
//   tokendance-collector/   the TokenDance collector (built on a Linux host of the same CPU, or prebuilt)
// The install script Core serves (server/personal-os/linux-install.ts) unpacks it; publish it with
// scripts/publish-client-update.mjs. No screen control, PDF reader or UI is included.
//
// Usage: node scripts/build-linux-node.mjs [--arch x64|arm64] [--no-collector]
import { build } from "esbuild";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { prepareHerdrCore } from "./prepare-herdr-core.mjs";
import { prepareTokenDanceCollector } from "./prepare-tokendance-collector.mjs";

const NODE_VERSION = "v24.18.0";
// From https://nodejs.org/dist/v24.18.0/SHASUMS256.txt
const NODE_ARCHIVES = {
  x64: { name: `node-${NODE_VERSION}-linux-x64.tar.gz`, sha256: "783130984963db7ba9cbd01089eaf2c2efb055c7c1693c943174b967b3050cb8" },
  arm64: { name: `node-${NODE_VERSION}-linux-arm64.tar.gz`, sha256: "6b4484c2190274175df9aa8f28e2d758a819cb1c1fe6ab481e2f95b463ab8508" },
};

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const args = process.argv.slice(2);
const archFlag = args.indexOf("--arch");
const arch = archFlag >= 0 ? args[archFlag + 1] : process.platform === "linux" && process.arch === "arm64" ? "arm64" : "x64";
if (!Object.hasOwn(NODE_ARCHIVES, arch)) throw new Error("用法：node scripts/build-linux-node.mjs [--arch x64|arm64] [--no-collector]");
const withCollector = !args.includes("--no-collector");
const { version } = JSON.parse(readFileSync(path.join(root, "apps/linux/version.json"), "utf8"));
if (!/^\d+\.\d+\.\d+$/.test(version)) throw new Error("apps/linux/version.json 的版本号无效");

const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");
const tar = process.platform === "win32" ? path.join(process.env.SystemRoot || "C:\\Windows", "System32", "tar.exe") : "tar";
function run(command, commandArgs, options = {}) {
  const result = spawnSync(command, commandArgs, { stdio: "inherit", ...options });
  if (result.status !== 0) throw new Error(`${command} ${commandArgs.join(" ")} 失败（${result.error?.message ?? `exit ${result.status}`}）`);
  return result;
}

async function nodeArchive() {
  const asset = NODE_ARCHIVES[arch];
  const cacheDir = process.env.NEX_NODE_ARCHIVE_DIR || path.join(os.homedir(), ".cache", "nexbot", "node");
  const cached = path.join(cacheDir, asset.name);
  if (existsSync(cached) && sha256(readFileSync(cached)) === asset.sha256) return cached;
  const response = await fetch(`https://nodejs.org/dist/${NODE_VERSION}/${asset.name}`, { redirect: "follow", signal: AbortSignal.timeout(300_000) });
  if (!response.ok) throw new Error(`下载 ${asset.name} 返回 HTTP ${response.status}`);
  const bytes = Buffer.from(await response.arrayBuffer());
  if (sha256(bytes) !== asset.sha256) throw new Error(`${asset.name} 校验失败`);
  mkdirSync(cacheDir, { recursive: true });
  writeFileSync(cached, bytes);
  return cached;
}

const stage = mkdtempSync(path.join(os.tmpdir(), `nexbot-node-${arch}-`));
try {
  const clientNode = path.join(stage, "client-node");
  mkdirSync(clientNode, { recursive: true });
  await build({
    entryPoints: [path.join(root, "server/personal-os/linux-node.ts")],
    outfile: path.join(clientNode, "nexbot-node.js"),
    bundle: true, platform: "node", target: "node22", format: "esm", legalComments: "linked",
    // The PDF reader is not shipped; device.read answers that it is unsupported.
    external: ["pdfjs-dist/legacy/build/pdf.mjs"],
    banner: { js: "import { createRequire as nexRequire } from 'node:module'; const require = nexRequire(import.meta.url);" },
  });
  copyFileSync(path.join(root, "server/personal-os/node-schema.sql"), path.join(clientNode, "node-schema.sql"));
  cpSync(path.join(root, "server/personal-os/cli-agents-node/plugin"), path.join(stage, "cli-agents-plugin"), { recursive: true });

  const target = `linux-${arch}`;
  await prepareHerdrCore({ root, targets: [target] });
  cpSync(path.join(root, "dist-native/herdr-core", target), path.join(stage, "herdr-core"), { recursive: true });
  rmSync(path.join(stage, "herdr-core", "manifest.json"), { force: true });

  if (withCollector) {
    const collector = await prepareTokenDanceCollector({ root, platform: "linux", arch, required: true });
    if (!collector.staged || !collector.binaryPath) throw new Error(`TokenDance collector 未就绪（${collector.reason}）；可加 --no-collector 跳过`);
    mkdirSync(path.join(stage, "tokendance-collector"), { recursive: true });
    copyFileSync(collector.binaryPath, path.join(stage, "tokendance-collector", "tokendance-collector"));
    copyFileSync(collector.versionFile, path.join(stage, "tokendance-collector", ".version"));
  }

  const extracted = mkdtempSync(path.join(os.tmpdir(), "nexbot-node-runtime-"));
  try {
    const folder = NODE_ARCHIVES[arch].name.replace(/\.tar\.gz$/, "");
    run(tar, ["-xzf", await nodeArchive(), "-C", extracted, `${folder}/bin/node`, `${folder}/LICENSE`]);
    mkdirSync(path.join(stage, "node", "bin"), { recursive: true });
    copyFileSync(path.join(extracted, folder, "bin", "node"), path.join(stage, "node", "bin", "node"));
    copyFileSync(path.join(extracted, folder, "LICENSE"), path.join(stage, "node", "LICENSE"));
  } finally { rmSync(extracted, { recursive: true, force: true }); }

  const commit = spawnSync("git", ["rev-parse", "HEAD"], { cwd: root, encoding: "utf8" }).stdout?.trim() ?? "";
  const dirty = (spawnSync("git", ["status", "--porcelain"], { cwd: root, encoding: "utf8" }).stdout ?? "").trim() !== "";
  if (!/^[0-9a-f]{40}$/.test(commit)) throw new Error("无法读取当前提交");
  if (dirty) console.warn("警告：工作区有未提交的修改，这个包不能发布");
  writeFileSync(path.join(stage, "VERSION"), `${version}\n`);
  writeFileSync(path.join(stage, "SOURCE_COMMIT"), `${commit}${dirty ? "-dirty" : ""}\n`);
  writeFileSync(path.join(stage, "package.json"), JSON.stringify({ type: "module", private: true }) + "\n");
  copyFileSync(path.join(root, "LICENSE"), path.join(stage, "LICENSE.txt"));

  const output = path.join(root, "release", "linux-node");
  mkdirSync(output, { recursive: true });
  const file = path.join(output, `nexbot-node-${version}-linux-${arch}.tar.gz`);
  rmSync(file, { force: true });
  // GNU tar keeps the executable bits and drops the build user; the install script sets the bits again either way.
  run(tar, process.platform === "linux" ? ["--owner=0", "--group=0", "--numeric-owner", "--sort=name", "-czf", file, "-C", stage, "."] : ["-czf", file, "-C", stage, "."]);
  const digest = sha256(readFileSync(file));
  writeFileSync(`${file}.sha256`, `${digest}  ${path.basename(file)}\n`);
  console.log(`${path.relative(root, file)}\n${digest}`);
} finally {
  rmSync(stage, { recursive: true, force: true });
}
