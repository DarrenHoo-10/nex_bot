import { build } from "esbuild";
import { build as viteBuild } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { existsSync, mkdirSync, copyFileSync, cpSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { htmlPreviewShell } from "../shared/html-preview-shell.mjs";
import { prepareHerdrCore } from "./prepare-herdr-core.mjs";
import { prepareTokenDanceCollector } from "./prepare-tokendance-collector.mjs";
import { stagePersonalComputerRuntime } from "./build-personal-computer.mjs";
import { stagePdfRuntime } from "./stage-pdf-runtime.mjs";
import { buildWindowsComputerPreview, sha256File } from "./build-windows-computer-preview.mjs";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const output = path.join(root, "dist-personal/client-executor");
mkdirSync(path.join(output, "client-node"), { recursive: true });
// Stage Windows WGC preview helper BEFORE bundling client-node.js so the exact SHA-256 is embedded
// into the bundle and recorded in preview-helper-manifest.json. If release code-signing modifies
// nex-computer-preview.exe bytes afterwards, update dist-native/computer-preview/win32-x64/nex-computer-preview.sha256
// and re-run this script with --reuse-preview-helper so both digests stay in sync.
let winPreviewSha256 = "";
const previewManifestPath = path.join(output, "preview-helper-manifest.json");
rmSync(previewManifestPath, { force: true });
if (process.platform === "win32") {
  const computerNativeDir = path.join(output, "computer-native");
  rmSync(computerNativeDir, { recursive: true, force: true });
  if (process.env.NEXBOT_SKIP_WIN_PREVIEW_HELPER !== "1") {
    const previewStageDir = path.join(root, "dist-native/computer-preview/win32-x64");
    const prebuiltBinary = path.join(previewStageDir, "nex-computer-preview.exe");
    const prebuiltSha = path.join(previewStageDir, "nex-computer-preview.sha256");
    let staged;
    if (process.argv.includes("--reuse-preview-helper") && existsSync(prebuiltBinary) && existsSync(prebuiltSha)) {
      const expected = readFileSync(prebuiltSha, "utf8").trim().split(/\s+/)[0]?.toLowerCase();
      const actual = sha256File(prebuiltBinary).toLowerCase();
      if (!expected || !/^[0-9a-f]{64}$/.test(expected) || expected !== actual) {
        throw new Error(`Staged nex-computer-preview.exe SHA-256 mismatch at ${prebuiltBinary}`);
      }
      staged = { binaryPath: prebuiltBinary, sha256: actual, sha256Path: prebuiltSha };
    } else {
      staged = buildWindowsComputerPreview({ root, outDir: previewStageDir });
    }
    const stagedBinary = path.join(computerNativeDir, "nex-computer-preview.exe");
    mkdirSync(computerNativeDir, { recursive: true });
    copyFileSync(staged.binaryPath, stagedBinary);
    copyFileSync(staged.sha256Path, path.join(computerNativeDir, "nex-computer-preview.sha256"));
    winPreviewSha256 = sha256File(stagedBinary).toLowerCase();
    if (winPreviewSha256 !== staged.sha256.toLowerCase()) {
      throw new Error(`Copied nex-computer-preview.exe SHA-256 mismatch at ${stagedBinary}`);
    }
    writeFileSync(previewManifestPath, JSON.stringify({ file: "computer-native/nex-computer-preview.exe", sha256: winPreviewSha256 }, null, 2) + "\n", "utf8");
  }
}
const skipUi = process.argv.includes("--no-ui") || process.env.NEXBOT_SKIP_CLIENT_UI === "1";
const reuseUiArg = process.argv.find((arg) => arg === "--reuse-ui" || arg.startsWith("--reuse-ui="));
const reuseUiDir = reuseUiArg?.includes("=")
  ? path.resolve(reuseUiArg.slice("--reuse-ui=".length))
  : reuseUiArg || process.env.NEXBOT_REUSE_UI === "1"
    ? path.join(root, "dist-personal/server/ui")
    : undefined;

const { pdfRequire } = stagePdfRuntime(root, path.join(output, "node_modules"));
copyFileSync(path.join(root, "server/personal-os/node-schema.sql"), path.join(output, "client-node/node-schema.sql"));
writeFileSync(path.join(output, "package.json"), JSON.stringify({ type: "module", private: true }));
// nex_bot's Claude Code plugin (hooks for approval cards and turn ends). The executor finds it at
// ../cli-agents-plugin relative to client-node/, see locateHookPlugin in cli-agents-node/hooks.ts.
cpSync(path.join(root, "server/personal-os/cli-agents-node/plugin"), path.join(output, "cli-agents-plugin"), { recursive: true });
copyFileSync(path.join(root, "LICENSE"), path.join(output, "LICENSE.txt"));
copyFileSync(pdfRequire.resolve("@napi-rs/canvas/LICENSE"), path.join(output, "canvas-LICENSE.txt"));

const winSidecarsTask = process.platform === "win32"
  ? (async () => {
    const [, tdCollector] = await Promise.all([
      prepareHerdrCore({ root }),
      prepareTokenDanceCollector({ root, platform: "win32", arch: "x64" }),
    ]);
    // Agent mode terminals live in herdr-core so they outlive the client process.
    const herdrCore = path.join(root, "dist-native/herdr-core/win32-x64");
    if (!existsSync(path.join(herdrCore, "herdr-core.exe"))) throw new Error(`herdr-core is not staged at ${herdrCore}`);
    cpSync(herdrCore, path.join(output, "herdr-core"), { recursive: true });
    // Bundled TokenDance headless collector sidecar (Windows desktop only; yields cleanly if standalone TokenDance runs).
    const collectorDir = path.join(output, "tokendance-collector");
    if (tdCollector.staged && tdCollector.binaryPath) {
      mkdirSync(collectorDir, { recursive: true });
      copyFileSync(tdCollector.binaryPath, path.join(collectorDir, "tokendance-collector.exe"));
      copyFileSync(tdCollector.versionFile, path.join(collectorDir, ".version"));
    } else {
      rmSync(path.join(collectorDir, "tokendance-collector.exe"), { force: true });
      rmSync(path.join(collectorDir, ".version"), { force: true });
    }
  })()
  : Promise.resolve();

const uiTask = skipUi
  ? Promise.resolve()
  : (async () => {
    // A complete client uses the matching UI instead of waiting for a server rollout.
    const ui = path.join(root, "dist-personal/client-ui");
    if (reuseUiDir && existsSync(path.join(reuseUiDir, "index.html"))) {
      rmSync(ui, { recursive: true, force: true });
      cpSync(reuseUiDir, ui, {
        recursive: true,
        filter: (src) => {
          const base = path.basename(src);
          return base !== "feishu-avatars" && base !== "personal.html";
        },
      });
      const rawHtml = readFileSync(path.join(ui, "index.html"), "utf8")
        .replace(/<meta name="nexbot-web-(?:version|revision)"[^>]*>/g, "");
      writeFileSync(path.join(ui, "index.html"), rawHtml);
      writeFileSync(path.join(ui, "personal.html"), rawHtml);
      writeFileSync(path.join(ui, "html-preview.html"), htmlPreviewShell());
      console.log("Client UI reused from:", reuseUiDir);
      return;
    }
    await viteBuild({ configFile: false, root, plugins: [react(), tailwindcss()], build: { outDir: ui, emptyOutDir: true } });
    copyFileSync(path.join(ui, "index.html"), path.join(ui, "personal.html"));
    writeFileSync(path.join(ui, "html-preview.html"), htmlPreviewShell());
  })();

await Promise.all([
  build({ entryPoints: [path.join(root, "server/personal-os/client-node.ts")], outfile: path.join(output, "client-node/client-node.js"), bundle: true, platform: "node", target: "node22", format: "esm", legalComments: "linked", external: ["pdfjs-dist/legacy/build/pdf.mjs"], define: { __NEXBOT_WIN_PREVIEW_SHA256__: JSON.stringify(winPreviewSha256) }, banner: { js: "import { createRequire as nexRequire } from 'node:module'; const require = nexRequire(import.meta.url);" } }),
  ["win32", "darwin", "linux"].includes(process.platform)
    ? stagePersonalComputerRuntime({ platform: process.platform, arch: process.arch, output: path.join(output, "computer-runtime") })
    : Promise.resolve(),
  winSidecarsTask,
  uiTask,
]);
console.log(skipUi ? "Client executor prepared (UI skipped):" : "Client executor and matching UI prepared:", output);
