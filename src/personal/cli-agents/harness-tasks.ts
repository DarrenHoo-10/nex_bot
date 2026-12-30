import { useSyncExternalStore } from "react";
import type { CliEngine, CliHarnessStatus } from "../../../shared/cli-agents";
import { cliErrorText, installHarness, upgradeHarness } from "./api";

export type HarnessNotice =
  | { kind: "installed" }
  | { kind: "upgraded"; previousVersion?: string; version?: string; output?: string }
  | { kind: "unchanged" }
  | { kind: "error"; error: string; output?: string };

export interface DeviceHarnessTaskState {
  installing: Partial<Record<CliEngine, boolean>>;
  upgrading: Partial<Record<CliEngine, boolean>>;
  notices: Partial<Record<CliEngine, HarnessNotice>>;
  statusOverrides: Partial<Record<CliEngine, CliHarnessStatus>>;
  versionOverrides: Partial<Record<CliEngine, { version: string; current?: boolean }>>;
}

const EMPTY_STATE: DeviceHarnessTaskState = Object.freeze({
  installing: Object.freeze({}),
  upgrading: Object.freeze({}),
  notices: Object.freeze({}),
  statusOverrides: Object.freeze({}),
  versionOverrides: Object.freeze({}),
});

const states = new Map<string, DeviceHarnessTaskState>();
const listeners = new Set<() => void>();

function notify() {
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

function getDeviceState(deviceId: string): DeviceHarnessTaskState {
  return states.get(deviceId) ?? EMPTY_STATE;
}

function updateDeviceState(deviceId: string, updater: (prev: DeviceHarnessTaskState) => DeviceHarnessTaskState) {
  const prev = getDeviceState(deviceId);
  const next = updater(prev);
  if (next === prev) return;
  const empty =
    !Object.values(next.installing).some(Boolean)
    && !Object.values(next.upgrading).some(Boolean)
    && Object.keys(next.notices).length === 0
    && Object.keys(next.statusOverrides).length === 0
    && Object.keys(next.versionOverrides).length === 0;
  if (empty) states.delete(deviceId);
  else states.set(deviceId, next);
  notify();
}

export function useDeviceHarnessTasks(deviceId: string): DeviceHarnessTaskState {
  return useSyncExternalStore(subscribe, () => getDeviceState(deviceId), () => EMPTY_STATE);
}

export function clearDeviceHarnessResults(deviceId: string) {
  updateDeviceState(deviceId, (prev) => {
    const notices: Partial<Record<CliEngine, HarnessNotice>> = {};
    const statusOverrides: Partial<Record<CliEngine, CliHarnessStatus>> = {};
    const versionOverrides: Partial<Record<CliEngine, { version: string; current?: boolean }>> = {};
    for (const [engine, busy] of Object.entries(prev.installing) as Array<[CliEngine, boolean | undefined]>) {
      if (busy && prev.notices[engine]) notices[engine] = prev.notices[engine];
    }
    for (const [engine, busy] of Object.entries(prev.upgrading) as Array<[CliEngine, boolean | undefined]>) {
      if (busy && prev.notices[engine]) notices[engine] = prev.notices[engine];
    }
    return {
      installing: prev.installing,
      upgrading: prev.upgrading,
      notices,
      statusOverrides,
      versionOverrides,
    };
  });
}

export function startHarnessInstall(deviceId: string, engine: CliEngine) {
  const current = getDeviceState(deviceId);
  if (current.installing[engine] || current.upgrading[engine]) return;
  updateDeviceState(deviceId, (prev) => {
    const notices = { ...prev.notices };
    delete notices[engine];
    return {
      ...prev,
      installing: { ...prev.installing, [engine]: true },
      notices,
    };
  });
  void installHarness(deviceId, engine).then(
    (installed) => {
      updateDeviceState(deviceId, (prev) => {
        const installing = { ...prev.installing };
        delete installing[engine];
        const versionOverrides = { ...prev.versionOverrides };
        delete versionOverrides[engine];
        return {
          ...prev,
          installing,
          statusOverrides: { ...prev.statusOverrides, [engine]: installed },
          versionOverrides,
          notices: { ...prev.notices, [engine]: { kind: "installed" } },
        };
      });
    },
    (err) => {
      updateDeviceState(deviceId, (prev) => {
        const installing = { ...prev.installing };
        delete installing[engine];
        return {
          ...prev,
          installing,
          notices: { ...prev.notices, [engine]: { kind: "error", error: cliErrorText(err, "安装失败") } },
        };
      });
    },
  );
}

export function startHarnessUpgrade(deviceId: string, engine: CliEngine) {
  const current = getDeviceState(deviceId);
  if (current.installing[engine] || current.upgrading[engine]) return;
  updateDeviceState(deviceId, (prev) => {
    const notices = { ...prev.notices };
    delete notices[engine];
    return {
      ...prev,
      upgrading: { ...prev.upgrading, [engine]: true },
      notices,
    };
  });
  void upgradeHarness(deviceId, engine).then(
    (res) => {
      updateDeviceState(deviceId, (prev) => {
        const upgrading = { ...prev.upgrading };
        delete upgrading[engine];
        const versionOverrides = res.version
          ? { ...prev.versionOverrides, [engine]: { version: res.version, current: res.current } }
          : prev.versionOverrides;
        const notice: HarnessNotice | undefined = !res.ok
          ? { kind: "error", error: res.error || "升级失败", output: res.output }
          : res.upgraded && res.version && res.previousVersion && res.version !== res.previousVersion
            ? { kind: "upgraded", previousVersion: res.previousVersion, version: res.version, output: res.output }
            : res.current ? undefined : { kind: "unchanged" };
        const notices = { ...prev.notices };
        if (notice) notices[engine] = notice;
        else delete notices[engine];
        return {
          ...prev,
          upgrading,
          versionOverrides,
          notices,
        };
      });
    },
    (err) => {
      updateDeviceState(deviceId, (prev) => {
        const upgrading = { ...prev.upgrading };
        delete upgrading[engine];
        return {
          ...prev,
          upgrading,
          notices: {
            ...prev.notices,
            [engine]: { kind: "error", error: cliErrorText(err, "升级失败") },
          },
        };
      });
    },
  );
}

export function applyHarnessTaskOverrides(
  harnesses: readonly CliHarnessStatus[],
  tasks: DeviceHarnessTaskState,
): CliHarnessStatus[] {
  return harnesses.map((item) => {
    const replaced = tasks.statusOverrides[item.engine];
    const base = replaced ?? item;
    const ver = tasks.versionOverrides[item.engine];
    if (!ver) return base;
    return {
      ...base,
      installed: true,
      version: ver.version,
      updateAvailable: ver.current ? false : undefined,
    };
  });
}

export function resetHarnessTasksForTests() {
  states.clear();
  notify();
}
