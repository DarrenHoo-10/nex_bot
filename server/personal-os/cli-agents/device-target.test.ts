import { describe, expect, it } from "vitest";
import { CLI_ENGINES, CLI_FEATURES, type CliAgentsCapability } from "../../../shared/cli-agents.ts";
import {
  accountDeviceTargets, deviceTargets, remoteCwd, selectDevice, selectDeviceById, validateTargetEngine,
  type DeviceTarget,
} from "./device-target.ts";
import { CliOpError, type CliAgentHub } from "./hub.ts";

function fakeHub(
  rows: Array<{ id: string; name: string; platform: string; capability?: CliAgentsCapability }>,
): CliAgentHub {
  return {
    sessionOpenDevices: () => rows,
    accountDesktopDevices: () => rows,
  } as unknown as CliAgentHub;
}

const fullCap = (overrides: Partial<CliAgentsCapability> = {}): CliAgentsCapability => ({
  version: 1,
  engines: [...CLI_ENGINES],
  features: [...CLI_FEATURES],
  terminal: { name: "herdr-core", version: "0.1.21", ready: true },
  ...overrides,
});

describe("device-target", () => {
  it("computes device targets with SUPPORTED_TEAM_ENGINES, enabledEngines, terminal readiness, and upgrade flags", () => {
    const hub = fakeHub([
      { id: "dev-win", name: "Win PC", platform: "windows", capability: fullCap() },
      { id: "dev-mac", name: "Mac Air", platform: "macos", capability: fullCap({ terminal: { name: "herdr-core", version: "0.1.21", ready: false } }) },
      { id: "dev-old-team", name: "Old Team", platform: "linux", capability: fullCap({ features: CLI_FEATURES.filter((f) => f !== "team") }) },
      { id: "dev-old-perm", name: "Old Perm", platform: "linux", capability: fullCap({ features: CLI_FEATURES.filter((f) => f !== "permissions") }) },
      { id: "dev-off", name: "Offline Box", platform: "linux", capability: undefined },
    ]);

    const targets = deviceTargets(hub, "dev-win", ["claude", "agy"]);
    expect(targets).toEqual([
      { id: "dev-win", name: "Win PC", platform: "windows", current: true, online: true, status: "online", wakeable: false, needsUpgrade: false, engines: ["claude", "agy"] },
      { id: "dev-mac", name: "Mac Air", platform: "macos", current: false, online: true, status: "online", wakeable: false, needsUpgrade: false, engines: ["agy"] },
      { id: "dev-old-team", name: "Old Team", platform: "linux", current: false, online: true, status: "online", wakeable: false, needsUpgrade: true, engines: [] },
      { id: "dev-old-perm", name: "Old Perm", platform: "linux", current: false, online: true, status: "online", wakeable: false, needsUpgrade: true, engines: [] },
      { id: "dev-off", name: "Offline Box", platform: "linux", current: false, online: false, status: "offline", wakeable: false, needsUpgrade: false, engines: [] },
    ]);
    // zcode is never included even if passed in enabledEngines
    const withZcode = deviceTargets(hub, "dev-win", ["claude", "codex", "agy", "zcode"]);
    expect(withZcode[0]!.engines).toEqual(["claude", "codex", "agy"]);
    expect(withZcode[0]!.engines).not.toContain("zcode");
  });

  it("throws device_offline if the source device itself has no live capability", () => {
    const hub = fakeHub([{ id: "dev-win", name: "Win PC", platform: "windows", capability: undefined }]);
    expect(() => deviceTargets(hub, "dev-win", ["claude"])).toThrow(CliOpError);
  });

  it("selects target devices strictly by ID or unique case-insensitive name", () => {
    const devices: DeviceTarget[] = [
      { id: "d1", name: "Win PC", platform: "windows", current: true, online: true, status: "online", wakeable: false, needsUpgrade: false, engines: ["claude"] },
      { id: "d2", name: "Mac Air", platform: "macos", current: false, online: true, status: "online", wakeable: false, needsUpgrade: false, engines: ["codex"] },
      { id: "d3", name: "Build", platform: "linux", current: false, online: true, status: "online", wakeable: false, needsUpgrade: false, engines: ["codex"] },
      { id: "d4", name: "build", platform: "linux", current: false, online: false, status: "offline", wakeable: false, needsUpgrade: false, engines: [] },
      { id: "d5", name: "Offline", platform: "macos", current: false, online: false, status: "offline", wakeable: false, needsUpgrade: false, engines: [] },
      { id: "d6", name: "Grok 云电脑", platform: "linux", current: false, online: false, status: "sleeping", wakeable: true, wakeState: "idle", needsUpgrade: false, engines: ["claude", "codex"] },
      { id: "d7", name: "Broken Cloud", platform: "linux", current: false, online: false, status: "offline", wakeable: false, wakeState: "failed", needsUpgrade: false, engines: [] },
    ];

    expect(selectDevice(devices, undefined).id).toBe("d1");
    expect(selectDevice(devices, "d2").id).toBe("d2");
    expect(selectDevice(devices, "mac air").id).toBe("d2");
    expect(selectDevice(devices, "d3").id).toBe("d3");

    expect(() => selectDevice(devices, "Build")).toThrow(/同名/);
    expect(() => selectDevice(devices, "d5")).toThrow(/离线/);
    expect(() => selectDevice(devices, "d6")).toThrow(/正在休眠.*nex wake/);
    expect(selectDevice(devices, "d6", { allowSleeping: true }).id).toBe("d6");
    expect(selectDevice(devices, "Grok 云电脑", { allowSleeping: true }).status).toBe("sleeping");
    expect(() => selectDevice(devices, "d7", { allowSleeping: true })).toThrow(/唤醒已失效/);
    expect(() => selectDevice(devices, "missing")).toThrow(/找不到/);
    expect(() => selectDevice(devices, "")).toThrow(/nex devices/);
    expect(() => selectDevice(devices, "bad\u0000name")).toThrow(/nex devices/);
  });

  it("maps sleeping wakeable cloud computers with cached engines for read-only discovery", () => {
    const hub = {
      sessionOpenDevices: () => [
        { id: "dev-mac", name: "Mac Air", platform: "macos", capability: fullCap() },
        { id: "dev-grok", name: "Grok 云电脑", platform: "linux", wakeable: true, wakeState: "idle" as const, cachedCapability: fullCap({ engines: ["claude", "codex", "pi"] }) },
        { id: "dev-broken", name: "Broken Grok", platform: "linux", wakeable: false, wakeState: "failed" as const, wakeError: "唤醒已失效，请重新绑定" },
      ],
      accountDesktopDevices: () => [],
    } as unknown as CliAgentHub;
    const targets = deviceTargets(hub, "dev-mac", ["claude", "codex", "pi"]);
    expect(targets.find((d) => d.id === "dev-grok")).toEqual({
      id: "dev-grok",
      name: "Grok 云电脑",
      platform: "linux",
      current: false,
      online: false,
      status: "sleeping",
      wakeable: true,
      wakeState: "idle",
      needsUpgrade: false,
      engines: ["claude", "codex", "pi"],
    });
    expect(targets.find((d) => d.id === "dev-broken")).toMatchObject({
      status: "offline",
      wakeable: false,
      wakeState: "failed",
      engines: [],
    });
  });

  it("selects persisted device_id strictly by ID without falling back to device name", () => {
    const devices: DeviceTarget[] = [
      { id: "d1", name: "Win PC", platform: "windows", current: true, online: true, status: "online", wakeable: false, needsUpgrade: false, engines: ["claude"] },
      // Deliberately name another online device with the exact ID of a missing/offline device.
      { id: "d2", name: "dev-missing", platform: "macos", current: false, online: true, status: "online", wakeable: false, needsUpgrade: false, engines: ["codex"] },
      { id: "d3", name: "dev-offline", platform: "linux", current: false, online: true, status: "online", wakeable: false, needsUpgrade: false, engines: ["codex"] },
      { id: "dev-offline", name: "Real Offline", platform: "linux", current: false, online: false, status: "offline", wakeable: false, needsUpgrade: false, engines: [] },
      { id: "dev-sleep", name: "Grok 云电脑", platform: "linux", current: false, online: false, status: "sleeping", wakeable: true, needsUpgrade: false, engines: ["claude"] },
    ];

    expect(selectDeviceById(devices, "d1").id).toBe("d1");
    expect(selectDeviceById(devices, "d2").id).toBe("d2");
    expect(() => selectDeviceById(devices, "dev-missing")).toThrow(/找不到/);
    expect(() => selectDeviceById(devices, "dev-offline")).toThrow(/离线/);
    expect(() => selectDeviceById(devices, "dev-sleep")).toThrow(/正在休眠/);
    expect(selectDeviceById(devices, "dev-sleep", { allowSleeping: true }).id).toBe("dev-sleep");
    expect(() => selectDeviceById(devices, "")).toThrow(/无效/);
    expect(() => selectDeviceById(devices, "bad\u0000id")).toThrow(/无效/);
  });

  it("resolves accountDeviceTargets without requiring current device online and validates target engines consistently", () => {
    const capReady = fullCap();
    const capNoTerm = fullCap({ terminal: { name: "herdr-core", version: "0.1.21", ready: false } });
    const capOld = fullCap({ features: CLI_FEATURES.filter((f) => f !== "permissions") });
    const hub = fakeHub([
      { id: "dev-lead", name: "Lead Off", platform: "windows", capability: undefined },
      { id: "dev-mac", name: "Mac Air", platform: "macos", capability: capReady },
      { id: "dev-noterm", name: "No Term", platform: "linux", capability: capNoTerm },
      { id: "dev-old", name: "Old Node", platform: "linux", capability: capOld },
    ]);

    const targets = accountDeviceTargets(hub, "dev-lead", ["claude", "agy"]);
    expect(targets.find((d) => d.id === "dev-mac")?.engines).toEqual(["claude", "agy"]);
    expect(targets.find((d) => d.id === "dev-noterm")?.engines).toEqual(["agy"]);

    const mac = targets.find((d) => d.id === "dev-mac")!;
    const noTerm = targets.find((d) => d.id === "dev-noterm")!;
    const old = targets.find((d) => d.id === "dev-old")!;
    const leadOff = targets.find((d) => d.id === "dev-lead")!;

    expect(validateTargetEngine(mac, capReady, "claude", ["claude", "agy"], "Claude")).toEqual({ ok: true });
    expect(validateTargetEngine(mac, capReady, "codex", ["claude", "agy"], "Codex")).toMatchObject({ ok: false, error: expect.stringContaining("停用") });
    expect(validateTargetEngine(noTerm, capNoTerm, "claude", ["claude", "agy"], "Claude")).toMatchObject({ ok: false, error: expect.stringContaining("终端未就绪") });
    expect(validateTargetEngine(noTerm, capNoTerm, "agy", ["claude", "agy"], "AGY")).toEqual({ ok: true });
    expect(validateTargetEngine(old, capOld, "agy", ["claude", "agy"], "AGY")).toMatchObject({ ok: false, error: expect.stringContaining("升级") });
    expect(validateTargetEngine(leadOff, undefined, "agy", ["claude", "agy"], "AGY")).toMatchObject({ ok: false });
  });

  it("validates and expands remote cwd for POSIX and Windows targets", () => {
    expect(() => remoteCwd("macos", undefined)).toThrow(/跨设备派发工人/);
    expect(() => remoteCwd("macos", "")).toThrow(/跨设备派发工人/);
    expect(remoteCwd("macos", "/Users/me/Projects/app")).toBe("/Users/me/Projects/app");
    expect(remoteCwd("windows", "D:\\Projects\\app")).toBe("D:\\Projects\\app");

    // Rejects wrong platform, relative paths, dot segments, UNC shares, padding, and control chars
    for (const bad of ["relative", "C:/repo", "~/../other", "/repo/../other", "/repo/.", "//host/share", " /repo", "/repo\n"]) {
      expect(() => remoteCwd("macos", bad), `macos:${bad}`).toThrow(CliOpError);
    }
    for (const bad of ["relative", "/unix/only", "\\\\server\\share", "C:\\repo\\..\\other", "C:\\repo\\."]) {
      expect(() => remoteCwd("windows", bad), `windows:${bad}`).toThrow(CliOpError);
    }

    // Home expansion requests target roots first, then expands using the unique non-root entry
    expect(remoteCwd("macos", "~/Projects/My App")).toBeNull();
    expect(remoteCwd("macos", "~/Projects/My App", {
      path: "",
      exists: true,
      entries: [{ name: "/", path: "/" }, { name: "home", path: "/Users/other" }],
    })).toBe("/Users/other/Projects/My App");

    expect(remoteCwd("windows", "~\\Projects\\app")).toBeNull();
    expect(remoteCwd("windows", "~\\Projects\\app", {
      path: "",
      exists: true,
      entries: [{ name: "C:\\", path: "C:\\" }, { name: "home", path: "C:\\Users\\dev" }],
    })).toBe("C:\\Users\\dev\\Projects\\app");

    expect(() => remoteCwd("macos", "~", {
      path: "",
      exists: true,
      entries: [{ name: "/", path: "/" }],
    })).toThrow(/主目录/);
  });
});
