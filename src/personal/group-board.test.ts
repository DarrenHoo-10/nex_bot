// @vitest-environment happy-dom
import { afterEach, expect, it, vi } from "vitest";
import { api } from "./api";
import { applyBoardChanges, isWorkUpdateStatus, loadBoardPage, updateGroupWork, type GroupBoardEntry } from "./group-board";

vi.mock("./api", () => ({ api: vi.fn() }));
afterEach(() => { vi.resetAllMocks(); });

function entry(id: string, updatedSeq: number): GroupBoardEntry {
  return { id, updatedSeq, authorId: "owner", version: 1, updatedAt: 1, kind: "task", status: "open", summary: id };
}

it("combines concurrent board changes and tombstones without losing the work picker", () => {
  const works = [{ id: "work", title: "Current work", status: "active" as const, goal: "Goal", updatedAt: 10 }];
  const previous = { boardSeq: 3, entries: [entry("c", 3), entry("b", 2), entry("a", 1)], works };
  const page = { boardSeq: 6, entries: [entry("a", 6), entry("d", 5)], deletedIds: ["c"] };
  expect(applyBoardChanges(previous, page)).toEqual({
    boardSeq: 6,
    entries: [entry("a", 6), entry("d", 5), entry("b", 2)],
    works,
  });
  expect(previous.entries[0].id).toBe("c");
});

it("refreshes work metadata from the group without mixing board entries or cursors", async () => {
  const input = { groupId: "g", scope: "work" as const, workId: "w" };
  const work = { id: "w", title: "Spec", status: "idle", goal: "Read", updatedAt: 25 };
  vi.mocked(api)
    .mockResolvedValueOnce({ boardSeq: 2, entries: [entry("work", 2)] })
    .mockResolvedValueOnce({ boardSeq: 73, entries: [entry("group", 73)], works: [work] })
    .mockResolvedValueOnce({ boardSeq: 3, entries: [], deletedIds: [] });
  const first = await loadBoardPage(input);
  expect(api).toHaveBeenNthCalledWith(2, "groups/board/list", { groupId: "g", scope: "group" }, undefined);
  expect(first).toMatchObject({ works: [work], boardSeq: 2, entries: [{ id: "work" }] });
  const delta = await loadBoardPage({ ...input, afterSeq: first.boardSeq });
  expect(api).toHaveBeenCalledTimes(3);
  expect(api).toHaveBeenLastCalledWith("groups/board/list", { ...input, afterSeq: 2 }, undefined);
  expect(applyBoardChanges(first, delta).works).toEqual([work]);
});

it("keeps legacy and unknown work rows available to browse without enabling work actions", async () => {
  vi.mocked(api).mockResolvedValueOnce({ boardSeq: 0, entries: [], works: [
    { id: "root", title: "Legacy" }, { id: "w", title: "New", status: "future" }, { id: "" },
  ] });
  expect((await loadBoardPage({ groupId: "g" })).works).toEqual([
    { id: "root", title: "Legacy" }, { id: "w", title: "New" },
  ]);
});

it("supports restoring an idle work and requires acknowledgement for the intended work", async () => {
  expect(["active", "waiting", "completed", "archived", "idle", "open"].filter(isWorkUpdateStatus))
    .toEqual(["active", "waiting", "completed", "archived"]);
  const input = { groupId: "g", workId: "w", status: "active" as const, clientId: "c" };
  vi.mocked(api).mockResolvedValueOnce({ ok: true, workId: "w" }).mockResolvedValueOnce({ ok: true, workId: "other" });
  await updateGroupWork(input);
  expect(api).toHaveBeenCalledWith("groups/work", { ...input, action: "update" });
  await expect(updateGroupWork(input)).rejects.toThrow();
});

it("drops old board content when the history window expires or the cursor rewinds", () => {
  const previous = { boardSeq: 80, entries: [entry("old", 80)] };
  for (const page of [
    { boardSeq: 500, reset: true, entries: [], deletedIds: [] },
    { boardSeq: 20, entries: [], deletedIds: [] },
    { boardSeq: 90, entries: [] },
  ]) {
    expect(applyBoardChanges(previous, page).entries).toEqual([]);
  }
});
