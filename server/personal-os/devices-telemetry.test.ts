import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { randomBytes } from "node:crypto";
import { afterEach, describe, expect, it } from "vitest";
import { inferClientPlatform, parseDeviceTelemetry, type ManagedDeviceView } from "../../shared/device-telemetry.ts";
import { createPersonalApp } from "./index.ts";
import { collectHostTelemetry } from "./node.ts";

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
});
