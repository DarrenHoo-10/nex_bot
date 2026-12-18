import { createHash, randomBytes } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, expect, it } from "vitest";
import { createPersonalApp } from "./index.ts";
import { injectThemeBootScript, THEME_BOOT_SCRIPT } from "../../shared/theme-boot.ts";
import viteConfig from "../../vite.config.ts";

const repoRoot = fileURLToPath(new URL("../../", import.meta.url));
const cleanup: Array<() => Promise<unknown>> = [];

afterEach(async () => {
  for (const close of cleanup.splice(0).reverse()) await close();
});

function sha256Source(script: string): string {
  return `'sha256-${createHash("sha256").update(script, "utf8").digest("base64")}'`;
}

function runViteThemeBootPlugin(html: string): string {
  const plugins = Array.isArray(viteConfig.plugins) ? viteConfig.plugins : [];
  const plugin = plugins.find(
    (item): item is { name: string; transformIndexHtml: { handler(html: string): string } } =>
      Boolean(item && typeof item === "object" && "name" in item && item.name === "theme-boot"),
  );
  if (!plugin) throw new Error("theme-boot plugin missing from vite.config.ts");
  return plugin.transformIndexHtml.handler(html);
}

it("aligns the server CSP script-src hash with the exact inline boot script injected into index.html", async () => {
  const rawHtml = readFileSync(path.join(repoRoot, "index.html"), "utf8");
  expect(rawHtml).toContain('<meta name="color-scheme" content="light dark"/>');
  expect(rawHtml).toContain('<meta name="theme-color"');

  const transformed = runViteThemeBootPlugin(rawHtml);
  expect(transformed).toBe(injectThemeBootScript(rawHtml));

  const head = transformed.slice(transformed.indexOf("<head>"), transformed.indexOf("</head>"));
  const match = head.match(/<script>([\s\S]*?)<\/script>/);
  expect(match).not.toBeNull();
  const injectedBody = match![1];
  expect(injectedBody).toBe(THEME_BOOT_SCRIPT);

  const expectedHash = sha256Source(injectedBody);

  const dir = mkdtempSync(path.join(os.tmpdir(), "nex-theme-boot-"));
  cleanup.push(async () => {
    if (path.dirname(dir).toLowerCase() !== os.tmpdir().toLowerCase() || !path.basename(dir).startsWith("nex-theme-boot-")) {
      throw new Error("Unsafe cleanup");
    }
    rmSync(dir, { recursive: true, force: true });
  });
  const app = await createPersonalApp({
    dir,
    key: randomBytes(32),
    token: "synthetic-theme-csp-owner",
    identity: false,
    memoryRuntime: false,
    hostDevice: false,
    modelCatalog: { fetchDisabled: true, readSnapshot: () => undefined, log: () => {} },
  });
  cleanup.push(() => app.close());

  const response = await fetch(`${app.origin}/health`);
  expect(response.status).toBe(200);
  const csp = response.headers.get("content-security-policy") ?? "";
  const scriptSrc = csp.split(";").map((part) => part.trim()).find((part) => part.startsWith("script-src "));
  expect(scriptSrc).toBe(`script-src 'self' ${expectedHash}`);

  // Android WebView's own CSP header must allow the exact same inline script hash.
  const androidWorkspace = readFileSync(
    path.join(repoRoot, "android/app/src/main/kotlin/com/nexorai/nexbot/ui/WorkspaceScreen.kt"),
    "utf8",
  );
  expect(androidWorkspace).toContain(`THEME_BOOT_CSP_HASH = "${expectedHash}"`);
});

it("injects the boot script in the production, Android and dev preview builds, which run Vite with configFile: false", () => {
  for (const script of ["scripts/build-personal.mjs", "scripts/build-android-ui.mjs", "scripts/nexbot-dev-ui.mjs"]) {
    const source = readFileSync(path.join(repoRoot, script), "utf8");
    expect(source).toContain('from "../shared/theme-boot.ts"');
    expect(source).toMatch(/plugins: \[[^\]]*themeBootPlugin\(\)[^\]]*\]/);
  }
});
