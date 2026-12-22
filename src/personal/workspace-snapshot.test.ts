// @vitest-environment happy-dom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { State } from "./api";
import { authorizeLocalCache, clearLocalCache, localCacheScope, readLocalCache, scheduleWorkspaceSnapshot } from "./local-content-cache";

const sync = { coreId: "core", bootId: "boot", cursor: 1, privacyEpoch: 1 };
const state: State = {
  sync, bots: [], tasks: [], approvals: [], conversations: [], memories: [], delegations: [], devices: [], onlineDevices: [],
  routines: [], occurrences: [], journal: [], dataDir: "", address: "", lanEnabled: false,
  node: { status: "", origin: "", root: "", exec: false, connected: false, unknownCalls: [] },
};
const saved = { current: undefined as string | undefined };
let cleanup: (() => void) | undefined;

beforeEach(() => {
  vi.useFakeTimers();
  saved.current = undefined;
  authorizeLocalCache(sync, "session");
});
afterEach(() => {
  cleanup?.();
  clearLocalCache();
  vi.useRealTimers();
});

it("reschedules a cancelled signature and marks only the enqueued snapshot", async () => {
  const scope = localCacheScope()!;
  const cancel = scheduleWorkspaceSnapshot(scope, state, "same", saved, () => true);
  vi.advanceTimersByTime(250);
  cancel?.();
  expect(saved.current).toBeUndefined();
  const next = { ...state };
  cleanup = scheduleWorkspaceSnapshot(scope, next, "same", saved, () => true);
  vi.advanceTimersByTime(500);
  expect(saved.current).toBeDefined();
  expect(await readLocalCache(scope, "workspace-state", true)).toBe(next);
  expect(scheduleWorkspaceSnapshot(scope, next, "same", saved, () => true)).toBeUndefined();
});

it("hands off the pending snapshot on pagehide", async () => {
  const scope = localCacheScope()!;
  cleanup = scheduleWorkspaceSnapshot(scope, state, "pending", saved, () => true);
  window.dispatchEvent(new Event("pagehide"));
  expect(await readLocalCache(scope, "workspace-state", true)).toBe(state);
});

it.each(["logout", "reauthorize", "rewind"])("discards the delayed snapshot after %s", change => {
  let current = true;
  cleanup = scheduleWorkspaceSnapshot(localCacheScope()!, state, "old", saved, () => current);
  if (change === "rewind") current = false;
  else clearLocalCache();
  if (change === "reauthorize") authorizeLocalCache(sync, "session");
  window.dispatchEvent(new Event("pagehide"));
  vi.advanceTimersByTime(500);
  expect(saved.current).toBeUndefined();
});
