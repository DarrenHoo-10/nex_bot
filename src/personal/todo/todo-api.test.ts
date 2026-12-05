import { describe, expect, it, vi } from "vitest";
import type { TodoItem } from "../../../shared/personal-todos";
import { api } from "../api";
import { newTodo, TodoCache } from "./todo-api";

vi.mock("../api", () => ({ api: vi.fn() }));
const request = vi.mocked(api);
const item = (id: string, version: number): TodoItem => ({
  ...newTodo(id, "me", "2026-12-01"), id, version, date: "2026-12-01", status: "todo",
  taskId: null, taskStatus: null, result: "", log: [], createdAt: 0, updatedAt: 0,
});

describe("shared workspace todo cache", () => {
  it("moves editable rows sequentially, stops on a conflict, and reads back partial success", async () => {
    const cache = new TodoCache();
    const rows = [item("first", 1), { ...item("locked", 3), status: "running" as const, taskId: "job" }, item("changed", 4), item("last", 1)];
    const persisted = [{ ...rows[0], date: "2026-12-05", version: 2 }, rows[1], { ...rows[2], version: 5 }, rows[3]];
    request.mockReset().mockResolvedValueOnce({}).mockRejectedValueOnce(new Error("待办已变化，请刷新")).mockResolvedValueOnce({ items: persisted });
    expect(await cache.moveToToday(rows, "2026-12-05")).toBe(false);
    expect(request.mock.calls).toEqual([
      ["todos/save", { ...rows[0], date: "2026-12-05" }],
      ["todos/save", { ...rows[2], date: "2026-12-05" }],
      ["todos"],
    ]);
    expect(cache.snapshot()).toMatchObject({ items: persisted, error: "待办已变化，请刷新", busy: false });
  });
  it("discards an older GET that resolves after the mutation refresh", async () => {
    const cache = new TodoCache();
    const before = item("t", 7);
    const after = { ...before, version: 8, status: "done" };
    let finish!: (value: unknown) => void;
    request.mockReset().mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }))
      .mockResolvedValueOnce({}).mockResolvedValueOnce({ items: [after] });
    const older = cache.refresh("cursor-1");
    expect(await cache.action(before, "complete")).toBe(true);
    finish({ items: [before] });
    await older;
    expect(cache.snapshot().items).toEqual([after]);
  });
});
