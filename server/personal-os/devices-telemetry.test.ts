import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { randomBytes } from "node:crypto";
import { afterEach, describe, expect, it } from "vitest";
import { WebSocket } from "ws";
import { inferClientPlatform, parseDeviceTelemetry, type ManagedDeviceView } from "../../shared/device-telemetry.ts";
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
});
