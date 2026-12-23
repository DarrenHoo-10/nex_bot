import { randomBytes } from "node:crypto";
import { spawnSync } from "node:child_process";
import { EventEmitter } from "node:events";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { PassThrough } from "node:stream";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ClientUpdateSource, parseManifest } from "./client-updates.ts";
import { normalizePairingCode, PAIRING_CODE_TTL_MS } from "./devices.ts";
import { createPersonalApp } from "./index.ts";
import { linuxInstallCommand, linuxInstallScript } from "./linux-install.ts";
import { toolCatalog } from "./tool-catalog.ts";
import { NEX_MCP_TOOL_NAMES, sessionInstruction } from "./cli-agents-node/team-cli.ts";
import { captureLoginEnv, coreOrigin, EXIT_NOT_PAIRED, main, parseArgs, parseLoginEnv } from "./linux-node.ts";
const cleanup = [];
afterEach(async () => {
    vi.useRealTimers();
    for (const step of cleanup.splice(0).reverse())
        await step();
});
async function core() {
    const root = mkdtempSync(path.join(os.tmpdir(), "nex-linux-node-"));
    const token = "synthetic-linux-owner";
    const app = await createPersonalApp({ dir: path.join(root, "core"), key: randomBytes(32), token, memoryRuntime: false, identity: false, hostDevice: false });
    cleanup.push(() => rmSync(root, { recursive: true, force: true }), () => app.close());
    return { app, root };
}
function io(home) {
    const lines = [];
    return { lines, out: (line) => lines.push(line), err: (line) => lines.push(line), env: { NEXBOT_NODE_HOME: home }, fetch };
}
describe("Linux pairing codes", () => {
    it("hands the AI a one-time install command and pairs exactly one Linux device with it", async () => {
        const { app } = await core();
        // What device.linux_command (NexBot) and `nex linux command` (NexAgent) return.
        const issued = app.runtime.linuxCommand();
        const code = /--code (\S+)$/.exec(issued.command)?.[1] ?? "";
        expect(code).toMatch(/^[2-9A-HJ-NP-Z]{4}-[2-9A-HJ-NP-Z]{4}-[2-9A-HJ-NP-Z]{4}$/);
        expect(issued.command).toBe(linuxInstallCommand(app.origin, code));
        expect(issued.expiresAt - Date.now()).toBeGreaterThan(PAIRING_CODE_TTL_MS - 60_000);
        const pairing = { code };
        // Typed by hand: lower case, no dashes.
        const typed = pairing.code.toLowerCase().replace(/-/g, "");
        const claim = (code) => fetch(`${app.origin}/api/devices/claim`, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ code, name: "build-box" }) });
        const first = await claim(typed);
        expect(first.status).toBe(200);
        const device = await first.json();
        expect(device.token.length).toBeGreaterThan(20);
        expect(app.store.get("SELECT name,platform,session_id FROM devices WHERE id=?", device.deviceId)).toEqual({ name: "build-box", platform: "linux", session_id: null });
        expect((await claim(pairing.code)).status).toBe(404);
        expect((await claim("AAAA-BBBB-CCCC")).status).toBe(404);
    });
    it("refuses an expired code", async () => {
        const { app } = await core();
        vi.useFakeTimers({ toFake: ["Date"] });
        const { code } = app.gateway.createPairingCode();
        expect(app.gateway.ownsPairingCode(code)).toBe(true);
        vi.setSystemTime(Date.now() + PAIRING_CODE_TTL_MS + 1);
        expect(app.gateway.ownsPairingCode(code)).toBe(false);
        expect(app.gateway.claimPairingCode(code, "late")).toBeUndefined();
    });
    it("normalizes what a person types", () => {
        expect(normalizePairingCode(" ab2c-def3 ghjk ")).toBe("AB2CDEF3GHJK");
        expect(normalizePairingCode(42)).toBe("");
    });
    it("serves the install script with this Core baked in", async () => {
        const { app } = await core();
        const response = await fetch(`${app.origin}/api/client/linux/install.sh`);
        expect(response.status).toBe(200);
        expect(response.headers.get("content-type")).toContain("text/x-shellscript");
        const script = await response.text();
        expect(script.startsWith("#!/bin/sh\n")).toBe(true);
        expect(script).toContain(`CORE='${app.origin}'`);
    });
});
describe("AI entry points", () => {
    it("offers the install command to assistants and NexAgent sessions", () => {
        expect(toolCatalog.some((entry) => entry.action === "device.linux_command")).toBe(true);
        expect(NEX_MCP_TOOL_NAMES).toContain("nex_linux_command");
        expect(sessionInstruction("off")).toContain("nex linux command");
    });
});
describe("install script", () => {
    it("quotes the Core address and parses as POSIX sh", () => {
        expect(linuxInstallCommand("https://bot.example.test/ignored", "ABCD-EFGH-JKLM")).toBe("curl -fsSL 'https://bot.example.test/api/client/linux/install.sh' | sh -s -- --code ABCD-EFGH-JKLM");
        const script = linuxInstallScript("https://bot.example.test");
        expect(script).not.toMatch(/\$\{(?!SUDO_USER:-\})/);
        const checker = ["dash", "sh"].find((shell) => spawnSync(shell, ["-c", "exit 0"]).status === 0);
        if (process.platform === "win32" || !checker)
            return;
        const dir = mkdtempSync(path.join(os.tmpdir(), "nex-linux-install-"));
        cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
        writeFileSync(path.join(dir, "install.sh"), script);
        const result = spawnSync(checker, ["-n", path.join(dir, "install.sh")], { encoding: "utf8" });
        expect(result.stderr).toBe("");
        expect(result.status).toBe(0);
    });
});
describe("Linux node releases", () => {
    it("relays the Linux node through Core and keeps it off the download page", async () => {
        const sha = "b".repeat(64);
        const file = "nexbot-node-0.1.0-linux-x64.tar.gz";
        const key = `nexbot/releases/nexbot-linux-v0.1.0/${file}`;
        const bytes = Buffer.from("tarball");
        const source = new ClientUpdateSource({
            manifest: async () => parseManifest({ version: 1, tag: "nexbot-linux-v0.1.0", publishedAt: "", notes: "", platforms: { "linux-x64": { version: "0.1.0", file, key, size: bytes.length, sha256: sha } } }),
            signedUrl: (value) => `https://mirror.test/${value}`,
            download: async (value) => { if (value !== key)
                throw new Error("unexpected key"); return new Response(bytes); },
        });
        expect(await source.check("linux-x64", "0.0.0", "https://core.test")).toMatchObject({ available: true, version: "0.1.0", sha256: sha, url: `https://core.test/api/client/installer/linux-x64/${file}` });
        expect(await source.check("linux-arm64", "0.0.0", "https://core.test")).toMatchObject({ available: false });
        expect((await source.installer("linux-x64", file))?.type).toBe("application/gzip");
        expect(await source.installer("linux-x64", "other.tar.gz")).toBeUndefined();
        expect(Object.keys((await source.downloads()) ?? {})).toEqual([]);
    });
});
describe("nexbot-node command line", () => {
    it("parses commands and flags", () => {
        expect(parseArgs(["pair", "--core", "https://x.test", "--code=AB-CD", "--force"])).toEqual({ command: "pair", flags: { core: "https://x.test", code: "AB-CD", force: true } });
        expect(parseArgs([])).toEqual({ command: "help", flags: {} });
        expect(() => parseArgs(["pair", "--core"])).toThrow("--core 缺少取值");
        expect(() => parseArgs(["status", "stray"])).toThrow("未知参数");
    });
    it("accepts HTTPS or private HTTP Core addresses only", () => {
        expect(coreOrigin("https://bot.example.test/path")).toBe("https://bot.example.test");
        expect(coreOrigin("http://10.73.236.92:8799")).toBe("http://10.73.236.92:8799");
        expect(() => coreOrigin("http://bot.example.test")).toThrow();
        expect(() => coreOrigin("https://user:pw@bot.example.test")).toThrow();
    });
    it("reads the login shell environment between its markers", async () => {
        expect(parseLoginEnv(`noise NEXBOT_ENV_START_1PATH=/usr/bin\0HTTPS_PROXY=http://p:1\0_=x\0bad name=1NEXBOT_ENV_END_1 tail`, "NEXBOT_ENV_START_1", "NEXBOT_ENV_END_1"))
            .toEqual({ PATH: "/usr/bin", HTTPS_PROXY: "http://p:1" });
        expect(parseLoginEnv("no markers", "A", "B")).toBeUndefined();
        const child = Object.assign(new EventEmitter(), { stdout: new PassThrough(), pid: undefined, kill: () => true });
        const captured = captureLoginEnv({ fallback: { HOME: "/home/u" }, shell: "/bin/bash", nonce: "n", spawnImpl: () => child });
        child.stdout.end("rc noise NEXBOT_ENV_START_nPATH=/opt/bin\0NEXBOT_ENV_END_n");
        setTimeout(() => child.emit("close", 0), 10);
        expect(await captured).toEqual({ env: { HOME: "/home/u", PATH: "/opt/bin" }, source: "login-shell" });
        const silent = Object.assign(new EventEmitter(), { stdout: new PassThrough(), pid: undefined, kill: () => true });
        expect(await captureLoginEnv({ fallback: { HOME: "/h" }, shell: "/bin/sh", timeoutMs: 20, spawnImpl: () => silent })).toEqual({ env: { HOME: "/h" }, source: "fallback" });
    });
    it("pairs with a code, reports its state and signs out by removing itself from Core", async () => {
        const { app, root } = await core();
        const home = path.join(root, "node-home");
        const cli = io(home);
        expect(await main(["status", "--quiet"], cli)).toBe(EXIT_NOT_PAIRED);
        const { code } = app.gateway.createPairingCode();
        expect(await main(["pair", "--core", app.origin, "--code", code, "--name", "dev-box"], cli)).toBe(0);
        expect(cli.lines).toContain("已配对：dev-box");
        expect(await main(["status", "--quiet"], cli)).toBe(0);
        await expect(main(["pair", "--core", app.origin, "--code", code], cli)).rejects.toThrow("已经配对");
        const device = app.store.get("SELECT id FROM devices WHERE name='dev-box' AND status='bound'");
        expect(device).toBeDefined();
        expect(await main(["logout"], cli)).toBe(0);
        expect(cli.lines.at(-1)).toBe("已退出，设备已从 NexBot 移除");
        expect(app.store.get("SELECT status FROM devices WHERE id=?", String(device.id))).toEqual({ status: "revoked" });
        expect(await main(["status", "--quiet"], cli)).toBe(EXIT_NOT_PAIRED);
    });
});
