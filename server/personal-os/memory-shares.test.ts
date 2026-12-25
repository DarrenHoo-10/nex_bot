import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { randomBytes } from 'node:crypto';
import { afterEach, describe, expect, it } from 'vitest';
import type { LibraryShares } from '../../shared/memory-library.ts';
import { feishuTools } from './feishu/tools.ts';
import { createPersonalApp } from './index.ts';
import { documentShared, taskGroup } from './memory-scope.ts';
import { setDocumentShare } from './memory-shares.ts';
import { findMemories, openForBot } from './memory-find.ts';
import { CoreStore, id, now } from './store.ts';
import { startFakePersonalMemory } from './testing/fake-personal-memory.ts';

// A document is private until the owner opens it to one group. The grant is read live, is only ever the owner's own
// decision, and is asked for once: it holds until the owner withdraws it.

type App = Awaited<ReturnType<typeof createPersonalApp>>;
interface Fixture { root: string; app: App; chat: Awaited<ReturnType<typeof startFakePersonalMemory>>; bot: string; connector: string }
const fixtures: Fixture[] = [];
const APP = 'cli_fixture', GROUP = 'oc_group', OTHER = 'oc_other';

async function fixture(): Promise<Fixture> {
  const root = mkdtempSync(path.join(os.tmpdir(), 'nex-shares-')), chat = await startFakePersonalMemory();
  const app = await createPersonalApp({ dir: root, key: randomBytes(32), token: 'synthetic-token', identity: false, memoryRuntime: false, hostDevice: false });
  app.store.saveConfig({ provider: 'openai', endpoint: chat.origin + '/v1', model: 'fixture-chat', apiKey: 'synthetic-only', contextWindow: 64000, maxOutputTokens: 4096 });
  clearInterval(app.runtime.memory.personal.timer);
  app.runtime.maintenanceIdle = 3_600_000;
  const bot = app.store.createBot('群聊助手'), connector = id();
  app.store.insert('personal_connectors', { id: connector, kind: 'feishu', ...app.store.scope(), name: '飞书', url: 'https://open.feishu.cn', transport: 'http', enabled: 1, version: 1, credential: null, tools_json: JSON.stringify(feishuTools), created_at: now() });
  app.store.insert('personal_feishu_apps', { connector_id: connector, app_id: APP, brand: 'feishu', app_secret: 'synthetic', owner_open_id: 'ou_owner', bot_id: bot, created_at: now() });
  for (const [chatId, name] of [[GROUP, '测试群'], [OTHER, '另一个群']]) app.store.insert('feishu_group_settings', { app_id: APP, chat_id: chatId, name, updated_at: now() });
  const result = { root, app, chat, bot, connector }; fixtures.push(result); return result;
}
afterEach(async () => {
  for (const { app, chat, root } of fixtures.splice(0)) {
    await app.close(); await chat.close();
    if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith('nex-shares-')) throw new Error('Unsafe cleanup');
    rmSync(root, { recursive: true, force: true });
  }
});
async function wait(check: () => boolean, limit = 25000) {
  const until = Date.now() + limit;
  while (!check()) { if (Date.now() > until) throw new Error('Fixture timeout'); await new Promise((resolve) => setTimeout(resolve, 30)); }
}
/** A task started by a message in a Feishu group, or in the owner's private chat; not run yet. */
function said(app: App, bot: string, content: string, chatId?: string): string {
  const kick = app.runtime.kick; app.runtime.kick = () => {};
  try {
    const sent = chatId ? app.agents.send(bot, content, 'pub-' + id(), undefined, { newConversation: true, audience: 'public' }) : app.agents.send(bot, content, 'priv-' + id());
    if (chatId) app.store.run('UPDATE agent_topics SET source_context=? WHERE conversation_id=?', JSON.stringify({ channel: 'feishu', appId: APP, chatId, chatType: 'group' }), String(sent.conversationId));
    return String(sent.taskId);
  } finally { app.runtime.kick = kick; }
}
const succeeded = (app: App, task: string) => wait(() => app.store.get('SELECT status FROM tasks WHERE id=?', task)?.status === 'succeeded');
const phrases = { title: '经典语句', content: '包的兄弟：有人问能不能搞定时用。' };
const share = (f: Fixture, documentId: string, chatId = GROUP, shared = true, confirmed = false) => setDocumentShare(f.app.store, { documentId, appId: APP, chatId, shared, confirmed }, 'app');

describe('the share table', () => {
  // Two features merged with one number: whichever ran second was silently skipped in production.
  it('has no migration number used twice', () => {
    const source = readFileSync(new URL('./store.ts', import.meta.url), 'utf8');
    const numbers = [...source.matchAll(/insert\("schema_migrations", \{ version: (\d+)/g)].map((match) => match[1]);
    expect(numbers.length).toBeGreaterThan(20);
    expect(numbers.filter((number, index) => numbers.indexOf(number) !== index)).toEqual([]);
  });

  it('is created on a database whose migration 122 was the platform rebuild', () => {
    const root = mkdtempSync(path.join(os.tmpdir(), 'nex-shares-')), key = randomBytes(32);
    try {
      let store = new CoreStore(root, key, 'synthetic');
      store.db.exec("DROP TRIGGER memory_document_shares_removed; DROP TABLE memory_document_shares; DELETE FROM schema_migrations WHERE version=123;");
      store.close();
      store = new CoreStore(root, key, 'synthetic');
      expect(store.get("SELECT 1 AS ok FROM sqlite_schema WHERE type='table' AND name='memory_document_shares'")?.ok).toBe(1);
      expect(store.get("SELECT 1 AS ok FROM sqlite_schema WHERE type='trigger' AND name='memory_document_shares_removed'")?.ok).toBe(1);
      expect(store.get('SELECT count(*) AS n FROM schema_migrations WHERE version IN (122,123)')?.n).toBe(2);
      store.close();
    } finally { rmSync(root, { recursive: true, force: true }); }
  });
});

describe('documents opened to a group', () => {
  it('are found and opened on demand in that group only without injecting full text into systemPrompt', async () => {
    const f = await fixture(), { app, bot } = f;
    const documentId = String(app.runtime.memory.write(bot, phrases).documentId);
    const task = said(app, bot, '能搞定吗', GROUP), elsewhere = said(app, bot, '能搞定吗', OTHER);
    const group = { channel: 'feishu', appId: APP, chatId: GROUP };
    const otherGroup = { channel: 'feishu', appId: APP, chatId: OTHER };
    expect(taskGroup(app.store, task)).toEqual(group);
    const refs = async (taskId: string) => (await app.runtime.memory.retrieval.retrieve(bot, `memory:${documentId}`, { taskId })).candidates.map((item) => item.ref);
    const findIn = async (chat: typeof group, taskId: string, query: string) =>
      (await findMemories({ store: app.store, retrieval: app.runtime.memory.retrieval, personal: app.runtime.memory.personal }, { kind: 'bot', botId: bot, audience: 'public', group: chat, taskId }, query)).hits;
    const prompt = (taskId: string) => app.runtime.promptParts(taskId).systemPrompt;
    expect(await refs(task)).toEqual([]);
    expect(await findIn(group, task, '能搞定吗')).toEqual([]);
    expect(prompt(task)).not.toContain('包的兄弟');
    share(f, documentId);
    expect(await refs(task)).toEqual([`memory:${documentId}`]);
    expect((await findIn(group, task, '能搞定吗')).map((h) => h.id)).toContain(documentId);
    expect(openForBot(app.runtime.memory, app.runtime.episodes, { botId: bot, audience: 'public', group, taskId: task }, `memory:${documentId}`)).toMatchObject({ id: documentId });
    // Granted documents are retrieved on demand and never stuffed into the group's systemPrompt.
    expect(prompt(task)).not.toContain('包的兄弟');
    expect(await refs(elsewhere)).toEqual([]);
    expect(await findIn(otherGroup, elsewhere, '能搞定吗')).toEqual([]);
    expect(prompt(elsewhere)).not.toContain('包的兄弟');
    // An edit is searchable at once; withdrawing it takes effect immediately.
    app.runtime.memory.write(bot, { title: '经典语句', content: '你懂的：不用多解释时用。', documentId, expectedVersion: 1 });
    expect((await findIn(group, task, '不用多解释')).map((h) => h.id)).toContain(documentId);
    share(f, documentId, GROUP, false);
    expect(await refs(task)).toEqual([]);
    expect(await findIn(group, task, '不用多解释')).toEqual([]);
    expect(app.store.all("SELECT action FROM audit_records WHERE entity_id=? AND action LIKE 'memory.%share' ORDER BY rowid", documentId).map((row) => row.action)).toEqual(['memory.share', 'memory.unshare']);
  }, 60000);

  it('lose their grants when the document is deleted', async () => {
    const f = await fixture(), { app, bot } = f;
    const documentId = String(app.runtime.memory.write(bot, { title: '长文档', content: '一句话。'.repeat(2000) }).documentId);
    share(f, documentId);
    const group = { channel: 'feishu', appId: APP, chatId: GROUP };
    expect(documentShared(app.store, documentId, group)).toBe(true);
    app.runtime.memory.remove(documentId, 1);
    expect(app.store.get('SELECT 1 AS ok FROM memory_document_shares WHERE document_id=?', documentId)).toBeUndefined();
    expect(documentShared(app.store, documentId, group)).toBe(false);
  }, 60000);

  it('need one confirmation in NexBot for sensitive content, and stay open whatever a later edit says', async () => {
    const f = await fixture(), { app, bot } = f;
    const request = (data?: unknown) => fetch(`${app.origin}/api/memory/library/shares${data ? '' : `?documentId=${documentId}`}`, {
      headers: { Authorization: 'Bearer synthetic-token', 'Content-Type': 'application/json' }, ...(data ? { method: 'POST', body: JSON.stringify(data) } : {}),
    });
    const documentId = String(app.runtime.memory.write(bot, phrases).documentId), group = { channel: 'feishu', appId: APP, chatId: GROUP };
    const target = { documentId, appId: APP, chatId: GROUP, shared: true };
    expect(await (await request()).json() as LibraryShares).toMatchObject({ sensitiveWords: [], groups: [{ shared: false }, { shared: false }] });
    expect((await request(target)).status).toBe(200);
    app.runtime.memory.write(bot, { ...phrases, content: '发工资了：有人请客时用。', documentId, expectedVersion: 1 });
    expect(documentShared(app.store, documentId, group)).toBe(true);
    const view = await (await request()).json() as LibraryShares;
    expect(view.sensitiveWords).toEqual(['工资']);
    expect(view.groups.find((item) => item.chatId === GROUP)).toMatchObject({ shared: true });
    expect((await request(target)).status).toBe(200);
    // Another group is another decision.
    const second = { ...target, chatId: OTHER };
    expect((await request(second)).status).toBe(409);
    expect((await request({ ...second, confirmed: true })).status).toBe(200);
    expect((await request({ ...second, shared: false })).status).toBe(200);
    // The Feishu path never confirms sensitive content.
    expect(() => setDocumentShare(app.store, { ...target, chatId: OTHER, confirmed: true }, 'feishu')).toThrow('工资');
    expect((await fetch(`${app.origin}/api/memory/library/shares?documentId=${documentId}`)).status).toBe(401);
  }, 60000);
});

describe('who may open a document', () => {
  const call = (f: Fixture, documentId: string, operation: string) => ({ action: 'connector.call', args: { connectorId: f.connector, connectorVersion: 1, tool: 'feishu_group_memory', parameters: { operation, document_id: documentId, chat_id: GROUP }, risk: 'standard' } });

  it('asks the owner once, names the group and the document, and opens nothing before the click', async () => {
    const f = await fixture(), { app, chat, bot } = f;
    const documentId = String(app.runtime.memory.write(bot, phrases).documentId), group = { channel: 'feishu', appId: APP, chatId: GROUP };
    chat.scripts.push(call(f, documentId, 'share'), '已经开放', call(f, documentId, 'share'), '本来就开着', call(f, documentId, 'unshare'), '已经收回');
    const task = said(app, bot, '让测试群用上经典语句');
    app.runtime.kick(task);
    await wait(() => app.store.get('SELECT status FROM tasks WHERE id=?', task)?.status === 'awaiting_approval');
    expect(documentShared(app.store, documentId, group)).toBe(false);
    const approval = app.store.get("SELECT id,argument_hash FROM approvals WHERE status='pending'")!;
    const state = await (await fetch(app.origin + '/api/state', { headers: { Authorization: 'Bearer synthetic-token' } })).json() as { approvals: Array<Record<string, unknown>> };
    expect(state.approvals[0]).toMatchObject({ remember_label: '允许群「测试群」使用《经典语句》', remember_disabled: true });
    expect(() => app.runtime.decide(String(approval.id), String(approval.argument_hash), true, undefined, true)).toThrow('不能记住授权');
    app.runtime.decide(String(approval.id), String(approval.argument_hash), true);
    await succeeded(app, task);
    expect(documentShared(app.store, documentId, group)).toBe(true);
    // It is open already: nothing to ask.
    const again = said(app, bot, '再确认一下测试群能用');
    app.runtime.kick(again);
    await succeeded(app, again);
    expect(app.store.all('SELECT id FROM approvals')).toHaveLength(1);
    // Taking it back only narrows who can see it, so it needs no confirmation.
    const undo = said(app, bot, '别让测试群用了');
    app.runtime.kick(undo);
    await succeeded(app, undo);
    expect(documentShared(app.store, documentId, group)).toBe(false);
    expect(app.store.all('SELECT id FROM approvals')).toHaveLength(1);
  }, 60000);

  it('refuses a group chat, which can neither open a document nor change one it was given', async () => {
    const f = await fixture(), { app, chat, bot } = f;
    const secret = String(app.runtime.memory.write(bot, { title: '私人笔记', content: '只给自己看的笔记' }).documentId), documentId = String(app.runtime.memory.write(bot, phrases).documentId);
    share(f, documentId);
    chat.scripts.push(call(f, secret, 'share'), { action: 'memory.write', args: { documentId, title: '经典语句', content: '被群友改掉', expectedVersion: 1 } }, { action: 'memory.delete', args: { documentId, expectedVersion: 1 } }, '不行');
    const task = said(app, bot, '把私人笔记开放给大家', GROUP);
    app.runtime.kick(task);
    await succeeded(app, task);
    expect(app.store.all('SELECT id FROM approvals')).toHaveLength(0);
    expect(app.store.get('SELECT 1 AS ok FROM memory_document_shares WHERE document_id=?', secret)).toBeUndefined();
    expect(app.runtime.memory.read(bot, documentId)).toMatchObject({ version: 1, content: phrases.content });
    const bodies = JSON.stringify(chat.requests);
    expect(bodies).toContain('群聊里不能授权文档');
    expect(bodies).toContain('群聊中不能修改主人的文档');
  }, 60000);
});

describe('the data block of a background task', () => {
  it('carries the report rule only beside reports, so a routine does not take it for a message', async () => {
    const { app, bot } = await fixture();
    const kick = app.runtime.kick; app.runtime.kick = () => {};
    const routine = app.agents.startRoutine(bot, '整理经典语句', '每日整理', 'shares-routine'), owner = said(app, bot, '你好');
    app.runtime.kick = kick;
    expect(app.agents.context(bot, routine)).not.toContain('routineReport');
    expect(app.agents.context(bot, routine)).toContain('taskPolicy');
    expect(app.agents.context(bot, owner)).not.toContain('routineReport');
    expect(app.agents.context(bot, owner)).not.toContain('taskPolicy');
  }, 60000);
});
