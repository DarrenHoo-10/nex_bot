import { createServer } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { themeBootPlugin } from "../shared/theme-boot.ts";

// Keep one origin for cookies, Core's origin checks and Agent mode sockets.
export async function mountDevUi(core, designToken) {
  const preview = designToken ? await import("./preview-nexagent-team.mjs") : null;
  const hmrPath = "/__nexbot_hmr";
  const { host: localHost, port } = new URL(core.origin);
  // Browser cookies are shared across ports. Don't overwrite another local Core's session.
  const designCookie = `nex-design-${port}=${designToken}`;
  const ui = await createServer({
    configFile: false,
    appType: "mpa",
    plugins: [react(), tailwindcss(), themeBootPlugin()],
    optimizeDeps: { entries: ["index.html"] },
    server: {
      middlewareMode: true,
      hmr: { server: core.server, path: hmrPath },
      // Windows can lock packaged native binaries while a preview is running.
      watch: { ignored: ["**/dist-personal/**", "**/dist-native/**", "**/release/**", "**/build/**", "**/dist/**", "**/electron/resources/**"] },
    },
  });
  core.server.removeListener("upgrade", core.handleUpgrade);
  core.server.on("upgrade", (req, socket, head) => {
    if (req.url?.split("?")[0] === hmrPath) return;
    if (preview && req.headers.host === localHost && req.headers.origin === core.origin &&
        req.headers.cookie?.split(/;\s*/).includes(designCookie) && preview.handleAgentUpgrade(req, socket, head)) return;
    core.handleUpgrade(req, socket, head);
  });
  core.setRequestRouter(async (req, res) => {
    const url = new URL(req.url, core.origin);
    if (preview) {
      if (req.headers.host !== localHost || (req.headers.origin && req.headers.origin !== core.origin)) {
        res.writeHead(403).end();
        return true;
      }
      if (req.method === "GET" && (url.pathname === "/preview" || url.pathname === "/preview/agent")) {
        // Only the synthetic design account. Keep its token out of URLs and logs.
        res.writeHead(302, {
          Location: url.pathname === "/preview" ? "/" : preview.agentPage,
          "Set-Cookie": `${designCookie}; HttpOnly; SameSite=Strict; Path=/api/`,
          "Cache-Control": "no-store",
        }).end();
        return true;
      }
      if (url.pathname.startsWith("/api/") && req.headers.cookie?.split(/;\s*/).includes(designCookie)) {
        req.headers.cookie = `nex=${designToken}`;
        if (await preview.handleAgentRequest(req, res)) return true;
      }
    }
    if (url.pathname.startsWith("/api/") || url.pathname.startsWith("/feishu/") ||
        url.pathname === "/health" || url.pathname === "/html-preview.html") return false;
    if (url.pathname === "/personal.html") req.url = "/index.html" + url.search;
    ui.middlewares(req, res, () => { res.writeHead(404); res.end(); });
    return true;
  });
  return ui;
}
