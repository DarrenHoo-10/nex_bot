import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import vm from "node:vm";
import { afterEach, describe, expect, it } from "vitest";
import { cliKey, cliRef } from "../../../shared/cli-agents.ts";
import { parsePureNexCommand } from "../../../shared/cli-team.ts";
import { maskText, maskVariants, StreamMasker } from "../../../shared/secrets.ts";
import { HookServer, TurnTracker } from "../cli-agents-node/hooks.ts";
import { ensureTeamBin, NEX_CLI_SOURCE, NEX_MCP_SOURCE, NEX_MCP_TOOL_NAMES } from "../cli-agents-node/team-cli.ts";
import { createPersonalApp } from "../index.ts";
const cleanup = [];
afterEach(async () => {
    for (const fn of cleanup.splice(0).reverse())
        await fn();
});
function extractInlineMasker() {
    const start = NEX_CLI_SOURCE.indexOf("// --- Inline secret masking");
    const end = NEX_CLI_SOURCE.indexOf("function usage()");
    expect(start).toBeGreaterThan(-1);
    expect(end).toBeGreaterThan(start);
    const snippet = NEX_CLI_SOURCE.slice(start, end) + "\n({ maskVariants, StreamMasker });";
    return vm.runInNewContext(snippet, { Buffer });
}
function runNode(scriptPath, args, options) {
    return new Promise((resolve, reject) => {
        const child = spawn(process.execPath, [scriptPath, ...args], {
            env: { ...process.env, ...options.env },
            stdio: ["pipe", "pipe", "pipe"],
            shell: false,
        });
        let stdout = "";
        let stderr = "";
        child.stdout.setEncoding("utf8");
        child.stderr.setEncoding("utf8");
        child.stdout.on("data", (d) => { stdout += d; });
        child.stderr.on("data", (d) => { stderr += d; });
        child.on("error", reject);
        child.on("close", (code) => resolve({ code, stdout, stderr }));
        if (options.stdin !== undefined) {
            child.stdin.write(options.stdin);
        }
        child.stdin.end();
    });
}
async function until(check, timeoutMs = 10_000) {
    const end = Date.now() + timeoutMs;
    while (!(await check())) {
        if (Date.now() > end)
            throw new Error("Timed out waiting for condition");
        await new Promise((r) => setTimeout(r, 25));
    }
}
describe("M6 NexAgent nex secret", () => {
    it("keeps inline nex.mjs StreamMasker and maskVariants identical to shared/secrets.ts", () => {
        const inline = extractInlineMasker();
        const samples = [
            "sk-proj-1234567890abcdef",
            "p@ss/w?rd&with=special#chars+🚀",
            'line1\n"quoted"\t\\slash',
            "short",
            "abc",
        ];
        for (const s of samples) {
            expect(inline.maskVariants(s)).toEqual(maskVariants(s));
        }
        const entries = [
            { value: samples[0], label: "OpenAI.api_key" },
            { value: samples[1], label: "DB.password" },
        ];
        const b64 = Buffer.from(samples[0], "utf8").toString("base64");
        const uri = encodeURIComponent(samples[1]);
        const payload = `prefix ${samples[0]} middle ${b64} and ${samples[1]} plus ${uri} suffix`;
        const expected = maskText(payload, entries).text;
        for (const chunkSize of [1, 3, 7, 19]) {
            const sharedMasker = new StreamMasker(entries);
            const inlineMasker = new inline.StreamMasker(entries);
            let sharedOut = "";
            let inlineOut = "";
            for (let i = 0; i < payload.length; i += chunkSize) {
                const piece = payload.slice(i, i + chunkSize);
                sharedOut += sharedMasker.push(piece);
                inlineOut += inlineMasker.push(piece);
            }
            sharedOut += sharedMasker.flush();
            inlineOut += inlineMasker.flush();
            expect(inlineOut).toBe(expected);
            expect(sharedOut).toBe(expected);
            expect(inlineMasker.count).toBe(sharedMasker.count);
        }
    });
    it("auto-approves safe nex secret subcommands in ask mode but refuses nex secret run", () => {
        expect(parsePureNexCommand("nex secret list")).toMatchObject({ subcommand: "secret list", fileArgs: [] });
        expect(parsePureNexCommand("nex secret show sec_abcdef234567")).toMatchObject({ subcommand: "secret show" });
        expect(parsePureNexCommand("nex secret request --scene API --form .nex-team/form.json")).toMatchObject({
            subcommand: "secret request",
            fileArgs: [".nex-team/form.json"],
        });
        expect(parsePureNexCommand('nex secret request --scene API --form \'[{"key":"k","label":"K","type":"password"}]\'')).toMatchObject({
            subcommand: "secret request",
            fileArgs: [],
        });
        expect(parsePureNexCommand("nex secret reveal sec_abcdef234567")).toMatchObject({ subcommand: "secret reveal" });
        expect(parsePureNexCommand("nex secret put --scene API --form .nex-team/form.json")).toMatchObject({
            subcommand: "secret put",
            fileArgs: [".nex-team/form.json"],
        });
        expect(parsePureNexCommand("nex secret rename sec_abcdef234567 --scene New --version 1")).toMatchObject({
            subcommand: "secret rename",
        });
        expect(parsePureNexCommand("nex secret delete sec_abcdef234567 --version 1")).toMatchObject({
            subcommand: "secret delete",
        });
        // CRITICAL: `nex secret run` executes arbitrary child commands and MUST NOT be auto-approved!
        expect(parsePureNexCommand("nex secret run sec_abcdef234567 -- env")).toBeNull();
        expect(parsePureNexCommand("nex secret run sec_abcdef234567 --env K=api_key -- node app.js")).toBeNull();
        // Shell chaining also rejected
        expect(parsePureNexCommand("nex secret list && whoami")).toBeNull();
    });
    it("exposes secret MCP tools without run", () => {
        expect(NEX_MCP_TOOL_NAMES).toContain("nex_secret_list");
        expect(NEX_MCP_TOOL_NAMES).toContain("nex_secret_request");
        expect(NEX_MCP_TOOL_NAMES).toContain("nex_secret_reveal");
        expect(NEX_MCP_TOOL_NAMES).toContain("nex_secret_rename");
        expect(NEX_MCP_TOOL_NAMES).toContain("nex_secret_delete");
        expect(NEX_MCP_TOOL_NAMES).not.toContain("nex_secret_run");
        expect(NEX_MCP_SOURCE).not.toContain('"nex_secret_run"');
    });
    it("runs full nex secret put/list/request(--wait)/run(streaming mask)/delete(confirm) lifecycle with zero plaintext in DB", async () => {
        const dir = mkdtempSync(path.join(os.tmpdir(), "nex-m6-secrets-"));
        const hookDir = mkdtempSync(path.join(os.tmpdir(), "nex-m6-hooks-"));
        cleanup.push(() => {
            rmSync(dir, { recursive: true, force: true });
            rmSync(hookDir, { recursive: true, force: true });
        });
        const token = "owner-m6-token";
        const app = await createPersonalApp({
            dir,
            key: randomBytes(32),
            token,
            identity: false,
            memoryRuntime: false,
            hostDevice: false,
        });
        cleanup.push(() => app.close());
        // Simulate one online device + live session connected directly to app.cliHub
        const { deviceId } = app.gateway.pair("M6 Test PC");
        const ref = cliRef("claude", "sess_m6_1");
        const sessionKey = cliKey(deviceId, ref);
        const pendingReplies = new Map();
        // Wire link.sendCli on gateway so hub's cli.secret.result reaches our local HookServer
        const origSendCli = app.gateway.sendCli.bind(app.gateway);
        app.gateway.sendCli = (targetDeviceId, msg) => {
            if (targetDeviceId === deviceId && msg.type === "cli.secret.result") {
                const resolver = pendingReplies.get(msg.callId);
                if (resolver) {
                    pendingReplies.delete(msg.callId);
                    resolver({
                        ok: msg.ok,
                        ...(msg.text !== undefined ? { text: msg.text } : {}),
                        ...(msg.data !== undefined ? { data: msg.data } : {}),
                        ...(msg.error !== undefined ? { error: msg.error } : {}),
                    });
                }
                return;
            }
            origSendCli(targetDeviceId, msg);
        };
        app.cliHub.deviceOnline(deviceId, { version: 1, engines: ["claude"], terminal: { name: "herdr-core", version: "0.1.21", ready: true }, features: ["models"] });
        app.cliHub.fromDevice(deviceId, {
            type: "cli.sessions",
            full: true,
            seq: 1,
            removes: [],
            upserts: [
                {
                    engine: "claude",
                    nativeId: "sess_m6_1",
                    configDir: dir,
                    cwd: dir,
                    title: "M6 测试会话",
                    state: "idle",
                    liveIn: "nexbot",
                    sendVia: "terminal",
                    lastActivityAt: Date.now(),
                },
            ],
        });
        // Core started this session (its `start` op record): only such sessions may use `nex secret`.
        app.store.insert("cli_agent_ops", { id: `op_${randomBytes(6).toString("hex")}`, device_id: deviceId, session_key: sessionKey, op: "start", args_json: "{}", status: "succeeded", error_code: null, created_by: "owner", created_at: Date.now(), finished_at: Date.now() });
        const turns = new TurnTracker(() => true);
        const hookServer = new HookServer({
            dir: hookDir,
            emit: (m) => {
                app.cliHub.fromDevice(deviceId, m);
                return true;
            },
            turns,
            active: () => true,
            isLive: (r) => r === ref,
            enableHttpFallback: true,
            secretCall: (callerRef, command, args) => new Promise((resolve) => {
                const callId = `call_${randomBytes(6).toString("hex")}`;
                pendingReplies.set(callId, resolve);
                app.cliHub.fromDevice(deviceId, {
                    type: "cli.secret.call",
                    callId,
                    ref: callerRef,
                    command,
                    args,
                });
            }),
        });
        await hookServer.start();
        cleanup.push(() => hookServer.close());
        const { binDir } = ensureTeamBin(hookDir, process.execPath);
        const nexMjs = path.join(binDir, "nex.mjs");
        const sessionToken = hookServer.sessionTokenFor(ref);
        const baseEnv = {
            NEX_PIPE: hookServer.pipe,
            NEX_HTTP: hookServer.httpUrl ?? undefined,
            NEX_SESSION: sessionToken,
        };
        // 1. Invalid token must be rejected
        const badAuth = await runNode(nexMjs, ["secret", "list"], {
            env: { ...baseEnv, NEX_SESSION: "0".repeat(64) + ".claude:sess_m6_1" },
        });
        expect(badAuth.code).toBe(1);
        expect(badAuth.stderr).toContain("只能在 NexBot 启动的会话里使用");
        // 2. `nex secret put` via stdin creates a secret
        const canary1 = "NEXBOT-M6-PUT-CANARY-777777";
        const putForm = JSON.stringify([{ key: "api_key", label: "API Key", type: "password", required: true }]);
        const putRes = await runNode(nexMjs, ["secret", "put", "--scene", "CLI 支付密钥", "--form", putForm, "--json"], { env: baseEnv, stdin: JSON.stringify({ api_key: canary1 }) });
        expect(putRes.code).toBe(0);
        const putJson = JSON.parse(putRes.stdout);
        expect(putJson.ok).toBe(true);
        const itemId = putJson.data.item.id;
        expect(putRes.stdout).not.toContain(canary1);
        // 3. `nex secret list` & `nex secret show` return metadata, zero plaintext
        const listRes = await runNode(nexMjs, ["secret", "list", "支付"], { env: baseEnv });
        expect(listRes.code).toBe(0);
        expect(listRes.stdout).toContain(itemId);
        expect(listRes.stdout).not.toContain(canary1);
        // 4. `nex secret run` injects env, masks stdout & stderr across chunk boundaries, preserves exit code
        const childScript = [
            'const v = process.env.MY_PAY_KEY || "";',
            'const b = Buffer.from(v, "utf8").toString("base64");',
            'process.stdout.write("LEN=" + v.length + "\\n");',
            'process.stdout.write("RAW=" + v.slice(0, 10));',
            'setTimeout(() => {',
            '  process.stdout.write(v.slice(10) + "\\n");',
            '  process.stderr.write("ERR_B64=" + b.slice(0, 8));',
            '  setTimeout(() => { process.stderr.write(b.slice(8) + "\\n"); process.exit(7); }, 15);',
            '}, 15);',
        ].join("");
        const runRes = await runNode(nexMjs, ["secret", "run", itemId, "--env", "MY_PAY_KEY=api_key", "--", process.execPath, "-e", childScript], { env: baseEnv });
        expect(runRes.code).toBe(7);
        expect(runRes.stdout).toContain(`LEN=${canary1.length}`);
        expect(runRes.stdout).toContain("[密钥:CLI 支付密钥·API Key]");
        expect(runRes.stderr).toContain("[密钥:CLI 支付密钥·API Key]");
        expect(runRes.stdout).not.toContain(canary1);
        expect(runRes.stderr).not.toContain(canary1);
        expect(runRes.stderr).not.toContain(Buffer.from(canary1, "utf8").toString("base64"));
        // Check vault_events recorded cli-run
        const detail = app.vault.get(itemId);
        expect(detail.events.some((e) => e.action === "use" && e.sink === "cli-run" && e.channel === "app")).toBe(true);
        // 5. `nex secret request --wait` creates secret-fill card in hub.requests and resolves upon HTTP submit
        const canary2 = "NEXBOT-M6-WAIT-CANARY-888888";
        const waitPromise = runNode(nexMjs, ["secret", "request", "--scene", "等待测试 Key", "--form", putForm, "--wait", "--json"], { env: baseEnv });
        await until(() => app.cliHub.requests(sessionKey).some((r) => r.kind === "secret-fill" && r.secret?.scene === "等待测试 Key"));
        const fillCardReq = app.cliHub.requests(sessionKey).find((r) => r.kind === "secret-fill" && r.secret?.scene === "等待测试 Key");
        expect(app.cliHub.summary().waiting).toBeGreaterThanOrEqual(1);
        const submitResp = await fetch(`${app.origin}/api/secret-requests/${fillCardReq.secret.requestId}/submit`, {
            method: "POST",
            headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
            body: JSON.stringify({ values: { api_key: canary2 } }),
        });
        expect(submitResp.status).toBe(200);
        const waitRes = await waitPromise;
        expect(waitRes.code).toBe(0);
        expect(JSON.parse(waitRes.stdout)).toMatchObject({ ok: true, data: { status: "provided", scene: "等待测试 Key" } });
        expect(waitRes.stdout).not.toContain(canary2);
        expect(app.cliHub.requests(sessionKey).some((r) => r.id === fillCardReq.id)).toBe(false);
        // 6. `nex secret delete` pops a permission confirmation card before deleting
        const delPromise = runNode(nexMjs, ["secret", "delete", itemId, "--version", "1"], { env: baseEnv });
        await until(() => app.cliHub.requests(sessionKey).some((r) => r.tool === "nexbot:secret:confirm"));
        const confirmReq = app.cliHub.requests(sessionKey).find((r) => r.tool === "nexbot:secret:confirm");
        await app.cliHub.answer("owner", confirmReq.id, "allow");
        const delRes = await delPromise;
        expect(delRes.code).toBe(0);
        expect(app.vault.list().some((i) => i.id === itemId)).toBe(false);
        // 7. Zero canary plaintext in core.db / core.db-wal!
        for (const file of [path.join(dir, "core.db"), path.join(dir, "core.db-wal")]) {
            if (!existsSync(file))
                continue;
            const buf = readFileSync(file);
            expect(buf.includes(Buffer.from(canary1, "utf8"))).toBe(false);
            expect(buf.includes(Buffer.from(canary2, "utf8"))).toBe(false);
        }
    }, 30_000);
});
