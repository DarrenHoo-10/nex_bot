import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { randomBytes } from "node:crypto";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ClientDevice, consentScope, REFRESH_LEAD_MS } from "../../electron/nex-client-device.mjs";
import { createClientNode } from "./client-node.ts";
import { resolveTelemetryPaths } from "./node.ts";
// Control of a computer follows its login: there is no pause, and a pause an earlier client
// stored is dropped so that computer connects again after the update.
describe("ClientDevice control", () => {
    const cleanups = [];
    afterEach(() => { for (const cleanup of cleanups.splice(0))
        cleanup(); });
    function setup(options = {}) {
        const directory = mkdtempSync(path.join(os.tmpdir(), "nex-client-device-"));
        const safeStorage = { encryptString: (text) => Buffer.from(text, "utf8"), decryptString: (bytes) => bytes.toString("utf8") };
        const session = { origin: "https://core.test", name: "测试电脑", token: "login-token", coreId: "core-1", sessionId: "session-1", expiresAt: Date.now() + 3_600_000 };
        const request = vi.fn(async (_origin, route) => {
            if (route === "/api/session")
                return { authenticated: true, sessionId: session.sessionId, coreId: session.coreId };
            if (route === "/api/state")
                return { sync: { coreId: "workspace-1" }, devices: [] };
            if (route === "/api/devices")
                return { deviceId: "device-1", token: "device-token" };
            if (route === "/api/auth/refresh")
                return { token: session.token, sessionId: session.sessionId, coreId: session.coreId, expiresAt: session.expiresAt };
            throw new Error("unexpected " + route);
        });
        const configure = vi.fn();
        const createNode = vi.fn(() => ({ node: { computer: { available: () => false }, configure, publicState: () => ({ connected: true, deviceId: "device-1", status: "在线" }) }, close: async () => { } }));
        const device = new ClientDevice({ directory, safeStorage, request, createNode, ...options });
        cleanups.push(() => { clearTimeout(device.timer); rmSync(directory, { recursive: true, force: true }); });
        const consentFile = path.join(directory, `consent-${consentScope({ ...session, workspaceId: "workspace-1" })}.bin`);
        return { device, session, request, configure, createNode, consentFile };
    }
    it("connects a computer whose earlier client had paused control, and forgets that pause", async () => {
        const { device, session, configure, createNode, consentFile } = setup();
        writeFileSync(consentFile, JSON.stringify({ allowed: true, paused: true }));
        await device.start(session);
        expect(createNode).toHaveBeenCalledTimes(1);
        expect(configure).toHaveBeenCalledWith(expect.objectContaining({ deviceId: "device-1", exec: true, origin: session.origin }));
        expect(JSON.parse(readFileSync(consentFile, "utf8"))).toEqual({ allowed: true });
        const state = device.state();
        expect(state.authorized).toBe(true);
        expect(state).not.toHaveProperty("paused");
        expect("setPaused" in device).toBe(false);
    });
    it("grants control on a first login", async () => {
        const { device, session, createNode, consentFile } = setup();
        await device.start(session);
        expect(createNode).toHaveBeenCalledTimes(1);
        expect(createNode).toHaveBeenCalledWith(expect.any(String), expect.any(Buffer), expect.any(Function), session.origin, expect.objectContaining({ cliAgents: { nativeNex: true } }));
        expect(JSON.parse(readFileSync(consentFile, "utf8"))).toEqual({ allowed: true });
    });
    it("sends machineId when pairing and stops looping refresh at an unextendable expiry ceiling", async () => {
        const sessionRefreshed = vi.fn();
        const { device, session, request } = setup({ machineId: "a1234567-1234-4234-8234-123456789012", sessionRefreshed });
        session.expiresAt = Date.now() + REFRESH_LEAD_MS - 60_000;
        await device.start(session);
        expect(request).toHaveBeenCalledWith(session.origin, "/api/devices", expect.objectContaining({ name: session.name, machineId: "a1234567-1234-4234-8234-123456789012" }), session.token);
        const internals = device;
        await internals.refreshSession(internals.generation);
        internals.refreshAfter = 0;
        await internals.refreshSession(internals.generation);
        const refreshCalls = request.mock.calls.filter(([, route]) => route === "/api/auth/refresh");
        expect(refreshCalls).toHaveLength(1);
        expect(sessionRefreshed).not.toHaveBeenCalled();
    });
    it("forwards protected identities, profileName, and fixtureMode into createNode and isolates collector/metrics in fixture mode (Stage 0 / P1-12)", async () => {
        const getProtectedIdentities = () => [{ pid: 99999, bundleId: "com.nexbot.client" }];
        const { device, session, createNode } = setup({
            fixtureMode: true,
            profileName: "fixture-alpha",
            getProtectedIdentities,
        });
        await device.start(session);
        expect(createNode).toHaveBeenCalledWith(expect.any(String), expect.any(Buffer), expect.any(Function), session.origin, expect.objectContaining({
            fixtureMode: true,
            cliAgents: true,
            profileName: "fixture-alpha",
            computer: expect.objectContaining({ getProtectedIdentities }),
        }));
        const dir = mkdtempSync(path.join(os.tmpdir(), "nex-fixture-node-"));
        cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
        // Even if agent.metricsDir or TOKENDANCE_DATA_ROOT tries to escape, fixture mode keeps BOTH collector & bridge confined inside node dir (P1.11 / P1.12).
        const runtime = createClientNode(dir, randomBytes(32), () => { }, undefined, {
            autoConnect: false,
            fixtureMode: true,
            profileName: "fixture-alpha",
            cliAgents: { metricsDir: path.join(os.homedir(), ".nexbot", "escape-attempt"), binary: null },
        });
        try {
            runtime.node.syncBridge();
            const expectedMetrics = path.join(dir, "node", "stream-metrics");
            expect(runtime.node.collector.available()).toBe(false);
            expect(runtime.node.collector.getCollectorDir()).toBe(path.join(dir, "node", "collector"));
            expect(runtime.node.collector.getMetricsDir()).toBe(expectedMetrics);
            expect(runtime.node.bridge?.streamMetricsDir()).toBe(expectedMetrics);
        }
        finally {
            await runtime.close();
        }
        // Custom TOKENDANCE_DATA_ROOT aligns collectorDir and stream-metrics identically for default profile (P1.11)
        const customRoot = path.join(dir, "custom-td-root");
        const resolvedEnv = resolveTelemetryPaths({
            nodeDir: path.join(dir, "node"),
            homedir: os.homedir(),
            env: { TOKENDANCE_DATA_ROOT: customRoot },
            fixtureMode: false,
        });
        expect(resolvedEnv.collectorDir).toBe(path.resolve(customRoot));
        expect(resolvedEnv.metricsDir).toBe(path.join(path.resolve(customRoot), "stream-metrics"));
        // Distinct custom profiles stay confined inside their own nodeDir even when TOKENDANCE_DATA_ROOT is set in env (P1.11)
        const profileANode = path.join(dir, "profile-a", "node");
        const profileBNode = path.join(dir, "profile-b", "node");
        const resolvedA = resolveTelemetryPaths({
            nodeDir: profileANode,
            homedir: os.homedir(),
            env: { TOKENDANCE_DATA_ROOT: customRoot },
            profileName: "profile-a",
            fixtureMode: false,
        });
        const resolvedB = resolveTelemetryPaths({
            nodeDir: profileBNode,
            homedir: os.homedir(),
            env: { TOKENDANCE_DATA_ROOT: customRoot },
            profileName: "profile-b",
            fixtureMode: false,
        });
        expect(resolvedA.collectorDir).toBe(path.join(profileANode, "collector"));
        expect(resolvedB.collectorDir).toBe(path.join(profileBNode, "collector"));
        expect(resolvedA.metricsDir).toBe(path.join(profileANode, "stream-metrics"));
        expect(resolvedB.metricsDir).toBe(path.join(profileBNode, "stream-metrics"));
    });
});
