import { mkdtempSync, rmSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { randomBytes } from 'node:crypto';
import { afterEach, describe, expect, it } from 'vitest';
import { createPersonalApp } from './index.ts';
import { CoreStore, id, now } from './store.ts';
import { startFakePersonalMemory } from './testing/fake-personal-memory.ts';
import { botMessagePreview, unreadBotMessage } from './bot-notifications.ts';
import {
  LEGACY_NOTE_PREFIX,
  NOTE_ITEM_MAX_CHARS,
  NOTE_REMINDER_TOKENS,
  applyModelNoteChanges,
  formatWorkingNote,
  listActiveNoteItems,
  promoteHandoverRules,
  retireHandoverNotes,
} from './note-items.ts';
import { tokens } from './token-estimate.ts';

type App = Awaited<ReturnType<typeof createPersonalApp>>;
interface Fixture {
  dir: string;
  app: App;
  fake: Awaited<ReturnType<typeof startFakePersonalMemory>>;
  bot: string;
}

const fixtures: Fixture[] = [];

async function fixture() {
  const dir = mkdtempSync(path.join(os.tmpdir(), 'nex-notes-jobs-'));
  const fake = await startFakePersonalMemory();
  const app = await createPersonalApp({
    dir,
    key: randomBytes(32),
    token: 'synthetic-token',
    identity: false,
    memoryRuntime: false,
    hostDevice: false,
  });
  app.store.saveConfig({
    provider: 'openai',
    endpoint: fake.origin + '/v1',
    model: 'fixture-chat',
    apiKey: 'synthetic-only',
    contextWindow: 64000,
    maxOutputTokens: 4096,
  });
  const bot = app.store.createBot('笔记与后台测试助手');
  clearInterval(app.runtime.memory.personal.timer);
  app.runtime.maintenanceIdle = 3_600_000;
  const f = { dir, app, fake, bot };
  fixtures.push(f);
  return f;
}

afterEach(async () => {
  for (const { app, fake, dir } of fixtures.splice(0).reverse()) {
    await app.close();
    await fake.close();
    if (path.dirname(dir) !== os.tmpdir() || !path.basename(dir).startsWith('nex-notes-jobs-')) {
      throw new Error('Unsafe cleanup');
    }
    rmSync(dir, { recursive: true, force: true });
  }
});

async function wait(check: () => boolean, app: App, limit = 25_000) {
  const deadline = Date.now() + limit;
  while (!check()) {
    if (Date.now() > deadline) {
      throw new Error('Fixture timeout: ' + JSON.stringify(app.store.all('SELECT id,status,result_summary FROM tasks')));
    }
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
}

const finished = async (app: App, taskId: string, status = 'succeeded') => {
  await wait(() => app.store.get('SELECT status FROM tasks WHERE id=?', taskId)?.status === status, app);
  await wait(() => !app.runtime.workers.size, app);
  return taskId;
};

function seedUserMessage(app: App, bot: string, conversationId: string, text: string, key = id()) {
  const taskId = app.store.accept(conversationId, text, key);
  app.store.run('INSERT OR IGNORE INTO agent_task_links VALUES(?,?,?,?)', taskId, bot, 'owner', `owner-task:${taskId}`);
  const msgId = app.agents.publish(bot, 'user', 'message', text, `agent-input:${bot}:${key}`, taskId, null, now(), conversationId)!;
  return { taskId, messageId: msgId };
}

describe('Itemized conversation working notes', () => {
  it('supports atomic add/edit/remove, never reuses IDs, lists current items on missing IDs, and rejects legacy content with an example', async () => {
    const { app, bot } = await fixture();
    const conv = app.agents.mainConversation(bot);
    const { taskId, messageId } = seedUserMessage(app, bot, conv, '不要自动部署生产环境');

    // Legacy content format is rejected with an explicit example of the new changes format.
    expect(() =>
      applyModelNoteChanges(app.store, app.runtime.projection, {
        conversationId: conv,
        botId: bot,
        taskId,
        args: { scope: 'context', content: '整篇旧笔记', expectedVersion: 0 },
        canMutateRule: true,
      }),
    ).toThrow(/"op":"add"/);

    // Over 1000 chars is rejected without truncation.
    expect(() =>
      applyModelNoteChanges(app.store, app.runtime.projection, {
        conversationId: conv,
        botId: bot,
        taskId,
        args: { scope: 'context', changes: [{ op: 'add', kind: 'fact', text: '超'.repeat(NOTE_ITEM_MAX_CHARS + 1) }] },
        canMutateRule: true,
      }),
    ).toThrow(`不能超过 ${NOTE_ITEM_MAX_CHARS} 字`);

    // Add three kinds in one transaction: r1, o2, f3.
    const added = applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: conv,
      botId: bot,
      taskId,
      args: {
        scope: 'context',
        changes: [
          { op: 'add', kind: 'rule', text: '不要自动部署生产环境', source: `message:${messageId}` },
          { op: 'add', kind: 'open', text: '待确认发布窗口' },
          { op: 'add', kind: 'fact', text: '线上 Core 端口 8799', source: `message:${messageId}` },
        ],
      },
      canMutateRule: true,
    });
    expect(added.added).toEqual(['r1', 'o2', 'f3']);

    // Formatted output groups by 要求 / 没做完 / 已知 with rule first and includes IDs & sources.
    const rendered = formatWorkingNote(app.store, conv)!;
    expect(rendered.indexOf('要求：')).toBe(0);
    expect(rendered.indexOf('没做完：')).toBeGreaterThan(rendered.indexOf('要求：'));
    expect(rendered.indexOf('已知：')).toBeGreaterThan(rendered.indexOf('没做完：'));
    expect(rendered).toContain(`- [r1] 不要自动部署生产环境（出处：message:${messageId}）`);
    expect(rendered).toContain('- [o2] 待确认发布窗口');
    expect(rendered).toContain(`- [f3] 线上 Core 端口 8799（出处：message:${messageId}）`);

    // A multi-change batch with one invalid op rolls back completely (nothing written, counter unchanged).
    expect(() =>
      applyModelNoteChanges(app.store, app.runtime.projection, {
        conversationId: conv,
        botId: bot,
        taskId,
        args: {
          scope: 'context',
          changes: [
            { op: 'add', kind: 'fact', text: '不应生效的事实' },
            { op: 'edit', id: 'f999', text: '不存在的条目' },
          ],
        },
        canMutateRule: true,
      }),
    ).toThrow(/f999 不存在[\s\S]*\[r1\][\s\S]*\[o2\][\s\S]*\[f3\]/);
    expect(listActiveNoteItems(app.store, conv).map((item) => item.id)).toEqual(['r1', 'o2', 'f3']);

    // Edit f3 and remove o2; pre-edit history is preserved, deleted item stays soft-deleted, IDs never reused.
    const edited = applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: conv,
      botId: bot,
      taskId,
      args: {
        scope: 'context',
        changes: [
          { op: 'edit', id: 'f3', text: '线上 Core 监听 127.0.0.1:8799' },
          { op: 'remove', id: 'o2', reason: '已确认周六凌晨发布' },
        ],
      },
      canMutateRule: true,
    });
    expect(edited.edited).toEqual(['f3']);
    expect(edited.removed).toEqual(['o2']);
    expect(app.store.get("SELECT text FROM conversation_note_item_history WHERE conversation_id=? AND item_id='f3'", conv)?.text).toBe('线上 Core 端口 8799');
    expect(app.store.get("SELECT deleted_at,delete_reason FROM conversation_note_items WHERE conversation_id=? AND id='o2'", conv)).toMatchObject({
      delete_reason: '已确认周六凌晨发布',
    });

    // Editing a deleted ID fails and attaches current active items.
    expect(() =>
      applyModelNoteChanges(app.store, app.runtime.projection, {
        conversationId: conv,
        botId: bot,
        taskId,
        args: { scope: 'context', changes: [{ op: 'edit', id: 'o2', text: '复活失败' }] },
        canMutateRule: true,
      }),
    ).toThrow(/o2 已被删除[\s\S]*\[r1\][\s\S]*\[f3\]/);

    // Next added item gets seq 4 (never reuses 2 or earlier IDs).
    const next = applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: conv,
      botId: bot,
      taskId,
      args: { scope: 'context', changes: [{ op: 'add', kind: 'open', text: '新未完成事项' }] },
      canMutateRule: true,
    });
    expect(next.added).toEqual(['o4']);
  });

  it('protects rule sources, blocks rule edits/deletes outside owner private NexBot chat, and prevents summarizer from mutating rules', async () => {
    const { app, bot } = await fixture();
    const conv = app.agents.mainConversation(bot);
    const otherConv = app.store.createConversation(bot, '另一个会话');
    const { taskId, messageId } = seedUserMessage(app, bot, conv, '严禁开启每 5 分钟 AI 补查');
    const otherMsg = seedUserMessage(app, bot, otherConv, '别处的用户消息');
    const assistantMsg = app.agents.publish(bot, 'assistant', 'message', '助手回复', `assistant-msg:${id()}`, taskId, null, now(), conv)!;

    // Missing source, fake ID, assistant message, or other conversation's user message are all rejected for rule.
    for (const badSource of [undefined, 'message:nonexistent', `message:${assistantMsg}`, `message:${otherMsg.messageId}`, 'entry:missing']) {
      expect(() =>
        applyModelNoteChanges(app.store, app.runtime.projection, {
          conversationId: conv,
          botId: bot,
          taskId,
          args: { scope: 'context', changes: [{ op: 'add', kind: 'rule', text: '规则', ...(badSource ? { source: badSource } : {}) }] },
          canMutateRule: true,
        }),
      ).toThrow();
    }

    // Valid source in private chat succeeds (both message:<id> and entry:<id> referencing a user input in this conversation).
    applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: conv,
      botId: bot,
      taskId,
      args: { scope: 'context', changes: [{ op: 'add', kind: 'rule', text: '严禁开启每 5 分钟 AI 补查', source: `message:${messageId}` }] },
      canMutateRule: true,
    });
    const runtimeId = String(app.store.get('SELECT id FROM runtime_sessions WHERE conversation_id=?', conv)!.id);
    const inputRow = app.store.get('SELECT id,request_hash,input_seq FROM conversation_inputs WHERE task_id=? ORDER BY input_seq LIMIT 1', taskId)!;
    const header = { type: 'session' as const, version: 3, id: runtimeId, timestamp: new Date().toISOString(), cwd: '/tmp' };
    const userEntry = {
      type: 'custom_message' as const,
      id: 'u-entry-1',
      parentId: null,
      timestamp: new Date().toISOString(),
      customType: 'nex.input',
      content: '严禁开启每 5 分钟 AI 补查',
      display: false,
      details: { inputId: String(inputRow.id), hash: String(inputRow.request_hash), seq: Number(inputRow.input_seq) },
    };
    app.runtime.projection.save(runtimeId, [header, userEntry]);
    const entryRule = applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: conv,
      botId: bot,
      taskId,
      args: { scope: 'context', changes: [{ op: 'add', kind: 'rule', text: '按 entry 出处记录的规则', source: 'entry:u-entry-1' }] },
      canMutateRule: true,
    });
    expect(entryRule.added).toEqual(['r2']);
    applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: conv,
      botId: bot,
      taskId,
      args: { scope: 'context', changes: [{ op: 'remove', id: 'r2', reason: '测试完毕清理', source: 'entry:u-entry-1' }] },
      canMutateRule: true,
    });

    // External channels (Feishu / WeCom) or public topics can add a rule, but cannot edit or remove an existing rule.
    app.runtime.externalChannel = () => 'feishu';
    expect(app.runtime.ownerPrivateAllowed(taskId)).toBe(false);
    expect(() =>
      applyModelNoteChanges(app.store, app.runtime.projection, {
        conversationId: conv,
        botId: bot,
        taskId,
        args: { scope: 'context', changes: [{ op: 'edit', id: 'r1', text: '改掉禁令', source: `message:${messageId}` }] },
        canMutateRule: app.runtime.ownerPrivateAllowed(taskId),
      }),
    ).toThrow('仅限主人的 NexBot 私聊');
    expect(() =>
      applyModelNoteChanges(app.store, app.runtime.projection, {
        conversationId: conv,
        botId: bot,
        taskId,
        args: { scope: 'context', changes: [{ op: 'remove', id: 'r1', reason: '不再需要', source: `message:${messageId}` }] },
        canMutateRule: app.runtime.ownerPrivateAllowed(taskId),
      }),
    ).toThrow('仅限主人的 NexBot 私聊');

    // Adding a newer rule in an external channel IS allowed (with valid user source).
    const addedExternal = applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: conv,
      botId: bot,
      taskId,
      args: { scope: 'context', changes: [{ op: 'add', kind: 'rule', text: '改为只在 PR 合并前检查', source: `message:${messageId}` }] },
      canMutateRule: app.runtime.ownerPrivateAllowed(taskId),
    });
    expect(addedExternal.added).toEqual(['r3']);
    app.runtime.externalChannel = undefined;

    // Public topic also cannot mutate rules.
    const pub = app.agents.send(bot, '公开群里的规矩', 'pub-rule-1', undefined, { newConversation: true, audience: 'public' });
    expect(app.runtime.ownerPrivateAllowed(pub.taskId!)).toBe(false);
    // Topic prompt renders workingNote only once (never duplicated between topicVolatile and context()).
    applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: pub.conversationId,
      botId: bot,
      taskId: pub.taskId!,
      args: { scope: 'context', changes: [{ op: 'add', kind: 'fact', text: 'UNIQUE-TOPIC-NOTE-MARKER' }] },
      canMutateRule: false,
    });
    const topicVolatile = app.runtime.promptParts(pub.taskId!, { consumeJobHint: false }).volatilePrompt;
    expect(topicVolatile.split('UNIQUE-TOPIC-NOTE-MARKER')).toHaveLength(2);

    // Owner private chat CAN edit and remove rules, preserving old text in history / soft delete.
    expect(app.runtime.ownerPrivateAllowed(taskId)).toBe(true);
    applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: conv,
      botId: bot,
      taskId,
      args: {
        scope: 'context',
        changes: [
          { op: 'edit', id: 'r1', text: '严禁任何自动补查任务', source: `message:${messageId}` },
          { op: 'remove', id: 'r3', reason: '已合并到 r1', source: `message:${messageId}` },
        ],
      },
      canMutateRule: true,
    });
    expect(app.store.get("SELECT text FROM conversation_note_item_history WHERE conversation_id=? AND item_id='r1'", conv)?.text).toBe('严禁开启每 5 分钟 AI 补查');
    expect(app.store.get("SELECT deleted_at,delete_reason FROM conversation_note_items WHERE conversation_id=? AND id='r3'", conv)?.delete_reason).toBe('已合并到 r1');

    // Handover activation: promotes valid `## 要求` rules (skipping invalid sources and exact duplicates),
    // leaves existing rules untouched, retires unchanged pre-handover open/fact items, and keeps items modified after snapshot.
    const seedTwo = applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: conv,
      botId: bot,
      taskId,
      args: {
        scope: 'context',
        changes: [
          { op: 'add', kind: 'open', text: '整理前待办甲' },
          { op: 'add', kind: 'fact', text: '整理前事实乙' },
        ],
      },
      canMutateRule: true,
    });
    const [openId, factId] = seedTwo.added;
    const before = listActiveNoteItems(app.store, conv);
    const snapshotUpdatedAt = Object.fromEntries(before.map((item) => [item.id, item.updatedAt]));
    // Simulate model edit to openId and adding a fresh fact after handover snapshot was captured.
    applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: conv,
      botId: bot,
      taskId,
      args: {
        scope: 'context',
        changes: [
          { op: 'edit', id: openId, text: '模型刚改过的待办甲' },
          { op: 'add', kind: 'fact', text: '写交接之后新增的事实' },
        ],
      },
      canMutateRule: true,
    });

    const addedRules = promoteHandoverRules(app.store, {
      conversationId: conv,
      botId: bot,
      owner: 'maintain:test',
      validUserEntryRefs: new Set(['entry:u1']),
      rules: [
        { text: '严禁任何自动补查任务', source: 'entry:u1' },
        { text: '无合法出处的规则', source: 'entry:fake' },
        { text: '来自真实用户输入的规则', source: 'entry:u1' },
      ],
    });
    expect(addedRules).toHaveLength(1);
    const retired = retireHandoverNotes(app.store, {
      conversationId: conv,
      owner: 'maintain:test',
      snapshotUpdatedAt,
    });
    expect(retired).toEqual([factId]);
    const after = listActiveNoteItems(app.store, conv);
    expect(after.find((item) => item.id === 'r1')?.text).toBe('严禁任何自动补查任务');
    expect(after.find((item) => item.id === openId)?.text).toBe('模型刚改过的待办甲');
    expect(after.find((item) => item.id === factId)).toBeUndefined();
    expect(app.store.get('SELECT delete_reason FROM conversation_note_items WHERE conversation_id=? AND id=?', conv, factId)?.delete_reason).toBe('已并入交接说明');
    expect(after.some((item) => item.kind === 'rule' && item.text === '来自真实用户输入的规则' && item.source === 'entry:u1')).toBe(true);
    expect(after.some((item) => item.text === '无合法出处的规则')).toBe(false);
    expect(after.some((item) => item.text === '写交接之后新增的事实')).toBe(true);
  });

  it('migrates legacy conversation_working_notes to f1 fact and cleans up completely on task forget, group delete, and assistant delete', async () => {
    const { app, bot } = await fixture();

    // Direct 134 -> 135 migration from conversation_working_notes.
    const conv = app.agents.mainConversation(bot);
    app.store.db.exec(`
      DROP TABLE conversation_note_item_history;
      DROP TABLE conversation_note_items;
      DROP TABLE conversation_note_counters;
      CREATE TABLE conversation_working_notes(conversation_id TEXT PRIMARY KEY,bot_id TEXT NOT NULL,content TEXT NOT NULL,task_id TEXT NOT NULL,version INTEGER NOT NULL,updated_at INTEGER NOT NULL) STRICT;
      DELETE FROM schema_migrations WHERE version=135;
    `);
    app.store.run('INSERT INTO conversation_working_notes VALUES(?,?,?,?,?,?)', conv, bot, '老版本笔记正文', 'legacy-task', 2, 12345);
    const reopened = new CoreStore(app.store.dir, app.store.key, 'synthetic-token');
    try {
      expect(reopened.get("SELECT name FROM sqlite_master WHERE type='table' AND name='conversation_working_notes'")).toBeUndefined();
      expect(reopened.get('SELECT * FROM conversation_note_items WHERE conversation_id=?', conv)).toMatchObject({
        id: 'f1',
        kind: 'fact',
        text: `${LEGACY_NOTE_PREFIX}\n老版本笔记正文`,
        task_id: 'legacy-task',
        updated_at: 12345,
      });
      expect(reopened.get('SELECT next_seq FROM conversation_note_counters WHERE conversation_id=?', conv)?.next_seq).toBe(2);
    } finally {
      reopened.close();
    }

    // Forgetting a single task hard-deletes items and pre-edit history written by that task, preserving other tasks' items.
    const t1 = seedUserMessage(app, bot, conv, '任务一');
    const t2 = seedUserMessage(app, bot, conv, '任务二');
    applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: conv,
      botId: bot,
      taskId: t1.taskId,
      args: { scope: 'context', changes: [{ op: 'add', kind: 'fact', text: '任务一初版' }] },
      canMutateRule: true,
    });
    applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: conv,
      botId: bot,
      taskId: t1.taskId,
      args: { scope: 'context', changes: [{ op: 'edit', id: 'f2', text: '任务一改版' }] },
      canMutateRule: true,
    });
    applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: conv,
      botId: bot,
      taskId: t2.taskId,
      args: { scope: 'context', changes: [{ op: 'add', kind: 'fact', text: '任务二保留' }] },
      canMutateRule: true,
    });
    app.runtime.memory.privacy.redact(
      { documents: [], messages: [], tasks: [t1.taskId], bots: [], selectorHash: 'task-only', revision: 'task-only' },
      'rule-task-only',
    );
    expect(app.store.get("SELECT * FROM conversation_note_items WHERE conversation_id=? AND id='f2'", conv)).toBeUndefined();
    expect(app.store.get("SELECT * FROM conversation_note_item_history WHERE conversation_id=? AND item_id='f2'", conv)).toBeUndefined();
    expect(app.store.get("SELECT text FROM conversation_note_items WHERE conversation_id=? AND id='f3'", conv)?.text).toBe('任务二保留');

    // Group deletion cleans up all note tables for group execution conversations.
    const group = app.groups.handle(
      'create',
      { name: '测试清理群', memberIds: [bot], clientId: 'grp-create-notes' },
      { session: app.store.session },
    ) as { id: string };
    const groupConv = app.store.createConversation(bot, '群会话');
    const groupTask = app.store.accept(groupConv, '群任务', 'group-note-task');
    app.store.run("UPDATE tasks SET status='succeeded',ended_at=? WHERE id=?", now(), groupTask);
    const rootId = id();
    app.store.insert('group_roots', { id: rootId, used: 0, stopped: 0, session_id: app.store.session });
    app.store.insert('group_task_origins', { task_id: groupTask, root_id: rootId, group_id: group.id, execution: 1 });
    applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: groupConv,
      botId: bot,
      taskId: groupTask,
      args: { scope: 'context', changes: [{ op: 'add', kind: 'fact', text: '群内笔记' }] },
      canMutateRule: false,
    });
    expect(app.store.get('SELECT COUNT(*) n FROM conversation_note_items WHERE conversation_id=?', groupConv)!.n).toBe(1);
    app.groups.handle(
      'delete',
      { groupId: group.id, version: 1, clientId: 'grp-delete-notes' },
      { session: app.store.session },
    );
    expect(app.store.get('SELECT COUNT(*) n FROM conversation_note_items WHERE conversation_id=?', groupConv)!.n).toBe(0);
    expect(app.store.get('SELECT COUNT(*) n FROM conversation_note_counters WHERE conversation_id=?', groupConv)!.n).toBe(0);

    // Assistant deletion leaves zero residual items, history or counters.
    const disposable = app.store.createBot('待删除助手');
    const dispConv = app.agents.mainConversation(disposable);
    const dispTask = seedUserMessage(app, disposable, dispConv, '删掉我');
    app.store.run("UPDATE tasks SET status='succeeded',ended_at=? WHERE id=?", now(), dispTask.taskId);
    applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: dispConv,
      botId: disposable,
      taskId: dispTask.taskId,
      args: { scope: 'context', changes: [{ op: 'add', kind: 'fact', text: '旧助手笔记' }] },
      canMutateRule: true,
    });
    applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: dispConv,
      botId: disposable,
      taskId: dispTask.taskId,
      args: { scope: 'context', changes: [{ op: 'edit', id: 'f1', text: '旧助手笔记2' }] },
      canMutateRule: true,
    });
    const api = async (route: string, body?: unknown) => {
      const response = await fetch(app.origin + '/api/' + route, {
        method: body ? 'POST' : 'GET',
        headers: { Authorization: 'Bearer synthetic-token', 'Content-Type': 'application/json' },
        body: body ? JSON.stringify(body) : undefined,
      });
      return response.json() as Promise<{ previewId: string; status: string }>;
    };
    const preview = await api('bots/lifecycle/preview', { botId: disposable, action: 'delete' });
    await api('bots/lifecycle/execute', { requestId: 'del-bot-notes', previewId: preview.previewId });
    const deadline = Date.now() + 20_000;
    while (Date.now() < deadline) {
      const state = await api('bots/lifecycle/operations/del-bot-notes');
      if (state.status === 'completed') break;
      await new Promise((resolve) => setTimeout(resolve, 30));
    }
    expect((await api('bots/lifecycle/operations/del-bot-notes')).status).toBe('completed');
    expect(app.store.get('SELECT COUNT(*) n FROM conversation_note_items WHERE bot_id=?', disposable)!.n).toBe(0);
    expect(app.store.get('SELECT COUNT(*) n FROM conversation_note_item_history WHERE bot_id=?', disposable)!.n).toBe(0);
    expect(app.store.get('SELECT COUNT(*) n FROM conversation_note_counters WHERE bot_id=?', disposable)!.n).toBe(0);
  });

  it('allows writing past 3000 tokens, shows all items without truncation, and attaches a reminder', async () => {
    const { app, bot } = await fixture();
    const conv = app.agents.mainConversation(bot);
    const { taskId } = seedUserMessage(app, bot, conv, '记录长笔记');
    const body = '重要事实条目正文内容：'.repeat(80);
    expect(body.length).toBeLessThanOrEqual(NOTE_ITEM_MAX_CHARS);
    const res = applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: conv,
      botId: bot,
      taskId,
      args: {
        scope: 'context',
        changes: Array.from({ length: 6 }, (_, i) => ({ op: 'add', kind: 'fact', text: `项${i}-${body}` })),
      },
      canMutateRule: true,
    });
    expect(res.saved).toBe(true);
    expect(res).toEqual({ saved: true, added: ['f1', 'f2', 'f3', 'f4', 'f5', 'f6'], edited: [], removed: [] });
    const rendered = formatWorkingNote(app.store, conv)!;
    expect(tokens(rendered)).toBeGreaterThan(NOTE_REMINDER_TOKENS);
    for (let i = 0; i < 6; i++) expect(rendered).toContain(`项${i}-${body}`);
    expect(rendered).toContain('删掉已过时或已完成的 open 和 fact');
  });
});

describe('Background job dispatch reminder, origin rules, done, and report detail', () => {
  function insertToolCall(app: App, bot: string, conversationId: string, taskId: string, toolName: string, status = 'succeeded', resultJson = '{"ok":true}') {
    const callId = id();
    const runtimeId = String(app.store.get('SELECT id FROM runtime_sessions WHERE conversation_id=?', conversationId)!.id);
    app.store.insert('tool_calls', {
      id: callId,
      task_id: taskId,
      run_id: 'run-seed',
      ...app.store.scope(),
      conversation_id: conversationId,
      bot_id: bot,
      runtime_session_id: runtimeId,
      assistant_entry_id: 'ent-' + callId,
      provider_tool_call_id: 'prov-' + callId,
      tool_name: toolName,
      tool_version: '1',
      target_kind: 'connector',
      target_id: toolName,
      arguments_json: '{}',
      canonical_envelope: '{}',
      argument_hash: 'h-' + callId,
      status,
      result_json: resultJson,
      authorization_snapshot_json: '{}',
      created_at: now(),
    });
    return callId;
  }

  it('shows the 10-tool-call reminder once in owner chat, ignores excluded tools, skips after dispatch and skips non-owner tasks', async () => {
    const { app, bot } = await fixture();
    const conv = app.agents.mainConversation(bot);
    const { taskId } = seedUserMessage(app, bot, conv, '帮我查一堆资料');

    // Excluded tools do not count toward the 10-call threshold.
    for (let i = 0; i < 4; i++) insertToolCall(app, bot, conv, taskId, 'tool.search');
    for (let i = 0; i < 3; i++) insertToolCall(app, bot, conv, taskId, 'plan.update');
    for (let i = 0; i < 3; i++) insertToolCall(app, bot, conv, taskId, 'ask.choice');
    for (let i = 0; i < 3; i++) insertToolCall(app, bot, conv, taskId, 'job.list');
    for (let i = 0; i < 9; i++) insertToolCall(app, bot, conv, taskId, 'web.fetch');
    expect(JSON.parse(app.agents.context(bot, taskId)).jobDispatchReminder).toBeUndefined();

    // 10th eligible call triggers the reminder once; subsequent requests do not repeat it.
    insertToolCall(app, bot, conv, taskId, 'web.fetch');
    const firstHint = JSON.parse(app.agents.context(bot, taskId));
    expect(firstHint.jobDispatchReminder).toContain('job.start');
    expect(firstHint.jobDispatchReminder).toContain('done');
    expect(JSON.parse(app.agents.context(bot, taskId)).jobDispatchReminder).toBeUndefined();

    // A turn that already dispatched a background job never gets the reminder.
    app.store.run("UPDATE tasks SET status='succeeded',ended_at=? WHERE id=?", now(), taskId);
    const second = seedUserMessage(app, bot, conv, '已经派了后台');
    for (let i = 0; i < 10; i++) insertToolCall(app, bot, conv, second.taskId, 'web.fetch');
    insertToolCall(app, bot, conv, second.taskId, 'job.start');
    expect(JSON.parse(app.agents.context(bot, second.taskId)).jobDispatchReminder).toBeUndefined();

    // Background job, routine, and delegated tasks never get the reminder.
    const bg = app.jobs.start({ botId: bot, title: '后台不提醒', prompt: '做十步', sourceKey: 'no-hint-job' });
    const bgConv = String(app.store.get('SELECT conversation_id FROM tasks WHERE id=?', bg.taskId)!.conversation_id);
    for (let i = 0; i < 12; i++) insertToolCall(app, bot, bgConv, bg.taskId, 'web.fetch');
    expect(JSON.parse(app.agents.context(bot, bg.taskId)).jobDispatchReminder).toBeUndefined();

    const routineTask = app.agents.startRoutine(bot, '定时不提醒', '定时做十步', 'no-hint-routine');
    const routineConv = String(app.store.get('SELECT conversation_id FROM tasks WHERE id=?', routineTask)!.conversation_id);
    for (let i = 0; i < 12; i++) insertToolCall(app, bot, routineConv, routineTask, 'web.fetch');
    expect(JSON.parse(app.agents.context(bot, routineTask)).jobDispatchReminder).toBeUndefined();

    const delegatedConv = app.store.createConversation(bot, '委派');
    const delegatedTask = app.store.accept(delegatedConv, '委派做十步', 'no-hint-delegated');
    for (let i = 0; i < 12; i++) insertToolCall(app, bot, delegatedConv, delegatedTask, 'web.fetch');
    expect(JSON.parse(app.agents.context(bot, delegatedTask)).jobDispatchReminder).toBeUndefined();
  });

  it('passes done into the brief and injects live origin rules into background jobs while isolating topic jobs from private DM rules', async () => {
    const { app, bot } = await fixture();
    app.runtime.kick = () => {};
    const mainConv = app.agents.mainConversation(bot);
    const owner = seedUserMessage(app, bot, mainConv, '排查所有线上服务日志');

    // Add a rule and a fact in main private DM.
    applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: mainConv,
      botId: bot,
      taskId: owner.taskId,
      args: {
        scope: 'context',
        changes: [
          { op: 'add', kind: 'rule', text: '绝不能重启线上服务', source: `message:${owner.messageId}` },
          { op: 'add', kind: 'fact', text: '私聊私有事实-不应进originRules' },
        ],
      },
      canMutateRule: true,
    });

    // Reject done > 2000 chars.
    expect(() =>
      app.jobs.start({
        botId: bot,
        title: '超长 done',
        sources: [`message:${owner.messageId}`],
        done: '已'.repeat(2001),
        originTaskId: owner.taskId,
        sourceKey: 'done-too-long',
      }),
    ).toThrow();

    // Start job with done.
    const mainJob = app.jobs.start({
      botId: bot,
      title: '排查线上日志',
      sources: [`message:${owner.messageId}`],
      done: '已查到端口 8799 正常，待查错误日志 /var/log/core.log',
      originTaskId: owner.taskId,
      sourceKey: 'done-ok',
    });
    const briefInput = JSON.parse(
      String(app.store.get('SELECT content_json FROM conversation_inputs WHERE task_id=? ORDER BY input_seq LIMIT 1', mainJob.taskId)!.content_json),
    ).text as string;
    expect(briefInput).toContain('资料，使用前先核对');
    expect(briefInput).toContain('已查到端口 8799 正常');

    // Job context sees live origin rule (and NOT facts), with constraint/conflict policy.
    const ctx1 = JSON.parse(app.agents.context(bot, mainJob.taskId));
    expect(ctx1.originRules).toContain('[r1] 绝不能重启线上服务');
    expect(ctx1.originRules).not.toContain('私聊私有事实');
    expect(ctx1.originRulesPolicy).toContain('约束，不是授权');
    expect(ctx1.originRulesPolicy).toContain('较新的为准');

    // Owner changes mind mid-job: edits r1 -> job's very next context() sees the updated rule live!
    applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: mainConv,
      botId: bot,
      taskId: owner.taskId,
      args: {
        scope: 'context',
        changes: [{ op: 'edit', id: 'r1', text: '允许在低峰期重启测试服，仍禁动生产', source: `message:${owner.messageId}` }],
      },
      canMutateRule: true,
    });
    const ctx2 = JSON.parse(app.agents.context(bot, mainJob.taskId));
    expect(ctx2.originRules).toContain('允许在低峰期重启测试服，仍禁动生产');
    expect(ctx2.originRules).not.toContain('绝不能重启线上服务');

    // Todo-initiated job (no origin_task_id) reads main DM's active rules.
    const todoJob = app.jobs.start({ botId: bot, title: '待办发起任务', prompt: '整理周报', sourceKey: 'todo-panel-job' });
    expect(JSON.parse(app.agents.context(bot, todoJob.taskId)).originRules).toContain('允许在低峰期重启测试服');

    // Topic-initiated job ONLY sees that topic's rules, NEVER private DM rules.
    const topicSent = app.agents.send(bot, '话题里排查问题', 'topic-job-src', undefined, { newConversation: true, audience: 'public' });
    applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: topicSent.conversationId,
      botId: bot,
      taskId: topicSent.taskId!,
      args: {
        scope: 'context',
        changes: [{ op: 'add', kind: 'rule', text: '本话题只输出英文摘要', source: `message:${topicSent.messageId}` }],
      },
      canMutateRule: false,
    });
    const topicJob = app.jobs.start({
      botId: bot,
      title: '话题后台任务',
      sources: [`message:${topicSent.messageId}`],
      originTaskId: topicSent.taskId!,
      sourceKey: 'topic-bg-job',
    });
    const topicJobCtx = JSON.parse(app.agents.context(bot, topicJob.taskId));
    expect(topicJobCtx.originRules).toContain('本话题只输出英文摘要');
    expect(topicJobCtx.originRules).not.toContain('允许在低峰期重启测试服');
    expect(topicJobCtx.originRules).not.toContain('私聊私有事实');
    // Topic volatilePrompt must not leak topic non-rule notes or DM rules either.
    const topicJobPrompt = app.runtime.promptParts(topicJob.taskId, { consumeJobHint: false }).volatilePrompt;
    expect(topicJobPrompt).toContain('本话题只输出英文摘要');
    expect(topicJobPrompt).not.toContain('允许在低峰期重启测试服');
  });

  it('enforces report detail validation, auto-generates detail, masks secrets, hides detail from user/push streams, differentiates fresh vs old reports, opens via memory.source with audience checks, and clears on forget', async () => {
    const { app, fake, bot } = await fixture();
    const secretVal = 'sk-super-secret-detail-99999';
    const fill = app.vault.createFill({
      requester: `bot:${bot}`,
      scene: '测试密钥',
      form: { fields: [{ key: 'api_key', label: 'Key', type: 'password' }] },
    });
    app.vault.submit(fill.requestId, { api_key: secretVal }, { sessionId: app.store.session });

    const conv = app.agents.mainConversation(bot);
    // Owner turn 1 completes before any job reports arrive.
    fake.scripts.push('第一轮主对话结束');
    const turn1 = await finished(app, app.agents.send(bot, '第一轮主人对话', 'owner-turn-1').taskId);

    // Job 1 calls a tool -> missing detail for ready/blocked/failed is rejected, providing detail succeeds and masks secrets.
    app.runtime.kick = () => {};
    const job1 = app.jobs.start({ botId: bot, title: '核对账单', prompt: '核对上月账单', sourceKey: 'detail-job-1' });
    const job1Conv = String(app.store.get('SELECT conversation_id FROM tasks WHERE id=?', job1.taskId)!.conversation_id);
    insertToolCall(app, bot, job1Conv, job1.taskId, 'web.fetch', 'succeeded', '{"ok":true}');

    const callReport = (callId: string, args: Record<string, unknown>) => {
      const runtimeId = String(app.store.get('SELECT id FROM runtime_sessions WHERE conversation_id=?', job1Conv)!.id);
      app.store.insert('tool_calls', {
        id: callId,
        task_id: job1.taskId,
        run_id: 'run-rep',
        ...app.store.scope(),
        conversation_id: job1Conv,
        bot_id: bot,
        runtime_session_id: runtimeId,
        assistant_entry_id: 'ent-' + callId,
        provider_tool_call_id: 'prov-' + callId,
        tool_name: 'job.report',
        tool_version: '1',
        target_kind: 'connector',
        target_id: bot,
        arguments_json: JSON.stringify(args),
        canonical_envelope: JSON.stringify(args),
        argument_hash: 'h-' + callId,
        status: 'ready',
        authorization_snapshot_json: '{}',
        created_at: now(),
      });
      return app.jobs.tool(app.store.get('SELECT * FROM tool_calls WHERE id=?', callId)!, args) as Record<string, unknown>;
    };

    // Missing detail when tool was called and state is ready/blocked/failed -> error explaining what to write.
    for (const state of ['ready', 'blocked', 'failed']) {
      const missing = callReport(id(), { action: 'job.report', state, summary: '简短结论' });
      expect(String(missing.error)).toContain('detail');
      expect(String(missing.error)).toContain('entry:');
    }
    // Over 6000 chars rejected.
    expect(String(callReport(id(), { action: 'job.report', state: 'ready', summary: '简短结论', detail: '细'.repeat(6001) }).error)).toContain('6000');

    // Valid detail with a vault secret -> accepted and masked in DB.
    const ok = callReport(id(), {
      action: 'job.report',
      state: 'ready',
      summary: '核对完成，共 3 笔差异',
      detail: `已调用 web.fetch 核对 /data/bill.csv，凭证 ${secretVal} 已跳过，见 entry:abc123`,
    });
    expect(ok).toEqual({ recorded: true });
    app.store.run("UPDATE tasks SET status='succeeded',result_summary='完成',ended_at=? WHERE id=?", now(), job1.taskId);
    app.jobs.settle(job1.taskId);

    const savedReport = app.store.get('SELECT * FROM agent_job_reports WHERE task_id=?', job1.taskId)!;
    expect(String(savedReport.detail)).toContain('/data/bill.csv');
    expect(String(savedReport.detail)).not.toContain(secretVal);
    expect(String(savedReport.detail)).toContain('[已隐藏]');

    // detail NEVER enters agent_messages (user stream) or push notification preview.
    const reportMsg = app.store.get('SELECT * FROM agent_messages WHERE id=?', savedReport.message_id)!;
    expect(String(reportMsg.content)).toContain('核对完成，共 3 笔差异');
    expect(String(reportMsg.content)).not.toContain('/data/bill.csv');
    const unread = unreadBotMessage(app.store, { messageId: String(reportMsg.id) });
    expect(unread).toBeTruthy();
    const preview = botMessagePreview(app.vault, unread!);
    expect(preview.body).not.toContain('/data/bill.csv');

    // Job 2 finishes WITHOUT calling job.report -> Core auto-fills detail with per-tool succeeded/failed counts and last failure reason.
    const job2 = app.jobs.start({ botId: bot, title: '自动汇总测试', prompt: '抓接口', sourceKey: 'detail-job-2' });
    const job2Conv = String(app.store.get('SELECT conversation_id FROM tasks WHERE id=?', job2.taskId)!.conversation_id);
    insertToolCall(app, bot, job2Conv, job2.taskId, 'web.fetch', 'succeeded', '{"ok":true}');
    insertToolCall(app, bot, job2Conv, job2.taskId, 'web.fetch', 'succeeded', '{"ok":true}');
    insertToolCall(app, bot, job2Conv, job2.taskId, 'web.fetch', 'failed', JSON.stringify({ error: `HTTP 502 with ${secretVal}` }));
    insertToolCall(app, bot, job2Conv, job2.taskId, 'device.read', 'succeeded', '{"text":"ok"}');
    app.store.run("UPDATE tasks SET status='succeeded',result_summary='抓取完成',ended_at=? WHERE id=?", now(), job2.taskId);
    app.jobs.settle(job2.taskId);
    const autoReport = app.store.get('SELECT * FROM agent_job_reports WHERE task_id=?', job2.taskId)!;
    expect(Number(autoReport.automatic)).toBe(1);
    expect(String(autoReport.detail)).toContain('web.fetch：成功 2 次，失败 1 次');
    expect(String(autoReport.detail)).toContain('device.read：成功 1 次，失败 0 次');
    expect(String(autoReport.detail)).toContain('HTTP 502');
    expect(String(autoReport.detail)).not.toContain(secretVal);

    // Owner turn 2 (after turn1 ended, reports arrived AFTER turn1 ended): BOTH reports carry full detail!
    const turn2 = seedUserMessage(app, bot, conv, '第二轮主人对话');
    const ctxTurn2 = app.jobs.context(bot, turn2.taskId);
    const r1Turn2 = ctxTurn2.jobReports.find((item) => item.jobId === job1.jobId) as Record<string, unknown>;
    const r2Turn2 = ctxTurn2.jobReports.find((item) => item.jobId === job2.jobId) as Record<string, unknown>;
    expect(String(r1Turn2.detail)).toContain('/data/bill.csv');
    expect(String(r2Turn2.detail)).toContain('web.fetch：成功 2 次，失败 1 次');

    // End turn 2, start turn 3: now job1 and job2 reports are OLDER than turn2.ended_at -> only summary + detailHint, no full detail.
    app.store.run("UPDATE tasks SET status='succeeded',result_summary='好的',ended_at=? WHERE id=?", now() + 5, turn2.taskId);
    const turn3 = seedUserMessage(app, bot, conv, '第三轮主人对话');
    const ctxTurn3 = app.jobs.context(bot, turn3.taskId);
    const r1Turn3 = ctxTurn3.jobReports.find((item) => item.jobId === job1.jobId) as Record<string, unknown>;
    expect(r1Turn3.detail).toBeUndefined();
    expect(r1Turn3.hasDetail).toBe(true);
    expect(String(r1Turn3.detailHint)).toContain(`message:${reportMsg.id}`);

    // Opening via memory.source (agents.search with message:<id>) appends detail for private audience, blocks public audience and other bots.
    const openedPrivate = app.agents.search(bot, `message:${reportMsg.id}`, undefined, 'private');
    expect(openedPrivate).toHaveLength(1);
    expect(String(openedPrivate[0].content)).toContain('核对完成，共 3 笔差异');
    expect(String(openedPrivate[0].content)).toContain('/data/bill.csv');
    expect(app.agents.search(bot, `message:${reportMsg.id}`, undefined, 'public')).toEqual([]);
    const otherBot = app.store.createBot('别的助手');
    expect(app.agents.search(otherBot, `message:${reportMsg.id}`, undefined, 'private')).toEqual([]);

    // Forgetting job1's task clears detail along with summary.
    app.runtime.memory.privacy.redact(
      { documents: [], messages: [String(reportMsg.id)], tasks: [job1.taskId], bots: [], selectorHash: 'forget-job1', revision: 'forget-job1' },
      'rule-forget-job1',
    );
    const forgottenReport = app.store.get('SELECT summary,detail FROM agent_job_reports WHERE task_id=?', job1.taskId)!;
    expect(forgottenReport.summary).toBe('[已遗忘]');
    expect(forgottenReport.detail).toBeNull();
    const afterForget = app.agents.search(bot, `message:${reportMsg.id}`, undefined, 'private');
    expect(String(afterForget[0]?.content ?? '')).not.toContain('/data/bill.csv');
    void turn1;
  });
});
