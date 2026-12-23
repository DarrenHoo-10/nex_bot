import { EventEmitter } from "node:events";
import { randomBytes } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { PassThrough } from "node:stream";
import { afterEach, describe, expect, it } from "vitest";
import { WebSocket, WebSocketServer } from "ws";
import { TERM_INPUT, encodeTermFrame } from "../../shared/cli-agent-frames.ts";
import { cliKey, parseCliAgentsCapability, } from "../../shared/cli-agents.ts";
import { CoreStore, canonical, hash, id, now } from "./store.ts";
import { DeviceGateway } from "./devices.ts";
import { CliAgentHub } from "./cli-agents/hub.ts";
import { CliAgentWorkbench } from "./cli-agents/workbench.ts";
import { createClientNode } from "./client-node.ts";
import { CliAgentBridge } from "./cli-agents-node/bridge.ts";
import { CollectorSidecarManager } from "./cli-agents-node/collector-sidecar.ts";
import { FakeHc } from "./cli-agents-node/fake-hc.ts";
function isPathInside(parent, child) {
    const rel = path.relative(path.resolve(parent), path.resolve(child));
    return rel !== "" && !rel.startsWith("..") && !path.isAbsolute(rel);
}
const VALID_CLI_CAP = {
    version: 1,
    engines: ["claude", "codex", "agy"],
    terminal: { name: "herdr-core", version: "0.9.0", ready: true },
    features: ["sessionManage", "compact"],
};
async function until(check, label = "condition", timeoutMs = 8000) {
    const end = Date.now() + timeoutMs;
    while (!check()) {
        if (Date.now() > end)
            throw new Error(`timed out waiting for: ${label}`);
        await new Promise((r) => setTimeout(r, 15));
    }
}
function ensureTaskFixture(store, deviceId, baseTs) {
    if (!store.defaultConnection()) {
        store.saveConnection({
            name: "Test Provider",
            provider: "openai",
            endpoint: "http://127.0.0.1:19999/v1",
            apiKey: "sk-test-sync-protocol",
            defaultModel: "gpt-4o",
            enabled: true,
        });
    }
    const botId = store.createBot("Sync Test Bot");
    const convId = id();
    const runtimeSessionId = id();
    const taskId = id();
    const runId = id();
    const grantId = id();
    store.transaction(() => {
        store.insert("conversations", {
            id: convId,
            ...store.scope(),
            bot_id: botId,
            title: "sync-test",
            status: "open",
            created_at: baseTs,
        });
        store.insert("runtime_sessions", {
            id: runtimeSessionId,
            ...store.scope(),
            conversation_id: convId,
            bot_id: botId,
            storage_key: `rt-${runtimeSessionId}`,
            sdk_version: "1",
            format_version: "1",
            status: "active",
            created_at: baseTs,
        });
        store.insert("tasks", {
            id: taskId,
            ...store.scope(),
            conversation_id: convId,
            bot_id: botId,
            initiated_by_session_id: store.session,
            authorized_session_id: store.session,
            objective: "sync protocol test",
            status: "needs_reconciliation",
            max_model_calls: 10,
            max_tool_calls: 200,
            token_budget: 100_000,
            deadline_at: baseTs + 3_600_000,
            created_at: baseTs,
        });
        store.insert("task_runs", {
            id: runId,
            task_id: taskId,
            ...store.scope(),
            conversation_id: convId,
            bot_id: botId,
            runtime_session_id: runtimeSessionId,
            run_no: 1,
            worker_instance_id: "worker-sync-test",
            model_connection_id: "default",
            model_connection_version: 1,
            model_id: "gpt-4o",
            status: "active",
            started_at: baseTs,
        });
        store.run("INSERT OR IGNORE INTO device_local_grants(device_id,local_grant_id,workspace_id,owner_user_id,policy_version,scope_json,status,reported_at) VALUES(?,'shared',?,?,?,?,'active',?)", deviceId, store.workspace, store.owner, 1, JSON.stringify({ info: true, read: true, exec: true, computer: true }), baseTs);
        store.insert("device_grants", {
            id: grantId,
            ...store.scope(),
            bot_id: botId,
            device_id: deviceId,
            local_grant_id: "shared",
            local_policy_version: 1,
            scope_json: JSON.stringify({ info: true, read: true, exec: true, computer: true }),
            status: "active",
            created_at: baseTs,
            expires_at: baseTs + 3_600_000,
        });
    });
    return { botId, convId, taskId, runId, runtimeSessionId, grantId };
}
function makeToolCallRow(store, fixture, deviceId, capability, args, status, createdAt, callId = `call-${id().slice(0, 12)}`) {
    const argsJson = JSON.stringify(args);
    const canonicalEnvelope = canonical({ callId, capability, targetId: deviceId, arguments: args });
    const argumentHash = hash(canonicalEnvelope);
    store.insert("tool_calls", {
        id: callId,
        task_id: fixture.taskId,
        run_id: fixture.runId,
        ...store.scope(),
        conversation_id: fixture.convId,
        bot_id: fixture.botId,
        runtime_session_id: fixture.runtimeSessionId,
        assistant_entry_id: `entry-${callId}`,
        provider_tool_call_id: `ptc-${callId}`,
        tool_name: capability,
        tool_version: "1",
        target_kind: "device",
        target_id: deviceId,
        arguments_json: argsJson,
        canonical_envelope: canonicalEnvelope,
        argument_hash: argumentHash,
        status,
        authorization_snapshot_json: JSON.stringify({ localPolicyVersion: 1 }),
        created_at: createdAt,
    });
    const row = store.get("SELECT * FROM tool_calls WHERE id=?", callId);
    return { callId, row, canonicalEnvelope, argumentHash };
}
function seedUnknownDeviceCalls(store, deviceId, count, options = {}) {
    const baseTs = options.baseTs ?? now() - (count + 50) * 10;
    const fixture = options.fixture ?? ensureTaskFixture(store, deviceId, baseTs - 100);
    const prefix = options.prefix ?? "call";
    const ids = [];
    store.transaction(() => {
        for (let i = 0; i < count; i++) {
            const callId = `${prefix}-${String(i).padStart(4, "0")}-${id().slice(0, 6)}`;
            // Share identical created_at across the 100-item page boundary to verify (created_at, id) tie-breaking (S1.16).
            const createdAt = i >= 98 && i <= 100 ? baseTs + 98 : baseTs + i;
            makeToolCallRow(store, fixture, deviceId, "device.exec", { command: `echo ${i}` }, "unknown", createdAt, callId);
            store.insert("device_calls", {
                id: callId,
                ...store.scope(),
                bot_id: fixture.botId,
                device_id: deviceId,
                grant_id: fixture.grantId,
                local_grant_id: "shared",
                grant_version: 1,
                local_policy_version: 1,
                status: "unknown",
                delivery_count: 1,
                lease_seq: 1,
                lease_issued_at: createdAt,
                lease_expires_at: createdAt + 30_000,
                deadline_at: createdAt + 120_000,
                created_at: createdAt,
            });
            ids.push(callId);
        }
    });
    return { fixture, ids };
}
class MiniPowerHelperChild extends EventEmitter {
    stdin = new PassThrough();
    stdout = new PassThrough();
    commands = [];
    exitCode = null;
    signalCode = null;
    constructor() {
        super();
        let buf = "";
        this.stdin.setEncoding("utf8");
        this.stdin.on("data", (chunk) => {
            buf += chunk;
            let idx = buf.indexOf("\n");
            while (idx !== -1) {
                const line = buf.slice(0, idx).trim();
                buf = buf.slice(idx + 1);
                if (line) {
                    try {
                        const cmd = JSON.parse(line);
                        this.commands.push(cmd);
                        if (cmd.op === "set_keep_awake") {
                            this.emitJson({
                                type: "keep_awake",
                                ...(typeof cmd.id === "string" ? { id: cmd.id } : {}),
                                active: cmd.enabled === true,
                                reason: cmd.reason,
                            });
                        }
                    }
                    catch { /* ignore */ }
                }
                idx = buf.indexOf("\n");
            }
        });
    }
    emitJson(payload) {
        if (!this.stdout.writableEnded && !this.stdout.destroyed) {
            this.stdout.write(JSON.stringify(payload) + "\n");
        }
    }
    kill(signal) {
        if (this.exitCode === null && this.signalCode === null) {
            this.signalCode = typeof signal === "string" ? signal : "SIGTERM";
            this.emit("exit", null, this.signalCode);
        }
        return true;
    }
}
describe("Stage 1: syncProtocol=2 pagination, synced gate, collector.identity, and active probing", () => {
    const cleanups = [];
    afterEach(async () => {
        const errors = [];
        for (const fn of cleanups.splice(0).reverse()) {
            try {
                await fn();
            }
            catch (error) {
                errors.push(error);
            }
        }
        if (errors.length === 1)
            throw errors[0];
        if (errors.length > 1)
            throw new AggregateError(errors, `Test cleanup failed with ${errors.length} errors`);
    });
    async function startCoreStack() {
        const root = mkdtempSync(path.join(os.tmpdir(), "nex-sync-proto-"));
        cleanups.push(() => rmSync(root, { recursive: true, force: true }));
        const coreDir = path.join(root, "core");
        const nodeDir = path.join(root, "node");
        const claudeDir = path.join(root, "claude");
        const codexHome = path.join(root, "codex");
        for (const d of [coreDir, nodeDir, claudeDir, codexHome])
            mkdirSync(d, { recursive: true });
        const store = new CoreStore(coreDir, randomBytes(32), "owner-token");
        const gateway = new DeviceGateway(store, () => { });
        const hub = new CliAgentHub(store, gateway, () => { }, { graceMs: 0 });
        gateway.cli = hub;
        const server = http.createServer((_req, res) => { res.statusCode = 404; res.end(); });
        server.on("upgrade", gateway.handleUpgrade);
        await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
        const port = server.address().port;
        const origin = `http://127.0.0.1:${port}`;
        cleanups.push(async () => {
            await hub.close();
            gateway.close();
            await new Promise((resolve) => server.close(() => resolve()));
            store.close();
        });
        return { root, nodeDir, claudeDir, codexHome, store, gateway, hub, origin };
    }
    it("paginates 101 unknown device calls (100+1) and 51 unknown CLI ops (50+1) with same-timestamp tie-breaking, settles valid send receipt, and proves zero access to external collector canaries (S1.16 / S1.20 / R2.05)", async () => {
        expect(parseCliAgentsCapability(VALID_CLI_CAP)).not.toBeNull();
        const externalSentinel = mkdtempSync(path.join(os.tmpdir(), "nex-sync-ext-collector-"));
        const sentinelInstallFile = path.join(externalSentinel, "installation-id");
        const sentinelOwnerFile = path.join(externalSentinel, "collector-owner.json");
        const sentinelInstallBody = "ins_sync_ext_canary_11111111\n";
        const sentinelOwnerBody = JSON.stringify({ owner: "tokendance", pid: 4242, updatedAt: 1700000000000 });
        writeFileSync(sentinelInstallFile, sentinelInstallBody, "utf8");
        writeFileSync(sentinelOwnerFile, sentinelOwnerBody, "utf8");
        const prevEnvRoot = process.env.TOKENDANCE_DATA_ROOT;
        process.env.TOKENDANCE_DATA_ROOT = externalSentinel;
        cleanups.push(() => {
            if (prevEnvRoot === undefined)
                delete process.env.TOKENDANCE_DATA_ROOT;
            else
                process.env.TOKENDANCE_DATA_ROOT = prevEnvRoot;
            rmSync(externalSentinel, { recursive: true, force: true });
        });
        // Positive control: unisolated CollectorSidecarManager genuinely reads the contract-matching external sentinel!
        const positiveAccesses = [];
        const positiveCollector = new CollectorSidecarManager({
            onFsAccess: (event) => positiveAccesses.push(event),
        });
        expect(positiveCollector.owner()).toBe("tokendance");
        expect(positiveCollector.installationId()).toBe("ins_sync_ext_canary_11111111");
        expect(positiveAccesses.some((e) => e.op === "read" && isPathInside(externalSentinel, e.path))).toBe(true);
        const stack = await startCoreStack();
        const pair = stack.gateway.pair("Sync Machine");
        // Capture every wire frame sent by Core so we can assert exact 100+1 and 50+1 page shapes.
        const coreOutbound = [];
        const origConnect = stack.gateway.connect.bind(stack.gateway);
        stack.gateway.connect = (deviceId, ws) => {
            const origSend = ws.send.bind(ws);
            ws.send = ((data, ...rest) => {
                if (typeof data === "string") {
                    try {
                        coreOutbound.push(JSON.parse(data));
                    }
                    catch { /* ignore */ }
                }
                return origSend(data, ...rest);
            });
            origConnect(deviceId, ws);
        };
        // Seed 101 valid unknown device calls (rows 98, 99, 100 share identical created_at)
        const { ids: deviceCallIds } = seedUnknownDeviceCalls(stack.store, pair.deviceId, 101);
        // Seed 51 valid unknown CLI ops (rows 48, 49, 50 share identical created_at)
        const cliOpIds = [];
        const baseOpTs = now() - 10_000;
        for (let i = 0; i < 51; i++) {
            const opId = `cli-op-${String(i).padStart(3, "0")}`;
            cliOpIds.push(opId);
            const createdAt = i >= 48 && i <= 50 ? baseOpTs + 48 : baseOpTs + i;
            stack.store.insert("cli_agent_ops", {
                id: opId,
                device_id: pair.deviceId,
                session_key: null,
                op: "send",
                args_json: JSON.stringify({ ref: `claude:00000000-0000-4000-8000-${String(i).padStart(12, "0")}`, length: 5 }),
                status: "unknown",
                error_code: "unknown",
                created_by: "user",
                created_at: createdAt,
                finished_at: null,
            });
        }
        let onlineListenerFired = 0;
        stack.hub.onDeviceOnline(() => { onlineListenerFired += 1; });
        const clientAccesses = [];
        const client = createClientNode(stack.nodeDir, randomBytes(32), () => { }, undefined, {
            autoConnect: false,
            fixtureMode: true,
            collector: { onFsAccess: (event) => clientAccesses.push(event) },
            cliAgents: {
                hc: new FakeHc(),
                claudeDirs: [stack.claudeDir],
                codexHomes: [stack.codexHome],
                discovery: { coalesceMs: 0, liveMs: 50, historyMs: 100 },
                resolveCli: async () => null,
                pluginDir: null,
                systemProxy: async () => ({}),
                housekeeping: false,
                sweepHerdrCores: false,
            },
        });
        cleanups.push(() => client.close());
        // Pre-seed 1 local settled CLI op receipt conforming to `parseCliOpResult("send")` (S1.16)
        client.node.syncBridge();
        const localBridgeStore = client.node.bridge.store;
        localBridgeStore.beginOp(cliOpIds[0], "send");
        localBridgeStore.finishOp(cliOpIds[0], { ok: true, result: { turn: 1, started: true } });
        client.node.configure({ origin: stack.origin, token: pair.token, root: stack.root, exec: true });
        await until(() => client.node.connectionState === "synced" && client.node.status === "已连接", "node synced");
        // 1. Exact DCP pagination: 100 + 1 with zero duplicates and zero omissions
        const reconcilePages = coreOutbound.filter((m) => m.type === "reconcile");
        expect(reconcilePages.map((p) => p.calls.length)).toEqual([100, 1]);
        expect(reconcilePages[0]?.hasMore).toBe(true);
        expect(reconcilePages[1]?.hasMore).toBe(false);
        const seenDcpIds = reconcilePages.flatMap((p) => p.calls.map((c) => c.id));
        expect(seenDcpIds).toHaveLength(101);
        expect(new Set(seenDcpIds)).toEqual(new Set(deviceCallIds));
        const remainingUnknownDeviceCalls = Number(stack.store.get("SELECT COUNT(*) n FROM device_calls WHERE device_id=? AND status='unknown'", pair.deviceId)?.n ?? -1);
        expect(remainingUnknownDeviceCalls).toBe(0);
        // 2. Exact CLI pagination: 50 + 1 with zero duplicates and zero omissions; op #0 succeeded, ops #1..50 explicitly missing_local_record
        const cliPages = coreOutbound.filter((m) => m.type === "cli.resync");
        expect(cliPages.map((p) => p.reconcileOps.length)).toEqual([50, 1]);
        expect(cliPages[0]?.hasMore).toBe(true);
        expect(cliPages[1]?.hasMore).toBe(false);
        const seenCliIds = cliPages.flatMap((p) => p.reconcileOps);
        expect(seenCliIds).toHaveLength(51);
        expect(new Set(seenCliIds)).toEqual(new Set(cliOpIds));
        expect(stack.store.get("SELECT status FROM cli_agent_ops WHERE id=?", cliOpIds[0])?.status).toBe("succeeded");
        for (const missingId of cliOpIds.slice(1)) {
            const row = stack.store.get("SELECT status, error_code FROM cli_agent_ops WHERE id=?", missingId);
            expect(row?.status).toBe("unknown");
            expect(row?.error_code).toBe("missing_local_record");
            expect(stack.hub.isOpReconciledUnknown(pair.deviceId, missingId)).toBe(true);
        }
        expect(stack.hub.isOpReconciledUnknown(pair.deviceId, cliOpIds[0])).toBe(false);
        // 3. Proof of zero external collector access (R2.05) + synced state
        expect(stack.gateway.isDeviceSynced(pair.deviceId)).toBe(true);
        expect(stack.hub.isDeviceSyncing(pair.deviceId)).toBe(false);
        expect(onlineListenerFired).toBe(1);
        expect(client.node.collector.owner()).toBe("none");
        expect(client.node.collector.installationId()).toBeUndefined();
        expect(client.node.identity().tokendanceInstallationId).toBeUndefined();
        expect(isPathInside(stack.nodeDir, client.node.collector.getCollectorDir())).toBe(true);
        expect(isPathInside(stack.nodeDir, client.node.collector.getMetricsDir())).toBe(true);
        expect(isPathInside(stack.nodeDir, client.node.bridge.streamMetricsDir())).toBe(true);
        expect(clientAccesses.filter((e) => isPathInside(externalSentinel, e.path))).toEqual([]);
        expect(existsSync(externalSentinel)).toBe(true);
        expect(readdirSync(externalSentinel).sort()).toEqual(["collector-owner.json", "installation-id"]);
        expect(readFileSync(sentinelInstallFile, "utf8")).toBe(sentinelInstallBody);
        expect(readFileSync(sentinelOwnerFile, "utf8")).toBe(sentinelOwnerBody);
    });
    it("advances both first-batch and final-batch DCP sync when a slow in-flight call finishes after reconnect without disconnecting, executing strictly once (R2.01)", async () => {
        const stack = await startCoreStack();
        const pair = stack.gateway.pair("InFlight DCP Machine");
        const fixture = ensureTaskFixture(stack.store, pair.deviceId, now() - 50_000);
        let callToolExecutions = 0;
        let enteredSlowCall;
        let releaseSlowCall;
        const resetGate = () => {
            const entered = new Promise((resolve) => { enteredSlowCall = resolve; });
            const gate = new Promise((resolve) => { releaseSlowCall = resolve; });
            return { entered, gate };
        };
        let currentGate = resetGate();
        const client = createClientNode(stack.nodeDir, randomBytes(32), () => { }, undefined, {
            autoConnect: false,
            fixtureMode: true,
            connection: { reconnectBaseMs: 30, reconnectMaxMs: 60 },
            computer: {
                initialLockState: "unlocked",
                inspectProcess: async (pid) => ({ pid, processCreateTime: "1000" }),
                inspectWindowOwner: async (windowId) => ({ pid: 99999, windowId, processCreateTime: "1000" }),
                inspectDesktopTarget: async () => ({
                    hitWindow: { pid: 99999, windowId: 42, processCreateTime: "1000" },
                    focusedWindow: { pid: 99999, windowId: 42, processCreateTime: "1000" },
                }),
            },
            cliAgents: {
                hc: new FakeHc(),
                claudeDirs: [stack.claudeDir],
                codexHomes: [stack.codexHome],
                discovery: { coalesceMs: 0, liveMs: 60_000, historyMs: 60_000 },
                resolveCli: async () => null,
                pluginDir: null,
                systemProxy: async () => ({}),
                housekeeping: false,
                sweepHerdrCores: false,
            },
        });
        cleanups.push(() => client.close());
        client.node.computer.available = () => true;
        client.node.computer.load = async () => ({
            async callTool() {
                callToolExecutions += 1;
                enteredSlowCall();
                await currentGate.gate;
                return { text: "slow-done", images: [], rawJson: "{}", isError: false };
            },
            async listToolsJson() { return '{"tools":[]}'; },
            async shutdown() { },
        });
        client.node.configure({ origin: stack.origin, token: pair.token, root: stack.root, exec: true, computer: true });
        await until(() => client.node.connectionState === "synced", "initial synced for R2.01");
        // --- Sub-case A: Final/only batch has a slow in-flight call across reconnect ---
        const { callId: slowFinalId, row: slowFinalRow } = makeToolCallRow(stack.store, fixture, pair.deviceId, "device.computer", { operation: "list_windows", parameters: {} }, "executing", now());
        const execFinalPromise = stack.gateway.execute(slowFinalRow, { operation: "list_windows", parameters: {} }).catch(() => "disconnected");
        await currentGate.entered;
        expect(callToolExecutions).toBe(1);
        // Drop link while slow call is `running` on Node -> Core marks it `unknown` and reconnects on ws2
        stack.gateway.sockets.get(pair.deviceId)?.terminate();
        await execFinalPromise;
        await until(() => client.node.connectionState === "bound", "ws2 bound while final-batch call still running");
        const diagFinal = client.node.getConnectionDiagnostics();
        const genFinal = diagFinal.connectionGeneration;
        const roundFinal = diagFinal.syncRoundId;
        expect(roundFinal).toBeTruthy();
        // Wait deterministically until Core has actually received and held `dcp.sync.done` for this exact round (R3.01)!
        await until(() => {
            const sig = stack.gateway.getPendingDcpBatchSignal(pair.deviceId);
            return sig !== null && sig.syncRoundId === roundFinal && sig.type === "sync_done";
        }, "Core held dcp.sync.done pending slow final-batch receipt");
        expect(stack.gateway.isDeviceSynced(pair.deviceId)).toBe(false);
        expect(client.node.connectionState).toBe("bound");
        // Release slow call -> late receipt settles call and IMMEDIATELY advances pending dcp.sync.done to `synced` on the SAME connection!
        releaseSlowCall();
        await until(() => client.node.connectionState === "synced" && stack.gateway.isDeviceSynced(pair.deviceId), "final batch advanced to synced");
        expect(client.node.getConnectionDiagnostics().connectionGeneration).toBe(genFinal);
        expect(stack.store.get("SELECT status FROM device_calls WHERE id=?", slowFinalId)?.status).toBe("succeeded");
        expect(callToolExecutions).toBe(1);
        // --- Sub-case B: First batch (page 1 of 100+1) has a slow in-flight call across reconnect ---
        currentGate = resetGate();
        const slowFirstTs = now() - 20_000;
        const { callId: slowFirstId, row: slowFirstRow } = makeToolCallRow(stack.store, fixture, pair.deviceId, "device.computer", { operation: "list_windows", parameters: {} }, "executing", slowFirstTs);
        const execFirstPromise = stack.gateway.execute(slowFirstRow, { operation: "list_windows", parameters: {} }).catch(() => "disconnected");
        await currentGate.entered;
        expect(callToolExecutions).toBe(2);
        // Make slowFirstId the earliest row (in page 1 of 100) and seed 100 newer unknown calls (so total = 101 -> page 1 = 100, page 2 = 1)
        stack.store.run("UPDATE device_calls SET created_at=? WHERE id=?", slowFirstTs, slowFirstId);
        seedUnknownDeviceCalls(stack.store, pair.deviceId, 100, { fixture, baseTs: slowFirstTs + 100, prefix: "later" });
        stack.gateway.sockets.get(pair.deviceId)?.terminate();
        await execFirstPromise;
        await until(() => client.node.connectionState === "bound", "ws3 bound while page-1 call still running");
        const diagPage1 = client.node.getConnectionDiagnostics();
        const genPage1 = diagPage1.connectionGeneration;
        const roundPage1 = diagPage1.syncRoundId;
        expect(roundPage1).toBeTruthy();
        // Wait deterministically until Core has held `reconcile.page.done` AND all 99 other page-1 calls have settled (only 2 unknown left: slowFirstId + page-2 row, R3.01)!
        await until(() => {
            const sig = stack.gateway.getPendingDcpBatchSignal(pair.deviceId);
            const unknownCount = Number(stack.store.get("SELECT COUNT(*) n FROM device_calls WHERE device_id=? AND status='unknown'", pair.deviceId)?.n ?? -1);
            return sig !== null && sig.syncRoundId === roundPage1 && sig.type === "page_done" && unknownCount === 2;
        }, "Core held reconcile.page.done with 99 page-1 calls settled");
        expect(stack.gateway.isDeviceSynced(pair.deviceId)).toBe(false);
        // Release slowFirstId -> page 1 completes -> Core immediately sends page 2 -> full synced on SAME connection!
        releaseSlowCall();
        await until(() => client.node.connectionState === "synced" && stack.gateway.isDeviceSynced(pair.deviceId), "page 1 + page 2 advanced to synced");
        expect(client.node.getConnectionDiagnostics().connectionGeneration).toBe(genPage1);
        expect(stack.store.get("SELECT status FROM device_calls WHERE id=?", slowFirstId)?.status).toBe("succeeded");
        expect(stack.store.get("SELECT COUNT(*) n FROM device_calls WHERE device_id=? AND status='unknown'", pair.deviceId)?.n).toBe(0);
        expect(callToolExecutions).toBe(2);
    });
    it("blocks DCP dispatch during reconnect pre-hello prepare() window and executes once after synced (S1.03)", async () => {
        const stack = await startCoreStack();
        const pair = stack.gateway.pair("Prepare Gate Machine");
        const fixture = ensureTaskFixture(stack.store, pair.deviceId, now() - 1000);
        const client = createClientNode(stack.nodeDir, randomBytes(32), () => { }, undefined, {
            autoConnect: false,
            fixtureMode: true,
            connection: { reconnectBaseMs: 30, reconnectMaxMs: 60 },
            cliAgents: {
                hc: new FakeHc(),
                claudeDirs: [stack.claudeDir],
                codexHomes: [stack.codexHome],
                discovery: { coalesceMs: 0, liveMs: 50, historyMs: 100 },
                resolveCli: async () => null,
                pluginDir: null,
                systemProxy: async () => ({}),
                housekeeping: false,
                sweepHerdrCores: false,
            },
        });
        cleanups.push(() => client.close());
        client.node.configure({ origin: stack.origin, token: pair.token, root: stack.root, exec: true });
        await until(() => client.node.connectionState === "synced", "initial synced");
        let releasePrepare;
        let prepareEntered = false;
        const bridge = client.node.bridge;
        const origPrepare = bridge.prepare.bind(bridge);
        bridge.prepare = async () => {
            prepareEntered = true;
            await new Promise((resolve) => { releasePrepare = resolve; });
            return origPrepare();
        };
        stack.gateway.sockets.get(pair.deviceId)?.terminate();
        await until(() => prepareEntered && stack.gateway.sockets.has(pair.deviceId), "second socket open in prepare()");
        expect(stack.gateway.isDeviceSynced(pair.deviceId)).toBe(false);
        const { row: callBeforeHello } = makeToolCallRow(stack.store, fixture, pair.deviceId, "device.info", {}, "executing", now());
        await expect(stack.gateway.execute(callBeforeHello, {})).rejects.toThrow("设备正在同步状态");
        expect(client.node.journal.prepare("SELECT COUNT(*) n FROM node_calls").get()?.n).toBe(0);
        releasePrepare();
        await until(() => client.node.connectionState === "synced" && stack.gateway.isDeviceSynced(pair.deviceId), "conn 2 synced");
        const { callId: callAfterId, row: callAfterSynced } = makeToolCallRow(stack.store, fixture, pair.deviceId, "device.info", {}, "executing", now());
        const infoResult = (await stack.gateway.execute(callAfterSynced, {}));
        expect(infoResult.hostname).toBeTruthy();
        expect(client.node.journal.prepare("SELECT COUNT(*) n FROM node_calls WHERE call_id=?").get(callAfterId)?.n).toBe(1);
    });
    it("never claims or pauses workbench normal, /compact, or deferred AGY error queues until BOTH DCP and CLI sync finish (S1.04)", async () => {
        expect(parseCliAgentsCapability(VALID_CLI_CAP)).not.toBeNull();
        const stack = await startCoreStack();
        const workbench = new CliAgentWorkbench(stack.hub, stack.store);
        cleanups.push(() => workbench.close());
        const pair = stack.gateway.pair("Workbench Gate Machine");
        const ts = now() - 5000;
        const refNormal = "claude:00000000-0000-4000-8000-0000000000a1";
        const refCompact = "claude:00000000-0000-4000-8000-0000000000a2";
        const refAgySilent = "agy:00000000-0000-4000-8000-0000000000a3";
        const refMultiAgy = "agy:00000000-0000-4000-8000-0000000000a5";
        const refSwitchedOld = "agy:00000000-0000-4000-8000-0000000000a6";
        const refSwitchedNew = "agy:00000000-0000-4000-8000-0000000000a7";
        const keyNormal = cliKey(pair.deviceId, refNormal);
        const keyCompact = cliKey(pair.deviceId, refCompact);
        const keyAgySilent = cliKey(pair.deviceId, refAgySilent);
        const keyMultiAgy = cliKey(pair.deviceId, refMultiAgy);
        const keySwitchedOld = cliKey(pair.deviceId, refSwitchedOld);
        const keySwitchedNew = cliKey(pair.deviceId, refSwitchedNew);
        const wbNormalId = id();
        const wbCompactId = id();
        const wbAgySilentId = id();
        const wbMultiAgyId = id();
        const wbSwitchedAgyId = id();
        const normalEntryId = id();
        const compactEntryId = id();
        const agySilentEntryId = id();
        const multiAgyEntryId = id();
        const switchedEntryId = id();
        const allWbIds = [wbNormalId, wbCompactId, wbAgySilentId, wbMultiAgyId, wbSwitchedAgyId];
        const allEntryIds = [normalEntryId, compactEntryId, agySilentEntryId, multiAgyEntryId, switchedEntryId];
        stack.store.transaction(() => {
            for (const [wbId, key, engine, entryId, seq, textBody] of [
                [wbNormalId, keyNormal, "claude", normalEntryId, 1, "hello after sync"],
                [wbCompactId, keyCompact, "claude", compactEntryId, 0, "/compact"],
                [wbAgySilentId, keyAgySilent, "agy", agySilentEntryId, 1, "agy silent reconnect follow up"],
                [wbMultiAgyId, keyMultiAgy, "agy", multiAgyEntryId, 1, "agy multi turn follow up"],
                [wbSwitchedAgyId, keySwitchedOld, "agy", switchedEntryId, 1, "switched session follow up"],
            ]) {
                stack.store.insert("cli_agent_workbench", {
                    id: wbId, session_key: key, device_id: pair.deviceId, engine, cwd: "/tmp/repo",
                    kind: "main", title: "wb", archived: 0, version: 1, created_at: ts, updated_at: ts,
                });
                stack.store.insert("cli_agent_queue_state", {
                    workbench_id: wbId, session_key: key, paused: 0, pause_reason: null, next_seq: 2, updated_at: ts,
                });
                stack.store.insert("cli_agent_outbox", {
                    id: entryId, workbench_id: wbId, session_key: key, seq,
                    client_message_id: `cm-${entryId}`, request_id: `req-${entryId}`,
                    body: stack.store.encrypt(JSON.stringify({ text: textBody })),
                    revises_message_id: null, delivery: "queue", status: "pending", error_code: null,
                    op_id: null, version: 1, created_at: ts, updated_at: ts,
                });
            }
        });
        const idleSessionsRound1 = [
            { engine: "claude", nativeId: "00000000-0000-4000-8000-0000000000a1", configDir: "/c", cwd: "/tmp/repo", title: "s1", state: "idle", liveIn: "nexbot", terminal: "t1", sendVia: "terminal", lastActivityAt: ts },
            { engine: "claude", nativeId: "00000000-0000-4000-8000-0000000000a2", configDir: "/c", cwd: "/tmp/repo", title: "s2", state: "idle", liveIn: "nexbot", terminal: "t2", sendVia: "terminal", lastActivityAt: ts },
            { engine: "agy", nativeId: "00000000-0000-4000-8000-0000000000a3", configDir: "/c", cwd: "/tmp/repo", title: "s3", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: ts },
            { engine: "agy", nativeId: "00000000-0000-4000-8000-0000000000a5", configDir: "/c", cwd: "/tmp/repo", title: "s5", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: ts },
            { engine: "agy", nativeId: "00000000-0000-4000-8000-0000000000a6", configDir: "/c", cwd: "/tmp/repo", title: "s6", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: ts },
        ];
        const idleSessionsRound2 = [
            ...idleSessionsRound1,
            { engine: "agy", nativeId: "00000000-0000-4000-8000-0000000000a7", configDir: "/c", cwd: "/tmp/repo", title: "s7", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: ts },
        ];
        // Order A-1 (Mid-sync disconnect): receive idle sessions + AGY `cli.turn(error)` for `refAgySilent` and `refSwitchedOld`,
        // hold dcp.sync.done, then DROP BEFORE SYNCED -> ZERO dispatches, ZERO outbox mutations, AND workbench preserves unconsumed failures!
        const ws1Drop = new WebSocket(`${stack.origin.replace(/^http/, "ws")}/dcp/v1/connect`, {
            headers: { Authorization: `Bearer ${pair.token}` },
        });
        cleanups.push(() => ws1Drop.terminate());
        const dispatchedDrop = [];
        let dcpBatchDrop = null;
        ws1Drop.on("message", (raw) => {
            const msg = JSON.parse(raw.toString());
            if (msg.type === "reconcile") {
                dcpBatchDrop = { syncRoundId: String(msg.syncRoundId), batchId: String(msg.batchId) };
            }
            else if (msg.type === "cli.resync") {
                ws1Drop.send(JSON.stringify({ type: "cli.reconcile.page.done", syncRoundId: msg.syncRoundId, batchId: msg.batchId }));
                ws1Drop.send(JSON.stringify({ type: "cli.sessions", full: true, upserts: idleSessionsRound1, removes: [], seq: 1 }));
                ws1Drop.send(JSON.stringify({ type: "cli.turn", ref: refAgySilent, turn: 1, endedAt: ts, reason: "error" }));
                ws1Drop.send(JSON.stringify({ type: "cli.turn", ref: refSwitchedOld, turn: 1, endedAt: ts, reason: "error" }));
                ws1Drop.send(JSON.stringify({ type: "cli.sync.done", syncRoundId: msg.syncRoundId }));
            }
            else if (msg.type === "cli.op") {
                dispatchedDrop.push(msg);
            }
        });
        await new Promise((resolve) => ws1Drop.once("open", resolve));
        ws1Drop.send(JSON.stringify({
            type: "hello", policyVersion: 1, syncProtocol: 2, read: true, exec: true, computer: false, platform: "windows",
            identity: { hostname: "wb-gate", os: "Windows_NT", release: "10", architecture: "x64", supported: ["device.info", "device.read", "device.list", "device.exec", "cli.agents"] },
            cliAgents: VALID_CLI_CAP,
        }));
        await until(() => dcpBatchDrop !== null && stack.hub.session(keyAgySilent)?.state === "idle" && stack.hub.session(keySwitchedOld)?.state === "idle", "ws1Drop idle sessions arrived");
        await new Promise((r) => setTimeout(r, 60));
        expect(dispatchedDrop).toHaveLength(0);
        for (const entryId of allEntryIds) {
            expect(stack.store.get("SELECT status, version, op_id FROM cli_agent_outbox WHERE id=?", entryId)).toEqual({
                status: "pending", version: 1, op_id: null,
            });
        }
        for (const wbId of allWbIds) {
            expect(stack.store.get("SELECT paused, pause_reason FROM cli_agent_queue_state WHERE workbench_id=?", wbId)).toEqual({
                paused: 0, pause_reason: null,
            });
        }
        ws1Drop.close();
        await until(() => !stack.gateway.sockets.has(pair.deviceId), "ws1Drop closed before synced");
        // Wait for offline delta to record actual post-disconnect pause state (`device_offline`), then snapshot it!
        await until(() => allWbIds.every((wbId) => stack.store.get("SELECT pause_reason FROM cli_agent_queue_state WHERE workbench_id=?", wbId)?.pause_reason === "device_offline"), "post-disconnect device_offline pause recorded");
        const pauseSnapshotAfterDrop = new Map(allWbIds.map((wbId) => [wbId, stack.store.get("SELECT paused, pause_reason FROM cli_agent_queue_state WHERE workbench_id=?", wbId)]));
        // Switch `wbSwitchedAgyId` away from `keySwitchedOld` to `keySwitchedNew` while offline:
        // the preserved Round 1 failure for `keySwitchedOld` MUST NOT pollute the switched session!
        stack.store.transaction(() => {
            stack.store.run("UPDATE cli_agent_workbench SET session_key=?, updated_at=? WHERE id=?", keySwitchedNew, ts + 2, wbSwitchedAgyId);
            stack.store.run("UPDATE cli_agent_queue_state SET session_key=?, updated_at=? WHERE workbench_id=?", keySwitchedNew, ts + 2, wbSwitchedAgyId);
            stack.store.run("UPDATE cli_agent_outbox SET session_key=?, updated_at=? WHERE id=?", keySwitchedNew, ts + 2, switchedEntryId);
        });
        // Order A-2 (Reconnect where real AGY/ZCode node sends ONLY idle list for `refAgySilent` — NO re-sent `cli.turn(error)` —
        // plus multi-turn-end sequence `turn 1 end -> turn 2 error` on `refMultiAgy`):
        const ws1 = new WebSocket(`${stack.origin.replace(/^http/, "ws")}/dcp/v1/connect`, {
            headers: { Authorization: `Bearer ${pair.token}` },
        });
        cleanups.push(() => ws1.terminate());
        const ws1Msgs = [];
        const dispatchedOps1 = [];
        let dcpBatch1 = null;
        ws1.on("message", (raw) => {
            const msg = JSON.parse(raw.toString());
            ws1Msgs.push(msg);
            if (msg.type === "reconcile") {
                dcpBatch1 = { syncRoundId: String(msg.syncRoundId), batchId: String(msg.batchId) };
            }
            else if (msg.type === "cli.resync") {
                ws1.send(JSON.stringify({ type: "cli.reconcile.page.done", syncRoundId: msg.syncRoundId, batchId: msg.batchId }));
                // Deliberately DO NOT re-send `cli.turn(error)` for `refAgySilent` (mirrors real AGY/ZCode `relink()`!).
                ws1.send(JSON.stringify({ type: "cli.sessions", full: true, upserts: idleSessionsRound2, removes: [], seq: 1 }));
                ws1.send(JSON.stringify({ type: "cli.turn", ref: refMultiAgy, turn: 1, endedAt: ts, reason: "end" }));
                ws1.send(JSON.stringify({ type: "cli.turn", ref: refMultiAgy, turn: 2, endedAt: ts + 1, reason: "error" }));
                ws1.send(JSON.stringify({ type: "cli.sync.done", syncRoundId: msg.syncRoundId }));
            }
            else if (msg.type === "cli.op") {
                dispatchedOps1.push(msg);
                if (msg.op === "compact") {
                    ws1.send(JSON.stringify({ type: "cli.reply", opId: msg.opId, ok: true, result: { skipped: false } }));
                }
                else if (msg.op === "send") {
                    ws1.send(JSON.stringify({ type: "cli.reply", opId: msg.opId, ok: true, result: { turn: 1, started: true } }));
                }
            }
        });
        await new Promise((resolve) => ws1.once("open", resolve));
        ws1.send(JSON.stringify({
            type: "hello", policyVersion: 1, syncProtocol: 2, read: true, exec: true, computer: false, platform: "windows",
            identity: { hostname: "wb-gate", os: "Windows_NT", release: "10", architecture: "x64", supported: ["device.info", "device.read", "device.list", "device.exec", "cli.agents"] },
            cliAgents: VALID_CLI_CAP,
        }));
        await until(() => dcpBatch1 !== null && stack.hub.session(keyNormal)?.state === "idle" && stack.hub.session(keyCompact)?.state === "idle" && stack.hub.session(keySwitchedNew)?.state === "idle", "cli idle sessions arrived while dcp held");
        expect(stack.hub.canCompact(stack.hub.session(keyCompact))).toBe(true);
        await new Promise((r) => setTimeout(r, 80));
        // STILL syncing (DCP not done): ZERO ops dispatched, ALL outbox entries untouched (`pending/v1/null`),
        // AND every queue's pause state is UNCHANGED from its post-disconnect snapshot (neither cleared nor converted to `failed` early)!
        expect(stack.hub.invalidMessages).toBe(0);
        expect(stack.hub.isDeviceSyncing(pair.deviceId)).toBe(true);
        expect(dispatchedOps1).toHaveLength(0);
        for (const entryId of allEntryIds) {
            expect(stack.store.get("SELECT status, version, op_id FROM cli_agent_outbox WHERE id=?", entryId)).toEqual({
                status: "pending", version: 1, op_id: null,
            });
        }
        for (const wbId of allWbIds) {
            expect(stack.store.get("SELECT paused, pause_reason FROM cli_agent_queue_state WHERE workbench_id=?", wbId)).toEqual(pauseSnapshotAfterDrop.get(wbId));
        }
        // Release DCP sync -> synced -> normal, compact, and switched session each dispatch ONCE;
        // BOTH `wbAgySilent` (NO re-sent error on Round 2!) and `wbMultiAgy` (`end -> error`) pause `failed` with ZERO sends and untouched `pending/v1/null`!
        ws1.send(JSON.stringify({ type: "dcp.sync.done", syncRoundId: dcpBatch1.syncRoundId, batchId: dcpBatch1.batchId }));
        await until(() => stack.store.get("SELECT status FROM cli_agent_outbox WHERE id=?", normalEntryId)?.status === "sent" &&
            stack.store.get("SELECT status FROM cli_agent_outbox WHERE id=?", compactEntryId)?.status === "confirmed" &&
            stack.store.get("SELECT status FROM cli_agent_outbox WHERE id=?", switchedEntryId)?.status === "sent", "normal, compact & switched session persisted");
        await new Promise((r) => setTimeout(r, 40));
        expect(dispatchedOps1.filter((o) => o.op === "send").map((o) => o.args.ref).sort()).toEqual([refNormal, refSwitchedNew].sort());
        expect(dispatchedOps1.filter((o) => o.op === "compact")).toHaveLength(1);
        expect(dispatchedOps1.some((o) => {
            const ref = o.args?.ref;
            return ref === refAgySilent || ref === refMultiAgy || ref === refSwitchedOld;
        })).toBe(false);
        expect(stack.store.get("SELECT paused, pause_reason FROM cli_agent_queue_state WHERE workbench_id=?", wbSwitchedAgyId)).toEqual({
            paused: 0, pause_reason: null,
        });
        for (const [wbId, entryId] of [[wbAgySilentId, agySilentEntryId], [wbMultiAgyId, multiAgyEntryId]]) {
            expect(stack.store.get("SELECT paused, pause_reason FROM cli_agent_queue_state WHERE workbench_id=?", wbId)).toEqual({
                paused: 1, pause_reason: "failed",
            });
            expect(stack.store.get("SELECT status, version, op_id FROM cli_agent_outbox WHERE id=?", entryId)).toEqual({
                status: "pending", version: 1, op_id: null,
            });
        }
        ws1.close();
        await until(() => !stack.gateway.sockets.has(pair.deviceId), "ws1 closed");
        // Order B: Hold cli.sync.done while DCP finishes + idle sessions arrive
        const orderBEntryId = id();
        const wbOrderBId = id();
        const refOrderB = "claude:00000000-0000-4000-8000-0000000000a4";
        const keyOrderB = cliKey(pair.deviceId, refOrderB);
        stack.store.transaction(() => {
            stack.store.insert("cli_agent_workbench", {
                id: wbOrderBId, session_key: keyOrderB, device_id: pair.deviceId, engine: "claude", cwd: "/tmp/repo",
                kind: "main", title: "wb-b", archived: 0, version: 1, created_at: ts, updated_at: ts,
            });
            stack.store.insert("cli_agent_queue_state", {
                workbench_id: wbOrderBId, session_key: keyOrderB, paused: 0, pause_reason: null, next_seq: 2, updated_at: ts,
            });
            stack.store.insert("cli_agent_outbox", {
                id: orderBEntryId, workbench_id: wbOrderBId, session_key: keyOrderB, seq: 1,
                client_message_id: `cm-${orderBEntryId}`, request_id: `req-${orderBEntryId}`,
                body: stack.store.encrypt(JSON.stringify({ text: "wait for cli.sync.done" })),
                revises_message_id: null, delivery: "queue", status: "pending", error_code: null,
                op_id: null, version: 1, created_at: ts, updated_at: ts,
            });
        });
        const ws2 = new WebSocket(`${stack.origin.replace(/^http/, "ws")}/dcp/v1/connect`, {
            headers: { Authorization: `Bearer ${pair.token}` },
        });
        cleanups.push(() => ws2.terminate());
        const dispatchedOps2 = [];
        let heldCliRoundId = null;
        ws2.on("message", (raw) => {
            const msg = JSON.parse(raw.toString());
            if (msg.type === "reconcile") {
                ws2.send(JSON.stringify({ type: "dcp.sync.done", syncRoundId: msg.syncRoundId, batchId: msg.batchId }));
            }
            else if (msg.type === "cli.resync") {
                heldCliRoundId = String(msg.syncRoundId);
                ws2.send(JSON.stringify({ type: "cli.reconcile.page.done", syncRoundId: msg.syncRoundId, batchId: msg.batchId }));
                ws2.send(JSON.stringify({
                    type: "cli.sessions", full: true, removes: [], seq: 1,
                    upserts: [{ engine: "claude", nativeId: "00000000-0000-4000-8000-0000000000a4", configDir: "/c", cwd: "/tmp/repo", title: "s4", state: "idle", liveIn: "nexbot", terminal: "t4", sendVia: "terminal", lastActivityAt: ts }],
                }));
                // Deliberately hold cli.sync.done!
            }
            else if (msg.type === "cli.op") {
                dispatchedOps2.push(msg);
                ws2.send(JSON.stringify({ type: "cli.reply", opId: msg.opId, ok: true, result: { turn: 1, started: true } }));
            }
        });
        await new Promise((resolve) => ws2.once("open", resolve));
        ws2.send(JSON.stringify({
            type: "hello", policyVersion: 1, syncProtocol: 2, read: true, exec: true, computer: false, platform: "windows",
            identity: { hostname: "wb-gate", os: "Windows_NT", release: "10", architecture: "x64", supported: ["device.info", "device.read", "device.list", "device.exec", "cli.agents"] },
            cliAgents: VALID_CLI_CAP,
        }));
        await until(() => heldCliRoundId !== null && stack.hub.session(keyOrderB)?.state === "idle", "order B idle arrived with cli held");
        await new Promise((r) => setTimeout(r, 80));
        expect(dispatchedOps2).toHaveLength(0);
        expect(stack.store.get("SELECT status, version, op_id FROM cli_agent_outbox WHERE id=?", orderBEntryId)).toEqual({
            status: "pending", version: 1, op_id: null,
        });
        ws2.send(JSON.stringify({ type: "cli.sync.done", syncRoundId: heldCliRoundId }));
        await until(() => stack.store.get("SELECT status FROM cli_agent_outbox WHERE id=?", orderBEntryId)?.status === "sent", "order B sent after cli.sync.done");
        expect(dispatchedOps2).toHaveLength(1);
    });
    it("proves writable stream input/resize forwarding when synced AND blocks writable open/input/resize/answer while syncing on both Hub and Bridge (S1.05)", async () => {
        expect(parseCliAgentsCapability(VALID_CLI_CAP)).not.toBeNull();
        const stack = await startCoreStack();
        const pair = stack.gateway.pair("Stream Gate Machine");
        const ref = "claude:00000000-0000-4000-8000-0000000000b1";
        const key = cliKey(pair.deviceId, ref);
        // 1. Core Hub side: reach synced first, open a real writable stream, prove input & resize reach ws, then re-enter syncing via re-hello!
        const ws = new WebSocket(`${stack.origin.replace(/^http/, "ws")}/dcp/v1/connect`, {
            headers: { Authorization: `Bearer ${pair.token}` },
        });
        cleanups.push(() => ws.terminate());
        const wsJsonMsgs = [];
        const wsBinaryFrames = [];
        let autoCompleteSync = true;
        ws.on("message", (raw, isBinary) => {
            if (isBinary) {
                wsBinaryFrames.push(new Uint8Array(raw));
                return;
            }
            const msg = JSON.parse(raw.toString());
            wsJsonMsgs.push(msg);
            if (autoCompleteSync && msg.type === "reconcile") {
                ws.send(JSON.stringify({ type: "dcp.sync.done", syncRoundId: msg.syncRoundId, batchId: msg.batchId }));
            }
            else if (autoCompleteSync && msg.type === "cli.resync") {
                ws.send(JSON.stringify({ type: "cli.reconcile.page.done", syncRoundId: msg.syncRoundId, batchId: msg.batchId }));
                ws.send(JSON.stringify({ type: "cli.sessions", full: true, upserts: [], removes: [], seq: 1 }));
                ws.send(JSON.stringify({ type: "cli.sync.done", syncRoundId: msg.syncRoundId }));
            }
            else if (msg.type === "cli.term.open") {
                ws.send(JSON.stringify({ type: "cli.term.opened", sid: msg.sid, cols: msg.cols, rows: msg.rows, observe: msg.observe }));
            }
            else if (msg.type === "cli.op" && msg.op === "interrupt") {
                ws.send(JSON.stringify({ type: "cli.reply", opId: msg.opId, ok: true, result: { outcome: "interrupted" } }));
            }
        });
        await new Promise((resolve) => ws.once("open", resolve));
        const helloPayload = JSON.stringify({
            type: "hello", policyVersion: 1, syncProtocol: 2, read: true, exec: true, computer: false, platform: "windows",
            identity: { hostname: "stream-gate", os: "Windows_NT", release: "10", architecture: "x64", supported: ["device.info", "device.read", "device.list", "device.exec", "cli.agents"] },
            cliAgents: VALID_CLI_CAP,
        });
        ws.send(helloPayload);
        await until(() => stack.gateway.isDeviceSynced(pair.deviceId), "hub initially synced");
        const openedSids = [];
        const sinkErrors = [];
        const sink = {
            sessionId: "sess-test",
            opened: (req, sid) => openedSids.push({ sid, req }),
            data: () => { },
            size: () => { },
            closed: () => { },
            error: (code, req) => sinkErrors.push({ code, req }),
        };
        // Positive control when synced: writable stream opens AND forwards input + resize to ws!
        stack.hub.openStream(sink, key, "open-when-synced", 80, 24, false);
        await until(() => openedSids.some((s) => s.req === "open-when-synced"), "writable stream opened");
        const openBrowserSid = openedSids.find((s) => s.req === "open-when-synced").sid;
        stack.hub.streamInput(sink, openBrowserSid, new TextEncoder().encode("echo hi\n"));
        stack.hub.streamResize(sink, openBrowserSid, 100, 30);
        await until(() => wsBinaryFrames.length === 1 && wsJsonMsgs.some((m) => m.type === "cli.term.resize"), "synced input & resize forwarded");
        // Re-enter syncing on the SAME ws (holding sync completion) so `openBrowserSid` is genuinely open while `isDeviceSyncing === true`!
        autoCompleteSync = false;
        ws.send(helloPayload);
        await until(() => stack.hub.isDeviceSyncing(pair.deviceId), "hub re-entered syncing");
        const binBeforeSyncGate = wsBinaryFrames.length;
        const resizeBeforeSyncGate = wsJsonMsgs.filter((m) => m.type === "cli.term.resize").length;
        // Negative assertions while syncing: input, resize, new writable open, and `answer` ALL reject `busy` with ZERO wire forwards!
        sinkErrors.length = 0;
        stack.hub.streamInput(sink, openBrowserSid, new TextEncoder().encode("blocked\n"));
        stack.hub.streamResize(sink, openBrowserSid, 120, 40);
        stack.hub.openStream(sink, key, "writable-during-sync", 80, 24, false);
        await expect(stack.hub.op("user", pair.deviceId, key, "answer", { id: "req-1", decision: "allow" })).rejects.toMatchObject({ code: "busy" });
        await new Promise((r) => setTimeout(r, 40));
        expect(wsBinaryFrames.length).toBe(binBeforeSyncGate);
        expect(wsJsonMsgs.filter((m) => m.type === "cli.term.resize").length).toBe(resizeBeforeSyncGate);
        expect(sinkErrors.map((e) => e.code)).toEqual(["busy", "busy", "busy"]);
        expect(sinkErrors[2]).toEqual({ code: "busy", req: "writable-during-sync" });
        // Observe stream & `interrupt` STILL succeed during sync!
        stack.hub.openStream(sink, key, "observe-during-sync", 80, 24, true);
        await until(() => openedSids.some((s) => s.req === "observe-during-sync"), "observe stream allowed during sync");
        expect(await stack.hub.op("user", pair.deviceId, key, "interrupt", { ref })).toEqual({ outcome: "interrupted" });
        // 2. Node Bridge side: real owned terminal on FakeHc -> prove forwarding when synced, ZERO forwarding while syncing, resume after markSynced!
        const bridgeDir = mkdtempSync(path.join(os.tmpdir(), "nex-bridge-gate-"));
        const workdir = path.join(bridgeDir, "work");
        const fakeHome = path.join(bridgeDir, "home");
        mkdirSync(workdir, { recursive: true });
        mkdirSync(fakeHome, { recursive: true });
        cleanups.push(() => rmSync(bridgeDir, { recursive: true, force: true }));
        const FAKE_CREATE_TIME = "133800000000000000";
        const hc = new FakeHc();
        const bridge = new CliAgentBridge({
            dir: bridgeDir,
            hc,
            claudeDirs: [stack.claudeDir],
            codexHomes: [stack.codexHome],
            homedir: fakeHome,
            env: { PATH: process.env.PATH ?? "" },
            discovery: { coalesceMs: 0, liveMs: 60_000, historyMs: 60_000 },
            resolveCli: async (engine) => (engine === "claude" ? "/fake/bin/claude" : null),
            cliVersion: async () => "9.9.9",
            pluginDir: null,
            systemProxy: async () => ({}),
            housekeeping: false,
            sweepHerdrCores: false,
            // Hermetic synthetic process identity for FakeHc live PIDs (never queries host OS PIDs, S1.05).
            readProcessCreateTime: async (pid) => Array.from(hc.terminals.values()).some((t) => t.pid === pid && t.state === "live") ? FAKE_CREATE_TIME : null,
            endProcess: async (pid) => hc.killPid(pid),
        });
        cleanups.push(() => bridge.detach());
        await bridge.prepare();
        bridge.setScope("https://core.test", "ws-gate", { deviceId: pair.deviceId });
        const bridgeSent = [];
        bridge.link({ json: (m) => { bridgeSent.push(m); return true; }, binary: () => true });
        // Start a real owned Claude session on FakeHc so we have a genuinely owned writable terminal!
        bridge.handle({ type: "cli.op", opId: "start-owned-1", op: "start", args: { engine: "claude", cwd: workdir }, deadlineMs: 5000 });
        await until(() => bridgeSent.some((m) => m.type === "cli.reply" && m.opId === "start-owned-1" && m.ok === true), "owned terminal started");
        const startReply = bridgeSent.find((m) => m.type === "cli.reply" && m.opId === "start-owned-1");
        const ownedRef = String(startReply.result.ref);
        const ownedTermAddr = String(startReply.result.terminal);
        const fakeTerm = hc.terminals.get(ownedTermAddr);
        // Verify persisted launch provenance matches FakeHc terminal identity BEFORE attempting writable open (S1.05)
        const persistedProv = bridge.store.provenanceByAddress(ownedTermAddr);
        expect(persistedProv).not.toBeNull();
        expect(persistedProv?.address).toBe(ownedTermAddr);
        expect(persistedProv?.pid).toBe(fakeTerm.pid);
        expect(persistedProv?.processCreateTime).toBe(FAKE_CREATE_TIME);
        expect(persistedProv?.endedAt).toBeNull();
        // Positive control (synced): open writable stream sid=7 -> fail fast on cli.term.error, verify FakeHc stream receives 1 write and 1 resize!
        bridge.handle({ type: "cli.term.open", sid: 7, ref: ownedRef, cols: 80, rows: 24, observe: false });
        await until(() => {
            const errMsg = bridgeSent.find((m) => m.type === "cli.term.error" && m.sid === 7);
            if (errMsg)
                throw new Error(`unexpected cli.term.error opening sid=7: ${JSON.stringify(errMsg)}`);
            return bridgeSent.some((m) => m.type === "cli.term.opened" && m.sid === 7);
        }, "bridge writable stream opened");
        const fakeStream = fakeTerm.streams[0];
        bridge.binary(encodeTermFrame(TERM_INPUT, 7, new TextEncoder().encode("allowed\n")));
        bridge.handle({ type: "cli.term.resize", sid: 7, cols: 90, rows: 28 });
        expect(fakeStream.writes).toHaveLength(1);
        expect(fakeStream.resizes).toEqual([[90, 28]]);
        // Enter syncing round (`cli.resync` sets syncedForRound=false while stream sid=7 stays open!)
        bridge.handle({ type: "cli.resync", syncRoundId: "round-gate", batchId: "b-gate", hasMore: false });
        bridge.binary(encodeTermFrame(TERM_INPUT, 7, new TextEncoder().encode("blocked-during-sync\n")));
        bridge.handle({ type: "cli.term.resize", sid: 7, cols: 111, rows: 33 });
        bridge.handle({ type: "cli.op", opId: "ans-1", op: "answer", args: { id: "req-1", decision: "allow" }, deadlineMs: 5000 });
        bridge.handle({ type: "cli.term.open", sid: 8, ref: ownedRef, cols: 80, rows: 24, observe: false });
        // ZERO additional writes or resizes reached FakeHc; answer & writable open rejected `busy`!
        expect(fakeStream.writes).toHaveLength(1);
        expect(fakeStream.resizes).toEqual([[90, 28]]);
        expect(bridgeSent.some((m) => m.type === "cli.reply" && m.opId === "ans-1" && m.ok === false && m.error?.code === "busy")).toBe(true);
        expect(bridgeSent.some((m) => m.type === "cli.term.error" && m.sid === 8 && m.code === "busy")).toBe(true);
        // Observe open & interrupt STILL pass during sync on Bridge!
        bridge.handle({ type: "cli.term.open", sid: 9, ref: ownedRef, cols: 80, rows: 24, observe: true });
        bridge.handle({ type: "cli.op", opId: "int-1", op: "interrupt", args: { ref: ownedRef }, deadlineMs: 5000 });
        await until(() => bridgeSent.some((m) => m.type === "cli.term.opened" && m.sid === 9 && m.observe === true), "bridge observe opened during sync");
        await until(() => bridgeSent.some((m) => m.type === "cli.reply" && m.opId === "int-1" && m.ok === true), "bridge interrupt allowed during sync");
        // Mark synced -> input & resize forwarding on sid=7 resumes immediately!
        bridge.markSynced("round-gate");
        bridge.binary(encodeTermFrame(TERM_INPUT, 7, new TextEncoder().encode("resumed\n")));
        bridge.handle({ type: "cli.term.resize", sid: 7, cols: 120, rows: 36 });
        expect(fakeStream.writes).toHaveLength(2);
        expect(fakeStream.resizes).toEqual([[90, 28], [120, 36]]);
    });
    it("preserves Core cached sessions and pending requests on failing initial scan and cleans up once retry scan succeeds cleanly (S1.06)", async () => {
        const stack = await startCoreStack();
        const pair = stack.gateway.pair("Discovery Retry Machine");
        const ts = now() - 5000;
        const cachedRef = "claude:00000000-0000-4000-8000-0000000000c1";
        const cachedKey = cliKey(pair.deviceId, cachedRef);
        stack.store.insert("cli_agent_sessions", {
            key: cachedKey, device_id: pair.deviceId, engine: "claude", native_id: "00000000-0000-4000-8000-0000000000c1",
            config_dir: "/c", cwd: "/tmp/repo", title: "cached session", state: "idle", live_in: "nexbot",
            last_activity_at: ts, hidden: 0, first_seen_at: ts, updated_at: ts,
        });
        stack.store.insert("cli_agent_requests", {
            id: "req-keep-1", session_key: cachedKey, kind: "permission", tool: "Bash",
            summary_json: stack.store.encrypt(JSON.stringify({ summary: "ls" })),
            options_json: null, status: "pending", decided_by: null, decision_json: null,
            created_at: ts, expires_at: ts + 600_000,
        });
        let scanCalls = 0;
        let allowScanClean = false;
        const clientAccesses = [];
        const client = createClientNode(stack.nodeDir, randomBytes(32), () => { }, undefined, {
            autoConnect: false,
            fixtureMode: true,
            collector: { onFsAccess: (event) => clientAccesses.push(event) },
            cliAgents: {
                hc: new FakeHc(),
                claudeDirs: [stack.claudeDir],
                codexHomes: [stack.codexHome],
                discovery: {
                    coalesceMs: 0,
                    liveMs: 60_000,
                    historyMs: 60_000,
                    extraSources: [{
                            id: "agy",
                            scan: async () => {
                                scanCalls += 1;
                                if (!allowScanClean)
                                    throw new Error("transient disk EIO");
                            },
                            rows: () => [],
                        }],
                },
                resolveCli: async () => null,
                pluginDir: null,
                systemProxy: async () => ({}),
                housekeeping: false,
                sweepHerdrCores: false,
            },
        });
        cleanups.push(() => client.close());
        client.node.configure({ origin: stack.origin, token: pair.token, root: stack.root, exec: true });
        await until(() => scanCalls >= 1 && client.node.bridge?.isDiscoveryDegraded() === true, "degraded discovery reported");
        await new Promise((r) => setTimeout(r, 80));
        expect(stack.hub.invalidMessages).toBe(0);
        expect(stack.hub.isDeviceSyncing(pair.deviceId)).toBe(true);
        expect(stack.store.get("SELECT key FROM cli_agent_sessions WHERE key=?", cachedKey)).toBeTruthy();
        expect(stack.store.get("SELECT status FROM cli_agent_requests WHERE id='req-keep-1'")?.status).toBe("pending");
        allowScanClean = true;
        await until(() => client.node.connectionState === "synced" && stack.gateway.isDeviceSynced(pair.deviceId), "clean retry synced");
        expect(client.node.bridge?.isDiscoveryDegraded()).toBe(false);
        expect(stack.store.get("SELECT key FROM cli_agent_sessions WHERE key=?", cachedKey)).toBeUndefined();
        expect(stack.store.get("SELECT status FROM cli_agent_requests WHERE id='req-keep-1'")?.status).toBe("resolved");
    });
    it("never emits an empty full snapshot when reconnecting mid-initial-scan (S1.06)", async () => {
        const root = mkdtempSync(path.join(os.tmpdir(), "nex-bridge-midscan-"));
        const claudeDir = path.join(root, "claude");
        const codexHome = path.join(root, "codex");
        const bridgeDir = path.join(root, "bridge");
        for (const d of [claudeDir, codexHome, bridgeDir])
            mkdirSync(d, { recursive: true });
        cleanups.push(() => rmSync(root, { recursive: true, force: true }));
        let releaseSlowScan;
        let slowScanStarted = false;
        const bridge = new CliAgentBridge({
            dir: bridgeDir,
            hc: new FakeHc(),
            claudeDirs: [claudeDir],
            codexHomes: [codexHome],
            discovery: {
                coalesceMs: 0,
                liveMs: 60_000,
                historyMs: 60_000,
                extraSources: [{
                        id: "agy",
                        scan: async () => {
                            slowScanStarted = true;
                            await new Promise((resolve) => { releaseSlowScan = resolve; });
                        },
                        rows: () => [],
                    }],
            },
            resolveCli: async () => null,
            pluginDir: null,
            systemProxy: async () => ({}),
            housekeeping: false,
            sweepHerdrCores: false,
        });
        cleanups.push(() => bridge.detach());
        const link1Msgs = [];
        const link2Msgs = [];
        bridge.link({ json: (m) => { link1Msgs.push(m); return true; }, binary: () => true }, { syncRoundId: "r1" });
        await until(() => slowScanStarted, "initial slow scan started");
        bridge.unlink();
        bridge.link({ json: (m) => { link2Msgs.push(m); return true; }, binary: () => true }, { syncRoundId: "r2" });
        await new Promise((r) => setTimeout(r, 40));
        expect(link1Msgs.some((m) => m.type === "cli.sessions" && m.full === true)).toBe(false);
        expect(link2Msgs.some((m) => m.type === "cli.sessions" && m.full === true)).toBe(false);
        releaseSlowScan();
        await until(() => link2Msgs.some((m) => m.type === "cli.sessions" && m.full === true), "full emitted after scan finishes");
    });
    it("allows conflict-free reads after an unknown DCP write is reconciled while keeping write fence and anti-replay on both Core and Node (S1.07)", async () => {
        const stack = await startCoreStack();
        const pair = stack.gateway.pair("Unknown Read Machine");
        const coreId = String(stack.store.get("SELECT core_id FROM workspaces").core_id);
        const bindingId = `${coreId}:${pair.deviceId}`;
        const ts = now() - 5000;
        const fixture = ensureTaskFixture(stack.store, pair.deviceId, ts - 100);
        const { callId: unknownWriteId, row: unknownWriteRow, canonicalEnvelope, argumentHash } = makeToolCallRow(stack.store, fixture, pair.deviceId, "device.exec", { command: "echo uncertain" }, "unknown", ts);
        stack.store.insert("device_calls", {
            id: unknownWriteId, ...stack.store.scope(), bot_id: fixture.botId, device_id: pair.deviceId,
            grant_id: fixture.grantId, local_grant_id: "shared", grant_version: 1, local_policy_version: 1,
            status: "unknown", delivery_count: 1, lease_seq: 1,
            lease_issued_at: ts, lease_expires_at: ts + 30_000, deadline_at: ts + 120_000, created_at: ts,
        });
        const clientAccesses = [];
        const client = createClientNode(stack.nodeDir, randomBytes(32), () => { }, undefined, {
            autoConnect: false,
            fixtureMode: true,
            collector: { onFsAccess: (event) => clientAccesses.push(event) },
            cliAgents: {
                hc: new FakeHc(),
                claudeDirs: [stack.claudeDir],
                codexHomes: [stack.codexHome],
                discovery: { coalesceMs: 0 },
                resolveCli: async () => null,
                pluginDir: null,
                systemProxy: async () => ({}),
                housekeeping: false,
                sweepHerdrCores: false,
            },
        });
        cleanups.push(() => client.close());
        client.node.journal.prepare("INSERT INTO node_bindings VALUES(?,?,?,?,?,NULL,'active',?)").run(bindingId, coreId, pair.deviceId, stack.store.owner, stack.origin, ts);
        client.node.journal.prepare("INSERT INTO local_grants VALUES(?,'shared',1,?,?,'active',?)").run(bindingId, JSON.stringify({ info: true, read: true, exec: true, computer: false }), stack.root, ts);
        client.node.journal.prepare("INSERT INTO node_calls(binding_id,call_id,local_grant_id,local_policy_version,capability,arguments_json,canonical_envelope,argument_hash,status,lease_seq,lease_expires_at,deadline_at,received_at) VALUES(?,?,'shared',1,'device.exec',?,?,?,'unknown',1,?,?,?)").run(bindingId, unknownWriteId, JSON.stringify({ command: "echo uncertain" }), canonicalEnvelope, argumentHash, ts + 30_000, ts + 120_000, ts);
        client.node.configure({ origin: stack.origin, token: pair.token, root: stack.root, exec: true });
        await until(() => client.node.connectionState === "synced" && stack.gateway.isDeviceSynced(pair.deviceId), "unknown write reconciled & synced");
        await expect(stack.gateway.execute(unknownWriteRow, { command: "echo uncertain" })).rejects.toThrow("禁止重放");
        const { row: newWriteRow } = makeToolCallRow(stack.store, fixture, pair.deviceId, "device.exec", { command: "echo second" }, "executing", now());
        await expect(stack.gateway.execute(newWriteRow, { command: "echo second" })).rejects.toThrow("结果未知");
        const { row: readRow } = makeToolCallRow(stack.store, fixture, pair.deviceId, "device.info", {}, "executing", now());
        const readRes = (await stack.gateway.execute(readRow, {}));
        expect(readRes.hostname).toBeTruthy();
        expect(stack.store.get("SELECT status FROM device_calls WHERE id=?", unknownWriteId)?.status).toBe("unknown");
    });
    it("rejects malformed success receipts from batch completion, reconciles interrupted continue & conflicting in_flight without drift, and keeps collector.identity non-rebinding (S1.08 / S1.17)", async () => {
        expect(parseCliAgentsCapability(VALID_CLI_CAP)).not.toBeNull();
        const stack = await startCoreStack();
        const pair = stack.gateway.pair("CLI Reconcile Machine");
        const ts = now() - 5000;
        const opContinue = "op-interrupted-continue";
        const opInFlight = "op-cross-inflight";
        const opMalformed = "op-malformed-send";
        for (const [opId, op, offset] of [
            [opContinue, "continue", 1],
            [opInFlight, "send", 2],
            [opMalformed, "send", 3],
        ]) {
            stack.store.insert("cli_agent_ops", {
                id: opId, device_id: pair.deviceId, session_key: null, op,
                args_json: JSON.stringify({ ref: "claude:00000000-0000-4000-8000-0000000000d1" }),
                status: "unknown", error_code: "unknown", created_by: "user",
                created_at: ts + offset, finished_at: null,
            });
        }
        let onlineFired = 0;
        stack.hub.onDeviceOnline(() => { onlineFired += 1; });
        // Connection 1: drop mid-sync
        const ws1 = new WebSocket(`${stack.origin.replace(/^http/, "ws")}/dcp/v1/connect`, {
            headers: { Authorization: `Bearer ${pair.token}` },
        });
        cleanups.push(() => ws1.terminate());
        const ws1Msgs = [];
        ws1.on("message", (raw) => ws1Msgs.push(JSON.parse(raw.toString())));
        await new Promise((resolve) => ws1.once("open", resolve));
        ws1.send(JSON.stringify({
            type: "hello", policyVersion: 1, syncProtocol: 2, read: true, exec: true, computer: false, platform: "windows",
            identity: { hostname: "reconcile", os: "Windows_NT", release: "10", architecture: "x64", supported: ["device.info", "device.read", "device.list", "device.exec", "cli.agents"] },
            cliAgents: VALID_CLI_CAP,
        }));
        await until(() => ws1Msgs.some((m) => m.type === "cli.resync"), "ws1 received cli.resync");
        const round1 = String(ws1Msgs.find((m) => m.type === "bound").syncRoundId);
        expect(onlineFired).toBe(0);
        ws1.close();
        await until(() => !stack.gateway.sockets.has(pair.deviceId), "ws1 closed");
        // Connection 2: test malformed receipt rejection, stale unknown -> in_flight conflict cleanup, out-of-batch rejection, and valid settlement
        const ws2 = new WebSocket(`${stack.origin.replace(/^http/, "ws")}/dcp/v1/connect`, {
            headers: { Authorization: `Bearer ${pair.token}` },
        });
        cleanups.push(() => ws2.terminate());
        const ws2Msgs = [];
        ws2.on("message", (raw) => ws2Msgs.push(JSON.parse(raw.toString())));
        await new Promise((resolve) => ws2.once("open", resolve));
        ws2.send(JSON.stringify({
            type: "hello", policyVersion: 1, syncProtocol: 2, read: true, exec: true, computer: false, platform: "windows",
            identity: { hostname: "reconcile", os: "Windows_NT", release: "10", architecture: "x64", supported: ["device.info", "device.read", "device.list", "device.exec", "cli.agents"] },
            cliAgents: VALID_CLI_CAP,
        }));
        await until(() => ws2Msgs.some((m) => m.type === "cli.resync") && ws2Msgs.some((m) => m.type === "reconcile"), "ws2 received reconcile + cli.resync");
        const round2 = String(ws2Msgs.find((m) => m.type === "bound").syncRoundId);
        expect(round2).not.toBe(round1);
        const dcpMsg = ws2Msgs.find((m) => m.type === "reconcile");
        const cliMsg = ws2Msgs.find((m) => m.type === "cli.resync");
        ws2.send(JSON.stringify({ type: "dcp.sync.done", syncRoundId: round2, batchId: dcpMsg.batchId }));
        ws2.send(JSON.stringify({ type: "cli.sessions", full: true, upserts: [], removes: [], seq: 1 }));
        ws2.send(JSON.stringify({ type: "cli.sync.done", syncRoundId: round1 })); // stale round ignored
        // 1. Send malformed success for opMalformed (missing `turn` and `started`), interrupted unknown for opContinue,
        //    AND an earlier conflicting unknown reply for opInFlight (simulating stale flushed reply before in_flight!).
        ws2.send(JSON.stringify({ type: "cli.reply", opId: opMalformed, ok: true, result: { accepted: true } }));
        ws2.send(JSON.stringify({ type: "cli.reply", opId: opContinue, ok: false, error: { code: "unknown", message: "interrupted" } }));
        ws2.send(JSON.stringify({ type: "cli.reply", opId: opInFlight, ok: false, error: { code: "unknown", message: "stale timeout" } }));
        // Complete pass 1 -> Core rejects malformed opMalformed, records opContinue & opInFlight, and AUTOMATICALLY sends a bounded retry `cli.resync` ONLY for [opMalformed]!
        ws2.send(JSON.stringify({
            type: "cli.reconcile.page.done", syncRoundId: round2, batchId: cliMsg.batchId,
            missingOps: [{ opId: opInFlight, status: "unknown", reason: "in_flight" }],
        }));
        ws2.send(JSON.stringify({ type: "cli.sync.done", syncRoundId: round2 }));
        await until(() => ws2Msgs.filter((m) => m.type === "cli.resync").length === 2, "Core issued bounded retry cli.resync for malformed op");
        const retryCliMsg = ws2Msgs.filter((m) => m.type === "cli.resync")[1];
        expect(retryCliMsg.batchId).not.toBe(cliMsg.batchId);
        expect(retryCliMsg.reconcileOps).toEqual([opMalformed]);
        expect(ws2Msgs.some((m) => m.type === "synced")).toBe(false);
        expect(stack.store.get("SELECT status, error_code FROM cli_agent_ops WHERE id=?", opMalformed)).toEqual({
            status: "unknown", error_code: "invalid_result",
        });
        // 2. Out-of-batch opId in missingOps on the retry batch MUST BE REJECTED
        ws2.send(JSON.stringify({
            type: "cli.reconcile.page.done", syncRoundId: round2, batchId: retryCliMsg.batchId,
            missingOps: [{ opId: "op-not-in-batch", status: "unknown", reason: "missing_local_record" }],
        }));
        await new Promise((r) => setTimeout(r, 30));
        expect(ws2Msgs.some((m) => m.type === "synced")).toBe(false);
        // 3. Valid reply for opMalformed on the retry batch -> completes batch AND reaches synced!
        ws2.send(JSON.stringify({ type: "cli.reply", opId: opMalformed, ok: true, result: { turn: 1, started: true } }));
        ws2.send(JSON.stringify({ type: "cli.reconcile.page.done", syncRoundId: round2, batchId: retryCliMsg.batchId }));
        ws2.send(JSON.stringify({ type: "cli.sync.done", syncRoundId: round2 }));
        await until(() => ws2Msgs.some((m) => m.type === "synced"), "ws2 synced after retry valid reply");
        expect(onlineFired).toBe(1);
        // Verify DB & Hub consistency:
        // - opMalformed settled to succeeded
        expect(stack.store.get("SELECT status FROM cli_agent_ops WHERE id=?", opMalformed)?.status).toBe("succeeded");
        // - opContinue preserved as unknown/interrupted_local_record
        expect(stack.store.get("SELECT status, error_code FROM cli_agent_ops WHERE id=?", opContinue)).toEqual({
            status: "unknown", error_code: "interrupted_local_record",
        });
        expect(stack.hub.isOpReconciledUnknown(pair.deviceId, opContinue)).toBe(true);
        // - opInFlight cleared earlier stale reconciled-unknown mark: DB=`in_flight` AND `isOpReconciledUnknown===false`!
        expect(stack.store.get("SELECT status, error_code FROM cli_agent_ops WHERE id=?", opInFlight)).toEqual({
            status: "unknown", error_code: "in_flight",
        });
        expect(stack.hub.isOpReconciledUnknown(pair.deviceId, opInFlight)).toBe(false);
        // Late real reply settles opInFlight to succeeded!
        ws2.send(JSON.stringify({ type: "cli.reply", opId: opInFlight, ok: true, result: { turn: 2, started: true } }));
        await until(() => stack.store.get("SELECT status FROM cli_agent_ops WHERE id=?", opInFlight)?.status === "succeeded", "late in_flight settled");
        // 4. Bridge offline timed-out `start` does NOT flush stale timeout `unknown` on reconnect; reports explicit `in_flight`!
        const bridgeDir = mkdtempSync(path.join(os.tmpdir(), "nex-bridge-inflight-"));
        const workdir = path.join(bridgeDir, "work");
        const fakeHome = path.join(bridgeDir, "home");
        mkdirSync(workdir, { recursive: true });
        mkdirSync(fakeHome, { recursive: true });
        cleanups.push(() => rmSync(bridgeDir, { recursive: true, force: true }));
        let rejectSlowStart;
        const hc = new FakeHc();
        hc.run = () => new Promise((_, reject) => { rejectSlowStart = reject; });
        const bridge = new CliAgentBridge({
            dir: bridgeDir, hc, claudeDirs: [stack.claudeDir], codexHomes: [stack.codexHome],
            homedir: fakeHome, env: { PATH: process.env.PATH ?? "" },
            discovery: { coalesceMs: 0, liveMs: 60_000, historyMs: 60_000 },
            resolveCli: async (engine) => (engine === "claude" ? "/fake/bin/claude" : null),
            cliVersion: async () => "9.9.9", pluginDir: null, systemProxy: async () => ({}),
            housekeeping: false, sweepHerdrCores: false,
        });
        cleanups.push(() => bridge.detach());
        await bridge.prepare();
        bridge.link({ json: () => true, binary: () => true });
        bridge.handle({ type: "cli.op", opId: "offline-start-1", op: "start", args: { engine: "claude", cwd: workdir }, deadlineMs: 1350 });
        // Disconnect BEFORE start times out so timeout occurs offline!
        await new Promise((r) => setTimeout(r, 40));
        bridge.unlink();
        await new Promise((r) => setTimeout(r, 1150)); // start timed out offline -> in `lateInflight`, NOT cached as stale unknown!
        const reconnectMsgs = [];
        bridge.link({ json: (m) => { reconnectMsgs.push(m); return true; }, binary: () => true }, { syncRoundId: "r-inf" });
        // No stale `unknown` cli.reply flushed for offline-start-1!
        expect(reconnectMsgs.some((m) => m.type === "cli.reply" && m.opId === "offline-start-1")).toBe(false);
        bridge.handle({ type: "cli.resync", syncRoundId: "r-inf", batchId: "b-inf", hasMore: false, reconcileOps: ["offline-start-1"] });
        const pageDone = reconnectMsgs.find((m) => m.type === "cli.reconcile.page.done");
        expect(pageDone.missingOps).toEqual([{ opId: "offline-start-1", status: "unknown", reason: "in_flight" }]);
        // Now late start finishes -> real reply delivered!
        rejectSlowStart(Object.assign(new Error("spawn failed"), { kind: "spawn_failed" }));
        await until(() => reconnectMsgs.some((m) => m.type === "cli.reply" && m.opId === "offline-start-1"), "late final outcome delivered");
        // 5. Standalone `collector.identity` updates DB grant WITHOUT re-sending `bound`
        const boundCountBefore = ws2Msgs.filter((m) => m.type === "bound").length;
        ws2.send(JSON.stringify({ type: "collector.identity", tokendanceInstallationId: "ins_stage1test1234", collectorOwner: "nexbot" }));
        await until(() => {
            const grant = stack.store.get("SELECT scope_json FROM device_local_grants WHERE device_id=? AND local_grant_id='shared'", pair.deviceId);
            const parsed = grant ? JSON.parse(String(grant.scope_json)) : null;
            return parsed?.identity?.tokendanceInstallationId === "ins_stage1test1234";
        }, "collector identity persisted");
        expect(ws2Msgs.filter((m) => m.type === "bound").length).toBe(boundCountBefore);
        expect(onlineFired).toBe(1);
    });
    it("reconciles a real persisted unconfirmed Codex send and legacy unrouted op across terminal exit (stopped), daemon takeover, and session removal without false settlement (S1.08)", async () => {
        const stack = await startCoreStack();
        const workbench = new CliAgentWorkbench(stack.hub, stack.store);
        cleanups.push(() => workbench.close());
        const pair = stack.gateway.pair("Codex Unconfirmed Machine");
        const ts = now() - 5000;
        const codexNativeId = "00000000-0000-4000-8000-0000000000e1";
        const codexNativeQueueId = "00000000-0000-4000-8000-0000000000e3";
        const claudeNativeId = "00000000-0000-4000-8000-0000000000e2";
        const claudeRef = `claude:${claudeNativeId}`;
        const claudeKey = cliKey(pair.deviceId, claudeRef);
        const opPersistMalformed = "op-persist-malformed-1";
        const opLegacyCodex = "op-legacy-codex-unconfirmed-1";
        const wbCodexId = id();
        const outboxCodexId = id();
        const outboxLegacyCodexId = id();
        const workdir = path.join(stack.root, "work-s108");
        const fakeHome = path.join(stack.root, "home-s108");
        mkdirSync(workdir, { recursive: true });
        mkdirSync(fakeHome, { recursive: true });
        const opSettledEvents = [];
        stack.hub.onOpSettled((ev) => opSettledEvents.push(ev));
        // Real DeviceNode + CliAgentBridge + FakeHc: deterministically force `cli.sessions(full: true)` to be processed
        // BEFORE Core sends `cli.resync` on reconnect rounds so `stopped` / `daemon` takeover / removed-session ordering is guaranteed!
        const hc = new FakeHc();
        const FAKE_CREATE_TIME = "133800000000000000";
        const daemonLoadedThreads = new Set();
        const resyncBatches = [];
        let holdCliResyncUntilFullSessions = false;
        let beforeFlushHeldResync = null;
        let codexRolloutFile = "";
        let codexThreadSeq = 0;
        let allowNativeQueue = false;
        const origConnect = stack.gateway.connect.bind(stack.gateway);
        stack.gateway.connect = (deviceId, ws) => {
            const origSend = ws.send.bind(ws);
            let fullSessionsSeen = !holdCliResyncUntilFullSessions;
            const heldResyncFrames = [];
            ws.send = ((data, ...rest) => {
                if (typeof data === "string") {
                    try {
                        const parsed = JSON.parse(data);
                        if (parsed.type === "cli.resync") {
                            resyncBatches.push(parsed);
                            if (!fullSessionsSeen) {
                                heldResyncFrames.push({ data, rest });
                                return;
                            }
                        }
                    }
                    catch { /* ignore */ }
                }
                return origSend(data, ...rest);
            });
            origConnect(deviceId, ws);
            // Registered AFTER `origConnect` so Core's `hub.onSessions` has already committed to SQLite before releasing `cli.resync`!
            // Keep `beforeFlushHeldResync` OUTSIDE the JSON parse try/catch so preparation errors are never swallowed!
            ws.on("message", (raw, isBinary) => {
                if (isBinary || fullSessionsSeen)
                    return;
                let parsed;
                try {
                    parsed = JSON.parse(raw.toString());
                }
                catch {
                    return;
                }
                if (parsed.type === "cli.sessions" && parsed.full === true) {
                    fullSessionsSeen = true;
                    const hook = beforeFlushHeldResync;
                    beforeFlushHeldResync = null;
                    hook?.();
                    for (const frame of heldResyncFrames.splice(0)) {
                        origSend(frame.data, ...frame.rest);
                    }
                }
            });
        };
        const client = createClientNode(stack.nodeDir, randomBytes(32), () => { }, undefined, {
            autoConnect: false,
            fixtureMode: true,
            connection: { reconnectBaseMs: 220, reconnectMaxMs: 260 },
            cliAgents: {
                hc,
                claudeDirs: [stack.claudeDir],
                codexHomes: [stack.codexHome],
                homedir: fakeHome,
                env: { CODEX_HOME: stack.codexHome, PATH: process.env.PATH ?? "" },
                discovery: {
                    codex: { writer: () => "no" },
                    codexDaemon: {
                        threads: () => daemonLoadedThreads,
                        refresh: async () => { },
                    },
                    coalesceMs: 0,
                    liveMs: 40,
                    historyMs: 60,
                },
                resolveCli: async (engine) => (engine === "claude" || engine === "codex" ? path.resolve("/fake/bin", engine) : null),
                cliVersion: async () => "codex-cli 0.172.0",
                codexHasNoDaemonFlag: async () => true,
                codexInputReadyMs: 1200,
                codexReceiptMs: 100,
                managedCodexQueue: async (_target, check) => {
                    if (!allowNativeQueue)
                        return false;
                    await check();
                    return true;
                },
                prepareCodexThread: async ({ cwd }) => {
                    const nativeId = codexThreadSeq++ === 0 ? codexNativeId : codexNativeQueueId;
                    const day = new Date();
                    const folder = path.join(stack.codexHome, "sessions", String(day.getUTCFullYear()), String(day.getUTCMonth() + 1).padStart(2, "0"), String(day.getUTCDate()).padStart(2, "0"));
                    mkdirSync(folder, { recursive: true });
                    const at = day.toISOString();
                    const file = path.join(folder, `rollout-2026-11-15T10-00-00-${nativeId}.jsonl`);
                    writeFileSync(file, [
                        JSON.stringify({ timestamp: at, type: "session_meta", payload: { id: nativeId, cwd, originator: "codex_cli_rs", source: "cli", cli_version: "0.172.0" } }),
                        JSON.stringify({ timestamp: at, type: "event_msg", payload: { type: "user_message", message: "hello codex" } }),
                    ].join("\n") + "\n", "utf8");
                    if (nativeId === codexNativeId)
                        codexRolloutFile = file;
                    return nativeId;
                },
                rowWaitMs: 500,
                settleMs: 100,
                pluginDir: null,
                systemProxy: async () => ({}),
                housekeeping: false,
                sweepHerdrCores: false,
                readProcessCreateTime: async (pid) => Array.from(hc.terminals.values()).some((t) => t.pid === pid && t.state === "live") ? FAKE_CREATE_TIME : null,
                endProcess: async (pid) => hc.killPid(pid),
            },
        });
        cleanups.push(() => client.close());
        client.node.configure({ origin: stack.origin, token: pair.token, root: stack.root, exec: true });
        await until(() => client.node.connectionState === "synced" && stack.gateway.isDeviceSynced(pair.deviceId), "initial synced");
        expect(client.node.getConnectionDiagnostics().connectionGeneration).toBe(1);
        // 1. Start a real live owned Codex terminal and drive a real unconfirmed send through Workbench -> Hub -> Bridge -> FakeHc!
        const startedCodex = await stack.hub.op("user", pair.deviceId, null, "start", { engine: "codex", cwd: workdir });
        const codexRef = startedCodex.ref;
        const codexKey = cliKey(pair.deviceId, codexRef);
        const fakeCodexTerm = hc.terminals.get(startedCodex.terminal);
        fakeCodexTerm.status = { state: "idle", app: "codex" };
        fakeCodexTerm.screen = "› Ask Codex to do anything\n  GPT-6.2 · work ·\n  1234abcd\n  ? for shortcuts";
        await until(() => stack.hub.session(codexKey)?.liveIn === "nexbot", "codex session reported liveIn=nexbot");
        const promptBody = "already submitted once";
        stack.store.transaction(() => {
            stack.store.insert("cli_agent_workbench", {
                id: wbCodexId, session_key: codexKey, device_id: pair.deviceId, engine: "codex", cwd: workdir,
                kind: "main", title: "wb-codex", archived: 0, version: 1, created_at: ts, updated_at: ts,
            });
            stack.store.insert("cli_agent_queue_state", {
                workbench_id: wbCodexId, session_key: codexKey, paused: 0, pause_reason: null, next_seq: 3, updated_at: ts,
            });
            stack.store.insert("cli_agent_outbox", {
                id: outboxCodexId, workbench_id: wbCodexId, session_key: codexKey, seq: 1,
                client_message_id: `cm-${outboxCodexId}`, request_id: `req-${outboxCodexId}`,
                body: stack.store.encrypt(JSON.stringify({ text: promptBody })),
                revises_message_id: null, delivery: "queue", status: "pending", error_code: null,
                op_id: null, version: 1, created_at: ts, updated_at: ts,
            });
        });
        workbench.pump(wbCodexId);
        await until(() => stack.store.get("SELECT status FROM cli_agent_outbox WHERE id=?", outboxCodexId)?.status === "uncertain", "real Codex unconfirmed send persisted & paused outbox as uncertain");
        const outboxBeforeReconnect = stack.store.get("SELECT status, version, op_id FROM cli_agent_outbox WHERE id=?", outboxCodexId);
        const opCodexUnconfirmed = String(outboxBeforeReconnect.op_id);
        expect(opCodexUnconfirmed).toBeTruthy();
        expect(fakeCodexTerm.sent.map((s) => s.text)).toEqual([promptBody]);
        expect(opSettledEvents).toHaveLength(0);
        // Directly assert persisted dispatch-time route metadata in `args_json` AND confirm plaintext message body is redacted!
        const savedArgsRaw = String(stack.store.get("SELECT args_json FROM cli_agent_ops WHERE id=?", opCodexUnconfirmed)?.args_json ?? "");
        expect(savedArgsRaw).not.toContain(promptBody);
        expect(JSON.parse(savedArgsRaw)).toEqual({
            ref: codexRef,
            length: promptBody.length,
            sendVia: "terminal",
            liveIn: "nexbot",
        });
        // Seed: (a) a legacy pre-upgrade Codex op with ONLY `{ ref, length }` (NO `sendVia`/`liveIn`) + uncertain outbox entry +
        //           identical persisted unconfirmed receipt in Bridge; AND
        //       (b) a persistently corrupt receipt on another op (exercises Core bounded 1-retry + fail-closed degradation).
        stack.store.transaction(() => {
            stack.store.insert("cli_agent_ops", {
                id: opLegacyCodex, device_id: pair.deviceId, session_key: codexKey, op: "send",
                args_json: JSON.stringify({ ref: codexRef, length: promptBody.length }),
                status: "unknown", error_code: "unknown", created_by: "workbench", created_at: ts + 1, finished_at: null,
            });
            stack.store.insert("cli_agent_outbox", {
                id: outboxLegacyCodexId, workbench_id: wbCodexId, session_key: codexKey, seq: 2,
                client_message_id: `cm-${outboxLegacyCodexId}`, request_id: `req-${outboxLegacyCodexId}`,
                body: stack.store.encrypt(JSON.stringify({ text: "legacy pre-upgrade prompt" })),
                revises_message_id: null, delivery: "queue", status: "uncertain", error_code: null,
                op_id: opLegacyCodex, version: 2, created_at: ts + 1, updated_at: ts + 1,
            });
            stack.store.insert("cli_agent_ops", {
                id: opPersistMalformed, device_id: pair.deviceId, session_key: claudeKey, op: "send",
                args_json: JSON.stringify({ ref: claudeRef, length: 5 }),
                status: "unknown", error_code: "unknown", created_by: "user", created_at: ts + 2, finished_at: null,
            });
        });
        const outboxLegacyBeforeReconnect = stack.store.get("SELECT status, version, op_id FROM cli_agent_outbox WHERE id=?", outboxLegacyCodexId);
        const bridgeInternals = client.node.bridge;
        bridgeInternals.store.beginOp(opLegacyCodex, "send");
        bridgeInternals.store.finishOp(opLegacyCodex, { ok: true, result: { turn: 0, started: false, delivery: "unconfirmed" } });
        bridgeInternals.store.beginOp(opPersistMalformed, "send");
        bridgeInternals.store.finishOp(opPersistMalformed, { ok: true, result: { accepted: true } });
        // 2. Sub-case A (Disconnect -> terminal exits OFFLINE -> reconnect `cli.sessions(full: true)` arrives FIRST reporting `stopped` / no liveIn / no sendVia -> THEN `cli.resync` reconciles!):
        holdCliResyncUntilFullSessions = true;
        resyncBatches.length = 0;
        stack.gateway.sockets.get(pair.deviceId)?.terminate();
        await until(() => !stack.gateway.sockets.has(pair.deviceId) && client.node.connectionState === "disconnected", "disconnected before offline terminal exit");
        hc.exit(startedCodex.terminal, 0);
        await bridgeInternals.discovery.refresh({ flush: true });
        await until(() => client.node.getConnectionDiagnostics().connectionGeneration === 2 && client.node.connectionState === "synced" && stack.gateway.isDeviceSynced(pair.deviceId), "gen 2 synced after stopped list preceded reconcile");
        expect(stack.hub.session(codexKey)?.state).toBe("stopped");
        expect(stack.hub.session(codexKey)?.liveIn).toBeUndefined();
        expect(stack.hub.session(codexKey)?.sendVia).toBeUndefined();
        expect(resyncBatches).toHaveLength(2);
        expect(resyncBatches[1]?.reconcileOps).toEqual([opPersistMalformed]);
        for (const [opId, outboxId, snap] of [
            [opCodexUnconfirmed, outboxCodexId, outboxBeforeReconnect],
            [opLegacyCodex, outboxLegacyCodexId, outboxLegacyBeforeReconnect],
        ]) {
            expect(stack.store.get("SELECT status, error_code FROM cli_agent_ops WHERE id=?", opId)).toEqual({
                status: "unknown", error_code: "interrupted_local_record",
            });
            expect(stack.hub.isOpReconciledUnknown(pair.deviceId, opId)).toBe(true);
            expect(stack.store.get("SELECT status, version, op_id FROM cli_agent_outbox WHERE id=?", outboxId)).toEqual(snap);
        }
        expect(stack.store.get("SELECT paused, pause_reason FROM cli_agent_queue_state WHERE workbench_id=?", wbCodexId)).toEqual({
            paused: 1, pause_reason: "uncertain",
        });
        expect(opSettledEvents).toHaveLength(0);
        expect(fakeCodexTerm.sent.map((s) => s.text)).toEqual([promptBody]);
        expect(stack.store.get("SELECT status, error_code FROM cli_agent_ops WHERE id=?", opPersistMalformed)).toEqual({
            status: "unknown", error_code: "invalid_result",
        });
        expect(stack.hub.isOpReconciledUnknown(pair.deviceId, opPersistMalformed)).toBe(true);
        // Other sessions on the SAME device work normally after gen 2 synced!
        const startedSibling1 = await stack.hub.op("user", pair.deviceId, null, "start", { engine: "claude", cwd: workdir });
        expect(startedSibling1.ref).toMatch(/^claude:/);
        // 3. Sub-case B (Shared Codex daemon takes over the EXACT SAME thread offline -> reconnect `cli.sessions(full: true)` FIRST
        //    switches `codexKey` to `sendVia="daemon", state="idle", liveIn=undefined` -> THEN `cli.resync` reconciles BOTH
        //    `opCodexUnconfirmed` and legacy `opLegacyCodex` — NEITHER may settle to `succeeded` from the new daemon route!):
        let preFlushDaemonVerified = false;
        beforeFlushHeldResync = () => {
            const s = stack.hub.session(codexKey);
            if (s?.sendVia !== "daemon" || s?.liveIn !== undefined || s?.state !== "idle") {
                throw new Error(`expected daemon takeover before cli.resync, got ${JSON.stringify(s)}`);
            }
            preFlushDaemonVerified = true;
        };
        stack.gateway.sockets.get(pair.deviceId)?.terminate();
        await until(() => !stack.gateway.sockets.has(pair.deviceId) && client.node.connectionState === "disconnected", "disconnected before daemon takeover");
        daemonLoadedThreads.add(codexNativeId);
        await bridgeInternals.discovery.refresh({ flush: true });
        await until(() => client.node.getConnectionDiagnostics().connectionGeneration === 3 && client.node.connectionState === "synced" && stack.gateway.isDeviceSynced(pair.deviceId), "gen 3 synced after daemon takeover preceded reconcile");
        expect(preFlushDaemonVerified).toBe(true);
        expect(stack.hub.session(codexKey)?.sendVia).toBe("daemon");
        expect(stack.hub.session(codexKey)?.liveIn).toBeUndefined();
        for (const [opId, outboxId, snap] of [
            [opCodexUnconfirmed, outboxCodexId, outboxBeforeReconnect],
            [opLegacyCodex, outboxLegacyCodexId, outboxLegacyBeforeReconnect],
        ]) {
            expect(stack.store.get("SELECT status, error_code FROM cli_agent_ops WHERE id=?", opId)).toEqual({
                status: "unknown", error_code: "interrupted_local_record",
            });
            expect(stack.hub.isOpReconciledUnknown(pair.deviceId, opId)).toBe(true);
            expect(stack.store.get("SELECT status, version, op_id FROM cli_agent_outbox WHERE id=?", outboxId)).toEqual(snap);
        }
        expect(opSettledEvents).toHaveLength(0);
        expect(fakeCodexTerm.sent.map((s) => s.text)).toEqual([promptBody]);
        // 4. Sub-case C (Disconnect -> rollout deleted OFFLINE & session row completely removed BEFORE `cli.resync` reconciles on gen 4):
        let preFlushDeletedVerified = false;
        beforeFlushHeldResync = () => {
            stack.store.run("DELETE FROM cli_agent_sessions WHERE key=?", codexKey);
            if (stack.store.get("SELECT key FROM cli_agent_sessions WHERE key=?", codexKey) !== undefined || stack.hub.session(codexKey) !== null) {
                throw new Error("expected session deletion precondition before cli.resync");
            }
            preFlushDeletedVerified = true;
        };
        stack.gateway.sockets.get(pair.deviceId)?.terminate();
        await until(() => !stack.gateway.sockets.has(pair.deviceId) && client.node.connectionState === "disconnected", "disconnected before offline session removal");
        daemonLoadedThreads.clear();
        rmSync(codexRolloutFile, { force: true });
        await bridgeInternals.discovery.refresh({ flush: true });
        await until(() => client.node.getConnectionDiagnostics().connectionGeneration === 4 && client.node.connectionState === "synced" && stack.gateway.isDeviceSynced(pair.deviceId), "gen 4 synced after session deletion preceded reconcile");
        expect(preFlushDeletedVerified).toBe(true);
        expect(stack.store.get("SELECT key FROM cli_agent_sessions WHERE key=?", codexKey)).toBeUndefined();
        expect(stack.hub.session(codexKey)).toBeNull();
        for (const [opId, outboxId, snap] of [
            [opCodexUnconfirmed, outboxCodexId, outboxBeforeReconnect],
            [opLegacyCodex, outboxLegacyCodexId, outboxLegacyBeforeReconnect],
        ]) {
            expect(stack.store.get("SELECT status, error_code FROM cli_agent_ops WHERE id=?", opId)).toEqual({
                status: "unknown", error_code: "interrupted_local_record",
            });
            expect(stack.hub.isOpReconciledUnknown(pair.deviceId, opId)).toBe(true);
            expect(stack.store.get("SELECT status, version, op_id FROM cli_agent_outbox WHERE id=?", outboxId)).toEqual(snap);
        }
        expect(stack.store.get("SELECT paused, pause_reason FROM cli_agent_queue_state WHERE workbench_id=?", wbCodexId)).toEqual({
            paused: 1, pause_reason: "uncertain",
        });
        expect(opSettledEvents).toHaveLength(0);
        expect(fakeCodexTerm.sent.map((s) => s.text)).toEqual([promptBody]);
        // Sibling session remains usable after gen 4 synced!
        const startedSibling2 = await stack.hub.op("user", pair.deviceId, null, "start", { engine: "claude", cwd: workdir });
        expect(startedSibling2.ref).toMatch(/^claude:/);
        // 5. Genuine late confirmed replies settle BOTH opCodexUnconfirmed and opLegacyCodex strictly ONCE (zero extra writes)!
        client.node.socket?.send(JSON.stringify({
            type: "cli.reply",
            opId: opCodexUnconfirmed,
            ok: true,
            result: { turn: 1, started: true, delivery: "confirmed" },
        }));
        await until(() => stack.store.get("SELECT status FROM cli_agent_ops WHERE id=?", opCodexUnconfirmed)?.status === "succeeded" &&
            stack.store.get("SELECT status FROM cli_agent_outbox WHERE id=?", outboxCodexId)?.status === "confirmed", "late confirmed Codex reply settled op & outbox");
        expect(stack.hub.isOpReconciledUnknown(pair.deviceId, opCodexUnconfirmed)).toBe(false);
        expect(opSettledEvents).toHaveLength(1);
        client.node.socket?.send(JSON.stringify({
            type: "cli.reply",
            opId: opLegacyCodex,
            ok: true,
            result: { turn: 1, started: true, delivery: "confirmed" },
        }));
        await until(() => stack.store.get("SELECT status FROM cli_agent_ops WHERE id=?", opLegacyCodex)?.status === "succeeded" &&
            stack.store.get("SELECT status FROM cli_agent_outbox WHERE id=?", outboxLegacyCodexId)?.status === "confirmed", "late confirmed legacy Codex reply settled op & outbox");
        expect(stack.hub.isOpReconciledUnknown(pair.deviceId, opLegacyCodex)).toBe(false);
        expect(opSettledEvents).toHaveLength(2);
        expect(fakeCodexTerm.sent.map((s) => s.text)).toEqual([promptBody]);
        // 6. Preserve native queue acceptance semantics (`delivery="unconfirmed", nativeQueued=true` settles to `succeeded`)!
        allowNativeQueue = true;
        const startedNativeQueueCodex = await stack.hub.op("user", pair.deviceId, null, "start", { engine: "codex", cwd: workdir });
        const nativeQueueKey = cliKey(pair.deviceId, startedNativeQueueCodex.ref);
        await until(() => stack.hub.session(nativeQueueKey)?.liveIn === "nexbot", "native-queue codex listed");
        const queuedReply = await stack.hub.opTracked("user", pair.deviceId, nativeQueueKey, "send", {
            ref: startedNativeQueueCodex.ref,
            text: "queued via native queue",
        });
        expect(queuedReply.result).toMatchObject({ delivery: "unconfirmed", nativeQueued: true, started: false });
        expect(stack.store.get("SELECT status FROM cli_agent_ops WHERE id=?", queuedReply.opId)?.status).toBe("succeeded");
    });
    it("keeps legacy v1 handshake for old clients, old Core, and new Core + non-CLI nodes without requiring new sync acks (S1.17 / S1.18)", async () => {
        expect(parseCliAgentsCapability(VALID_CLI_CAP)).not.toBeNull();
        const stack = await startCoreStack();
        // 1. Old client (valid CLI cap, no syncProtocol) -> new Core
        const pairLegacyClient = stack.gateway.pair("Legacy Client");
        let legacyOnline = 0;
        stack.hub.onDeviceOnline((devId) => { if (devId === pairLegacyClient.deviceId)
            legacyOnline += 1; });
        const wsLegacy = new WebSocket(`${stack.origin.replace(/^http/, "ws")}/dcp/v1/connect`, {
            headers: { Authorization: `Bearer ${pairLegacyClient.token}` },
        });
        cleanups.push(() => wsLegacy.terminate());
        const legacyMsgs = [];
        wsLegacy.on("message", (raw) => legacyMsgs.push(JSON.parse(raw.toString())));
        await new Promise((resolve) => wsLegacy.once("open", resolve));
        wsLegacy.send(JSON.stringify({
            type: "hello", policyVersion: 1, read: true, exec: true, computer: false, platform: "windows",
            identity: { hostname: "legacy", os: "Windows_NT", release: "10", architecture: "x64", supported: ["device.info", "device.read", "device.list", "device.exec", "cli.agents"] },
            cliAgents: VALID_CLI_CAP,
        }));
        await until(() => legacyMsgs.some((m) => m.type === "bound"), "legacy client bound");
        expect(legacyMsgs.find((m) => m.type === "bound")?.syncProtocol).toBeUndefined();
        expect(stack.gateway.isDeviceSynced(pairLegacyClient.deviceId)).toBe(true);
        expect(legacyOnline).toBe(1);
        // 2. Non-CLI DeviceNode -> new Core
        const pairNoCli = stack.gateway.pair("No-CLI Node");
        const noCliDir = mkdtempSync(path.join(os.tmpdir(), "nex-nocli-node-"));
        cleanups.push(() => rmSync(noCliDir, { recursive: true, force: true }));
        const noCliClient = createClientNode(noCliDir, randomBytes(32), () => { }, undefined, { autoConnect: false, fixtureMode: true });
        cleanups.push(() => noCliClient.close());
        noCliClient.node.configure({ origin: stack.origin, token: pairNoCli.token, root: stack.root, exec: true });
        await until(() => noCliClient.node.connectionState === "synced" && noCliClient.node.status === "已连接", "non-CLI node synced on v1");
        expect(noCliClient.node.getConnectionDiagnostics().syncProtocol).toBe(1);
        expect(stack.gateway.isDeviceSynced(pairNoCli.deviceId)).toBe(true);
        // 3. New CLI-capable DeviceNode -> old Core
        const legacyServer = http.createServer();
        const wss = new WebSocketServer({ noServer: true });
        legacyServer.on("upgrade", (req, sock, head) => {
            wss.handleUpgrade(req, sock, head, (ws) => {
                ws.on("message", (raw) => {
                    const msg = JSON.parse(raw.toString());
                    if (msg.type === "hello") {
                        ws.send(JSON.stringify({ type: "bound", coreId: "legacy-core", deviceId: "legacy-dev", ownerId: "owner-1" }));
                    }
                });
            });
        });
        await new Promise((resolve) => legacyServer.listen(0, "127.0.0.1", resolve));
        const legacyPort = legacyServer.address().port;
        cleanups.push(async () => {
            for (const s of wss.clients)
                s.terminate();
            wss.close();
            await new Promise((resolve) => legacyServer.close(() => resolve()));
        });
        const nodeDir = mkdtempSync(path.join(os.tmpdir(), "nex-legacy-core-node-"));
        cleanups.push(() => rmSync(nodeDir, { recursive: true, force: true }));
        const client = createClientNode(nodeDir, randomBytes(32), () => { }, undefined, {
            autoConnect: false,
            fixtureMode: true,
            cliAgents: {
                hc: new FakeHc(),
                claudeDirs: [stack.claudeDir],
                codexHomes: [stack.codexHome],
                discovery: { coalesceMs: 0 },
                resolveCli: async () => null,
                pluginDir: null,
                systemProxy: async () => ({}),
                housekeeping: false,
                sweepHerdrCores: false,
            },
        });
        cleanups.push(() => client.close());
        client.node.configure({ origin: `http://127.0.0.1:${legacyPort}`, token: "tok", root: "", exec: true });
        await until(() => client.node.connectionState === "synced" && client.node.status === "已连接", "CLI node synced on legacy Core");
        expect(client.node.getConnectionDiagnostics().syncProtocol).toBe(1);
    });
    it("runs downlink-idle active probe on half-open sockets, ignores stale-generation/wrong-probeId pongs, and reconnects (F04 / R2.04)", async () => {
        let connCount = 0;
        const receivedPingPayloads = [];
        const activeSockets = new Set();
        const server = http.createServer();
        const wss = new WebSocketServer({ noServer: true, autoPong: false });
        server.on("upgrade", (req, sock, head) => {
            wss.handleUpgrade(req, sock, head, (ws) => {
                const myConn = ++connCount;
                activeSockets.add(ws);
                ws.on("close", () => activeSockets.delete(ws));
                ws.on("message", (raw) => {
                    const msg = JSON.parse(raw.toString());
                    if (msg.type === "hello") {
                        expect(parseCliAgentsCapability(msg.cliAgents)).not.toBeNull();
                        ws.send(JSON.stringify({ type: "bound", coreId: "core-idle", deviceId: "dev-idle", ownerId: "owner-1", syncProtocol: 2, syncRoundId: `round-${myConn}` }));
                    }
                });
                ws.on("ping", (data) => {
                    const payload = data.toString("utf8");
                    receivedPingPayloads.push({ conn: myConn, payload });
                    if (myConn === 1) {
                        const parsed = JSON.parse(payload);
                        ws.pong(Buffer.from(JSON.stringify({ g: parsed.g - 1, p: parsed.p }), "utf8"));
                        ws.pong(Buffer.from(JSON.stringify({ g: parsed.g, p: "wrong-probe" }), "utf8"));
                        return;
                    }
                    ws.pong(data);
                });
            });
        });
        await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
        const port = server.address().port;
        cleanups.push(async () => {
            for (const s of activeSockets)
                s.terminate();
            wss.close();
            await new Promise((resolve) => server.close(() => resolve()));
        });
        const root = mkdtempSync(path.join(os.tmpdir(), "nex-idle-probe-"));
        const claudeDir = path.join(root, "claude");
        const codexHome = path.join(root, "codex");
        mkdirSync(claudeDir, { recursive: true });
        mkdirSync(codexHome, { recursive: true });
        cleanups.push(() => rmSync(root, { recursive: true, force: true }));
        const client = createClientNode(path.join(root, "node"), randomBytes(32), () => { }, undefined, {
            autoConnect: false,
            fixtureMode: true,
            connection: { idleProbeMs: 70, probeTimeoutMs: 110, reconnectBaseMs: 30, reconnectMaxMs: 60 },
            cliAgents: {
                hc: new FakeHc(), claudeDirs: [claudeDir], codexHomes: [codexHome],
                discovery: { coalesceMs: 0, liveMs: 60_000, historyMs: 60_000 },
                resolveCli: async () => null, pluginDir: null, systemProxy: async () => ({}),
                housekeeping: false, sweepHerdrCores: false,
            },
        });
        cleanups.push(() => client.close());
        client.node.configure({ origin: `http://127.0.0.1:${port}`, token: "tok", root: "", exec: true });
        await until(() => receivedPingPayloads.some((p) => p.conn === 1), "idle probe fired on conn 1");
        await until(() => connCount >= 2 && client.node.connectionState === "bound", "reconnected to conn 2 after stale pongs ignored");
        expect(client.node.getConnectionDiagnostics().connectionGeneration).toBeGreaterThanOrEqual(2);
    });
    it("coalesces duplicate wakes deterministically (idleProbeMs=0), preserves boundAt across mid-sync wake, separates netToBoundMs from connect attempts, and records exact 3-stage timings (S1.14 / S1.15 / R2.04)", async () => {
        let fakeNow = 10_000;
        let connCount = 0;
        let mode = "healthy_synced";
        const receivedPingPayloads = [];
        const activeSockets = new Set();
        const syncTriggers = [];
        let pongsEchoed = 0;
        const server = http.createServer();
        const wss = new WebSocketServer({ noServer: true, autoPong: false });
        server.on("upgrade", (req, sock, head) => {
            if (mode === "reject_offline") {
                connCount += 1;
                sock.write("HTTP/1.1 503 Service Unavailable\r\n\r\n");
                sock.destroy();
                return;
            }
            wss.handleUpgrade(req, sock, head, (ws) => {
                const myConn = ++connCount;
                activeSockets.add(ws);
                ws.on("close", () => activeSockets.delete(ws));
                ws.on("message", (raw) => {
                    const msg = JSON.parse(raw.toString());
                    if (msg.type === "hello") {
                        const roundId = `round-${myConn}`;
                        fakeNow += 150;
                        ws.send(JSON.stringify({ type: "bound", coreId: "core-wake", deviceId: "dev-wake", ownerId: "owner-1", syncProtocol: 2, syncRoundId: roundId }));
                        ws.send(JSON.stringify({ type: "reconcile", syncRoundId: roundId, batchId: `b-${myConn}`, hasMore: false, calls: [] }));
                        ws.send(JSON.stringify({ type: "cli.resync", syncRoundId: roundId, batchId: `cb-${myConn}`, hasMore: false }));
                    }
                    else if (msg.type === "cli.sync.done") {
                        const roundId = String(msg.syncRoundId);
                        syncTriggers.push(() => {
                            fakeNow += 80;
                            ws.send(JSON.stringify({ type: "synced", syncRoundId: roundId }));
                        });
                    }
                });
                ws.on("ping", (data) => {
                    receivedPingPayloads.push({ conn: myConn, payload: data.toString("utf8") });
                    ws.pong(data);
                    pongsEchoed += 1;
                });
            });
        });
        await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
        const port = server.address().port;
        cleanups.push(async () => {
            for (const s of activeSockets)
                s.terminate();
            wss.close();
            await new Promise((resolve) => server.close(() => resolve()));
        });
        const root = mkdtempSync(path.join(os.tmpdir(), "nex-wake-timing-"));
        const claudeDir = path.join(root, "claude");
        const codexHome = path.join(root, "codex");
        mkdirSync(claudeDir, { recursive: true });
        mkdirSync(codexHome, { recursive: true });
        cleanups.push(() => rmSync(root, { recursive: true, force: true }));
        // `idleProbeMs: 0` eliminates timer interference so ping counts strictly reflect wake & interface-switch probes (R2.04)!
        const client = createClientNode(path.join(root, "node"), randomBytes(32), () => { }, undefined, {
            autoConnect: false,
            fixtureMode: true,
            connection: {
                idleProbeMs: 0,
                probeTimeoutMs: 500,
                reconnectBaseMs: 250,
                reconnectMaxMs: 500,
                wakeCoalesceMs: 500,
                clock: () => fakeNow,
            },
            cliAgents: {
                hc: new FakeHc(), claudeDirs: [claudeDir], codexHomes: [codexHome],
                discovery: { coalesceMs: 0, liveMs: 60_000, historyMs: 60_000 },
                resolveCli: async () => null, pluginDir: null, systemProxy: async () => ({}),
                housekeeping: false, sweepHerdrCores: false,
            },
        });
        cleanups.push(() => client.close());
        // 1. Initial connect WITHOUT network event -> `netToBoundMs === null`, `lastNetworkReadyAt === null`, AND wake BETWEEN bound & synced MUST preserve `boundToSyncedMs === 80` (S1.15)!
        client.node.configure({ origin: `http://127.0.0.1:${port}`, token: "tok", root: "", exec: true });
        await until(() => syncTriggers.length === 1 && client.node.connectionState === "bound", "conn 1 bound waiting for synced");
        const pingsBeforeMidSyncWake = receivedPingPayloads.length;
        client.node.notifySystemWake("wake_between_bound_and_synced");
        await until(() => receivedPingPayloads.length === pingsBeforeMidSyncWake + 1 && pongsEchoed >= 1, "mid-sync wake probe echoed");
        expect(client.node.connectionState).toBe("bound"); // pong NEVER promotes bound -> synced
        syncTriggers[0]();
        await until(() => client.node.connectionState === "synced", "conn 1 synced after mid-sync wake");
        const diag1 = client.node.getConnectionDiagnostics();
        expect(diag1.recoveryTimings.netToBoundMs).toBeNull();
        expect(diag1.recoveryTimings.lastNetworkReadyAt).toBeNull();
        expect(diag1.recoveryTimings.boundToSyncedMs).toBe(80);
        expect(diag1.recoveryTimings.connectionGeneration).toBe(diag1.connectionGeneration);
        expect(diag1.recoveryTimings.syncRoundId).toBe(diag1.syncRoundId);
        // 2. Duplicate wake AFTER pong within wakeCoalesceMs sends ZERO extra pings; wake OUTSIDE window sends +1 ping (S1.14 / R2.04)
        const activeProbeRef = () => client.node.activeProbe;
        await until(() => activeProbeRef() === null, "pong processed by node");
        const pingsAfterPong = receivedPingPayloads.length;
        fakeNow += 200; // within 500ms coalesce window AFTER pong
        client.node.notifySystemWake("dup_after_pong");
        await new Promise((r) => setTimeout(r, 40));
        expect(receivedPingPayloads.length).toBe(pingsAfterPong);
        fakeNow += 400; // +600ms total > 500ms window
        client.node.notifySystemWake("outside_window");
        await until(() => receivedPingPayloads.length === pingsAfterPong + 1, "outside-window wake probed");
        await until(() => activeProbeRef() === null, "outside-window pong processed");
        // Open-socket wake after synced MUST NOT copy previous completed cycle's bound/synced timings (S1.15)!
        const diagWakeOnly = client.node.getConnectionDiagnostics();
        expect(diagWakeOnly.recoveryTimings.wakeToAttemptMs).toBe(0);
        expect(diagWakeOnly.recoveryTimings.netToBoundMs).toBeNull();
        expect(diagWakeOnly.recoveryTimings.boundToSyncedMs).toBeNull();
        expect(diagWakeOnly.recoveryTimings.lastBoundAt).toBeNull();
        expect(diagWakeOnly.recoveryTimings.lastSyncedAt).toBeNull();
        // 3. Ordinary reconnect (NO wake) after consecutive offline failures WITHOUT network event -> `netToBoundMs === null` (S1.15)!
        mode = "reject_offline";
        for (const s of activeSockets)
            s.terminate();
        await until(() => client.node.connectionState === "disconnected", "conn 1 dropped");
        const beforeNoWakeFail = connCount;
        await until(() => connCount >= beforeNoWakeFail + 1, "ordinary offline reconnect failed");
        mode = "healthy_synced";
        await until(() => syncTriggers.length === 2, "ordinary reconnect reached cli.sync.done");
        syncTriggers[1]();
        await until(() => client.node.connectionState === "synced", "ordinary reconnect synced");
        const diagNoNet = client.node.getConnectionDiagnostics();
        expect(diagNoNet.recoveryTimings.netToBoundMs).toBeNull();
        expect(diagNoNet.recoveryTimings.lastNetworkReadyAt).toBeNull();
        expect(diagNoNet.recoveryTimings.boundToSyncedMs).toBe(80);
        // 4. Wake while offline -> offline failure -> duplicate wake during backoff sends ZERO extra attempts -> notifyNetworkChange(true) -> exact 3-stage timings `0 / 150 / 80`!
        mode = "reject_offline";
        for (const s of activeSockets)
            s.terminate();
        await until(() => client.node.connectionState === "disconnected", "dropped for offline wake");
        fakeNow += 1_000;
        const attemptsBeforeWake = connCount;
        client.node.notifySystemWake("wake_while_offline");
        await until(() => connCount === attemptsBeforeWake + 1, "offline wake connect failed");
        const offlineCycleId = client.node.getConnectionDiagnostics().recoveryTimings.recoveryCycleId;
        fakeNow += 100; // within 500ms during backoff
        client.node.notifySystemWake("dup_during_backoff");
        await new Promise((r) => setTimeout(r, 60));
        expect(connCount).toBe(attemptsBeforeWake + 1);
        mode = "healthy_synced";
        fakeNow += 300;
        client.node.notifyNetworkChange(true);
        await until(() => syncTriggers.length === 3, "recovered after network event");
        syncTriggers[2]();
        await until(() => client.node.connectionState === "synced", "synced after network recovery");
        const finalDiag = client.node.getConnectionDiagnostics();
        expect(finalDiag.recoveryTimings.recoveryCycleId).toBe(offlineCycleId);
        expect(finalDiag.recoveryTimings.connectionGeneration).toBe(finalDiag.connectionGeneration);
        expect(finalDiag.recoveryTimings.syncRoundId).toBe(finalDiag.syncRoundId);
        expect(finalDiag.recoveryTimings.wakeToAttemptMs).toBe(0);
        expect(finalDiag.recoveryTimings.netToBoundMs).toBe(150);
        expect(finalDiag.recoveryTimings.boundToSyncedMs).toBe(80);
        // 5. Interface switch while OPEN & synced sends active probe without dropping link (and starts clean cycle)
        const pingsBeforeSwitch = receivedPingPayloads.length;
        fakeNow += 500;
        client.node.notifyNetworkChange(true);
        await until(() => receivedPingPayloads.length === pingsBeforeSwitch + 1, "interface switch probe");
        await until(() => activeProbeRef() === null, "interface switch pong processed");
        expect(client.node.connectionState).toBe("synced");
        // 6. Bound-period network switch -> matching pong BEFORE synced -> synced -> long online (60s) ->
        //    Core restart drops Conn A WITHOUT any new network event -> Conn B MUST have `netToBoundMs === null` & `lastNetworkReadyAt === null` (S1.15)!
        for (const s of activeSockets)
            s.terminate();
        await until(() => client.node.connectionState === "disconnected", "dropped to enter Conn A");
        await until(() => syncTriggers.length === 4 && client.node.connectionState === "bound", "Conn A bound waiting for synced");
        const boundAtConnA = client.node.getConnectionDiagnostics().recoveryTimings.lastBoundAt;
        expect(typeof boundAtConnA).toBe("number");
        const pingsBeforeBoundNetSwitch = receivedPingPayloads.length;
        fakeNow += 250;
        client.node.notifyNetworkChange(true);
        await until(() => receivedPingPayloads.length === pingsBeforeBoundNetSwitch + 1, "Conn A bound-period network probe sent");
        await until(() => activeProbeRef() === null, "Conn A bound-period pong consumed network event");
        expect(client.node.connectionState).toBe("bound");
        // Finish Conn A synced (+80ms after the +250ms mid-bound advance = 330ms total boundToSyncedMs) ->
        // stay online 60s -> Core restarts and drops Conn A (zero new network events)
        syncTriggers[3]();
        await until(() => client.node.connectionState === "synced", "Conn A synced");
        const diagConnA = client.node.getConnectionDiagnostics();
        expect(diagConnA.recoveryTimings.boundToSyncedMs).toBe(330);
        expect(diagConnA.recoveryTimings.lastSyncedAt - boundAtConnA).toBe(330);
        fakeNow += 60_000;
        for (const s of activeSockets)
            s.terminate();
        await until(() => syncTriggers.length === 5 && client.node.connectionState === "bound", "Conn B reconnected after Core restart");
        const boundAtConnB = client.node.getConnectionDiagnostics().recoveryTimings.lastBoundAt;
        syncTriggers[4]();
        await until(() => client.node.connectionState === "synced", "Conn B synced");
        const diagConnB = client.node.getConnectionDiagnostics();
        expect(diagConnB.recoveryTimings.netToBoundMs).toBeNull();
        expect(diagConnB.recoveryTimings.lastNetworkReadyAt).toBeNull();
        expect(diagConnB.recoveryTimings.boundToSyncedMs).toBe(80);
        expect(diagConnB.recoveryTimings.lastSyncedAt - boundAtConnB).toBe(80);
    });
    it("releases DC battery keep-awake (`dc_idle`) immediately when a timed-out start fails in background with zero sessions (S1.19)", async () => {
        const dir = mkdtempSync(path.join(os.tmpdir(), "nex-s119-node-"));
        const claudeDir = path.join(dir, "claude");
        const codexHome = path.join(dir, "codex");
        const workdir = path.join(dir, "work");
        const fakeHome = path.join(dir, "home");
        for (const d of [claudeDir, codexHome, workdir, fakeHome])
            mkdirSync(d, { recursive: true });
        cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
        const helpers = [];
        let rejectSlowRun;
        const hc = new FakeHc();
        hc.run = () => new Promise((_, reject) => { rejectSlowRun = reject; });
        const runtime = createClientNode(path.join(dir, "node"), randomBytes(32), () => { }, undefined, {
            autoConnect: false,
            collector: { disabled: true, collectorDir: path.join(dir, "collector") },
            streamMetricsDir: path.join(dir, "metrics"),
            powerHelper: {
                enabled: true,
                platform: "win32",
                helperPath: "/fake/nexbot-win-helper.exe",
                healthIntervalMs: 0,
                spawnImpl: (() => {
                    const child = new MiniPowerHelperChild();
                    helpers.push(child);
                    return child;
                }),
            },
            cliAgents: {
                hc,
                claudeDirs: [claudeDir],
                codexHomes: [codexHome],
                homedir: fakeHome,
                env: { PATH: process.env.PATH ?? "" },
                discovery: { coalesceMs: 0, liveMs: 60_000, historyMs: 60_000 },
                resolveCli: async (engine) => (engine === "claude" ? "/fake/bin/claude" : null),
                cliVersion: async () => "9.9.9",
                pluginDir: null,
                systemProxy: async () => ({}),
                housekeeping: false,
                sweepHerdrCores: false,
            },
        });
        cleanups.push(() => runtime.close());
        const helper = helpers[0];
        helper.emitJson({ type: "ready", platform: "win32", lockState: "unlocked", powerSource: "dc", lowBattery: false, batteryPercent: 75 });
        await until(() => helper.commands.some((c) => c.op === "set_keep_awake" && c.reason === "dc_idle"), "initial dc_idle");
        runtime.node.syncBridge();
        const bridge = runtime.node.bridge;
        await bridge.prepare();
        const replies = [];
        bridge.link({ json: (m) => { replies.push(m); return true; }, binary: () => true });
        bridge.handle({
            type: "cli.op",
            opId: "slow-start-1",
            op: "start",
            args: { engine: "claude", cwd: workdir },
            deadlineMs: 1350,
        });
        await until(() => helper.commands.some((c) => c.op === "set_keep_awake" && c.reason === "dc_active_tasks"), "dc_active_tasks enabled");
        await until(() => replies.some((r) => r.type === "cli.reply" && r.opId === "slow-start-1"), "start timed out with unknown");
        expect(bridge.activeSessionCount()).toBeGreaterThan(0);
        expect(runtime.node.powerHelper?.diagnostics().keepAwakeActive).toBe(true);
        const cmdCountBeforeFail = helper.commands.length;
        rejectSlowRun(Object.assign(new Error("spawn failed"), { kind: "spawn_failed" }));
        await until(() => helper.commands.slice(cmdCountBeforeFail).some((c) => c.op === "set_keep_awake" && c.enabled === false && c.reason === "dc_idle"), "immediate dc_idle release after late failure");
        expect(bridge.activeSessionCount()).toBe(0);
        expect(runtime.node.powerHelper?.diagnostics().keepAwakeActive).toBe(false);
    });
});
