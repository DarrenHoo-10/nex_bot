import { createHash } from "node:crypto";
import { build } from "esbuild";
import { build as viteBuild } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { copyFileSync, mkdirSync, readFileSync, writeFileSync, cpSync, realpathSync, existsSync, readdirSync, rmSync } from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { createRequire } from "node:module";
import os from "node:os";
import { spawnSync } from "node:child_process";
import { parse } from "yaml";
import { buildFeishuAvatars } from "./build-feishu-avatars.mjs";
import { stagePersonalComputerRuntime } from "./build-personal-computer.mjs";
import { themeBootPlugin } from "../shared/theme-boot.ts";
import { workspacePreloadPlugin } from "../shared/ui-preload.ts";
import { stagePdfRuntime } from "./stage-pdf-runtime.mjs";
const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const config = parse(readFileSync(path.join(root, "electron-builder.client.yml"), "utf8"));
const coreOnly = process.argv.includes("--core");
const shellOnly = process.argv.includes("--shell");
const headlessCore = process.argv.includes("--headless-core");
if (coreOnly && shellOnly) throw new Error("Choose either --core or --shell");
if (headlessCore && !coreOnly) throw new Error("--headless-core requires --core");
const output = path.join(root, headlessCore ? "dist-personal-headless" : "dist-personal");
if (!coreOnly) {
const platform = process.platform, arch = process.arch;
if (!["win32", "darwin"].includes(platform)) throw new Error("Personal desktop packaging supports Windows and macOS");
const electronDir = path.join(root, config.electronDist);
const electronExe = path.join(electronDir, platform === "darwin" ? "Electron.app/Contents/MacOS/Electron" : "electron.exe");
if (!existsSync(electronExe) || spawnSync(electronExe, ["-p", "process.versions.electron"], { env: { ...process.env, ELECTRON_RUN_AS_NODE: "1" }, encoding: "utf8", windowsHide: true }).stdout?.trim() !== config.electronVersion) {
  const electronRequire = createRequire(realpathSync(path.join(root, "node_modules/electron/package.json")));
  const cache = path.join(process.env.LOCALAPPDATA || path.join(os.homedir(), "AppData", "Local"), "electron", "Cache");
  const zipName = `electron-v${config.electronVersion}-${platform}-${arch}.zip`;
  let archive = existsSync(cache) ? readdirSync(cache).map((dir) => path.join(cache, dir, zipName)).find(existsSync) : undefined;
  if (!archive) archive = await (await import(pathToFileURL(electronRequire.resolve("@electron/get")).href)).downloadArtifact({ version: config.electronVersion, artifactName: "electron", platform, arch });
  const extract = (await import(pathToFileURL(electronRequire.resolve("@electron-internal/extract-zip")).href)).extract;
  mkdirSync(electronDir, { recursive: true }); await extract(archive, { dir: electronDir });
}
}
if (!coreOnly) await import("./build-client-executor.mjs");
if (shellOnly) { console.log("Desktop client runtime prepared"); process.exit(0); }
const serverOutput = path.join(output, "server");
const headlessForbidden = ["ui", "computer-runtime"];
if (headlessCore) {
  for (const dir of headlessForbidden) rmSync(path.join(serverOutput, dir), { recursive: true, force: true });
}
mkdirSync(path.join(serverOutput, "core"), { recursive: true });
// These SDKs resolve package data relative to their CommonJS entry at runtime.
const externalSdks = ["@larksuiteoapi/node-sdk", "@google-cloud/speech"];
async function stageExternalSdk(name) {
  const manifest = realpathSync(path.join(root, "node_modules", name, "package.json"));
  const sdk = JSON.parse(readFileSync(manifest, "utf8"));
  const destination = path.join(serverOutput, "core/node_modules", name);
  const entryOut = path.resolve(destination, sdk.main);
  const markerPath = path.join(destination, ".staged-version");
  const marker = `${sdk.version}|${sdk.main}|v1`;
  const hasProtos = name !== "@google-cloud/speech" || (existsSync(path.join(destination, "build/protos")) && existsSync(path.join(destination, "proto")));
  if (existsSync(markerPath) && readFileSync(markerPath, "utf8").trim() === marker && existsSync(entryOut) && hasProtos) {
    return;
  }
  await build({
    entryPoints: [path.resolve(path.dirname(manifest), sdk.main)], outfile: entryOut,
    bundle: true, platform: "node", target: "node22", format: "cjs", legalComments: "linked",
  });
  copyFileSync(manifest, path.join(destination, "package.json"));
  copyFileSync(path.join(path.dirname(manifest), "LICENSE"), path.join(destination, "LICENSE"));
  if (name === "@google-cloud/speech") {
    // gax and grpc-js look up .proto files from their build/src directory; the SDK bundle has the same layout.
    const gaxEntry = createRequire(manifest).resolve("google-gax");
    const grpcDir = path.dirname(createRequire(gaxEntry).resolve("@grpc/grpc-js/package.json"));
    cpSync(path.resolve(path.dirname(gaxEntry), "../protos"), path.join(destination, "build/protos"), { recursive: true });
    cpSync(path.join(grpcDir, "proto"), path.join(destination, "proto"), { recursive: true });
  }
  writeFileSync(markerPath, `${marker}\n`, "utf8");
}
const uiTask = headlessCore
  ? Promise.resolve()
  : (async () => {
      const { shell: htmlPreviewShell } = await import("./build-html-preview.mjs");
      await viteBuild({ configFile: false, root, plugins: [react(), tailwindcss(), themeBootPlugin(), workspacePreloadPlugin()], build: { outDir: path.join(serverOutput, "ui"), emptyOutDir: true } });
      await buildFeishuAvatars(root, path.join(serverOutput, "ui"));
      const webVersion = config.extraMetadata.version;
      if (typeof webVersion !== "string" || !/^\d+\.\d+\.\d+$/.test(webVersion)) throw new Error("Invalid NexBot release version");
      const indexHtml = path.join(serverOutput, "ui", "index.html");
      const html = readFileSync(indexHtml, "utf8");
      const revision = createHash("sha256").update(webVersion).update(html).digest("hex").slice(0, 16);
      const versionedHtml = html.replace("</head>", `<meta name="nexbot-web-version" content="${webVersion}"><meta name="nexbot-web-revision" content="${revision}"></head>`);
      writeFileSync(indexHtml, versionedHtml);
      writeFileSync(path.join(serverOutput, "ui", "personal.html"), versionedHtml);
      writeFileSync(path.join(serverOutput, "ui", "html-preview.html"), htmlPreviewShell);
    })();
const computerRuntimeTask = headlessCore
  ? Promise.resolve()
  : ["win32", "darwin", "linux"].includes(process.platform)
    ? stagePersonalComputerRuntime()
    : Promise.resolve();
// PDF.js keeps its fake-worker module adjacent and loads the canvas shim using
// createRequire. Ship only its pruned legacy Node runtime plus the required native binary.
const modules = path.join(serverOutput, "node_modules");
const { pdfRequire } = stagePdfRuntime(root, modules);
await Promise.all([
  computerRuntimeTask,
  uiTask,
  ...externalSdks.map(stageExternalSdk),
  build({ entryPoints: ["server/personal-os/index.ts", "server/personal-os/workspaces.ts", "server/personal-os/worker.ts"].map((file) => path.join(root, file)), outdir: path.join(serverOutput, "core"), bundle: true, platform: "node", target: "node22", format: "esm", legalComments: "linked", define: { PI_BUNDLED_NODE: "true" }, external: ["pdfjs-dist/legacy/build/pdf.mjs", ...externalSdks], banner: { js: "import { createRequire as nexCreateRequire } from 'node:module'; const require = nexCreateRequire(import.meta.url);" } }),
  build({ entryPoints: [path.join(root, "server/personal-os/service.ts")], outfile: path.join(serverOutput, "core/service.js"), bundle: true, platform: "node", target: "node24", format: "esm", legalComments: "linked", banner: { js: "import { createRequire as nexCreateRequire } from 'node:module'; const require = nexCreateRequire(import.meta.url);" } }),
]);
for (const file of ["schema.sql", "node-schema.sql", "agent-schema.sql", "memory-schema.sql", "memory-lifecycle-schema.sql", "client-schema.sql", "task-control-schema.sql", "identity-schema.sql"]) copyFileSync(path.join(root, "server", "personal-os", file), path.join(serverOutput, "core", file));
cpSync(path.join(root, "server/personal-os/skills"), path.join(serverOutput, "core/skills"), { recursive: true });
mkdirSync(path.join(serverOutput, "core/model-catalog"), { recursive: true });
copyFileSync(path.join(root, "server/model-catalog/models-dev.snapshot.json"), path.join(serverOutput, "core/model-catalog/models-dev.snapshot.json"));
const pi = JSON.parse(readFileSync(path.join(root, "node_modules/@earendil-works/pi-coding-agent/package.json"), "utf8"));
writeFileSync(path.join(serverOutput, "package.json"), JSON.stringify({ name: pi.name, version: pi.version, type: "module", piConfig: pi.piConfig }));
const licenseDir = path.join(serverOutput, "licenses"); mkdirSync(licenseDir, { recursive: true });
copyFileSync(pdfRequire.resolve("@napi-rs/canvas/LICENSE"), path.join(licenseDir, "canvas-LICENSE.txt"));
copyFileSync(path.join(root, "third_party/rakazo/LICENSE"), path.join(licenseDir, "Rakazo-LICENSE.txt"));
copyFileSync(path.join(root, "third_party/rakazo/README.md"), path.join(licenseDir, "Rakazo-NOTICE.md"));
copyFileSync(path.join(root, "third_party/agent-reach/LICENSE"), path.join(licenseDir, "AgentReach-LICENSE.txt"));
copyFileSync(path.join(root, "LICENSE"), path.join(serverOutput, "LICENSE-OpenMausBot.txt"));
copyFileSync(path.join(root, "NOTICE"), path.join(serverOutput, "NOTICE"));
copyFileSync(path.join(root, "deploy/core/README.md"), path.join(serverOutput, "README.md"));
const feishuSmoke = spawnSync(process.execPath, [path.join(root, "scripts/verify-packaged-feishu.mjs"), serverOutput], { stdio: "inherit" });
if (feishuSmoke.error) throw feishuSmoke.error;
if (feishuSmoke.status !== 0) throw new Error("Packaged Feishu registration check failed");
if (headlessCore) {
  for (const dir of headlessForbidden) {
    if (existsSync(path.join(serverOutput, dir))) {
      throw new Error(`Headless Core build must not include ${dir}: ${path.join(serverOutput, dir)}`);
    }
  }
}
console.log(headlessCore ? "Headless backend service build complete:" : "Backend service build complete:", serverOutput);
