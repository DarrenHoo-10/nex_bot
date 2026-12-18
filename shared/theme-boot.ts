export const THEME_COLOR_LIGHT = "#FFFFFF";
export const THEME_COLOR_DARK = "#161616";

/**
 * Synchronous pre-first-paint appearance boot script injected into <head>.
 * Kept in a single shared constant so Vite HTML injection and server/Android CSP
 * SHA-256 hashes always derive from the exact same script bytes.
 */
export const THEME_BOOT_SCRIPT =
  `(function(){var s,l;try{s=localStorage.getItem("nexbot.theme");l=localStorage.getItem("nexbot.dark");}catch(_){}var p=s==="light"||s==="dark"||s==="system"?s:l==="1"?"dark":"system";var d=p==="dark"||(p==="system"&&typeof matchMedia==="function"&&matchMedia("(prefers-color-scheme: dark)").matches);var r=document.documentElement;r.dataset.dark=d?"1":"0";r.style.colorScheme=d?"dark":"light";var m=document.querySelector('meta[name="theme-color"]');if(!m&&document.head){m=document.createElement("meta");m.name="theme-color";document.head.appendChild(m);}if(m)m.content=d?"${THEME_COLOR_DARK}":"${THEME_COLOR_LIGHT}";})();`;

export function injectThemeBootScript(html: string): string {
  return html.replace("</head>", `<script>${THEME_BOOT_SCRIPT}</script></head>`);
}

/** Vite plugin shared by vite.config.ts and the production build scripts (which run Vite with configFile: false). */
export function themeBootPlugin() {
  return { name: "theme-boot", transformIndexHtml: { order: "pre" as const, handler: injectThemeBootScript } };
}
