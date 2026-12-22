// @vitest-environment happy-dom
import { expect, it } from "vitest";
import type { Job, State } from "./api";
import { indexContactActivity } from "./components/ContactSidebar";
import { refreshHistory, reuseWorkspaceRows } from "./workspace-sync";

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
