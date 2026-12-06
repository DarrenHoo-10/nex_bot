import { mkdtempSync, rmSync } from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { randomBytes } from 'node:crypto';
import { afterEach, describe, expect, it } from 'vitest';
import { createPersonalApp } from './index.ts';
import { hash, id } from './store.ts';
import { startFakePersonalMemory } from './testing/fake-personal-memory.ts';
import { CLEANUP_CLASSES, CLEANUP_DEDUPE } from './memory-cleanup.ts';

// Memory v2, step 2 (docs/plans/memory-v2.md section 9): the one-time cleanup of what existed before. Old facts and experiences
// are read again under the new classes, then topics that are one subject are merged. A new installation has nothing to clean,
// so these tests set up what migration 82 records on an existing one.

type App = Awaited<ReturnType<typeof createPersonalApp>>;
interface Fixture { root: string; app: App; chat: Awaited<ReturnType<typeof startFakePersonalMemory>>; bot: string }
const fixtures: Fixture[] = [];

async function fixture(): Promise<Fixture> {
  const root = mkdtempSync(path.join(os.tmpdir(), 'nex-cleanup-')), chat = await startFakePersonalMemory();
  const app = await createPersonalApp({ dir: root, key: randomBytes(32), token: 'synthetic-token', identity: false, memoryRuntime: false, hostDevice: false });
  app.store.saveConfig({ provider: 'openai', endpoint: chat.origin + '/v1', model: 'fixture-chat', apiKey: 'synthetic-only', contextWindow: 64000, maxOutputTokens: 4096 });
  const bot = app.store.createBot('合成个人助手'); clearInterval(app.runtime.memory.personal.timer);
  const settings = app.runtime.memory.personal.settings(bot);
  app.runtime.memory.personal.save(bot, { version: settings.version, enabled: true, model: 'fixture-memory', dailyBudget: 100000 });
  const result = { root, app, chat, bot }; fixtures.push(result);
  // The one-time move to topics of an assistant with nothing yet: done at once.
  await pump(app);
  return result;
}
afterEach(async () => {
  for (const { app, chat, root } of fixtures.splice(0)) {
    await app.close(); await chat.close();
    if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith('nex-cleanup-')) throw new Error('Unsafe cleanup');
    rmSync(root, { recursive: true, force: true });
  }
});

const personal = (app: App) => app.runtime.memory.personal;
async function pump(app: App, times = 1) {
  for (let i = 0; i < times; i++) { app.store.run('UPDATE assistant_memory_settings SET next_attempt=0'); await personal(app).flush(); }
}
const calls = (chat: Fixture['chat'], marker: string) => chat.requests.filter((request) => !request.stream && String((request.messages as Array<{ role: string; content: string }>)[0]?.content ?? '').includes(marker)).length;
const RECLASSIFY = '重新判断已有记忆的归类', DEDUPE = '判断两个主题是否是同一件事';

/** A memory as an earlier version of Core wrote it (no classes), resting on a real message of the given role. */
function old(app: App, bot: string, kind: string, title: string, content: string, role = 'user') {
  const source = 'old-' + id();
  app.agents.publish(bot, role, 'message', content, source);
  const message = app.store.get('SELECT id,seq FROM agent_messages WHERE source_key=?', source)!;
  // The extraction must not read the seed messages again.
  app.store.run('UPDATE assistant_memory_settings SET cursor_seq=? WHERE bot_id=?', Number(message.seq), bot);
  const key = personal(app).put(bot, kind, title, content, [{ id: String(message.id), hash: hash(content) }]);
  return { key, message: String(message.id) };
}
/** A topic of the assistant resting on one old fact; `owner` user makes it a user topic the assistant looks after. */
function topic(app: App, bot: string, title: string, body: string, owner: 'bot' | 'user' = 'user', sensitivity: 'normal' | 'restricted' = 'normal') {
  const fact = old(app, bot, 'fact', `${title}的事实`, body);
  const key = personal(app).put(bot, 'topic', title, body, [{ id: fact.message, hash: hash(body) }], undefined, false, owner === 'user');
  app.store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,maintainer,sensitivity) VALUES(?,?,?,?,?,?)", key, bot, title, owner, owner === 'user' ? bot : null, sensitivity);
  app.store.run('UPDATE assistant_memories SET sensitivity=? WHERE id=?', sensitivity, key);
  app.store.run('INSERT INTO assistant_topic_evidence(topic_id,memory_id,added_at) VALUES(?,?,?)', key, fact.key, Date.now());
  if (owner === 'user') personal(app).access.create(key, bot);
  return { key, fact: fact.key };
}
/** What migration 82 records for an existing installation. */
function cleanupLeft(app: App, bot: string, name: string) {
  const kinds = name === CLEANUP_CLASSES ? "'fact','experience'" : "'topic'";
  const snapshot = Number(app.store.get(`SELECT COALESCE(MAX(rowid),0) n FROM assistant_memories WHERE bot_id=? AND kind IN (${kinds})`, bot)!.n);
  app.store.run("INSERT INTO assistant_memory_migrations(bot_id,name,state,snapshot_rowid,started_at) VALUES(?,?,'running',?,?)", bot, name, snapshot, Date.now());
}
const stateOf = (app: App, bot: string, name: string) => app.store.get('SELECT state FROM assistant_memory_migrations WHERE bot_id=? AND name=?', bot, name)?.state;
const row = (app: App, key: string) => app.store.get('SELECT * FROM assistant_memories WHERE id=?', key)!;

describe('the cleanup of what existed before memory v2', () => {
  it('starts with nothing to clean on a new installation', async () => {
    const { app, chat, bot } = await fixture();
    expect(personal(app).cleanup.pending(bot)).toBe(false);
    await pump(app, 2);
    expect(calls(chat, RECLASSIFY) + calls(chat, DEDUPE)).toBe(0);
  }, 60000);

  it('reads older facts and experiences again once: a user\'s rule becomes a fact, a lesson stays an experience, health is restricted, and a topic of facts becomes a user topic', async () => {
    const { app, chat, bot } = await fixture();
    const rule = old(app, bot, 'experience', '部署规则', 'nex_stock 的 PR 无 CI 时直接合并并部署（用户设定）');
    const lesson = old(app, bot, 'experience', '排查教训', '排查教训：先看日志再重启', 'assistant');
    const health = old(app, bot, 'fact', '饮食', '对花生过敏');
    // A topic of the assistant that rests on the rule only (an experience before).
    const page = personal(app).put(bot, 'topic', 'nex_stock 合并规则', 'PR 无 CI 时直接合并', [{ id: rule.message, hash: hash('nex_stock 的 PR 无 CI 时直接合并并部署（用户设定）') }]);
    app.store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner) VALUES(?,?,?,'bot')", page, bot, 'nex_stock 合并规则');
    app.store.run('INSERT INTO assistant_topic_evidence(topic_id,memory_id,added_at) VALUES(?,?,?)', page, rule.key, Date.now());
    cleanupLeft(app, bot, CLEANUP_CLASSES);
    expect(personal(app).cleanup.pending(bot)).toBe(true);
    await pump(app);
    expect(row(app, rule.key)).toMatchObject({ kind: 'fact', asserted_by: 'user', about: 'world', sensitivity: 'normal' });
    expect(row(app, lesson.key)).toMatchObject({ kind: 'experience', asserted_by: 'assistant', about: 'assistant' });
    expect(row(app, health.key)).toMatchObject({ kind: 'fact', asserted_by: 'user', sensitivity: 'restricted' });
    // The topic now rests on a fact: the merge of the same pass made it a user topic.
    expect(app.store.get('SELECT owner FROM assistant_topics WHERE topic_id=?', page)?.owner).toBe('user');
    await pump(app);
    expect(stateOf(app, bot, CLEANUP_CLASSES)).toBe('done');
    expect(calls(chat, RECLASSIFY)).toBe(1);
    await pump(app);
    expect(calls(chat, RECLASSIFY)).toBe(1);
  }, 60000);

  it('merges topics that are one subject, keeps different ones apart, never mixes a restricted topic with a plain one, asks about each pair once, and can be undone', async () => {
    const { app, chat, bot } = await fixture();
    const a = topic(app, bot, 'nex_stock PR 合并规则', 'PR 无 CI 时直接合并');
    const b = topic(app, bot, 'nex_stock PR合并规则', '合并后自动部署');
    const c = topic(app, bot, 'NexBot 更新器', '更新时卡在退出旧版');
    const d = topic(app, bot, 'NexBot更新器', '这是另一回事：Windows 安装包签名');
    const e = topic(app, bot, 'nex_stock PR 合并规则', '涉及账户的合并权限', 'user', 'restricted');
    cleanupLeft(app, bot, CLEANUP_DEDUPE);
    await pump(app);
    expect(calls(chat, DEDUPE)).toBe(2);
    expect(row(app, a.key).status).toBe('active'); expect(row(app, b.key).status).toBe('retired');
    expect(String(row(app, a.key).content)).toContain('合并后自动部署');
    expect(app.store.all('SELECT memory_id FROM assistant_topic_evidence WHERE topic_id=?', a.key).map((one) => String(one.memory_id)).sort()).toEqual([a.fact, b.fact].sort());
    expect(row(app, c.key).status).toBe('active'); expect(row(app, d.key).status).toBe('active');
    expect(row(app, e.key).status).toBe('active');
    expect(app.store.get('SELECT verdict FROM topic_pairs_judged WHERE a=? AND b=?', c.key, d.key)?.verdict).toBe('different');
    await pump(app, 2);
    expect(calls(chat, DEDUPE)).toBe(2);
    expect(stateOf(app, bot, CLEANUP_DEDUPE)).toBe('done');
    // The merge is a recorded move like any other, and reverting it puts both topics back.
    const move = app.store.get("SELECT * FROM assistant_topic_moves WHERE action='merge' AND topic_id=?", a.key)!;
    expect(JSON.parse(String(move.after_json))).toMatchObject({ dedupe: true });
    personal(app).tree.run(bot, { op: 'revert', moveId: String(move.id) });
    expect(row(app, b.key).status).toBe('active');
    expect(app.store.all('SELECT memory_id FROM assistant_topic_evidence WHERE topic_id=?', b.key).map((one) => String(one.memory_id))).toEqual([b.fact]);
  }, 60000);
});
