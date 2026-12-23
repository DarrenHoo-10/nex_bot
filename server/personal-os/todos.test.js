import { afterEach, describe, expect, it } from "vitest";
import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { randomBytes, randomUUID } from "node:crypto";
import { createPersonalApp } from "./index.ts";
import { TodoModule, todayForTodos } from "./todos.ts";
import { hash } from "./store.ts";
import { evaluateTool } from "./policy.ts";
import { startFakeModel } from "../runtime/pi/p0/fake-model.ts";
const cleanups = [];
afterEach(async () => {
    for (const close of cleanups.splice(0).reverse())
        await close();
});
async function fixture() {
    const root = mkdtempSync(path.join(os.tmpdir(), "nex-todos-test-")), key = randomBytes(32), token = "synthetic-todo-token";
    const model = await startFakeModel();
    let app = await createPersonalApp({
        dir: root,
        key,
        token,
        identity: false,
        memoryRuntime: false,
        hostDevice: false,
        modelCatalog: {
            fetchDisabled: true,
            readSnapshot: () => undefined,
            log: () => { },
        },
    });
    cleanups.push(async () => {
        await app.close();
        await model.close();
        rmSync(root, { recursive: true, force: true });
    });
    app.store.saveConfig({
        provider: "openai",
        endpoint: model.origin + "/v1",
        model: "fake",
        apiKey: "synthetic",
    });
    const bot = app.store.createBot("测试助手");
    app.agents.ensure(bot);
    const module = () => new TodoModule(app.store, app.agents, app.jobs);
    const input = (overrides = {}) => ({
        id: randomUUID(),
        version: 0,
        title: "验收待办",
        description: "生成结果",
        owner: "me",
        date: "2026-10-30",
        priority: "普通",
        steps: [],
        ...overrides,
    });
    const request = async (route, data, auth = token) => fetch(app.origin + "/api/" + route, {
        headers: {
            Authorization: `Bearer ${auth}`,
            "Content-Type": "application/json",
        },
        ...(data === undefined
            ? {}
            : { method: "POST", body: JSON.stringify(data) }),
    });
    return {
        get app() {
            return app;
        },
        model,
        bot,
        module,
        input,
        request,
        restart: async () => {
            await app.close();
            app = await createPersonalApp({
                dir: root,
                key,
                token,
                identity: false,
                memoryRuntime: false,
                hostDevice: false,
                modelCatalog: {
                    fetchDisabled: true,
                    readSnapshot: () => undefined,
                    log: () => { },
                },
            });
        },
    };
}
async function until(check) {
    for (let n = 0; n < 500; n++) {
        if (check())
            return;
        await new Promise((r) => setTimeout(r, 40));
    }
    throw new Error("任务未在隔离环境中完成");
}
describe("durable unified todos", () => {
    it("defaults omitted/empty dates to today, preserves explicit dates and displays legacy undated items in today's week", async () => {
        const f = await fixture();
        const today = todayForTodos();
        expect(todayForTodos(new Date("2026-11-01T15:59:59Z"))).toBe("2026-11-01");
        expect(todayForTodos(new Date("2026-11-01T16:00:00Z"))).toBe("2026-11-02");
        for (const date of [undefined, ""]) {
            const item = f.module().save(f.input({ date }));
            expect(item.date).toBe(today);
            expect(f.app.store.get("SELECT due_date FROM todos WHERE id=?", item.id)?.due_date).toBe(today);
        }
        const dated = f.module().save(f.input({ date: "2027-01-01" }));
        const legacy = f.module().save(f.input());
        f.app.store.run("UPDATE todos SET due_date='' WHERE id=?", legacy.id);
        const items = (await (await f.request("todos")).json()).items;
        expect(items.find((item) => item.id === dated.id)?.date).toBe("2027-01-01");
        expect(items.find((item) => item.id === legacy.id)).toMatchObject({ date: today, version: legacy.version });
        expect(f.app.store.get("SELECT due_date FROM todos WHERE id=?", legacy.id)?.due_date).toBe("");
        await f.restart();
        expect(f.module().get(legacy.id).date).toBe(today);
        expect(f.module().get(dated.id).date).toBe("2027-01-01");
    });
    it("keeps inbox dates distinct from the legacy empty date on saves and reads", async () => {
        const f = await fixture();
        const todos = f.module();
        let item = todos.save(f.input({ date: null }));
        expect(item.date).toBe("");
        item = todos.save({ ...item, date: undefined });
        item = todos.save({ ...item, date: "" });
        expect(f.app.store.get("SELECT due_date,undated FROM todos WHERE id=?", item.id)).toEqual({ due_date: "", undated: 1 });
        item = todos.save({ ...item, date: "2028-03-01" });
        item = todos.save({ ...item, date: undefined });
        expect(item.date).toBe("2028-03-01");
        expect(f.app.store.get("SELECT undated FROM todos WHERE id=?", item.id)?.undated).toBe(0);
        item = todos.save({ ...item, date: "" });
        expect(f.app.store.get("SELECT due_date FROM todos WHERE id=?", item.id)?.due_date).toBe(todayForTodos());
        todos.save({ ...item, date: null });
        await f.restart();
        expect(f.module().get(item.id).date).toBe("");
    });
    it("migrates an existing empty date without rewriting it or introducing an inbox item", async () => {
        const f = await fixture();
        const item = f.module().save(f.input());
        f.app.store.run("UPDATE todos SET due_date='' WHERE id=?", item.id);
        f.app.store.db.exec("DROP TABLE user_preferences; ALTER TABLE todos DROP COLUMN undated; DELETE FROM schema_migrations WHERE version=74");
        await f.restart();
        expect(f.app.store.get("SELECT due_date,undated,version FROM todos WHERE id=?", item.id))
            .toEqual({ due_date: "", undated: 0, version: item.version });
        expect(f.module().get(item.id).date).toBe(todayForTodos());
        expect(f.module().summary()).toMatchObject({ dueToday: 1, dailyPanelEnabled: true });
    });
    it("counts disjoint groups at Shanghai midnight, including legacy empty dates and undated reviews", async () => {
        const f = await fixture(), todos = f.module();
        const before = new Date("2026-12-05T15:59:59Z"), after = new Date("2026-12-05T16:00:00Z");
        expect(todos.summary(before)).toMatchObject({ total: 0, attention: false, dailyPanel: false, dailyPanelEnabled: true });
        todos.save(f.input({ date: "2026-12-05" }));
        const legacy = todos.save(f.input());
        f.app.store.run("UPDATE todos SET due_date='' WHERE id=?", legacy.id);
        todos.save(f.input({ date: null }));
        todos.save(f.input({ date: "2026-12-10" }));
        const review = todos.save(f.input({ date: null }));
        f.app.store.run("UPDATE todos SET status='review' WHERE id=?", review.id);
        for (const action of ["complete", "delete"]) {
            const item = todos.save(f.input({ date: "2026-12-01" }));
            todos.action({ ...item, action }, f.app.store.session);
        }
        expect(todos.summary(before)).toEqual({ date: "2026-12-05", rev: expect.any(Number), overdue: 0, dueToday: 2, review: 1,
            total: 3, attention: true, dailyPanel: true, dailyPanelEnabled: true });
        expect(todos.summary(after)).toMatchObject({ date: "2026-12-06", overdue: 1, dueToday: 1, review: 1, total: 3 });
    });
    it("changes the list fingerprint on create, edit and soft delete, independently of the state cursor", async () => {
        const f = await fixture(), todos = f.module();
        const empty = todos.summary().rev;
        const item = todos.save(f.input());
        const created = todos.summary().rev;
        const updated = todos.save({ ...item, title: "修改标题" });
        const edited = todos.summary().rev;
        todos.action({ ...updated, action: "delete" }, f.app.store.session);
        const deleted = todos.summary().rev;
        const revisions = [empty, created, edited, deleted];
        expect(revisions.every(Number.isSafeInteger)).toBe(true);
        expect(new Set(revisions).size).toBe(4);
        const cursor = () => Number(f.app.store.get("SELECT MAX(seq) AS cursor FROM sync_events")?.cursor);
        const priorCursor = cursor();
        todos.setDailyPanel("disable");
        expect(cursor()).toBeGreaterThan(priorCursor);
        expect(todos.summary().rev).toBe(deleted);
    });
    it("tracks linked task state, events, result and forgetting independently of the todo version", async () => {
        const f = await fixture(), todos = f.module(), store = f.app.store;
        const item = todos.save(f.input());
        const task = store.accept(store.createConversation(f.bot), "待办任务", randomUUID());
        const unlinked = todos.summary().rev;
        store.run("UPDATE tasks SET status='running' WHERE id=?", task);
        expect(todos.summary().rev).toBe(unlinked);
        store.run("UPDATE todos SET task_id=? WHERE id=?", task, item.id);
        const linked = todos.summary().rev;
        expect(linked).not.toBe(unlinked);
        store.run("UPDATE tasks SET status='awaiting_approval' WHERE id=?", task);
        const awaiting = todos.summary().rev;
        expect(awaiting).not.toBe(linked);
        store.insert("todo_events", { todo_id: item.id, label: "等待你回答", created_at: Date.now() });
        const event = todos.summary().rev;
        expect(event).not.toBe(awaiting);
        store.run("UPDATE tasks SET result_summary=? WHERE id=?", "等待批准后继续", task);
        const result = todos.summary().rev;
        expect(result).not.toBe(event);
        store.run("UPDATE tasks SET version=version+1 WHERE id=?", task);
        const versioned = todos.summary().rev;
        expect(versioned).not.toBe(result);
        store.insert("memory_forgotten_tasks", { task_id: task });
        expect(todos.summary().rev).not.toBe(versioned);
        expect(todos.get(item.id)).toMatchObject({ version: item.version, taskStatus: "awaiting_approval", result: "", log: expect.arrayContaining(["等待你回答"]) });
        todos.action({ ...item, action: "delete" }, store.session);
        const deleted = todos.summary().rev;
        store.run("UPDATE tasks SET status='paused' WHERE id=?", task);
        expect(todos.summary().rev).toBe(deleted);
    });
    it("shares daily display and preference across sessions and Core restart", async () => {
        const f = await fixture();
        const today = todayForTodos();
        f.module().save(f.input({ date: today }));
        const summary = async () => (await (await f.request("state?view=workspace")).json()).todoSummary;
        expect(await summary()).toMatchObject({ date: today, total: 1, dailyPanel: true, dailyPanelEnabled: true, attention: false });
        expect((await f.request("todos/daily-panel", { action: "shown" })).status).toBe(200);
        expect(await summary()).toMatchObject({ dailyPanel: false, dailyPanelEnabled: true });
        await f.request("todos/daily-panel", { action: "shown" });
        expect(f.app.store.get("SELECT version FROM user_preferences WHERE key='todo.dailyPanel'")?.version).toBe(1);
        const tomorrow = new Date(today + "T16:00:00Z");
        expect(f.module().summary(tomorrow).dailyPanel).toBe(true);
        await f.request("todos/daily-panel", { action: "disable" });
        await f.restart();
        expect(f.module().summary(tomorrow)).toMatchObject({ dailyPanel: false, dailyPanelEnabled: false });
        await f.request("todos/daily-panel", { action: "enable" });
        expect(await summary()).toMatchObject({ dailyPanel: false, dailyPanelEnabled: true });
        expect(f.module().summary(tomorrow).dailyPanel).toBe(true);
        expect((await f.request("todos/daily-panel", { action: "invalid" })).ok).toBe(false);
    });
    it.each(["openai", "anthropic"])("completes three panel todos through the %s worker and persists across restart", async (provider) => {
        const f = await fixture();
        f.app.store.saveConfig({ provider, endpoint: f.model.origin + "/v1", model: "fake", apiKey: "synthetic" });
        const originals = ["侧栏摘要", "流式输出", "头像位置"].map((title) => f.module().save(f.input({ title })));
        const calls = originals.map((item, i) => ({ id: `complete-${i}`, name: "broker",
            args: JSON.stringify({ action: "todo.save", todoId: item.id, expectedVersion: item.version, status: "done" }) }));
        for (const call of calls)
            f.model.scripts.push(provider === "openai"
                ? { kind: "openai-tool", calls: [call] }
                : { kind: "anthropic-tool", id: call.id, name: call.name, args: call.args });
        f.model.scripts.push({ kind: provider === "openai" ? "openai-text" : "anthropic-text", text: "三条待办已标记完成。" });
        const task = f.app.agents.send(f.bot, "把这三个待办都标为完成", `complete-${provider}`).taskId;
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded" && f.app.runtime.workers.size === 0);
        const receipts = f.app.store.all("SELECT * FROM tool_calls WHERE task_id=?", task);
        expect(receipts).toHaveLength(3);
        expect(receipts.every((call) => call.status === "succeeded")).toBe(true);
        expect(f.app.agents.messages(f.bot).find(m => m.task_id === task && m.role === "assistant")).toMatchObject({
            todos: expect.arrayContaining(originals.map(item => ({ id: item.id, action: "save" }))),
            tool_steps: expect.arrayContaining(originals.map(item => expect.objectContaining({ summary: item.title }))),
        });
        for (const original of originals)
            expect(f.module().get(original.id)).toMatchObject({
                status: "done", version: original.version + 1, title: original.title, description: original.description,
            });
        await f.restart();
        const items = (await (await f.request("todos")).json()).items;
        expect(items).toHaveLength(3);
        expect(items.every((item) => item.status === "done")).toBe(true);
        for (const call of receipts)
            f.module().tool(call, JSON.parse(String(call.arguments_json)));
        for (const original of originals)
            expect(f.module().get(original.id).version).toBe(original.version + 1);
        expect(f.app.store.all("SELECT * FROM todo_runs")).toHaveLength(0);
    }, 60000);
    it("protects completion versions, active AI work, ownership and atomic metadata edits", async () => {
        const f = await fixture();
        const item = f.module().save(f.input());
        f.model.scripts.push({ kind: "openai-tool", calls: ["complete", "reopen"].map((id) => ({ id, name: "broker", args: JSON.stringify({ action: "todo.list" }) })) }, { kind: "openai-text", text: "隔离状态保护检查。" });
        const task = f.app.agents.send(f.bot, "读取隔离待办", "completion-guards").taskId;
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded" && f.app.runtime.workers.size === 0);
        const recorded = f.app.store.all("SELECT * FROM tool_calls WHERE task_id=? ORDER BY created_at", task);
        expect(recorded).toHaveLength(2);
        const call = { ...recorded[0], tool_name: "todo.save" };
        const args = { todoId: item.id, expectedVersion: item.version, status: "done" };
        for (const expectedVersion of [undefined, 0, "1", 1.5])
            expect(() => f.module().tool(call, { ...args, expectedVersion })).toThrow("其他设备更新");
        expect(() => f.module().tool(call, { status: "done" })).toThrow("todo.list");
        expect(() => f.module().tool(call, {})).toThrow("title");
        expect(() => f.module().tool(call, { ...args, status: "running" })).toThrow("状态只能");
        f.app.store.run("UPDATE todos SET bot_id=?,status='running',task_id=? WHERE id=?", f.bot, task, item.id);
        expect(() => f.module().tool(call, args)).toThrow("先停止");
        expect(() => f.module().tool(call, { ...args, title: "不可保存" })).toThrow("先停止");
        expect(f.module().get(item.id).title).toBe(item.title);
        expect(f.app.store.all("SELECT * FROM todo_tool_receipts")).toHaveLength(0);
        f.app.store.run("UPDATE todos SET status='review',task_id=NULL WHERE id=?", item.id);
        expect(f.module().tool(call, args)).toMatchObject({ saved: true, item: { status: "done", version: item.version + 1 } });
        const reopen = { ...recorded[1], tool_name: "todo.save" };
        expect(f.module().tool(reopen, { ...args, expectedVersion: item.version + 1, status: "todo" })).toMatchObject({ item: { status: "todo", version: item.version + 2 } });
        f.app.store.insert("users", { id: "completion-other-owner", display_name: "隔离成员", status: "active", created_at: Date.now() });
        f.app.store.run("UPDATE todos SET owner_user_id='completion-other-owner' WHERE id=?", item.id);
        expect(() => f.module().tool({ ...call, id: "cross-owner-complete" }, args)).toThrow("不存在");
    });
    it("lets a model save panel todos, edit with versions and replay safely across restart", async () => {
        const f = await fixture();
        const draft = { action: "todo.save", title: "修复聊天界面", description: "修复侧栏摘要与流式显示", steps: [{ text: "检查侧栏摘要", done: false }] };
        f.model.scripts.push({ kind: "openai-tool", calls: [{ id: "save-todo", name: "broker", args: JSON.stringify(draft) }] }, { kind: "openai-tool", calls: [{ id: "list-todos", name: "broker", args: JSON.stringify({ action: "todo.list" }) }] }, { kind: "openai-text", text: "已记录在待办中，尚未开始。" });
        const task = f.app.agents.send(f.bot, "把这些记录为待办，先不要开工", "todo-broker-create").taskId;
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded" && f.app.runtime.workers.size === 0);
        let items = (await (await f.request("todos")).json()).items;
        expect(items).toHaveLength(1);
        const original = items[0];
        expect(original).toMatchObject({ title: draft.title, description: draft.description, status: "todo", owner: "me", date: todayForTodos(), priority: "普通", taskId: null, steps: draft.steps });
        const call = f.app.store.get("SELECT * FROM tool_calls WHERE task_id=? AND tool_name='todo.save'", task);
        expect(call.status).toBe("succeeded");
        expect(f.app.store.all("SELECT * FROM todo_runs")).toHaveLength(0);
        const prompt = JSON.stringify(f.model.requests[0].body);
        expect(prompt).toContain("todo.save");
        expect(prompt).toContain("不能用 memory.write");
        expect(prompt).toContain("todoId");
        await f.restart();
        expect(f.module().tool(call, draft)).toMatchObject({ saved: true, item: { id: original.id, version: original.version } });
        expect(f.module().list()).toHaveLength(1);
        const scheduled = f.module().save({ ...original, date: "2030-06-12" });
        const update = { action: "todo.save", todoId: original.id, expectedVersion: scheduled.version, title: "更新后的界面待办", owner: f.bot };
        f.model.scripts.push({ kind: "openai-tool", calls: [{ id: "edit-todo", name: "broker", args: JSON.stringify(update) }] }, { kind: "openai-text", text: "待办已更新，尚未开始。" });
        const editTask = f.app.agents.send(f.bot, "修改待办标题并分配给你，先不要执行", "todo-broker-edit").taskId;
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", editTask)?.status === "succeeded" && f.app.runtime.workers.size === 0);
        items = (await (await f.request("todos")).json()).items;
        expect(items[0]).toMatchObject({ id: original.id, title: update.title, description: draft.description, steps: draft.steps, owner: f.bot, status: "todo", taskId: null, version: scheduled.version + 1, date: scheduled.date });
        const editCall = f.app.store.get("SELECT * FROM tool_calls WHERE task_id=? AND tool_name='todo.save'", editTask);
        expect(f.app.agents.messages(f.bot).find(m => m.task_id === task && m.role === "assistant")).toMatchObject({
            todo: { id: original.id, action: "save" },
            tool_steps: expect.arrayContaining([expect.objectContaining({ tool_name: "todo.save", summary: draft.title })]),
        });
        expect(f.module().tool(editCall, update)).toMatchObject({ item: { version: scheduled.version + 1 } });
        expect(() => f.module().tool({ ...editCall, id: "stale-attempt" }, update)).toThrow("其他设备更新");
        expect(() => f.module().tool({ ...editCall, argument_hash: "changed" }, update)).toThrow("身份冲突");
        f.module().action({ id: original.id, version: items[0].version, action: "delete" }, f.app.store.session);
        expect(() => f.module().tool(call, draft)).toThrow("已删除");
        expect(f.module().list()).toHaveLength(0);
    });
    it("moves a dated todo to the inbox when the model explicitly sends null", async () => {
        const f = await fixture();
        const item = f.module().save(f.input());
        const args = { action: "todo.save", todoId: item.id, expectedVersion: item.version, date: null };
        f.model.scripts.push({ kind: "openai-tool", calls: [{ id: "clear-date", name: "broker", args: JSON.stringify(args) }] }, { kind: "openai-text", text: "已放入收件箱。" });
        const task = f.app.agents.send(f.bot, "清除这项待办的日期", "todo-null-date").taskId;
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded" && f.app.runtime.workers.size === 0);
        expect(f.module().get(item.id)).toMatchObject({ date: "", version: item.version + 1 });
    });
    it("lets a model delete a panel todo and replay the durable receipt after restart", async () => {
        const f = await fixture();
        const item = f.module().save(f.input());
        const kept = f.module().save(f.input({ title: "保留的待办" }));
        const args = { action: "todo.delete", todoId: item.id, expectedVersion: item.version };
        f.model.scripts.push({ kind: "openai-tool", calls: [{ id: "delete-todo", name: "broker", args: JSON.stringify(args) }] }, { kind: "openai-text", text: "已删除指定待办。" });
        const task = f.app.agents.send(f.bot, "删除指定待办", "todo-broker-delete").taskId;
        await until(() => f.app.store.get("SELECT status FROM tasks WHERE id=?", task)?.status === "succeeded" && f.app.runtime.workers.size === 0);
        const call = f.app.store.get("SELECT * FROM tool_calls WHERE task_id=? AND tool_name='todo.delete'", task);
        expect(call.status).toBe("succeeded");
        expect(JSON.stringify(f.model.requests[0].body)).toContain("todo.delete(todoId,expectedVersion)");
        expect((await (await f.request("todos")).json()).items.map((t) => t.id)).toEqual([kept.id]);
        const tombstone = f.app.store.get("SELECT * FROM todos WHERE id=?", item.id);
        expect(f.app.agents.messages(f.bot).find(m => m.task_id === task && m.role === "assistant")).toMatchObject({
            todo: { id: item.id, action: "delete" }, tool_steps: [expect.objectContaining({ summary: item.title })],
        });
        expect(tombstone.deleted_at).not.toBeNull();
        expect(tombstone.version).toBe(item.version + 1);
        await f.restart();
        expect(f.module().tool(call, args)).toEqual({ deleted: true, todoId: item.id });
        expect(f.app.store.get("SELECT * FROM todos WHERE id=?", item.id)).toEqual(tombstone);
        expect(f.app.store.all("SELECT * FROM todo_tool_receipts WHERE call_id=?", call.id)).toHaveLength(1);
        expect(f.app.store.all("SELECT * FROM audit_records WHERE action='todo.delete' AND entity_id=?", item.id)).toHaveLength(1);
        expect(f.module().list().map((t) => t.id)).toEqual([kept.id]);
        expect(() => f.module().tool({ ...call, argument_hash: "changed" }, args)).toThrow("身份冲突");
        expect(() => f.module().tool({ ...call, id: "another-delete" }, args)).toThrow("已删除");
        f.app.store.insert("users", { id: "different-owner", display_name: "隔离成员", status: "active", created_at: Date.now() });
        f.app.store.run("UPDATE todos SET owner_user_id='different-owner' WHERE id=?", item.id);
        expect(() => f.module().tool(call, args)).toThrow("不存在");
    });
    it("rejects stale or missing delete versions without removing the item", async () => {
        const f = await fixture();
        const item = f.module().save(f.input());
        const current = f.module().save({ ...item, title: "已更新" });
        const call = { id: "rejected-delete", tool_name: "todo.delete" };
        for (const expectedVersion of [undefined, item.version, "2", 2.5])
            expect(() => f.module().tool(call, { todoId: item.id, expectedVersion })).toThrow("其他设备更新");
        expect(() => f.module().tool(call, { todoId: "missing", expectedVersion: 1 })).toThrow("不存在");
        expect(() => f.module().tool(call, { expectedVersion: current.version })).toThrow();
        // A receipt failure must roll the deletion and its audit record back together.
        expect(() => f.module().tool(call, { todoId: item.id, expectedVersion: current.version })).toThrow();
        expect(f.module().get(item.id)).toEqual(current);
        expect(f.app.store.all("SELECT * FROM todo_tool_receipts")).toHaveLength(0);
        expect(f.app.store.all("SELECT * FROM audit_records WHERE action='todo.delete' AND entity_id=?", item.id)).toHaveLength(0);
    });
    it("honors tool grants and workspace ownership", async () => {
        const f = await fixture();
        expect(evaluateTool(f.app.store, f.bot, { action: "todo.save", title: "授权待办" }).approvalRequired).toBe(false);
        expect(evaluateTool(f.app.store, f.bot, { action: "todo.delete", todoId: "specified", expectedVersion: 1 }).approvalRequired).toBe(false);
        const item = f.module().save(f.input());
        f.app.store.insert("users", { id: "another-owner", display_name: "隔离成员", status: "active", created_at: Date.now() });
        f.app.store.run("UPDATE todos SET owner_user_id='another-owner' WHERE id=?", item.id);
        expect(f.module().tool({ tool_name: "todo.list" }, {})).toEqual({ items: [] });
        expect(() => f.module().tool({ id: "cross-owner", tool_name: "todo.save" }, { todoId: item.id, expectedVersion: item.version, title: "不应修改" })).toThrow("不存在");
        expect(() => f.module().tool({ id: "cross-owner-delete", tool_name: "todo.delete" }, { todoId: item.id, expectedVersion: item.version })).toThrow("不存在");
        f.app.store.run("UPDATE bot_policies SET policy_json=? WHERE bot_id=?", JSON.stringify({ tools: ["memory.search"] }), f.bot);
        expect(evaluateTool(f.app.store, f.bot, { action: "todo.save", title: "仍可创建" }).approvalRequired).toBe(false);
        expect(evaluateTool(f.app.store, f.bot, { action: "todo.delete", todoId: item.id, expectedVersion: item.version }).approvalRequired).toBe(false);
    });
    it("persists changes, steps and completion across Core restart and detects stale writes", async () => {
        const f = await fixture();
        let item = f
            .module()
            .save(f.input({ steps: [{ text: "第一步", done: false }] }));
        const stale = { ...item };
        item = f.module().save({
            ...item,
            title: "已修改",
            steps: [{ text: "第一步", done: true }],
        });
        expect((await f.request("todos/save", stale)).status).toBe(409);
        f.module().action({ ...item, action: "complete" }, f.app.store.session);
        await f.restart();
        item = f.module().get(item.id);
        expect(item).toMatchObject({
            title: "已修改",
            status: "done",
            steps: [{ text: "第一步", done: true }],
        });
        expect(item.log).toContain("你确认完成了待办");
        expect((await f.request("todos", undefined, "invalid")).status).toBe(401);
        expect((await f.request("todos")).status).toBe(200);
        f.module().action({ ...item, action: "delete" }, f.app.store.session);
        expect(f.module().list()).toEqual([]);
    });
    it("runs as a background job beside a busy assistant, delivers for review, and replays start once", async () => {
        const f = await fixture();
        let release;
        f.model.scripts.push({ kind: "openai-text", text: "主对话仍在回答", waitFor: new Promise((resolve) => { release = resolve; }) });
        const owner = f.app.agents.send(f.bot, "先回答一个问题", "todo-busy-owner").taskId;
        await until(() => f.model.requests.length === 1);
        f.model.scripts.push({ kind: "openai-text", text: "待办交付结果" }, { kind: "openai-text", text: "待办交付结果（另一项）" });
        const item = f.module().save(f.input({ owner: f.bot })), request = {
            id: item.id,
            version: item.version,
            action: "start",
            clientId: randomUUID(),
        };
        const started = f.module().action(request, f.app.store.session);
        expect(started).toMatchObject({ status: "running" });
        expect(f.module().action(request, f.app.store.session)).toMatchObject({
            taskId: "taskId" in started ? started.taskId : null,
        });
        // A busy assistant no longer refuses a todo: it runs in its own job, not in the main chat.
        const other = f.module().save(f.input({ owner: f.bot }));
        expect(f.module().action({ id: other.id, version: other.version, action: "start", clientId: randomUUID() }, f.app.store.session)).toMatchObject({ status: "running" });
        await until(() => f.module().get(item.id).status === "review" && f.module().get(other.id).status === "review");
        expect(f.app.store.get("SELECT status FROM tasks WHERE id=?", owner)?.status).toBe("running");
        const job = f.app.store.get("SELECT * FROM agent_jobs WHERE todo_id=?", item.id);
        expect(f.app.store.get("SELECT origin FROM agent_task_links WHERE task_id=?", started.taskId)?.origin).toBe("job");
        expect(f.app.store.get("SELECT conversation_id FROM tasks WHERE id=?", started.taskId)?.conversation_id).toBe(job.conversation_id);
        expect(f.app.store.all("SELECT * FROM conversation_inputs WHERE task_id=?", owner)).toHaveLength(1);
        const delivered = f.module().get(item.id);
        expect(delivered.result).toContain("待办交付结果");
        expect(delivered.log).toContain("AI 已交付，等待验收");
        expect(f.app.store.all("SELECT * FROM todo_runs")).toHaveLength(2);
        const report = f.app.agents.messages(f.bot).find((message) => message.job_id === job.id && message.job_state === "ready");
        expect(report.content).toContain("待办交付结果");
        release();
        await f.restart();
        expect(f.module().get(item.id)).toMatchObject({
            status: "review",
            result: delivered.result,
        });
    });
    it("keeps interrupted work and blocks completion/deletion/editing until its execution stops", async () => {
        const f = await fixture();
        f.model.scripts.push({ kind: "hang" });
        let item = f.module().save(f.input({ owner: f.bot }));
        f.module().action({
            id: item.id,
            version: item.version,
            action: "start",
            clientId: randomUUID(),
        }, f.app.store.session);
        item = f.module().get(item.id);
        for (const action of ["complete", "delete"])
            expect(() => f.module().action({ ...item, action }, f.app.store.session)).toThrow("停止");
        expect(() => f.module().save({ ...item })).toThrow("停止");
        expect(() => f.module().tool({ id: "running-delete", tool_name: "todo.delete" }, { todoId: item.id, expectedVersion: item.version })).toThrow("停止");
        f.module().action({ ...item, action: "stop" }, f.app.store.session);
        await until(() => f.module().get(item.id).status === "todo");
        expect(f.module().get(item.id).log).toContain("执行已停止");
        expect(f.module().list()).toHaveLength(1);
    });
    it("validates dates, owners and step shapes before writing", async () => {
        const f = await fixture();
        for (const overrides of [
            { date: "2026-02-30" },
            { owner: "missing" },
            { steps: [{ text: "x", done: "yes" }] },
            { priority: "urgent" },
        ])
            expect(() => f.module().save(f.input(overrides))).toThrow();
        expect(f.module().list()).toEqual([]);
    });
    it("persists personal work in progress and resets assignment without starting an AI task", async () => {
        const f = await fixture();
        let item = f.module().save(f.input());
        f.module().action({ ...item, action: "begin" }, f.app.store.session);
        await f.restart();
        item = f.module().get(item.id);
        expect(item).toMatchObject({ status: "running", taskId: null });
        item = f.module().save({ ...item, title: "正在自己处理" });
        f.module().action({ ...item, action: "stop" }, f.app.store.session);
        item = f.module().get(item.id);
        expect(item.status).toBe("todo");
        f.module().action({ ...item, action: "begin" }, f.app.store.session);
        item = f.module().get(item.id);
        f.module().action({ ...item, action: "complete" }, f.app.store.session);
        item = f.module().get(item.id);
        expect(item.status).toBe("done");
        f.module().action({ ...item, action: "reopen" }, f.app.store.session);
        item = f.module().get(item.id);
        f.module().action({ ...item, action: "begin" }, f.app.store.session);
        item = f.module().get(item.id);
        item = f.module().save({ ...item, owner: f.bot });
        expect(item).toMatchObject({ owner: f.bot, status: "todo", taskId: null });
        expect(f.app.store.all("SELECT id FROM tasks")).toHaveLength(0);
    });
    it("recovers a persisted stop across restart without losing or restarting its todo", async () => {
        const f = await fixture();
        f.model.scripts.push({ kind: "hang" });
        const item = f.module().save(f.input({ owner: f.bot }));
        f.module().action({ ...item, action: "start", clientId: randomUUID() }, f.app.store.session);
        const running = f.module().get(item.id);
        f.app.store.run("UPDATE tasks SET status='cancelling' WHERE id=?", running.taskId);
        await f.restart();
        expect(f.module().get(item.id)).toMatchObject({
            status: "todo",
            taskStatus: "cancelled",
        });
        expect(f.module().get(item.id).log).toContain("执行已停止");
        expect(f.app.store.all("SELECT * FROM todo_runs")).toHaveLength(1);
    });
    it("restricts list and writes to the workspace owner", async () => {
        const f = await fixture(), other = randomUUID();
        f.app.store.insert("users", {
            id: other,
            display_name: "合成成员",
            status: "active",
            created_at: Date.now(),
        });
        f.app.store.insert("memberships", {
            workspace_id: f.app.store.workspace,
            user_id: other,
            status: "active",
            created_at: Date.now(),
        });
        f.app.store.insert("user_sessions", {
            id: randomUUID(),
            workspace_id: f.app.store.workspace,
            user_id: other,
            token_hash: hash("synthetic-member"),
            protocol: "local",
            revocation_mode: "local",
            created_at: Date.now(),
            expires_at: Date.now() + 60000,
        });
        expect((await f.request("todos", undefined, "synthetic-member")).status).toBe(401);
        expect((await f.request("todos/save", f.input(), "synthetic-member")).status).toBe(401);
        expect(f.module().list()).toEqual([]);
        expect((await f.request("todos/daily-panel", { action: "disable" }, "synthetic-member")).ok).toBe(false);
        // Exercise the actual state projection independently of the local login gate above.
        const memberSession = f.app.store.get("SELECT * FROM user_sessions WHERE token_hash=?", hash("synthetic-member"));
        const ownerSession = f.app.store.get("SELECT * FROM user_sessions WHERE id=?", f.app.store.session);
        for (const view of ["workspace", "summary", "full"]) {
            expect(f.app.stateBody(ownerSession, view, f.app.origin)).toHaveProperty("todoSummary");
            expect(f.app.stateBody(memberSession, view, f.app.origin)).not.toHaveProperty("todoSummary");
        }
    });
});
