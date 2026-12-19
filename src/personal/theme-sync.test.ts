// @vitest-environment happy-dom
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { THEME_BOOT_SCRIPT, THEME_COLOR_DARK, THEME_COLOR_LIGHT } from "../../shared/theme-boot";
import { applyDocumentTheme, installThemeSync, resetNativeThemeSync } from "./theme-sync";

function mockMatchMedia(initialDark: boolean) {
  let matches = initialDark;
  const listeners = new Set<() => void>();
  const media = {
    get matches() { return matches; },
    media: "(prefers-color-scheme: dark)",
    addEventListener: (_type: string, cb: () => void) => { listeners.add(cb); },
    removeEventListener: (_type: string, cb: () => void) => { listeners.delete(cb); },
  };
  vi.stubGlobal("matchMedia", vi.fn(() => media));
  return {
    setDark(next: boolean) {
      matches = next;
      for (const listener of listeners) listener();
    },
  };
}

function runBootScript() {
  // Execute the exact string injected into <head> before first paint.
  // eslint-disable-next-line no-new-func
  new Function(THEME_BOOT_SCRIPT)();
}

beforeEach(() => {
  localStorage.clear();
  delete document.documentElement.dataset.dark;
  document.documentElement.style.colorScheme = "";
  document.head.innerHTML = '<meta name="theme-color" content="#FFFFFF"/>';
  resetNativeThemeSync();
});

afterEach(() => {
  vi.unstubAllGlobals();
  delete (window as unknown as { nex?: unknown }).nex;
  resetNativeThemeSync();
});

describe("pre-first-paint theme boot script (D1)", () => {
  it("applies explicit dark and light preferences before first paint", () => {
    mockMatchMedia(false);
    localStorage.setItem("nexbot.theme", "dark");
    runBootScript();
    expect(document.documentElement.dataset.dark).toBe("1");
    expect(document.documentElement.style.colorScheme).toBe("dark");
    expect(document.querySelector<HTMLMetaElement>('meta[name="theme-color"]')?.content).toBe(THEME_COLOR_DARK);

    mockMatchMedia(true);
    localStorage.setItem("nexbot.theme", "light");
    runBootScript();
    expect(document.documentElement.dataset.dark).toBe("0");
    expect(document.documentElement.style.colorScheme).toBe("light");
    expect(document.querySelector<HTMLMetaElement>('meta[name="theme-color"]')?.content).toBe(THEME_COLOR_LIGHT);
  });

  it("falls back to legacy nexbot.dark=1 when nexbot.theme is unset, otherwise follows system", () => {
    mockMatchMedia(false);
    localStorage.setItem("nexbot.dark", "1");
    runBootScript();
    expect(document.documentElement.dataset.dark).toBe("1");
    expect(document.documentElement.style.colorScheme).toBe("dark");
    expect(document.querySelector<HTMLMetaElement>('meta[name="theme-color"]')?.content).toBe(THEME_COLOR_DARK);

    localStorage.clear();
    mockMatchMedia(true);
    runBootScript();
    expect(document.documentElement.dataset.dark).toBe("1");
    expect(document.querySelector<HTMLMetaElement>('meta[name="theme-color"]')?.content).toBe(THEME_COLOR_DARK);

    mockMatchMedia(false);
    runBootScript();
    expect(document.documentElement.dataset.dark).toBe("0");
    expect(document.querySelector<HTMLMetaElement>('meta[name="theme-color"]')?.content).toBe(THEME_COLOR_LIGHT);
  });
});

describe("runtime theme sync and Android native bridge (D1 + A1)", () => {
  it("updates html attributes, theme-color, and Android bridge without duplicate calls", () => {
    const setTheme = vi.fn().mockResolvedValue(undefined);
    (window as unknown as { nex?: { setTheme: typeof setTheme } }).nex = { setTheme };

    applyDocumentTheme(true);
    expect(document.documentElement.dataset.dark).toBe("1");
    expect(document.documentElement.style.colorScheme).toBe("dark");
    expect(document.querySelector<HTMLMetaElement>('meta[name="theme-color"]')?.content).toBe(THEME_COLOR_DARK);
    expect(setTheme).toHaveBeenCalledTimes(1);
    expect(setTheme).toHaveBeenLastCalledWith("dark");

    applyDocumentTheme(true);
    expect(setTheme).toHaveBeenCalledTimes(1);

    applyDocumentTheme(false);
    expect(document.documentElement.dataset.dark).toBe("0");
    expect(document.documentElement.style.colorScheme).toBe("light");
    expect(document.querySelector<HTMLMetaElement>('meta[name="theme-color"]')?.content).toBe(THEME_COLOR_LIGHT);
    expect(setTheme).toHaveBeenCalledTimes(2);
    expect(setTheme).toHaveBeenLastCalledWith("light");
  });

  it("follows system appearance changes only while preference is system", () => {
    const media = mockMatchMedia(false);
    const setTheme = vi.fn().mockResolvedValue(undefined);
    (window as unknown as { nex?: { setTheme: typeof setTheme } }).nex = { setTheme };

    const dispose = installThemeSync();
    expect(document.documentElement.dataset.dark).toBe("0");
    expect(setTheme).toHaveBeenLastCalledWith("light");

    media.setDark(true);
    expect(document.documentElement.dataset.dark).toBe("1");
    expect(setTheme).toHaveBeenLastCalledWith("dark");

    localStorage.setItem("nexbot.theme", "light");
    applyDocumentTheme(false);
    media.setDark(true);
    expect(document.documentElement.dataset.dark).toBe("0");

    dispose();
  });
});

describe("dark-mode structural CSS invariants (D2, D3, D4, D5)", () => {
  const read = (rel: string) => readFileSync(fileURLToPath(new URL(rel, import.meta.url)), "utf8");

  it("exposes Tone, Rakazo, and NexAgent --na-* variables on :root[data-dark=0|1]", () => {
    const plush = read("./plush.css");
    const backgrounds = [...plush.matchAll(/^  --background: (#[a-f0-9]{6});/gm)].map(match => match[1].toUpperCase());
    expect(backgrounds).toEqual([THEME_COLOR_LIGHT, THEME_COLOR_DARK]);
    const themeCss = read("./theme.css");
    const rakazoCss = read("./vendor/rakazo/tokens.css");
    expect(themeCss).toContain(':root[data-dark="0"],');
    expect(themeCss).toContain(':root[data-dark="1"],');
    expect(themeCss).toMatch(/:root\[data-dark="0"\],[\s\S]*?--na-paper:\s*#ffffff;/);
    expect(themeCss).toMatch(/:root\[data-dark="1"\],[\s\S]*?--na-paper:\s*#1e1e1c;/);
    expect(rakazoCss).toContain(':root[data-dark="0"],\n.rk-workspace[data-dark="0"]');
    expect(rakazoCss).toContain(':root[data-dark="1"],\n.rk-workspace[data-dark="1"]');
  });

  it("switches home.css dark mode to :root[data-dark=1] and defines --on-solid", () => {
    const homeCss = read("./home.css");
    const plush = read("./plush.css");
    const backgrounds = [...plush.matchAll(/^  --background: (#[a-f0-9]{6});/gm)].map(match => match[1].toUpperCase());
    expect(backgrounds).toEqual([THEME_COLOR_LIGHT, THEME_COLOR_DARK]);
    const themeCss = read("./theme.css");
    const requestModalCss = read("./cli-agents/request-modal.css");
    const dictationCss = read("./dictation/dictation.css");

    expect(homeCss).not.toContain("prefers-color-scheme: dark");
    expect(homeCss).toContain(':root[data-dark="1"] .home,');
    expect(homeCss).toContain(':root[data-dark="1"] .home-splash');

    expect(themeCss).toContain("--on-solid: #fdfdfc;");
    expect(themeCss).toContain("--on-solid: #111110;");
    expect(requestModalCss).toMatch(/\.na-request-minimized-cta\s*\{[^}]*background:\s*var\(--na-accent-solid\);[^}]*color:\s*var\(--on-solid\);/);

    expect(dictationCss).not.toContain("caret-color: #18181b;");
    expect(dictationCss).not.toContain("color-scheme: light;");
  });

  it("places Android WebView blur overrides in the final layer and preserves scroll-pill.has-new styling", () => {
    const themeCss = read("./theme.css");
    expect(themeCss).toContain("@layer theme, base, legacy, components, tone, plush, utilities, android;");
    const androidLayerStart = themeCss.lastIndexOf("@layer android {");
    expect(androidLayerStart).toBeGreaterThan(themeCss.lastIndexOf("@layer components {"));
    const androidLayer = themeCss.slice(androidLayerStart);
    for (const selector of [
      ".acct-menu",
      ".na-skin-popover",
      ".create-hub-dialog::backdrop",
      ".create-hub-vessel",
      ".create-hub-stage-btn::before",
      '.na-compose-pop[data-panel="context"]',
      ".hero-halo::before",
      ".composer.glass",
      ".scroll-pill:not(.has-new)",
    ]) {
      expect(androidLayer).toContain(selector);
    }
    expect(themeCss).not.toMatch(/html\[data-platform="android"\]\s+\.rk-workspace\s+\.scroll-pill\s*\{[^}]*background:/);
  });
});
