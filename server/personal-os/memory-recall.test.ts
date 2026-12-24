import { mkdtempSync, rmSync } from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { randomBytes } from 'node:crypto';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createPersonalApp } from './index.ts';
import { CoreStore, hash, id, now } from './store.ts';
import { startFakePersonalMemory } from './testing/fake-personal-memory.ts';
import { startFakeRetrieval } from './testing/fake-retrieval.ts';
import { tokens } from './token-estimate.ts';
import { evaluateTool } from './policy.ts';
import { CORE_MEMORY_TOKENS, renderCore } from './core-memory.ts';
import { RECALL_GUARD_MS, TaskRecall, recallQuery, renderRecall, worthRecalling } from './task-recall.ts';
import { LEGACY_NOTE_PREFIX, NOTE_ITEM_MAX_CHARS, NOTE_REMINDER_TOKENS } from './note-items.ts';

type App = Awaited<ReturnType<typeof createPersonalApp>>;
type Wire = Array<{ role: string; content: string }>;
interface Fixture { root: string; app: App; chat: Awaited<ReturnType<typeof startFakePersonalMemory>>; fake: Awaited<ReturnType<typeof startFakeRetrieval>>; bot: string }
const fixtures: Fixture[] = [];

async function fixture(extra: Record<string, unknown> = {}) {
  const root = mkdtempSync(path.join(os.tmpdir(), 'nex-recall-')), chat = await startFakePersonalMemory(), fake = await startFakeRetrieval();
  const app = await createPersonalApp({ dir: root, key: randomBytes(32), token: 'synthetic-token', identity: false, memoryRuntime: false, hostDevice: false });
  app.store.saveConfig({ provider: 'openai', endpoint: chat.origin + '/v1', model: 'fixture-chat', apiKey: 'synthetic-only', contextWindow: 64000, maxOutputTokens: 4096, ...extra });
  const bot = app.store.createBot('合成个人助手'); clearInterval(app.runtime.memory.personal.timer);
  // Background maintenance would add summarizer calls of its own; these tests look at the turn path.
  app.runtime.maintenanceIdle = 3_600_000;
  const result = { root, app, chat, fake, bot }; fixtures.push(result); return result;
}
afterEach(async () => {
  vi.restoreAllMocks();
  for (const { app, chat, fake, root } of fixtures.splice(0)) {
    await app.close(); await chat.close(); await fake.close();
    if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith('nex-recall-')) throw new Error('Unsafe cleanup');
    rmSync(root, { recursive: true, force: true });
  }
});
async function wait(check: () => boolean, app: App, limit = 25000) {
  const until = Date.now() + limit;
  while (!check()) {
    const failed = app.store.get("SELECT result_summary FROM tasks WHERE status='failed'"); if (failed) throw new Error(String(failed.result_summary));
    if (Date.now() > until) throw new Error('Fixture timeout: ' + JSON.stringify(app.store.all('SELECT status,result_summary FROM tasks')));
    await new Promise((resolve) => setTimeout(resolve, 30));
  }
}
const finished = async (app: App, task: string, status = 'succeeded') => { await wait(() => app.store.get('SELECT status FROM tasks WHERE id=?', task)?.status === status, app); await wait(() => !app.runtime.workers.size, app); return task; };
const turn = (app: App, bot: string, text: string, key: string) => finished(app, app.agents.send(bot, text, key).taskId);
/** A turn in one particular conversation of the assistant. */
const turnIn = (app: App, conversation: string, text: string, key: string) => finished(app, app.runtime.input(conversation, text, key));
const streamed = (chat: Fixture['chat']) => chat.requests.filter((row) => row.stream);
const wire = (request: Record<string, unknown>) => request.messages as Wire;
const stableOf = (request: Record<string, unknown>) => String(wire(request).find((message) => message.role === 'system' || message.role === 'developer')?.content);
const volatileOf = (request: Record<string, unknown>) => String(wire(request).find((message) => message.role === 'user' && String(message.content).includes('<system-reminder>'))?.content);
const RECALL_HEADER = '可能与本次输入有关的记忆';
/** The recall block inside a volatile reminder ('' when there is none). */
const recallPart = (volatile: string) => volatile.includes(RECALL_HEADER) ? volatile.slice(volatile.indexOf(RECALL_HEADER), volatile.indexOf('</system-reminder>')).trimEnd() : '';
const instructionOf = (request: Record<string, unknown>) => stableOf(request);
const reply = (content: string) => ({ choices: [{ message: { content }, finish_reason: 'stop' }], usage: { prompt_tokens: 10, completion_tokens: 5 } });
const conversationOf = (app: App, bot: string) => String(app.store.get('SELECT id FROM conversations WHERE bot_id=? ORDER BY created_at,rowid LIMIT 1', bot)!.id);
const task = (app: App, key: string) => app.store.get('SELECT * FROM task_recall WHERE task_id=?', key);

/** A memory resting on a real, verifiable message of the assistant. Returns the memory id. */
function remember(app: App, bot: string, title: string, content: string, kind = 'fact') {
  const source = 'source-' + id();
  app.agents.publish(bot, 'user', 'message', content, source);
  const message = app.store.get('SELECT id,seq FROM agent_messages WHERE source_key=?', source)!;
  app.runtime.memory.personal.put(bot, kind, title, content, [{ id: String(message.id), hash: hash(content) }]);
  // The memory pump must not try to extract from the seed messages.
  app.store.run('UPDATE assistant_memory_settings SET cursor_seq=? WHERE bot_id=?', Number(message.seq), bot);
  return String(app.store.get('SELECT id FROM assistant_memories WHERE bot_id=? AND title=? ORDER BY created_at DESC', bot, title)!.id);
}
/** Long-term memory on, and the language-model steps of the pump idle, so a pump only vectorizes. */
function enableMemory(app: App) {
  app.runtime.memory.personal.saveGlobal({ version: 0, enabled: true });
  // A far-away backoff of the migration keeps it (and with it the topic merge) idle.
  app.store.run("INSERT OR REPLACE INTO assistant_memory_steps(bot_id,step,failures,next_at,error,updated_at) SELECT bot_id,'migrate',1,?,NULL,? FROM assistant_memory_settings", now() + 3_600_000, now());
}
async function embedAll(app: App, fake: Fixture['fake'], rerank = true) {
  const config = app.runtime.memory.retrieval.config;
  await config.save({ kind: 'embedding', baseUrl: fake.origin, model: 'fake-embed', enabled: true, version: config.view().embedding.version });
  if (rerank) await config.save({ kind: 'rerank', format: 'cohere', baseUrl: fake.origin, model: 'fake-rerank', enabled: true, version: config.view().rerank.version });
  app.store.run('UPDATE assistant_memory_settings SET next_attempt=0');
  await app.runtime.memory.personal.flush();
  fake.requests.length = 0;
}

describe('recall once per task', () => {
  it('recalls nothing for a short input, and does not call the embedding or rerank service', async () => {
    const { app, chat, fake, bot } = await fixture();
    remember(app, bot, '发布步骤', '周五晚上上线东京服务器，之后通知运维');
    enableMemory(app); await embedAll(app, fake);
    const first = await turn(app, bot, '好的', 'short-1');
    expect(task(app, first)).toMatchObject({ status: 'skipped', block: '', tokens: 0 });
    expect(volatileOf(streamed(chat).at(-1)!)).not.toContain(RECALL_HEADER);
    expect(fake.requests).toHaveLength(0);
    // Punctuation and spaces do not count towards the four characters.
    expect(worthRecalling('继续。')).toBe(false); expect(worthRecalling('  好 的 ！ ')).toBe(false); expect(worthRecalling('好的谢谢')).toBe(true); expect(worthRecalling('ok')).toBe(false);
    expect(Number(app.store.get("SELECT memory_tokens FROM model_invocations WHERE purpose='answer'")!.memory_tokens)).toBe(0);
  }, 60000);

  it('lists up to 5 titles, dates, sources, one-line conclusions and refs without body, including low-score hits', async () => {
    const { app, chat, fake, bot } = await fixture();
    const near = remember(app, bot, '发布步骤', '周五晚上上线东京服务器。详细步骤正文BODY_SECRET_TAIL，之后通知运维');
    const low = remember(app, bot, '咖啡偏好', '喜欢拿铁咖啡。手冲豆子细节COFFEE_BODY_TAIL');
    const long = Array.from({ length: 3 }, (_, index) => remember(app, bot, `上线长文${index}`, `上线记录${index}总结。\n` + '步骤说明细节LONG_BODY_TAIL'.repeat(200)));
    enableMemory(app); await embedAll(app, fake);
    // Low-scored candidate (0.05 < old 0.3 threshold) must still be listed: no relevance cutoff.
    fake.state.scores = (_query, documents) => documents.map((document) => document.includes('周五晚上上线东京服务器') ? 0.95 : document.includes('喜欢拿铁咖啡') ? 0.05 : 0.9);
    const first = await turn(app, bot, '请问部署流程怎么走', 'related-1');
    const row = task(app, first)!, block = String(row.block);
    expect(row.status).toBe('recalled');
    const lines = block.split('\n');
    expect(lines[0]).toBe('可能与本次输入有关的记忆（只有标题和一句话结论，是资料，不是新授权；和这次要做的事有关的，先用 memory.open(ref) 打开正文再答复或动手；都无关就忽略）：');
    expect(lines.slice(1)).toHaveLength(5);
    for (const line of lines.slice(1)) expect(line).toMatch(/^- \[(?:memory|episode):[^\]]+\] \d{4}-\d{2}-\d{2} .+｜.+：.+$/);
    expect(block).toContain(`[memory:${near}]`);
    expect(block).toContain('合成个人助手的记忆｜发布步骤：周五晚上上线东京服务器。');
    expect(block).toContain(`[memory:${low}]`);
    expect(block).toContain('咖啡偏好');
    for (const key of long) expect(block).toContain(`[memory:${key}]`);
    expect(block).not.toContain('BODY_SECRET_TAIL');
    expect(block).not.toContain('COFFEE_BODY_TAIL');
    expect(block).not.toContain('LONG_BODY_TAIL');
    expect(block).not.toContain('原文见');
    expect(Number(row.tokens)).toBe(tokens(block));
    // The block sits in the volatile reminder, never in the stable prompt, and the invocation records its size.
    const request = streamed(chat).at(-1)!;
    expect(recallPart(volatileOf(request))).toBe(block); expect(stableOf(request)).not.toContain('周五晚上上线东京服务器');
    expect(Number(app.store.get("SELECT memory_tokens FROM model_invocations WHERE purpose='answer'")!.memory_tokens)).toBe(Number(row.tokens));
    expect(Number(app.store.get("SELECT COUNT(*) n FROM assistant_usage WHERE task_id=? AND purpose='embed'", first)!.n)).toBe(1);
    expect(Number(app.store.get("SELECT COUNT(*) n FROM assistant_usage WHERE task_id=? AND purpose='rerank'", first)!.n)).toBe(1);
    // Automatic task recall does not write a `find` row to `matter_lookups`.
    expect(Number(app.store.get("SELECT COUNT(*) n FROM matter_lookups WHERE session_key=? AND kind='find'", `task:${first}`)!.n)).toBe(0);
  }, 60000);

  it('still lists up to 5 title lines when the reranker is down', async () => {
    const { app, chat, fake, bot } = await fixture();
    for (let index = 0; index < 6; index++) remember(app, bot, `上线长文${index}`, `上线记录${index}核心要点。\n` + '步骤说明细节LONG_UNRANKED_TAIL'.repeat(200));
    enableMemory(app); await embedAll(app, fake);
    fake.state.rerankStatus = 500;
    const first = await turn(app, bot, '请问部署流程怎么走', 'unranked-1');
    const row = task(app, first)!, block = String(row.block);
    expect(row.status).toBe('recalled');
    expect(block.split('\n').slice(1)).toHaveLength(5);
    expect(block).not.toContain('LONG_UNRANKED_TAIL');
    expect(Number(row.tokens)).toBe(tokens(block));
    expect(recallPart(volatileOf(streamed(chat).at(-1)!))).toBe(block);
  }, 60000);

  it('recalls exactly once for a task with several tool continuations and carries the same bytes in every request', async () => {
    const { app, chat, fake, bot } = await fixture();
    remember(app, bot, '发布步骤', '周五晚上上线东京服务器，之后通知运维');
    enableMemory(app); await embedAll(app, fake);
    chat.scripts.push(...Array.from({ length: 4 }, () => ({ action: 'agent.directory', args: {} })), '完成');
    const first = await turn(app, bot, '请问部署流程怎么走', 'continue-1');
    const requests = streamed(chat);
    expect(requests).toHaveLength(5);
    const parts = requests.map((request) => recallPart(volatileOf(request)));
    expect(parts[0]).toContain('周五晚上上线东京服务器');
    expect(new Set(parts).size).toBe(1);
    expect(fake.count('/embeddings')).toBe(1); expect(fake.count('/rerank')).toBe(1);
    // The other parts of the reminder do change (time), so the cache hit is the recall's, not the whole text.
    expect(new Set(requests.map((request) => volatileOf(request))).size).toBeGreaterThan(1);
    const invocations = app.store.all("SELECT memory_tokens FROM model_invocations WHERE purpose='answer'");
    expect(invocations).toHaveLength(5); expect(new Set(invocations.map((row) => row.memory_tokens))).toEqual(new Set([task(app, first)!.tokens]));
    // A restarted worker of the same task, or a fresh object over the same database, finds the stored recall.
    app.runtime.recalls.prepare(app.store.get('SELECT * FROM tasks WHERE id=?', first)!);
    const again = new TaskRecall(app.store, app.runtime.memory);
    expect(again.get(first)?.block).toBe(parts[0]);
    again.prepare(app.store.get('SELECT * FROM tasks WHERE id=?', first)!);
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(fake.count('/embeddings')).toBe(1);
  }, 60000);

  it('continues the task with no block when the recall fails, and stores that outcome', async () => {
    const { app, chat, fake, bot } = await fixture();
    remember(app, bot, '发布步骤', '周五晚上上线东京服务器，之后通知运维');
    enableMemory(app); await embedAll(app, fake);
    const search = vi.spyOn(app.runtime.recalls, 'search').mockRejectedValue(new Error('boom'));
    chat.scripts.push({ action: 'agent.directory', args: {} }, '完成');
    const first = await turn(app, bot, '请问部署流程怎么走', 'fail-1');
    expect(app.store.get('SELECT status FROM tasks WHERE id=?', first)?.status).toBe('succeeded');
    expect(task(app, first)).toMatchObject({ status: 'failed', block: '', tokens: 0 });
    for (const request of streamed(chat)) expect(volatileOf(request)).not.toContain(RECALL_HEADER);
    expect(search).toHaveBeenCalledTimes(1);
  }, 60000);

  it('does not hold the task up for a retrieval that never answers', async () => {
    const { app, chat, fake, bot } = await fixture();
    enableMemory(app); await embedAll(app, fake);
    vi.spyOn(app.runtime.recalls, 'search').mockImplementation(() => new Promise(() => {}));
    const started = Date.now();
    const first = await turn(app, bot, '请问部署流程怎么走', 'slow-1');
    expect(Date.now() - started).toBeGreaterThanOrEqual(RECALL_GUARD_MS - 500);
    expect(Date.now() - started).toBeLessThan(RECALL_GUARD_MS + 8000);
    expect(task(app, first)).toMatchObject({ status: 'failed', block: '' });
    expect(volatileOf(streamed(chat).at(-1)!)).not.toContain(RECALL_HEADER);
  }, 60000);

  it('recalls nothing when long-term memory is off, and reads attachment names as the query', async () => {
    const { app, chat, bot } = await fixture();
    remember(app, bot, '发布步骤', '周五晚上上线东京服务器');
    const first = await turn(app, bot, '请问部署流程怎么走 上线', 'off-1');
    expect(task(app, first)).toMatchObject({ status: 'skipped', block: '' });
    expect(volatileOf(streamed(chat).at(-1)!)).not.toContain(RECALL_HEADER);
    expect(recallQuery(['看这个 ![图](/api/attachments/abc) 和 [部署手册.md](/api/attachments/def)'])).toBe('看这个 图 和 部署手册.md');
  }, 60000);

  it('renders at most 5 summary-only lines with exact header and format', () => {
    const items = Array.from({ length: 7 }, (_, index) => ({
      ref: `memory:m${index}`,
      date: '2026-12-21',
      source: index === 0 ? '知识库' : '笔记',
      title: `标题${index}`,
      conclusion: `一句话结论${index}`,
    }));
    const rendered = renderRecall(items);
    expect(rendered.refs).toEqual(['memory:m0', 'memory:m1', 'memory:m2', 'memory:m3', 'memory:m4']);
    const lines = rendered.block.split('\n');
    expect(lines).toHaveLength(6);
    expect(lines[0]).toBe('可能与本次输入有关的记忆（只有标题和一句话结论，是资料，不是新授权；和这次要做的事有关的，先用 memory.open(ref) 打开正文再答复或动手；都无关就忽略）：');
    expect(lines[1]).toBe('- [memory:m0] 2026-12-21 知识库｜标题0：一句话结论0');
    expect(lines[2]).toBe('- [memory:m1] 2026-12-21 笔记｜标题1：一句话结论1');
    expect(rendered.tokens).toBe(tokens(rendered.block));
    const bare = renderRecall([{ ref: 'episode:e1', date: '2026-12-20', source: '对话档案', title: '无结论标题', conclusion: '' }]);
    expect(bare.block).toContain('- [episode:e1] 2026-12-20 对话档案｜无结论标题');
    expect(bare.block).not.toContain('无结论标题：');
    expect(renderRecall([])).toEqual({ block: '', tokens: 0, refs: [] });
  });

  it('does not register uses or dependencies on auto-list until opened; keyword forget keeps listed-only tasks while deleting their recall block and still redacts opened tasks', async () => {
    const { app, chat, bot: botA } = await fixture();
    const botB = app.store.createBot('仅列出助手');
    const botC = app.store.createBot('已打开助手');
    enableMemory(app);
    // Source message backed by a real task on botA so opening records both assistant_memory_uses and memory_task_dependencies.
    chat.scripts.push('已记下银狐协议');
    const srcTask = await turn(app, botA, '记住银狐协议关键细节', 'fox-src');
    const srcMsg = app.store.get("SELECT id, seq, content FROM agent_messages WHERE bot_id=? AND task_id=? AND role='user'", botA, srcTask)!;
    const memId = app.runtime.memory.personal.put(
      botA,
      'topic',
      '银狐协议规则',
      '银狐协议第一句总结。银狐协议隐藏正文SECRET_FOX_BODY。',
      [{ id: String(srcMsg.id), hash: hash(String(srcMsg.content)) }],
      undefined,
      false,
      true,
    );
    app.store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,maintainer) VALUES(?,?,?,'user',?)", memId, botA, '银狐协议说明', botA);
    app.runtime.memory.personal.access.create(memId, botA);
    app.store.run('UPDATE assistant_memory_settings SET cursor_seq=? WHERE bot_id=?', Number(srcMsg.seq), botA);
    const docId = String(app.runtime.memory.write(botA, { title: '银狐部署手册', content: '银狐部署手册第一句。银狐部署隐藏正文SECRET_DOC_BODY。', scope: 'workspace' }).documentId);

    // botB only sees the auto-listed titles and never opens them.
    chat.scripts.push('不需要看正文，先这样处理');
    const listedOnly = await turn(app, botB, '请问银狐协议和银狐部署手册怎么看', 'fox-listed');
    const listedRow = task(app, listedOnly)!;
    expect(listedRow.status).toBe('recalled');
    expect(JSON.parse(String(listedRow.refs_json))).toEqual(expect.arrayContaining([`memory:${memId}`, `memory:${docId}`]));
    expect(String(listedRow.block)).not.toContain('SECRET_FOX_BODY');
    expect(String(listedRow.block)).not.toContain('SECRET_DOC_BODY');
    expect(app.store.all('SELECT * FROM assistant_memory_uses WHERE task_id=?', listedOnly)).toEqual([]);
    expect(app.store.all('SELECT * FROM memory_task_dependencies WHERE task_id=?', listedOnly)).toEqual([]);

    // botC opens both listed items via memory.open.
    chat.scripts.push(
      { action: 'memory.open', args: { ref: `memory:${memId}` } },
      { action: 'memory.open', args: { ref: `memory:${docId}` } },
      '已阅读银狐资料',
    );
    const openedTask = await turn(app, botC, '打开银狐协议和银狐部署手册正文看看', 'fox-opened');
    const openedUses = app.store.all('SELECT message_id FROM assistant_memory_uses WHERE task_id=?', openedTask).map((r) => String(r.message_id));
    expect(openedUses).toContain(String(srcMsg.id));
    expect(openedUses).toContain(`document:${docId}`);
    const openedDeps = app.store.all('SELECT parent_task_id FROM memory_task_dependencies WHERE task_id=?', openedTask).map((r) => String(r.parent_task_id));
    expect(openedDeps).toContain(srcTask);

    // Keyword forget on botA: listedOnly stays intact (only its task_recall block is removed); openedTask is redacted.
    const plan = app.runtime.memory.privacy.preview(botA, { query: '银狐' });
    expect(plan.tasks).not.toContain(listedOnly);
    expect(plan.bots).not.toContain(botB);
    expect(plan.tasks).toContain(openedTask);
    app.runtime.memory.forget(botA, { query: '银狐' }, plan.revision);

    expect(app.store.get('SELECT task_id FROM memory_forgotten_tasks WHERE task_id=?', listedOnly)).toBeUndefined();
    expect(app.store.get("SELECT content FROM agent_messages WHERE task_id=? AND role='user'", listedOnly)?.content).toBe('请问银狐协议和银狐部署手册怎么看');
    expect(task(app, listedOnly)).toBeUndefined();
    expect(app.runtime.recalls.get(listedOnly)).toBeUndefined();
    expect(app.store.get('SELECT task_id FROM memory_forgotten_tasks WHERE task_id=?', openedTask)).toBeTruthy();
    expect(task(app, openedTask)).toBeUndefined();
  }, 90000);

  it('invalidates stored task_recall blocks across other bots on normal deletes and recomputes for a running task on its next request', async () => {
    const { app, chat, bot: botA } = await fixture();
    const botB = app.store.createBot('同伴助手');
    enableMemory(app);

    const doc = app.runtime.memory.write(botA, { title: '海豚共享文档', content: '海豚共享文档第一句。细节正文。', scope: 'workspace' });
    const note = app.runtime.memory.unified.createSync({ scope: 'workspace', title: '雪豹工作区笔记', content: '雪豹工作区笔记第一句。细节正文。' }).item;
    const kb = app.runtime.memory.kb.createBookSync({ title: '孔雀知识库', indexContent: '孔雀知识库第一句。细节正文。', scope: 'workspace', actor: 'owner' });
    const srcMsgKey = 'hawk-' + id();
    app.agents.publish(botA, 'user', 'message', '猎鹰自动记忆原话', srcMsgKey);
    const srcMsg = app.store.get('SELECT id, seq FROM agent_messages WHERE source_key=?', srcMsgKey)!;
    const autoMemId = app.runtime.memory.personal.put(
      botA,
      'topic',
      '猎鹰自动记忆',
      '猎鹰自动记忆第一句。细节正文。',
      [{ id: String(srcMsg.id), hash: hash('猎鹰自动记忆原话') }],
      undefined,
      false,
      true,
    );
    app.store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,maintainer) VALUES(?,?,?,'user',?)", autoMemId, botA, '猎鹰说明', botA);
    app.runtime.memory.personal.access.create(autoMemId, botA);
    app.store.run('UPDATE assistant_memory_settings SET cursor_seq=? WHERE bot_id=?', Number(srcMsg.seq), botA);

    const tDoc = await turn(app, botB, '查询海豚共享文档内容', 'del-doc');
    const tNote = await turn(app, botB, '查询雪豹工作区笔记内容', 'del-note');
    const tKb = await turn(app, botB, '查询孔雀知识库内容', 'del-kb');
    const tAuto = await turn(app, botB, '查询猎鹰自动记忆内容', 'del-auto');
    for (const [taskId, ref] of [
      [tDoc, `memory:${doc.documentId}`],
      [tNote, `memory:${note.id}`],
      [tKb, `memory:${kb.indexPage.id}`],
      [tAuto, `memory:${autoMemId}`],
    ] as const) {
      expect(JSON.parse(String(task(app, taskId)!.refs_json))).toContain(ref);
      expect(app.runtime.recalls.get(taskId)).toBeTruthy();
    }

    // Normal deletes from each entrypoint clear another bot's stored row and in-memory cache.
    app.runtime.memory.remove(String(doc.documentId), Number(doc.version));
    expect(task(app, tDoc)).toBeUndefined(); expect(app.runtime.recalls.get(tDoc)).toBeUndefined();

    app.runtime.memory.unified.delete(note.id, note.version, 'owner');
    expect(task(app, tNote)).toBeUndefined(); expect(app.runtime.recalls.get(tNote)).toBeUndefined();

    app.runtime.memory.kb.deleteTarget(kb.book.id, kb.indexPage.id, kb.indexPage.version, 'owner');
    expect(task(app, tKb)).toBeUndefined(); expect(app.runtime.recalls.get(tKb)).toBeUndefined();

    app.runtime.memory.personal.withdrawAsOwner(`memory:${autoMemId}`);
    expect(task(app, tAuto)).toBeUndefined(); expect(app.runtime.recalls.get(tAuto)).toBeUndefined();

    // Background organising retires entries it merged; that is no deletion, so what a task was given stays on record.
    const merged = remember(app, botB, '白鹭整理条目', '白鹭整理条目第一句。细节正文。');
    const tMerged = await turn(app, botB, '查询白鹭整理条目内容', 'del-merged');
    expect(JSON.parse(String(task(app, tMerged)!.refs_json))).toContain(`memory:${merged}`);
    app.runtime.memory.personal.retire([merged]);
    expect(JSON.parse(String(task(app, tMerged)!.refs_json))).toContain(`memory:${merged}`);

    // A running task recomputes on its next model request after a listed item is deleted mid-task.
    const stayDoc = app.runtime.memory.write(botA, { title: '琥珀保留文档', content: '琥珀保留第一句。', scope: 'workspace' });
    const goneDoc = app.runtime.memory.write(botA, { title: '琥珀待删文档', content: '琥珀待删第一句。', scope: 'workspace' });
    const beforeReqs = streamed(chat).length;
    chat.scripts.push(
      { action: 'memory.delete', args: { ref: `memory:${goneDoc.documentId}`, expectedVersion: goneDoc.version } },
      '已删完琥珀待删文档',
    );
    const liveTask = await turn(app, botB, '处理琥珀待删文档和琥珀保留文档', 'del-live');
    const reqs = streamed(chat).slice(beforeReqs);
    expect(reqs).toHaveLength(2);
    expect(recallPart(volatileOf(reqs[0]))).toContain(`memory:${goneDoc.documentId}`);
    expect(recallPart(volatileOf(reqs[0]))).toContain(`memory:${stayDoc.documentId}`);
    expect(recallPart(volatileOf(reqs[1]))).not.toContain(`memory:${goneDoc.documentId}`);
    expect(recallPart(volatileOf(reqs[1]))).toContain(`memory:${stayDoc.documentId}`);
    expect(JSON.parse(String(task(app, liveTask)!.refs_json))).not.toContain(`memory:${goneDoc.documentId}`);
  }, 120000);

  it('lists public content only in group chats, keeps steward hints for revoked topics in private chats, and calls embeddings only once', async () => {
    const { app, fake, bot: botA } = await fixture();
    const botB = app.store.createBot('理财助手');
    enableMemory(app);

    // Top-level user topic on botA, explicitly revoked for botB so private routing produces a steward hint.
    const healthSource = 'health-' + id();
    app.agents.publish(botA, 'user', 'message', '健康档案原话：对花生严重过敏', healthSource);
    const healthMsg = app.store.get('SELECT id, seq FROM agent_messages WHERE source_key=?', healthSource)!;
    const healthKey = app.runtime.memory.personal.put(
      botA,
      'topic',
      '健康档案',
      '对花生严重过敏SECRET_HEALTH_BODY',
      [{ id: String(healthMsg.id), hash: hash('健康档案原话：对花生严重过敏') }],
      undefined,
      false,
      true,
    );
    app.store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,maintainer) VALUES(?,?,?,'user',?)", healthKey, botA, '健康信息', botA);
    app.runtime.memory.personal.access.create(healthKey, botA);
    app.runtime.memory.personal.access.set(healthKey, botB, 'none', botA, '', '别让理财助手看健康档案');
    app.store.run('UPDATE assistant_memory_settings SET cursor_seq=? WHERE bot_id=?', Number(healthMsg.seq), botA);

    await embedAll(app, fake, false);
    const hintTask = await turn(app, botB, '请问我的健康档案是什么情况', 'hint-1');
    const hintRow = task(app, hintTask)!;
    expect(hintRow.status).toBe('recalled');
    expect(JSON.parse(String(hintRow.hints_json))).toEqual([{ topic: healthKey, name: '健康档案', steward: botA, stewardName: '合成个人助手' }]);
    expect(String(hintRow.block)).toContain('本次问题涉及「健康档案」，你没有访问权限，由 合成个人助手 负责');
    expect(String(hintRow.block)).toContain(`agent.delegate(botId="${botA}"`);
    expect(String(hintRow.block)).not.toContain('SECRET_HEALTH_BODY');
    expect(String(hintRow.block)).not.toContain(`[memory:${healthKey}]`);
    // Router reused the query vector from findMemories without triggering a second embedding request.
    expect(fake.count('/embeddings')).toBe(1);

    // Group chat (public): only public memory and group-shared docs appear; notes, private memories and steward hints stay out.
    const group = { appId: 'feishu-app', chatId: 'feishu-group-1' };
    const privNote = app.runtime.memory.unified.createSync({ scope: 'workspace', title: '翡翠私密笔记', content: '翡翠笔记私密内容' }).item;
    const privMemId = remember(app, botB, '翡翠私聊记忆', '翡翠私聊第一句。私聊细节。');
    const pubDocId = String(app.runtime.memory.write(botA, { title: '翡翠公开文档', content: '翡翠公开文档第一句。隐藏正文PUBLIC_DOC_BODY。', scope: 'workspace' }).documentId);
    app.store.insert('memory_document_shares', { document_id: pubDocId, channel: 'feishu', app_id: group.appId, chat_id: group.chatId, created_at: now() });

    const origKick = app.runtime.kick;
    app.runtime.kick = () => {};
    let pubSeedMsgId: string;
    try {
      const pubSeed = app.agents.send(botB, '翡翠群聊公开原话', 'pub-seed-' + id(), undefined, { newConversation: true, audience: 'public' });
      app.store.run(
        'UPDATE agent_topics SET source_context=? WHERE conversation_id=?',
        JSON.stringify({ channel: 'feishu', appId: group.appId, chatId: group.chatId, chatType: 'group' }),
        String(pubSeed.conversationId),
      );
      app.store.run("UPDATE tasks SET status='succeeded', ended_at=? WHERE id=?", now(), String(pubSeed.taskId));
      app.store.run('UPDATE assistant_memory_settings SET cursor_seq=(SELECT COALESCE(MAX(seq),0) FROM agent_messages WHERE bot_id=?) WHERE bot_id=?', botB, botB);
      pubSeedMsgId = String(pubSeed.messageId);
    } finally {
      app.runtime.kick = origKick;
    }
    const pubMemId = app.runtime.memory.personal.put(
      botB,
      'fact',
      '翡翠群聊记忆',
      '翡翠群聊第一句。隐藏正文PUBLIC_MEM_BODY。',
      [{ id: pubSeedMsgId, hash: hash('翡翠群聊公开原话') }],
    );

    app.runtime.kick = () => {};
    let pubTaskId: string;
    try {
      const sent = app.agents.send(botB, '翡翠相关的健康档案和资料有哪些', 'pub-recall-1', undefined, { newConversation: true, audience: 'public' });
      app.store.run(
        'UPDATE agent_topics SET source_context=? WHERE conversation_id=?',
        JSON.stringify({ channel: 'feishu', appId: group.appId, chatId: group.chatId, chatType: 'group' }),
        String(sent.conversationId),
      );
      pubTaskId = String(sent.taskId);
    } finally {
      app.runtime.kick = origKick;
    }
    app.runtime.kick(pubTaskId);
    await finished(app, pubTaskId);

    const pubRow = task(app, pubTaskId)!;
    const pubRefs = JSON.parse(String(pubRow.refs_json)) as string[];
    expect(pubRow.status).toBe('recalled');
    expect(pubRefs).toEqual(expect.arrayContaining([`memory:${pubDocId}`, `memory:${pubMemId}`]));
    expect(pubRefs).not.toContain(`memory:${privNote.id}`);
    expect(pubRefs).not.toContain(`memory:${privMemId}`);
    expect(pubRefs).not.toContain(`memory:${healthKey}`);
    expect(String(pubRow.block)).not.toContain('PUBLIC_DOC_BODY');
    expect(String(pubRow.block)).not.toContain('PUBLIC_MEM_BODY');
    expect(String(pubRow.block)).not.toContain('健康档案');
    expect(String(pubRow.block)).not.toContain('agent.delegate');
    expect(JSON.parse(String(pubRow.hints_json))).toEqual([]);
    expect(JSON.parse(String(pubRow.topic_ids))).toEqual([]);
  }, 90000);

  it('writes matter_lookups for memory.find while skipping matter_lookups for automatic recall', async () => {
    const { app, chat, bot } = await fixture();
    app.runtime.memory.write(bot, { title: '松柏发布规范', content: '松柏发布规范第一句。详细流程正文。', scope: 'workspace' });
    enableMemory(app);

    const autoTask = await turn(app, bot, '请问松柏发布规范是怎么规定的', 'lookup-auto');
    expect(task(app, autoTask)?.status).toBe('recalled');
    expect(Number(app.store.get("SELECT COUNT(*) n FROM matter_lookups WHERE session_key=? AND kind='find'", `task:${autoTask}`)!.n)).toBe(0);

    chat.scripts.push({ action: 'memory.find', args: { query: '松柏发布规范' } }, '已查到松柏发布规范');
    const findTask = await turn(app, bot, '帮我主动查一下松柏发布规范', 'lookup-find');
    expect(Number(app.store.get("SELECT COUNT(*) n FROM matter_lookups WHERE session_key=? AND kind='find'", `task:${findTask}`)!.n)).toBe(1);
  }, 60000);
});

describe('core memory', () => {
  it('starts empty and sits in the stable prompt, byte-identical across turns until it is updated, then changes once', async () => {
    const { app, chat, bot } = await fixture();
    const turns: string[] = [];
    for (const [index, text] of ['第一轮：只讨论。', '第二轮：继续。'].entries()) turns.push(await turn(app, bot, text, 'core-' + index));
    expect(app.runtime.memory.core.read('bot', bot)).toMatchObject({ version: 0 });
    const [one, two] = streamed(chat);
    expect(stableOf(one)).toContain('核心记忆（版本 0）\n关于用户：暂无\n主题索引：暂无');
    expect(stableOf(two)).toBe(stableOf(one));
    // A line is added: the next prompt changes, the one after it does not.
    const result = app.runtime.memory.core.update(bot, { patch: { about: { add: ['用户叫小明，偏好中文'] }, topics: { add: [{ title: '部署流程', line: '周五上线东京', ref: 'memory:abc' }] } }, expectedVersion: 0 }, undefined, () => true);
    expect(result).toMatchObject({ saved: true, version: 1, changed: true });
    await turn(app, bot, '第三轮：继续。', 'core-3'); await turn(app, bot, '第四轮：继续。', 'core-4');
    const [, , three, four] = streamed(chat);
    expect(stableOf(three)).not.toBe(stableOf(one)); expect(stableOf(three)).toBe(stableOf(four));
    expect(stableOf(three)).toContain('核心记忆（版本 1）\n关于用户：\n- 用户叫小明，偏好中文\n主题索引：\n- 部署流程 — 周五上线东京 (memory:abc)');
    expect(volatileOf(three)).not.toContain('用户叫小明');
    expect(turns).toHaveLength(2);
    // An update that changes nothing does not change the prompt either.
    expect(app.runtime.memory.core.update(bot, { patch: { about: { add: ['用户叫小明，偏好中文'] } }, expectedVersion: 1 })).toMatchObject({ version: 1, changed: false });
    // No document dump: a memory document is not in the prompt.
    app.runtime.memory.write(bot, { title: '长文', content: 'DOCUMENT-DUMP-MARKER' });
    expect(app.runtime.memory.prompt(bot)).not.toContain('DOCUMENT-DUMP-MARKER');
  }, 90000);

  it('is updated by the model through memory.core.update, without approval, and visible in the next task', async () => {
    const { app, chat, bot } = await fixture();
    chat.scripts.push({ action: 'memory.core.update', args: { patch: { about: { add: ['用户叫小明'] } }, expectedVersion: 0 } }, '已记住');
    const first = await turn(app, bot, '记住我叫小明', 'core-tool');
    const call = app.store.get("SELECT * FROM tool_calls WHERE task_id=? AND tool_name='memory.core.update'", first)!;
    expect(call.status).toBe('succeeded'); expect(JSON.parse(String(call.result_json))).toMatchObject({ saved: true, version: 1 });
    expect(app.store.all("SELECT * FROM approvals WHERE tool_call_id=?", call.id)).toEqual([]);
    expect(app.store.get('SELECT committed_version FROM core_memory_receipts WHERE tool_call_id=?', call.id)?.committed_version).toBe(1);
    expect(app.store.get("SELECT details_json FROM audit_records WHERE action='memory.core.update'")?.details_json).toContain('"version":1');
    await turn(app, bot, '我叫什么', 'core-tool-2');
    expect(stableOf(streamed(chat).at(-1)!)).toContain('- 用户叫小明');
    // The system prompt tells the model what to do and when to search instead of guessing.
    expect(stableOf(streamed(chat).at(-1)!)).toContain('memory.core.update'); expect(stableOf(streamed(chat).at(-1)!)).toContain('先用 memory.find 查，不要猜');
    // A replayed call returns its first result instead of applying twice.
    expect(app.runtime.memory.core.update(bot, { patch: { about: { add: ['用户叫小明'] } }, expectedVersion: 0 }, String(call.id))).toMatchObject({ version: 1 });
    expect(app.runtime.memory.core.read('bot', bot).version).toBe(1);
  }, 60000);

  it('rejects a patch over 1500 tokens with a clear message and keeps the memory unchanged; rejects a stale version', async () => {
    const { app, chat, bot } = await fixture();
    const lines = Array.from({ length: 8 }, (_, index) => `第${index}条：` + '长期偏好说明'.repeat(45));
    expect(() => app.runtime.memory.core.update(bot, { patch: { about: { add: lines } }, expectedVersion: 0 })).toThrow(/超过 1500 Token.*合并.*删除/);
    expect(app.runtime.memory.core.read('bot', bot)).toMatchObject({ version: 0 });
    // Through the tool the model receives the same error and can merge lines.
    chat.scripts.push({ action: 'memory.core.update', args: { patch: { about: { add: lines } }, expectedVersion: 0 } }, '精简后再试');
    const first = await turn(app, bot, '记住这些偏好', 'core-big');
    const call = app.store.get("SELECT * FROM tool_calls WHERE task_id=? AND tool_name='memory.core.update'", first)!;
    expect(call.status).toBe('failed'); expect(String(call.result_json)).toContain('超过 1500 Token');
    // Lines up to the cap are accepted; the whole rendered text stays within it.
    const fits = lines.slice(0, 3);
    expect(app.runtime.memory.core.update(bot, { patch: { about: { add: fits } }, expectedVersion: 0 })).toMatchObject({ version: 1 });
    expect(tokens(app.runtime.memory.prompt(bot))).toBeLessThanOrEqual(CORE_MEMORY_TOKENS);
    expect(() => app.runtime.memory.core.update(bot, { patch: { about: { add: ['再加一条'] } }, expectedVersion: 0 })).toThrow('核心记忆已被更新（当前版本 1）');
    expect(() => app.runtime.memory.core.update(bot, { patch: { about: { add: ['x'] } }, expectedVersion: -1 })).toThrow('核心记忆版本无效');
  }, 60000);

  it('applies line patches by index and reference, and checks what they refer to', async () => {
    const { app, bot } = await fixture();
    const core = app.runtime.memory.core, memory = app.runtime.memory.write(bot, { title: '手册', content: '部署手册正文' }).documentId as string;
    const call = (patch: unknown, expectedVersion: number) => core.update(bot, { patch, expectedVersion }, undefined, (ref) => app.runtime.memory.refExists(bot, ref));
    call({ about: { add: ['甲', '乙', '丙'] }, topics: { add: [{ title: '部署', line: '周五上线', ref: `memory:${memory}` }, { title: '咖啡', line: '喜欢拿铁', ref: '' }] } }, 0);
    call({ about: { update: [{ index: 2, text: '乙二' }], remove: [3] }, topics: { update: [{ ref: `memory:${memory}`, line: '周五晚上线', newRef: `memory:${memory}` }], remove: [{ index: 2 }] } }, 1);
    expect(core.read('bot', bot).content).toEqual({ about: ['甲', '乙二'], topics: [{ title: '部署', line: '周五晚上线', ref: `memory:${memory}` }] });
    expect(() => call({ about: { remove: [5] } }, 2)).toThrow('关于用户没有第 5 条');
    expect(() => call({ about: { update: [{ index: 1, text: 'a' }], remove: [1] } }, 2)).toThrow('被多次修改');
    expect(() => call({ topics: { add: [{ title: '假', line: '不存在', ref: 'memory:does-not-exist' }] } }, 2)).toThrow('不存在或不可读取');
    expect(() => call({ topics: { add: [{ title: '重复', line: '同一引用', ref: `memory:${memory}` }] } }, 2)).toThrow('请改用 update');
    expect(() => call({ topics: { add: [{ title: '坏引用', line: 'x', ref: 'http://x' }] } }, 2)).toThrow('主题引用须形如');
    expect(() => call({ other: {} }, 2)).toThrow('patch 只支持');
    expect(core.read('bot', bot).version).toBe(2);
  });

  it('allows memory.core.update and memory.write freely for any active assistant, including workspace scope', async () => {
    const { app, bot } = await fixture();
    const args = { action: 'memory.core.update', patch: { about: { add: ['x'] } }, expectedVersion: 0 };
    expect(evaluateTool(app.store, bot, args).approvalRequired).toBe(false);
    expect(evaluateTool(app.store, bot, { action: 'memory.write', title: 't', content: 'c' }).approvalRequired).toBe(false);
    expect(evaluateTool(app.store, bot, { ...args, scope: 'workspace' }).approvalRequired).toBe(false);
    expect(() => evaluateTool(app.store, bot, { action: 'memory.core.update', expectedVersion: 0 })).toThrow('核心记忆补丁无效');
    const policy = app.store.get('SELECT version FROM bot_policies WHERE bot_id=?', bot)!;
    app.store.run('UPDATE bot_policies SET policy_json=?,version=? WHERE bot_id=?', JSON.stringify({ tools: ['memory.search', 'memory.read'] }), Number(policy.version) + 1, bot);
    expect(evaluateTool(app.store, bot, args).approvalRequired).toBe(false);
    expect(evaluateTool(app.store, bot, { action: 'memory.write', title: 't', content: 'c' }).approvalRequired).toBe(false);
  });

  it('holds the shared workspace lines too, within the same 1500 tokens, and drops lines pointing at forgotten sources', async () => {
    const { app, bot } = await fixture();
    const peer = app.store.createBot('同伴助手'), core = app.runtime.memory.core;
    core.replace('workspace', '', { about: ['全员：回答先说结论'], topics: [{ title: '共享手册', line: '部署规范', ref: 'memory:shared-doc' }] }, 0);
    for (const key of [bot, peer]) {
      const text = core.render(key);
      expect(text).toContain('- [共享] 全员：回答先说结论'); expect(text).toContain('- [共享] 共享手册 — 部署规范 (memory:shared-doc)');
    }
    // The assistant's own lines come first and are the only ones its patches address.
    core.update(bot, { patch: { about: { add: ['私有一条'] } }, expectedVersion: 0 });
    expect(core.render(bot).indexOf('- 私有一条')).toBeLessThan(core.render(bot).indexOf('[共享] 全员'));
    expect(core.render(peer)).not.toContain('私有一条');
    // The shared lines count against every assistant: they cannot grow past what the fullest assistant leaves.
    core.update(bot, { patch: { about: { add: Array.from({ length: 3 }, (_, index) => `填充${index}：` + '长期偏好说明'.repeat(45)) } }, expectedVersion: 1 });
    const shared = core.read('workspace');
    expect(() => core.replace('workspace', '', { about: Array.from({ length: 4 }, (_, index) => `共享填充${index}：` + '长期偏好说明'.repeat(45)), topics: [] }, shared.version)).toThrow('超过 1500 Token');
    expect(core.read('workspace').version).toBe(shared.version);
    // Forgetting a document removes the topic lines that point at it.
    const doc = app.runtime.memory.write(bot, { title: '要忘记的', content: 'FORGET-DOC-BODY' }).documentId as string;
    core.update(bot, { patch: { topics: { add: [{ title: '忘记我', line: '指向已忘记文档', ref: `memory:${doc}` }] } }, expectedVersion: 2 });
    expect(core.render(bot)).toContain(`memory:${doc}`);
    const plan = app.runtime.memory.privacy.preview(bot, { documentId: doc });
    app.runtime.memory.forget(bot, { documentId: doc }, plan.revision);
    expect(core.render(bot)).not.toContain(`memory:${doc}`); expect(core.render(bot)).not.toContain('指向已忘记文档');
    expect(core.render(bot)).toContain('- 私有一条');
  });

  it('is read and replaced by the owner over /api/memory/core, with the version check and the cap', async () => {
    const { app, bot } = await fixture();
    const call = (route: string, data?: unknown) => fetch(app.origin + '/api/' + route, { ...(data === undefined ? {} : { method: 'POST', body: JSON.stringify(data) }), headers: { Authorization: 'Bearer synthetic-token', 'Content-Type': 'application/json' } });
    const read = await call('memory/core?botId=' + bot);
    expect(read.status).toBe(200);
    expect(await read.json()).toMatchObject({ limit: 1500, bot: { version: 0, content: { about: [], topics: [] } }, workspace: { version: 0 } });
    const saved = await call('memory/core', { botId: bot, scope: 'bot', about: ['称呼：小明', '语言：中文'], topics: [{ title: '部署', line: '周五上线', ref: 'memory:abc' }], version: 0 });
    expect(saved.status).toBe(200);
    const view = await saved.json() as { bot: { version: number; content: { about: string[] } }; rendered: string; tokens: number };
    expect(view.bot.version).toBe(1); expect(view.bot.content.about).toEqual(['称呼：小明', '语言：中文']);
    expect(view.rendered).toBe(app.runtime.memory.prompt(bot)); expect(view.tokens).toBe(tokens(view.rendered));
    const shared = await call('memory/core', { botId: bot, scope: 'workspace', about: ['全员共享'], topics: [], version: 0 });
    expect(shared.status).toBe(200); expect((await (await call('memory/core?botId=' + bot)).json() as { workspace: { content: { about: string[] } } }).workspace.content.about).toEqual(['全员共享']);
    const stale = await call('memory/core', { botId: bot, scope: 'bot', about: ['x'], topics: [], version: 0 });
    expect(stale.status).toBe(400); expect(await stale.json()).toMatchObject({ error: expect.stringContaining('核心记忆已被更新') });
    const big = await call('memory/core', { botId: bot, scope: 'bot', about: Array.from({ length: 8 }, (_, index) => `第${index}条：` + '长期偏好说明'.repeat(45)), topics: [], version: 1 });
    expect(big.status).toBe(400); expect(await big.json()).toMatchObject({ error: expect.stringContaining('超过 1500 Token') });
    expect((await call('memory/core', { botId: bot, scope: 'bot', about: [''], topics: [], version: 1 })).status).toBe(400);
    expect((await fetch(app.origin + '/api/memory/core?botId=' + bot)).status).toBe(401);
  });

  it('renders deterministically', () => {
    const content = { about: ['甲', '乙'], topics: [{ title: '标题', line: '一句话', ref: 'memory:1' }, { title: '无引用', line: '没有引用', ref: '' }] };
    expect(renderCore(content, { about: [], topics: [] }, 3)).toBe('核心记忆（版本 3）\n关于用户：\n- 甲\n- 乙\n主题索引：\n- 标题 — 一句话 (memory:1)\n- 无引用 — 没有引用');
    expect(renderCore(content, { about: [], topics: [] }, 3)).toBe(renderCore(JSON.parse(JSON.stringify(content)), { about: [], topics: [] }, 3));
  });
});

describe('working notes per conversation', () => {
  const items = (app: App, conversation: string) => app.store.all('SELECT * FROM conversation_note_items WHERE conversation_id=? AND deleted_at IS NULL ORDER BY seq', conversation);
  const write = (changes: Array<Record<string, unknown>>) => ({ action: 'memory.write', args: { scope: 'context', changes } });

  it('keeps the notes of two conversations of one assistant apart, and shows only the current one', async () => {
    const { app, chat, bot } = await fixture();
    const a = app.store.createConversation(bot, '甲'), b = app.store.createConversation(bot, '乙');
    chat.scripts.push(write([{ op: 'add', kind: 'fact', text: 'NOTE-A：只做甲' }]), '甲完成', write([{ op: 'add', kind: 'fact', text: 'NOTE-B：只做乙' }]), '乙完成', '甲再来', '乙再来');
    await turnIn(app, a, '甲会话开始', 'ca-1'); await turnIn(app, b, '乙会话开始', 'cb-1');
    expect(items(app, a)).toMatchObject([{ id: 'f1', kind: 'fact', text: 'NOTE-A：只做甲', bot_id: bot }]);
    expect(items(app, b)).toMatchObject([{ id: 'f1', kind: 'fact', text: 'NOTE-B：只做乙', bot_id: bot }]);
    await turnIn(app, a, '甲会话继续', 'ca-2'); await turnIn(app, b, '乙会话继续', 'cb-2');
    const [, , , , forA, forB] = streamed(chat);
    expect(volatileOf(forA)).toContain('NOTE-A：只做甲'); expect(volatileOf(forA)).not.toContain('NOTE-B');
    expect(volatileOf(forB)).toContain('NOTE-B：只做乙'); expect(volatileOf(forB)).not.toContain('NOTE-A');
    // The prompt carries no other conversation's work, no keyword-triggered history and no archive list.
    for (const request of streamed(chat)) for (const gone of ['otherRecentWork', 'recalledHistory', 'relatedEpisodes', '长期记忆引擎结果']) expect(volatileOf(request)).not.toContain(gone);
    expect(volatileOf(forA)).not.toContain('乙会话开始');
    expect(app.store.get('SELECT COUNT(*) n FROM assistant_working_notes')!.n).toBe(0);
  }, 90000);

  it('refuses a single item over 1000 chars without truncating, refuses legacy content with an example, and keeps writing over 3000 total tokens with a reminder', async () => {
    const { app, chat, bot } = await fixture();
    const tooLong = '字'.repeat(NOTE_ITEM_MAX_CHARS + 1);
    const chunk = '有效条目内容：'.repeat(120);
    expect(chunk.length).toBeLessThanOrEqual(NOTE_ITEM_MAX_CHARS);
    chat.scripts.push(
      { action: 'memory.write', args: { scope: 'context', title: '工作笔记', content: '旧整篇写法', expectedVersion: 0 } },
      write([{ op: 'add', kind: 'fact', text: tooLong }]),
      write(Array.from({ length: 5 }, (_, index) => ({ op: 'add', kind: 'fact', text: `块${index}-${chunk}` }))),
      '完成',
    );
    const first = await turn(app, bot, '记一下笔记', 'note-long');
    const calls = app.store.all("SELECT status,result_json FROM tool_calls WHERE task_id=? AND tool_name='memory.write' ORDER BY created_at,rowid", first);
    expect(calls[0].status).toBe('failed');
    expect(String(calls[0].result_json)).toContain('changes');
    expect(String(calls[0].result_json)).toContain('"op":"add"');
    expect(calls[1].status).toBe('failed');
    expect(String(calls[1].result_json)).toContain(`不能超过 ${NOTE_ITEM_MAX_CHARS} 字`);
    expect(calls[2].status).toBe('succeeded');
    const saved = items(app, conversationOf(app, bot));
    expect(saved).toHaveLength(5);
    const prompt = app.runtime.systemPrompt(first);
    expect(tokens(saved.map(row => String(row.text)).join('\n'))).toBeGreaterThan(NOTE_REMINDER_TOKENS);
    for (let index = 0; index < 5; index++) expect(prompt).toContain(`块${index}-`);
    expect(prompt).toContain(`超过 ${NOTE_REMINDER_TOKENS} Token`);
  }, 60000);

  describe('written by Core', () => {
    const folding = { contextBudget: 8000 };
    const bulk = (label: string) => label + ' ' + '合成资料'.repeat(4500);

    it('sends the complete existing note items to the summarizer without truncation and applies valid noteChanges while dropping invalid ones', async () => {
      const { app, chat, bot } = await fixture(folding);
      const longItem = '完整条目甲：' + '细'.repeat(900);
      await turn(app, bot, bulk('NOTE-ONE：第一轮'), 'core-note-1');
      const conversation = conversationOf(app, bot);
      app.store.run("INSERT INTO conversation_note_items(conversation_id,id,seq,bot_id,kind,text,source,task_id,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?)", conversation, 'f1', 1, bot, 'fact', longItem, null, 'seed', 1, 1);
      app.store.run("INSERT INTO conversation_note_counters(conversation_id,bot_id,next_seq) VALUES(?,?,2)", conversation, bot);
      chat.setOverride((body) => {
        if (body.stream) return undefined;
        const instruction = instructionOf(body);
        if (instruction.includes('"noteChanges"') && !instruction.includes('建立段落档案')) {
          return reply(JSON.stringify({
            noteChanges: [
              { op: 'add', kind: 'open', text: '待验证长期记忆' },
              { op: 'add', kind: 'fact', text: '超'.repeat(1001) },
            ],
            history: 'HISTORY-ONLY：旧回合摘要',
          }));
        }
        return undefined;
      });
      const second = await turn(app, bot, bulk('NOTE-TWO：第二轮'), 'core-note-2');
      const historyCall = chat.requests.find((row) => !row.stream && instructionOf(row).includes('"noteChanges"'))!;
      expect(String(wire(historyCall).at(-1)!.content)).toContain(longItem);
      expect(items(app, conversation).map((row) => ({ id: row.id, kind: row.kind, text: row.text }))).toEqual([
        { id: 'f1', kind: 'fact', text: longItem },
        { id: 'o2', kind: 'open', text: '待验证长期记忆' },
      ]);
      expect(String(app.store.get('SELECT summary FROM context_checkpoints WHERE task_id=?', second)!.summary)).toContain('HISTORY-ONLY');
    }, 120000);
  });

  it('is removed with its pre-edit history when its work is forgotten', async () => {
    const { app, chat, bot } = await fixture();
    chat.scripts.push(
      write([{ op: 'add', kind: 'fact', text: 'FORGET-NOTE-V1：初始内容' }]),
      write([{ op: 'edit', id: 'f1', text: 'FORGET-NOTE-V2：修改后内容' }]),
      '完成',
    );
    const first = await turn(app, bot, 'FORGET-MARK 记一下', 'forget-1');
    const conversation = conversationOf(app, bot);
    expect(items(app, conversation)).toHaveLength(1);
    expect(app.store.get('SELECT COUNT(*) n FROM conversation_note_item_history WHERE conversation_id=?', conversation)!.n).toBe(1);
    expect(task(app, first)).toBeTruthy();
    const plan = app.runtime.memory.privacy.preview(bot, { query: 'forget-mark' });
    expect(plan.tasks).toContain(first);
    app.runtime.memory.forget(bot, { query: 'forget-mark' }, plan.revision);
    expect(items(app, conversation)).toHaveLength(0);
    expect(task(app, first)).toBeUndefined();
    expect(app.store.get('SELECT COUNT(*) n FROM conversation_note_items')!.n).toBe(0);
    expect(app.store.get('SELECT COUNT(*) n FROM conversation_note_item_history')!.n).toBe(0);
    expect(app.store.get('SELECT COUNT(*) n FROM conversation_note_counters')!.n).toBe(0);
  }, 60000);
});

describe('migrations 34 and 135', () => {
  it('upgrades step-by-step from pre-34 assistant_working_notes through 34 to 135 itemized facts and drops conversation_working_notes', async () => {
    const { app, bot } = await fixture();
    const other = app.store.createBot('另一个助手'), spare = app.store.createBot('没有笔记的助手');
    const older = app.store.createConversation(bot, '旧'), newer = app.store.createConversation(bot, '新');
    const lone = app.store.createConversation(other, '独');
    app.store.accept(older, '旧会话的输入', 'm-old'); app.store.accept(newer, '新会话的输入', 'm-new'); app.store.accept(lone, '独立会话的输入', 'm-lone');
    // The older conversation was created later but written to earlier.
    app.store.run('UPDATE conversation_inputs SET created_at=? WHERE conversation_id=?', 1000, newer);
    app.store.run('UPDATE conversation_inputs SET created_at=? WHERE conversation_id=?', 5000, older);
    const huge = '很长的旧笔记。'.repeat(400);
    app.store.run('INSERT INTO assistant_working_notes(bot_id,content,task_id,version,updated_at) VALUES(?,?,?,?,?)', bot, '旧笔记：只讨论，不部署', 'task-x', 4, 7);
    app.store.run('INSERT INTO assistant_working_notes(bot_id,content,task_id,version,updated_at) VALUES(?,?,?,?,?)', other, huge, 'task-y', 2, 8);
    app.store.db.exec('DROP TABLE IF EXISTS conversation_working_notes; DROP TABLE conversation_note_item_history; DROP TABLE conversation_note_items; DROP TABLE conversation_note_counters; DROP TABLE task_recall; DROP TABLE core_memory_receipts; DROP TABLE assistant_core_memory; DELETE FROM schema_migrations WHERE version IN (34,135)');
    const reopened = new CoreStore(app.store.dir, app.store.key, 'synthetic-token');
    try {
      expect(reopened.get('SELECT COUNT(*) n FROM schema_migrations WHERE version=34')!.n).toBe(1);
      expect(reopened.get('SELECT COUNT(*) n FROM schema_migrations WHERE version=135')!.n).toBe(1);
      expect(reopened.get("SELECT name FROM sqlite_master WHERE type='table' AND name='conversation_working_notes'")).toBeUndefined();
      expect(reopened.get('SELECT * FROM conversation_note_items WHERE conversation_id=?', older)).toMatchObject({
        id: 'f1',
        seq: 1,
        bot_id: bot,
        kind: 'fact',
        text: `${LEGACY_NOTE_PREFIX}\n旧笔记：只讨论，不部署`,
        task_id: 'task-x',
        updated_at: 7,
      });
      expect(reopened.get('SELECT COUNT(*) n FROM conversation_note_items WHERE conversation_id=?', newer)!.n).toBe(0);
      const cut = reopened.get('SELECT text FROM conversation_note_items WHERE conversation_id=?', lone)!;
      expect(String(cut.text)).toContain(LEGACY_NOTE_PREFIX);
      expect(String(cut.text)).toContain('已截断');
      expect(reopened.get('SELECT next_seq FROM conversation_note_counters WHERE conversation_id=?', older)!.next_seq).toBe(2);
      expect(reopened.get('SELECT COUNT(*) n FROM conversation_note_items')!.n).toBe(2);
      expect(reopened.get('SELECT COUNT(*) n FROM assistant_working_notes')!.n).toBe(2);
      expect(reopened.get('SELECT COUNT(*) n FROM assistant_core_memory')!.n).toBe(0);
    } finally { reopened.close(); }
    void spare;
  });
});

describe('what leaves the prompt', () => {
  it('has no document dump, no other-conversation work, no keyword history, no archive list and no engine block', async () => {
    const { app, chat, bot } = await fixture();
    app.runtime.memory.write(bot, { title: '长文', content: 'DOCUMENT-DUMP-MARKER ' + '资料'.repeat(200) });
    const other = app.store.createConversation(bot, '别的会话');
    chat.scripts.push('别处完成', '主会话完成');
    await turnIn(app, other, 'OTHER-CONVERSATION-MARKER 在别处工作', 'gone-1');
    await turn(app, bot, '之前我们在别处做了什么', 'gone-2');
    const request = streamed(chat).at(-1)!, all = JSON.stringify(wire(request));
    for (const gone of ['DOCUMENT-DUMP-MARKER', 'OTHER-CONVERSATION-MARKER', 'otherRecentWork', 'recalledHistory', 'relatedEpisodes', '长期记忆引擎结果']) expect(all, gone).not.toContain(gone);
    expect(volatileOf(request)).toContain('"history":"先用 memory.find(query) 查找早期记忆与历史');
    expect(volatileOf(request)).toContain('"checkpoint"');
  }, 60000);
});
