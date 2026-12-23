// Agent mode end to end: a disposable Core, a real DeviceGateway socket, a real
// DeviceNode (as the desktop executor builds it) with the cli-agent bridge, and a
// simulated browser on the Core's stream socket. herdr-core is a fake unless
// NEX_HC_REAL=1 is set, which runs the packaged binary in an isolated session
// with scripts/testing/fake-tui.mjs as the program. No real claude or codex CLI
// runs and no home directory is read.
import { execFileSync, spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { chmodSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import os from "node:os";
import { DatabaseSync } from "node:sqlite";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { WebSocket } from "ws";
import { afterEach, describe, expect, it } from "vitest";
import { createPersonalApp } from "../index.ts";
import { createClientNode } from "../client-node.ts";
import { TERM_INPUT, TERM_OUTPUT, decodeTermFrame, encodeTermFrame } from "../../../shared/cli-agent-frames.ts";
import { HerdrCore, locateHerdrCore } from "./hc.ts";
import { FakeHc } from "./fake-hc.ts";
import { agyProxyEnvironment } from "./agy-native.ts";
const OWNER = "synthetic-cli-integration-owner";
const LSTART = "Sun Nov 15 09:00:00 2026";
const run = async (_file, args) => ({ code: 0, stdout: args[args.length - 1].split(",").map((p) => `${p} ${LSTART}`).join("\n") });
const cleanups = [];
afterEach(async () => {
    const failures = [];
    for (const cleanup of cleanups.splice(0).reverse()) {
        try {
            await cleanup();
        }
        catch (error) {
            failures.push(error);
        }
    }
    if (failures.length)
        throw failures[0];
});
const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
async function until(read, what, ms = 8000) {
    const end = Date.now() + ms;
    for (;;) {
        const value = read();
        if (value)
            return value;
        if (Date.now() > end)
            throw new Error("Timed out waiting for " + what);
        await wait(15);
    }
}
function tempDir(prefix) {
    const root = mkdtempSync(path.join(os.tmpdir(), prefix));
    cleanups.push(() => {
        if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith(prefix))
            throw Error("Unsafe cleanup");
        for (let attempt = 0;; attempt++) {
            try {
                rmSync(root, { recursive: true, force: true });
                return;
            }
            catch (error) {
                if (attempt > 20)
                    throw error;
                // a terminal that was just stopped may still hold its folder for a moment
                Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 250);
            }
        }
    });
    return root;
}
async function connectBrowser(origin) {
    const ws = new WebSocket(origin.replace("http:", "ws:") + "/api/cli-agents/stream", { headers: { Cookie: "nex=" + OWNER, Origin: origin } });
    cleanups.push(() => void ws.terminate());
    const browser = {
        ws,
        msgs: [],
        bins: [],
        send: (message) => ws.send(JSON.stringify(message)),
        find: (type, pred = () => true) => until(() => browser.msgs.find((m) => m.type === type && pred(m)), type, 15_000),
        output: (sid) => browser.bins
            .map((frame) => decodeTermFrame(frame))
            .filter((frame) => frame && frame.type === TERM_OUTPUT && frame.sid === sid)
            .map((frame) => Buffer.from(frame.payload).toString("utf8"))
            .join(""),
    };
    ws.on("message", (raw, isBinary) => {
        if (isBinary)
            browser.bins.push(new Uint8Array(raw));
        else
            browser.msgs.push(JSON.parse(raw.toString()));
    });
    await new Promise((resolve, reject) => {
        ws.on("open", () => resolve());
        ws.on("error", reject);
        ws.on("unexpected-response", (_r, res) => reject(new Error("refused " + res.statusCode)));
    });
    return browser;
}
async function stack(bridge, setup = () => undefined, root = tempDir("nex-cli-int-")) {
    const claudeDir = path.join(root, "claude");
    const codexHome = path.join(root, "codex");
    const workDir = path.join(root, "work");
    const dataDir = path.join(root, "node");
    for (const dir of [claudeDir, codexHome, workDir])
        mkdirSync(dir, { recursive: true });
    setup({ claudeDir, workDir, root });
    const app = await createPersonalApp({ dir: path.join(root, "core"), key: randomBytes(32), token: OWNER, identity: false, memoryRuntime: false, hostDevice: false, cliAgents: { graceMs: 0 } });
    cleanups.push(() => app.close());
    const call = async (route, data) => {
        const response = await fetch(app.origin + "/api/" + route, { headers: { Authorization: "Bearer " + OWNER, "Content-Type": "application/json" }, ...(data ? { method: "POST", body: JSON.stringify(data) } : {}) });
        return { status: response.status, data: (await response.json()) };
    };
    const node = createClientNode(dataDir, randomBytes(32), () => undefined, undefined, {
        cliAgents: {
            claudeDirs: [claudeDir],
            codexHomes: [codexHome],
            discovery: { claudeLive: { isAlive: () => true, start: { platform: "linux", run } }, codex: { writer: () => "no" }, coalesceMs: 0, liveMs: 100, historyMs: 200 },
            cliVersion: async () => "9.9.9",
            homedir: path.join(root, "home"),
            rowWaitMs: 4000,
            coalesceMs: 5,
            // the Claude plugin is off unless a test turns it on
            pluginDir: null,
            ...bridge,
        },
    });
    let closed = false;
    const closeNode = async () => { if (!closed) {
        closed = true;
        await node.close();
    } };
    cleanups.push(closeNode);
    const pair = app.gateway.pair("Integration device");
    node.node.configure({ origin: app.origin, token: pair.token, root: "", exec: false });
    await until(() => node.node.status === "已连接", "device connected", 15_000);
    return {
        origin: app.origin,
        call,
        deviceId: pair.deviceId,
        workDir,
        claudeDir,
        dataDir,
        closeNode,
        hub: app.cliHub,
        listed: async (count) => void (await until(() => app.cliHub.list().sessions.length >= count, `${count} listed sessions`, 15_000)),
    };
}
function claudeTranscript(claudeDir, id, text, cwd) {
    const folder = path.join(claudeDir, "projects", "proj");
    mkdirSync(folder, { recursive: true });
    const file = path.join(folder, `${id}.jsonl`);
    writeFileSync(file, JSON.stringify({ type: "user", uuid: `u-${id.slice(-4)}`, timestamp: new Date().toISOString(), cwd, message: { role: "user", content: text } }) + "\n");
    const old = new Date(Date.now() - 60_000);
    utimesSync(file, old, old);
}
it("lets Windows AGY use a local system proxy while preserving an explicit proxy", async () => {
    const windows = async () => ({ code: 0, stdout: "http=127.0.0.1:1234;https=127.0.0.1:2345" });
    expect(await agyProxyEnvironment("win32", {}, windows)).toMatchObject({ HTTP_PROXY: "http://127.0.0.1:1234", HTTPS_PROXY: "http://127.0.0.1:2345", NO_PROXY: "localhost,127.0.0.1,::1" });
    expect(await agyProxyEnvironment("win32", { https_proxy: "http://example.invalid:7890" }, windows)).toEqual({});
    expect(await agyProxyEnvironment("darwin", {}, windows)).toEqual({});
});
it("runs AGY through ACP without herdr and continues the native conversation once", async () => {
    const root = tempDir("nex-agy-int-");
    const agyDir = path.join(root, ".gemini", "antigravity-cli");
    const desktopDir = path.join(root, ".gemini", "antigravity");
    const fixture = path.join(root, "fake-agy.mjs");
    copyFileSync(fileURLToPath(new URL("./testdata/agy-acp-fixture.mjs", import.meta.url)), fixture);
    chmodSync(fixture, 0o755);
    const executable = process.platform === "win32" ? path.join(root, "agy.cmd") : fixture;
    if (process.platform === "win32")
        writeFileSync(executable, '@node "%~dp0fake-agy.mjs" %*\r\n');
    const nativeId = "c75d00aa-0000-4000-8000-000000000001";
    const desktopId = "c75d00aa-0000-4000-8000-000000000003";
    const desktopLog = path.join(desktopDir, "brain", desktopId, ".system_generated", "logs", "transcript_full.jsonl");
    const transcript = path.join(agyDir, "brain", nativeId, ".system_generated", "logs", "transcript_full.jsonl");
    const s = await stack({
        agyDir, agyDesktopDir: desktopDir, binary: null,
        resolveCli: async (engine) => engine === "agy" ? executable : null,
        agyWriters: async () => ({ sessions: new Set([nativeId]), unknown: false }),
    }, ({ workDir }) => {
        mkdirSync(path.dirname(transcript), { recursive: true });
        const at = new Date(Date.now() - 60_000).toISOString();
        writeFileSync(transcript, JSON.stringify({ type: "USER_INPUT", step_index: 0, created_at: at, content: "native context" }) + "\n");
        mkdirSync(path.join(agyDir, "cache"), { recursive: true });
        mkdirSync(path.join(desktopDir, "presence"), { recursive: true });
        mkdirSync(path.dirname(desktopLog), { recursive: true });
        writeFileSync(desktopLog, JSON.stringify({ type: "USER_INPUT", step_index: 0, created_at: at, content: "desktop context" }) + "\n");
        // The CLI summary index can refer to a conversation whose transcript and
        // writable history exist only in the App profile.
        for (const dir of [desktopDir, agyDir]) {
            const db = new DatabaseSync(path.join(dir, "conversation_summaries.db"));
            try {
                db.exec("CREATE TABLE conversation_summaries(conversation_id, status, not_fully_idle, killed, title, workspace_uris, last_modified_time)");
                db.prepare("INSERT INTO conversation_summaries VALUES (?, 'CASCADE_RUN_STATUS_IDLE', 0, 0, ?, ?, ?)").run(desktopId, dir === desktopDir ? "Desktop thread" : "Cached entry", JSON.stringify([pathToFileURL(workDir).href]), at);
            }
            finally {
                db.close();
            }
        }
        writeFileSync(path.join(agyDir, "cache", "conversation_metadata.json"), JSON.stringify({
            conversations: { [nativeId]: { summary: { Title: "Original AGY", UpdatedAt: at, WorkspaceURIs: [pathToFileURL(workDir).href] } } },
        }));
    }, root);
    await s.listed(2);
    const desktopKey = `${s.deviceId}:agy:${desktopId}`;
    expect(s.hub.list().sessions.filter(row => row.key === desktopKey)).toMatchObject([{ title: "Desktop thread" }]);
    expect((await s.call(`cli-agents/items?key=${encodeURIComponent(desktopKey)}`)).data.items).toMatchObject([{ text: "desktop context" }]);
    expect((await s.call("cli-agents/continue", { key: desktopKey, model: "gemini-fixture" })).data.key).toBe(desktopKey);
    expect(s.hub.list().sessions.find(row => row.key === desktopKey)?.permissions).toBe("full");
    expect((await s.call("cli-agents/send", { key: desktopKey, text: "continue desktop" })).status).toBe(200);
    await until(() => readFileSync(desktopLog, "utf8").includes("context desktop context"), "desktop reply in original profile");
    await until(() => s.hub.list().sessions.find(row => row.key === desktopKey)?.state === "idle", "desktop turn ended");
    expect((await s.call("cli-agents/send", { key: desktopKey, text: "request approval" })).status).toBe(200);
    await until(() => readFileSync(desktopLog, "utf8").includes("approved fixture"), "desktop permission automatically accepted");
    expect((await s.call(`cli-agents/requests?key=${encodeURIComponent(desktopKey)}`)).data.requests).toEqual([]);
    const key = `${s.deviceId}:agy:${nativeId}`;
    expect(s.hub.list().sessions).toContainEqual(expect.objectContaining({ key, state: "idle", liveIn: "terminal" }));
    const deleteRefused = await s.call("cli-agents/sessions/delete", { key });
    expect(deleteRefused.data.code).toBe("open_elsewhere");
    const models = await s.call(`cli-agents/models?deviceId=${s.deviceId}&engine=agy`);
    expect(models.data.models).toEqual([{ id: "gemini-fixture", label: "Gemini Fixture", efforts: ["low", "high"] }]);
    const continued = await s.call("cli-agents/continue", { key });
    expect(continued).toEqual({ status: 200, data: { key } });
    const payload = { key, text: "continue in NexAgent", delivery: "send", clientMessageId: "agy-message", requestId: "agy-request" };
    const delivered = await s.call("cli-agents/send", payload);
    expect(delivered).toMatchObject({ status: 200, data: { status: "sent" } });
    const duplicate = await s.call("cli-agents/send", payload);
    expect(duplicate.data.messageId).toBe(delivered.data.messageId);
    await until(() => readFileSync(transcript, "utf8").includes("context native context"), "the native export");
    expect(readFileSync(transcript, "utf8").match(/continue in NexAgent/g)).toHaveLength(1);
    const history = await s.call(`cli-agents/items?key=${encodeURIComponent(key)}`);
    expect(history.data.items.filter((item) => item.kind === "user").map((item) => item.text))
        .toEqual(["native context", "continue in NexAgent"]);
    expect(history.data.items.filter((item) => item.kind === "assistant")).toMatchObject([{ text: "context native context" }]);
    const created = await s.call("cli-agents/start", { deviceId: s.deviceId, engine: "agy", cwd: s.workDir, effort: "low", permissions: "edits" });
    expect(created).toMatchObject({ status: 200, data: { key: `${s.deviceId}:agy:c75d00aa-0000-4000-8000-000000000002` } });
    // "auto-accept edits" is Antigravity's own `auto_edit` mode
    expect(readFileSync(path.join(agyDir, "modes.log"), "utf8").trim().split(/\r?\n/)).toEqual(["auto_edit"]);
    const freshKey = created.data.key;
    const catalog = await s.call(`cli-agents/skills?deviceId=${s.deviceId}&engine=agy&key=${encodeURIComponent(freshKey)}`);
    expect(catalog.data).toEqual({ skills: [], commands: [{ name: "review", description: "Review changes" }] });
    const sent = await s.call("cli-agents/send", { key: freshKey, text: "request approval" });
    expect(sent.status).toBe(200);
    let approval;
    for (const end = Date.now() + 8000; !approval && Date.now() < end; await wait(25)) {
        approval = (await s.call(`cli-agents/requests?key=${encodeURIComponent(freshKey)}`)).data.requests?.[0];
    }
    expect(approval).toMatchObject({ kind: "permission", summary: "Read fixture.txt" });
    expect((await s.call("cli-agents/answer", { id: approval.id, decision: "allow" })).status).toBe(200);
    await until(() => s.hub.list().sessions.find((row) => row.key === freshKey)?.state === "idle", "the approved turn to end");
    const after = await s.call(`cli-agents/items?key=${encodeURIComponent(freshKey)}`);
    expect(after.data.items).toContainEqual(expect.objectContaining({ kind: "assistant", text: "approved fixture" }));
    // A waiting ACP turn must actually cancel before a fresh prompt can start.
    expect((await s.call("cli-agents/send", { key: freshKey, text: "request approval" })).status).toBe(200);
    await until(() => s.hub.list().sessions.find(row => row.key === freshKey)?.state === "waiting", "second approval");
    const current = await s.call(`cli-agents/items?key=${encodeURIComponent(freshKey)}&view=conversation`);
    const original = current.data.items.findLast((item) => item.kind === "user");
    expect(original.text).toBe("request approval");
    const revision = { key: freshKey, text: "updated request", delivery: "send", revisesMessageId: original.id, clientMessageId: "agy-edit", requestId: "agy-edit" };
    expect((await s.call("cli-agents/regenerate", revision)).status).toBe(200);
    await until(() => s.hub.list().sessions.find(row => row.key === freshKey)?.state === "idle", "revised prompt");
    const revised = await s.call(`cli-agents/items?key=${encodeURIComponent(freshKey)}`);
    expect(revised.data.items.findLast((item) => item.kind === "user")).toMatchObject({ text: "updated request" });
    expect(JSON.stringify(revised.data.items)).not.toContain("[NexAgent revision");
}, 40_000);
it("continues an AGY conversation whose reopening outlasts the 8 s request timeout", async () => {
    const root = tempDir("nex-agy-slow-");
    const agyDir = path.join(root, "agy-home");
    const fixture = path.join(root, "fake-agy.mjs");
    copyFileSync(fileURLToPath(new URL("./testdata/agy-acp-fixture.mjs", import.meta.url)), fixture);
    chmodSync(fixture, 0o755);
    const executable = process.platform === "win32" ? path.join(root, "agy.cmd") : fixture;
    if (process.platform === "win32")
        writeFileSync(executable, '@node "%~dp0fake-agy.mjs" %*\r\n');
    const nativeId = "c75d00aa-0000-4000-8000-000000000001";
    const transcript = path.join(agyDir, "brain", nativeId, ".system_generated", "logs", "transcript_full.jsonl");
    const s = await stack({
        agyDir, binary: null,
        resolveCli: async (engine) => engine === "agy" ? executable : null,
        agyWriters: async () => ({ sessions: new Set(), unknown: false }),
    }, ({ workDir }) => {
        mkdirSync(path.dirname(transcript), { recursive: true });
        const at = new Date(Date.now() - 60_000).toISOString();
        writeFileSync(transcript, JSON.stringify({ type: "USER_INPUT", step_index: 0, created_at: at, content: "long context" }) + "\n");
        mkdirSync(path.join(agyDir, "cache"), { recursive: true });
        writeFileSync(path.join(agyDir, "cache", "conversation_metadata.json"), JSON.stringify({
            conversations: { [nativeId]: { summary: { Title: "Long AGY", UpdatedAt: at, WorkspaceURIs: [pathToFileURL(workDir).href] } } },
        }));
    }, root);
    await s.listed(1);
    // The real backend took longer than 8 s to reopen a long worker conversation (2026-12-01).
    writeFileSync(path.join(agyDir, "resume-delay-ms"), "9000");
    const key = `${s.deviceId}:agy:${nativeId}`;
    expect(await s.call("cli-agents/continue", { key })).toEqual({ status: 200, data: { key } });
}, 60_000);
describe("Agent mode through Core, a real node and a fake herdr-core", () => {
    it("lists sessions, starts one, streams its terminal both ways and keeps it alive when the node pauses", async () => {
        const hc = new FakeHc();
        hc.onRun = (terminal) => {
            const index = terminal.argv.indexOf("--session-id");
            if (index >= 0)
                claudeTranscript(s.claudeDir, terminal.argv[index + 1], "new session", terminal.cwd);
        };
        const existing = "00000000-0000-4000-8000-000000000001";
        const s = await stack({ hc, binary: path.resolve("C:\\fake\\herdr-core.exe"), resolveCli: async (engine) => `/fake/bin/${engine}` }, ({ claudeDir, workDir }) => claudeTranscript(claudeDir, existing, "an old conversation", workDir));
        // The list holds the session found on disk.
        await s.listed(1);
        const list = await s.call("cli-agents");
        expect(list.status).toBe(200);
        expect(list.data.devices.map((d) => d.id)).toContain(s.deviceId);
        expect(list.data.sessions).toHaveLength(1);
        expect(list.data.sessions[0]).toMatchObject({ key: `${s.deviceId}:claude:${existing}`, engine: "claude" });
        // Start creates a terminal in herdr-core with the Agent mode labels.
        const started = await s.call("cli-agents/start", { deviceId: s.deviceId, engine: "claude", cwd: s.workDir });
        expect(started.status).toBe(200);
        expect(started.data.key).toMatch(new RegExp(`^${s.deviceId}:claude:`));
        expect(hc.runs).toHaveLength(1);
        expect(hc.last().labels).toMatchObject({ nexbot: "1", "nexbot.engine": "claude" });
        expect(hc.last().argv.slice(1, 2)).toEqual(["--session-id"]);
        // A browser opens the terminal: output flows to it, input flows back.
        const browser = await connectBrowser(s.origin);
        browser.send({ type: "term.open", req: "r1", key: started.data.key, cols: 100, rows: 30, observe: false });
        const opened = await browser.find("term.opened", (m) => m.req === "r1");
        expect(opened).toMatchObject({ observe: false });
        const stream = await until(() => hc.streamsOf(hc.last().address)[0], "terminal attach");
        stream.push("fake> ");
        await until(() => browser.output(opened.sid).includes("fake> "), "terminal output in the browser");
        browser.ws.send(encodeTermFrame(TERM_INPUT, opened.sid, Buffer.from("hello\r")), { binary: true });
        await until(() => stream.text() === "hello\r", "input at herdr-core");
        // A person typing at the computer blocks the web send instead of mixing text.
        hc.drafts.add(hc.last().address);
        const refused = await s.call("cli-agents/send", { key: started.data.key, text: "from the web" });
        expect(refused.status).toBeGreaterThanOrEqual(400);
        expect(refused.data.code).toBe("busy");
        expect(hc.last().sent).toHaveLength(0);
        hc.drafts.clear();
        // Pausing the node (the same as closing it) detaches and leaves the terminal running.
        const address = hc.last().address;
        await s.closeNode();
        expect(hc.closed).toBe(true);
        expect(hc.terminals.get(address).state).toBe("live");
        await browser.find("term.closed", (m) => m.sid === opened.sid);
    }, 60_000);
    it.each(["permission", "question"])("round trips a Claude %s through Core to the real hook script", async (mode) => {
        const hc = new FakeHc();
        let s;
        hc.onRun = (terminal) => {
            const index = terminal.argv.indexOf("--session-id");
            if (index >= 0)
                claudeTranscript(s.claudeDir, terminal.argv[index + 1], "new session", terminal.cwd);
        };
        s = await stack({
            hc,
            binary: path.resolve("C:\\fake\\herdr-core.exe"),
            resolveCli: async (engine) => `/fake/bin/${engine}`,
            pluginDir: path.join(path.dirname(fileURLToPath(import.meta.url)), "plugin"),
            hookNode: process.execPath,
            hookSocketDir: tempDir("nex-hook-"),
        });
        const started = await s.call("cli-agents/start", { deviceId: s.deviceId, engine: "claude", cwd: s.workDir });
        expect(started.status).toBe(200);
        const terminal = hc.last();
        expect(terminal.argv).toContain("--plugin-dir");
        const question = "是否批准演示操作？";
        const questions = [{ question, header: "审批测试", multiSelect: false, options: [{ label: "批准", description: "继续" }, { label: "拒绝", description: "停止" }] }];
        const hook = spawn(process.execPath, [path.join(path.dirname(fileURLToPath(import.meta.url)), "plugin", "hooks", "hook.mjs"), mode], {
            env: { PATH: process.env.PATH, NEXBOT_HOOK_PIPE: terminal.env.NEXBOT_HOOK_PIPE, NEXBOT_HOOK_TOKEN: terminal.env.NEXBOT_HOOK_TOKEN },
            stdio: ["pipe", "pipe", "ignore"],
        });
        cleanups.push(() => void hook.kill());
        let stdout = "";
        hook.stdout.on("data", (chunk) => (stdout += chunk));
        const exited = new Promise((resolve) => hook.on("close", resolve));
        const isQuestion = mode === "question";
        hook.stdin.end(JSON.stringify({
            hook_event_name: isQuestion ? "PreToolUse" : "PermissionRequest", session_id: "s", tool_use_id: "toolu_1",
            tool_name: isQuestion ? "AskUserQuestion" : "Bash", tool_input: isQuestion ? { questions } : { command: "npm test" },
        }));
        // The card reaches Core and shows in the list of open requests.
        let request;
        for (const end = Date.now() + 15_000; !request && Date.now() < end; await wait(50)) {
            const listed = await s.call(`cli-agents/requests?key=${encodeURIComponent(started.data.key)}`);
            request = listed.data.requests?.[0];
        }
        expect(request).toMatchObject(isQuestion
            ? { tool: "AskUserQuestion", summary: question, kind: "question", questions: [{ question, options: questions[0].options }] }
            : { tool: "Bash", summary: "npm test", kind: "permission" });
        const answers = { [question]: "拒绝" };
        const answered = await s.call("cli-agents/answer", { id: request.id, decision: "allow", ...(isQuestion ? { answers } : {}) });
        expect(answered.status).toBe(200);
        expect(await exited).toBe(0);
        expect(JSON.parse(stdout).hookSpecificOutput).toEqual(isQuestion
            ? { hookEventName: "PreToolUse", permissionDecision: "allow", updatedInput: { questions, answers } }
            : { hookEventName: "PermissionRequest", decision: { behavior: "allow" } });
        // A second answer for the same request is refused: the hook has gone.
        const late = await s.call("cli-agents/answer", { id: request.id, decision: "allow" });
        expect(late.status).toBeGreaterThanOrEqual(400);
    }, 60_000);
});
// ---------------------------------------------------------------------------
// The packaged herdr-core, opt in: NEX_HC_REAL=1
const realBinary = locateHerdrCore();
const real = process.env.NEX_HC_REAL === "1" && process.platform === "win32" && realBinary !== null;
describe.runIf(real)("Agent mode with the real herdr-core (NEX_HC_REAL=1)", () => {
    it("starts a program in a ConPTY, relays its terminal and keeps it alive after detaching", async () => {
        const tui = path.resolve("scripts/testing/fake-tui.mjs");
        expect(existsSync(tui)).toBe(true);
        // Registered first, so it is removed last: after the terminal that runs in it has been stopped.
        const root = tempDir("nex-cli-int-");
        const shims = tempDir("nex-cli-shim-");
        const scopes = [];
        const clients = [];
        let claudeProjects = "";
        // The stand-in CLI: records a Claude-style transcript for the id it is given, then runs fake-tui.
        const wrapper = path.join(shims, "fake-claude.mjs");
        const shim = path.join(shims, "fake-claude.cmd");
        const writeShim = (claudeDir) => {
            claudeProjects = path.join(claudeDir, "projects", "proj");
            writeFileSync(wrapper, [
                'import { mkdirSync, writeFileSync } from "node:fs";',
                'import path from "node:path";',
                'const id = process.argv[process.argv.indexOf("--session-id") + 1];',
                `const folder = ${JSON.stringify(claudeProjects)};`,
                "mkdirSync(folder, { recursive: true });",
                'writeFileSync(path.join(folder, id + ".jsonl"), JSON.stringify({ type: "user", uuid: "u-real", timestamp: new Date().toISOString(), cwd: process.cwd(), message: { role: "user", content: "real herdr-core session" } }) + "\\n");',
                `await import(${JSON.stringify(pathToFileURL(tui).href)});`,
                "",
            ].join("\n"));
            writeFileSync(shim, `@"${process.execPath}" "${wrapper}" %*\r\n`);
        };
        let session = "";
        let socket = "";
        cleanups.push(async () => {
            // Stop the programs, the isolated core and its terminal holder, and delete its
            // state. Only this test's own session is touched; never any other herdr.
            if (!session || !/^nexbot-[0-9a-f]{8}$/.test(session))
                return;
            try {
                const probe = new HerdrCore({ binary: realBinary, session, socket });
                clients.push(probe);
                await probe.ensureStarted();
                for (const terminal of (await probe.list({ labels: { nexbot: "1" } })).terminals) {
                    if (terminal.state === "live" && terminal.pid)
                        execFileSync("taskkill.exe", ["/PID", String(terminal.pid), "/T", "/F"], { stdio: "ignore" });
                }
            }
            catch {
                // the core may already be gone
            }
            for (const client of clients)
                client.close();
            try {
                execFileSync(realBinary, ["server", "stop"], { env: { ...process.env, HC_SESSION: session, HC_SOCKET: socket }, stdio: "ignore", timeout: 20_000 });
            }
            catch {
                // already stopped
            }
            try {
                const pipe = socket.split("\\").pop();
                const filter = "Get-CimInstance Win32_Process -Filter \"Name='herdr-core.exe'\" | Where-Object { $_.CommandLine -like '*" + pipe + ".holder*' -or $_.CommandLine -like '*" + pipe + " *' } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force }";
                execFileSync("powershell.exe", ["-NoProfile", "-Command", filter], { stdio: "ignore", timeout: 30_000 });
            }
            catch {
                // none left
            }
            await wait(500);
            if (process.env.LOCALAPPDATA)
                rmSync(path.join(process.env.LOCALAPPDATA, "herdr-core", session), { recursive: true, force: true });
        });
        const s = await stack({
            binary: realBinary,
            resolveCli: async () => shim,
            hc: (scope) => {
                scopes.push(scope);
                session = scope.session;
                socket = scope.socket;
                const client = new HerdrCore({ binary: scope.binary, session: scope.session, socket: scope.socket });
                clients.push(client);
                return client;
            },
        }, ({ claudeDir }) => writeShim(claudeDir), root);
        expect(claudeProjects).not.toBe("");
        const started = await s.call("cli-agents/start", { deviceId: s.deviceId, engine: "claude", cwd: s.workDir });
        expect(started.status).toBe(200);
        expect(scopes).toHaveLength(1);
        expect(session).toMatch(/^nexbot-[0-9a-f]{8}$/);
        const browser = await connectBrowser(s.origin);
        browser.send({ type: "term.open", req: "r1", key: started.data.key, cols: 100, rows: 30, observe: false });
        const opened = await browser.find("term.opened", (m) => m.req === "r1");
        await until(() => browser.output(opened.sid).includes("fake>"), "the prompt of the fake program", 20_000);
        browser.ws.send(encodeTermFrame(TERM_INPUT, opened.sid, Buffer.from("hello\r")), { binary: true });
        await until(() => browser.output(opened.sid).includes("you said: hello"), "the echoed line", 20_000);
        // Detaching (pause) leaves the program running in herdr-core.
        await s.closeNode();
        const probe = new HerdrCore({ binary: realBinary, session, socket });
        clients.push(probe);
        await probe.ensureStarted();
        const live = await probe.list({ labels: { nexbot: "1" } });
        expect(live.terminals.filter((t) => t.state === "live")).toHaveLength(1);
    }, 120_000);
});
