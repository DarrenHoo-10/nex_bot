import { randomBytes } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { botMessagePreview, unreadBotMessage } from "./bot-notifications.ts";
import { createPersonalApp } from "./index.ts";
import { KnowledgeReminders } from "./knowledge-reminders.ts";
import { MemoryBookshelf } from "./memory-bookshelf.ts";
import type { MemoryShelf } from "../../shared/memory-library.ts";

const DAY = 86_400_000;
const morning = Date.parse("2026-12-20T02:00:00Z");
const allowed = async () => true;
const cleanups: (() => Promise<void>)[] = [];
afterEach(async () => { for (const close of cleanups.splice(0)) await close(); });

async function fixture() {
  const dir = mkdtempSync(path.join(os.tmpdir(), "nex-reminders-"));
  const app = await createPersonalApp({ dir, key: randomBytes(32), token: "synthetic-token",
    identity: false, hostDevice: false, memoryRuntime: false });
  clearInterval(app.runtime.memory.personal.timer);
  cleanups.push(async () => {
    await app.close();
    rmSync(dir, { recursive: true, force: true });
  });
  const { store, agents } = app;
  const botId = store.createBot("测试助手");
  const shelf = new MemoryBookshelf(app.runtime.memory);
  const reminders = new KnowledgeReminders(store, shelf, agents);
  const enable = { version: 0, botId, enabled: true, hour: 10, days: 7, timeZone: "Asia/Shanghai" };
  function add(title: string, age: number, status = "todo") {
    const id = app.todos.notice(title, "");
    store.run("UPDATE todos SET updated_at=?,status=? WHERE id=?", morning - age * DAY, status, id);
    return id;
  }
  return { app, store, add, enable, reminders, shelf, botId };
}

describe("private knowledge reminders", () => {
  it("mutes an entire kind, preserves encrypted filters across older saves and can unmute", async () => {
    const { add, store, reminders, enable } = await fixture();
    add("待验收", 8, "review");
    add("待验收二", 9, "review");
    add("普通任务", 8);
    const view = reminders.update({ ...enable, focus: "验收", muted: "草案", useTopics: false }, morning);
    const target = view.items.find(item => item.kind === "review")!;
    const action = { key: target.key, version: view.version, action: "mute-kind" };
    const muted = reminders.update(action, morning);
    expect(muted.items.map(item => item.kind)).toEqual(["todo"]);
    expect(() => reminders.update(action, morning)).toThrow("提醒已变化");
    const old = { ...enable, version: muted.version };
    for (const mutedKinds of ["review", ["unknown"], ["todo", "todo"], null]) {
      expect(() => reminders.update({ ...old, mutedKinds }, morning)).toThrow("提醒类别无效");
    }
    const saved = reminders.update(old, morning);
    expect(saved).toMatchObject({ mutedKinds: ["review"], focus: "验收", muted: "草案", useTopics: false });
    expect(store.get("SELECT value_json FROM user_preferences WHERE key='memory.reminders'")!.value_json).not.toContain("mutedKinds");
    expect(await reminders.tick(allowed, () => morning)).toBe(false);
    const restored = reminders.update({ ...enable, version: saved.version, mutedKinds: [] }, morning);
    expect(restored.items).toHaveLength(3);
    expect(await reminders.tick(allowed, () => morning)).toBe(true);
  });

  it("defaults off, rechecks owner and time, suppresses closed work and deduplicates across schedulers", async () => {
    const { app, store, reminders, enable, add, botId, shelf } = await fixture();
    add("秘密标题", 7);
    add("待验收", 8, "review");
    add("ing", 10, "running");
    add("done", 11, "done");
    add("fresh", 6);
    const removed = add("deleted", 20);
    store.run("UPDATE todos SET deleted_at=? WHERE id=?", morning, removed);
    const future = add("planned", 20);
    store.run("UPDATE todos SET undated=0,due_date='2027-03-01' WHERE id=?", future);
    expect(await reminders.tick(allowed, () => morning)).toBe(false);
    expect(reminders.update(enable, morning).items.map(i => i.title)).toEqual(["待验收", "秘密标题"]);
    expect(await reminders.tick(allowed, () => morning - 1)).toBe(false);
    expect(await reminders.tick(async () => false, () => morning)).toBe(false);
    const other = new KnowledgeReminders(store, shelf, app.agents);
    const results = await Promise.all([reminders, other].map(r => r.tick(allowed, () => morning)));
    expect(results.filter(Boolean)).toHaveLength(1);
    const message = unreadBotMessage(store, { botId })!;
    expect(message.source_key).toBe("knowledge-reminder:2026-12-20");
    expect(message.content).not.toContain("秘密标题");
    expect(message.content).toContain("1 项结果等你验收");
    expect(botMessagePreview(app.vault, message)).toEqual({ report: false, urgent: false, title: "测试助手", body: "有新的主动提醒，打开 NexBot 查看" });
    expect(store.get("SELECT value_json FROM user_preferences WHERE key='memory.reminders'")!.value_json).not.toContain("秘密标题");
    expect(await new KnowledgeReminders(store, shelf, app.agents).tick(allowed, () => morning)).toBe(false);
    expect(() => reminders.update(enable, morning)).toThrow("提醒已变化");
    expect(await reminders.tick(allowed, () => morning + DAY)).toBe(false);
    expect(await reminders.tick(allowed, () => morning + 3 * DAY)).toBe(false);
    expect(await reminders.tick(allowed, () => morning + 7 * DAY)).toBe(true);
  });

  it("marks only the latest visible private reminder for silent Mac notifications", async () => {
    const { app, store, reminders, enable, add, botId } = await fixture();
    const contact = (compact: boolean) => app.agents.contacts(compact, true).find(b => b.id === botId)!;
    add("仅在回顾清单展示的标题", 9);
    reminders.update(enable, morning);
    expect(await reminders.tick(allowed, () => morning)).toBe(true);
    for (const compact of [true, false]) {
      expect(contact(compact)).toMatchObject({ last_message_is_knowledge_reminder: 1, last_message_kind: "message",
        notification_preview: "有新的主动提醒，打开 NexBot 查看", notification_urgent: 0 });
    }
    const reply = app.agents.publish(botId, "assistant", "message", "正常回复", "answer:after-reminder")!;
    expect(contact(false)).toMatchObject({ last_message_is_knowledge_reminder: 0, last_message: "正常回复" });
    store.run("UPDATE agent_messages SET deleted_at=? WHERE id=?", morning + 1000, reply);
    expect(contact(true).last_message_is_knowledge_reminder).toBe(1);
  });

  it("snoozes for three local dates, dismisses only one revision, and rechecks during authorization", async () => {
    const { reminders, add, enable, store } = await fixture();
    const id = add("回顾", 10);
    const first = reminders.update(enable, morning);
    const item = first.items[0];
    reminders.update({ version: first.version, key: item.key, action: "later" }, morning + 5 * 3600_000);
    expect(await reminders.tick(allowed, () => morning + 2 * DAY)).toBe(false);
    expect(await reminders.tick(allowed, () => morning + 3 * DAY)).toBe(true);
    const sent = reminders.view(morning + 3 * DAY);
    expect(sent.items[0].notified).toBe(true);
    expect(reminders.update({ version: sent.version, key: item.key, action: "dismiss" }, morning + 3 * DAY).items).toEqual([]);
    store.run("UPDATE todos SET version=version+1 WHERE id=?", id);
    expect(reminders.view(morning + 4 * DAY).items[0].key).not.toBe(item.key);
    expect(await reminders.tick(async () => {
      store.run("UPDATE todos SET status='done' WHERE id=?", id);
      return true;
    }, () => morning + 11 * DAY)).toBe(false);
  });

  it("advertises the phone shortcut before setup and preserves hidden preferences across toggles", async () => {
    const { shelf, reminders, enable } = await fixture();
    const snapshot = shelf.handle("GET", "shelf", new URLSearchParams(), {}) as MemoryShelf;
    expect(snapshot.remindersAvailable).toBe(true);
    const configured = reminders.update({ ...enable, focus: "发版", muted: "演示", useTopics: false, discover: true, audit: true }, morning);
    const off = reminders.update({ ...enable, enabled: false, version: configured.version }, morning);
    expect(off.items).toEqual([]);
    const on = reminders.update({ ...enable, version: off.version }, morning);
    expect(on).toMatchObject({ enabled: true, focus: "发版", muted: "演示", useTopics: false, discover: true, audit: true });
  });

  it("uses live, saved workspace chapters and discards read or deleted revisions", async () => {
    const { reminders, enable, store, app, botId, shelf } = await fixture();
    store.run("UPDATE workspace_memory_settings SET enabled=1 WHERE id=1");
    const memory = app.runtime.memory;
    const write = { title: "验收手册", scope: "workspace", content: "## 发版\n核对版本" };
    const { documentId } = memory.write(botId, write);
    const read = () => shelf.handle("GET", "shelf", new URLSearchParams(), {}) as MemoryShelf;
    const post = (data: Record<string, unknown>) => shelf.handle("POST", "reading-state", new URLSearchParams(), data);
    const baseline = read();
    post({ initialize: baseline.revision });
    const book = baseline.books[0], chapter = book.chapters[0];
    post({ bookId: book.id, chapterId: chapter.id, revision: chapter.revision, saved: true });
    expect(reminders.update(enable, morning).items).toEqual([]);
    memory.write(botId, { ...write, documentId, expectedVersion: 1, content: write.content + "\n再核对日期" });
    expect(reminders.view(morning).items).toHaveLength(1);
    expect(reminders.view(morning).items[0].high).toBe(false);
    expect(await reminders.tick(allowed, () => morning)).toBe(false);
    const focus = reminders.view(morning).items[0].title.split(" · ").at(-1)!;
    const matched = reminders.update({ ...enable, version: reminders.view().version, focus }, morning);
    expect(matched.items[0]).toMatchObject({ high: true, muted: false });
    expect(reminders.update({ ...enable, version: matched.version, muted: focus }, morning).items[0].muted).toBe(true);
    expect(await reminders.tick(allowed, () => morning)).toBe(false);
    const changed = read().books[0].chapters[0];
    post({ bookId: book.id, chapterId: changed.id, revision: changed.revision, seen: true });
    expect(reminders.view(morning).items).toEqual([]);
    memory.write(botId, { ...write, documentId, expectedVersion: 2, content: write.content + "\n核对机型" });
    expect(reminders.view(morning).items).toHaveLength(1);
    reminders.update({ ...enable, version: reminders.view().version, muted: "" }, morning);
    memory.remove(String(documentId), 3);
    expect(await reminders.tick(allowed, () => morning)).toBe(false);
  });

  it("caps the digest, does not repeat older versions, and cancels after opt-out during authorization", async () => {
    const { reminders, add, enable, store } = await fixture();
    for (let i = 0; i < 4; i++) add("合成事项 " + i, 10);
    const opened = reminders.update(enable, morning);
    expect(await reminders.tick(async () => {
      reminders.update({ ...enable, version: opened.version, enabled: false }, morning);
      return true;
    }, () => morning)).toBe(false);
    expect(store.get("SELECT 1 FROM agent_messages WHERE source_key LIKE 'knowledge-reminder:%'")).toBeUndefined();
    reminders.update({ ...enable, version: reminders.view().version }, morning);
    expect(await reminders.tick(allowed, () => morning)).toBe(true);
    expect(reminders.view(morning).items.filter(i => i.notified)).toHaveLength(2);
    expect(await reminders.tick(allowed, () => morning + 60_000)).toBe(false);
    store.run("UPDATE agent_inboxes SET read_seq=next_seq-1 WHERE bot_id=?", enable.botId);
    expect(await reminders.tick(allowed, () => morning + DAY)).toBe(false);
    expect(await reminders.tick(allowed, () => morning + 3 * DAY)).toBe(true);
    expect(reminders.view(morning + 3 * DAY).items.filter(i => i.notified)).toHaveLength(4);
    expect(await reminders.tick(allowed, () => morning + 10 * DAY)).toBe(false);
  });

  it("requires both a matching interest and an actionable signal for ordinary items, rechecking topic access", async () => {
    const { app, store, add, enable } = await fixture();
    let topics = ["NexBot"];
    const reminders = new KnowledgeReminders(store, { savedChanges: () => [], reminderTopics: () => topics, insightSources: () => [] }, app.agents);
    for (const title of ["NexBot 发布", "NexBot 资料", "NexBot 随记", "AI 评估", "Mail 通知", "其他事项"]) {
      const id = add(title, 10, title === "AI 评估" ? "review" : "todo");
      store.run("UPDATE todos SET priority=?,undated=?,due_date='2026-12-01' WHERE id=?",
        title === "NexBot 资料" ? "低" : "普通", Number(title === "NexBot 随记"), id);
    }
    const opened = reminders.update({ ...enable, focus: "AI，ＡＩ" }, morning);
    expect(opened.focus).toBe("ＡＩ");
    const high = () => reminders.view(morning).items.filter(i => i.high).map(i => i.title).sort();
    expect(high()).toEqual(["AI 评估", "NexBot 发布"]);
    const manual = reminders.update({ ...enable, version: opened.version, useTopics: false }, morning);
    expect(high()).toEqual(["AI 评估"]);
    reminders.update({ ...enable, version: manual.version, useTopics: true }, morning);
    expect(await reminders.tick(async () => { topics = []; return true; }, () => morning)).toBe(true);
    expect(reminders.view(morning).items.filter(i => i.notified).map(i => i.title)).toEqual(["AI 评估"]);
  });

  it("preserves encrypted mute filters across older client saves and blocks explicit rescheduling of muted items", async () => {
    const { store, reminders, add, enable } = await fixture();
    add("内部草案 发版", 10);
    expect(() => reminders.update({ ...enable, focus: "短" })).toThrow("关键词");
    expect(() => reminders.update({ ...enable, muted: Array.from({ length: 13 }, (_, i) => "词" + i).join(",") })).toThrow("12");
    const initial = reminders.update({ ...enable, muted: "内部草案", focus: "发版" }, morning);
    const saved = reminders.update({ ...enable, version: initial.version }, morning);
    expect(saved.items[0]).toMatchObject({ high: false, muted: true });
    expect(store.get("SELECT value_json FROM user_preferences WHERE key='memory.reminders'")!.value_json).not.toMatch(/内部草案|发版/);
    expect(() => reminders.update({ version: saved.version, key: saved.items[0].key, action: "later" }, morning)).toThrow("已变化");
    expect(await reminders.tick(allowed, () => morning)).toBe(false);
  });

  it("sends only the requested follow-up during unread backoff", async () => {
    const { store, reminders, add, enable } = await fixture();
    add("第一条", 10);
    const id = add("手动预约", 10);
    store.run("UPDATE todos SET priority='普通' WHERE id=?", id);
    reminders.update(enable, morning);
    expect(await reminders.tick(allowed, () => morning)).toBe(true);
    const view = reminders.view(morning);
    const key = view.items.find(i => i.title === "手动预约")!.key;
    reminders.update({ version: view.version, key, action: "later" }, morning);
    add("其他重点", 10);
    expect(await reminders.tick(allowed, () => morning + 3 * DAY)).toBe(true);
    const sent = reminders.view(morning + 3 * DAY).items.filter(i => i.notified).map(i => i.title);
    expect(sent).toContain("手动预约");
    expect(sent).not.toContain("其他重点");
  });

  it("cancels pending phone notifications when eligibility changes after chat publication", async () => {
    const { reminders, enable, botId, add, store } = await fixture();
    const id = add("发布审批", 9);
    reminders.update(enable, morning);
    expect(await reminders.tick(allowed, () => morning)).toBe(true);
    const source = "knowledge-reminder:2026-12-20";
    expect(reminders.canNotify(botId, source, morning)).toBe(true);
    expect(reminders.canNotify(botId, source, morning + 3600_000)).toBe(false);
    store.run("UPDATE todos SET status='done' WHERE id=?", id);
    expect(reminders.canNotify(botId, source, morning)).toBe(false);
    store.run("UPDATE todos SET status='todo' WHERE id=?", id);
    reminders.update({ ...enable, version: reminders.view(morning).version, muted: "审批" }, morning);
    expect(reminders.canNotify(botId, source, morning)).toBe(false);
  });

  it("rejects missing sessions, stale preferences, invalid time zones and archived assistants", async () => {
    const { app, enable, store, reminders, botId } = await fixture();
    expect((await fetch(app.origin + "/api/memory/library/reminders")).status).toBe(401);
    expect(() => reminders.update({ ...enable, timeZone: "Not/Real" })).toThrow("时区");
    expect(() => reminders.update({ ...enable, hour: 3 })).toThrow("设置无效");
    reminders.update(enable, morning);
    expect(() => reminders.update(enable)).toThrow("提醒已变化");
    store.run("UPDATE bots SET status='archived' WHERE id=?", botId);
    expect(await reminders.tick(allowed, () => morning)).toBe(false);
    expect(() => reminders.update({ ...enable, version: 1 })).toThrow("重新选择");
  });
});

describe("knowledge discovery and review", () => {
  const recent = { id: "new", revision: "r1", title: "NexBot 发布流程", text: "按渠道分批发布",
    documentId: "guide", updatedAt: morning - DAY, saved: false, seen: false, bookId: "book" };
  const pinned = { id: "topic", revision: "r1", title: "NexBot", text: "曾讨论过升级方案",
    topic: true, updatedAt: morning - 20 * DAY, saved: false, seen: true };
  const saved = { ...recent, id: "old", documentId: "manual", title: "发布手册", text: "版本号：1.0",
    saved: true, seen: true, updatedAt: morning - 100 * DAY };

  it("requires independent signals, respects both sources and never serializes excerpts in push history", async () => {
    const { app, store, enable, botId } = await fixture();
    let docs = [pinned, recent, { ...recent, id: "other", documentId: "other" }];
    const r = new KnowledgeReminders(store, {
      savedChanges: () => [], reminderTopics: () => ["NexBot"], insightSources: () => docs,
    }, app.agents);
    expect(r.update(enable, morning)).toMatchObject({ discover: false, audit: false, items: [] });
    const set = (patch: object) => r.update({ ...enable, version: r.view(morning).version, ...patch }, morning);
    expect(set({ discover: true, focus: "NexBot" }).items[0]).toMatchObject({ high: false });
    expect(await r.tick(allowed, () => morning)).toBe(false);
    expect(set({ focus: "发布", useTopics: false }).items).toEqual([]);
    expect(set({ useTopics: true, muted: "NexBot" }).items).toEqual([]);
    const matched = set({ muted: "" });
    expect(matched.items[0].insight?.sources.map(s => s.title)).toEqual(["NexBot", "NexBot 发布流程"]);
    expect(set({}).discover).toBe(true);
    expect(await r.tick(allowed, () => morning)).toBe(true);
    const message = unreadBotMessage(store, { botId })!;
    expect(message.content).toContain("1 份新资料");
    expect(message.content).not.toMatch(/升级方案|分批发布|发布流程/);
    expect(store.get("SELECT value_json FROM user_preferences WHERE key='memory.reminders'")!.value_json).not.toMatch(/升级方案|分批发布|发布流程/);
    docs = [recent];
    expect(r.view(morning).items).toEqual([]);
    expect(r.canNotify(botId, String(message.source_key), morning)).toBe(false);
  });

  it("checks explicit references, blocks disputed revisions, and closes review only for the current evidence", async () => {
    const { app, store, enable } = await fixture();
    const page = { ...recent, links: new Set(["manual"]), text: "版本号：2.0" };
    const r = new KnowledgeReminders(store, {
      savedChanges: () => [], reminderTopics: () => [], insightSources: () => [saved, page],
    }, app.agents);
    const v1 = r.update({ ...enable, discover: true, focus: "发布" }, morning);
    expect(v1.items[0]).toMatchObject({ high: true, insight: { kind: "connection" } });
    const v2 = r.update({ ...enable, version: v1.version, audit: true }, morning);
    expect(v2.items).toHaveLength(1);
    const issue = v2.items[0];
    expect(issue).toMatchObject({ high: false, insight: { kind: "conflict" } });
    expect(issue.insight?.sources.map(s => s.excerpt)).toEqual(["版本号：1.0", "版本号：2.0"]);
    expect(() => r.update({ version: v2.version, key: issue.key, action: "later" }, morning)).toThrow("已变化");
    expect(await r.tick(allowed, () => morning)).toBe(false);
    expect(r.update({ version: v2.version, key: issue.key, action: "reviewed" }, morning).items).toEqual([]);
    page.revision = "r2";
    page.text = "版本号：3.0";
    expect(r.view(morning).items[0].key).not.toBe(issue.key);
    page.text = "版本号：v1.0";
    page.seen = true;
    expect(r.view(morning).items.map(i => i.insight?.kind)).toEqual(["stale"]);
  });

  it("continues daily review during unread backoff without sending or keeping source texts", async () => {
    const { app, add, enable, store } = await fixture();
    const r = new KnowledgeReminders(store, {
      savedChanges: () => [], reminderTopics: () => [], insightSources: () => [saved],
    }, app.agents);
    add("验收", 10);
    expect(() => r.update({ ...enable, audit: "yes" }, morning)).toThrow("复核");
    r.update({ ...enable, audit: true }, morning);
    expect(await r.tick(allowed, () => morning)).toBe(true);
    expect(await r.tick(allowed, () => morning + DAY)).toBe(false);
    expect(await r.tick(allowed, () => morning + DAY + 60_000)).toBe(false);
    const scans = store.all("SELECT details_json FROM audit_records WHERE action='memory.library.review'");
    expect(scans.map(row => JSON.parse(String(row.details_json)))).toEqual(Array(2).fill({ stale: 1, conflicts: 0 }));
    expect(store.all("SELECT id FROM agent_messages WHERE source_key LIKE 'knowledge-reminder:%'")).toHaveLength(1);
  });

  it("drops stale sources immediately on revocation and excludes private or sensitive documents", async () => {
    const { app, store, shelf, botId } = await fixture();
    store.run("UPDATE workspace_memory_settings SET enabled=1 WHERE id=1");
    store.run("INSERT OR REPLACE INTO assistant_memory_settings(bot_id,enabled,updated_at) VALUES(?,1,?)", botId, morning);
    const write = (title: string, content: string, scope = "workspace") =>
      app.runtime.memory.write(botId, { title, content, scope });
    const { documentId } = write("共享手册", "先核对版本");
    write("个人手册", "私人记录", "bot");
    write("受限记录", "体检与用药记录");
    const baseline = shelf.handle("GET", "shelf", new URLSearchParams(), {}) as MemoryShelf;
    shelf.handle("POST", "reading-state", new URLSearchParams(), { initialize: baseline.revision });
    expect(shelf.insightSources(botId, true).map(s => s.documentId)).toEqual([documentId]);
    store.run("UPDATE assistant_memory_settings SET enabled=0 WHERE bot_id=?", botId);
    expect(shelf.insightSources(botId, true)).toEqual([]);
    store.run("UPDATE assistant_memory_settings SET enabled=1 WHERE bot_id=?", botId);
    app.runtime.memory.remove(String(documentId), 1);
    expect(shelf.insightSources(botId, true)).toEqual([]);
  });

  it("skips insight computation and daily audit writes when connection or audit is muted", async () => {
    const { app, enable, store } = await fixture();
    const insightSources = vi.fn((_botId: string, _useTopics: boolean) => [pinned, recent, saved]);
    const r = new KnowledgeReminders(store, {
      savedChanges: () => [], reminderTopics: () => ["NexBot"], insightSources,
    }, app.agents);

    const mutedConn = r.update({ ...enable, discover: true, audit: false, focus: "发布", mutedKinds: ["connection"] }, morning);
    expect(mutedConn.items).toEqual([]);
    expect(await r.tick(allowed, () => morning)).toBe(false);
    expect(insightSources).not.toHaveBeenCalled();

    const mutedAudit = r.update({ ...enable, version: mutedConn.version, discover: false, audit: true, mutedKinds: ["audit"] }, morning);
    expect(mutedAudit.items).toEqual([]);
    expect(await r.tick(allowed, () => morning)).toBe(false);
    expect(insightSources).not.toHaveBeenCalled();
    expect(store.all("SELECT id FROM audit_records WHERE action='memory.library.review'")).toEqual([]);

    const auditOnly = r.update({ ...enable, version: mutedAudit.version, discover: true, audit: true, focus: "发布", mutedKinds: ["connection"] }, morning);
    expect(auditOnly.items.map(item => item.kind)).toEqual(["audit"]);
    expect(insightSources).toHaveBeenCalled();
    expect(insightSources.mock.calls.every(call => call[1] === false)).toBe(true);
  });
});
