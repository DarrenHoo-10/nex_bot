// Review fixes for `nex secret` (design §8): Core-side launch authorization for `material`,
// the post-reconnect sync barrier, `--wait` delivery through acknowledgement or the
// durable wakeup, padded `--form` paths, and signals sent to the `nex secret run` wrapper.
import { spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { cliKey, cliRef } from "../../shared/cli-agents.ts";
import { parseNexSecretArgs } from "../../shared/cli-secret-args.mjs";
import { parsePureNexCommand } from "../../shared/cli-team.ts";
import { HookServer, TurnTracker } from "./cli-agents-node/hooks.ts";
import { ensureTeamBin, isSafeAutoApproveNexCommand } from "./cli-agents-node/team-cli.ts";
import { createPersonalApp } from "./index.ts";
const cleanups = [];
afterEach(async () => {
    for (const fn of cleanups.splice(0).reverse()) {
        try {
            await fn();
        }
        catch {
            /* ignore */
        }
    }
});
function makeTempDir(prefix) {
    const dir = mkdtempSync(path.join(os.tmpdir(), prefix));
    cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
    return dir;
}
async function until(check, timeoutMs = 10_000, label = "condition") {
    const end = Date.now() + timeoutMs;
    while (!check()) {
        if (Date.now() > end)
            throw new Error(`Timed out waiting for ${label}`);
        await new Promise((r) => setTimeout(r, 20));
    }
}
const CAP = { version: 1, engines: ["claude"], terminal: { name: "herdr-core", version: "0.1.21", ready: true }, features: ["models"] };
/** One Core with a fake device link: `start`/`continue` ops are answered like a real executor, secret answers and `send` ops are recorded. */
async function fixture(cliAgents = {}) {
    const dir = makeTempDir("nex-cli-review-");
    const token = `tok-${randomUUID()}`;
    const app = await createPersonalApp({ dir, key: randomBytes(32), token, identity: false, memoryRuntime: false, hostDevice: false, cliAgents });
    cleanups.push(() => app.close());
    const { deviceId } = app.gateway.pair("Review PC");
    const results = new Map();
    const sends = [];
    let nextNative = "";
    app.gateway.sendCli = (target, msg) => {
        if (target !== deviceId)
            return;
        if (msg.type === "cli.secret.result")
            results.set(msg.callId, msg);
        else if (msg.type === "cli.op" && (msg.op === "start" || msg.op === "continue")) {
            const ref = msg.op === "start" ? cliRef("claude", nextNative) : msg.args.ref;
            queueMicrotask(() => app.cliHub.fromDevice(deviceId, { type: "cli.reply", opId: msg.opId, ok: true, result: { ref, terminal: `term-${ref}` } }));
        }
        else if (msg.type === "cli.op" && msg.op === "send")
            sends.push(msg.args.text);
    };
    /** A session row as the device reports it; `managed` ones claim to run in a NexBot terminal. */
    const wire = (nativeId, managed = true) => ({
        engine: "claude", nativeId, configDir: dir, cwd: dir, title: nativeId, lastActivityAt: Date.now(),
        ...(managed ? { state: "idle", liveIn: "nexbot", sendVia: "terminal" } : { state: "stopped" }),
    });
    let seq = 0;
    const report = (upserts, full = true) => app.cliHub.fromDevice(deviceId, { type: "cli.sessions", full, seq: ++seq, removes: [], upserts });
    /** Core launches `nativeId` the way the page or the team scheduler does. */
    const launch = async (nativeId) => {
        nextNative = nativeId;
        return (await app.cliHub.start("owner", deviceId, "claude", dir)).key;
    };
    const call = (nativeId, command, args) => {
        const callId = `c_${randomUUID()}`;
        app.cliHub.fromDevice(deviceId, { type: "cli.secret.call", callId, ref: cliRef("claude", nativeId), command, args });
        return callId;
    };
    const answer = async (callId, timeoutMs = 5_000) => {
        await until(() => results.has(callId), timeoutMs, `secret result ${callId}`);
        return results.get(callId);
    };
    const canary = `NEXBOT-REVIEW-${randomUUID()}`;
    const item = app.vault.putDirect({
        actor: "user:test",
        scene: "Review Key",
        form: { fields: [{ key: "api_key", label: "API Key", type: "password", required: true }] },
        values: { api_key: canary },
    });
    return { app, dir, token, deviceId, results, sends, wire, report, launch, call, answer, canary, item };
}
describe("nex secret review fixes", () => {
    it("P0-3: serves material only to sessions Core started or continued, never to sessions the device merely reports", async () => {
        const f = await fixture();
        f.app.cliHub.deviceOnline(f.deviceId, CAP);
        await f.launch("launched");
        f.report([f.wire("launched"), f.wire("discovered"), f.wire("resumed", false)]);
        // Discovered only: the device says "nexbot", but Core holds no start/continue for it.
        const discovered = await f.answer(f.call("discovered", "material", { itemId: f.item.id }));
        expect(discovered.ok).toBe(false);
        expect(JSON.stringify(discovered)).not.toContain(f.canary);
        const launched = await f.answer(f.call("launched", "material", { itemId: f.item.id }));
        expect(launched.ok).toBe(true);
        expect(launched.data?.values?.api_key).toBe(f.canary);
        // A session Core takes over with `continue` qualifies once it runs in a NexBot terminal.
        expect((await f.answer(f.call("resumed", "material", { itemId: f.item.id }))).ok).toBe(false);
        await f.app.cliHub.continueSession("owner", cliKey(f.deviceId, cliRef("claude", "resumed")));
        f.report([f.wire("resumed")], false);
        const resumed = await f.answer(f.call("resumed", "material", { itemId: f.item.id }));
        expect(resumed.ok).toBe(true);
        // Reporting the discovered session again, even after a reconnect, still grants nothing.
        f.app.cliHub.deviceOffline(f.deviceId);
        f.app.cliHub.deviceOnline(f.deviceId, CAP);
        f.report([f.wire("launched"), f.wire("discovered")]);
        const again = await f.answer(f.call("discovered", "material", { itemId: f.item.id }));
        expect(again.ok).toBe(false);
        expect(JSON.stringify(again)).not.toContain(f.canary);
    });
    it("P1-4: a launched session's first call after a reconnect waits for the session list instead of failing", async () => {
        const f = await fixture({ secretSyncMs: 400 });
        f.app.cliHub.deviceOnline(f.deviceId, CAP);
        await f.launch("long");
        f.report([f.wire("long")]);
        expect((await f.answer(f.call("long", "material", { itemId: f.item.id }))).ok).toBe(true);
        f.app.cliHub.deviceOffline(f.deviceId);
        f.app.cliHub.deviceOnline(f.deviceId, CAP);
        const early = f.call("long", "material", { itemId: f.item.id });
        await new Promise((r) => setTimeout(r, 50));
        expect(f.results.has(early)).toBe(false);
        f.report([f.wire("long")]);
        const served = await f.answer(early);
        expect(served.ok).toBe(true);
        expect(served.data?.values?.api_key).toBe(f.canary);
        // No list at all: the held call ends as retryable "not ready" (nothing ran), and the retry succeeds.
        f.app.cliHub.deviceOffline(f.deviceId);
        f.app.cliHub.deviceOnline(f.deviceId, CAP);
        const stalled = await f.answer(f.call("long", "material", { itemId: f.item.id }), 3_000);
        expect(stalled.ok).toBe(false);
        expect(stalled.data).toEqual({ retryable: true });
        expect(JSON.stringify(stalled)).not.toContain(f.canary);
        f.report([f.wire("long")]);
        expect((await f.answer(f.call("long", "material", { itemId: f.item.id }))).ok).toBe(true);
    });
    it("P1-3: a --wait answer counts as delivered only after the CLI acknowledges it; a lost answer still reaches the session after reconnect", async () => {
        const f = await fixture();
        f.app.cliHub.deviceOnline(f.deviceId, CAP);
        const sessionKey = await f.launch("waiter");
        f.report([f.wire("waiter")]);
        const form = { fields: [{ key: "k", label: "K", type: "password", required: true }] };
        const headers = { Authorization: `Bearer ${f.token}`, "Content-Type": "application/json" };
        const cardFor = (scene) => f.app.cliHub.requests(sessionKey).find((r) => r.kind === "secret-fill" && r.secret?.scene === scene);
        const wakeup = (requestId) => f.app.store.get("SELECT status FROM vault_wakeups WHERE request_id=?", requestId)?.status;
        // Connected: the answer arrives, the wakeup stays queued until `ack`, and nothing is typed into the session afterwards.
        const firstCall = f.call("waiter", "request", { scene: "Acked", form, wait: true });
        await until(() => Boolean(cardFor("Acked")), 5_000, "first card");
        const first = cardFor("Acked").secret.requestId;
        expect((await fetch(`${f.app.origin}/api/secret-requests/${first}/submit`, { method: "POST", headers, body: JSON.stringify({ values: { k: "v1" } }) })).status).toBe(200);
        const firstAnswer = await f.answer(firstCall);
        expect(firstAnswer).toMatchObject({ ok: true, data: { status: "provided", requestId: first } });
        await new Promise((r) => setTimeout(r, 100));
        expect(wakeup(first)).toBe("pending");
        expect((await f.answer(f.call("waiter", "ack", { requestId: first }))).ok).toBe(true);
        expect(wakeup(first)).toBe("delivered");
        await new Promise((r) => setTimeout(r, 200));
        expect(f.sends.some((text) => text.includes("Acked"))).toBe(false);
        // The link drops while waiting, the user completes the card, the device comes back: the result still arrives.
        const lostCall = f.call("waiter", "request", { scene: "Lost", form, wait: true });
        await until(() => Boolean(cardFor("Lost")), 5_000, "second card");
        const second = cardFor("Lost").secret.requestId;
        f.app.cliHub.deviceOffline(f.deviceId);
        expect((await fetch(`${f.app.origin}/api/secret-requests/${second}/submit`, { method: "POST", headers, body: JSON.stringify({ values: { k: "v2" } }) })).status).toBe(200);
        // Accepted into the session's durable queue (the outbox), not dropped with the dead link.
        await until(() => wakeup(second) === "delivered", 5_000, "wakeup queued");
        expect(f.results.has(lostCall)).toBe(false);
        expect(f.app.store.get("SELECT status FROM cli_agent_outbox WHERE client_message_id=?", `secret-submit:${second}`)).toBeDefined();
        f.app.cliHub.deviceOnline(f.deviceId, CAP);
        f.report([f.wire("waiter")]);
        await until(() => f.sends.some((text) => text.includes("Lost")), 5_000, "wakeup typed after reconnect");
        expect(f.results.has(lostCall)).toBe(false);
    });
    it("P0-4: a whitespace-padded --form/--fields path is refused by both auto-approval and nex.mjs", async () => {
        const parent = makeTempDir("nex-cli-review-p04-");
        const ws = path.join(parent, "workspace");
        mkdirSync(path.join(ws, ".nex-team"), { recursive: true });
        writeFileSync(path.join(ws, ".nex-team", "form.json"), "[]");
        writeFileSync(path.join(parent, "outside.json"), "[]");
        if (process.platform !== "win32") {
            // ` ../outside.json` resolves to a folder named " .." inside the workspace, while a trimming reader opens ../outside.json.
            mkdirSync(path.join(ws, " .."), { recursive: true });
            writeFileSync(path.join(ws, " ..", "outside.json"), "[]");
        }
        for (const padded of [" ../outside.json", "../outside.json ", "\t.nex-team/form.json"]) {
            expect(parseNexSecretArgs(["request", "--scene", "API", "--form", padded]).ok).toBe(false);
            expect(parseNexSecretArgs(["request", "--scene", "API", `--fields=${padded}`]).ok).toBe(false);
            expect(isSafeAutoApproveNexCommand(`nex secret request --scene API --form "${padded}"`, ws)).toBe(false);
            expect(isSafeAutoApproveNexCommand(`nex secret put --scene API --fields "${padded}"`, ws)).toBe(false);
        }
        // Inline JSON is not a path: surrounding whitespace stays harmless.
        expect(parsePureNexCommand('nex secret request --scene API --form " [] "')).toMatchObject({ fileArgs: [] });
        expect(isSafeAutoApproveNexCommand("nex secret request --scene API --form .nex-team/form.json", ws)).toBe(true);
        // The executor refuses the same value before reading any file or contacting NexBot.
        const { binDir } = ensureTeamBin(makeTempDir("nex-cli-review-bin-"), process.execPath);
        const run = await new Promise((resolve, reject) => {
            const child = spawn(process.execPath, [path.join(binDir, "nex.mjs"), "secret", "request", "--scene", "API", "--form", " ../outside.json"], {
                cwd: ws,
                env: { ...process.env, NEX_PIPE: undefined, NEX_HTTP: undefined, NEX_SESSION: undefined },
                stdio: ["ignore", "ignore", "pipe"],
            });
            let stderr = "";
            child.stderr.setEncoding("utf8");
            child.stderr.on("data", (d) => { stderr += d; });
            child.on("error", reject);
            child.on("close", (code) => resolve({ code, stderr }));
        });
        expect(run.code).toBe(1);
        expect(run.stderr).toContain("不能以空白开头或结尾");
    });
    it.skipIf(process.platform === "win32")("P1-11: SIGTERM sent to the nex secret run wrapper reaches the child and flushes masked output", async () => {
        const f = await fixture();
        f.app.cliHub.deviceOnline(f.deviceId, CAP);
        await f.launch("sig");
        f.report([f.wire("sig")]);
        const ref = cliRef("claude", "sig");
        const pendingReplies = new Map();
        const recorded = f.app.gateway.sendCli;
        f.app.gateway.sendCli = (target, msg) => {
            if (msg.type === "cli.secret.result" && pendingReplies.has(msg.callId)) {
                const resolve = pendingReplies.get(msg.callId);
                pendingReplies.delete(msg.callId);
                resolve({ ok: msg.ok, ...(msg.text !== undefined ? { text: msg.text } : {}), ...(msg.data !== undefined ? { data: msg.data } : {}), ...(msg.error !== undefined ? { error: msg.error } : {}) });
                return;
            }
            recorded(target, msg);
        };
        const hookDir = makeTempDir("nex-cli-review-hooks-");
        const hookServer = new HookServer({
            dir: hookDir,
            emit: (m) => { f.app.cliHub.fromDevice(f.deviceId, m); return true; },
            turns: new TurnTracker(() => true),
            active: () => true,
            isLive: (r) => r === ref,
            enableHttpFallback: true,
            secretCall: (callerRef, command, args) => new Promise((resolve) => {
                const callId = `c_${randomUUID()}`;
                pendingReplies.set(callId, resolve);
                f.app.cliHub.fromDevice(f.deviceId, { type: "cli.secret.call", callId, ref: callerRef, command, args });
            }),
        });
        await hookServer.start();
        cleanups.push(() => hookServer.close());
        const { binDir } = ensureTeamBin(hookDir, process.execPath);
        const env = { ...process.env, NEX_PIPE: hookServer.pipe, NEX_HTTP: hookServer.httpUrl ?? undefined, NEX_SESSION: hookServer.sessionTokenFor(ref) };
        /** Starts `nex secret run`, waits until the child printed its pid, then signals the WRAPPER (not the child). */
        const runAndSignal = async (childScript) => {
            const wrapper = spawn(process.execPath, [path.join(binDir, "nex.mjs"), "secret", "run", f.item.id, "--env", "K=api_key", "--", process.execPath, "-e", childScript], { env, stdio: ["ignore", "pipe", "pipe"] });
            let stdout = "";
            wrapper.stdout.setEncoding("utf8");
            wrapper.stdout.on("data", (d) => { stdout += d; });
            const closed = new Promise((resolve) => wrapper.on("close", (code, signal) => resolve({ code, signal })));
            await until(() => /PID=\d+\n/.test(stdout), 10_000, "child started");
            const childPid = Number(/PID=(\d+)\n/.exec(stdout)[1]);
            wrapper.kill("SIGTERM");
            const outcome = await closed;
            return { ...outcome, stdout, childPid };
        };
        const childAlive = (pid) => {
            try {
                process.kill(pid, 0);
                return true;
            }
            catch {
                return false;
            }
        };
        const masked = "[密钥:Review Key·API Key]";
        // Every line ends in a secret with no newline after it, so the masker still holds it back when the signal comes.
        const prelude = 'process.stdout.write("PID=" + process.pid + "\\n" + "x".repeat(256) + "\\nPARTIAL=" + process.env.K);';
        // Default SIGTERM: the child dies of the forwarded signal and the wrapper re-raises it after flushing.
        const killed = await runAndSignal(`${prelude} setInterval(() => {}, 1000);`);
        expect(killed.signal).toBe("SIGTERM");
        expect(killed.stdout).toContain(`PARTIAL=${masked}`);
        expect(killed.stdout).not.toContain(f.canary);
        await until(() => !childAlive(killed.childPid), 5_000, "child gone");
        // A child that handles SIGTERM gets to write its last words; they are flushed and masked too.
        const handled = await runAndSignal(`${prelude} process.on("SIGTERM", () => process.stdout.write("\\nBYE=" + process.env.K, () => process.exit(3))); setInterval(() => {}, 1000);`);
        expect(handled.code).toBe(3);
        expect(handled.stdout).toContain(`PARTIAL=${masked}`);
        expect(handled.stdout).toContain(`BYE=${masked}`);
        expect(handled.stdout).not.toContain(f.canary);
        await until(() => !childAlive(handled.childPid), 5_000, "child gone");
    }, 30_000);
});
