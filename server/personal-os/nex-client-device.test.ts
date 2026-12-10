import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ClientDevice, consentScope, REFRESH_LEAD_MS } from "../../electron/nex-client-device.mjs";

// Control of a computer follows its login: there is no pause, and a pause an earlier client
// stored is dropped so that computer connects again after the update.
describe("ClientDevice control", () => {
  const cleanups: Array<() => void> = [];
  afterEach(() => { for (const cleanup of cleanups.splice(0)) cleanup(); });

  function setup(options: { machineId?: string; sessionRefreshed?: (next: unknown) => unknown } = {}) {
    const directory = mkdtempSync(path.join(os.tmpdir(), "nex-client-device-"));
    const safeStorage = { encryptString: (text: string) => Buffer.from(text, "utf8"), decryptString: (bytes: Buffer) => bytes.toString("utf8") };
    const session = { origin: "https://core.test", name: "测试电脑", token: "login-token", coreId: "core-1", sessionId: "session-1", expiresAt: Date.now() + 3_600_000 };
    const request = vi.fn(async (_origin: string, route: string) => {
      if (route === "/api/session") return { authenticated: true, sessionId: session.sessionId, coreId: session.coreId };
      if (route === "/api/state") return { sync: { coreId: "workspace-1" }, devices: [] };
      if (route === "/api/devices") return { deviceId: "device-1", token: "device-token" };
      if (route === "/api/auth/refresh") return { token: session.token, sessionId: session.sessionId, coreId: session.coreId, expiresAt: session.expiresAt };
      throw new Error("unexpected " + route);
    });
    const configure = vi.fn();
    const createNode = vi.fn(() => ({ node: { computer: { available: () => false }, configure, publicState: () => ({ connected: true, deviceId: "device-1", status: "在线" }) }, close: async () => {} }));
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
    expect(JSON.parse(readFileSync(consentFile, "utf8"))).toEqual({ allowed: true });
  });

  it("sends machineId when pairing and stops looping refresh at an unextendable expiry ceiling", async () => {
    const sessionRefreshed = vi.fn();
    const { device, session, request } = setup({ machineId: "a1234567-1234-4234-8234-123456789012", sessionRefreshed });
    session.expiresAt = Date.now() + REFRESH_LEAD_MS - 60_000;
    await device.start(session);
    expect(request).toHaveBeenCalledWith(
      session.origin,
      "/api/devices",
      expect.objectContaining({ name: session.name, machineId: "a1234567-1234-4234-8234-123456789012" }),
      session.token,
    );
    const internals = device as unknown as { generation: number; refreshAfter: number; refreshSession(epoch: number): Promise<void> };
    await internals.refreshSession(internals.generation);
    internals.refreshAfter = 0;
    await internals.refreshSession(internals.generation);
    const refreshCalls = request.mock.calls.filter(([, route]) => route === "/api/auth/refresh");
    expect(refreshCalls).toHaveLength(1);
    expect(sessionRefreshed).not.toHaveBeenCalled();
  });
});
