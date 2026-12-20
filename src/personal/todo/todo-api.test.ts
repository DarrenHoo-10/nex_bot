import { describe, expect, it, vi } from "vitest";
import type { TodoItem } from "../../../shared/personal-todos";
import { api } from "../api";
import { batchResultText, moveResultText, newTodo, TodoCache } from "./todo-api";

vi.mock("../api", () => ({ api: vi.fn() }));
const request = vi.mocked(api);
const item = (id: string, version: number): TodoItem => ({
  ...newTodo(id, "me", "2026-12-01"), id, version, date: "2026-12-01", status: "todo",
  taskId: null, taskStatus: null, result: "", log: [], createdAt: 0, updatedAt: 0,
});

describe("shared workspace todo cache", () => {
  it("continues after a server error and stops on the HTTP adapter's 409, retaining all earlier outcomes", async () => {
    const cache = new TodoCache();
    const rows = [item("first", 1), { ...item("locked", 3), status: "running" as const, taskId: "job" },
      item("failed", 1), item("another", 2), item("conflict", 4), item("last", 1)];
    const today = "2026-12-05";
    const persisted = rows.map(row => ["first", "another"].includes(row.id) ? { ...row, date: today, version: row.version + 1 } : row);
    const actual = await vi.importActual<typeof import("../api")>("../api");
    request.mockReset().mockImplementation(actual.api);
    const fetch = vi.spyOn(globalThis, "fetch")
      .mockResolvedValueOnce(Response.json({}))
      .mockResolvedValueOnce(Response.json({ error: "保存失败" }, { status: 500 }))
      .mockResolvedValueOnce(Response.json({}))
      .mockResolvedValueOnce(Response.json({ error: "待办已变化，请刷新" }, { status: 409 }))
      .mockResolvedValueOnce(Response.json({ items: persisted }));
    try {
      const result = await cache.moveToToday(rows, today);
      expect(result).toEqual({ moved: 2, failed: 2, unattempted: 1 });
      expect(moveResultText(result!)).toBe("已改到今天 2 项，2 项未能修改，1 项需重试");
      expect(request.mock.calls).toEqual([
        ["todos/save", { ...rows[0], date: today }],
        ["todos/save", { ...rows[2], date: today }],
        ["todos/save", { ...rows[3], date: today }],
        ["todos/save", { ...rows[4], date: today }],
        ["todos"],
      ]);
      expect(cache.snapshot()).toMatchObject({ items: persisted, error: "", busy: false });
    } finally { fetch.mockRestore(); }
  });
  it("only reports the moved count when every save succeeds", () => {
    expect(moveResultText({ moved: 3, failed: 0, unattempted: 0 })).toBe("已改到今天 3 项");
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
  it("runs batch actions once per eligible item, skips running/already-matched items, and reloads once", async () => {
    const cache = new TodoCache();
    const open = item("a", 1);
    const done = { ...item("b", 2), status: "done" as const };
    const running = { ...item("c", 3), status: "running" as const, taskId: "job" };
    const after = [{ ...open, status: "done" as const, version: 2 }, done, running];
    request.mockReset()
      .mockResolvedValueOnce({})
      .mockResolvedValueOnce({ items: after });
    const result = await cache.batchAction([open, done, running], "complete");
    expect(result).toEqual({ done: 1, skipped: 2, failed: 0, unattempted: 0 });
    expect(batchResultText("已完成", result!)).toBe("已完成 1 项，2 项已跳过");
    expect(request.mock.calls).toHaveLength(2);
    expect(request.mock.calls[0]?.[0]).toBe("todos/action");
    expect(request.mock.calls[0]?.[1]).toMatchObject({ id: "a", version: 1, action: "complete" });
    expect(request.mock.calls[1]).toEqual(["todos"]);
  });
  it("returns immediately without network calls when batchUpdate has only locked items", async () => {
    const cache = new TodoCache();
    const running = { ...item("c", 3), status: "running" as const, taskId: "job" };
    request.mockReset();
    const result = await cache.batchUpdate([running], { priority: "高" });
    expect(result).toEqual({ done: 0, skipped: 1, failed: 0, unattempted: 0 });
    expect(request.mock.calls).toHaveLength(0);
  });
});
