// Sessions that run outside nex_bot's terminals: a Claude inbox, a shared Codex daemon and
// Codex App chats that live only in the App's database. Everything here is synthetic: an
// in-process inbox server, a fake JSON-RPC daemon peer and a sqlite file made for the test.
import { spawn } from "node:child_process";
import { appendFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, statSync, utimesSync, writeFileSync } from "node:fs";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { CliAgentBridge } from "./bridge.ts";
import { FakeHc } from "./fake-hc.ts";
import { HookServer } from "./hooks.ts";
import { keyFileName } from "./inbox.ts";
import { isCodexHostProcessName, snapshotPosixNativeProcesses, snapshotWindowsNativeProcesses, } from "./native-identity.ts";
import { scanLive } from "./claude.ts";
const CID = (n) => `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`;
const XID = (n) => `019a0000-0000-7000-8000-${String(n).padStart(12, "0")}`;
const LSTART = "Sun Nov 15 09:00:00 2026";
const TOKEN = "bridge-test-token-" + "z".repeat(20);
const run = async (_file, args) => ({ code: 0, stdout: args[args.length - 1].split(",").map((p) => `${p} ${LSTART}`).join("\n") });
let root;
let claudeDir;
let codexHome;
let workDir;
let servers = [];
const bridges = [];
beforeEach(() => {
    root = mkdtempSync(path.join(os.tmpdir(), "cli-outside-"));
    claudeDir = path.join(root, "claude");
    codexHome = path.join(root, "codex");
    workDir = path.join(root, "work");
    for (const dir of [path.join(root, "data"), path.join(root, "home"), claudeDir, codexHome, workDir])
        mkdirSync(dir, { recursive: true });
});
afterEach(async () => {
    for (const bridge of bridges.splice(0))
        await bridge.detach();
    for (const server of servers)
        await new Promise((resolve) => server.close(() => resolve()));
    servers = [];
    rmSync(root, { recursive: true, force: true });
});
function setup(extra = {}) {
    const messages = [];
    const bridge = new CliAgentBridge({
        dir: path.join(root, "data"),
        hc: new FakeHc(),
        binary: path.resolve("C:\\fake\\herdr-core\\herdr-core.exe"),
        claudeDirs: [claudeDir],
        codexHomes: [codexHome],
        discovery: { claudeLive: { isAlive: () => true, start: { platform: "linux", run } }, codex: { writer: () => "no" }, coalesceMs: 0, liveMs: 50, historyMs: 100 },
        resolveCli: async () => null,
        cliVersion: async () => "9.9.9",
        homedir: path.join(root, "home"),
        readerPollMs: 40,
        coalesceMs: 5,
        pluginDir: null,
        inboxConfirmMs: 1500,
        ...extra,
    });
    bridges.push(bridge);
    const link = { json: (message) => (messages.push(message), true), binary: () => true };
    let counter = 0;
    const call = async (op, args) => {
        const opId = `op-${++counter}`;
        bridge.handle({ type: "cli.op", opId, op, args, deadlineMs: 10_000 });
        await until(() => messages.some((m) => m.type === "cli.reply" && m.opId === opId));
        return messages.find((m) => m.type === "cli.reply" && m.opId === opId);
    };
    const start = async (extraConfig) => {
        await bridge.prepare();
        bridge.setScope("https://core.test", "ws-1");
        bridge.link(link);
        await until(() => messages.some((m) => m.type === "cli.sessions"));
        if (extraConfig) {
            bridge.handle({
                type: "cli.team.config",
                config: { dispatchMode: "prompt", allowNexInAsk: true, ...extraConfig },
            });
        }
    };
    return { bridge, messages, link, call, start };
}
async function until(check, ms = 5000) {
    const end = Date.now() + ms;
    while (!check()) {
        if (Date.now() > end)
            throw new Error("timed out");
        await new Promise((resolve) => setTimeout(resolve, 10));
    }
}
// ---------------------------------------------------------------------------
// Claude inbox
function inboxName() {
    const id = Math.random().toString(16).slice(2, 10);
    return process.platform === "win32" ? `\\\\.\\pipe\\nex-bridge-${id}` : path.join(root, `inbox-${id}.sock`);
}
async function inbox(onLine) {
    const state = { socketPath: inboxName(), lines: [] };
    const server = net.createServer((socket) => {
        let buffer = "";
        socket.setEncoding("utf8");
        socket.on("data", (chunk) => {
            buffer += chunk;
            let at = buffer.indexOf("\n");
            while (at >= 0) {
                const line = buffer.slice(0, at);
                buffer = buffer.slice(at + 1);
                state.lines.push(line);
                onLine?.(line);
                at = buffer.indexOf("\n");
            }
        });
        socket.on("error", () => { });
    });
    servers.push(server);
    await new Promise((resolve, reject) => {
        server.once("error", reject);
        server.listen(state.socketPath, resolve);
    });
    return state;
}
function liveClaude(pid, id, status, extra = {}) {
    const folder = path.join(claudeDir, "projects", "proj");
    mkdirSync(folder, { recursive: true });
    const transcript = path.join(folder, `${id}.jsonl`);
    writeFileSync(transcript, JSON.stringify({ type: "user", uuid: "u-1", timestamp: new Date(Date.now() - 60_000).toISOString(), cwd: workDir, message: { role: "user", content: "earlier" } }) + "\n");
    const old = new Date(Date.now() - 60_000);
    utimesSync(transcript, old, old);
    mkdirSync(path.join(claudeDir, "sessions"), { recursive: true });
    writeFileSync(path.join(claudeDir, "sessions", `${pid}.json`), JSON.stringify({ pid, sessionId: id, cwd: workDir, entrypoint: "cli", status, procStart: LSTART, updatedAt: Date.now(), ...extra }));
    return transcript;
}
function writeKey(pid, socketPath) {
    writeFileSync(path.join(claudeDir, "sessions", keyFileName(pid, socketPath)), JSON.stringify({ peerToken: TOKEN, procStartFt: "1", pidDomain: "x" }));
}
describe("native nex launcher and native session identity", () => {
    function runNativeScript(scriptPath, args, options = {}) {
        return new Promise((resolve) => {
            const child = spawn(process.execPath, [scriptPath, ...args], {
                cwd: options.cwd ?? workDir,
                env: { PATH: process.env.PATH, SystemRoot: process.env.SystemRoot, ...options.env },
                stdio: ["pipe", "pipe", "pipe"],
                windowsHide: true,
            });
            if (child.pid)
                options.onSpawn?.(child.pid);
            let stdout = "";
            let stderr = "";
            if (options.closeStdoutEarly) {
                child.stdout.destroy();
            }
            else {
                child.stdout.on("data", (chunk) => { stdout += chunk.toString("utf8"); });
            }
            child.stderr.on("data", (chunk) => { stderr += chunk.toString("utf8"); });
            if (options.stdin !== undefined) {
                child.stdin.on("error", () => undefined);
                child.stdin.end(options.stdin);
            }
            else {
                child.stdin.end();
            }
            child.on("close", (code) => resolve({ code: code ?? 1, stdout, stderr }));
        });
    }
    function makeProcTable(entries) {
        const table = new Map(entries.map((entry) => [entry.pid, entry]));
        return {
            table,
            reader: async () => new Map(table),
            registerChild(pid, ppid = process.pid, name = "node") {
                table.set(pid, { pid, ppid, createTime: LSTART, name });
            },
        };
    }
    function postHttpJson(url, token, body) {
        return new Promise((resolve, reject) => {
            const parsed = new URL(url);
            const raw = JSON.stringify(body);
            const req = http.request({
                hostname: parsed.hostname,
                port: parsed.port,
                path: parsed.pathname,
                method: "POST",
                headers: {
                    "Content-Type": "application/json; charset=utf-8",
                    "Content-Length": Buffer.byteLength(raw),
                    Authorization: `Bearer ${token}`,
                },
            }, (res) => {
                const chunks = [];
                res.on("data", (chunk) => chunks.push(chunk));
                res.on("end", () => {
                    try {
                        resolve({ status: res.statusCode ?? 0, body: JSON.parse(Buffer.concat(chunks).toString("utf8")) });
                    }
                    catch (error) {
                        reject(error);
                    }
                });
            });
            req.on("error", reject);
            req.end(raw);
        });
    }
    it("publishes native.json only while linked, resolves same-directory Claude sessions by PID+procStart, rotates tokens, and resets crossDevice on unlink/relink", async () => {
        const home = path.join(root, "home");
        const bin = path.join(home, ".nexbot", "bin");
        const endpoint = path.join(root, "data", "cli-agents-bin", "native.json");
        const legacyEndpoint = path.join(root, "data", "cli-agents-bin", "open.json");
        const nexScript = path.join(root, "data", "cli-agents-bin", "nex.mjs");
        const launcher = path.join(bin, process.platform === "win32" ? "nex.cmd" : "nex");
        const existing = path.join(home, ".claude", "skills", "nex-open");
        mkdirSync(existing, { recursive: true });
        writeFileSync(path.join(existing, "SKILL.md"), "user skill");
        const staleManaged = path.join(home, ".codex", "skills", "nex-open");
        mkdirSync(staleManaged, { recursive: true });
        writeFileSync(path.join(staleManaged, "SKILL.md"), "<!-- NexBot managed nex-open launcher -->\nstale skill\n");
        workDir = realpathSync(workDir);
        // Two live native Claude sessions in the EXACT same directory.
        liveClaude(4101, CID(1), "idle");
        liveClaude(4102, CID(2), "idle");
        const procs = makeProcTable([
            { pid: 4101, ppid: 1, createTime: LSTART, name: "claude" },
            { pid: 4102, ppid: 1, createTime: LSTART, name: "claude" },
            { pid: process.pid, ppid: 4102, createTime: LSTART, name: "node" },
        ]);
        const t = setup({ nativeNex: true, nativeProcessTable: procs.reader });
        expect(existsSync(launcher)).toBe(false);
        await t.start();
        await until(() => existsSync(endpoint));
        await until(() => t.bridge.sessions().length === 2);
        const credentials = JSON.parse(readFileSync(endpoint, "utf8"));
        expect(credentials.token).toMatch(/^native\.[0-9a-f]{64}$/);
        expect(existsSync(legacyEndpoint)).toBe(false);
        if (process.platform !== "win32")
            expect(statSync(endpoint).mode & 0o077).toBe(0);
        expect(readFileSync(launcher, "utf8")).not.toContain(credentials.token);
        expect(existsSync(path.join(staleManaged, "SKILL.md"))).toBe(false);
        expect(readFileSync(path.join(existing, "SKILL.md"), "utf8")).toBe("user skill");
        const invoke = (args, env) => runNativeScript(nexScript, args, { env, onSpawn: (pid) => procs.registerChild(pid) });
        // Before Core pushes `crossDevice: true`, native collaboration is gated off.
        const gated = await invoke(["devices", "--json"]);
        expect(gated.code).toBe(1);
        expect(JSON.parse(gated.stdout).error).toContain("升级 Core");
        expect(t.messages.filter((m) => m.type === "cli.team.call")).toHaveLength(0);
        // Enable unified collaboration on the current link.
        t.bridge.handle({ type: "cli.team.config", config: { dispatchMode: "prompt", allowNexInAsk: true, crossDevice: true } });
        // Non-team, worker, removed `open`, and hook-only commands are blocked in native mode.
        for (const blocked of [
            ["open", "codex", "--json"],
            ["secret", "list", "--json"],
            ["todo", "list", "--json"],
            ["memory", "status", "--json"],
            ["kb", "list", "--json"],
            ["linux", "command", "--json"],
            ["task", "--json"],
            ["pull", "--json"],
            ["pull-ack", "--json"],
        ]) {
            const res = await invoke(blocked);
            expect(res.code, blocked.join(" ")).toBe(1);
        }
        expect(t.messages.filter((m) => m.type === "cli.team.call")).toHaveLength(0);
        // Ancestor chain points at PID 4102 -> resolves strictly to CID(2) with top-level `native: true`.
        const devicesRun = invoke(["devices", "--json"]);
        await until(() => t.messages.some((m) => m.type === "cli.team.call"));
        const call1 = t.messages.find((m) => m.type === "cli.team.call");
        expect(call1).toMatchObject({ ref: `claude:${CID(2)}`, command: "devices", args: {}, native: true });
        expect(JSON.stringify(call1)).not.toContain(credentials.token);
        expect(JSON.stringify(call1)).not.toContain("4102");
        t.bridge.handle({ type: "cli.team.result", callId: call1.callId, ok: true, data: { devices: [{ id: "dev-1", name: "Win", platform: "windows", current: true, engines: ["codex"] }] } });
        expect(JSON.parse((await devicesRun).stdout).data.devices[0].id).toBe("dev-1");
        // Lead dispatch command (`start`) works identically for verified native sessions.
        const startRun = invoke(["start", "codex", "--title", "t", "--text", "b", "--json"]);
        await until(() => t.messages.filter((m) => m.type === "cli.team.call").length === 2);
        const call2 = t.messages.filter((m) => m.type === "cli.team.call")[1];
        expect(call2).toMatchObject({ ref: `claude:${CID(2)}`, command: "start", args: { agent: "codex", title: "t", text: "b" }, native: true });
        t.bridge.handle({ type: "cli.team.result", callId: call2.callId, ok: true, text: "started" });
        expect(JSON.parse((await startRun).stdout)).toMatchObject({ ok: true, text: "started" });
        // Switching ancestor chain to PID 4101 resolves to CID(1) in the same directory.
        procs.table.set(process.pid, { pid: process.pid, ppid: 4101, createTime: LSTART, name: "node" });
        const statusRun = invoke(["status", "--json"]);
        await until(() => t.messages.filter((m) => m.type === "cli.team.call").length === 3);
        const call3 = t.messages.filter((m) => m.type === "cli.team.call")[2];
        expect(call3).toMatchObject({ ref: `claude:${CID(1)}`, command: "status", args: {}, native: true });
        t.bridge.handle({ type: "cli.team.result", callId: call3.callId, ok: true, text: "idle" });
        expect(JSON.parse((await statusRun).stdout)).toMatchObject({ ok: true, text: "idle" });
        // PID reuse (`procStart` mismatch) and standalone shell in same cwd both fail closed.
        procs.table.set(4101, { pid: 4101, ppid: 1, createTime: "Mon Nov 16 12:00:00 2026", name: "claude" });
        expect((await invoke(["status", "--json"])).code).toBe(1);
        procs.table.set(process.pid, { pid: process.pid, ppid: 9999, createTime: LSTART, name: "node" });
        procs.table.set(9999, { pid: 9999, ppid: 1, createTime: LSTART, name: "pwsh.exe" });
        expect((await invoke(["status", "--json"])).code).toBe(1);
        expect(t.messages.filter((m) => m.type === "cli.team.call")).toHaveLength(3);
        // Wire `cli.sessions` must never leak localProcess/PIDs.
        const wire = JSON.stringify(t.messages.filter((m) => m.type === "cli.sessions"));
        expect(wire).not.toContain("localProcess");
        expect(wire).not.toContain("procStart");
        // Unlink revokes native.json & resets crossDevice; re-link rotates token and stays gated until config arrives.
        t.bridge.unlink();
        expect(existsSync(endpoint)).toBe(false);
        expect(existsSync(launcher)).toBe(false);
        expect(readFileSync(path.join(existing, "SKILL.md"), "utf8")).toBe("user skill");
        procs.table.set(process.pid, { pid: process.pid, ppid: 4102, createTime: LSTART, name: "node" });
        await t.start();
        await until(() => existsSync(endpoint));
        const rotated = JSON.parse(readFileSync(endpoint, "utf8"));
        expect(rotated.token).not.toBe(credentials.token);
        const afterRelinkGated = await invoke(["devices", "--json"]);
        expect(afterRelinkGated.code).toBe(1);
        expect(JSON.parse(afterRelinkGated.stdout).error).toContain("升级 Core");
        await t.bridge.detach();
        expect(existsSync(endpoint)).toBe(false);
    });
    it("accepts Windows Claude decimal FILETIME in procStart (2.1.x), prefers procStartFt, rejects other flavours, and parses platform process snapshots without argv", async () => {
        const winFt = "134423465626278612";
        const winFt2 = "134423465626999999";
        mkdirSync(path.join(claudeDir, "sessions"), { recursive: true });
        // Real Windows Claude 2.1.x: only `procStart` holds the decimal FILETIME string (no `procStartFt`).
        writeFileSync(path.join(claudeDir, "sessions", "5101.json"), JSON.stringify({ pid: 5101, sessionId: CID(1), cwd: workDir, entrypoint: "cli", status: "idle", procStart: winFt, updatedAt: Date.now() }));
        // When both `procStartFt` and `procStart` exist, valid `procStartFt` wins.
        writeFileSync(path.join(claudeDir, "sessions", "5102.json"), JSON.stringify({ pid: 5102, sessionId: CID(2), cwd: workDir, entrypoint: "cli", status: "idle", procStartFt: winFt2, procStart: LSTART, updatedAt: Date.now() }));
        // Non-FILETIME values in `procStart` on Windows (POSIX lstart, Unix epoch ms, .NET ticks) are strictly unverified.
        writeFileSync(path.join(claudeDir, "sessions", "5103.json"), JSON.stringify({ pid: 5103, sessionId: CID(3), cwd: workDir, entrypoint: "cli", status: "idle", procStart: LSTART, updatedAt: Date.now() }));
        writeFileSync(path.join(claudeDir, "sessions", "5104.json"), JSON.stringify({ pid: 5104, sessionId: CID(4), cwd: workDir, entrypoint: "cli", status: "idle", procStart: "1770000000000", updatedAt: Date.now() }));
        writeFileSync(path.join(claudeDir, "sessions", "5105.json"), JSON.stringify({ pid: 5105, sessionId: CID(5), cwd: workDir, entrypoint: "cli", status: "idle", procStart: "639367296000000000", updatedAt: Date.now() }));
        const winStartRun = async () => ({
            code: 0,
            stdout: [
                `5101 ${winFt}`,
                `5102 ${winFt2}`,
                `5103 ${winFt}`,
                `5104 ${winFt}`,
                `5105 ${winFt}`,
            ].join("\n"),
        });
        const scanned = await scanLive(claudeDir, { isAlive: () => true, start: { platform: "win32", run: winStartRun } });
        const byId = Object.fromEntries(scanned.map((row) => [row.sessionId, row]));
        expect(byId[CID(1)]).toMatchObject({ pid: 5101, procStart: winFt, unverified: false });
        expect(byId[CID(2)]).toMatchObject({ pid: 5102, procStart: winFt2, unverified: false });
        expect(byId[CID(3)]?.procStart).toBeUndefined();
        expect(byId[CID(3)]?.unverified).toBe(true);
        expect(byId[CID(4)]?.procStart).toBeUndefined();
        expect(byId[CID(5)]?.procStart).toBeUndefined();
        // End-to-end Windows bridge resolution with `procStart`-only FILETIME session.
        const winProcs = makeProcTable([
            { pid: 5101, ppid: 1, createTime: winFt, name: "claude.exe" },
            { pid: 5103, ppid: 1, createTime: winFt, name: "claude.exe" },
            { pid: process.pid, ppid: 5101, createTime: winFt, name: "node.exe" },
        ]);
        const t = setup({
            platform: "win32",
            nativeNex: true,
            discovery: { claudeLive: { isAlive: () => true, start: { platform: "win32", run: winStartRun } }, codex: { writer: () => "no" }, coalesceMs: 0, liveMs: 50, historyMs: 100 },
            nativeProcessTable: winProcs.reader,
        });
        await t.start({ crossDevice: true });
        const endpoint = path.join(root, "data", "cli-agents-bin", "native.json");
        const nexScript = path.join(root, "data", "cli-agents-bin", "nex.mjs");
        await until(() => existsSync(endpoint));
        await until(() => t.bridge.sessions().some((r) => r.nativeId === CID(1)));
        const okRun = runNativeScript(nexScript, ["devices", "--json"], {
            onSpawn: (pid) => winProcs.table.set(pid, { pid, ppid: process.pid, createTime: winFt, name: "node.exe" }),
        });
        await until(() => t.messages.some((m) => m.type === "cli.team.call"));
        const call = t.messages.find((m) => m.type === "cli.team.call");
        expect(call).toMatchObject({ ref: `claude:${CID(1)}`, command: "devices", native: true });
        t.bridge.handle({ type: "cli.team.result", callId: call.callId, ok: true, text: "win ok" });
        expect(JSON.parse((await okRun).stdout)).toMatchObject({ ok: true, text: "win ok" });
        // Unverified lstart-on-Windows session (`5103`) fails closed.
        winProcs.table.set(process.pid, { pid: process.pid, ppid: 5103, createTime: winFt, name: "node.exe" });
        const badRun = await runNativeScript(nexScript, ["devices", "--json"], {
            onSpawn: (pid) => winProcs.table.set(pid, { pid, ppid: process.pid, createTime: winFt, name: "node.exe" }),
        });
        expect(badRun.code).toBe(1);
        expect(t.messages.filter((m) => m.type === "cli.team.call")).toHaveLength(1);
        // Platform snapshot parsers read executable basename ONLY (never argv) and recognize Codex hosts (incl. Linux 15-char comm).
        const winSnap = await snapshotWindowsNativeProcesses(async (_file, args) => {
            expect(args.join(" ")).not.toContain("CommandLine");
            return { code: 0, stdout: `7101\t1\t${winFt}\tcodex.exe\r\n7102\t7101\t${winFt}\tpwsh.exe\r\n` };
        });
        expect(winSnap?.get(7101)).toEqual({ pid: 7101, ppid: 1, createTime: winFt, name: "codex.exe" });
        expect(isCodexHostProcessName(winSnap?.get(7101)?.name)).toBe(true);
        expect(isCodexHostProcessName(winSnap?.get(7102)?.name)).toBe(false);
        const posixSnap = await snapshotPosixNativeProcesses(async (_file, args, opts) => {
            expect(args).toEqual(["-eo", "pid=,ppid=,lstart=,comm="]);
            expect(opts.env?.LC_ALL).toBe("C");
            expect(opts.env?.TZ).toBe("UTC");
            return {
                code: 0,
                stdout: [
                    " 8101    1 Sun Nov  5 09:00:00 2026 /opt/homebrew/bin/codex-exec-server",
                    " 8102 8101 Sun Nov 15 09:00:00 2026 codex-app-serve",
                    " 8103    1 Sun Nov 15 09:00:00 2026 bash",
                ].join("\n"),
            };
        });
        expect(posixSnap?.get(8101)).toEqual({ pid: 8101, ppid: 1, createTime: "Sun Nov 5 09:00:00 2026", name: "/opt/homebrew/bin/codex-exec-server" });
        expect(isCodexHostProcessName(posixSnap?.get(8101)?.name)).toBe(true);
        expect(isCodexHostProcessName(posixSnap?.get(8102)?.name)).toBe(true);
        expect(isCodexHostProcessName(posixSnap?.get(8103)?.name)).toBe(false);
    });
    it("verifies Codex CLI (positive host, conflicting hints, writer lock) and shared --native-codex MCP per-call _meta.threadId + mid-flight disconnect unknown", async () => {
        codexRollout(XID(1));
        codexRollout(XID(2));
        liveClaude(4201, CID(1), "idle");
        const daemon = new FakeDaemon();
        daemon.loaded = [XID(1), XID(2)];
        const procs = makeProcTable([
            { pid: 4201, ppid: 1, createTime: LSTART, name: "claude" },
            { pid: 7001, ppid: 1, createTime: LSTART, name: "codex-app-server" },
            { pid: 7099, ppid: 1, createTime: LSTART, name: "pwsh.exe" },
            { pid: process.pid, ppid: 7099, createTime: LSTART, name: "node" },
        ]);
        const t = setup({
            nativeNex: true,
            nativeProcessTable: procs.reader,
            codexDaemon: { connect: async () => daemon.peer, detect: async () => true, listEveryMs: 0, retryMs: 60_000 },
        });
        await t.start({ crossDevice: true });
        const endpoint = path.join(root, "data", "cli-agents-bin", "native.json");
        const nexScript = path.join(root, "data", "cli-agents-bin", "nex.mjs");
        const mcpScript = path.join(root, "data", "cli-agents-bin", "nex-mcp.mjs");
        await until(() => existsSync(endpoint));
        await until(() => t.bridge.sessions().filter((r) => r.engine === "codex" && r.sendVia === "daemon").length === 2);
        const invoke = (args, env) => runNativeScript(nexScript, args, { env, onSpawn: (pid) => procs.registerChild(pid) });
        // Plain shell (no Codex host in ancestor chain, no writer lock) with CODEX_THREAD_ID MUST be rejected!
        const plainShellRes = await invoke(["status", "--json"], { CODEX_THREAD_ID: XID(1) });
        expect(plainShellRes.code).toBe(1);
        expect(JSON.parse(plainShellRes.stdout).error).toContain("Codex 宿主进程");
        expect(t.messages.filter((m) => m.type === "cli.team.call")).toHaveLength(0);
        // Move caller under genuine Codex host (`codex-app-server`).
        procs.table.set(process.pid, { pid: process.pid, ppid: 7001, createTime: LSTART, name: "node" });
        // Shared root CODEX_SESSION_ID is NEVER accepted without CODEX_THREAD_ID, and conflicting hints are rejected.
        expect((await invoke(["status", "--json"], { CODEX_SESSION_ID: XID(1) })).code).toBe(1);
        expect((await invoke(["status", "--json"], { CODEX_THREAD_ID: XID(1), CLAUDE_CODE_SESSION_ID: CID(1) })).code).toBe(1);
        expect(t.messages.filter((m) => m.type === "cli.team.call")).toHaveLength(0);
        // CODEX_THREAD_ID under Codex host selects the exact thread in the same directory.
        const t1Run = invoke(["status", "--json"], { CODEX_THREAD_ID: XID(1), CODEX_SESSION_ID: XID(2) });
        await until(() => t.messages.some((m) => m.type === "cli.team.call"));
        const t1Call = t.messages.filter((m) => m.type === "cli.team.call").at(-1);
        expect(t1Call).toMatchObject({ ref: `codex:${XID(1)}`, command: "status", native: true });
        t.bridge.handle({ type: "cli.team.result", callId: t1Call.callId, ok: true, text: "t1 ok" });
        expect(JSON.parse((await t1Run).stdout)).toMatchObject({ ok: true, text: "t1 ok" });
        // Cross-harness spoofing: Claude ancestor trying to spoof CODEX_THREAD_ID is rejected.
        procs.table.set(process.pid, { pid: process.pid, ppid: 4201, createTime: LSTART, name: "node" });
        expect((await invoke(["status", "--json"], { CODEX_THREAD_ID: XID(1) })).code).toBe(1);
        // Readable writer lock PID mismatch: lock belongs to a genuinely alive sibling decoy PID NOT in caller's ancestor chain.
        procs.table.set(process.pid, { pid: process.pid, ppid: 7001, createTime: LSTART, name: "node" });
        const decoy = spawn(process.execPath, ["-e", "setInterval(() => {}, 1000)"], { stdio: "ignore", windowsHide: true });
        const lockDir = path.join(codexHome, "thread-writer-locks");
        mkdirSync(lockDir, { recursive: true });
        try {
            expect(decoy.pid).toEqual(expect.any(Number));
            writeFileSync(path.join(lockDir, `${XID(1)}.lock`), JSON.stringify({ pid: decoy.pid }));
            const mismatchRes = await invoke(["status", "--json"], { CODEX_THREAD_ID: XID(1) });
            expect(mismatchRes.code).toBe(1);
            expect(JSON.parse(mismatchRes.stdout).error).toContain("本地进程证据不匹配");
        }
        finally {
            decoy.kill();
            rmSync(lockDir, { recursive: true, force: true });
        }
        // Restore Codex exec-server host and verify ONE shared `nex-mcp.mjs --native-codex` switches threads per call without caching.
        procs.table.set(7001, { pid: 7001, ppid: 1, createTime: LSTART, name: "codex-exec-server" });
        procs.table.set(process.pid, { pid: process.pid, ppid: 7001, createTime: LSTART, name: "node" });
        const mcp = spawn(process.execPath, [mcpScript, "--native-codex"], {
            env: { PATH: process.env.PATH, SystemRoot: process.env.SystemRoot },
            stdio: ["pipe", "pipe", "pipe"],
            windowsHide: true,
        });
        if (mcp.pid)
            procs.registerChild(mcp.pid);
        const pending = new Map();
        let mcpBuf = "";
        mcp.stdout.on("data", (chunk) => {
            mcpBuf += chunk.toString("utf8");
            for (;;) {
                const nl = mcpBuf.indexOf("\n");
                if (nl < 0)
                    break;
                const line = mcpBuf.slice(0, nl).trim();
                mcpBuf = mcpBuf.slice(nl + 1);
                if (!line)
                    continue;
                const parsed = JSON.parse(line);
                const id = typeof parsed.id === "number" ? parsed.id : -1;
                pending.get(id)?.(parsed);
                pending.delete(id);
            }
        });
        const rpc = (id, method, params = {}) => new Promise((resolve) => {
            pending.set(id, resolve);
            mcp.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
        });
        try {
            const listed = await rpc(1, "tools/list");
            const names = listed.result.tools.map((tool) => tool.name);
            expect(names).toContain("nex_devices");
            expect(names).toContain("nex_start");
            expect(names).not.toContain("nex_secret_list");
            expect(names).not.toContain("nex_todo_list");
            expect(names).not.toContain("nex_memory_recall");
            expect(names).not.toContain("nex_kb_list");
            expect(names).not.toContain("nex_linux_command");
            expect(names).not.toContain("nex_task");
            expect(names).not.toContain("nex_report");
            const callsBefore = t.messages.filter((m) => m.type === "cli.team.call").length;
            const callA = rpc(2, "tools/call", { name: "nex_status", arguments: {}, _meta: { threadId: XID(1) } });
            await until(() => t.messages.filter((m) => m.type === "cli.team.call").length === callsBefore + 1);
            const msgA = t.messages.filter((m) => m.type === "cli.team.call").at(-1);
            expect(msgA).toMatchObject({ ref: `codex:${XID(1)}`, command: "status", native: true });
            t.bridge.handle({ type: "cli.team.result", callId: msgA.callId, ok: true, text: "thread-1" });
            expect((await callA).result).toMatchObject({ content: [{ type: "text", text: "thread-1" }] });
            // Second call on the SAME shared MCP process switches to XID(2) cleanly.
            const callB = rpc(3, "tools/call", { name: "nex_status", arguments: {}, _meta: { threadId: XID(2) } });
            await until(() => t.messages.filter((m) => m.type === "cli.team.call").length === callsBefore + 2);
            const msgB = t.messages.filter((m) => m.type === "cli.team.call").at(-1);
            expect(msgB).toMatchObject({ ref: `codex:${XID(2)}`, command: "status", native: true });
            t.bridge.handle({ type: "cli.team.result", callId: msgB.callId, ok: true, text: "thread-2" });
            expect((await callB).result).toMatchObject({ content: [{ type: "text", text: "thread-2" }] });
            // Missing _meta.threadId, forged arguments.ref/native, or hidden tool are all refused.
            const noMeta = await rpc(4, "tools/call", { name: "nex_status", arguments: { threadId: XID(1), ref: `codex:${XID(1)}`, native: true } });
            expect(noMeta.result.isError).toBe(true);
            const forgedRef = await rpc(5, "tools/call", { name: "nex_status", arguments: { ref: `codex:${XID(1)}` }, _meta: { threadId: XID(1) } });
            expect(forgedRef.result.isError).toBe(true);
            const hidden = await rpc(6, "tools/call", { name: "nex_secret_list", arguments: {}, _meta: { threadId: XID(1) } });
            expect(hidden.result.isError).toBe(true);
            expect(t.messages.filter((m) => m.type === "cli.team.call")).toHaveLength(callsBefore + 2);
            // In-flight mutating write on MCP when link drops MUST return uncertain + requestId (never "请重试" / auto-retry).
            const inflightMcp = rpc(7, "tools/call", {
                name: "nex_start",
                arguments: { agent: "claude", title: "review", body: "check" },
                _meta: { threadId: XID(1) },
            });
            await until(() => t.messages.filter((m) => m.type === "cli.team.call").length === callsBefore + 3);
            const sentMcpMsg = t.messages.filter((m) => m.type === "cli.team.call").at(-1);
            t.bridge.unlink();
            const mcpDisconnected = await inflightMcp;
            const mcpResult = mcpDisconnected.result;
            expect(mcpResult.isError).toBe(true);
            expect(mcpResult.content?.[0]?.text).toContain(sentMcpMsg.requestId);
            expect(mcpResult.content?.[0]?.text).toContain("核对");
            expect(mcpResult.content?.[0]?.text).not.toContain("请重试");
            expect(t.messages.filter((m) => m.type === "cli.team.call")).toHaveLength(callsBefore + 3);
        }
        finally {
            mcp.kill();
        }
        // Re-link and verify in-flight mutating CLI write (`nex start`) exits 2 with status=unknown & uncertain=true on unlink.
        await t.start({ crossDevice: true });
        await until(() => existsSync(endpoint));
        const callsBeforeCliDrop = t.messages.filter((m) => m.type === "cli.team.call").length;
        const cliDropRun = invoke(["start", "claude", "--title", "t", "--text", "b", "--json"], { CODEX_THREAD_ID: XID(1) });
        await until(() => t.messages.filter((m) => m.type === "cli.team.call").length === callsBeforeCliDrop + 1);
        const cliDropMsg = t.messages.filter((m) => m.type === "cli.team.call").at(-1);
        t.bridge.unlink();
        const cliDropOut = await cliDropRun;
        expect(cliDropOut.code).toBe(2);
        const cliDropJson = JSON.parse(cliDropOut.stdout);
        expect(cliDropJson).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: cliDropMsg.requestId });
        expect(String(cliDropJson.error)).not.toContain("请重试");
        // `--native-codex` started under managed env refuses to run and never acquires managed tools.
        const managedMcp = spawn(process.execPath, [mcpScript, "--native-codex"], {
            env: { PATH: process.env.PATH, SystemRoot: process.env.SystemRoot, NEX_SESSION: "fake.session" },
            stdio: ["pipe", "pipe", "pipe"],
            windowsHide: true,
        });
        try {
            const reply = await new Promise((resolve) => {
                let buf = "";
                managedMcp.stdout.on("data", (chunk) => {
                    buf += chunk.toString("utf8");
                    const nl = buf.indexOf("\n");
                    if (nl >= 0)
                        resolve(JSON.parse(buf.slice(0, nl)));
                });
                managedMcp.stdin.write(JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "nex_devices", arguments: {}, _meta: { threadId: XID(1) } } }) + "\n");
            });
            expect(reply.result.isError).toBe(true);
        }
        finally {
            managedMcp.kill();
        }
    });
    it("blocks managed/worker impersonation, prevents managed-to-native degradation, enforces HTTP/pipe parity, and aborts on mid-flight token rotation", async () => {
        liveClaude(4301, CID(1), "idle");
        codexRollout(XID(1));
        const daemon = new FakeDaemon();
        daemon.loaded = [XID(1)];
        let tablePaused = null;
        const procs = makeProcTable([
            { pid: 4301, ppid: 1, createTime: LSTART, name: "claude" },
            { pid: 8801, ppid: 1, createTime: LSTART, name: "codex" },
            { pid: process.pid, ppid: 4301, createTime: LSTART, name: "node" },
        ]);
        const fakeHc = new FakeHc();
        fakeHc.onRun = (terminal) => {
            const idx = terminal.argv.findIndex((arg) => arg === "--session-id");
            const id = idx >= 0 ? terminal.argv[idx + 1] : undefined;
            if (id) {
                const folder = path.join(claudeDir, "projects", "proj");
                mkdirSync(folder, { recursive: true });
                writeFileSync(path.join(folder, `${id}.jsonl`), JSON.stringify({ type: "user", uuid: "u-m", timestamp: new Date().toISOString(), cwd: terminal.cwd, message: { role: "user", content: "managed" } }) + "\n");
            }
        };
        const t = setup({
            hc: fakeHc,
            nativeNex: true,
            rowWaitMs: 500,
            resolveCli: async (engine) => (engine === "claude" ? "/fake/bin/claude" : null),
            endProcess: async () => true,
            codexDaemon: { connect: async () => daemon.peer, detect: async () => true, listEveryMs: 0, retryMs: 60_000 },
            createHookServer: (opts) => new HookServer({ ...opts, enableHttpFallback: true }),
            nativeProcessTable: async () => {
                if (tablePaused)
                    await tablePaused;
                return new Map(procs.table);
            },
        });
        await t.start({ crossDevice: true });
        const endpoint = path.join(root, "data", "cli-agents-bin", "native.json");
        const nexScript = path.join(root, "data", "cli-agents-bin", "nex.mjs");
        await until(() => existsSync(endpoint));
        await until(() => t.bridge.sessions().some((r) => r.nativeId === CID(1)));
        const credentials = JSON.parse(readFileSync(endpoint, "utf8"));
        expect(credentials.httpUrl).toMatch(/^http:\/\/127\.0\.0\.1:\d+$/);
        // 1. Partial managed env or invalid managed token MUST NEVER degrade to native.json.
        for (const partialEnv of [
            { NEX_TEAM_ROLE: "lead" },
            { NEX_SESSION: "bad.token", NEX_PIPE: credentials.pipe },
            { NEXBOT_HOOK_TOKEN: "partial-hook-token" },
        ]) {
            const res = await runNativeScript(nexScript, ["devices", "--json"], {
                env: partialEnv,
                onSpawn: (pid) => procs.registerChild(pid),
            });
            expect(res.code).toBe(1);
        }
        expect(t.messages.filter((m) => m.type === "cli.team.call")).toHaveLength(0);
        // 1b. Descendant of a live NexBot-managed terminal CANNOT impersonate a native Codex session even after stripping NEX_* env.
        const managedStart = await t.call("start", { engine: "claude", cwd: workDir });
        expect(managedStart.ok).toBe(true);
        const managedTerm = fakeHc.terminals.get(managedStart.result.terminal);
        expect(managedTerm.pid).toEqual(expect.any(Number));
        const managedPid = managedTerm.pid;
        procs.table.set(managedPid, { pid: managedPid, ppid: 1, createTime: LSTART, name: "claude" });
        procs.table.set(process.pid, { pid: process.pid, ppid: managedPid, createTime: LSTART, name: "node" });
        const spoofFromManaged = await runNativeScript(nexScript, ["devices", "--json"], {
            env: { CODEX_THREAD_ID: XID(1) },
            onSpawn: (pid) => procs.registerChild(pid),
        });
        expect(spoofFromManaged.code).toBe(1);
        expect(t.messages.filter((m) => m.type === "cli.team.call")).toHaveLength(0);
        procs.table.set(process.pid, { pid: process.pid, ppid: 4301, createTime: LSTART, name: "node" });
        // 2. Worker session ref in `activeWorkerRefs` cannot dispatch via native entry.
        t.bridge.handle({
            type: "cli.team.config",
            config: { dispatchMode: "prompt", allowNexInAsk: true, crossDevice: true, activeWorkerRefs: [`claude:${CID(1)}`] },
        });
        const workerRes = await runNativeScript(nexScript, ["start", "codex", "--title", "t", "--text", "b", "--json"], {
            onSpawn: (pid) => procs.registerChild(pid),
        });
        expect(workerRes.code).toBe(1);
        expect(t.messages.filter((m) => m.type === "cli.team.call")).toHaveLength(0);
        t.bridge.handle({
            type: "cli.team.config",
            config: { dispatchMode: "prompt", allowNexInAsk: true, crossDevice: true, activeWorkerRefs: [] },
        });
        // 3. HTTP transport parity: valid native token succeeds on /team and is rejected (401) on /secret, /todo, /memory, /kb.
        const httpCaller = { source: "cli", pid: process.pid, ppid: 4301 };
        const httpCall = postHttpJson(`${credentials.httpUrl}/team`, credentials.token, {
            v: 1,
            kind: "team",
            command: "devices",
            args: {},
            caller: httpCaller,
        });
        await until(() => t.messages.some((m) => m.type === "cli.team.call"));
        const teamMsg = t.messages.filter((m) => m.type === "cli.team.call").at(-1);
        expect(teamMsg).toMatchObject({ ref: `claude:${CID(1)}`, command: "devices", native: true });
        t.bridge.handle({ type: "cli.team.result", callId: teamMsg.callId, ok: true, text: "http ok" });
        expect(await httpCall).toMatchObject({ status: 200, body: { ok: true, text: "http ok" } });
        for (const route of ["/secret", "/todo", "/memory", "/kb"]) {
            const denied = await postHttpJson(`${credentials.httpUrl}${route}`, credentials.token, {
                v: 1,
                command: "list",
                args: {},
                caller: httpCaller,
            });
            expect(denied.status, route).toBe(401);
            expect(denied.body.ok, route).toBe(false);
        }
        // 4. Mid-flight unlink/token rotation aborts an in-progress native identity lookup without calling Core.
        const releaseTable = {};
        tablePaused = new Promise((resolve) => { releaseTable.fn = resolve; });
        const countBeforeRotate = t.messages.filter((m) => m.type === "cli.team.call").length;
        const inflightHttp = postHttpJson(`${credentials.httpUrl}/team`, credentials.token, {
            v: 1,
            kind: "team",
            command: "status",
            args: {},
            caller: httpCaller,
        });
        await new Promise((resolve) => setTimeout(resolve, 20));
        t.bridge.unlink();
        releaseTable.fn?.();
        tablePaused = null;
        const rotatedReply = await inflightHttp;
        expect(rotatedReply.body.ok).toBe(false);
        expect(t.messages.filter((m) => m.type === "cli.team.call")).toHaveLength(countBeforeRotate);
    });
    it("runs hook prompt --engine codex|claude, short-circuits idle sessions via activeLeadRefs without process scans, and sends pull-ack only after stdout succeeds", async () => {
        codexRollout(XID(1));
        liveClaude(4401, CID(1), "idle");
        const daemon = new FakeDaemon();
        daemon.loaded = [XID(1)];
        const procs = makeProcTable([
            { pid: 4401, ppid: 1, createTime: LSTART, name: "claude" },
            { pid: 7401, ppid: 1, createTime: LSTART, name: "codex" },
            { pid: 7499, ppid: 1, createTime: LSTART, name: "pwsh.exe" },
            { pid: process.pid, ppid: 7401, createTime: LSTART, name: "node" },
        ]);
        let processTableReads = 0;
        let agyWriterScans = 0;
        const t = setup({
            nativeNex: true,
            agyWriters: async () => {
                agyWriterScans += 1;
                return { sessions: new Set(), unknown: false, pidsBySession: new Map() };
            },
            nativeProcessTable: async () => {
                processTableReads += 1;
                return new Map(procs.table);
            },
            codexDaemon: { connect: async () => daemon.peer, detect: async () => true, listEveryMs: 0, retryMs: 60_000 },
        });
        await t.start({ crossDevice: true });
        const endpoint = path.join(root, "data", "cli-agents-bin", "native.json");
        const nexScript = path.join(root, "data", "cli-agents-bin", "nex.mjs");
        await until(() => existsSync(endpoint));
        await until(() => t.bridge.sessions().some((r) => r.nativeId === XID(1) && r.sendVia === "daemon"));
        await until(() => t.bridge.sessions().some((r) => r.nativeId === CID(1)));
        // 0. Cheap no-active-run short-circuit: when `activeLeadRefs` is known and excludes this ref,
        //    `pull` exits 0 with empty stdout and triggers ZERO process scans, ZERO AGY refreshes, and ZERO Core RPCs.
        t.bridge.handle({
            type: "cli.team.config",
            config: { dispatchMode: "prompt", allowNexInAsk: true, crossDevice: true, activeLeadRefs: [] },
        });
        const readsBeforeIdle = processTableReads;
        const agyBeforeIdle = agyWriterScans;
        const idleCodexHook = await runNativeScript(nexScript, ["hook", "prompt", "--engine", "codex"], {
            stdin: JSON.stringify({ hook_event_name: "UserPromptSubmit", session_id: XID(1), prompt: "daily chat" }),
            onSpawn: (pid) => procs.registerChild(pid),
        });
        expect(idleCodexHook.code).toBe(0);
        expect(idleCodexHook.stdout).toBe("");
        expect(processTableReads).toBe(readsBeforeIdle);
        expect(agyWriterScans).toBe(agyBeforeIdle);
        expect(t.messages.filter((m) => m.type === "cli.team.call")).toHaveLength(0);
        // 0b. Presence in `activeLeadRefs` NEVER relaxes authentication: plain shell without Codex host still fails closed!
        t.bridge.handle({
            type: "cli.team.config",
            config: { dispatchMode: "prompt", allowNexInAsk: true, crossDevice: true, activeLeadRefs: [`codex:${XID(1)}`, `claude:${CID(1)}`] },
        });
        procs.table.set(process.pid, { pid: process.pid, ppid: 7499, createTime: LSTART, name: "node" });
        const unauthHook = await runNativeScript(nexScript, ["hook", "prompt", "--engine", "codex"], {
            stdin: JSON.stringify({ hook_event_name: "UserPromptSubmit", session_id: XID(1) }),
            onSpawn: (pid) => procs.registerChild(pid),
        });
        expect(unauthHook.code).toBe(0);
        expect(unauthHook.stdout).toBe("");
        expect(processTableReads).toBeGreaterThan(readsBeforeIdle);
        expect(t.messages.filter((m) => m.type === "cli.team.call")).toHaveLength(0);
        // Restore Codex host ancestor for active-lead pull + pull-ack test.
        procs.table.set(process.pid, { pid: process.pid, ppid: 7401, createTime: LSTART, name: "node" });
        // 1. Codex UserPromptSubmit: pulls, writes ASCII JSON, then sends pull-ack; never leaks user prompt body.
        const codexHook = runNativeScript(nexScript, ["hook", "prompt", "--engine", "codex"], {
            stdin: JSON.stringify({
                hook_event_name: "UserPromptSubmit",
                session_id: XID(1),
                prompt: "DO_NOT_LEAK_USER_PROMPT_BODY",
            }),
            onSpawn: (pid) => procs.registerChild(pid),
        });
        await until(() => t.messages.some((m) => m.type === "cli.team.call" && m.command === "pull"));
        const pullCall = t.messages.find((m) => m.type === "cli.team.call" && m.command === "pull");
        expect(pullCall).toMatchObject({ ref: `codex:${XID(1)}`, command: "pull", args: {}, native: true });
        expect(JSON.stringify(pullCall)).not.toContain("DO_NOT_LEAK_USER_PROMPT_BODY");
        t.bridge.handle({
            type: "cli.team.result",
            callId: pullCall.callId,
            ok: true,
            text: "工人 agy-1 已完成修复",
            data: { runId: "run-1", ids: ["mail-1", "mail-2"] },
        });
        await until(() => t.messages.some((m) => m.type === "cli.team.call" && m.command === "pull-ack"));
        const ackCall = t.messages.find((m) => m.type === "cli.team.call" && m.command === "pull-ack");
        expect(ackCall).toMatchObject({
            ref: `codex:${XID(1)}`,
            command: "pull-ack",
            args: { runId: "run-1", ids: ["mail-1", "mail-2"] },
            native: true,
        });
        t.bridge.handle({ type: "cli.team.result", callId: ackCall.callId, ok: true });
        const codexOut = await codexHook;
        expect(codexOut.code).toBe(0);
        expect(codexOut.stdout).toMatch(/^[\x20-\x7e]+\n$/);
        expect(JSON.parse(codexOut.stdout)).toEqual({
            hookSpecificOutput: {
                hookEventName: "UserPromptSubmit",
                additionalContext: "工人 agy-1 已完成修复",
            },
        });
        // 2. Claude UserPromptSubmit: empty pull prints nothing and sends NO pull-ack.
        procs.table.set(process.pid, { pid: process.pid, ppid: 4401, createTime: LSTART, name: "node" });
        const callsBeforeClaude = t.messages.filter((m) => m.type === "cli.team.call").length;
        const claudeHook = runNativeScript(nexScript, ["hook", "prompt", "--engine", "claude"], {
            stdin: JSON.stringify({ hook_event_name: "UserPromptSubmit", session_id: CID(1), prompt: "hi" }),
            onSpawn: (pid) => procs.registerChild(pid),
        });
        await until(() => t.messages.filter((m) => m.type === "cli.team.call").length === callsBeforeClaude + 1);
        const claudePull = t.messages.filter((m) => m.type === "cli.team.call").at(-1);
        expect(claudePull).toMatchObject({ ref: `claude:${CID(1)}`, command: "pull", native: true });
        t.bridge.handle({ type: "cli.team.result", callId: claudePull.callId, ok: true, text: "", data: { runId: "run-2", ids: [] } });
        const claudeOut = await claudeHook;
        expect(claudeOut.code).toBe(0);
        expect(claudeOut.stdout).toBe("");
        expect(t.messages.filter((m) => m.type === "cli.team.call" && m.command === "pull-ack")).toHaveLength(1);
        // 3. Managed sessions, subagents, and non-UserPromptSubmit events silently exit 0 without calling Core.
        const callsBeforeSkip = t.messages.filter((m) => m.type === "cli.team.call").length;
        for (const [env, stdin] of [
            [{ NEX_SESSION: "managed.tok" }, JSON.stringify({ hook_event_name: "UserPromptSubmit", session_id: CID(1) })],
            [{}, JSON.stringify({ hook_event_name: "UserPromptSubmit", session_id: CID(1), is_subagent: true })],
            [{}, JSON.stringify({ hook_event_name: "PreToolUse", session_id: CID(1) })],
        ]) {
            const skipped = await runNativeScript(nexScript, ["hook", "prompt", "--engine", "claude"], {
                env: { ...env },
                stdin,
                onSpawn: (pid) => procs.registerChild(pid),
            });
            expect(skipped.code).toBe(0);
            expect(skipped.stdout).toBe("");
        }
        expect(t.messages.filter((m) => m.type === "cli.team.call")).toHaveLength(callsBeforeSkip);
        // 4. Broken stdout MUST NOT send pull-ack (never swallow mail on failed stdout write).
        const ackCountBeforeBroken = t.messages.filter((m) => m.type === "cli.team.call" && m.command === "pull-ack").length;
        const brokenHook = runNativeScript(nexScript, ["hook", "prompt", "--engine", "claude"], {
            stdin: JSON.stringify({ hook_event_name: "UserPromptSubmit", session_id: CID(1) }),
            closeStdoutEarly: true,
            onSpawn: (pid) => procs.registerChild(pid),
        });
        await until(() => t.messages.filter((m) => m.type === "cli.team.call").length === callsBeforeSkip + 1);
        const brokenPull = t.messages.filter((m) => m.type === "cli.team.call").at(-1);
        t.bridge.handle({
            type: "cli.team.result",
            callId: brokenPull.callId,
            ok: true,
            text: "不要吞掉这条回报",
            data: { runId: "run-3", ids: ["mail-9"] },
        });
        const brokenOut = await brokenHook;
        expect(brokenOut.code).toBe(0);
        await new Promise((resolve) => setTimeout(resolve, 100));
        expect(t.messages.filter((m) => m.type === "cli.team.call" && m.command === "pull-ack")).toHaveLength(ackCountBeforeBroken);
    });
    it("distinguishes external ZCode host sessions from shared PIDs (including archived peers) and resolves explicit native AGY CLI PIDs", async () => {
        const zcodeHome = path.join(root, "zcode-home");
        mkdirSync(path.join(zcodeHome, "db"), { recursive: true });
        const db = new DatabaseSync(path.join(zcodeHome, "db", "db.sqlite"));
        db.exec(`
      CREATE TABLE session (
        id TEXT PRIMARY KEY,
        directory TEXT,
        title TEXT,
        version TEXT,
        time_created INTEGER,
        time_updated INTEGER,
        time_archived INTEGER,
        time_deleted INTEGER,
        parent_id TEXT
      );
      CREATE TABLE session_runtime_presence (
        session_id TEXT NOT NULL,
        process_id INTEGER NOT NULL
      );
    `);
        const now = Date.now();
        db.prepare("INSERT INTO session VALUES (?, ?, ?, '1.0.0', ?, ?, NULL, NULL, NULL)").run("z-single", workDir, "Single ZCode", now - 5000, now);
        db.prepare("INSERT INTO session VALUES (?, ?, ?, '1.0.0', ?, ?, NULL, NULL, NULL)").run("z-shared-1", workDir, "Shared 1", now - 4000, now);
        db.prepare("INSERT INTO session VALUES (?, ?, ?, '1.0.0', ?, ?, NULL, NULL, NULL)").run("z-shared-2", workDir, "Shared 2", now - 3000, now);
        // PID 6103 carries one active session + one archived session: raw presence MUST mark sharedPid and reject!
        db.prepare("INSERT INTO session VALUES (?, ?, ?, '1.0.0', ?, ?, NULL, NULL, NULL)").run("z-live-on-shared", workDir, "Live On Shared", now - 2000, now);
        db.prepare("INSERT INTO session VALUES (?, ?, ?, '1.0.0', ?, ?, ?, NULL, NULL)").run("z-archived-on-shared", workDir, "Archived On Shared", now - 2500, now - 1000, now - 500);
        db.prepare("INSERT INTO session_runtime_presence VALUES (?, ?)").run("z-single", 6101);
        db.prepare("INSERT INTO session_runtime_presence VALUES (?, ?)").run("z-shared-1", 6102);
        db.prepare("INSERT INTO session_runtime_presence VALUES (?, ?)").run("z-shared-2", 6102);
        db.prepare("INSERT INTO session_runtime_presence VALUES (?, ?)").run("z-live-on-shared", 6103);
        db.prepare("INSERT INTO session_runtime_presence VALUES (?, ?)").run("z-archived-on-shared", 6103);
        db.close();
        // Valid AGY SQLite fixture matching `agy-native.test.ts` (`conversation_summaries.db`).
        const agyDir = path.join(root, "agy-cli");
        mkdirSync(agyDir, { recursive: true });
        const agyIdExplicit = "11111111-1111-4111-8111-111111111111";
        const agyIdBare = "22222222-2222-4222-8222-222222222222";
        const isoNow = new Date(now).toISOString();
        const agyDb = new DatabaseSync(path.join(agyDir, "conversation_summaries.db"));
        agyDb.exec(`CREATE TABLE conversation_summaries (
      conversation_id TEXT PRIMARY KEY, status TEXT, not_fully_idle INTEGER, killed INTEGER,
      title TEXT, workspace_uris TEXT, last_modified_time TEXT
    )`);
        const insertAgy = agyDb.prepare("INSERT INTO conversation_summaries VALUES (?, ?, ?, ?, ?, ?, ?)");
        insertAgy.run(agyIdExplicit, "CASCADE_RUN_STATUS_IDLE", 0, 0, "Explicit AGY", JSON.stringify([workDir]), isoNow);
        insertAgy.run(agyIdBare, "CASCADE_RUN_STATUS_IDLE", 0, 0, "Bare AGY", JSON.stringify([workDir]), isoNow);
        agyDb.close();
        const procs = makeProcTable([
            { pid: 6101, ppid: 1, createTime: LSTART, name: "zcode" },
            { pid: 6102, ppid: 1, createTime: LSTART, name: "zcode" },
            { pid: 6103, ppid: 1, createTime: LSTART, name: "zcode" },
            { pid: 6201, ppid: 1, createTime: LSTART, name: "agy" },
            { pid: 6202, ppid: 1, createTime: LSTART, name: "agy" },
            { pid: process.pid, ppid: 6101, createTime: LSTART, name: "node" },
        ]);
        const zcodeHost = {
            submit: async () => ({ accepted: true }),
            interrupt: async () => ({ outcome: "ok" }),
        };
        const t = setup({
            nativeNex: true,
            agyDir,
            agyWriters: async () => ({
                sessions: new Set([agyIdExplicit]),
                pidsBySession: new Map([[agyIdExplicit, [6201]]]),
                unknown: true,
            }),
            zcodeHost,
            discovery: {
                claudeLive: { isAlive: () => true, start: { platform: "linux", run } },
                codex: { writer: () => "no" },
                zcodeHomes: [zcodeHome],
                zcode: { pidAlive: () => true, host: zcodeHost },
                coalesceMs: 0,
                liveMs: 50,
                historyMs: 100,
            },
            nativeProcessTable: procs.reader,
        });
        await t.start({ crossDevice: true });
        const endpoint = path.join(root, "data", "cli-agents-bin", "native.json");
        const nexScript = path.join(root, "data", "cli-agents-bin", "nex.mjs");
        await until(() => existsSync(endpoint));
        await until(() => t.bridge.sessions().some((r) => r.engine === "zcode" && r.nativeId === "z-single" && r.sendVia === "host"));
        await until(() => t.bridge.sessions().some((r) => r.engine === "agy" && r.nativeId === agyIdExplicit && r.state !== "stopped"));
        // External ZCode host session with unique PID resolves cleanly.
        const okRun = runNativeScript(nexScript, ["devices", "--json"], { onSpawn: (pid) => procs.registerChild(pid) });
        await until(() => t.messages.some((m) => m.type === "cli.team.call"));
        const zCall = t.messages.find((m) => m.type === "cli.team.call");
        expect(zCall).toMatchObject({ ref: "zcode:z-single", command: "devices", native: true });
        t.bridge.handle({ type: "cli.team.result", callId: zCall.callId, ok: true, text: "zcode ok" });
        expect(JSON.parse((await okRun).stdout)).toMatchObject({ ok: true, text: "zcode ok" });
        // Shared PID across two live ZCode sessions OR across one live + one archived session fails closed.
        procs.table.set(process.pid, { pid: process.pid, ppid: 6102, createTime: LSTART, name: "node" });
        expect((await runNativeScript(nexScript, ["devices", "--json"], { onSpawn: (pid) => procs.registerChild(pid) })).code).toBe(1);
        procs.table.set(process.pid, { pid: process.pid, ppid: 6103, createTime: LSTART, name: "node" });
        const sharedWithArchived = await runNativeScript(nexScript, ["devices", "--json"], { onSpawn: (pid) => procs.registerChild(pid) });
        expect(sharedWithArchived.code).toBe(1);
        expect(JSON.parse(sharedWithArchived.stdout).error).toContain("多个会话");
        expect(t.messages.filter((m) => m.type === "cli.team.call")).toHaveLength(1);
        // Explicit native AGY CLI PID resolves cleanly; bare AGY without per-PID binding fails closed.
        procs.table.set(process.pid, { pid: process.pid, ppid: 6201, createTime: LSTART, name: "node" });
        const agyRun = runNativeScript(nexScript, ["devices", "--json"], { onSpawn: (pid) => procs.registerChild(pid) });
        await until(() => t.messages.filter((m) => m.type === "cli.team.call").length === 2);
        const agyCall = t.messages.filter((m) => m.type === "cli.team.call")[1];
        expect(agyCall).toMatchObject({ ref: `agy:${agyIdExplicit}`, command: "devices", native: true });
        t.bridge.handle({ type: "cli.team.result", callId: agyCall.callId, ok: true, text: "agy ok" });
        expect(JSON.parse((await agyRun).stdout)).toMatchObject({ ok: true, text: "agy ok" });
        procs.table.set(process.pid, { pid: process.pid, ppid: 6202, createTime: LSTART, name: "node" });
        const bareAgy = await runNativeScript(nexScript, ["devices", "--json"], { onSpawn: (pid) => procs.registerChild(pid) });
        expect(bareAgy.code).toBe(1);
        expect(t.messages.filter((m) => m.type === "cli.team.call")).toHaveLength(2);
    });
    it("retains activeLeadRefs native leads within MAX_SESSIONS without displacing other live sessions", async () => {
        liveClaude(4501, CID(1), "idle");
        const writeStoppedClaude = (id, ageSec) => {
            const folder = path.join(claudeDir, "projects", "proj");
            mkdirSync(folder, { recursive: true });
            const file = path.join(folder, `${id}.jsonl`);
            const when = new Date(Date.now() - ageSec * 1000);
            writeFileSync(file, JSON.stringify({ type: "user", uuid: `u-${id}`, timestamp: when.toISOString(), cwd: workDir, message: { role: "user", content: id } }) + "\n");
            utimesSync(file, when, when);
        };
        writeStoppedClaude(CID(2), 10);
        writeStoppedClaude(CID(3), 20);
        writeStoppedClaude(CID(4), 30);
        writeStoppedClaude(CID(5), 3600); // oldest stopped session, pinned as an active native lead
        const t = setup({
            discovery: {
                maxSessions: 3,
                claudeLive: { isAlive: () => true, start: { platform: "linux", run } },
                codex: { writer: () => "no" },
                coalesceMs: 0,
                liveMs: 50,
                historyMs: 100,
            },
        });
        await t.start({ crossDevice: true, activeLeadRefs: [`claude:${CID(5)}`] });
        await until(() => t.bridge.sessions().some((r) => r.nativeId === CID(5)));
        const ids = t.bridge.sessions().map((r) => r.nativeId);
        expect(ids).toHaveLength(3);
        expect(ids).toContain(CID(1)); // live row preserved
        expect(ids).toContain(CID(5)); // active native lead retained ahead of newer stopped rows
        expect(ids).toContain(CID(2)); // remaining slot holds newest stopped row
    });
});
describe("Claude inbox", () => {
    it("marks a live session in the user's terminal as sendable and keeps the socket off the wire", async () => {
        const socket = await inbox();
        liveClaude(501, CID(1), "idle", { messagingSocketPath: socket.socketPath, peerProtocol: 1 });
        liveClaude(502, CID(2), "idle");
        liveClaude(503, CID(3), "idle", { messagingSocketPath: socket.socketPath, peerProtocol: 2 });
        const t = setup();
        await t.start();
        await until(() => t.bridge.sessions().length === 3);
        const rows = Object.fromEntries(t.bridge.sessions().map((row) => [row.nativeId, row]));
        expect(rows[CID(1)].sendVia).toBe("inbox");
        expect(rows[CID(2)].sendVia).toBeUndefined();
        expect(rows[CID(3)].sendVia).toBeUndefined();
        const wire = JSON.stringify(t.messages.filter((m) => m.type === "cli.sessions"));
        expect(wire).not.toContain(socket.socketPath.replace(/\\/g, "\\\\"));
        expect(wire).not.toContain("messagingSocketPath");
        expect(wire).not.toContain('"route"');
        expect(wire).not.toContain(TOKEN);
    });
    it("sends through the inbox and confirms from the transcript", async () => {
        let transcript = "";
        const socket = await inbox((line) => {
            if (line.includes('"type":"user"'))
                appendFileSync(transcript, '{"type":"queue-operation","operation":"enqueue"}\n');
        });
        transcript = liveClaude(501, CID(1), "idle", { messagingSocketPath: socket.socketPath, peerProtocol: 1 });
        writeKey(501, socket.socketPath);
        const t = setup();
        await t.start();
        await until(() => t.bridge.sessions().some((row) => row.sendVia === "inbox"));
        const reply = await t.call("send", { ref: `claude:${CID(1)}`, text: "please continue" });
        expect(reply).toMatchObject({ ok: true, result: { turn: 0, started: false, delivery: "confirmed" } });
        expect(reply.result.waiting).toBeUndefined();
        expect(JSON.parse(socket.lines[0])).toEqual({ type: "auth", token: TOKEN });
        const sent = JSON.parse(socket.lines[1]);
        expect(sent).toMatchObject({ type: "user", session_id: CID(1), priority: "next", msgV: 1 });
        expect(sent.message.content).toContain("please continue");
        expect(sent.message.content).toContain("[NexBot] ");
        expect(JSON.stringify(reply)).not.toContain(TOKEN);
    });
    it("says so when the message could not be confirmed, and when the session waits for an answer", async () => {
        const socket = await inbox();
        liveClaude(501, CID(1), "waiting", { messagingSocketPath: socket.socketPath, peerProtocol: 1, waitingFor: "approve Bash" });
        writeKey(501, socket.socketPath);
        const t = setup({ inboxConfirmMs: 100 });
        await t.start();
        await until(() => t.bridge.sessions().some((row) => row.sendVia === "inbox"));
        const reply = await t.call("send", { ref: `claude:${CID(1)}`, text: "hello" });
        expect(reply).toMatchObject({ ok: true, result: { delivery: "unconfirmed", waiting: true } });
    });
    it("steers a running Claude inbox at priority now without sending the stop message", async () => {
        const socket = await inbox();
        liveClaude(501, CID(1), "busy", { messagingSocketPath: socket.socketPath, peerProtocol: 1 });
        liveClaude(502, CID(2), "idle", { messagingSocketPath: socket.socketPath, peerProtocol: 1 });
        writeKey(501, socket.socketPath);
        writeKey(502, socket.socketPath);
        const t = setup({ inboxConfirmMs: 100 });
        await t.start();
        await until(() => t.bridge.sessions().filter((row) => row.sendVia === "inbox").length === 2);
        expect(await t.call("steer", { ref: `claude:${CID(1)}`, text: "Change the plan" })).toMatchObject({ ok: true, result: { accepted: true, delivery: "unconfirmed" } });
        await until(() => socket.lines.length === 2);
        const sent = JSON.parse(socket.lines[1]);
        expect(sent).toMatchObject({ priority: "now", session_id: CID(1) });
        expect(sent.message.content).toContain("Change the plan");
        expect(sent.message.content).not.toContain("NexBot remote stop");
        expect(await t.call("steer", { ref: `claude:${CID(2)}`, text: "Too late" })).toMatchObject({ ok: false, error: { code: "turn_changed" } });
        expect(socket.lines).toHaveLength(2);
    });
    it("stops a working session through its inbox at priority now, and refuses Stop for one at rest", async () => {
        let transcript = "";
        const socket = await inbox((line) => {
            if (line.includes('"priority":"now"'))
                appendFileSync(transcript, '{"type":"queue-operation","operation":"enqueue"}\n');
        });
        transcript = liveClaude(501, CID(1), "busy", { messagingSocketPath: socket.socketPath, peerProtocol: 1 });
        liveClaude(502, CID(2), "idle", { messagingSocketPath: socket.socketPath, peerProtocol: 1 });
        writeKey(501, socket.socketPath);
        writeKey(502, socket.socketPath);
        const t = setup();
        await t.start();
        await until(() => t.bridge.sessions().filter((row) => row.sendVia === "inbox").length === 2);
        expect(await t.call("interrupt", { ref: `claude:${CID(1)}` })).toMatchObject({ ok: true, result: { outcome: "stopped" } });
        const sent = JSON.parse(socket.lines[1]);
        expect(sent).toMatchObject({ type: "user", session_id: CID(1), priority: "now" });
        expect(sent.message.content).toContain("NexBot remote stop");
        // nothing runs, so there is nothing to stop and nothing is sent
        const before = socket.lines.length;
        expect(await t.call("interrupt", { ref: `claude:${CID(2)}` })).toMatchObject({ ok: false, error: { code: "turn_changed" } });
        expect(socket.lines.length).toBe(before);
    });
    it("refuses a slash command and a session whose inbox is gone, and sends nothing", async () => {
        const socket = await inbox();
        liveClaude(501, CID(1), "idle", { messagingSocketPath: socket.socketPath, peerProtocol: 1 });
        const gone = inboxName();
        liveClaude(502, CID(2), "idle", { messagingSocketPath: gone, peerProtocol: 1 });
        writeKey(501, socket.socketPath);
        writeKey(502, gone);
        const t = setup();
        await t.start();
        await until(() => t.bridge.sessions().filter((row) => row.sendVia === "inbox").length === 2);
        expect(await t.call("send", { ref: `claude:${CID(1)}`, text: "/clear" })).toMatchObject({ ok: false, error: { code: "invalid" } });
        expect(socket.lines).toEqual([]);
        expect(await t.call("send", { ref: `claude:${CID(2)}`, text: "hi" })).toMatchObject({ ok: false, error: { code: "stopped" } });
    });
    it("reports a missing key file without detail", async () => {
        const socket = await inbox();
        liveClaude(501, CID(1), "idle", { messagingSocketPath: socket.socketPath, peerProtocol: 1 });
        const t = setup();
        await t.start();
        await until(() => t.bridge.sessions().some((row) => row.sendVia === "inbox"));
        const reply = await t.call("send", { ref: `claude:${CID(1)}`, text: "hi" });
        expect(reply).toMatchObject({ ok: false, error: { code: "not_in_terminal" } });
        expect(socket.lines).toEqual([]);
    });
});
// ---------------------------------------------------------------------------
// Codex shared daemon
class FakeDaemon {
    received = [];
    loaded = [];
    onLine = () => { };
    onClose = () => { };
    closed = false;
    peer = {
        send: (line) => {
            if (this.closed)
                return false;
            const message = JSON.parse(line);
            this.received.push(message);
            queueMicrotask(() => this.handle(message));
            return true;
        },
        close: () => {
            if (this.closed)
                return;
            this.closed = true;
            this.onClose();
        },
        onLine: (listener) => void (this.onLine = listener),
        onClose: (listener) => void (this.onClose = listener),
    };
    push(message) {
        this.onLine(JSON.stringify(message));
    }
    handle(message) {
        const { id, method } = message;
        if (id === undefined || typeof method !== "string")
            return;
        const params = (message.params ?? {});
        const result = method === "thread/loaded/list"
            ? { data: this.loaded, nextCursor: null }
            : method === "thread/turns/list"
                ? { data: [], nextCursor: null }
                : method === "turn/start"
                    ? { turn: { id: "turn-1", status: "inProgress" } }
                    : method === "thread/resume"
                        ? { thread: { id: params.threadId } }
                        : {};
        this.push({ id, result });
    }
    methods() {
        return this.received.flatMap((m) => (typeof m.method === "string" ? [m.method] : []));
    }
}
function codexRollout(id, originator = "codex-tui", cliVersion = "0.99.0") {
    const day = new Date(Date.now() - 3_600_000);
    const folder = path.join(codexHome, "sessions", String(day.getUTCFullYear()), String(day.getUTCMonth() + 1).padStart(2, "0"), String(day.getUTCDate()).padStart(2, "0"));
    mkdirSync(folder, { recursive: true });
    const file = path.join(folder, `rollout-2026-11-15T10-00-00-${id}.jsonl`);
    const at = day.toISOString();
    writeFileSync(file, [
        JSON.stringify({ timestamp: at, type: "session_meta", payload: { id, cwd: workDir, originator, source: "cli", cli_version: cliVersion } }),
        JSON.stringify({ timestamp: at, type: "event_msg", payload: { type: "user_message", message: "earlier" } }),
    ].join("\n") + "\n");
    utimesSync(file, day, day);
    return file;
}
describe("Codex shared daemon", () => {
    async function joined() {
        codexRollout(XID(1));
        codexRollout(XID(2));
        const daemon = new FakeDaemon();
        daemon.loaded = [XID(1)];
        const t = setup({ codexDaemon: { connect: async () => daemon.peer, detect: async () => true, listEveryMs: 0, retryMs: 60_000 } });
        await t.start();
        await until(() => t.bridge.sessions().some((row) => row.nativeId === XID(1) && row.sendVia === "daemon"));
        return { t, daemon };
    }
    it("offers sending only for the threads the daemon has loaded", async () => {
        const { t } = await joined();
        const rows = Object.fromEntries(t.bridge.sessions().map((row) => [row.nativeId, row]));
        expect(rows[XID(1)]).toMatchObject({ sendVia: "daemon", state: "idle" });
        expect(rows[XID(2)].sendVia).toBeUndefined();
        expect(JSON.stringify(t.messages)).not.toContain('"route"');
    });
    it("starts a turn through the daemon", async () => {
        const { t, daemon } = await joined();
        const reply = await t.call("send", { ref: `codex:${XID(1)}`, text: "go on" });
        expect(reply).toMatchObject({ ok: true, result: { turn: 0, started: true } });
        expect(daemon.methods()).toEqual(expect.arrayContaining(["initialize", "initialized", "thread/resume", "turn/start"]));
        const start = daemon.received.find((m) => m.method === "turn/start")?.params;
        expect(start).toMatchObject({ threadId: XID(1), input: [{ type: "text", text: "go on" }] });
    });
    it("keeps refusing a thread the daemon does not have", async () => {
        const { t, daemon } = await joined();
        // a rollout that nothing runs reads as stopped, exactly as before
        expect(await t.call("send", { ref: `codex:${XID(2)}`, text: "x" })).toMatchObject({ ok: false, error: { code: "stopped" } });
        expect(daemon.methods()).not.toContain("turn/start");
    });
    it("relays an approval as a request and answers it through the daemon", async () => {
        const { t, daemon } = await joined();
        daemon.push({ id: "srv-1", method: "item/commandExecution/requestApproval", params: { threadId: XID(1), turnId: "t", itemId: "i", command: "npm test" } });
        await until(() => t.messages.some((m) => m.type === "cli.request"));
        const request = t.messages.find((m) => m.type === "cli.request");
        expect(request).toMatchObject({ ref: `codex:${XID(1)}`, kind: "permission", tool: "shell", summary: "npm test" });
        const reply = await t.call("answer", { id: request.id, decision: "allow" });
        expect(reply).toMatchObject({ ok: true, result: { outcome: "ok" } });
        expect(daemon.received.at(-1)).toEqual({ id: "srv-1", result: { decision: "accept" } });
        expect(await t.call("answer", { id: request.id, decision: "allow" })).toMatchObject({ ok: false, error: { code: "not_found" } });
    });
    it("asks a request_user_input_async question as a card and answers it the way the Codex app does", async () => {
        const file = codexRollout(XID(1));
        const asked = { questions: [{ title: "发到哪一端？", options: ["Android", "全部"] }] };
        appendFileSync(file, JSON.stringify({
            timestamp: new Date(Date.now() - 60_000).toISOString(),
            type: "response_item",
            payload: { type: "function_call", name: "request_user_input_async", arguments: JSON.stringify(asked), call_id: "call_q1" },
        }) + "\n");
        const daemon = new FakeDaemon();
        daemon.loaded = [XID(1)];
        const t = setup({ codexDaemon: { connect: async () => daemon.peer, detect: async () => true, listEveryMs: 0, retryMs: 60_000 } });
        await t.start();
        await until(() => t.messages.some((m) => m.type === "cli.request"));
        const request = t.messages.find((m) => m.type === "cli.request");
        expect(request).toMatchObject({
            ref: `codex:${XID(1)}`,
            kind: "question",
            tool: "request_user_input_async",
            questions: [{ question: "发到哪一端？", options: [{ label: "Android" }, { label: "全部" }] }],
        });
        await until(() => t.bridge.sessions().some((row) => row.nativeId === XID(1) && row.sendVia === "daemon"));
        const reply = await t.call("answer", { id: request.id, decision: "allow", answers: { "发到哪一端？": "Android" } });
        expect(reply).toMatchObject({ ok: true, result: { outcome: "ok" } });
        const start = daemon.received.find((m) => m.method === "turn/start")?.params;
        const text = String(start.input[0]?.text);
        expect(text.startsWith("<send_user_message_question_reply>\n")).toBe(true);
        expect(JSON.parse(text.split("\n")[1])).toEqual([
            { questionItemId: JSON.stringify(["request_user_input_async", "call_q1", 0]), question: "发到哪一端？", answer: "Android" },
        ]);
        expect(await t.call("answer", { id: request.id, decision: "allow", answers: { "发到哪一端？": "全部" } })).toMatchObject({ ok: false, error: { code: "not_found" } });
    });
    it("takes the send route away when the daemon goes", async () => {
        const { t, daemon } = await joined();
        daemon.peer.close();
        await until(() => t.bridge.sessions().find((row) => row.nativeId === XID(1))?.sendVia === undefined);
        expect(await t.call("send", { ref: `codex:${XID(1)}`, text: "x" })).toMatchObject({ ok: false, error: { code: "stopped" } });
    });
    it("does nothing about a daemon when there is no control socket", async () => {
        codexRollout(XID(1));
        let connects = 0;
        const t = setup({ codexDaemon: { connect: async () => (connects++, new FakeDaemon().peer) } });
        await t.start();
        await until(() => t.bridge.sessions().length === 1);
        expect(connects).toBe(0);
        expect(t.bridge.sessions()[0].sendVia).toBeUndefined();
    });
});
// ---------------------------------------------------------------------------
// Codex App chats that live only in the database
describe("Codex App chats", () => {
    it("queues once in a matching active App chat and keeps other routes unchanged", async () => {
        codexRollout(XID(1), "Codex Desktop", "0.171.0-alpha.13");
        codexRollout(XID(2), "Codex Desktop", "0.163.0");
        codexRollout(XID(3), "codex-tui", "0.171.0-alpha.13");
        const queued = [];
        const t = setup({
            discovery: { codex: { writer: () => "yes" } },
            codexDesktopQueue: {
                refresh: async () => { },
                supports: (version) => version === "0.171.0-alpha.13",
                send: async (input) => { queued.push(input); },
            },
        });
        await t.start();
        const rows = Object.fromEntries(t.bridge.sessions().map((row) => [row.nativeId, row]));
        expect(rows[XID(1)]).toMatchObject({ sendVia: "inbox", liveIn: "desktop" });
        expect(rows[XID(2)].sendVia).toBeUndefined();
        expect(rows[XID(3)].sendVia).toBeUndefined();
        const ref = `codex:${XID(1)}`;
        expect(await t.call("send", { ref, text: "-keep going" })).toMatchObject({
            ok: true, result: { started: false, delivery: "unconfirmed" },
        });
        expect(queued).toEqual([{ home: codexHome, threadId: XID(1), version: "0.171.0-alpha.13", text: "-keep going" }]);
    });
    function makeDb() {
        const state = new DatabaseSync(path.join(codexHome, "state_5.sqlite"));
        state.exec("CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, cwd TEXT, title TEXT, name TEXT, archived INTEGER, recency_at_ms INTEGER, originator TEXT, source TEXT)");
        state.prepare("INSERT INTO threads (id, rollout_path, cwd, title, name, archived, recency_at_ms, originator, source) VALUES (?, '', ?, ?, NULL, 0, ?, 'Codex Desktop', 'vscode')").run(XID(7), workDir, "App only chat", Date.now() - 1000);
        state.close();
        const history = new DatabaseSync(path.join(codexHome, "thread_history_1.sqlite"));
        history.exec("CREATE TABLE thread_turns (thread_id TEXT, turn_id TEXT, rollout_ordinal INTEGER, status TEXT, error_json TEXT, started_at INTEGER, completed_at INTEGER, rollout_end_ordinal INTEGER)");
        history.exec("CREATE TABLE thread_items (thread_id TEXT, turn_id TEXT, item_id TEXT, rollout_ordinal INTEGER, created_at_ms INTEGER, item_json TEXT, item_type TEXT, updated_at_ordinal INTEGER)");
        history.prepare("INSERT INTO thread_turns (thread_id, turn_id, rollout_ordinal, status, started_at, completed_at) VALUES (?, 't1', 0, 'completed', ?, ?)").run(XID(7), Date.now() - 9000, Date.now() - 8000);
        history.close();
        const addItem = (id, text, ordinal) => {
            const db = new DatabaseSync(path.join(codexHome, "thread_history_1.sqlite"));
            db.prepare("INSERT INTO thread_items (thread_id, turn_id, item_id, rollout_ordinal, created_at_ms, item_json, item_type, updated_at_ordinal) VALUES (?, 't1', ?, ?, ?, ?, NULL, ?)").run(XID(7), id, ordinal, Date.now() - 5000 + ordinal, JSON.stringify({ type: "agentMessage", id, text }), ordinal);
            db.close();
        };
        return { addItem };
    }
    it("lists the chat, reads it and streams new items while watched", async () => {
        const { addItem } = makeDb();
        addItem("i1", "first answer", 1);
        const t = setup();
        await t.start();
        await until(() => t.bridge.sessions().some((row) => row.nativeId === XID(7)));
        const row = t.bridge.sessions().find((r) => r.nativeId === XID(7));
        expect(row).toMatchObject({ title: "App only chat", state: "idle", liveIn: "desktop" });
        expect(row.sendVia).toBeUndefined();
        const read = await t.call("read", { ref: `codex:${XID(7)}` });
        const items = read.result.items;
        expect(items.some((item) => item.kind === "assistant" && item.text === "first answer")).toBe(true);
        expect(await t.call("watch", { ref: `codex:${XID(7)}` })).toMatchObject({ ok: true });
        const pages = () => t.messages.filter((m) => m.type === "cli.items" && m.ref === `codex:${XID(7)}`);
        expect(pages()[0].reset).toBe(true);
        addItem("i2", "second answer", 2);
        await until(() => pages().some((page) => page.items.some((item) => item.kind === "assistant" && item.text === "second answer")));
        const delta = pages().at(-1);
        expect(delta.reset).toBeUndefined();
        expect(delta.epoch).toBe(pages()[0].epoch);
        expect(delta.items).not.toContainEqual(expect.objectContaining({ text: "first answer" }));
        await t.call("unwatch", { ref: `codex:${XID(7)}` });
        const count = pages().length;
        addItem("i3", "third answer", 3);
        await new Promise((resolve) => setTimeout(resolve, 200));
        expect(pages()).toHaveLength(count);
    });
    it("cannot be sent to or continued", async () => {
        makeDb();
        const t = setup();
        await t.start();
        await until(() => t.bridge.sessions().some((row) => row.nativeId === XID(7)));
        expect(await t.call("send", { ref: `codex:${XID(7)}`, text: "hi" })).toMatchObject({ ok: false, error: { code: "not_in_terminal" } });
        expect(await t.call("continue", { ref: `codex:${XID(7)}` })).toMatchObject({ ok: false, error: { code: "open_elsewhere" } });
    });
});
