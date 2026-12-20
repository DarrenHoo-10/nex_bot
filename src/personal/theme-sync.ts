import { THEME_COLOR_DARK, THEME_COLOR_LIGHT } from "../../shared/theme-boot";
import type { ThemePreference } from "./components/WorkspaceAccount";

const DARK_MEDIA_QUERY = "(prefers-color-scheme: dark)";
let lastNativeTheme: "light" | "dark" | undefined;

export function readThemePreference(): ThemePreference {
  try {
    const saved = localStorage.getItem("nexbot.theme");
    if (saved === "system" || saved === "light" || saved === "dark") return saved;
    // Before 2026-12-16 the only choice was a dark switch; an explicit dark choice carries over.
    return localStorage.getItem("nexbot.dark") === "1" ? "dark" : "system";
  } catch {
    return "system";
  }
}

export function systemPrefersDark(): boolean {
  return typeof window !== "undefined" && window.matchMedia?.(DARK_MEDIA_QUERY).matches === true;
}

export function resolveDarkTheme(
  preference: ThemePreference = readThemePreference(),
  systemDark: boolean = systemPrefersDark(),
): boolean {
  return preference === "dark" || (preference === "system" && systemDark);
}

export function applyDocumentTheme(dark: boolean): void {
  if (typeof document !== "undefined") {
    const root = document.documentElement;
    root.dataset.dark = dark ? "1" : "0";
    root.style.colorScheme = dark ? "dark" : "light";
    let meta = document.querySelector<HTMLMetaElement>('meta[name="theme-color"]');
    if (!meta && document.head) {
      meta = document.createElement("meta");
      meta.name = "theme-color";
      document.head.appendChild(meta);
    }
    if (meta) meta.content = dark ? THEME_COLOR_DARK : THEME_COLOR_LIGHT;
  }
  if (typeof window !== "undefined") {
    const next = dark ? "dark" : "light";
    const setTheme = (window as unknown as { nex?: { setTheme?(theme: "light" | "dark"): Promise<unknown> } }).nex?.setTheme;
    if (setTheme && next !== lastNativeTheme) {
      lastNativeTheme = next;
      void Promise.resolve(setTheme(next)).catch(() => {});
    }
  }
}

/** Reset cached native sync state between isolated test runs. */
export function resetNativeThemeSync(): void {
  lastNativeTheme = undefined;
}

/** Apply stored preference immediately and follow system changes when preference is "system". */
export function installThemeSync(): () => void {
  applyDocumentTheme(resolveDarkTheme());
  if (typeof window === "undefined") return () => {};
  const media = window.matchMedia?.(DARK_MEDIA_QUERY);
  if (!media) return () => {};
  const onChange = () => {
    if (readThemePreference() === "system") applyDocumentTheme(media.matches);
  };
  media.addEventListener?.("change", onChange);
  return () => media.removeEventListener?.("change", onChange);
}
