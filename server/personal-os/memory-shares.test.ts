import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { randomBytes } from 'node:crypto';
import { afterEach, describe, expect, it } from 'vitest';
import type { DocumentAccessLevel, LibraryShares } from '../../shared/memory-library.ts';
import { defaultAccessLevelForDocument } from './document-access.ts';
import { feishuTools } from './feishu/tools.ts';
import { createPersonalApp } from './index.ts';
import { importMatters } from './matters.ts';
import { findMemories, openForBot } from './memory-find.ts';
import { taskGroup } from './memory-scope.ts';
import { documentShares, setDocumentShare } from './memory-shares.ts';
import { CoreStore, id, now } from './store.ts';
import { startFakePersonalMemory } from './testing/fake-personal-memory.ts';

// Document access tiers: L1 (everyone, incl. group chats), L2 (internal & group chats), L3 (owner-only).
// Personal, sensitive, and project matter/decision documents default to L3; general documents default to L1.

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
const setLevel = (f: Fixture, documentId: string, accessLevel: DocumentAccessLevel, confirmed = false) =>
  setDocumentShare(f.app.store, { documentId, accessLevel, confirmed }, 'app');

describe('document access migration 138', () => {
  // Two features merged with one number: whichever ran second was silently skipped in production.
  it('has no migration number used twice', () => {
    const source = readFileSync(new URL('./store.ts', import.meta.url), 'utf8');
    const numbers = [...source.matchAll(/insert\("schema_migrations", \{ version: (\d+)/g)].map((match) => match[1]);
    expect(numbers.length).toBeGreaterThan(20);
    expect(numbers.filter((number, index) => numbers.indexOf(number) !== index)).toEqual([]);
  });

  it('backfills personal, sensitive, and project matter/decision docs to L3, others to L1, and retires memory_document_shares', () => {
    const root = mkdtempSync(path.join(os.tmpdir(), 'nex-shares-')), key = randomBytes(32);
    let store: CoreStore | undefined;
    try {
      store = new CoreStore(root, key, 'synthetic');
      const ts = now();
      const insertDoc = (docId: string, title: string, content: string, extra: Record<string, unknown> = {}) => {
        store!.insert('memory_documents', {
          id: docId, ...store!.scope(), scope: 'workspace', bot_id: null, title, storage_key: `memory/${docId}`,
          content_hash: '0'.repeat(64), source_json: JSON.stringify({ actor: 'owner' }), status: 'active', created_at: ts, updated_at: ts, version: 1, ...extra,
        });
        store!.run('INSERT INTO memory_content(document_id, content) VALUES(?, ?)', docId, content);
      };
      store.insert('kb_books', {
        id: 'book-me', ...store.scope(), slug: 'about-me', title: '我的记录', description: '', scope: 'workspace', bot_id: null, cover: 'me',
        index_document_id: null, status: 'active', version: 1, created_at: ts, updated_at: ts,
      });
      insertDoc('doc-normal', '团队常用语录', '随便聊聊的轻松内容');
      insertDoc('doc-sensitive', '年度安排', '下个月发工资后体检');
      insertDoc('doc-personal-book', '日常记事', '普通正文', { book_id: 'book-me', page_slug: 'daily' });
      insertDoc('doc-personal-title', '个人偏好记录', '喜欢喝美式');
      insertDoc('doc-matter', '数据库迁移方案', '在副本上演练');
      store.insert('matter_pages', {
        document_id: 'doc-matter', project_key: 'nex_bot', aliases_json: '[]', open: '', ongoing: 0,
        concluded_at: ts, turns_json: '[]', absorbed_json: '[]', auto_version: 1, edits_json: '{}', updated_at: ts,
      });
      insertDoc('nexagent-decisions-1', '项目决定汇总', '使用 SQLite', { source_json: JSON.stringify({ generatedBy: 'nexagent-decisions' }) });

      // Reset migration 138 and verify backfill + legacy share table cleanup on reopen
      store.db.exec("UPDATE memory_documents SET access_level='L3'; DELETE FROM schema_migrations WHERE version=138;");
      store.close();
      store = new CoreStore(root, key, 'synthetic');
      expect(store.get("SELECT 1 AS ok FROM sqlite_schema WHERE type='table' AND name='memory_document_shares'")).toBeUndefined();
      expect(store.get('SELECT access_level FROM memory_documents WHERE id=?', 'doc-normal')?.access_level).toBe('L1');
      expect(store.get('SELECT access_level FROM memory_documents WHERE id=?', 'doc-sensitive')?.access_level).toBe('L3');
      expect(store.get('SELECT access_level FROM memory_documents WHERE id=?', 'doc-personal-book')?.access_level).toBe('L3');
      expect(store.get('SELECT access_level FROM memory_documents WHERE id=?', 'doc-personal-title')?.access_level).toBe('L3');
      expect(store.get('SELECT access_level FROM memory_documents WHERE id=?', 'doc-matter')?.access_level).toBe('L3');
      expect(store.get('SELECT access_level FROM memory_documents WHERE id=?', 'nexagent-decisions-1')?.access_level).toBe('L3');
      store.close();
      // Reopening again must NOT recreate the retired memory_document_shares table
      store = new CoreStore(root, key, 'synthetic');
      expect(store.get("SELECT 1 AS ok FROM sqlite_schema WHERE type='table' AND name='memory_document_shares'")).toBeUndefined();
      store.close();
      store = undefined;
    } finally {
      try { store?.close(); } catch { /* ignore */ }
      rmSync(root, { recursive: true, force: true });
    }
  });

  it('classifies default access levels accurately for new documents', () => {
    expect(defaultAccessLevelForDocument({ title: '经典语句', content: '轻松语录' })).toBe('L1');
    expect(defaultAccessLevelForDocument({ title: '体检结果', content: '常规内容' })).toBe('L3');
    expect(defaultAccessLevelForDocument({ title: '备忘', content: '银行卡尾号 1234' })).toBe('L3');
    expect(defaultAccessLevelForDocument({ title: '随便写', content: '普通内容', bookCover: 'me' })).toBe('L3');
    expect(defaultAccessLevelForDocument({ title: '架构决策', content: '普通内容', isMatter: true })).toBe('L3');
  });
});

describe('L1 / L2 / L3 document visibility in group chats', () => {
  it('opens L1 and L2 documents to group chats on demand, blocks L3, and never injects full text into systemPrompt', async () => {
    const f = await fixture(), { app, bot } = f;
    // General document defaults to L1 -> immediately searchable in group chats without per-group grant
    const documentId = String(app.runtime.memory.write(bot, phrases).documentId);
    expect(documentShares(app.store, documentId).accessLevel).toBe('L1');
    const task = said(app, bot, '能搞定吗', GROUP), elsewhere = said(app, bot, '能搞定吗', OTHER);
    const group = { channel: 'feishu', appId: APP, chatId: GROUP };
    const otherGroup = { channel: 'feishu', appId: APP, chatId: OTHER };
    expect(taskGroup(app.store, task)).toEqual(group);
    const refs = async (taskId: string) => (await app.runtime.memory.retrieval.retrieve(bot, `memory:${documentId}`, { taskId })).candidates.map((item) => item.ref);
    const findIn = async (chat: typeof group, taskId: string, query: string) =>
      (await findMemories({ store: app.store, retrieval: app.runtime.memory.retrieval, personal: app.runtime.memory.personal }, { kind: 'bot', botId: bot, audience: 'public', group: chat, taskId }, query)).hits;
    const prompt = (taskId: string) => app.runtime.promptParts(taskId).systemPrompt;

    // L1: open to all group chats, retrieved on demand, never stuffed into systemPrompt
    expect(await refs(task)).toEqual([`memory:${documentId}`]);
    expect((await findIn(group, task, '能搞定吗')).map((h) => h.id)).toContain(documentId);
    expect((await findIn(otherGroup, elsewhere, '能搞定吗')).map((h) => h.id)).toContain(documentId);
    expect(openForBot(app.runtime.memory, app.runtime.episodes, { botId: bot, audience: 'public', group, taskId: task }, `memory:${documentId}`)).toMatchObject({ id: documentId, access_level: 'L1' });
    expect(prompt(task)).not.toContain('包的兄弟');

    // L2: also open to group chats
    setLevel(f, documentId, 'L2');
    expect(await refs(task)).toEqual([`memory:${documentId}`]);
    expect((await findIn(group, task, '能搞定吗')).map((h) => h.id)).toContain(documentId);

    // L3: owner-only -> blocked immediately in all group chats, still open in private chat
    setLevel(f, documentId, 'L3');
    expect(await refs(task)).toEqual([]);
    expect(await findIn(group, task, '能搞定吗')).toEqual([]);
    expect(await findIn(otherGroup, elsewhere, '能搞定吗')).toEqual([]);
    expect(() => openForBot(app.runtime.memory, app.runtime.episodes, { botId: bot, audience: 'public', group, taskId: task }, `memory:${documentId}`)).toThrow('L3');
    expect(openForBot(app.runtime.memory, app.runtime.episodes, { botId: bot, audience: 'private' }, `memory:${documentId}`)).toMatchObject({ id: documentId });
    expect(app.store.all("SELECT action FROM audit_records WHERE entity_id=? AND action='memory.access' ORDER BY rowid", documentId)).toHaveLength(2);
  }, 60000);

  it('defaults sensitive docs and matter pages to L3, and requires NexBot confirmation before broadening sensitive docs', async () => {
    const f = await fixture(), { app, bot } = f;
    const request = (data?: unknown) => fetch(`${app.origin}/api/memory/library/shares${data ? '' : `?documentId=${documentId}`}`, {
      headers: { Authorization: 'Bearer synthetic-token', 'Content-Type': 'application/json' }, ...(data ? { method: 'POST', body: JSON.stringify(data) } : {}),
    });
    const documentId = String(app.runtime.memory.write(bot, { title: '发薪备忘', content: '发工资了：记得核对明细。' }).documentId);
    expect(await (await request()).json() as LibraryShares).toMatchObject({ documentId, accessLevel: 'L3', sensitiveWords: ['工资'] });

    // Project matter pages also default to L3
    const imported = importMatters(app.store, {
      projectKey: 'nex_bot', coveredUntil: 0,
      pages: [{ slug: 'infra-spec', title: '服务器拓扑', aliases: [], conclusion: '内网地址记录', body: '内网服务器说明', ongoing: false, open: '', turns: [], absorbed: [], concludedAt: now() }],
    });
    expect(documentShares(app.store, imported.documents[0]).accessLevel).toBe('L3');

    // Broadening sensitive doc without confirmation -> 409; with confirmed: true in NexBot -> 200
    expect((await request({ documentId, accessLevel: 'L2' })).status).toBe(409);
    expect((await request({ documentId, accessLevel: 'L2', confirmed: true })).status).toBe(200);
    expect(documentShares(app.store, documentId).accessLevel).toBe('L2');

    // Tightening back to L3 requires no confirmation
    expect((await request({ documentId, accessLevel: 'L3' })).status).toBe(200);
    expect(documentShares(app.store, documentId).accessLevel).toBe('L3');

    // Chat path can never confirm sensitive broadening
    expect(() => setDocumentShare(app.store, { documentId, accessLevel: 'L1', confirmed: true }, 'chat')).toThrow('工资');
    expect((await fetch(`${app.origin}/api/memory/library/shares?documentId=${documentId}`)).status).toBe(401);
  }, 60000);
});

describe('who may change document access tiers', () => {
  const call = (documentId: string, level: DocumentAccessLevel) => ({ action: 'memory.access', args: { ref: `memory:${documentId}`, level } });

  it('asks the owner once when broadening, never remembers approval, and tightens without asking', async () => {
    const f = await fixture(), { app, chat, bot } = f;
    const documentId = String(app.runtime.memory.write(bot, { ...phrases, accessLevel: 'L3' }).documentId);
    chat.scripts.push(call(documentId, 'L2'), '已经调到 L2', call(documentId, 'L2'), '本来就是 L2', call(documentId, 'L3'), '已经收回为 L3');
    const task = said(app, bot, '把经典语句调成 L2');
    app.runtime.kick(task);
    await wait(() => app.store.get('SELECT status FROM tasks WHERE id=?', task)?.status === 'awaiting_approval');
    expect(documentShares(app.store, documentId).accessLevel).toBe('L3');
    const approval = app.store.get("SELECT id,argument_hash FROM approvals WHERE status='pending'")!;
    const state = await (await fetch(app.origin + '/api/state', { headers: { Authorization: 'Bearer synthetic-token' } })).json() as { approvals: Array<Record<string, unknown>> };
    expect(state.approvals[0]).toMatchObject({ remember_label: '将《经典语句》权限调整为 L2 内部（对内部与群聊开放）', remember_disabled: true });
    expect(() => app.runtime.decide(String(approval.id), String(approval.argument_hash), true, undefined, true)).toThrow('不能记住授权');
    app.runtime.decide(String(approval.id), String(approval.argument_hash), true);
    await succeeded(app, task);
    expect(documentShares(app.store, documentId).accessLevel).toBe('L2');

    // Already L2: no confirmation needed
    const again = said(app, bot, '再确认一下经典语句是 L2');
    app.runtime.kick(again);
    await succeeded(app, again);
    expect(app.store.all('SELECT id FROM approvals')).toHaveLength(1);

    // Tightening back to L3: no confirmation needed
    const undo = said(app, bot, '把经典语句改回 L3');
    app.runtime.kick(undo);
    await succeeded(app, undo);
    expect(documentShares(app.store, documentId).accessLevel).toBe('L3');
    expect(app.store.all('SELECT id FROM approvals')).toHaveLength(1);
  }, 60000);

  it('refuses a group chat, which can neither change access tiers nor edit owner documents', async () => {
    const f = await fixture(), { app, chat, bot } = f;
    const secret = String(app.runtime.memory.write(bot, { title: '私人笔记', content: '只给自己看的笔记' }).documentId);
    const documentId = String(app.runtime.memory.write(bot, phrases).documentId);
    chat.scripts.push(
      call(secret, 'L1'),
      { action: 'memory.write', args: { documentId, title: '经典语句', content: '被群友改掉', expectedVersion: 1 } },
      { action: 'memory.delete', args: { documentId, expectedVersion: 1 } },
      '不行',
    );
    const task = said(app, bot, '把私人笔记改成 L1 开放给大家', GROUP);
    app.runtime.kick(task);
    await succeeded(app, task);
    expect(app.store.all('SELECT id FROM approvals')).toHaveLength(0);
    expect(documentShares(app.store, secret).accessLevel).toBe('L3');
    expect(app.runtime.memory.read(bot, documentId)).toMatchObject({ version: 1, content: phrases.content });
    const bodies = JSON.stringify(chat.requests);
    expect(bodies).toContain('群聊里不能修改文档权限级别');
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
