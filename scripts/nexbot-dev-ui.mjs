import { createServer } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

// Keep one origin for cookies, Core's origin checks and Agent mode sockets.
export async function mountDevUi(core) {
  const hmrPath = "/__nexbot_hmr";
  const ui = await createServer({
    configFile: false,
    appType: "mpa",
    plugins: [react(), tailwindcss()],
    optimizeDeps: { entries: ["personal.html"] },
    server: { middlewareMode: true, hmr: { server: core.server, path: hmrPath } },
  });
  core.server.removeListener("upgrade", core.handleUpgrade);
  core.server.on("upgrade", (req, socket, head) => {
    if (req.url?.split("?")[0] !== hmrPath) core.handleUpgrade(req, socket, head);
  });
  core.setRequestRouter(async (req, res) => {
    const url = new URL(req.url, core.origin);
    if (url.pathname.startsWith("/api/") || url.pathname.startsWith("/feishu/") ||
        url.pathname === "/health" || url.pathname === "/html-preview.html") return false;
    if (url.pathname === "/" || url.pathname === "/index.html") req.url = "/personal.html" + url.search;
    ui.middlewares(req, res, () => { res.writeHead(404); res.end(); });
    return true;
  });
  return ui;
}
