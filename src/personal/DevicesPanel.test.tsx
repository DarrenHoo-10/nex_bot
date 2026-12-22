// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ManagedDeviceView } from "../../shared/device-telemetry";
import type { LocalDeviceState, State } from "./api";

const { apiMock, deviceStateMock } = vi.hoisted(() => ({
  apiMock: vi.fn(),
  deviceStateMock: vi.fn<() => Promise<LocalDeviceState | undefined>>(),
}));

vi.mock("./auth", () => ({
  useAccount: () => ({ status: { sessionId: "sess-cur" } }),
}));

vi.mock("./api", () => ({
  api: apiMock,
  desktop: { deviceState: deviceStateMock },
  str: (value: unknown) => String(value ?? ""),
}));

import { Devices, stabilizeOnlineDevices } from "./DevicesPanel";

function makeDevice(overrides: Partial<ManagedDeviceView> & Pick<ManagedDeviceView, "id" | "name">): ManagedDeviceView {
  return {
    kind: "computer",
    platform: "macos",
    online: true,
    isCurrent: false,
    activeSessions: 0,
    engines: [],
    ...overrides,
  };
}

function makeState(): State {
  return {
    sync: { cursor: 1, privacyEpoch: 1, coreId: "core-1", bootId: "boot-1" },
    bots: [],
    conversations: [],
    approvals: [],
    memories: [],
    delegations: [],
    devices: [],
    tasks: [],
    onlineDevices: [],
    routines: [],
    occurrences: [],
    journal: [],
    node: { status: "已连接", origin: "", root: "", exec: true, connected: true, unknownCalls: [] },
    dataDir: "",
    address: "",
    lanEnabled: false,
  };
}

afterEach(() => {
  vi.useRealTimers();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

describe("stabilizeOnlineDevices", () => {
  it("filters out offline devices, pins current device on initial load, and keeps order fixed across polls", () => {
    const mac = makeDevice({ id: "dev-mac", deviceId: "dev-mac", name: "MacBook Air", online: true });
    const win = makeDevice({ id: "dev-win", deviceId: "dev-win", name: "darren-win-1", online: true });
    const offlineBox = makeDevice({ id: "dev-off", deviceId: "dev-off", name: "Old Linux", online: false });
    const phone = makeDevice({ id: "session:s-phone", kind: "client", sessionId: "s-phone", name: "iPhone", platform: "mobile", online: true });
    const offlinePhone = makeDevice({ id: "session:s-old", kind: "client", sessionId: "s-old", name: "Old iPad", platform: "mobile", online: false });

    const first = stabilizeOnlineDevices([mac, win, offlineBox, phone, offlinePhone], [], "dev-win");
    expect(first.map((d) => d.id)).toEqual(["dev-win", "dev-mac", "session:s-phone"]);

    // Next poll flips server order (e.g. telemetry timestamp jump); existing online order must not change
    const second = stabilizeOnlineDevices([mac, win, phone], first.map((d) => d.id), "dev-win");
    expect(second.map((d) => d.id)).toEqual(["dev-win", "dev-mac", "session:s-phone"]);

    // When mac goes offline, it disappears immediately
    const third = stabilizeOnlineDevices(
      [{ ...mac, online: false }, win, phone],
      second.map((d) => d.id),
      "dev-win",
    );
    expect(third.map((d) => d.id)).toEqual(["dev-win", "session:s-phone"]);

    // When mac comes back online later, existing online devices stay put and mac appends
    const fourth = stabilizeOnlineDevices([mac, win, phone], third.map((d) => d.id), "dev-win");
    expect(fourth.map((d) => d.id)).toEqual(["dev-win", "session:s-phone", "dev-mac"]);
  });
});

describe("Devices panel", () => {
  it("hides offline devices, keeps online card positions fixed across polls, and removes cards that go offline", async () => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    vi.useFakeTimers();

    const macOnline = makeDevice({ id: "dev-mac", deviceId: "dev-mac", name: "DarrenHoo的MacBook Air", platform: "macos", online: true });
    const winOnline = makeDevice({ id: "dev-win", deviceId: "dev-win", name: "darren-win-1", platform: "windows", online: true });
    const linuxOnline = makeDevice({ id: "dev-linux-on", deviceId: "dev-linux-on", name: "Build Linux", platform: "linux", online: true });
    const linuxOffline = makeDevice({ id: "dev-linux-off", deviceId: "dev-linux-off", name: "Offline Server", platform: "linux", online: false });
    const iphoneOnline = makeDevice({ id: "session:s-iphone", kind: "client", sessionId: "s-iphone", name: "iPhone", platform: "mobile", online: true });
    const ipadOffline = makeDevice({ id: "session:s-ipad", kind: "client", sessionId: "s-ipad", name: "Offline iPad", platform: "mobile", online: false });

    deviceStateMock.mockResolvedValue({ available: true, deviceId: "dev-win", connected: true });
    apiMock
      .mockResolvedValueOnce({ sessions: [], currentSessionId: "sess-cur", devices: [macOnline, winOnline, linuxOnline, linuxOffline, iphoneOnline, ipadOffline] })
      .mockResolvedValueOnce({ sessions: [], currentSessionId: "sess-cur", devices: [linuxOnline, macOnline, winOnline, linuxOffline, iphoneOnline, ipadOffline] })
      .mockResolvedValueOnce({ sessions: [], currentSessionId: "sess-cur", devices: [{ ...macOnline, online: false }, linuxOnline, winOnline, iphoneOnline] });

    const host = document.createElement("div");
    const root = createRoot(host);
    try {
      await act(async () => {
        root.render(
          <Devices
            state={makeState()}
            run={async (fn) => { await fn(); }}
            setDialog={() => {}}
            closeDialog={() => {}}
          />,
        );
      });

      const titles = () => [...host.querySelectorAll(".nb-dev-card .nb-dev-name-row strong")].map((el) => el.textContent);
      const clientNames = () => [...host.querySelectorAll(".nb-client-row .nb-dev-name-row strong")].map((el) => el.textContent);

      expect(titles()).toEqual(["darren-win-1", "DarrenHoo的MacBook Air", "Build Linux"]);
      expect(clientNames()).toEqual(["iPhone"]);
      expect(host.textContent).toContain("4 台在线");
      // Summary stays outside .preferences-panel-heading so narrow mobile detail views still display it.
      const summaryEl = host.querySelector(".nb-devices-summary");
      expect(summaryEl).not.toBeNull();
      expect(summaryEl?.closest(".preferences-panel-heading")).toBeNull();
      expect(host.textContent).not.toContain("Offline Server");
      expect(host.textContent).not.toContain("Offline iPad");
      expect(host.textContent).not.toContain("清理离线");

      // Second poll flips non-current computer order; rendered card positions must stay locked
      await act(async () => {
        await vi.advanceTimersByTimeAsync(2000);
      });
      expect(titles()).toEqual(["darren-win-1", "DarrenHoo的MacBook Air", "Build Linux"]);

      // Third poll marks mac offline; card is removed immediately while others keep order
      await act(async () => {
        await vi.advanceTimersByTimeAsync(2000);
      });
      expect(titles()).toEqual(["darren-win-1", "Build Linux"]);
      expect(host.textContent).toContain("3 台在线");
    } finally {
      await act(async () => root.unmount());
    }
  });

  it("keeps devices visible while restarting for a background NexBot upgrade and shows NexBot version", () => {
    const restarting = makeDevice({
      id: "dev-linux",
      deviceId: "dev-linux",
      name: "Linux Node",
      platform: "linux",
      online: false,
      nexbot: {
        version: "0.1.4",
        latestVersion: "0.1.5",
        updateAvailable: true,
        canRemoteUpgrade: true,
        upgrade: { phase: "restarting", targetVersion: "0.1.5" },
      },
    });
    const list = stabilizeOnlineDevices([restarting], ["dev-linux"]);
    expect(list.map((d) => d.id)).toEqual(["dev-linux"]);
  });
});
