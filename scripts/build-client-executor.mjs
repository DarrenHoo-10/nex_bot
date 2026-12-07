import { build } from "esbuild";
import { build as viteBuild } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { createRequire } from "node:module";
import { cpSync, existsSync, mkdirSync, copyFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { htmlPreviewShell } from "../shared/html-preview-shell.mjs";
import { prepareHerdrCore } from "./prepare-herdr-core.mjs";
import { prepareTokenDanceCollector } from "./prepare-tokendance-collector.mjs";
import { stagePersonalComputerRuntime } from "./build-personal-computer.mjs";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const output = path.join(root, "dist-personal/client-executor");
mkdirSync(path.join(output, "client-node"), { recursive: true });
await build({ entryPoints: [path.join(root, "server/personal-os/client-node.ts")], outfile: path.join(output, "client-node/client-node.js"), bundle: true, platform: "node", target: "node22", format: "esm", legalComments: "linked", external: ["pdfjs-dist/legacy/build/pdf.mjs"], banner: { js: "import { createRequire as nexRequire } from 'node:module'; const require = nexRequire(import.meta.url);" } });
copyFileSync(path.join(root, "server/personal-os/node-schema.sql"), path.join(output, "client-node/node-schema.sql"));
writeFileSync(path.join(output, "package.json"), JSON.stringify({ type: "module", private: true }));
// nex_bot's Claude Code plugin (hooks for approval cards and turn ends). The executor finds it at
// ../cli-agents-plugin relative to client-node/, see locateHookPlugin in cli-agents-node/hooks.ts.
cpSync(path.join(root, "server/personal-os/cli-agents-node/plugin"), path.join(output, "cli-agents-plugin"), { recursive: true });
if (["win32", "darwin", "linux"].includes(process.platform)) {
  const computerOut = await stagePersonalComputerRuntime({ platform: process.platform, arch: process.arch });
  cpSync(computerOut, path.join(output, "computer-runtime"), { recursive: true });
}
if (process.platform === "win32") {
  // Agent mode terminals live in herdr-core so they outlive the client process.
  // Staging verifies the pinned digests and downloads only when it is missing.
  await prepareHerdrCore({ root });
  const herdrCore = path.join(root, "dist-native/herdr-core/win32-x64");
  if (!existsSync(path.join(herdrCore, "herdr-core.exe"))) throw new Error(`herdr-core is not staged at ${herdrCore}`);
  cpSync(herdrCore, path.join(output, "herdr-core"), { recursive: true });
  // Bundled TokenDance headless collector sidecar (Windows desktop only; yields cleanly if standalone TokenDance runs).
  const tdCollector = await prepareTokenDanceCollector({ root, platform: "win32", arch: "x64" });
  const collectorDir = path.join(output, "tokendance-collector");
  if (tdCollector.staged && tdCollector.binaryPath) {
    mkdirSync(collectorDir, { recursive: true });
    copyFileSync(tdCollector.binaryPath, path.join(collectorDir, "tokendance-collector.exe"));
    copyFileSync(tdCollector.versionFile, path.join(collectorDir, ".version"));
  } else {
    rmSync(path.join(collectorDir, "tokendance-collector.exe"), { force: true });
    rmSync(path.join(collectorDir, ".version"), { force: true });
  }
}
const pdfRoot = realpathSync(path.join(root, "node_modules/pdfjs-dist"));
const pdfRequire = createRequire(path.join(pdfRoot, "package.json"));
const canvasRequire = createRequire(pdfRequire.resolve("@napi-rs/canvas/package.json"));
const native = process.platform === "darwin" ? `@napi-rs/canvas-darwin-${process.arch}` : process.platform === "win32" ? `@napi-rs/canvas-win32-${process.arch}-msvc` : `@napi-rs/canvas-linux-${process.arch}-gnu`;
mkdirSync(path.join(output, "node_modules"), { recursive: true });
cpSync(pdfRoot, path.join(output, "node_modules/pdfjs-dist"), { recursive: true });
for (const pkg of ["@napi-rs/canvas", native]) {
  const filename = (pkg === "@napi-rs/canvas" ? pdfRequire : canvasRequire).resolve(`${pkg}/package.json`);
  cpSync(path.dirname(filename), path.join(output, "node_modules", pkg), { recursive: true });
}
copyFileSync(path.join(root, "LICENSE"), path.join(output, "LICENSE.txt"));
copyFileSync(pdfRequire.resolve("@napi-rs/canvas/LICENSE"), path.join(output, "canvas-LICENSE.txt"));
// A complete client uses the matching UI instead of waiting for a server rollout.
const ui = path.join(root, "dist-personal/client-ui");
await viteBuild({ configFile: false, root, plugins: [react(), tailwindcss()], build: { outDir: ui, emptyOutDir: true } });
copyFileSync(path.join(ui, "index.html"), path.join(ui, "personal.html"));
writeFileSync(path.join(ui, "html-preview.html"), htmlPreviewShell());
console.log("Client executor and matching UI prepared:", output);
