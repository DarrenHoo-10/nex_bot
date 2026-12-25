import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { createHash, randomBytes } from "node:crypto";
import { afterEach, describe, expect, it } from "vitest";
import { WebSocket } from "ws";
import {
  inferClientPlatform,
  parseDeviceNexBotReportedInfo,
  parseDeviceNexBotUpgradeStatus,
  parseDeviceTelemetry,
  type ManagedDeviceView,
} from "../../shared/device-telemetry.ts";
import { ClientUpdateSource } from "./client-updates.ts";
import { createPersonalApp } from "./index.ts";
import { collectHostTelemetry, parseMacosVmStatUsedBytes } from "./node.ts";

type App = Awaited<ReturnType<typeof createPersonalApp>>;
const fixtures: Array<{ root: string; app: App }> = [];

afterEach(async () => {
  for (const item of fixtures.splice(0)) {
    await item.app.close();
    rmSync(item.root, { recursive: true, force: true });
  }
});

async function waitFor(check: () => boolean, timeoutMs = 15_000) {
  const deadline = Date.now() + timeoutMs;
  while (!check()) {
    if (Date.now() > deadline) throw new Error("Timed out waiting for condition");
    await new Promise((resolve) => setTimeout(resolve, 40));
  }
}

describe("device telemetry protocol & host sampling", () => {
  it("sanitizes valid telemetry payloads and rejects malformed ones", () => {
    expect(parseDeviceTelemetry(null)).toBeNull();
    expect(parseDeviceTelemetry({ cpuPercent: 10 })).toBeNull();
    expect(parseDeviceTelemetry({ cpuPercent: 10, cpuCores: 0, memUsedBytes: 1, memTotalBytes: 10, uptimeSec: 5 })).toBeNull();

    const parsed = parseDeviceTelemetry({
      sampledAt: 1700000000000,
      cpuPercent: 124.6,
      cpuHistory: [-5, 12.4, 88.7],
      cpuCores: 16,
      cpuModel: "  AMD EPYC 9654  ",
      loadAvg: [1.234, 2.567, 0.891],
      memUsedBytes: 40_000,
      memTotalBytes: 32_000,
      diskUsedBytes: 500,
      diskTotalBytes: 1000,
      diskMount: "/",
      uptimeSec: 3600.4,
    });
    expect(parsed).toEqual({
      sampledAt: 1700000000000,
      cpuPercent: 100,
      cpuHistory: [0, 12, 89],
      cpuCores: 16,
      cpuModel: "AMD EPYC 9654",
      loadAvg: [1.23, 2.57, 0.89],
      memUsedBytes: 32_000,
      memTotalBytes: 32_000,
      diskUsedBytes: 500,
      diskTotalBytes: 1000,
      diskMount: "/",
      uptimeSec: 3600,
    });
  });

  it("classifies platform names accurately", () => {
    expect(inferClientPlatform("iPhone 16 Pro")).toBe("mobile");
    expect(inferClientPlatform("Chrome 浏览器")).toBe("web");
    expect(inferClientPlatform("MacBook Pro")).toBe("macos");
    expect(inferClientPlatform("Win11 Dev")).toBe("windows");
    expect(inferClientPlatform("Windows 11 台式机")).toBe("windows");
    expect(inferClientPlatform("Winner Box")).toBe("unknown");
    expect(inferClientPlatform("Ubuntu Build Server")).toBe("linux");
    expect(inferClientPlatform("Custom Box")).toBe("unknown");
  });

  it("collects real host telemetry without spawning subprocesses", () => {
    const first = collectHostTelemetry();
    expect(first.metrics.cpuCores).toBeGreaterThan(0);
    expect(first.metrics.memTotalBytes).toBeGreaterThan(0);
    expect(first.metrics.cpuPercent).toBeGreaterThanOrEqual(0);
    expect(first.metrics.cpuPercent).toBeLessThanOrEqual(100);
    expect(first.metrics.uptimeSec).toBeGreaterThanOrEqual(0);

    const second = collectHostTelemetry(first.cpu);
    expect(second.metrics.cpuPercent).toBeGreaterThanOrEqual(0);
    expect(second.metrics.cpuPercent).toBeLessThanOrEqual(100);
  });

  it("computes macOS used memory matching Activity Monitor (excluding reclaimable Cached Files)", () => {
    const gib = 1024 ** 3;
    const total16G = 16 * gib;

    // Apple Silicon 16 KiB pages: ~7.23 GiB App + ~2.15 GiB Wired + ~2.88 GiB Compressed = ~12.26 GiB used,
    // with ~2.95 GiB reclaimable File-backed + Purgeable Cached Files and only ~0.18 GiB pure free.
    const armVmStat = [
      "Mach Virtual Memory Statistics: (page size of 16384 bytes)",
      "Pages free:                               11800.",
      "Pages active:                            320000.",
      "Pages inactive:                          300000.",
      "Pages speculative:                          500.",
      "Pages wired down:                        140902.",
      "Pages purgeable:                          16384.",
      "File-backed pages:                       177000.",
      "Anonymous pages:                         490177.",
      "Pages occupied by compressor:            188744.",
    ].join("\n");

    const armUsed = parseMacosVmStatUsedBytes(armVmStat, total16G);
    expect(armUsed).toBe((490177 - 16384 + 140902 + 188744) * 16384);
    expect(Math.round((armUsed! / total16G) * 100)).toBe(77);

    // Intel 4 KiB pages
    const intelVmStat = [
      "Mach Virtual Memory Statistics: (page size of 4096 bytes)",
      "Pages wired down:                        500000.",
      "Pages purgeable:                          50000.",
      "Anonymous pages:                        1050000.",
      "Pages occupied by compressor:            250000.",
    ].join("\n");
    expect(parseMacosVmStatUsedBytes(intelVmStat, total16G)).toBe((1050000 - 50000 + 500000 + 250000) * 4096);

    // Fallback when Anonymous pages is absent, and clamping + invalid input handling
    const legacyVmStat = [
      "Mach Virtual Memory Statistics: (page size of 4096 bytes)",
      "Pages active:                           1000000.",
      "Pages wired down:                        200000.",
      "Pages occupied by compressor:            100000.",
    ].join("\n");
    expect(parseMacosVmStatUsedBytes(legacyVmStat, total16G)).toBe(1300000 * 4096);
    expect(parseMacosVmStatUsedBytes(legacyVmStat, 1024)).toBe(1024);
    expect(parseMacosVmStatUsedBytes("malformed output", total16G)).toBeUndefined();

    // collectHostTelemetry honors explicit pre-sampled memUsedBytes and clamps to total memory
    const overridden = collectHostTelemetry(undefined, undefined, { memUsedBytes: 123_456, skipMacosVmStat: true });
    expect(overridden.metrics.memUsedBytes).toBe(123_456);
  });
});

describe("managed devices listing, telemetry reporting and offline deletion", () => {
  it("reports host telemetry and supports deleting offline computers and cleaning offline entries", async () => {
    const root = mkdtempSync(path.join(os.tmpdir(), "nex-devices-fixture-"));
    const key = randomBytes(32);
    const token = "synthetic-devices-token";
    const app = await createPersonalApp({ dir: path.join(root, "core"), key, token, memoryRuntime: false, identity: false });
    fixtures.push({ root, app });

    const headers = { Authorization: `Bearer ${token}`, "Content-Type": "application/json" };
    const fetchClients = async () => {
      const res = await fetch(`${app.origin}/api/clients`, { headers });
      expect(res.status).toBe(200);
      return await res.json() as { sessions: unknown[]; currentSessionId: string; devices: ManagedDeviceView[] };
    };

    await waitFor(() => app.node.status === "已连接" && Boolean(app.gateway.hostDeviceId && app.gateway.telemetryOf(app.gateway.hostDeviceId)));

    // Pair two offline dev machines
    const offA = app.gateway.pair("GPU-Box-Offline-A");
    const offB = app.gateway.pair("Linux-Box-Offline-B");

    // Invite & login an offline mobile client session (mark last_seen_at stale)
    const inviteRes = await fetch(`${app.origin}/api/clients/invite`, {
      method: "POST",
      headers,
      body: JSON.stringify({ name: "iPhone 16 Pro" }),
    });
    expect(inviteRes.status).toBe(200);
    const invite = await inviteRes.json() as { code: string };
    const loginRes = await fetch(`${app.origin}/api/client/login`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ code: invite.code, name: "iPhone 16 Pro" }),
    });
    expect(loginRes.status).toBe(200);
    const mobile = await loginRes.json() as { sessionId: string };
    app.store.run("UPDATE client_sessions SET last_seen_at=? WHERE session_id=?", Date.now() - 300_000, mobile.sessionId);

    const listed = await fetchClients();
    const hostEntry = listed.devices.find((d) => d.isHost);
    expect(hostEntry).toBeDefined();
    expect(hostEntry?.online).toBe(true);
    expect(hostEntry?.kind).toBe("computer");
    expect(hostEntry?.telemetry?.cpuCores).toBeGreaterThan(0);
    expect(hostEntry?.telemetry?.memTotalBytes).toBeGreaterThan(0);

    expect(listed.devices.some((d) => d.deviceId === offA.deviceId && !d.online && d.kind === "computer")).toBe(true);
    expect(listed.devices.some((d) => d.deviceId === offB.deviceId && !d.online && d.kind === "computer")).toBe(true);
    expect(listed.devices.some((d) => d.sessionId === mobile.sessionId && !d.online && d.kind === "client")).toBe(true);

    // Deleting current session is refused
    const selfDelete = await fetch(`${app.origin}/api/devices/delete`, {
      method: "POST",
      headers,
      body: JSON.stringify({ sessionId: listed.currentSessionId }),
    });
    expect(selfDelete.status).toBe(400);

    // Delete single offline dev machine offA
    const delA = await fetch(`${app.origin}/api/devices/delete`, {
      method: "POST",
      headers,
      body: JSON.stringify({ deviceId: offA.deviceId }),
    });
    expect(delA.status).toBe(200);
    const afterDelA = await fetchClients();
    expect(afterDelA.devices.some((d) => d.deviceId === offA.deviceId)).toBe(false);
    expect(afterDelA.devices.some((d) => d.deviceId === offB.deviceId)).toBe(true);

    // Clean remaining offline devices (offB + stale mobile session)
    const cleanRes = await fetch(`${app.origin}/api/devices/clean-offline`, {
      method: "POST",
      headers,
      body: JSON.stringify({}),
    });
    expect(cleanRes.status).toBe(200);
    const cleaned = await cleanRes.json() as { ok: boolean; removed: number };
    expect(cleaned.ok).toBe(true);
    expect(cleaned.removed).toBe(2);

    const afterClean = await fetchClients();
    expect(afterClean.devices.some((d) => d.deviceId === offB.deviceId)).toBe(false);
    expect(afterClean.devices.some((d) => d.sessionId === mobile.sessionId)).toBe(false);
    expect(afterClean.devices.some((d) => d.isHost && d.online)).toBe(true);
  });

  it("keeps online device order stable when telemetry sampledAt and client last_seen_at advance", async () => {
    const root = mkdtempSync(path.join(os.tmpdir(), "nex-devices-order-"));
    const key = randomBytes(32);
    const token = "synthetic-devices-order-token";
    const app = await createPersonalApp({ dir: path.join(root, "core"), key, token, memoryRuntime: false, identity: false });
    fixtures.push({ root, app });

    const headers = { Authorization: `Bearer ${token}`, "Content-Type": "application/json" };
    const fetchClients = async () => {
      const res = await fetch(`${app.origin}/api/clients`, { headers });
      expect(res.status).toBe(200);
      return await res.json() as { sessions: unknown[]; currentSessionId: string; devices: ManagedDeviceView[] };
    };

    await waitFor(() => app.node.status === "已连接" && Boolean(app.gateway.hostDeviceId));

    const devA = app.gateway.pair("Online-Box-A");
    const devB = app.gateway.pair("Online-Box-B");
    app.store.run("UPDATE devices SET created_at=? WHERE id=?", 1_700_000_001_000, devA.deviceId);
    app.store.run("UPDATE devices SET created_at=? WHERE id=?", 1_700_000_002_000, devB.deviceId);

    const wsA = new WebSocket(`${app.origin.replace(/^http/, "ws")}/dcp/v1/connect`, {
      headers: { Authorization: `Bearer ${devA.token}` },
    });
    const wsB = new WebSocket(`${app.origin.replace(/^http/, "ws")}/dcp/v1/connect`, {
      headers: { Authorization: `Bearer ${devB.token}` },
    });

    try {
      await waitFor(() => wsA.readyState === WebSocket.OPEN && wsB.readyState === WebSocket.OPEN);
      await waitFor(() =>
        app.gateway.sockets.get(devA.deviceId)?.readyState === WebSocket.OPEN
        && app.gateway.sockets.get(devB.deviceId)?.readyState === WebSocket.OPEN,
      );

      // Pair two online companion client sessions with fixed created_at
      const loginClient = async (name: string) => {
        const inv = await fetch(`${app.origin}/api/clients/invite`, {
          method: "POST",
          headers,
          body: JSON.stringify({ name }),
        });
        expect(inv.status).toBe(200);
        const { code } = await inv.json() as { code: string };
        const login = await fetch(`${app.origin}/api/client/login`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ code, name }),
        });
        expect(login.status).toBe(200);
        return (await login.json() as { sessionId: string }).sessionId;
      };

      const clientA = await loginClient("iPhone-A");
      const clientB = await loginClient("iPhone-B");
      app.store.run("UPDATE user_sessions SET created_at=? WHERE id=?", 1_700_000_001_000, clientA);
      app.store.run("UPDATE user_sessions SET created_at=? WHERE id=?", 1_700_000_002_000, clientB);

      // Push newer telemetry on devB first, then even newer telemetry on devA
      wsB.send(JSON.stringify({
        type: "telemetry",
        metrics: { sampledAt: 1_700_000_010_000, cpuPercent: 25, cpuCores: 8, memUsedBytes: 4000, memTotalBytes: 8000, uptimeSec: 300 },
      }));
      wsA.send(JSON.stringify({
        type: "telemetry",
        metrics: { sampledAt: 1_700_000_005_000, cpuPercent: 12, cpuCores: 8, memUsedBytes: 2000, memTotalBytes: 8000, uptimeSec: 300 },
      }));
      await waitFor(() =>
        app.gateway.telemetryOf(devB.deviceId)?.sampledAt === 1_700_000_010_000
        && app.gateway.telemetryOf(devA.deviceId)?.sampledAt === 1_700_000_005_000,
      );
      app.store.run("UPDATE client_sessions SET last_seen_at=? WHERE session_id=?", Date.now() - 5_000, clientA);
      app.store.run("UPDATE client_sessions SET last_seen_at=? WHERE session_id=?", Date.now(), clientB);

      const first = await fetchClients();
      const firstComputers = first.devices
        .filter((d) => d.kind === "computer" && (d.deviceId === devA.deviceId || d.deviceId === devB.deviceId))
        .map((d) => d.deviceId);
      const firstClients = first.devices
        .filter((d) => d.kind === "client" && (d.sessionId === clientA || d.sessionId === clientB))
        .map((d) => d.sessionId);
      expect(firstComputers).toEqual([devA.deviceId, devB.deviceId]);
      expect(firstClients).toEqual([clientA, clientB]);

      // Advance devA telemetry and clientA last_seen_at ahead of devB / clientB
      wsA.send(JSON.stringify({
        type: "telemetry",
        metrics: { sampledAt: 1_700_000_020_000, cpuPercent: 40, cpuCores: 8, memUsedBytes: 3000, memTotalBytes: 8000, uptimeSec: 310 },
      }));
      await waitFor(() => app.gateway.telemetryOf(devA.deviceId)?.sampledAt === 1_700_000_020_000);
      app.store.run("UPDATE client_sessions SET last_seen_at=? WHERE session_id=?", Date.now(), clientA);
      app.store.run("UPDATE client_sessions SET last_seen_at=? WHERE session_id=?", Date.now() - 5_000, clientB);

      const second = await fetchClients();
      const secondComputers = second.devices
        .filter((d) => d.kind === "computer" && (d.deviceId === devA.deviceId || d.deviceId === devB.deviceId))
        .map((d) => d.deviceId);
      const secondClients = second.devices
        .filter((d) => d.kind === "client" && (d.sessionId === clientA || d.sessionId === clientB))
        .map((d) => d.sessionId);
      expect(secondComputers).toEqual([devA.deviceId, devB.deviceId]);
      expect(secondClients).toEqual([clientA, clientB]);
    } finally {
      wsA.close();
      wsB.close();
    }
  });

  it("unifies relogged desktop sessions by machine_id, preserves custom name, and heals legacy null machine_id", async () => {
    const root = mkdtempSync(path.join(os.tmpdir(), "nex-devices-unify-"));
    const key = randomBytes(32);
    const token = "synthetic-devices-unify-token";
    const app = await createPersonalApp({ dir: path.join(root, "core"), key, token, memoryRuntime: false, identity: false });
    fixtures.push({ root, app });

    const ownerHeaders = { Authorization: `Bearer ${token}`, "Content-Type": "application/json" };
    await waitFor(() => app.node.status === "已连接" && Boolean(app.gateway.hostDeviceId));

    const loginClient = async (name: string, rawMachineId: string) => {
      const inv = await fetch(`${app.origin}/api/clients/invite`, {
        method: "POST",
        headers: ownerHeaders,
        body: JSON.stringify({ name }),
      });
      expect(inv.status).toBe(200);
      const { code } = await inv.json() as { code: string };
      const login = await fetch(`${app.origin}/api/client/login`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ code, name }),
      });
      expect(login.status).toBe(200);
      const data = await login.json() as { sessionId: string; token: string };
      const instanceHash = createHash("sha256").update(rawMachineId).digest("hex");
      app.store.run("UPDATE client_sessions SET client_instance_hash=? WHERE session_id=?", instanceHash, data.sessionId);
      return { ...data, instanceHash };
    };

    // 1. Windows computer with custom name "windows" whose old session_id is dead,
    //    while the same machine has a newer active GUI session "darren-win-1".
    const winMachineId = "win-machine-id-1234567890";
    const winDev = app.gateway.pair("windows", "dead-win-session", "windows", winMachineId);
    const winSess = await loginClient("darren-win-1", winMachineId);
    const winHeaders = { Authorization: `Bearer ${winSess.token}`, "Content-Type": "application/json" };

    // While computer daemon is offline, the online GUI client must NOT be hidden,
    // and /api/clients must not expose client_instance_hash in public sessions.
    const offlineRes = await fetch(`${app.origin}/api/clients`, { headers: winHeaders });
    expect(offlineRes.status).toBe(200);
    const offlinePayload = await offlineRes.json() as {
      sessions: Array<Record<string, unknown>>;
      devices: ManagedDeviceView[];
    };
    expect(offlinePayload.sessions.every((s) => !("client_instance_hash" in s))).toBe(true);
    expect(offlinePayload.devices.some((d) => d.kind === "computer" && d.deviceId === winDev.deviceId && !d.online)).toBe(true);
    expect(offlinePayload.devices.some((d) => d.kind === "client" && d.sessionId === winSess.sessionId && d.online && d.isCurrent)).toBe(true);

    // Once the computer connects and sends hello, Core auto-relinks session_id, syncs custom name,
    // and renders a single computer entry marked isCurrent.
    const wsWin = new WebSocket(`${app.origin.replace(/^http/, "ws")}/dcp/v1/connect`, {
      headers: { Authorization: `Bearer ${winDev.token}` },
    });
    try {
      await waitFor(() => wsWin.readyState === WebSocket.OPEN);
      wsWin.send(JSON.stringify({
        type: "hello",
        policyVersion: 1,
        platform: "windows",
        machineId: winMachineId,
        identity: {
          hostname: "darren-win-1",
          os: "win32",
          release: "10.0.26300",
          architecture: "x64",
          supported: ["device.info", "device.read", "device.list", "device.exec"],
        },
      }));
      await waitFor(() => {
        const row = app.store.get("SELECT session_id FROM devices WHERE id=?", winDev.deviceId);
        return row?.session_id === winSess.sessionId;
      });

      const onlineRes = await fetch(`${app.origin}/api/clients`, { headers: winHeaders });
      expect(onlineRes.status).toBe(200);
      const onlinePayload = await onlineRes.json() as { devices: ManagedDeviceView[] };
      const winComputers = onlinePayload.devices.filter((d) => d.deviceId === winDev.deviceId);
      expect(winComputers).toHaveLength(1);
      expect(winComputers[0]?.kind).toBe("computer");
      expect(winComputers[0]?.name).toBe("windows");
      expect(winComputers[0]?.online).toBe(true);
      expect(winComputers[0]?.isCurrent).toBe(true);
      expect(winComputers[0]?.sessionId).toBe(winSess.sessionId);
      expect(onlinePayload.devices.some((d) => d.kind === "client" && d.sessionId === winSess.sessionId)).toBe(false);

      const syncedWinClient = app.store.get("SELECT name FROM client_sessions WHERE session_id=?", winSess.sessionId);
      expect(syncedWinClient?.name).toBe("windows");

      // Renaming the computer also keeps matching active client_sessions in sync.
      app.gateway.rename(winDev.deviceId, "my-win-workstation");
      const renamedWinClient = app.store.get("SELECT name FROM client_sessions WHERE session_id=?", winSess.sessionId);
      expect(renamedWinClient?.name).toBe("my-win-workstation");
    } finally {
      wsWin.close();
    }

    // 2. Legacy macOS device with machine_id = NULL and dead session_id auto-heals on bindingStatus
    //    when queried by the active macOS client session, but rejects forged POST with wrong deviceToken.
    const macMachineId = "mac-machine-id-9876543210";
    const legacyMac = app.gateway.pair("mac-air", "dead-mac-session", "macos");
    const macSess = await loginClient("DarrenHoo的MacBook Air", macMachineId);
    const macHeaders = { Authorization: `Bearer ${macSess.token}`, "Content-Type": "application/json" };

    const badPostRes = await fetch(`${app.origin}/api/devices/binding`, {
      method: "POST",
      headers: macHeaders,
      body: JSON.stringify({ id: legacyMac.deviceId, deviceToken: "wrong-token" }),
    });
    expect(badPostRes.status).toBe(200);
    const badPost = await badPostRes.json() as { tokenMatchesActive?: boolean; sessionId: string | null };
    expect(badPost.tokenMatchesActive).toBe(false);
    expect(badPost.sessionId).toBe("dead-mac-session");

    const bindRes = await fetch(`${app.origin}/api/devices/binding?id=${encodeURIComponent(legacyMac.deviceId)}`, {
      headers: macHeaders,
    });
    expect(bindRes.status).toBe(200);
    const bindData = await bindRes.json() as { status: string; sessionId: string | null };
    expect(bindData.status).toBe("bound");
    expect(bindData.sessionId).toBe(macSess.sessionId);

    const healedMac = app.store.get("SELECT session_id, machine_id FROM devices WHERE id=?", legacyMac.deviceId);
    expect(healedMac?.session_id).toBe(macSess.sessionId);
    expect(healedMac?.machine_id).toBe(macSess.instanceHash);
    const syncedMacClient = app.store.get("SELECT name FROM client_sessions WHERE session_id=?", macSess.sessionId);
    expect(syncedMacClient?.name).toBe("mac-air");
  });

  it("only forwards a default-profile confirmation for the matching Windows upgrade failure", async () => {
    const root = mkdtempSync(path.join(os.tmpdir(), "omb-win-update-"));
    const app = await createPersonalApp({ dir: path.join(root, "core"), key: randomBytes(32), token: "synthetic-update-token", memoryRuntime: false, identity: false });
    fixtures.push({ root, app });
    const paired = app.gateway.pair("Windows", undefined, "windows");
    const ws = new WebSocket(`${app.origin.replace(/^http/, "ws")}/dcp/v1/connect`, {
      headers: { Authorization: `Bearer ${paired.token}` },
    });
    const commands: Array<{ requestId: string; confirmDefaultProfileFor?: string }> = [];
    ws.on("message", raw => {
      const command = JSON.parse(raw.toString());
      if (command.type === "nexbot.upgrade") commands.push(command);
    });
    const release = {
      version: "0.1.5", file: "setup.exe", key: "nexbot/releases/v0.1.5/setup.exe",
      size: 1024, sha256: "a".repeat(64), tag: "v0.1.5", publishedAt: "2026-01-01T00:00:00Z", notes: "",
    };
    const updates = new ClientUpdateSource({
      manifest: async () => ({ version: 1 as const, tag: release.tag, publishedAt: release.publishedAt, notes: "", platforms: { "windows-setup": release } }),
      signedUrl: key => `https://mirror.example.test/${key}`,
    });
    const request = (confirmDefaultProfileFor?: string) => app.gateway.requestNexBotUpgrade(
      paired.deviceId, { origin: app.origin, updates, confirmDefaultProfileFor },
    );
    try {
      await waitFor(() => ws.readyState === WebSocket.OPEN);
      ws.send(JSON.stringify({
        type: "hello", policyVersion: 1, platform: "windows",
        nexbot: { version: "0.1.4", installKind: "windows-client", canRemoteUpgrade: true },
        identity: { hostname: "desktop", os: "win32", release: "10.0", architecture: "x64", supported: ["device.info"] },
      }));
      const status = () => app.gateway.deviceNexBotInfo(paired.deviceId);
      await waitFor(() => status().canRemoteUpgrade === true);
      const fail = async (requestId: string, error: string, canRepairDefaultProfile = false) => {
        const base = { type: "nexbot.upgrade.status", requestId, targetVersion: "0.1.5" };
        ws.send(JSON.stringify({ ...base, phase: "installing" }));
        ws.send(JSON.stringify({ ...base, phase: "failed", error, canRepairDefaultProfile }));
        await waitFor(() => status().upgrade?.phase === "failed");
      };
      await request();
      await waitFor(() => commands.length === 1);
      await fail(commands[0].requestId, "registry_missing_on_used_install");
      expect(status()).toMatchObject({
        canRemoteUpgrade: true, upgrade: { targetVersion: "0.1.5", error: expect.stringContaining("立即更新") },
      });
      await expect(request(commands[0].requestId)).rejects.toThrow("修复确认已失效");
      await request();
      await waitFor(() => commands.length === 2);
      expect(commands[1].confirmDefaultProfileFor).toBeUndefined();
      const prior = commands[1].requestId;
      await fail(prior, "registry_missing_on_used_install", true);
      expect(status().upgrade?.canRepairDefaultProfile).toBe(true);
      await expect(request(commands[0].requestId)).rejects.toThrow("修复确认已失效");
      release.version = "0.1.6";
      await expect(request(prior)).rejects.toThrow("修复确认已失效");
      release.version = "0.1.5";
      await request(prior);
      await waitFor(() => commands.length === 3);
      expect(commands[2].confirmDefaultProfileFor).toBe(prior);
      await expect(request(prior)).rejects.toThrow("修复确认已失效");
      await fail(commands[2].requestId, "下载更新失败", true);
      expect(status().upgrade?.error).toBe("下载更新失败");
      expect(status().upgrade?.canRepairDefaultProfile).toBeUndefined();
      expect(app.gateway.deviceNexBotInfo(paired.deviceId, undefined, true).upgrade).toBeUndefined();
    } finally {
      ws.close();
    }
  });

  it("parses NexBot info & upgrade status, dispatches remote background upgrade, and reconciles on reconnect", async () => {
    expect(parseDeviceNexBotReportedInfo(null)).toBeNull();
    expect(parseDeviceNexBotReportedInfo({
      version: "0.1.4",
      installKind: "linux-node",
      updatePlatform: "linux-x64",
      canRemoteUpgrade: true,
      serviceUnit: "nexbot-node.service",
      serviceScope: "user",
      runtimeMode: "service",
    })).toEqual({
      version: "0.1.4",
      installKind: "linux-node",
      updatePlatform: "linux-x64",
      canRemoteUpgrade: true,
      serviceUnit: "nexbot-node.service",
      serviceScope: "user",
      runtimeMode: "service",
    });
    expect(parseDeviceNexBotUpgradeStatus({
      phase: "downloading",
      requestId: "req-1",
      targetVersion: "0.1.5",
      progress: 0.4234,
      updatedAt: 1000,
    })).toEqual({
      phase: "downloading",
      requestId: "req-1",
      targetVersion: "0.1.5",
      progress: 0.423,
      updatedAt: 1000,
    });

    const root = mkdtempSync(path.join(os.tmpdir(), "omb-dev-nexbot-"));
    const key = randomBytes(32);
    const token = "synthetic-nexbot-upgrade-token";
    const app = await createPersonalApp({ dir: path.join(root, "core"), key, token, memoryRuntime: false, identity: false });
    fixtures.push({ root, app });

    const manifest = {
      version: 1 as const,
      tag: "nexbot-v0.1.5",
      publishedAt: "2026-12-23T00:00:00Z",
      notes: "Linux node 0.1.5",
      platforms: {
        "linux-x64": {
          version: "0.1.5",
          file: "nexbot-node-0.1.5-linux-x64.tar.gz",
          key: "nexbot/releases/nexbot-v0.1.5/nexbot-node-0.1.5-linux-x64.tar.gz",
          size: 1024,
          sha256: "a".repeat(64),
          tag: "nexbot-v0.1.5",
          notes: "Linux node 0.1.5",
          publishedAt: "2026-12-23T00:00:00Z",
        },
      },
    };
    app.gateway.updates = new ClientUpdateSource({
      manifest: async () => manifest,
      signedUrl: (key) => `https://mirror.example.test/${key}`,
    });
    await app.gateway.updates.manifest();

    const headers = { Authorization: `Bearer ${token}`, "Content-Type": "application/json" };
    const paired = app.gateway.pair("Linux Build", undefined, "linux");
    const wsUrl = `${app.origin.replace(/^http/, "ws")}/dcp/v1/connect`;
    const ws1 = new WebSocket(wsUrl, { headers: { Authorization: `Bearer ${paired.token}` } });
    const received: Array<Record<string, unknown>> = [];
    ws1.on("message", (raw) => {
      try { received.push(JSON.parse(raw.toString()) as Record<string, unknown>); } catch { /* ignore */ }
    });
    try {
      await new Promise<void>((resolve, reject) => {
        ws1.once("open", () => resolve());
        ws1.once("error", reject);
      });
      ws1.send(JSON.stringify({
        type: "hello",
        policyVersion: 1,
        platform: "linux",
        nexbot: {
          version: "0.1.4",
          installKind: "linux-node",
          updatePlatform: "linux-x64",
          canRemoteUpgrade: true,
          serviceUnit: "nexbot-node.service",
          serviceScope: "user",
          runtimeMode: "service",
        },
        identity: { hostname: "build-linux", os: "Linux", release: "6.8.0", architecture: "x64", supported: ["device.info", "device.read", "device.list", "device.exec"] },
      }));
      await waitFor(() => app.gateway.isDeviceOnline(paired.deviceId));

      const statusRes = await fetch(`${app.origin}/api/devices/nexbot/status`, {
        method: "POST",
        headers,
        body: JSON.stringify({ deviceId: paired.deviceId, refresh: false }),
      });
      expect(statusRes.status).toBe(200);
      const statusPayload = await statusRes.json() as { nexbot: ManagedDeviceView["nexbot"] };
      expect(statusPayload.nexbot?.version).toBe("0.1.4");
      expect(statusPayload.nexbot?.latestVersion).toBe("0.1.5");
      expect(statusPayload.nexbot?.updateAvailable).toBe(true);
      expect(statusPayload.nexbot?.canRemoteUpgrade).toBe(true);

      const upRes = await fetch(`${app.origin}/api/devices/nexbot/upgrade`, {
        method: "POST",
        headers,
        body: JSON.stringify({ deviceId: paired.deviceId }),
      });
      expect(upRes.status).toBe(200);
      await waitFor(() => received.some((m) => m.type === "nexbot.upgrade"));
      const cmd = received.find((m) => m.type === "nexbot.upgrade")!;
      const requestId = String(cmd.requestId);
      expect(cmd.targetVersion).toBe("0.1.5");

      ws1.send(JSON.stringify({ type: "nexbot.upgrade.status", requestId, phase: "downloading", targetVersion: "0.1.5", progress: 0.5 }));
      ws1.send(JSON.stringify({ type: "nexbot.upgrade.status", requestId, phase: "restarting", targetVersion: "0.1.5", progress: 1 }));
      await waitFor(() => app.gateway.deviceNexBotInfo(paired.deviceId).upgrade?.phase === "restarting");
    } finally {
      ws1.close();
    }

    // Disconnect while restarting preserves the restarting state until the upgraded device reconnects.
    await waitFor(() => !app.gateway.isDeviceOnline(paired.deviceId));
    expect(app.gateway.deviceNexBotInfo(paired.deviceId).upgrade?.phase).toBe("restarting");

    const ws2 = new WebSocket(wsUrl, { headers: { Authorization: `Bearer ${paired.token}` } });
    try {
      await new Promise<void>((resolve, reject) => {
        ws2.once("open", () => resolve());
        ws2.once("error", reject);
      });
      ws2.send(JSON.stringify({
        type: "hello",
        policyVersion: 1,
        platform: "linux",
        nexbot: {
          version: "0.1.5",
          installKind: "linux-node",
          updatePlatform: "linux-x64",
          canRemoteUpgrade: true,
          serviceUnit: "nexbot-node.service",
          serviceScope: "user",
          runtimeMode: "service",
        },
        identity: { hostname: "build-linux", os: "Linux", release: "6.8.0", architecture: "x64", supported: ["device.info", "device.read", "device.list", "device.exec"] },
      }));
      await waitFor(() => app.gateway.isDeviceOnline(paired.deviceId));
      const finalInfo = app.gateway.deviceNexBotInfo(paired.deviceId);
      expect(finalInfo.version).toBe("0.1.5");
      expect(finalInfo.updateAvailable).toBe(false);
      expect(finalInfo.upgrade?.phase).toBe("succeeded");
    } finally {
      ws2.close();
    }
  });
});
