// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import type { ManagedDeviceView } from "../../../shared/device-telemetry";
import { emptyDispatchDefaults, emptyDispatchTarget } from "../../../shared/cli-dispatch";
import { api } from "../api";
import { fetchDispatchDefaults, fetchSnapshot, saveGlobalDispatchDefaults } from "./api";
import { GlobalDispatchDefaults } from "./DispatchDefaultsSettings";
import { deviceDisplayName, managedComputerNames, mergeCliDevices } from "./device-directory";
import { device, session } from "./fixtures";
import { groupSessions } from "./session-model";

vi.mock("../api", async (original) => ({ ...await original<typeof import("../api")>(), api: vi.fn() }));
vi.mock("./api", async (original) => ({
  ...await original<typeof import("./api")>(),
  fetchDispatchDefaults: vi.fn(), fetchSnapshot: vi.fn(), saveGlobalDispatchDefaults: vi.fn(),
}));

const win: ManagedDeviceView = {
  id: "card:win", kind: "computer", deviceId: "win", name: "Windows", platform: "windows",
  online: true, isCurrent: true, activeSessions: 0, engines: [],
};
const mac: ManagedDeviceView = {
  ...win, id: "card:mac", deviceId: "mac", name: "MacBook", platform: "macos", isCurrent: false,
};

it("dispatches only to distinct visible computers, with CLI capabilities joined by deviceId", () => {
  const agent = device({ id: "win", name: "old name", accounts: [] });
  const rows = mergeCliDevices([agent, device({ id: "removed" })], [
    win, { ...win, id: "duplicate" }, { ...mac, online: false, wakeable: true },
    { ...mac, kind: "client", deviceId: "phone", platform: "mobile" },
    { ...win, id: "session:1", deviceId: undefined },
    { ...win, deviceId: "offline", online: false },
  ], "dispatch");
  expect(rows.map((row) => row.id)).toEqual(["win", "mac"]);
  expect(rows[0]).toMatchObject({ name: "Windows", cliAgents: agent.cliAgents, accounts: [] });
  expect(rows[1]).toMatchObject({ online: false, wakeable: true, cliAgents: null });
  expect(mergeCliDevices([agent], [], "dispatch")).toEqual([]);
  expect(mergeCliDevices([agent], undefined, "dispatch")).toEqual([agent]);
});

it("keeps managed names across CLI snapshots, including sessions whose CLI device is absent", () => {
  const latest = device({ id: "win", name: "win", online: false, cliAgents: null });
  const devices = mergeCliDevices([latest], [win, mac], "sessions");
  const groups = groupSessions(devices, [session({ deviceId: "mac" }), session({ deviceId: "missing" })]);
  expect(devices[0]).toMatchObject({ name: "Windows", online: false, cliAgents: null });
  expect(groups.find((row) => row.device.id === "mac")?.device.name).toBe("MacBook");
  expect(groups.find((row) => row.device.id === "missing")?.device.name).toBe("未知设备");
  const offline = [{ ...mac, online: false }];
  const [history] = groupSessions([], [session({ deviceId: "mac", online: false })], true, managedComputerNames(offline));
  expect(history.device.name).toBe("MacBook");
  expect(mergeCliDevices([], offline, "dispatch")).toEqual([]);
  expect(deviceDisplayName({ name: "00000000-0000-4000-8000-000000000000" })).toBe("未知设备");
});

it("shows both selectors without a CLI snapshot and preserves targets through a failed refresh", async () => {
  const defaults = emptyDispatchDefaults();
  defaults.global.primary.deviceId = "win";
  defaults.global.fallback = { ...emptyDispatchTarget(), deviceId: "removed", engine: "codex" };
  vi.mocked(fetchDispatchDefaults).mockResolvedValue(defaults);
  vi.mocked(fetchSnapshot).mockRejectedValue(new Error("offline"));
  vi.mocked(api).mockResolvedValueOnce({ devices: [win, mac] }).mockRejectedValue(new Error("offline"));
  vi.mocked(saveGlobalDispatchDefaults).mockResolvedValue(defaults);
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  try {
    await act(async () => { root.render(<GlobalDispatchDefaults active variant="row" />); });
    await act(async () => { host.querySelector("button")!.click(); });
    const [primary, fallback] = document.querySelectorAll<HTMLButtonElement>('button[aria-label="默认设备"]');
    expect(primary.textContent).toContain("Windows");
    expect(fallback.textContent).toBe("设备不可用");
    expect(saveGlobalDispatchDefaults).not.toHaveBeenCalled();
    const options = () => [...document.querySelectorAll<HTMLElement>('.dd-modal [role="option"]')];
    await act(async () => { primary.click(); });
    expect(options().map((row) => row.dataset.value)).toEqual(["", "win", "mac"]);
    await act(async () => { primary.click(); });
    await act(async () => { fallback.click(); });
    expect(options().map((row) => row.dataset.value)).toEqual(["", "win", "mac"]);
    await act(async () => { options()[2].click(); });
    expect(saveGlobalDispatchDefaults).toHaveBeenCalledWith({
      primary: defaults.global.primary, fallback: { ...defaults.global.fallback, deviceId: "mac" },
    });
  } finally {
    await act(async () => { root.unmount(); });
    host.remove();
    vi.unstubAllGlobals();
  }
});
