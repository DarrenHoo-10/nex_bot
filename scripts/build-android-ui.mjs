import { build } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { cpSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import path from "node:path";
import { androidViewportUnits } from "./android-viewport.mjs";
import { htmlPreviewShell } from "../shared/html-preview-shell.mjs";
import { THEME_COLOR_LIGHT, themeBootPlugin } from "../shared/theme-boot.ts";
import { workspacePreloadPlugin } from "../shared/ui-preload.ts";

const root = fileURLToPath(new URL("../", import.meta.url));
const input = path.join(root, "android/app/build/ui-entry");
mkdirSync(input, { recursive: true });
const viewport = "width=device-width, initial-scale=1, minimum-scale=1, maximum-scale=1, user-scalable=no, viewport-fit=cover";
writeFileSync(path.join(input, "index.html"), `<!doctype html><html lang="zh-CN"><head><meta charset="UTF-8"><meta name="viewport" content="${viewport}"><meta name="color-scheme" content="light dark"><meta name="theme-color" content="${THEME_COLOR_LIGHT}"><title>NexBot</title></head><body><div id="root"></div><script type="module" src="/src/personal/android-entry.ts"></script></body></html>`);
await build({ configFile: false, root, plugins: [tailwindcss(), androidViewportUnits(), react(), themeBootPlugin(), workspacePreloadPlugin()], publicDir: false, build: {
  target: "chrome100", outDir: path.join(root, "android/app/build/generated/workspaceAssets/workspace"), emptyOutDir: true,
  rollupOptions: { input: path.join(input, "index.html") },
} });
// Vite preserves an HTML entry's path relative to root.
const { readFileSync } = await import("node:fs");
const output = path.join(root, "android/app/build/generated/workspaceAssets/workspace");
writeFileSync(path.join(output, "index.html"), readFileSync(path.join(output, "android/app/build/ui-entry/index.html")));
rmSync(path.join(output, "android"), { recursive: true, force: true });
writeFileSync(path.join(output, "html-preview.html"), htmlPreviewShell());
// Plush avatar layers and brand icons use stable public URLs and must be available offline.
cpSync(path.join(root, "public/companions"), path.join(output, "companions"), { recursive: true });
cpSync(path.join(root, "public/brand"), path.join(output, "brand"), { recursive: true });
