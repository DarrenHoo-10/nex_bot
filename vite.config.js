import { fileURLToPath } from "node:url";
import { defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { HTML_PREVIEW_CSP, htmlPreviewShell } from './shared/html-preview-shell.mjs';
import { themeBootPlugin } from './shared/theme-boot.ts';
export default defineConfig({
    plugins: [react(), tailwindcss(), themeBootPlugin(), {
            name: 'html-preview-shell',
            configureServer(server) {
                server.middlewares.use((request, response, next) => {
                    if (request.method !== 'GET' || request.url?.split('?')[0] !== '/html-preview.html') {
                        next();
                        return;
                    }
                    response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store', 'Content-Security-Policy': HTML_PREVIEW_CSP + "; sandbox allow-scripts; frame-ancestors 'self'" });
                    response.end(htmlPreviewShell());
                });
            },
        }],
    test: {
        environment: "node",
        // Only the core path is tested: NexBot Core (with Agent mode), its web UI and the
        // contracts they share. Everything else was removed on 2026-11-21 (AGENTS.md).
        include: [
            "server/personal-os/**/*.test.ts",
            "src/personal/**/*.test.{ts,tsx}",
            "shared/**/*.test.ts",
        ],
        setupFiles: ["server/testing/setup.ts"],
        // the suite spawns fake provider CLIs and a real harness server;
        // parallel files introduce load-sensitive flakes for no win
        fileParallelism: false,
        testTimeout: 20_000,
        hookTimeout: 30_000,
    },
    resolve: {
        alias: {
            "@": fileURLToPath(new URL("./src", import.meta.url)),
        },
    },
    server: {
        // IPv4 explicitly — a bare ::1 bind makes localhost a coin-flip for
        // clients that resolve IPv4 first
        host: "127.0.0.1",
        port: Number(process.env.OMB_UI_PORT) || 5199,
        // packager output lands inside the repo — its HTML files must never
        // trigger dev full-page reloads
        watch: {
            ignored: ["**/release/**", "**/build/**", "**/dist/**", "**/electron/resources/**"],
        },
        // the harness server owns every provider process; the app only ever
        // talks to /api — clients hold no transports
        proxy: {
            "/api": {
                ws: true,
                target: `http://127.0.0.1:${process.env.OMB_PORT || process.env.OGB_PORT || 8799}`,
            },
            "/.well-known/openmausbot/environment": {
                target: `http://127.0.0.1:${process.env.OMB_PORT || process.env.OGB_PORT || 8799}`,
            },
        },
    },
});
