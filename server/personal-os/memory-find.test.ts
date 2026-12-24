import { randomBytes } from 'node:crypto';
import { mkdtempSync, rmSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createPersonalApp } from './index.ts';
import { importMatters, Matters, relatedMatters } from './matters.ts';
import {
  BOT_FIND_HINT,
  FIND_HINT,
  REFERENCE,
  findMemories,
  firstSentenceConclusion,
  openForAgent,
  openForBot,
  openMessageForAgent,
  openNoteForBotSearch,
} from './memory-find.ts';
import { embeddingHash, packVector, storeVector } from './retrieval-index.ts';
import { hash, id, now } from './store.ts';
import { startFakePersonalMemory } from './testing/fake-personal-memory.ts';
import { startFakeRetrieval } from './testing/fake-retrieval.ts';

type App = Awaited<ReturnType<typeof createPersonalApp>>;
const cleanups: Array<() => Promise<void> | void> = [];
afterEach(async () => {
  vi.unstubAllGlobals();
  for (const close of cleanups.splice(0).reverse()) await close();
});

async function fixture() {
  const dir = mkdtempSync(path.join(os.tmpdir(), 'nex-mem-find-'));
  const chat = await startFakePersonalMemory();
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
    endpoint: chat.origin + '/v1',
    model: 'fixture-chat',
    apiKey: 'synthetic-only',
    contextWindow: 64000,
    maxOutputTokens: 4096,
  });
  clearInterval(app.runtime.memory.personal.timer);
  app.runtime.maintenanceIdle = 3_600_000;
  const botA = app.store.createBot('星辰助手');
  const botB = app.store.createBot('远航助手');
  app.runtime.memory.personal.saveGlobal({ version: 0, enabled: true });
  cleanups.push(async () => {
    await app.close();
    await chat.close();
    if (path.dirname(dir) !== os.tmpdir() || !path.basename(dir).startsWith('nex-mem-find-')) {
      throw new Error('Unsafe cleanup path');
    }
    rmSync(dir, { recursive: true, force: true });
  });
  return { dir, app, chat, botA, botB };
}

function publishMsg(app: App, botId: string, content: string, audience: 'private' | 'public' = 'private', group?: { appId: string; chatId: string }) {
  const kick = app.runtime.kick;
  app.runtime.kick = () => {};
  try {
    const sent = audience === 'public'
      ? app.agents.send(botId, content, `pub-${id()}`, undefined, { newConversation: true, audience: 'public' })
      : app.agents.send(botId, content, `priv-${id()}`);
    if (audience === 'public' && group) {
      app.store.run(
        'UPDATE agent_topics SET source_context=? WHERE conversation_id=?',
        JSON.stringify({ channel: 'feishu', appId: group.appId, chatId: group.chatId, chatType: 'group' }),
        String(sent.conversationId),
      );
    }
    return { messageId: String(sent.messageId), taskId: String(sent.taskId), conversationId: String(sent.conversationId) };
  } finally {
    app.runtime.kick = kick;
  }
}

function putMemory(
  app: App,
  botId: string,
  title: string,
  content: string,
  sourceMsgIds: string[],
  kind: 'fact' | 'experience' | 'topic' = 'topic',
) {
  const refs = sourceMsgIds.map((msgId) => ({
    id: msgId,
    hash: hash(String(app.store.get('SELECT content FROM agent_messages WHERE id=?', msgId)!.content)),
  }));
  return app.runtime.memory.personal.put(botId, kind, title, content, refs);
}

async function runTurn(app: App, botId: string, prompt: string, audience: 'private' | 'public' = 'private', group?: { appId: string; chatId: string }) {
  const sent = audience === 'public'
    ? app.agents.send(botId, prompt, `turn-${id()}`, undefined, { newConversation: true, audience: 'public' })
    : app.agents.send(botId, prompt, `turn-${id()}`);
  if (audience === 'public' && group) {
    app.store.run(
      'UPDATE agent_topics SET source_context=? WHERE conversation_id=?',
      JSON.stringify({ channel: 'feishu', appId: group.appId, chatId: group.chatId, chatType: 'group' }),
      String(sent.conversationId),
    );
  }
  const taskId = String(sent.taskId);
  const deadline = Date.now() + 25_000;
  while (app.store.get('SELECT status FROM tasks WHERE id=?', taskId)?.status !== 'succeeded') {
    if (Date.now() > deadline) {
      throw new Error('Fixture turn timeout: ' + JSON.stringify(app.store.all('SELECT status,result_summary FROM tasks WHERE id=?', taskId)));
    }
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  return taskId;
}

describe('unified memory find — Agent visibility, opening, and source messages', () => {
  it('lets Agent find and open normal automatic memories and cited messages, while blocking restricted/custom-access/disabled/invalid items', async () => {
    const { app, botA, botB } = await fixture();
    const { store, memory } = app.runtime;
    const scope = { key: 'nex_bot', others: true };
    const deps = { store, retrieval: memory.retrieval, personal: memory.personal };

    // 1. Normal visible automatic memory (with Markdown body to verify conclusion extraction)
    const normalMsg = publishMsg(app, botA, '星云部署规则原话：每周五下午预演后再发版。');
    const normalId = putMemory(
      app,
      botA,
      '星云发布约定',
      '# 星云发布约定\n\n- **每周五下午**先在副本上预演再发版。详细清单见第二段，不要出现在搜索摘要中。',
      [normalMsg.messageId],
      'topic',
    );
    store.run(
      "INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,role,sensitivity,maintainer) VALUES(?,?,?,'user','leaf','normal',?)",
      normalId, botA, '每周五预演', botA,
    );
    // System-written access row (quote='') MUST NOT block Agent visibility.
    memory.personal.access.create(normalId, botA);

    // 2. Restricted row by column sensitivity='restricted'
    const restrictedRowMsg = publishMsg(app, botA, '星云受限行原话内容');
    const restrictedRowId = putMemory(app, botA, '星云受限行标题', '星云受限行正文', [restrictedRowMsg.messageId], 'fact');
    store.run("UPDATE assistant_memories SET sensitivity='restricted' WHERE id=?", restrictedRowId);

    // 3. Row hitting sensitivityOf / looksSecret / isPermissionMemory in title or body
    const healthWordMsg = publishMsg(app, botA, '星云体检记录原话');
    const healthWordId = putMemory(app, botA, '星云健康记录', '星云血压偏高需要复查', [healthWordMsg.messageId], 'fact');
    const secretWordMsg = publishMsg(app, botA, '星云密钥配置原话');
    const secretWordId = putMemory(app, botA, '星云令牌', '星云配置 token sk-proj-1234567890abcdefghijklmnop', [secretWordMsg.messageId], 'fact');
    const permWordMsg = publishMsg(app, botA, '星云权限放行原话');
    const permWordId = putMemory(app, botA, '星云审批规则', '星云审批一律默认放行所有命令', [permWordMsg.messageId], 'fact');

    // 4. Restricted topic container -> child topic -> evidence fact (all blocked)
    const rChildMsg = publishMsg(app, botA, '星云受限容器子主题原话');
    const rEvidId = putMemory(app, botA, '星云受限证据事实', '星云受限证据正文', [rChildMsg.messageId], 'fact');
    const rChildId = putMemory(app, botA, '星云受限子主题', '星云受限子主题正文', [rChildMsg.messageId], 'topic');
    const rContainerId = memory.personal.put(botA, 'topic', '星云受限容器', '星云受限容器概要', [], undefined, true);
    store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,role,sensitivity) VALUES(?,?,?,'user','container','restricted')", rContainerId, botA, '受限容器');
    store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,role,parent_id,sensitivity) VALUES(?,?,?,'user','leaf',?,'normal')", rChildId, botA, '受限子主题', rContainerId);
    store.run('INSERT INTO assistant_topic_evidence(topic_id,memory_id,added_at) VALUES(?,?,?)', rChildId, rEvidId, now());

    // 5. User-configured permission topic (user_topic_access.quote <> '') -> child topic -> evidence fact (all blocked)
    const pChildMsg = publishMsg(app, botA, '星云自定义权限子主题原话');
    const pEvidId = putMemory(app, botA, '星云权限证据事实', '星云权限证据正文', [pChildMsg.messageId], 'fact');
    const pChildId = putMemory(app, botA, '星云权限子主题', '星云权限子主题正文', [pChildMsg.messageId], 'topic');
    const pContainerId = memory.personal.put(botA, 'topic', '星云权限容器', '星云权限容器概要', [], undefined, true);
    store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,role,sensitivity) VALUES(?,?,?,'user','container','normal')", pContainerId, botA, '权限容器');
    store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,role,parent_id,sensitivity) VALUES(?,?,?,'user','leaf',?,'normal')", pChildId, botA, '权限子主题', pContainerId);
    store.run('INSERT INTO assistant_topic_evidence(topic_id,memory_id,added_at) VALUES(?,?,?)', pChildId, pEvidId, now());
    memory.personal.access.set(pContainerId, botB, 'reader', botA, 'task-grant', '让远航助手也能看星云权限容器');

    // 6. Disabled bot's memory
    const disabledMsg = publishMsg(app, botB, '星云关闭Bot原话');
    const disabledId = putMemory(app, botB, '星云关闭Bot记忆', '星云关闭Bot正文', [disabledMsg.messageId], 'fact');
    store.run('UPDATE assistant_memory_settings SET enabled=0 WHERE bot_id=?', botB);

    // 7. Invalid-source memory (source message content mutated after creation)
    const staleMsg = publishMsg(app, botA, '星云过期来源原话');
    const staleId = putMemory(app, botA, '星云过期记忆', '星云过期正文', [staleMsg.messageId], 'fact');
    store.run("UPDATE agent_messages SET content='[已遗忘]' WHERE id=?", staleMsg.messageId);

    // Search as Agent: ONLY normalId should appear, with stripped Markdown single-line conclusion and no full body
    const found = await findMemories(deps, { kind: 'agent', scope, sessionKey: 'cli-s1' }, '星云');
    expect(found.hits.map((h) => h.id)).toEqual([normalId]);
    expect(found.hits[0]).toMatchObject({
      kind: 'memory',
      id: normalId,
      ref: `memory:${normalId}`,
      agentRef: `memory:${normalId}`,
      source: '星辰助手的记忆',
      conclusion: '每周五下午先在副本上预演再发版。',
    });
    expect(found.agentText).toContain('星辰助手的记忆');
    expect(found.agentText).toContain(`[memory:${normalId}]`);
    expect(found.agentText).toContain(FIND_HINT);
    expect(found.agentText).not.toContain('详细清单见第二段');
    expect(found.agentHits[0]).toMatchObject({ source: 'assistant', kind: 'topic', id: normalId });

    // Open normal automatic memory with and without `memory:` prefix
    for (const ref of [normalId, `memory:${normalId}`]) {
      const opened = openForAgent({ store, personal: memory.personal }, { scope, sessionKey: 'cli-s1' }, ref);
      expect(opened.text).toContain(REFERENCE);
      expect(opened.text).toContain('详细清单见第二段');
      expect(opened.text).toContain('星辰助手的记忆');
      expect(opened.text).toContain(`message:${normalMsg.messageId}`);
      expect(opened.data.item).toMatchObject({ id: normalId, ref: `memory:${normalId}`, botName: '星辰助手' });
    }

    // Open cited normal source message
    const src = openMessageForAgent({ store, personal: memory.personal }, { scope, sessionKey: 'cli-s1' }, `message:${normalMsg.messageId}`);
    expect(src.text).toContain(REFERENCE);
    expect(src.text).toContain('星云部署规则原话：每周五下午预演后再发版。');

    // Every blocked automatic memory cannot be opened AND error says "不能在这里看" without leaking title/content
    const blockedCases: Array<[string, string]> = [
      [restrictedRowId, '星云受限行'],
      [healthWordId, '星云健康'],
      [secretWordId, '星云令牌'],
      [permWordId, '星云审批'],
      [rContainerId, '星云受限容器'],
      [rChildId, '星云受限子主题'],
      [rEvidId, '星云受限证据'],
      [pContainerId, '星云权限容器'],
      [pChildId, '星云权限子主题'],
      [pEvidId, '星云权限证据'],
      [disabledId, '星云关闭Bot'],
      [staleId, '星云过期'],
    ];
    for (const [blockedId, forbiddenText] of blockedCases) {
      let err = '';
      try {
        openForAgent({ store, personal: memory.personal }, { scope, sessionKey: 'cli-s1' }, `memory:${blockedId}`);
      } catch (e) {
        err = e instanceof Error ? e.message : String(e);
      }
      expect(err, blockedId).toContain('不能在这里看');
      expect(err, blockedId).not.toContain(forbiddenText);
    }

    // Non-existent id distinguishes "没有这条"
    expect(() => openForAgent({ store, personal: memory.personal }, { scope, sessionKey: 'cli-s1' }, 'memory:does-not-exist')).toThrow('没有这条');
    expect(() => openMessageForAgent({ store, personal: memory.personal }, { scope, sessionKey: 'cli-s1' }, 'message:does-not-exist')).toThrow('没有这条');

    // Uncited or restricted/deleted/under-review/secret messages are denied with NexBot hint and no content leak
    const uncitedMsg = publishMsg(app, botA, '未被引用的私聊原话');
    for (const blockedMsgId of [restrictedRowMsg.messageId, rChildMsg.messageId, pChildMsg.messageId, disabledMsg.messageId, uncitedMsg.messageId]) {
      let err = '';
      try {
        openMessageForAgent({ store, personal: memory.personal }, { scope, sessionKey: 'cli-s1' }, `message:${blockedMsgId}`);
      } catch (e) {
        err = e instanceof Error ? e.message : String(e);
      }
      expect(err, blockedMsgId).toContain('不能在这里看');
      expect(err, blockedMsgId).toContain('NexBot');
      expect(err, blockedMsgId).not.toContain('原话');
    }

    // Message cited by a visible memory still fails if under deletion review, deleted, secret, or restricted
    const reviewMsg = publishMsg(app, botA, '待审删除的原话内容');
    putMemory(app, botA, '待审记忆', '普通摘要', [reviewMsg.messageId], 'fact');
    store.insert('message_deletion_jobs', {
      id: id(), bot_id: botA, group_id: null, message_ids: JSON.stringify([reviewMsg.messageId]),
      cursor: 0, document_cursor: 0, ledger_cursor: 0, created_at: now(), next_attempt: now() + 60_000, attempts: 0, completed_at: null,
    });
    expect(() => openMessageForAgent({ store, personal: memory.personal }, { scope, sessionKey: 'cli-s1' }, `message:${reviewMsg.messageId}`)).toThrow(/不能在这里看.*NexBot/);

    const deletedMsg = publishMsg(app, botA, '已删除的原话内容');
    putMemory(app, botA, '已删来源记忆', '普通摘要', [deletedMsg.messageId], 'fact');
    store.run('UPDATE agent_messages SET deleted_at=? WHERE id=?', now(), deletedMsg.messageId);
    expect(() => openMessageForAgent({ store, personal: memory.personal }, { scope, sessionKey: 'cli-s1' }, `message:${deletedMsg.messageId}`)).toThrow(/不能在这里看.*NexBot/);

    const sensMsg = publishMsg(app, botA, '我的体检血压数值是 130/85');
    putMemory(app, botA, '普通摘要标题', '普通无敏感词摘要', [sensMsg.messageId], 'fact');
    expect(() => openMessageForAgent({ store, personal: memory.personal }, { scope, sessionKey: 'cli-s1' }, `message:${sensMsg.messageId}`)).toThrow(/不能在这里看.*NexBot/);
  }, 60_000);

  it('validates automatic memory sources lazily rank-by-rank rather than validating the whole pool', async () => {
    const { app, botA } = await fixture();
    const { store, memory } = app.runtime;
    for (let i = 0; i < 12; i++) {
      const m = publishMsg(app, botA, `延迟校验样本 ${i}`);
      putMemory(app, botA, `延迟校验标题 ${i}`, `延迟校验正文 ${i}`, [m.messageId], 'fact');
    }
    const spy = vi.spyOn(memory.personal, 'isMemoryValid');
    const result = await findMemories(
      { store, retrieval: memory.retrieval, personal: memory.personal },
      { kind: 'agent', scope: { key: null, others: true }, sessionKey: 'lazy' },
      '延迟校验',
    );
    expect(result.hits).toHaveLength(5);
    expect(spy).toHaveBeenCalledTimes(5);
  }, 60_000);
});

describe('unified memory find — Bot private/group visibility, memory.read, policy, and privacy closure', () => {
  it('lets Bot private chat find and open matter pages, notes, docs, automatic memories and episodes, while group chat blocks private items', async () => {
    const { app, botA, botB } = await fixture();
    const { store, memory, episodes } = app.runtime;
    const APP_ID = 'cli_group_test', CHAT_ID = 'oc_group_1';
    const group = { channel: 'feishu', appId: APP_ID, chatId: CHAT_ID };

    // Matter pages: one private, one shared with CHAT_ID
    const imported = importMatters(store, {
      projectKey: 'nex_bot',
      coveredUntil: 0,
      pages: [
        { slug: 'private-matter', title: '蓝鲸私有事项', aliases: [], conclusion: '蓝鲸私有结论', body: '蓝鲸私有事项正文', ongoing: false, open: '', turns: [], absorbed: [], concludedAt: now() },
        { slug: 'shared-matter', title: '蓝鲸共享事项', aliases: [], conclusion: '蓝鲸共享结论', body: '蓝鲸共享事项正文', ongoing: false, open: '', turns: [], absorbed: [], concludedAt: now() },
      ],
    });
    const [privateMatterId, sharedMatterId] = imported.documents;
    store.insert('memory_document_shares', { document_id: sharedMatterId, channel: 'feishu', app_id: APP_ID, chat_id: CHAT_ID, created_at: now() });

    // Notes: workspace, project, botA own, botB private (hidden from botA)
    const wsNote = memory.unified.createSync({ scope: 'workspace', title: '蓝鲸全局笔记', content: '蓝鲸全局笔记正文详情' }).item;
    const botANote = memory.unified.createSync({ scope: 'bot', botId: botA, title: '蓝鲸私有笔记A', content: '蓝鲸A自己的笔记' }).item;
    const botBNote = memory.unified.createSync({ scope: 'bot', botId: botB, title: '蓝鲸私有笔记B', content: '蓝鲸B的私密笔记' }).item;

    // Automatic memories: private vs public
    const privMsg = publishMsg(app, botA, '蓝鲸私聊自动记忆原话');
    const privMemId = putMemory(app, botA, '蓝鲸私聊记忆', '蓝鲸私聊自动记忆正文', [privMsg.messageId], 'fact');
    const pubMsg = publishMsg(app, botA, '蓝鲸群聊公开原话', 'public', group);
    const pubMemId = putMemory(app, botA, '蓝鲸公开记忆', '蓝鲸公开自动记忆正文', [pubMsg.messageId], 'fact');

    // Episode: public conversation
    const pubEpId = episodes.save({
      botId: botA,
      conversationId: pubMsg.conversationId,
      firstEntry: 'e1',
      lastEntry: 'e2',
      startedAt: now() - 1000,
      endedAt: now(),
      archive: { title: '蓝鲸群聊档案', brief: '蓝鲸群聊讨论结论。', topics: [], decisions: [], operations: [], openItems: [], refs: [] },
    });

    // Private Bot search: sees matter pages, workspace + own bot note (NOT botB's bot note), automatic memories, episode; capped at 5, no body
    const privFound = await findMemories(
      { store, retrieval: memory.retrieval, personal: memory.personal },
      { kind: 'bot', botId: botA, audience: 'private', taskId: privMsg.taskId },
      '蓝鲸',
    );
    expect(privFound.botHits.length).toBeLessThanOrEqual(5);
    expect(privFound.hits.some((h) => h.id === botBNote.id)).toBe(false);
    expect(privFound.hint).toBe(BOT_FIND_HINT);
    for (const hit of privFound.botHits) {
      expect(Object.keys(hit).sort()).toEqual(['conclusion', 'date', 'ref', 'source', 'title']);
      expect(hit.ref).toMatch(/^(memory|episode):/);
    }
    // Lookup log uses task:<taskId>
    const lookup = store.get("SELECT session_key, kind FROM matter_lookups WHERE session_key=? AND kind='find'", `task:${privMsg.taskId}`);
    expect(lookup).toMatchObject({ session_key: `task:${privMsg.taskId}`, kind: 'find' });

    // Bot private open: matter page, note (via memory.search helper AND memory.read), automatic memory, episode
    expect(openNoteForBotSearch(store, botA, wsNote.id, 'private')).toMatchObject({ id: wsNote.id, content: '蓝鲸全局笔记正文详情' });
    expect(openNoteForBotSearch(store, botA, botANote.id, 'private')).toMatchObject({ id: botANote.id });
    expect(openNoteForBotSearch(store, botA, botBNote.id, 'private')).toBeUndefined();
    expect(openNoteForBotSearch(store, botA, wsNote.id, 'public')).toBeUndefined();

    expect(openForBot(memory, episodes, { botId: botA, audience: 'private', taskId: privMsg.taskId }, `memory:${privateMatterId}`)).toMatchObject({ id: privateMatterId, content: '蓝鲸私有事项正文' });
    expect(openForBot(memory, episodes, { botId: botA, audience: 'private', taskId: privMsg.taskId }, `memory:${wsNote.id}`)).toMatchObject({ id: wsNote.id, content: '蓝鲸全局笔记正文详情', source: '笔记' });
    expect(openForBot(memory, episodes, { botId: botA, audience: 'private', taskId: privMsg.taskId }, `memory:${privMemId}`)).toMatchObject({ id: privMemId, content: '蓝鲸私聊自动记忆正文', source: '星辰助手的记忆' });
    expect(openForBot(memory, episodes, { botId: botA, audience: 'private', taskId: privMsg.taskId }, `episode:${pubEpId}`)).toMatchObject({ id: pubEpId, ref: `episode:${pubEpId}` });
    expect(() => openForBot(memory, episodes, { botId: botA, audience: 'private', taskId: privMsg.taskId }, `memory:${botBNote.id}`)).toThrow('不能在这里看');

    // Policy check: memory.read allows documents without memory.search, but refuses automatic memories, notes, and episodes
    const denySearch = { canSearch: () => false };
    expect(openForBot(memory, episodes, { botId: botA, audience: 'private' }, `memory:${privateMatterId}`, denySearch)).toMatchObject({ id: privateMatterId });
    expect(() => openForBot(memory, episodes, { botId: botA, audience: 'private' }, `memory:${privMemId}`, denySearch)).toThrow('不能在这里看');
    expect(() => openForBot(memory, episodes, { botId: botA, audience: 'private' }, `memory:${wsNote.id}`, denySearch)).toThrow('不能在这里看');
    expect(() => openForBot(memory, episodes, { botId: botA, audience: 'private' }, `episode:${pubEpId}`, denySearch)).toThrow('不能在这里看');

    // Group chat (public): sees ONLY shared matter page, public automatic memory, public episode — NEVER notes or private matters/memories
    const pubFound = await findMemories(
      { store, retrieval: memory.retrieval, personal: memory.personal },
      { kind: 'bot', botId: botA, audience: 'public', group, taskId: pubMsg.taskId },
      '蓝鲸',
    );
    expect(pubFound.hits.map((h) => h.id).sort()).toEqual([pubEpId, pubMemId, sharedMatterId].sort());
    expect(openForBot(memory, episodes, { botId: botA, audience: 'public', group, taskId: pubMsg.taskId }, `memory:${sharedMatterId}`)).toMatchObject({ id: sharedMatterId });
    expect(() => openForBot(memory, episodes, { botId: botA, audience: 'public', group, taskId: pubMsg.taskId }, `memory:${privateMatterId}`)).toThrow('群聊中不能读取私人记忆');
    expect(() => openForBot(memory, episodes, { botId: botA, audience: 'public', group, taskId: pubMsg.taskId }, `memory:${wsNote.id}`)).toThrow('群聊中不能读取私人记忆');
    expect(() => openForBot(memory, episodes, { botId: botA, audience: 'public', group, taskId: pubMsg.taskId }, `memory:${privMemId}`)).toThrow('群聊中不能读取私人记忆');
  }, 60_000);

  it('registers privacy closure uses across plain search, memory.read, and project: queries so forget reaches the task', async () => {
    const { app, chat, botA } = await fixture();
    const { store, memory } = app.runtime;

    const msg = publishMsg(app, botA, '白鹭机密方案原话');
    const memId = putMemory(app, botA, '白鹭方案', '白鹭方案核心结论。第二句不入摘要。', [msg.messageId], 'fact');
    const imported = importMatters(store, {
      projectKey: 'nex_bot',
      coveredUntil: 0,
      pages: [{
        slug: 'egret-plan', title: '白鹭项目事项', aliases: ['白鹭'], conclusion: '白鹭事项结论', body: '白鹭事项正文细节',
        ongoing: false, open: '', turns: [], absorbed: [], concludedAt: now(),
      }],
    });
    const matterDocId = imported.documents[0]!;
    const note = memory.unified.createSync({ scope: 'workspace', title: '白鹭笔记', content: '白鹭笔记正文' }).item;

    chat.scripts.push(
      { action: 'memory.search', args: { query: '白鹭' } },
      { action: 'memory.search', args: { query: `memory:${note.id}` } },
      { action: 'memory.search', args: { query: 'project:nex_bot 白鹭' } },
      { action: 'memory.read', args: { documentId: `memory:${memId}` } },
      '已查完',
    );
    const taskId = await runTurn(app, botA, '查一下资料');
    const calls = store.all("SELECT tool_name, arguments_json, result_json, status FROM tool_calls WHERE task_id=? AND tool_name LIKE 'memory.%' ORDER BY created_at, rowid", taskId);
    expect(calls.every((c) => c.status === 'succeeded')).toBe(true);

    const plainSearch = JSON.parse(String(calls[0]!.result_json)) as { hits: Array<{ ref: string; title: string; source: string; conclusion: string }>; hint: string; documents?: unknown; semantic?: unknown; episodes?: unknown };
    expect(plainSearch.documents).toBeUndefined();
    expect(plainSearch.semantic).toBeUndefined();
    expect(plainSearch.episodes).toBeUndefined();
    expect(plainSearch.hits.map((h) => h.ref)).toEqual(expect.arrayContaining([`memory:${matterDocId}`, `memory:${memId}`]));
    expect(plainSearch.hint).toBe(BOT_FIND_HINT);

    // Exact `memory:<noteId>` opens note via memory.search
    const openNote = JSON.parse(String(calls[1]!.result_json)) as { documents: Array<{ id: string; content: string }> };
    expect(openNote.documents).toMatchObject([{ id: note.id, content: '白鹭笔记正文' }]);

    // `project:nex_bot 白鹭` uses unified find, returns matter page with openable `memory:<id>` ref
    const projResult = JSON.parse(String(calls[2]!.result_json)) as { project: { items: Array<{ ref?: string; title?: string }> } };
    expect(projResult.project.items).toMatchObject([expect.objectContaining({ ref: `memory:${matterDocId}`, title: '白鹭项目事项' })]);

    // `memory.read` directly opens automatic memory
    const readMem = JSON.parse(String(calls[3]!.result_json)) as { id: string; content: string };
    expect(readMem).toMatchObject({ id: memId, content: '白鹭方案核心结论。第二句不入摘要。' });

    // Privacy closure: task recorded both the automatic memory source message and the matter document
    const uses = store.all('SELECT message_id FROM assistant_memory_uses WHERE task_id=?', taskId).map((r) => String(r.message_id));
    expect(uses).toContain(msg.messageId);
    expect(uses).toContain(`document:${matterDocId}`);
    const plan = memory.privacy.preview(botA, { query: '白鹭机密方案原话' });
    expect(plan.tasks).toContain(taskId);
  }, 60_000);

  it('keeps legacy exact prefix return shapes for message:, episode:, memory:, and paginated entry:', async () => {
    const { app, chat, botA } = await fixture();
    const { store, episodes } = app.runtime;
    const msg = publishMsg(app, botA, '精确前缀检查原话');
    const epId = episodes.save({
      botId: botA,
      conversationId: msg.conversationId,
      firstEntry: 'f1',
      lastEntry: 'l1',
      startedAt: now() - 500,
      endedAt: now(),
      archive: { title: '精确前缀档案', brief: '精确前缀结论。', topics: [], decisions: [], operations: [], openItems: [], refs: [] },
    });
    const fakeEntryContent = '分段正文'.repeat(40);
    const origHistory = app.runtime.historySearch;
    app.runtime.historySearch = (botId, query, page, audience) => {
      if (query === 'entry:ent-1') {
        const offset = page?.offset ?? 0, limit = page?.limit ?? 50;
        return [{ id: 'ent-1', content: fakeEntryContent.slice(offset, offset + limit), offset, nextOffset: offset + limit < fakeEntryContent.length ? offset + limit : null }];
      }
      return origHistory ? origHistory(botId, query, page, audience) : [];
    };

    chat.scripts.push(
      { action: 'memory.search', args: { query: `message:${msg.messageId}` } },
      { action: 'memory.search', args: { query: `episode:${epId}` } },
      { action: 'memory.search', args: { query: 'entry:ent-1', offset: 0, limit: 20 } },
      '检查完毕',
    );
    const taskId = await runTurn(app, botA, '检查旧前缀');
    const [msgCall, epCall, entryCall] = store
      .all("SELECT result_json FROM tool_calls WHERE task_id=? AND tool_name='memory.search' ORDER BY created_at, rowid", taskId)
      .map((r) => JSON.parse(String(r.result_json)) as { documents: unknown[]; messages: Array<Record<string, unknown>>; episodes: unknown[]; semantic: { status: string; facts: unknown[] }; hits?: unknown });
    for (const res of [msgCall, epCall, entryCall]) {
      expect(res.hits).toBeUndefined();
      expect(res.documents).toEqual([]);
      expect(res.episodes).toEqual([]);
      expect(res.semantic).toMatchObject({ facts: [] });
    }
    expect(msgCall.messages[0]).toMatchObject({ id: msg.messageId, content: '精确前缀检查原话' });
    expect(epCall.messages[0]).toMatchObject({ id: epId, ref: `episode:${epId}` });
    expect(entryCall.messages[0]).toMatchObject({ id: 'ent-1', offset: 0, nextOffset: 20 });
  }, 60_000);
});

describe('unified memory find — ranking parity, cache invalidation, optional rerank, and relatedMatters', () => {
  it('produces identical matter page rankings for Agent and Bot, caps hits at 5, backfills best=joint for memories, and keeps relatedMatters unchanged', async () => {
    const { app, botA } = await fixture();
    const { store, memory } = app.runtime;
    const pages = Array.from({ length: 7 }, (_, i) => ({
      slug: `item-${i}`,
      title: `麒麟部署方案 ${i}`,
      aliases: i === 2 ? ['麒麟核心流程'] : [],
      conclusion: `第 ${i} 条结论`,
      body: `第 ${i} 条完整正文绝不出现在查找摘要里`,
      ongoing: false,
      open: '',
      turns: [],
      absorbed: [],
      concludedAt: now() - i * 1000,
    }));
    importMatters(store, { projectKey: 'nex_bot', coveredUntil: 0, pages });

    const agentRes = await new Matters(store, 'cli-parity', undefined, memory.retrieval, memory.personal)
      .find('麒麟核心流程', { key: null, others: true });
    const botRes = await findMemories(
      { store, retrieval: memory.retrieval, personal: memory.personal },
      { kind: 'bot', botId: botA, audience: 'private', taskId: 'task-parity' },
      '麒麟核心流程',
    );
    expect(agentRes.data.hits).toHaveLength(5);
    expect(botRes.botHits).toHaveLength(5);
    expect(agentRes.data.hits.map((h) => h.id)).toEqual(botRes.hits.map((h) => h.id));
    expect(agentRes.text).not.toContain('完整正文绝不出现在查找摘要里');
    expect(JSON.stringify(botRes.botHits)).not.toContain('完整正文绝不出现在查找摘要里');

    // relatedMatters stays pages-only and ignores automatic memories
    const m = publishMsg(app, botA, '麒麟无关自动记忆');
    putMemory(app, botA, '麒麟自动记忆', '麒麟自动记忆内容', [m.messageId], 'fact');
    const rel = await relatedMatters(memory.retrieval, 'nex_bot', [{ prompt: '麒麟核心流程', reply: '' }]);
    expect(rel.related[0]?.slug).toBe('item-2');
    expect(rel.related.every((p) => pages.some((seed) => seed.slug === p.slug))).toBe(true);
  }, 60_000);

  it('recomputes BM25 term cache when automatic memory content changes, backfills best=joint for memories, and supports opt-in top-20 rerank', async () => {
    const { app, botA } = await fixture();
    const fake = await startFakeRetrieval();
    cleanups.push(() => fake.close());
    const { store, memory } = app.runtime;
    const cfg = memory.retrieval.config;
    await cfg.save({ kind: 'embedding', baseUrl: fake.origin, model: 'fake-embed', enabled: true, version: cfg.view().embedding.version });
    await cfg.save({ kind: 'rerank', format: 'cohere', baseUrl: fake.origin, model: 'fake-rerank', enabled: true, version: cfg.view().rerank.version });

    const msg = publishMsg(app, botA, '原始内容与后续更新');
    const memId = putMemory(app, botA, '动态记忆', '初始内容包含甲骨文关键词', [msg.messageId], 'fact');
    const memRow = store.get('SELECT * FROM assistant_memories WHERE id=?', memId)!;
    storeVector(store, { kind: 'memory', refId: memId, hash: embeddingHash('memory', memRow) }, 'fake-embed', Float32Array.of(1, 0, 0, 0, 0, 0, 0, 0), now(), botA);

    // Embed two matter pages into matter_vectors: page A wins BM25 for '部署', page B wins when opt-in rerank lifts it
    const imported = importMatters(store, {
      projectKey: 'nex_bot',
      coveredUntil: 0,
      pages: [
        {
          slug: 'deploy', title: '部署步骤', aliases: ['部署流程'], conclusion: '部署前先预演', body: '正文A',
          ongoing: false, open: '', turns: [], absorbed: [], concludedAt: now(),
        },
        {
          slug: 'checklist', title: '上线清单', aliases: [], conclusion: '部署核对项', body: '正文B',
          ongoing: false, open: '', turns: [], absorbed: [], concludedAt: now() - 1000,
        },
      ],
    });
    for (const [piece, text] of [[0, '部署步骤\n部署流程\n部署前先预演'], [1, '部署步骤']] as const) {
      store.insert('matter_vectors', {
        document_id: imported.documents[0], model: 'fake-embed', dims: 8, piece,
        content_hash: hash(text), vector: packVector(Float32Array.of(0.9, 0, 0, 0, 0, 0, 0, 0)),
      });
    }
    for (const [piece, text] of [[0, '上线清单\n部署核对项'], [1, '上线清单']] as const) {
      store.insert('matter_vectors', {
        document_id: imported.documents[1], model: 'fake-embed', dims: 8, piece,
        content_hash: hash(text), vector: packVector(Float32Array.of(0.5, 0, 0, 0, 0, 0, 0, 0)),
      });
    }

    const before = await findMemories(
      { store, retrieval: memory.retrieval, personal: memory.personal },
      { kind: 'bot', botId: botA, audience: 'private' },
      '甲骨文',
    );
    expect(before.reranked).toBe(false);
    expect(fake.count('/rerank')).toBe(0);
    expect(before.hits.find((h) => h.id === memId)?.stages).toEqual(expect.arrayContaining(['bm25', 'vector', 'best']));

    // Mutate content in place (even without bumping version) -> cache stamp changes -> BM25 recomputes
    store.run("UPDATE assistant_memories SET content='已改成金文关键词' WHERE id=?", memId);
    const afterChange = await findMemories(
      { store, retrieval: memory.retrieval, personal: memory.personal },
      { kind: 'bot', botId: botA, audience: 'private' },
      '金文',
    );
    expect(afterChange.hits.find((h) => h.id === memId)?.stages).toContain('bm25');
    const oldWord = await findMemories(
      { store, retrieval: memory.retrieval, personal: memory.personal },
      { kind: 'bot', botId: botA, audience: 'private' },
      '甲骨文',
    );
    expect(oldWord.hits.find((h) => h.id === memId)?.stages ?? []).not.toContain('bm25');

    // Without rerank: page A ('部署步骤') ranks #1; with opt-in rerank: page B ('上线清单') moves to #1 and bills usage
    const unreranked = await findMemories(
      { store, retrieval: memory.retrieval, personal: memory.personal },
      { kind: 'bot', botId: botA, audience: 'private' },
      '部署',
    );
    expect(unreranked.reranked).toBe(false);
    expect(unreranked.hits[0]?.id).toBe(imported.documents[0]);

    fake.state.scores = (_query, docs) => docs.map((doc) => (doc.includes('上线清单') ? 0.99 : 0.2));
    const reranked = await findMemories(
      { store, retrieval: memory.retrieval, personal: memory.personal },
      { kind: 'bot', botId: botA, audience: 'private', taskId: 'task-rerank' },
      '部署',
      { rerank: true },
    );
    expect(reranked.reranked).toBe(true);
    expect(reranked.hits[0]?.id).toBe(imported.documents[1]);
    expect(fake.count('/rerank')).toBe(1);
    expect(Number(store.get("SELECT COUNT(*) n FROM assistant_usage WHERE task_id='task-rerank' AND purpose='rerank'")?.n)).toBe(1);
  }, 60_000);

  it('extracts clean single-line conclusions <= 120 chars stripped of Markdown', () => {
    expect(firstSentenceConclusion('# 标题\n\n- **重点**：保留 `sqlite` 副本。第二句不要。', '标题')).toBe('重点：保留 sqlite 副本。');
    expect(firstSentenceConclusion('字'.repeat(200))).toHaveLength(120);
  });
});
