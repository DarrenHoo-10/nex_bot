import { mkdtempSync, rmSync } from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { randomBytes } from 'node:crypto';
import { afterEach, describe, expect, it } from 'vitest';
import { createPersonalApp } from './index.ts';
import { hash, id } from './store.ts';
import { startFakePersonalMemory } from './testing/fake-personal-memory.ts';
import { classifyItem, sourceClassOf } from './assistant-memory.ts';
import { conversationAudience, publicItem, sensitivityOf, taskAudience } from './memory-scope.ts';

// Memory v2, first step (docs/plans/memory-v2.md): where a fact belongs follows what it is about, restricted facts stay with
// the assistants the user named, and a group chat sees nothing that came from the owner's private chats.

type App = Awaited<ReturnType<typeof createPersonalApp>>;
interface Fixture { root: string; app: App; chat: Awaited<ReturnType<typeof startFakePersonalMemory>>; bot: string; other: string }
const fixtures: Fixture[] = [];

async function fixture(): Promise<Fixture> {
  const root = mkdtempSync(path.join(os.tmpdir(), 'nex-audience-')), chat = await startFakePersonalMemory();
  const app = await createPersonalApp({ dir: root, key: randomBytes(32), token: 'synthetic-token', identity: false, memoryRuntime: false, hostDevice: false });
  app.store.saveConfig({ provider: 'openai', endpoint: chat.origin + '/v1', model: 'fixture-chat', apiKey: 'synthetic-only', contextWindow: 64000, maxOutputTokens: 4096 });
  clearInterval(app.runtime.memory.personal.timer);
  app.runtime.maintenanceIdle = 3_600_000;
  const bot = app.store.createBot('合成助手'), other = app.store.createBot('另一个助手');
  const result = { root, app, chat, bot, other }; fixtures.push(result); return result;
}
afterEach(async () => {
  for (const { app, chat, root } of fixtures.splice(0)) {
    await app.close(); await chat.close();
    if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith('nex-audience-')) throw new Error('Unsafe cleanup');
    rmSync(root, { recursive: true, force: true });
  }
});
async function wait(check: () => boolean, limit = 25000) {
  const until = Date.now() + limit;
  while (!check()) { if (Date.now() > until) throw new Error('Fixture timeout'); await new Promise((resolve) => setTimeout(resolve, 30)); }
}

/** A user message in a private chat or in a new public (group) topic, without running the task it starts. */
function said(app: App, bot: string, content: string, audience: 'private' | 'public') {
  const kick = app.runtime.kick; app.runtime.kick = () => {};
  try {
    const sent = audience === 'public' ? app.agents.send(bot, content, 'pub-' + id(), undefined, { newConversation: true, audience: 'public' }) : app.agents.send(bot, content, 'priv-' + id());
    return { message: String(sent.messageId), task: String(sent.taskId), conversation: String(sent.conversationId) };
  } finally { app.runtime.kick = kick; }
}
/** A memory resting on real, verifiable messages. Returns its id. */
function memory(app: App, bot: string, title: string, content: string, sources: string[], kind = 'fact'): string {
  const refs = sources.map((source) => ({ id: source, hash: hash(String(app.store.get('SELECT content FROM agent_messages WHERE id=?', source)!.content)) }));
  return app.runtime.memory.personal.put(bot, kind, title, content, refs);
}
/** A user topic made by `maker`, plain or restricted. */
function userTopic(app: App, maker: string, title: string, content: string, sensitivity: 'normal' | 'restricted') {
  const source = said(app, maker, content, 'private');
  const key = memory(app, maker, title, content, [source.message], 'topic');
  app.store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,maintainer,sensitivity) VALUES(?,?,?,'user',?,?)", key, maker, title, maker, sensitivity);
  app.store.run('UPDATE assistant_memories SET sensitivity=? WHERE id=?', sensitivity, key);
  app.runtime.memory.personal.access.create(key, maker);
  return key;
}

describe('classification', () => {
  it('files a rule by what it is about, keeps who said it honest to the sources, and reads old rows by their kind', () => {
    // The user's rule, confirmed in the assistant's reply: a fact about the project, said by the user.
    expect(classifyItem({ speaker: 'user', about: 'world', category: 'rule' }, ['user', 'assistant'], 'nex_stock 的 PR 无 CI 时直接合并并部署')).toEqual({ kind: 'fact', assertedBy: 'user', about: 'world', sensitivity: 'normal' });
    // A project fact an assistant worked out is still the project's, but it is the assistant's word.
    expect(classifyItem({ speaker: 'assistant', about: 'world', category: 'environment' }, ['assistant'], '生产 Core 跑在 Mac Air 上')).toMatchObject({ kind: 'fact', assertedBy: 'assistant', about: 'world' });
    // "The user said" needs a message of the user among the sources.
    expect(classifyItem({ speaker: 'user', about: 'world' }, ['assistant', 'episode'], '部署走东京')).toMatchObject({ kind: 'fact', assertedBy: 'assistant' });
    // Only the assistant's own way of working is an experience.
    expect(classifyItem({ speaker: 'assistant', about: 'assistant', category: 'lesson' }, ['assistant'], '先查日志再重启')).toMatchObject({ kind: 'experience', assertedBy: 'assistant', about: 'assistant' });
    // The old shape keeps its kind.
    expect(classifyItem({ kind: 'experience' }, ['assistant'], '端口占用时先停旧进程')).toMatchObject({ kind: 'experience', about: 'assistant', assertedBy: 'assistant' });
    expect(classifyItem({ kind: 'fact' }, ['user'], '服务器在东京')).toMatchObject({ kind: 'fact', about: 'world', assertedBy: 'user' });
    expect(classifyItem({ speaker: 'user', title: '缺少 about' }, ['user'], '缺少 about')).toBeUndefined();
    expect(sourceClassOf({ kind: 'fact', asserted_by: 'assistant' })).toBe('agent_inferred');
    expect(sourceClassOf({ kind: 'fact', asserted_by: 'user' })).toBe('user_stated');
    expect(sourceClassOf({ kind: 'fact', asserted_by: null })).toBe('user_stated');
    expect(sourceClassOf({ kind: 'experience', asserted_by: null })).toBe('agent_inferred');
    expect(sourceClassOf({ kind: 'topic' })).toBe('synthesized');
  });

  it('restricts health, money, documents, credentials and family, by category or by word, and never loosens', () => {
    for (const category of ['health', 'finance', 'credential', 'family']) expect(sensitivityOf(category, '普通内容')).toBe('restricted');
    expect(sensitivityOf('preference', '对花生过敏')).toBe('restricted');
    expect(sensitivityOf('identity', '护照下个月到期')).toBe('restricted');
    expect(sensitivityOf('rule', 'Apple 账号的密码放在密钥卡里')).toBe('restricted');
    expect(sensitivityOf('project', 'nex_bot 的 Core 部署在 Mac Air')).toBe('normal');
    expect(sensitivityOf(undefined, '喜欢简短的回答')).toBe('normal');
    expect(classifyItem({ speaker: 'user', about: 'user', category: 'family' }, ['user'], '女儿在上小学')).toMatchObject({ sensitivity: 'restricted' });
    expect(classifyItem({ speaker: 'user', about: 'user', category: 'preference' }, ['user'], '工资卡是招行那张')).toMatchObject({ sensitivity: 'restricted' });
  });
});

describe('restricted topics', () => {
  it('lets every assistant read user topics privately until explicitly revoked, while keeping group chats gated by role for restricted topics', async () => {
    const { app, bot, other } = await fixture();
    const access = app.runtime.memory.personal.access;
    const plain = userTopic(app, bot, '沟通偏好', '喜欢简短的回答', 'normal');
    const health = userTopic(app, bot, '健康状况', '对花生过敏，常备抗过敏药', 'restricted');
    expect(access.readable(bot)).toEqual(expect.arrayContaining([plain, health]));
    expect(access.readable(other)).toEqual(expect.arrayContaining([plain, health]));
    const retrieval = app.runtime.memory.retrieval;
    expect((await retrieval.retrieve(other, '花生过敏')).candidates.map((item) => item.ref)).toContain(`memory:${health}`);
    expect((await retrieval.retrieve(other, `memory:${health}`)).candidates).toHaveLength(1);
    expect((await retrieval.retrieve(bot, `memory:${health}`)).candidates).toHaveLength(1);

    // Explicit revoke hides BOTH restricted and normal user topics; restoring brings them back.
    access.set(health, other, 'none', bot);
    access.set(plain, other, 'none', bot);
    expect(access.readable(other)).not.toContain(health);
    expect(access.readable(other)).not.toContain(plain);
    expect((await retrieval.retrieve(other, '花生过敏')).candidates.map((item) => item.ref)).not.toContain(`memory:${health}`);
    expect((await retrieval.retrieve(other, `memory:${health}`)).candidates).toHaveLength(0);
    expect((await retrieval.retrieve(other, '简短的回答')).candidates.map((item) => item.ref)).not.toContain(`memory:${plain}`);
    expect((await retrieval.retrieve(other, `memory:${plain}`)).candidates).toHaveLength(0);

    access.set(health, other, 'reader', bot);
    access.unset(plain, other);
    expect(access.readable(other)).toEqual(expect.arrayContaining([plain, health]));
    expect((await retrieval.retrieve(other, `memory:${health}`)).candidates).toHaveLength(1);
    expect((await retrieval.retrieve(other, `memory:${plain}`)).candidates).toHaveLength(1);

    // Group chat (public): restricted user topics and their evidence stay hidden from assistants without a role.
    const pubSrc = said(app, bot, '群里提过花生过敏注意事项', 'public');
    const pubFact = memory(app, bot, '群过敏事实', '群里提过花生过敏注意事项', [pubSrc.message], 'fact');
    const pubHealth = memory(app, bot, '群健康状况', '群里提过花生过敏注意事项', [pubSrc.message], 'topic');
    app.store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,maintainer,sensitivity) VALUES(?,?,?,'user',?,'restricted')", pubHealth, bot, '群健康状况', bot);
    app.store.run("UPDATE assistant_memories SET sensitivity='restricted' WHERE id=?", pubHealth);
    app.store.run('INSERT INTO assistant_topic_evidence(topic_id,memory_id,added_at) VALUES(?,?,?)', pubHealth, pubFact, Date.now());
    access.create(pubHealth, bot);

    expect((await retrieval.retrieve(bot, '花生过敏注意事项', { audience: 'public' })).candidates.map((item) => item.ref)).toContain(`memory:${pubHealth}`);
    expect((await retrieval.retrieve(bot, `memory:${pubHealth}`, { audience: 'public' })).candidates).toHaveLength(1);
    expect((await retrieval.retrieve(other, '花生过敏注意事项', { audience: 'public' })).candidates.map((item) => item.ref)).not.toContain(`memory:${pubHealth}`);
    expect((await retrieval.retrieve(other, `memory:${pubHealth}`, { audience: 'public' })).candidates).toEqual([]);
    expect((await retrieval.retrieve(other, `memory:${pubFact}`, { audience: 'public' })).candidates).toEqual([]);
    // Granting a role makes the restricted public topic visible in group chat, matching pre-change rules.
    access.set(pubHealth, other, 'reader', bot);
    expect((await retrieval.retrieve(other, '花生过敏注意事项', { audience: 'public' })).candidates.map((item) => item.ref)).toContain(`memory:${pubHealth}`);
    expect((await retrieval.retrieve(other, `memory:${pubHealth}`, { audience: 'public' })).candidates).toHaveLength(1);
  }, 60000);
});

describe('group chats', () => {
  it('takes the audience of a task from its conversation, from the topic it was started in, and from the task that asked it', async () => {
    const { app, bot, other } = await fixture();
    const group = said(app, bot, '群里的消息', 'public'), chat = said(app, bot, '私聊的消息', 'private');
    expect(conversationAudience(app.store, group.conversation)).toBe('public');
    expect(conversationAudience(app.store, chat.conversation)).toBe('private');
    expect(taskAudience(app.store, group.task)).toBe('public');
    expect(taskAudience(app.store, chat.task)).toBe('private');
    expect(taskAudience(app.store, undefined)).toBe('private');
    // Another assistant asked from the group chat answers for the group.
    const asked = said(app, other, '被委派的问题', 'private');
    app.store.db.exec('PRAGMA foreign_keys=OFF');
    app.store.run("INSERT INTO a2a_messages(id,call_id,parent_task_id,sender_bot_id,receiver_bot_id,child_conversation_id,child_task_id,root_task_id,depth,status,payload,created_at) VALUES(?,?,?,?,?,?,?,?,1,'running','x',?)", id(), id(), group.task, bot, other, asked.conversation, asked.task, group.task, Date.now());
    app.store.db.exec('PRAGMA foreign_keys=ON');
    expect(taskAudience(app.store, asked.task)).toBe('public');
  }, 60000);

  it('shows a group chat only what was said in public: ranked recall, exact references, history search and the core memory', async () => {
    const { app, bot } = await fixture();
    const chat = said(app, bot, '我的服务器在东京，部署都走东京那台', 'private');
    const group = said(app, bot, '群里约好周五晚上维护东京服务器', 'public');
    const privateFact = memory(app, bot, '东京服务器部署', '东京服务器：部署都走东京那台', [chat.message]);
    const publicFact = memory(app, bot, '东京服务器维护', '东京服务器：周五晚上维护', [group.message]);
    const mixed = memory(app, bot, '东京服务器', '东京服务器：部署走东京那台，周五晚上维护', [chat.message, group.message], 'topic');
    expect(publicItem(app.store, 'memory', app.store.get('SELECT refs_json FROM assistant_memories WHERE id=?', publicFact)!)).toBe(true);
    expect(publicItem(app.store, 'memory', app.store.get('SELECT refs_json FROM assistant_memories WHERE id=?', mixed)!)).toBe(false);
    const retrieval = app.runtime.memory.retrieval;
    const refs = async (query: string, options: Parameters<typeof retrieval.retrieve>[2]) => (await retrieval.retrieve(bot, query, options)).candidates.map((item) => item.ref);
    expect(await refs('东京服务器', { audience: 'private' })).toEqual(expect.arrayContaining([`memory:${privateFact}`, `memory:${publicFact}`, `memory:${mixed}`]));
    for (const options of [{ audience: 'public' as const }, { taskId: group.task }]) {
      const shown = await refs('东京服务器', options);
      expect(shown).toContain(`memory:${publicFact}`);
      expect(shown).not.toContain(`memory:${privateFact}`);
      expect(shown).not.toContain(`memory:${mixed}`);
    }
    // Exact references follow the same rule.
    expect(await refs(`memory:${privateFact}`, { taskId: group.task })).toEqual([]);
    expect(await refs(`message:${chat.message}`, { taskId: group.task })).toEqual([]);
    expect(await refs(`message:${group.message}`, { taskId: group.task })).toEqual([`message:${group.message}`]);
    expect(await refs(`memory:${privateFact}`, { taskId: chat.task })).toEqual([`memory:${privateFact}`]);
    // The history search of a group chat only finds what was said in public conversations.
    const found = (audience: 'private' | 'public') => (app.agents.search(bot, '东京', undefined, audience) as Array<{ id?: unknown }>).map((row) => String(row.id));
    expect(found('private')).toEqual(expect.arrayContaining([chat.message, group.message]));
    expect(found('public')).toContain(group.message);
    expect(found('public')).not.toContain(chat.message);
    expect(app.agents.search(bot, `message:${chat.message}`, undefined, 'public')).toEqual([]);
    // The core memory of a group chat: no lines about the user, only index lines of topics that rest on public words.
    const core = app.runtime.memory.core;
    core.replace('bot', bot, { about: ['称呼：小明'], topics: [{ title: '私聊来的主题', line: '只在私聊里说过', ref: `memory:${privateFact}` }, { title: '群里来的主题', line: '群里说过', ref: `memory:${publicFact}` }, { title: '手写的一行', line: '没有引用', ref: '' }] }, core.read('bot', bot).version);
    const privatePrompt = app.runtime.memory.prompt(bot), publicPrompt = app.runtime.memory.prompt(bot, 'public');
    for (const text of ['称呼：小明', '私聊来的主题', '群里来的主题']) expect(privatePrompt).toContain(text);
    expect(publicPrompt).toContain('群里来的主题');
    for (const text of ['称呼：小明', '私聊来的主题', '手写的一行']) expect(publicPrompt).not.toContain(text);
  }, 60000);

  it('keeps the owner\'s topic names, documents and topic tools out of a group chat task', async () => {
    const { app, chat, bot, other } = await fixture();
    // Another assistant looks after a user topic: in a private chat its name is in the peer directory.
    userTopic(app, other, '私密装修计划', '装修预算三十万', 'normal');
    const document = app.runtime.memory.write(bot, { title: '私人笔记', content: '只给自己看的笔记' });
    const group = said(app, bot, '群里问一句', 'public');
    chat.scripts.push({ action: 'memory.topic', args: { op: 'tree' } }, { action: 'memory.read', args: { documentId: document.documentId } }, { action: 'agent.directory', args: {} }, '好的');
    app.runtime.kick(group.task);
    await wait(() => app.store.get('SELECT status FROM tasks WHERE id=?', group.task)?.status === 'succeeded');
    const bodies = JSON.stringify(chat.requests);
    expect(bodies).toContain('群聊中不能查看或调整记忆主题');
    expect(bodies).toContain('群聊中不能读取私人记忆');
    expect(bodies).not.toContain('私密装修计划');
    expect(bodies).not.toContain('只给自己看的笔记');
  }, 60000);
});
