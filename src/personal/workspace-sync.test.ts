// @vitest-environment happy-dom
import { expect, it } from "vitest";
import type { Job, State } from "./api";
import { indexContactActivity } from "./components/ContactSidebar";
import { canAppendHistory, isExplicitRewindEvent, isOlderSync, isPrivacyUpdate, mergeHistoryMessages, refreshHistory, reuseWorkspaceRows, sameDurableHistory, syncWorkspaceId } from "./workspace-sync";

const sync = { coreId: "core", bootId: "boot", cursor: 7, privacyEpoch: 1 };
const job: Job = {
  id: "one", stage: "running", botId: "a", title: "background", taskId: null, originTaskId: null,
  todoId: null, todoVersion: null, todoStatus: null, progress: null, createdAt: 1, endedAt: null,
  latestReport: { id: "report", state: "done", messageId: null, summary: "first", question: null, createdAt: 1 },
};

it("shares equal workspace sections while checking order and nested fields independently of cursor", () => {
  const previous: State = {
    sync, bots: [{ id: "a", unread_count: 1 }, { id: "b" }], tasks: [{ status: "running" }],
    approvals: [{ bot_id: "a" }], jobs: [job],
    conversations: [], memories: [], delegations: [], devices: [], onlineDevices: [], routines: [], occurrences: [],
    journal: [], dataDir: "", address: "", lanEnabled: false,
    node: { status: "", origin: "", root: "", exec: false, connected: false, unknownCalls: [] },
  };
  const next = structuredClone(previous);
  next.sync.cursor++;
  const shared = reuseWorkspaceRows(previous, next);
  for (const key of ["bots", "tasks", "approvals", "jobs"] as const) expect(shared[key]).toBe(previous[key]);
  expect(shared.sync).toBe(next.sync);
  next.sync.cursor--;
  next.bots.reverse();
  next.tasks[0].status = "failed";
  next.jobs![0].latestReport!.summary = "changed";
  const changed = reuseWorkspaceRows(previous, next);
  expect(changed.bots).toBe(next.bots);
  expect(changed.tasks).toBe(next.tasks);
  expect(changed.jobs).toBe(next.jobs);
  expect(changed.approvals).toBe(previous.approvals);
  next.sync.privacyEpoch++;
  expect(reuseWorkspaceRows(previous, next)).toBe(next);
});

it("hides only messages withdrawn since the last sync and reads the whole window again", () => {
  const messages = Array.from({ length: 50 }, (_, i) => ({ id: `m${i + 5}`, seq: i + 5 }));
  const entry = { botId: "a", key: "a", messages, sync, olderEnd: false };
  const next = { ...sync, privacyEpoch: 3, removed: [{ epoch: 1, ids: ["m6"] }, { epoch: 3, ids: ["m5", "m7"] }] };
  const { scrub, update, removed } = refreshHistory(sync, next);
  expect(removed).toEqual(["m5", "m7"]);
  const kept = update(entry);
  expect(kept.messages.map(row => row.seq).slice(0, 3)).toEqual([6, 8, 9]);
  expect(kept).toMatchObject({ refreshFrom: 5, unverified: true, sync: { privacyEpoch: 3 } });
  // A short window with earlier history asks for the latest page instead.
  expect(update({ ...entry, messages: messages.slice(0, 40) }).sync.privacyEpoch).toBe(1);
  expect(update({ ...entry, messages: messages.slice(0, 40), olderEnd: true }).sync.privacyEpoch).toBe(3);
  const others = messages.slice(10);
  expect(scrub(others)).toBe(others);
});

it("keeps the first eligible task and job and excludes external group activity", () => {
  const task = { bot_id: "a", origin: "owner", status: "running" };
  const { chats, background, pending } = indexContactActivity({
    tasks: [{ ...task, status: "succeeded" }, { ...task, origin: "bot" }, { ...task, external_group: "1" }, task, { ...task, id: "later" }],
    jobs: [{ ...job, externalGroup: true }, { ...job, stage: "done" }, job, { ...job, id: "last" }],
    approvals: [{ bot_id: "a", external_group: 1 }, { bot_id: "b" }],
  });
  expect(chats.get("a")).toBe(task);
  expect(background.get("a")).toBe(job);
  expect(pending).toEqual(new Set(["b"]));
});

it("detects stale sync snapshots while allowing Core restarts with a new bootId", () => {
  const current = { coreId: "core-a", bootId: "boot-2", cursor: 12, revision: 4, privacyEpoch: 2 };
  // Older privacy epoch, older cursor (even on another boot), or older same-boot revision are stale.
  expect(isOlderSync({ ...current, privacyEpoch: 1, cursor: 99 }, current)).toBe(true);
  expect(isOlderSync({ ...current, bootId: "boot-1", cursor: 11, revision: 99 }, current)).toBe(true);
  expect(isOlderSync({ ...current, revision: 3 }, current)).toBe(true);
  // Same snapshot or newer revision/cursor/privacyEpoch are not stale.
  expect(isOlderSync(current, current)).toBe(false);
  expect(isOlderSync({ ...current, revision: 5 }, current)).toBe(false);
  expect(isOlderSync({ ...current, cursor: 13, revision: 0 }, current)).toBe(false);
  expect(isOlderSync({ ...current, privacyEpoch: 3, cursor: 0 }, current)).toBe(false);
  // Single Core restart: new bootId resets revision to 0 while preserving coreId, privacyEpoch and cursor >= previous.
  expect(isOlderSync({ coreId: "core-a", bootId: "boot-3", cursor: 12, revision: 0, privacyEpoch: 2 }, current)).toBe(false);
  // Different Core, different workspaceCoreId under shared public coreId, or missing id never compares as older.
  expect(isOlderSync({ ...current, coreId: "core-b", cursor: 0, privacyEpoch: 0 }, current)).toBe(false);
  expect(isOlderSync({ ...current, coreId: "" }, current)).toBe(false);
  const wsA = { coreId: "shared-public", workspaceCoreId: "ws-a", bootId: "b1", cursor: 12, revision: 4, privacyEpoch: 2 };
  const wsB = { coreId: "shared-public", workspaceCoreId: "ws-b", bootId: "b1", cursor: 1, revision: 0, privacyEpoch: 1 };
  expect(syncWorkspaceId(wsA)).toBe("ws-a");
  expect(sameDurableHistory(wsA, wsB)).toBe(false);
  expect(isOlderSync(wsB, wsA)).toBe(false);
  expect(isPrivacyUpdate(wsB, wsA)).toBe(false);
});

it("recognizes explicit SSE rewind on a new bootId while rejecting stale same-boot or non-reset frames", () => {
  const current = { coreId: "shared-public", workspaceCoreId: "ws-a", bootId: "boot-1", cursor: 12, revision: 4, privacyEpoch: 2 };
  // Legal DB restore rewind: new bootId + reset:true + revision present (ClientSync.event) with lower cursor or privacyEpoch.
  expect(isExplicitRewindEvent({ ...current, bootId: "boot-2", cursor: 3, revision: 0, reset: true }, current)).toBe(true);
  expect(isExplicitRewindEvent({ ...current, bootId: "boot-2", privacyEpoch: 1, cursor: 15, revision: 0, reset: true }, current)).toBe(true);
  // Same bootId with revision defined is NOT a legal rewind even if reset:true.
  expect(isExplicitRewindEvent({ ...current, cursor: 3, revision: 1, reset: true }, current)).toBe(false);
  // Missing reset:true on another bootId is treated as stale, not an explicit rewind.
  expect(isExplicitRewindEvent({ ...current, bootId: "boot-2", cursor: 3, revision: 0 }, current)).toBe(false);
  // Different workspaceCoreId under shared public coreId is never a rewind of ws-a.
  expect(isExplicitRewindEvent({ ...current, workspaceCoreId: "ws-b", bootId: "boot-2", cursor: 1, revision: 0, reset: true }, current)).toBe(false);
});

it("merges catch-up history messages without duplicating existing seqs or ids", () => {
  const existing = [{ id: "m1", seq: 1, text: "a" }, { id: "m2", seq: 2, text: "b" }];
  expect(mergeHistoryMessages(existing, [])).toBe(existing);
  expect(mergeHistoryMessages(existing, [{ id: "m1", seq: 1 }, { id: "m2", seq: 2 }])).toBe(existing);
  const merged = mergeHistoryMessages(existing, [
    { id: "m2", seq: 2, text: "dup" },
    { id: "m-old", seq: 1, text: "stale-seq" },
    { id: "m3", seq: 3, text: "c" },
    { id: "m3", seq: 3, text: "dup-in-batch" },
    { id: "m3-copy", seq: 3, text: "overlapping sequence" },
    { id: "m4", seq: 4, text: "d" },
  ]);
  expect(merged.map((row) => row.id)).toEqual(["m1", "m2", "m3", "m4"]);
  const unsequenced = mergeHistoryMessages([{ id: "a" }], [{ id: "a" }, { id: "b" }]);
  expect(unsequenced.map((row) => row.id)).toEqual(["a", "b"]);
});

it("rejects a cached tail after deletion or a workspace change, and keeps it on a normal restart", () => {
  const current = { ...sync, workspaceCoreId: "ws-a" };
  const cached = { botId: "bot", key: "chat", sync: current, messages: [{ id: "m1", seq: 5 }] };
  expect(canAppendHistory(cached, "chat", { sync: current, historySeq: 0 })).toBe(false);
  expect(canAppendHistory(cached, "chat", { sync: current, historySeq: 4 })).toBe(false);
  expect(canAppendHistory(cached, "chat", { sync: { ...current, bootId: "new" }, historySeq: 5 })).toBe(true);
  expect(canAppendHistory(cached, "chat", { sync: { ...current, privacyEpoch: 2 } })).toBe(false);
  expect(canAppendHistory(cached, "chat", { sync: { ...current, workspaceCoreId: "ws-b" } })).toBe(false);
  expect(canAppendHistory(cached, "chat", { sync: { ...current, coreId: "other" } })).toBe(false);
});
