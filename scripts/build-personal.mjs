import { createHash } from "node:crypto";
import { build as viteBuild } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { mkdirSync, readFileSync, writeFileSync, realpathSync, existsSync, readdirSync } from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { createRequire } from "node:module";
import os from "node:os";
import { spawnSync } from "node:child_process";
import { parse } from "yaml";
import { buildFeishuAvatars } from "./build-feishu-avatars.mjs";
import { themeBootPlugin } from "../shared/theme-boot.ts";
import { workspacePreloadPlugin } from "../shared/ui-preload.ts";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const config = parse(readFileSync(path.join(root, "electron-builder.client.yml"), "utf8"));
const coreOnly = process.argv.includes("--core");
const shellOnly = process.argv.includes("--shell");
if (coreOnly && shellOnly) throw new Error("Choose either --core or --shell");

if (!coreOnly) {
  const platform = process.platform;
  const arch = process.arch;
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
    mkdirSync(electronDir, { recursive: true });
    await extract(archive, { dir: electronDir });
  }
  await import("./build-client-executor.mjs");
  if (shellOnly) {
    console.log("Desktop client runtime prepared");
    process.exit(0);
  }
}

// Web UI bundle served by Rust Core (/srv/nexbot-rust/ui) and reused by Windows/Android client builds.
const uiDir = path.join(root, "dist-personal/server/ui");
mkdirSync(uiDir, { recursive: true });
const { shell: htmlPreviewShell } = await import("./build-html-preview.mjs");
await viteBuild({
  configFile: false,
  root,
  plugins: [react(), tailwindcss(), themeBootPlugin(), workspacePreloadPlugin()],
  build: { outDir: uiDir, emptyOutDir: true },
});
await buildFeishuAvatars(root, uiDir);
const webVersion = config.extraMetadata.version;
if (typeof webVersion !== "string" || !/^\d+\.\d+\.\d+$/.test(webVersion)) throw new Error("Invalid NexBot release version");
const indexHtml = path.join(uiDir, "index.html");
const html = readFileSync(indexHtml, "utf8");
const revision = createHash("sha256").update(webVersion).update(html).digest("hex").slice(0, 16);
const versionedHtml = html.replace("</head>", `<meta name="nexbot-web-version" content="${webVersion}"><meta name="nexbot-web-revision" content="${revision}"></head>`);
writeFileSync(indexHtml, versionedHtml);
writeFileSync(path.join(uiDir, "personal.html"), versionedHtml);
writeFileSync(path.join(uiDir, "html-preview.html"), htmlPreviewShell);
console.log("Web UI build complete:", uiDir);
