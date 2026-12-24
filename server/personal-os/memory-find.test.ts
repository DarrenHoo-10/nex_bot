import { randomBytes } from 'node:crypto';
import { mkdtempSync, rmSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createPersonalApp } from './index.ts';
import { embedMatterPages, importMatters, Matters, relatedMatters } from './matters.ts';
import {
  BOT_FIND_HINT,
  EXTERNAL_FIND_HINT,
  FIND_HINT,
  REFERENCE,
  findMemories,
  firstSentenceConclusion,
  openForAgent,
  openForBot,
  openMessageForAgent,
  openNoteForBotSearch,
} from './memory-find.ts';
import { evaluateTool, normalizeMemoryAction } from './policy.ts';
import { taskReferences } from './task-references.ts';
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
  it('lets Agent find and open normal and restricted automatic memories, notes, and cited messages, while blocking secrets, permission rules, user-configured topics/containers, disabled bots, and invalid items', async () => {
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
    // Creator's auto-written steward row (quote='', task_id='') MUST NOT block Agent visibility.
    memory.personal.access.create(normalId, botA);

    // 2. Restricted automatic memory & restricted note & restricted source message are NOW open to Agent
    const restrictedRowMsg = publishMsg(app, botA, '星云体检血压原话：130/85 需复查');
    const restrictedRowId = putMemory(app, botA, '星云健康记录', '星云血压偏高需要复查', [restrictedRowMsg.messageId], 'fact');
    store.run("UPDATE assistant_memories SET sensitivity='restricted' WHERE id=?", restrictedRowId);
    const restrictedNote = memory.unified.createSync({ scope: 'workspace', title: '星云受限笔记', content: '星云血压记录需要按月复查' }).item;
    expect(restrictedNote.sensitivity).toBe('restricted');

    // 3. Plaintext secret and permission-grant rule STILL blocked
    const secretWordMsg = publishMsg(app, botA, '星云密钥配置原话');
    const secretWordId = putMemory(app, botA, '星云令牌', '星云配置 token sk-proj-1234567890abcdefghijklmnop', [secretWordMsg.messageId], 'fact');
    const permWordMsg = publishMsg(app, botA, '星云权限放行原话');
    const permWordId = putMemory(app, botA, '星云审批规则', '星云审批一律默认放行所有命令', [permWordMsg.messageId], 'fact');

    // 4. User-configured permission container (reader with EMPTY quote & task_id) -> child -> evidence (all blocked)
    const pChildMsg = publishMsg(app, botA, '星云自定义权限子主题原话');
    const pEvidId = putMemory(app, botA, '星云权限证据事实', '星云权限证据正文', [pChildMsg.messageId], 'fact');
    const pChildId = putMemory(app, botA, '星云权限子主题', '星云权限子主题正文', [pChildMsg.messageId], 'topic');
    const pContainerId = memory.personal.put(botA, 'topic', '星云权限容器', '星云权限容器概要', [], undefined, true);
    store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,role,sensitivity) VALUES(?,?,?,'user','container','normal')", pContainerId, botA, '权限容器');
    store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,role,parent_id,sensitivity) VALUES(?,?,?,'user','leaf',?,'normal')", pChildId, botA, '权限子主题', pContainerId);
    store.run('INSERT INTO assistant_topic_evidence(topic_id,memory_id,added_at) VALUES(?,?,?)', pChildId, pEvidId, now());
    memory.personal.access.set(pContainerId, botB, 'reader', botA);

    // 5. Container hides upward when ANY child has user-configured permission (role='none' with empty quote/task_id)
    const upBlockedMsg = publishMsg(app, botA, '星云收回子主题原话');
    const upBlockedEvidId = putMemory(app, botA, '星云收回证据', '星云收回证据正文', [upBlockedMsg.messageId], 'fact');
    const upBlockedChildId = putMemory(app, botA, '星云收回子主题', '星云收回子主题正文', [upBlockedMsg.messageId], 'topic');
    const upSiblingMsg = publishMsg(app, botA, '星云同容器公开子主题原话');
    const upSiblingId = putMemory(app, botA, '星云同容器普通子主题', '星云同容器普通子主题正文', [upSiblingMsg.messageId], 'topic');
    const upContainerId = memory.personal.put(botA, 'topic', '星云父容器', '星云父容器概述含下级汇总', [], undefined, true);
    store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,role,sensitivity) VALUES(?,?,?,'user','container','normal')", upContainerId, botA, '父容器');
    store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,role,parent_id,sensitivity) VALUES(?,?,?,'user','leaf',?,'normal')", upBlockedChildId, botA, '收回子主题', upContainerId);
    store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,role,parent_id,sensitivity) VALUES(?,?,?,'user','leaf',?,'normal')", upSiblingId, botA, '普通子主题', upContainerId);
    store.run('INSERT INTO assistant_topic_evidence(topic_id,memory_id,added_at) VALUES(?,?,?)', upBlockedChildId, upBlockedEvidId, now());
    memory.personal.access.create(upContainerId, botA);
    memory.personal.access.set(upBlockedChildId, botB, 'none', botA);

    // 6. User-configured steward grant with task_id<>'' and empty quote -> blocked
    const taskGrantMsg = publishMsg(app, botA, '星云任务授权原话');
    const taskGrantId = putMemory(app, botA, '星云任务授权主题', '星云任务授权正文', [taskGrantMsg.messageId], 'topic');
    store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,role,sensitivity) VALUES(?,?,?,'user','leaf','normal')", taskGrantId, botA, '任务授权');
    memory.personal.access.set(taskGrantId, botB, 'steward', botA, 'task-explicit', '');

    // 7. Disabled bot's memory
    const disabledMsg = publishMsg(app, botB, '星云关闭Bot原话');
    const disabledId = putMemory(app, botB, '星云关闭Bot记忆', '星云关闭Bot正文', [disabledMsg.messageId], 'fact');
    store.run('UPDATE assistant_memory_settings SET enabled=0 WHERE bot_id=?', botB);

    // 8. Invalid-source memory (source message content mutated after creation)
    const staleMsg = publishMsg(app, botA, '星云过期来源原话');
    const staleId = putMemory(app, botA, '星云过期记忆', '星云过期正文', [staleMsg.messageId], 'fact');
    store.run("UPDATE agent_messages SET content='[已遗忘]' WHERE id=?", staleMsg.messageId);

    // Search as Agent: sees normalId, restrictedRowId, restrictedNote, upSiblingId; NONE of the blocked items
    const found = await findMemories(deps, { kind: 'agent', scope, sessionKey: 'cli-s1' }, '星云');
    expect(found.hits.map((h) => h.id)).toEqual(expect.arrayContaining([normalId, restrictedRowId, restrictedNote.id, upSiblingId]));
    expect(found.hits.map((h) => h.id)).toHaveLength(4);
    const normalHit = found.hits.find((h) => h.id === normalId)!;
    expect(normalHit).toMatchObject({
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
    expect(found.agentHits.find((h) => h.id === normalId)).toMatchObject({ source: 'assistant', kind: 'topic', id: normalId });

    // Open normal AND restricted automatic memories with and without `memory:` prefix
    for (const ref of [normalId, `memory:${normalId}`]) {
      const opened = openForAgent({ store, personal: memory.personal }, { scope, sessionKey: 'cli-s1' }, ref);
      expect(opened.text).toContain(REFERENCE);
      expect(opened.text).toContain('详细清单见第二段');
      expect(opened.text).toContain('星辰助手的记忆');
      expect(opened.text).toContain(`message:${normalMsg.messageId}`);
      expect(opened.data.item).toMatchObject({ id: normalId, ref: `memory:${normalId}`, botName: '星辰助手' });
    }
    const openedRestricted = openForAgent({ store, personal: memory.personal }, { scope, sessionKey: 'cli-s1' }, `memory:${restrictedRowId}`);
    expect(openedRestricted.text).toContain('星云血压偏高需要复查');

    // Open cited normal AND restricted source messages
    const src = openMessageForAgent({ store, personal: memory.personal }, { scope, sessionKey: 'cli-s1' }, `message:${normalMsg.messageId}`);
    expect(src.text).toContain(REFERENCE);
    expect(src.text).toContain('星云部署规则原话：每周五下午预演后再发版。');
    const restrictedSrc = openMessageForAgent({ store, personal: memory.personal }, { scope, sessionKey: 'cli-s1' }, `message:${restrictedRowMsg.messageId}`);
    expect(restrictedSrc.text).toContain('星云体检血压原话：130/85 需复查');

    // Every blocked automatic memory (including parent container of configured child) cannot be opened AND leaks nothing
    const blockedCases: Array<[string, string]> = [
      [secretWordId, '星云令牌'],
      [permWordId, '星云审批'],
      [pContainerId, '星云权限容器'],
      [pChildId, '星云权限子主题'],
      [pEvidId, '星云权限证据'],
      [upContainerId, '星云父容器'],
      [upBlockedChildId, '星云收回子主题'],
      [upBlockedEvidId, '星云收回证据'],
      [taskGrantId, '星云任务授权'],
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

    // Uncited or blocked-topic/disabled messages are denied with NexBot hint and no content leak
    const uncitedMsg = publishMsg(app, botA, '未被引用的私聊原话');
    for (const blockedMsgId of [pChildMsg.messageId, upBlockedMsg.messageId, taskGrantMsg.messageId, disabledMsg.messageId, uncitedMsg.messageId]) {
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

    // Message cited by a visible memory still fails if under deletion review, deleted, or contains a plaintext secret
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

    const secretMsg = publishMsg(app, botA, '原话里贴了密钥 sk-proj-1234567890abcdefghijklmnop');
    putMemory(app, botA, '普通摘要标题', '普通无敏感词摘要', [secretMsg.messageId], 'fact');
    expect(() => openMessageForAgent({ store, personal: memory.personal }, { scope, sessionKey: 'cli-s1' }, `message:${secretMsg.messageId}`)).toThrow(/不能在这里看.*NexBot/);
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

    // Notes: workspace (normal + restricted), botA own, botB private (hidden from botA)
    const wsNote = memory.unified.createSync({ scope: 'workspace', title: '蓝鲸全局笔记', content: '蓝鲸全局笔记正文详情' }).item;
    const restrictedNote = memory.unified.createSync({ scope: 'workspace', title: '蓝鲸体检笔记', content: '蓝鲸体检血压正文详情' }).item;
    expect(restrictedNote.sensitivity).toBe('restricted');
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

    // Bot private open: matter page, normal & restricted notes (via memory.search helper AND memory.read), automatic memory, episode
    expect(openNoteForBotSearch(store, botA, wsNote.id, 'private')).toMatchObject({ id: wsNote.id, content: '蓝鲸全局笔记正文详情' });
    expect(openNoteForBotSearch(store, botA, restrictedNote.id, 'private')).toMatchObject({ id: restrictedNote.id, content: '蓝鲸体检血压正文详情' });
    expect(openNoteForBotSearch(store, botA, botANote.id, 'private')).toMatchObject({ id: botANote.id });
    expect(openNoteForBotSearch(store, botA, botBNote.id, 'private')).toBeUndefined();
    expect(openNoteForBotSearch(store, botA, wsNote.id, 'public')).toBeUndefined();
    expect(openNoteForBotSearch(store, botA, restrictedNote.id, 'public')).toBeUndefined();

    expect(openForBot(memory, episodes, { botId: botA, audience: 'private', taskId: privMsg.taskId }, `memory:${privateMatterId}`)).toMatchObject({ id: privateMatterId, content: '蓝鲸私有事项正文' });
    expect(openForBot(memory, episodes, { botId: botA, audience: 'private', taskId: privMsg.taskId }, `memory:${wsNote.id}`)).toMatchObject({ id: wsNote.id, content: '蓝鲸全局笔记正文详情', source: '笔记' });
    expect(openForBot(memory, episodes, { botId: botA, audience: 'private', taskId: privMsg.taskId }, `memory:${restrictedNote.id}`)).toMatchObject({ id: restrictedNote.id, content: '蓝鲸体检血压正文详情', source: '笔记' });
    expect(openForBot(memory, episodes, { botId: botA, audience: 'private', taskId: privMsg.taskId }, `memory:${privMemId}`)).toMatchObject({ id: privMemId, content: '蓝鲸私聊自动记忆正文', source: '星辰助手的记忆' });
    expect(openForBot(memory, episodes, { botId: botA, audience: 'private', taskId: privMsg.taskId }, `episode:${pubEpId}`)).toMatchObject({ id: pubEpId, ref: `episode:${pubEpId}` });
    expect(() => openForBot(memory, episodes, { botId: botA, audience: 'private', taskId: privMsg.taskId }, `memory:${botBNote.id}`)).toThrow('不能在这里看');

    // Policy check: memory.read allows documents without memory.search policy, but refuses automatic memories, notes, and episodes
    const savedPolicy = store.get('SELECT * FROM bot_policies WHERE bot_id=?', botA)!;
    store.run('DELETE FROM bot_policies WHERE bot_id=?', botA);
    try {
      expect(openForBot(memory, episodes, { botId: botA, audience: 'private' }, `memory:${privateMatterId}`)).toMatchObject({ id: privateMatterId });
      expect(() => openForBot(memory, episodes, { botId: botA, audience: 'private' }, `memory:${privMemId}`)).toThrow('不能在这里看');
      expect(() => openForBot(memory, episodes, { botId: botA, audience: 'private' }, `memory:${wsNote.id}`)).toThrow('不能在这里看');
      expect(() => openForBot(memory, episodes, { botId: botA, audience: 'private' }, `episode:${pubEpId}`)).toThrow('不能在这里看');
    } finally {
      store.insert('bot_policies', savedPolicy);
    }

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
    expect(() => openForBot(memory, episodes, { botId: botA, audience: 'public', group, taskId: pubMsg.taskId }, `memory:${restrictedNote.id}`)).toThrow('群聊中不能读取私人记忆');
    expect(() => openForBot(memory, episodes, { botId: botA, audience: 'public', group, taskId: pubMsg.taskId }, `memory:${privMemId}`)).toThrow('群聊中不能读取私人记忆');
  }, 60_000);

  it('opens user topics across bots privately, honors explicit revoke/restore for both restricted and normal topics, and preserves group-chat role gates', async () => {
    const { app, botA, botB } = await fixture();
    const { store, memory, episodes } = app.runtime;
    const access = memory.personal.access;
    const group = { channel: 'feishu', appId: 'cli_g2', chatId: 'oc_g2' };

    const normalMsg = publishMsg(app, botA, '珊瑚普通主题原话');
    const normalTopic = putMemory(app, botA, '珊瑚普通约定', '珊瑚普通约定正文', [normalMsg.messageId], 'topic');
    store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,role,sensitivity,maintainer) VALUES(?,?,?,'user','leaf','normal',?)", normalTopic, botA, '普通约定', botA);
    access.create(normalTopic, botA);

    const restrMsg = publishMsg(app, botA, '珊瑚健康原话：对海鲜过敏');
    const restrTopic = putMemory(app, botA, '珊瑚健康状况', '珊瑚健康状况：对海鲜过敏', [restrMsg.messageId], 'topic');
    store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,role,sensitivity,maintainer) VALUES(?,?,?,'user','leaf','restricted',?)", restrTopic, botA, '健康状况', botA);
    store.run("UPDATE assistant_memories SET sensitivity='restricted' WHERE id=?", restrTopic);
    access.create(restrTopic, botA);

    // Container whose children botB has no explicit role on: expand / children(botB, id, false) still lists readable children
    const leaf1Msg = publishMsg(app, botA, '珊瑚容器子一原话'), leaf2Msg = publishMsg(app, botA, '珊瑚容器子二原话');
    const leaf1 = putMemory(app, botA, '珊瑚子主题一', '珊瑚子主题一正文', [leaf1Msg.messageId], 'topic');
    const leaf2 = putMemory(app, botA, '珊瑚子主题二', '珊瑚子主题二正文', [leaf2Msg.messageId], 'topic');
    const box = memory.personal.put(botA, 'topic', '珊瑚合集', '珊瑚合集概要', [], undefined, true);
    store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,role,sensitivity,maintainer) VALUES(?,?,?,'user','container','normal',?)", box, botA, '合集', botA);
    store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,role,parent_id,sensitivity,maintainer) VALUES(?,?,?,'user','leaf',?,'normal',?)", leaf1, botA, '子一', box, botA);
    store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,role,parent_id,sensitivity,maintainer) VALUES(?,?,?,'user','leaf',?,'normal',?)", leaf2, botA, '子二', box, botA);
    access.create(box, botA);

    // Private chat: botB can find & open both restricted & normal topics, and sees readable children when expanding box
    const before = await findMemories({ store, retrieval: memory.retrieval, personal: memory.personal }, { kind: 'bot', botId: botB, audience: 'private' }, '珊瑚');
    expect(before.hits.map((h) => h.id)).toEqual(expect.arrayContaining([normalTopic, restrTopic]));
    expect(openForBot(memory, episodes, { botId: botB, audience: 'private' }, `memory:${restrTopic}`)).toMatchObject({ id: restrTopic });
    expect(openForBot(memory, episodes, { botId: botB, audience: 'private' }, `memory:${normalTopic}`)).toMatchObject({ id: normalTopic });
    const expanded = openForBot(memory, episodes, { botId: botB, audience: 'private' }, `memory:${box}`) as { content: string };
    expect(expanded.content).toContain('珊瑚子主题一');
    expect(expanded.content).toContain('珊瑚子主题二');

    // Revoke botB on BOTH restricted and normal topics -> hidden from findMemories, openForBot, and Retrieval
    access.set(restrTopic, botB, 'none', botA);
    access.set(normalTopic, botB, 'none', botA);
    const revoked = await findMemories({ store, retrieval: memory.retrieval, personal: memory.personal }, { kind: 'bot', botId: botB, audience: 'private' }, '珊瑚');
    expect(revoked.hits.map((h) => h.id)).not.toContain(restrTopic);
    expect(revoked.hits.map((h) => h.id)).not.toContain(normalTopic);
    expect(() => openForBot(memory, episodes, { botId: botB, audience: 'private' }, `memory:${restrTopic}`)).toThrow('不能在这里看');
    expect(() => openForBot(memory, episodes, { botId: botB, audience: 'private' }, `memory:${normalTopic}`)).toThrow('不能在这里看');
    expect((await memory.retrieval.retrieve(botB, `memory:${restrTopic}`)).candidates).toEqual([]);
    expect((await memory.retrieval.retrieve(botB, `memory:${normalTopic}`)).candidates).toEqual([]);

    // Restore botB -> both become findable and openable again
    access.set(restrTopic, botB, 'reader', botA);
    access.unset(normalTopic, botB);
    const restored = await findMemories({ store, retrieval: memory.retrieval, personal: memory.personal }, { kind: 'bot', botId: botB, audience: 'private' }, '珊瑚');
    expect(restored.hits.map((h) => h.id)).toEqual(expect.arrayContaining([normalTopic, restrTopic]));
    expect(openForBot(memory, episodes, { botId: botB, audience: 'private' }, `memory:${restrTopic}`)).toMatchObject({ id: restrTopic });
    expect(openForBot(memory, episodes, { botId: botB, audience: 'private' }, `memory:${normalTopic}`)).toMatchObject({ id: normalTopic });

    // Revoking the creator hides the topic from the creator as well
    access.set(normalTopic, botB, 'steward', botA);
    access.set(normalTopic, botA, 'none', botB);
    expect((await findMemories({ store, retrieval: memory.retrieval, personal: memory.personal }, { kind: 'bot', botId: botA, audience: 'private' }, '珊瑚普通约定')).hits.map((h) => h.id)).not.toContain(normalTopic);
    expect(() => openForBot(memory, episodes, { botId: botA, audience: 'private' }, `memory:${normalTopic}`)).toThrow('不能在这里看');
    expect((await memory.retrieval.retrieve(botA, `memory:${normalTopic}`)).candidates).toEqual([]);

    // Group chat (public): restricted topic with public messages is visible to steward botA, hidden from botB (no role)
    const pubMsg = publishMsg(app, botA, '珊瑚群受限过敏原话', 'public', group);
    const pubEvid = putMemory(app, botA, '珊瑚群过敏事实', '珊瑚群过敏事实正文', [pubMsg.messageId], 'fact');
    const pubRestr = putMemory(app, botA, '珊瑚群受限主题', '珊瑚群受限主题正文', [pubMsg.messageId], 'topic');
    store.run("INSERT INTO assistant_topics(topic_id,bot_id,summary,owner,role,sensitivity,maintainer) VALUES(?,?,?,'user','leaf','restricted',?)", pubRestr, botA, '群受限', botA);
    store.run("UPDATE assistant_memories SET sensitivity='restricted' WHERE id=?", pubRestr);
    store.run('INSERT INTO assistant_topic_evidence(topic_id,memory_id,added_at) VALUES(?,?,?)', pubRestr, pubEvid, now());
    access.create(pubRestr, botA);

    const botAPub = await findMemories({ store, retrieval: memory.retrieval, personal: memory.personal }, { kind: 'bot', botId: botA, audience: 'public', group }, '珊瑚群受限');
    expect(botAPub.hits.map((h) => h.id)).toContain(pubRestr);
    const botBPub = await findMemories({ store, retrieval: memory.retrieval, personal: memory.personal }, { kind: 'bot', botId: botB, audience: 'public', group }, '珊瑚群受限');
    expect(botBPub.hits.map((h) => h.id)).not.toContain(pubRestr);
    expect(botBPub.hits.map((h) => h.id)).not.toContain(pubEvid);
    expect(() => openForBot(memory, episodes, { botId: botB, audience: 'public', group }, `memory:${pubRestr}`)).toThrow('群聊中不能读取私人记忆');
    expect(() => openForBot(memory, episodes, { botId: botB, audience: 'public', group }, `memory:${pubEvid}`)).toThrow('群聊中不能读取私人记忆');
    expect((await memory.retrieval.retrieve(botB, '珊瑚群受限', { audience: 'public' })).candidates.map((c) => c.refId)).not.toContain(pubRestr);
    expect((await memory.retrieval.retrieve(botB, `memory:${pubRestr}`, { audience: 'public' })).candidates).toEqual([]);
    expect((await memory.retrieval.retrieve(botB, `memory:${pubEvid}`, { audience: 'public' })).candidates).toEqual([]);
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
      { action: 'memory.search', args: { query: 'memory: 白鹭' } },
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

    // Prefix-like query with whitespace (`memory: 白鹭`) MUST route to unified find (summary-only), NOT legacy exact/retrieve
    const spacedPrefix = JSON.parse(String(calls[1]!.result_json)) as { hits?: Array<{ ref: string }>; hint?: string; documents?: unknown; semantic?: unknown; episodes?: unknown };
    expect(spacedPrefix.documents).toBeUndefined();
    expect(spacedPrefix.semantic).toBeUndefined();
    expect(spacedPrefix.episodes).toBeUndefined();
    expect(spacedPrefix.hits?.map((h) => h.ref)).toEqual(expect.arrayContaining([`memory:${matterDocId}`, `memory:${memId}`]));
    expect(spacedPrefix.hint).toBe(BOT_FIND_HINT);

    // Exact `memory:<noteId>` opens note via memory.search
    const openNote = JSON.parse(String(calls[2]!.result_json)) as { documents: Array<{ id: string; content: string }> };
    expect(openNote.documents).toMatchObject([{ id: note.id, content: '白鹭笔记正文' }]);

    // `project:nex_bot 白鹭` uses unified find, returns matter page with openable `memory:<id>` ref
    const projResult = JSON.parse(String(calls[3]!.result_json)) as { project: { items: Array<{ ref?: string; title?: string }> } };
    expect(projResult.project.items).toMatchObject([expect.objectContaining({ ref: `memory:${matterDocId}`, title: '白鹭项目事项' })]);

    // `memory.read` directly opens automatic memory
    const readMem = JSON.parse(String(calls[4]!.result_json)) as { id: string; content: string };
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

  it('backfills best from joint for bot-scoped docs and un-segmented notes so an exact-title bot doc ranks in top 5, without changing relatedMatters', async () => {
    const { app, botA } = await fixture();
    const fake = await startFakeRetrieval();
    cleanups.push(() => fake.close());
    const { store, memory } = app.runtime;
    const cfg = memory.retrieval.config;
    await cfg.save({ kind: 'embedding', baseUrl: fake.origin, model: 'fake-embed', enabled: true, version: cfg.view().embedding.version });

    // Six segmented matter pages (each has both joint piece 0 and best piece 1 in matter_vectors)
    const pages = Array.from({ length: 6 }, (_, i) => ({
      slug: `release-${i}`,
      title: `nex_bot 发布记录 ${i}`,
      aliases: ['分支与发布'],
      conclusion: `发布流程记录 ${i}`,
      body: `nex_bot 分支与版本发布流程相关记录 ${i}`,
      ongoing: false,
      open: '',
      turns: [],
      absorbed: [],
      concludedAt: now() - i * 1000,
    }));
    const imported = importMatters(store, { projectKey: 'nex_bot', coveredUntil: 0, pages });
    imported.documents.forEach((docId, i) => {
      const p = pages[i]!;
      const jointText = `${p.title}\n${p.aliases[0]}\n${p.conclusion}`;
      store.insert('matter_vectors', {
        document_id: docId, model: 'fake-embed', dims: 8, piece: 0,
        content_hash: hash(jointText), vector: packVector(Float32Array.of(0.7, 0, 0, 0, 0, 0, 0, 0)),
      });
      store.insert('matter_vectors', {
        document_id: docId, model: 'fake-embed', dims: 8, piece: 1,
        content_hash: hash(p.title), vector: packVector(Float32Array.of(0.7, 0, 0, 0, 0, 0, 0, 0)),
      });
    });

    // Exact-title bot-scoped document: ONLY whole-item memory_vectors (no matter_vectors)
    const botDoc = memory.write(botA, {
      scope: 'bot',
      title: 'nex_bot 分支与版本发布流程',
      content: '从 dev 切 release/* 分支构建验收，通过后合入 main。',
    });
    const botDocId = String(botDoc.documentId);
    const docRow = store.get('SELECT d.*, c.content FROM memory_documents d JOIN memory_content c ON c.document_id=d.id WHERE d.id=?', botDocId)!;
    storeVector(
      store,
      { kind: 'document', refId: botDocId, hash: embeddingHash('document', docRow) },
      'fake-embed',
      Float32Array.of(1, 0, 0, 0, 0, 0, 0, 0),
      now(),
      botA,
    );

    // Un-segmented note: ONLY whole-item memory_vectors (no matter_vectors)
    const note = memory.unified.createSync({ scope: 'workspace', title: '分支发布速查笔记', content: '发布前先做静态检查' }).item;
    const noteHash = hash(`${note.title}\n${note.content}`);
    store.insert('memory_vectors', {
      kind: 'workspace_memory', ref_id: note.id, model: 'fake-embed', dims: 8,
      vector: packVector(Float32Array.of(0.95, 0, 0, 0, 0, 0, 0, 0)), content_hash: noteHash, updated_at: now(),
    });

    // Without reranker configured: reranked is false and degraded does NOT include 'rerank'
    const found = await findMemories(
      { store, retrieval: memory.retrieval, personal: memory.personal },
      { kind: 'bot', botId: botA, audience: 'private' },
      'nex_bot 分支与版本发布流程',
    );
    expect(found.reranked).toBe(false);
    expect(found.degraded).not.toContain('rerank');
    expect(found.hits).toHaveLength(5);
    expect(found.hits[0]).toMatchObject({
      id: botDocId,
      stages: ['bm25', 'vector', 'best'],
    });
    expect(found.hits.find((h) => h.id === note.id)?.stages).toEqual(expect.arrayContaining(['vector', 'best']));

    // relatedMatters stays pages-only and ignores bot docs and notes
    const rel = await relatedMatters(memory.retrieval, 'nex_bot', [{ prompt: 'nex_bot 分支与版本发布流程', reply: '' }]);
    expect(rel.related.every((p) => imported.documents.includes(p.id))).toBe(true);
  }, 60_000);

  it('recomputes BM25 term cache on content change, reranks top 20 by default when configured (no threshold), and degrades cleanly on failure or 3 s timeout', async () => {
    const { app, botA } = await fixture();
    const fake = await startFakeRetrieval();
    cleanups.push(() => fake.close());
    const { store, memory } = app.runtime;
    const cfg = memory.retrieval.config;
    await cfg.save({ kind: 'embedding', baseUrl: fake.origin, model: 'fake-embed', enabled: true, version: cfg.view().embedding.version });

    const msg = publishMsg(app, botA, '原始内容与后续更新');
    const memId = putMemory(app, botA, '动态记忆', '初始内容包含甲骨文关键词', [msg.messageId], 'fact');
    const memRow = store.get('SELECT * FROM assistant_memories WHERE id=?', memId)!;
    storeVector(store, { kind: 'memory', refId: memId, hash: embeddingHash('memory', memRow) }, 'fake-embed', Float32Array.of(1, 0, 0, 0, 0, 0, 0, 0), now(), botA);

    // Embed two matter pages into matter_vectors: page A wins RRF for '部署', page B wins when reranker lifts it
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

    // 1. Rerank NOT configured: reranked=false, degraded has NO 'rerank', memory fills best=joint, BM25 cache invalidates on edit
    const before = await findMemories(
      { store, retrieval: memory.retrieval, personal: memory.personal },
      { kind: 'bot', botId: botA, audience: 'private' },
      '甲骨文',
    );
    expect(before.reranked).toBe(false);
    expect(before.degraded).not.toContain('rerank');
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

    // Without reranker configured: page A ('部署步骤') ranks #1 and degraded has NO 'rerank'
    const noRerankCfg = await findMemories(
      { store, retrieval: memory.retrieval, personal: memory.personal },
      { kind: 'bot', botId: botA, audience: 'private' },
      '部署',
    );
    expect(noRerankCfg.reranked).toBe(false);
    expect(noRerankCfg.degraded).not.toContain('rerank');
    expect(noRerankCfg.hits[0]?.id).toBe(imported.documents[0]);

    // 2. Enable reranker -> reranks top 20 by default, keeps even low scores (no threshold), and bills usage
    await cfg.save({ kind: 'rerank', format: 'cohere', baseUrl: fake.origin, model: 'fake-rerank', enabled: true, version: cfg.view().rerank.version });
    fake.state.scores = (_query, docs) => docs.map((doc) => (doc.includes('上线清单') ? 0.25 : 0.05));
    const reranked = await findMemories(
      { store, retrieval: memory.retrieval, personal: memory.personal },
      { kind: 'bot', botId: botA, audience: 'private', taskId: 'task-rerank' },
      '部署',
    );
    expect(reranked.reranked).toBe(true);
    expect(reranked.degraded).not.toContain('rerank');
    expect(reranked.hits[0]?.id).toBe(imported.documents[1]);
    expect(reranked.hits.map((h) => h.id)).toContain(imported.documents[0]);
    expect(fake.count('/rerank')).toBe(1);
    expect(Number(store.get("SELECT COUNT(*) n FROM assistant_usage WHERE task_id='task-rerank' AND purpose='rerank'")?.n)).toBe(1);

    // 3. Reranker failure -> preserves original RRF order and records 'rerank' in degraded
    fake.state.rerankStatus = 503;
    const failed = await findMemories(
      { store, retrieval: memory.retrieval, personal: memory.personal },
      { kind: 'bot', botId: botA, audience: 'private' },
      '部署步骤',
    );
    expect(failed.reranked).toBe(false);
    expect(failed.degraded).toContain('rerank');
    expect(failed.hits[0]?.id).toBe(imported.documents[0]);

    // 4. Reranker timeout (> 3 s) -> preserves original RRF order and records 'rerank' in degraded
    fake.state.rerankStatus = 200;
    fake.state.rerankDelay = 3_500;
    const timedOut = await findMemories(
      { store, retrieval: memory.retrieval, personal: memory.personal },
      { kind: 'bot', botId: botA, audience: 'private' },
      '部署流程',
    );
    expect(timedOut.reranked).toBe(false);
    expect(timedOut.degraded).toContain('rerank');
    expect(timedOut.hits[0]?.id).toBe(imported.documents[0]);
    fake.state.rerankDelay = 0;

    // 5. Partial rerank scores -> scored items first, unscored items kept at the end in original order
    const rerankSpy = vi.spyOn(memory.retrieval, 'scoreRerank').mockResolvedValueOnce({ scores: [undefined, 0.1] });
    try {
      const partial = await findMemories(
        { store, retrieval: memory.retrieval, personal: memory.personal },
        { kind: 'bot', botId: botA, audience: 'private' },
        '部署步骤 预演',
      );
      expect(partial.reranked).toBe(true);
      expect(partial.hits.map((h) => h.id)).toEqual([imported.documents[1], imported.documents[0]]);
      expect(partial.hits[0]?.stages).toContain('rerank');
      expect(partial.hits[1]?.stages).not.toContain('rerank');
    } finally {
      rerankSpy.mockRestore();
    }
  }, 60_000);

  it('never sends secrets to the reranker: skips secret queries, degrades secret-body candidates to title-only, omits secret-title candidates without shifting scores', async () => {
    const { app, botA } = await fixture();
    const fake = await startFakeRetrieval();
    cleanups.push(() => fake.close());
    const { store, memory } = app.runtime;
    const cfg = memory.retrieval.config;
    await cfg.save({ kind: 'rerank', format: 'cohere', baseUrl: fake.origin, model: 'fake-rerank', enabled: true, version: cfg.view().rerank.version });

    // Create three workspace docs, then inject secrets into doc1's title and doc2's tail body (past 512 tokens)
    const doc1 = memory.write(botA, { scope: 'workspace', title: '玄武认证凭证说明', content: '玄武认证凭证配置' });
    const doc2 = memory.write(botA, { scope: 'workspace', title: '玄武服务手册', content: '玄武服务初始正文' });
    const doc3 = memory.write(botA, { scope: 'workspace', title: '玄武发布指南', content: '玄武完全正常的说明正文' });
    const doc1Id = String(doc1.documentId), doc2Id = String(doc2.documentId), doc3Id = String(doc3.documentId);
    const titleSecret = 'sk-proj-111111111111111111111111';
    const bodySecret = 'sk-proj-222222222222222222222222';
    store.run('UPDATE memory_documents SET title=? WHERE id=?', `玄武玄武认证 ${titleSecret}`, doc1Id);
    store.run(
      'UPDATE memory_content SET content=? WHERE document_id=?',
      `玄武服务正文开头。\n${'普通说明段落。'.repeat(260)}\ntoken=${bodySecret}`,
      doc2Id,
    );

    // 1. Query itself looks secret -> skip rerank completely, preserve original order, do NOT mark degraded
    const secretQueryRes = await findMemories(
      { store, retrieval: memory.retrieval, personal: memory.personal },
      { kind: 'bot', botId: botA, audience: 'private' },
      `玄武 ${titleSecret}`,
    );
    expect(secretQueryRes.reranked).toBe(false);
    expect(secretQueryRes.degraded).not.toContain('rerank');
    expect(fake.count('/rerank')).toBe(0);
    expect(secretQueryRes.hits.length).toBeGreaterThan(0);

    // 2. Normal query -> doc1 (secret title) omitted, doc2 (secret past 512 tokens) sent as title-only, doc3 sent in full; scores align
    fake.state.scores = (_query, docs) => docs.map((doc) => (doc.includes('玄武完全正常的说明正文') ? 0.95 : 0.4));
    const safeRes = await findMemories(
      { store, retrieval: memory.retrieval, personal: memory.personal },
      { kind: 'bot', botId: botA, audience: 'private' },
      '玄武',
    );
    expect(safeRes.reranked).toBe(true);
    expect(safeRes.degraded).not.toContain('rerank');
    expect(fake.count('/rerank')).toBe(1);

    const rerankReq = fake.requests.find((r) => r.path === '/rerank')!;
    const sentDocs = rerankReq.body.documents as string[];
    expect(JSON.stringify(rerankReq.body)).not.toContain('sk-proj-');
    expect(sentDocs).toHaveLength(2);
    expect(sentDocs).toContain('玄武服务手册');
    expect(sentDocs.some((d) => d.includes('玄武服务正文开头'))).toBe(false);
    expect(sentDocs.some((d) => d.includes('玄武完全正常的说明正文'))).toBe(true);

    // doc3 gets 0.95 (#1), doc2 gets 0.40 (#2), omitted doc1 stays at the end (#3, without 'rerank' stage)
    expect(safeRes.hits.map((h) => h.id)).toEqual([doc3Id, doc2Id, doc1Id]);
    expect(safeRes.hits[0]).toMatchObject({ id: doc3Id, score: 0.95 });
    expect(safeRes.hits[0]?.stages).toContain('rerank');
    expect(safeRes.hits[1]).toMatchObject({ id: doc2Id, score: 0.4 });
    expect(safeRes.hits[1]?.stages).toContain('rerank');
    expect(safeRes.hits[2]?.stages).not.toContain('rerank');
  }, 60_000);

  it('keeps matter_vectors hashes aligned when a matter page conclusion contains consecutive spaces', async () => {
    const { app } = await fixture();
    const { store, memory } = app.runtime;
    memory.retrieval.config.defaults = { embedding: { baseUrl: 'http://localhost', model: 'fixture-space' } };
    vi.stubGlobal('fetch', async (_url: string, init: RequestInit) => {
      const input: string[] = JSON.parse(String(init.body)).input;
      return Response.json({ data: input.map(() => ({ embedding: [1, 0] })) });
    });
    const imported = importMatters(store, {
      projectKey: 'nex_bot',
      coveredUntil: 0,
      pages: [{
        slug: 'spaced-conclusion',
        title: '空白对齐事项',
        aliases: ['空格别名'],
        conclusion: '使用  副本  演练  迁移',
        body: '正文详情',
        ongoing: false,
        open: '',
        turns: [],
        absorbed: [],
        concludedAt: now(),
      }],
    });
    await embedMatterPages(memory.retrieval, () => true);
    // Keep only piece 0 (joint) and piece 3 (conclusion) so piece 0's spaced conclusion hash is exercised.
    store.run('DELETE FROM matter_vectors WHERE document_id=? AND piece IN (1, 2)', imported.documents[0]);
    const withJoint = await findMemories(
      { store, retrieval: memory.retrieval, personal: memory.personal },
      { kind: 'agent', scope: { key: 'nex_bot', others: true }, sessionKey: 'space-hash' },
      'completely-unrelated-query',
    );
    expect(withJoint.vector).toBe(true);
    expect(withJoint.hits[0]).toMatchObject({
      id: imported.documents[0],
      conclusion: '使用 副本 演练 迁移',
      stages: ['vector', 'best'],
    });
    // Also drop piece 0 so ONLY piece 3 (raw spaced conclusion) remains — proving piece 3 itself matches without backfill.
    store.run('DELETE FROM matter_vectors WHERE document_id=? AND piece=0', imported.documents[0]);
    const conclusionOnly = await findMemories(
      { store, retrieval: memory.retrieval, personal: memory.personal },
      { kind: 'agent', scope: { key: 'nex_bot', others: true }, sessionKey: 'space-hash-3' },
      'completely-unrelated-query',
    );
    expect(conclusionOnly.vector).toBe(true);
    expect(conclusionOnly.hits[0]).toMatchObject({
      id: imported.documents[0],
      stages: ['best'],
    });
  }, 60_000);

  it('extracts clean single-line conclusions <= 120 chars stripped of Markdown', () => {
    expect(firstSentenceConclusion('# 标题\n\n- **重点**：保留 `sqlite` 副本。第二句不要。', '标题')).toBe('重点：保留 sqlite 副本。');
    expect(firstSentenceConclusion('字'.repeat(200))).toHaveLength(120);
  });
});

describe('unified memory commands — Bot forwarding, note mutations, and wrong-ref checks', () => {
  it('forwards memory.find/open/source/save/delete to legacy actions in tool_calls and rejects mismatched ref types', async () => {
    const { app, chat, botA } = await fixture();
    const { store, memory, episodes } = app.runtime;
    const msg = publishMsg(app, botA, '统一命令原话内容');
    const memId = putMemory(app, botA, '统一命令自动记忆', '自动记忆首句结论。详细说明。', [msg.messageId], 'fact');
    const epId = episodes.save({
      botId: botA,
      conversationId: msg.conversationId,
      firstEntry: 'e1',
      lastEntry: 'e2',
      startedAt: now() - 1000,
      endedAt: now(),
      archive: { title: '统一命令档案', brief: '档案要点。', topics: [], decisions: [], operations: [], openItems: [], refs: [] },
    });
    const imported = importMatters(store, {
      projectKey: 'nex_bot',
      coveredUntil: 0,
      pages: [{
        slug: 'cmd-matter', title: '统一命令项目事项', aliases: ['统一命令'], conclusion: '项目事项结论', body: '事项正文细节',
        ongoing: false, open: '', turns: [], absorbed: [], concludedAt: now(),
      }],
    });
    const matterId = imported.documents[0]!;
    const doc = memory.write(botA, { scope: 'bot', title: '统一命令文档', content: '旧文档正文' });
    const docId = String(doc.documentId);
    const origHistory = app.runtime.historySearch;
    app.runtime.historySearch = (botId, query, page, audience) => {
      if (query === 'entry:ent-cmd') {
        const offset = page?.offset ?? 0, limit = page?.limit ?? 40;
        return [{ id: 'ent-cmd', content: '运行原文内容'.slice(offset, offset + limit), offset, nextOffset: null }];
      }
      return origHistory ? origHistory(botId, query, page, audience) : [];
    };

    // Wrong-type ref hints
    expect(() => normalizeMemoryAction({ action: 'memory.find', query: `memory:${docId}` })).toThrow('memory.open');
    expect(() => normalizeMemoryAction({ action: 'memory.find', query: `episode:${epId}` })).toThrow('memory.open');
    expect(() => normalizeMemoryAction({ action: 'memory.find', query: `message:${msg.messageId}` })).toThrow('memory.source');
    expect(() => normalizeMemoryAction({ action: 'memory.find', query: 'entry:ent-cmd' })).toThrow('memory.source');
    expect(() => normalizeMemoryAction({ action: 'memory.open', ref: `message:${msg.messageId}` })).toThrow('memory.source');
    expect(() => normalizeMemoryAction({ action: 'memory.open', ref: 'entry:ent-cmd' })).toThrow('memory.source');
    expect(() => normalizeMemoryAction({ action: 'memory.open', ref: 'project:nex_bot 统一命令' })).toThrow('memory.find');
    expect(() => normalizeMemoryAction({ action: 'memory.source', ref: `memory:${docId}` })).toThrow('memory.open');
    expect(() => normalizeMemoryAction({ action: 'memory.source', ref: `episode:${epId}` })).toThrow('memory.open');
    expect(() => normalizeMemoryAction({ action: 'memory.source', ref: '普通问题' })).toThrow('message:<id> 或 entry:<id>');
    expect(() => normalizeMemoryAction({ action: 'memory.save', title: '改档案', content: 'x', ref: `episode:${epId}` })).toThrow('对话档案不支持修改');
    expect(() => normalizeMemoryAction({ action: 'memory.delete', ref: `episode:${epId}` })).toThrow('对话档案不支持删除');
    expect(() => evaluateTool(store, botA, { action: 'memory.save', title: '改自动记忆', content: '新内容', ref: `memory:${memId}` })).toThrow('memory.delete');

    // Review fixes: memory.find and memory.open silently ignore offset/limit, memory.source still blocks message: pagination,
    // and working notes (scope='context') are unaffected by documentId target validation.
    expect(normalizeMemoryAction({ action: 'memory.find', query: '统一命令', limit: 10, offset: 0 })).toEqual({ action: 'memory.search', query: '统一命令' });
    expect(normalizeMemoryAction({ action: 'memory.open', ref: `memory:${docId}`, limit: 50, offset: 0 })).toEqual({ action: 'memory.read', documentId: `memory:${docId}` });
    expect(() => normalizeMemoryAction({ action: 'memory.source', ref: `message:${msg.messageId}`, limit: 10 })).toThrow('分页仅支持 entry:<id> 原文查询');
    expect(() => evaluateTool(store, botA, { action: 'memory.write', scope: 'context', changes: [{ op: 'add', kind: 'fact', text: '当前进展' }], documentId: 'nonexistent-doc' })).not.toThrow();

    // Real turn exercising all 5 unified actions (including limit/offset passed to find/open)
    chat.scripts.push(
      { action: 'memory.find', args: { query: '统一命令', limit: 10, offset: 0 } },
      { action: 'memory.find', args: { query: '统一命令', project: 'nex_bot' } },
      { action: 'memory.open', args: { ref: `memory:${memId}`, limit: 100 } },
      { action: 'memory.open', args: { ref: docId } },
      { action: 'memory.open', args: { ref: `episode:${epId}` } },
      { action: 'memory.source', args: { ref: `message:${msg.messageId}` } },
      { action: 'memory.source', args: { ref: 'entry:ent-cmd', offset: 0, limit: 20 } },
      { action: 'memory.save', args: { title: '新建统一记忆', content: '通过 memory.save 写入', scope: 'bot' } },
      { action: 'memory.save', args: { title: '统一命令文档', content: '更新后的文档正文', ref: `memory:${docId}`, expectedVersion: 1 } },
      '全部完成',
    );
    const taskId = await runTurn(app, botA, '测试统一记忆动作');
    const calls = store.all("SELECT tool_name, arguments_json, result_json, status FROM tool_calls WHERE task_id=? AND tool_name LIKE 'memory.%' ORDER BY created_at, rowid", taskId);
    expect(calls.every((c) => c.status === 'succeeded')).toBe(true);
    // Stored under existing legacy action names for downstream retention/references/approvals
    expect(calls.map((c) => c.tool_name)).toEqual([
      'memory.search',
      'memory.search',
      'memory.read',
      'memory.read',
      'memory.read',
      'memory.search',
      'memory.search',
      'memory.write',
      'memory.write',
    ]);
    const findRes = JSON.parse(String(calls[0]!.result_json)) as { hits: Array<{ ref: string }>; hint: string };
    expect(findRes.hint).toBe(BOT_FIND_HINT);
    expect(findRes.hits.map((h) => h.ref)).toEqual(expect.arrayContaining([`memory:${matterId}`, `memory:${memId}`]));
    const projRes = JSON.parse(String(calls[1]!.result_json)) as { project: { items: Array<{ ref?: string }> } };
    expect(projRes.project.items).toMatchObject([expect.objectContaining({ ref: `memory:${matterId}` })]);
    expect(JSON.parse(String(calls[2]!.result_json))).toMatchObject({ id: memId, content: '自动记忆首句结论。详细说明。' });
    expect(JSON.parse(String(calls[3]!.result_json))).toMatchObject({ id: docId, content: '旧文档正文' });
    expect(JSON.parse(String(calls[4]!.result_json))).toMatchObject({ id: epId, ref: `episode:${epId}` });
    expect(JSON.parse(String(calls[5]!.result_json))).toMatchObject({ messages: [expect.objectContaining({ id: msg.messageId, content: '统一命令原话内容' })] });
    expect(JSON.parse(String(calls[6]!.result_json))).toMatchObject({ messages: [expect.objectContaining({ id: 'ent-cmd' })] });
    expect(memory.read(botA, docId)).toMatchObject({ version: 2, content: '更新后的文档正文' });

    // Downstream taskReferences works seamlessly through forwarded legacy tool names
    const refs = taskReferences(calls);
    expect(refs?.items.length).toBeGreaterThan(0);
  }, 60_000);

  it('supports editing (with supersede), deleting, and purging workspace notes via Bot while enforcing owner-in-NexBot and bot-scope isolation', async () => {
    const { app, chat, botA, botB } = await fixture();
    const { store, memory } = app.runtime;
    const sharedNote = memory.unified.createSync({ scope: 'workspace', title: '部署约定笔记', content: '旧约定：周五发布' }).item;
    const ownBotNote = memory.unified.createSync({ scope: 'bot', botId: botA, title: '星辰私有笔记', content: '星辰自己的笔记' }).item;
    const otherBotNote = memory.unified.createSync({ scope: 'bot', botId: botB, title: '远航机密笔记标题', content: '远航私密内容' }).item;
    const purgeNote = memory.unified.createSync({ scope: 'workspace', title: '待彻底清理笔记', content: '敏感临时记录正文' }).item;

    // 1. Another bot's private note cannot be edited, deleted, or purged (and title is never leaked)
    for (const bad of [
      { action: 'memory.save', title: '篡改', content: '篡改内容', ref: `memory:${otherBotNote.id}` },
      { action: 'memory.delete', ref: `memory:${otherBotNote.id}` },
      { action: 'memory.delete', ref: `memory:${otherBotNote.id}`, purge: true },
    ]) {
      let caught = '';
      try { evaluateTool(store, botA, bad); } catch (e) { caught = e instanceof Error ? e.message : String(e); }
      expect(caught).toContain('不能在这里');
      expect(caught).not.toContain('远航机密笔记标题');
    }

    // 2. Standard-mode approval check for purge (both note and doc forward to memory.forget)
    store.run("UPDATE agent_approval_settings SET mode='standard' WHERE bot_id=?", botA);
    expect(evaluateTool(store, botA, { action: 'memory.delete', ref: `memory:${purgeNote.id}`, purge: true }).approvalRequired).toBe(true);
    expect(evaluateTool(store, botA, { action: 'memory.delete', ref: `memory:${purgeNote.id}` }).approvalRequired).toBe(false);
    store.run("UPDATE agent_approval_settings SET mode='full' WHERE bot_id=?", botA);

    // 3. Private NexBot chat: edit shared note (supersede), edit own bot note, soft-delete, and purge
    chat.scripts.push(
      { action: 'memory.save', args: { title: '部署约定笔记', content: '新约定：周四发布', ref: `memory:${sharedNote.id}`, expectedVersion: 1 } },
      { action: 'memory.delete', args: { ref: `memory:${ownBotNote.id}` } },
      { action: 'memory.delete', args: { ref: `memory:${purgeNote.id}`, purge: true } },
      '笔记处理完成',
    );
    const taskId = await runTurn(app, botA, '更新并清理笔记');
    const calls = store.all("SELECT tool_name, result_json, status FROM tool_calls WHERE task_id=? AND tool_name LIKE 'memory.%' ORDER BY created_at, rowid", taskId);
    expect(calls.every((c) => c.status === 'succeeded')).toBe(true);
    expect(calls.map((c) => c.tool_name)).toEqual(['memory.write', 'memory.delete', 'memory.forget']);

    // Shared note was superseded (old row keeps supersede link, new row is active)
    const oldShared = store.get('SELECT status, superseded_by FROM workspace_memories WHERE id=?', sharedNote.id)!;
    expect(oldShared.status).toBe('superseded');
    expect(oldShared.superseded_by).toBeTruthy();
    const replaced = store.get('SELECT content, status FROM workspace_memories WHERE id=?', oldShared.superseded_by)!;
    expect(replaced).toMatchObject({ status: 'active', content: '新约定：周四发布' });

    // Own bot note soft-deleted; purge note redacted cleanly
    expect(store.get('SELECT status FROM workspace_memories WHERE id=?', ownBotNote.id)?.status).toBe('deleted');
    const purgedRow = store.get('SELECT status, title, content FROM workspace_memories WHERE id=?', purgeNote.id)!;
    expect(purgedRow).toMatchObject({ status: 'deleted', title: '[已遗忘]', content: '' });

    // 4. Reject note edit / delete / purge in group chat (public), external channel, and routine
    const guardedNote = memory.unified.createSync({ scope: 'workspace', title: '受保护笔记', content: '原始正文' }).item;
    const attempts = [
      { action: 'memory.save', args: { title: '受保护笔记', content: '试图修改', ref: `memory:${guardedNote.id}` } },
      { action: 'memory.delete', args: { ref: `memory:${guardedNote.id}` } },
      { action: 'memory.delete', args: { ref: `memory:${guardedNote.id}`, purge: true } },
    ];

    // 4a. Group chat (public)
    chat.scripts.push(...attempts, '群聊被拒');
    await runTurn(app, botA, '群里改笔记', 'public', { appId: 'cli_a', chatId: 'oc_g1' });
    expect(store.get('SELECT status, content FROM workspace_memories WHERE id=?', guardedNote.id)).toMatchObject({ status: 'active', content: '原始正文' });

    // 4b. External channel
    app.runtime.externalChannel = () => 'feishu';
    try {
      chat.scripts.push(...attempts, '外部渠道被拒');
      await runTurn(app, botA, '飞书改笔记');
    } finally {
      app.runtime.externalChannel = undefined;
    }
    expect(store.get('SELECT status, content FROM workspace_memories WHERE id=?', guardedNote.id)).toMatchObject({ status: 'active', content: '原始正文' });

    // 4c. Routine task
    chat.scripts.push(...attempts, '例行任务被拒');
    const origKick = app.runtime.kick;
    app.runtime.kick = () => {};
    let routineTaskId = '';
    try {
      const sent = app.agents.send(botA, '定时改笔记', `routine-${id()}`);
      routineTaskId = String(sent.taskId);
      store.run("UPDATE agent_task_links SET origin='routine' WHERE task_id=?", routineTaskId);
    } finally {
      app.runtime.kick = origKick;
    }
    app.runtime.kick(routineTaskId);
    const deadline = Date.now() + 25_000;
    while (store.get('SELECT status FROM tasks WHERE id=?', routineTaskId)?.status !== 'succeeded') {
      if (Date.now() > deadline) throw new Error('Routine fixture timeout');
      await new Promise((resolve) => setTimeout(resolve, 25));
    }
    expect(store.get('SELECT status, content FROM workspace_memories WHERE id=?', guardedNote.id)).toMatchObject({ status: 'active', content: '原始正文' });
    expect(JSON.stringify(chat.requests)).toContain('只接受用户在 NexBot 里发消息提出的要求');
  }, 60_000);
});

describe('unified memory commands — External Bot nex_find & nex_memory_save', () => {
  async function pairExternalBot(app: App) {
    const ownerHeaders = { Authorization: 'Bearer synthetic-token', 'Content-Type': 'application/json' };
    const startRes = await fetch(`${app.origin}/api/external-bots/pair/start`, {
      method: 'POST',
      headers: ownerHeaders,
      body: JSON.stringify({ platform: 'muse', name: '外部测试助手' }),
    });
    expect(startRes.status).toBe(200);
    const { code } = (await startRes.json()) as { code: string };
    const pairRes = await fetch(`${app.origin}/api/ext/v1/pair`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ code, platform: 'muse', name: '外部测试助手' }),
    });
    expect(pairRes.status).toBe(200);
    const paired = (await pairRes.json()) as { botId: string; token: string };
    const extHeaders = { Authorization: `Bearer ${paired.token}`, 'Content-Type': 'application/json' };
    const callMcp = async (method: string, params: Record<string, unknown> = {}) => {
      const res = await fetch(`${app.origin}/api/ext/v1/mcp`, {
        method: 'POST',
        headers: extHeaders,
        body: JSON.stringify({ jsonrpc: '2.0', id: id(), method, params }),
      });
      expect(res.status).toBe(200);
      return (await res.json()) as { result?: { isError?: boolean; tools?: Array<{ name: string }>; content?: Array<{ text?: string }> } };
    };
    return { paired, extHeaders, callMcp };
  }

  it('finds and opens only normal workspace/project notes and workspace KB pages (max 5, summary-only), blocks restricted/bot/automatic/source items, and keeps legacy MCP & HTTP intact', async () => {
    const { app, botA } = await fixture();
    const { store, memory, episodes } = app.runtime;
    const { extHeaders, callMcp } = await pairExternalBot(app);

    // Seed normal notes (>5 to test cap), a workspace KB doc, a restricted note, a bot note, a bot doc, an automatic memory, and an episode
    const normalNotes = Array.from({ length: 6 }, (_, i) =>
      memory.unified.createSync({
        scope: i === 0 ? 'project' : 'workspace',
        projectKey: i === 0 ? 'nex_bot' : null,
        title: `海豚架构规范 ${i}`,
        content: `海豚规范第 ${i} 条核心结论。海豚正文绝不应出现在摘要里_${i}。`,
      }).item,
    );
    const kbDoc = memory.write(botA, {
      scope: 'workspace',
      title: '海豚知识库手册',
      content: '海豚知识库第一句结论。海豚知识库正文细节。',
    });
    const kbDocId = String(kbDoc.documentId);
    const restrictedNote = memory.unified.createSync({
      scope: 'workspace',
      title: '海豚体检诊断记录',
      content: '海豚血糖与病历指标敏感详情',
    }).item;
    store.run("UPDATE workspace_memories SET sensitivity='restricted' WHERE id=?", restrictedNote.id);
    const botNote = memory.unified.createSync({
      scope: 'bot',
      botId: botA,
      title: '海豚助手私有笔记',
      content: '海豚私有笔记内容',
    }).item;
    const botDoc = memory.write(botA, {
      scope: 'bot',
      title: '海豚助手私有文档',
      content: '海豚私有文档正文',
    });
    const botDocId = String(botDoc.documentId);
    const msg = publishMsg(app, botA, '海豚聊天原话机密');
    const autoMemId = putMemory(app, botA, '海豚自动记忆标题', '海豚自动记忆内容', [msg.messageId], 'fact');
    const epId = episodes.save({
      botId: botA,
      conversationId: msg.conversationId,
      firstEntry: 'e1',
      lastEntry: 'e2',
      startedAt: now() - 1000,
      endedAt: now(),
      archive: { title: '海豚对话档案', brief: '海豚档案摘要。', topics: [], decisions: [], operations: [], openItems: [], refs: [] },
    });

    // 1. MCP tools/list exposes nex_find & nex_memory_save, keeps legacy tools, and has NO delete tool
    const listed = await callMcp('tools/list');
    const toolNames = (listed.result?.tools ?? []).map((t) => t.name);
    expect(toolNames).toContain('nex_find');
    expect(toolNames).toContain('nex_memory_save');
    expect(toolNames).toContain('nex_memory_recall');
    expect(toolNames).toContain('nex_memory_create');
    expect(toolNames).not.toContain('nex_memory_delete');

    // 2. nex_find(query) returns <= 5 summary-only hits (no body), excludes restricted/bot/automatic/episode
    const findRes = await callMcp('tools/call', { name: 'nex_find', arguments: { query: '海豚' } });
    expect(findRes.result?.isError).not.toBe(true);
    const parsedFind = JSON.parse(findRes.result!.content![0]!.text!) as { hits: Array<{ ref: string; title: string; date: string; source: string; conclusion: string }>; hint: string };
    expect(parsedFind.hits).toHaveLength(5);
    expect(parsedFind.hint).toBe(EXTERNAL_FIND_HINT);
    const rawText = findRes.result!.content![0]!.text!;
    expect(rawText).not.toContain('海豚正文绝不应出现在摘要里');
    expect(rawText).not.toContain('海豚体检诊断记录');
    expect(rawText).not.toContain('海豚助手私有笔记');
    expect(rawText).not.toContain('海豚助手私有文档');
    expect(rawText).not.toContain('海豚自动记忆标题');
    expect(rawText).not.toContain('海豚对话档案');

    // 3. nex_find(open) opens normal note & workspace KB page
    const openNote = await callMcp('tools/call', { name: 'nex_find', arguments: { open: `memory:${normalNotes[0]!.id}` } });
    expect(openNote.result?.isError).not.toBe(true);
    expect(JSON.parse(openNote.result!.content![0]!.text!)).toMatchObject({
      id: normalNotes[0]!.id,
      ref: `memory:${normalNotes[0]!.id}`,
      content: normalNotes[0]!.content,
      source: '笔记',
    });
    const openKb = await callMcp('tools/call', { name: 'nex_find', arguments: { open: kbDocId } });
    expect(openKb.result?.isError).not.toBe(true);
    expect(JSON.parse(openKb.result!.content![0]!.text!)).toMatchObject({
      id: kbDocId,
      ref: `memory:${kbDocId}`,
      content: '海豚知识库第一句结论。海豚知识库正文细节。',
      source: '知识库',
    });

    // 4. nex_find blocks restricted note, bot note, bot doc, automatic memory, episode, and original message/entry/cli/source
    for (const [args, forbiddenTitle] of [
      [{ open: `memory:${restrictedNote.id}` }, '海豚体检诊断记录'],
      [{ open: `memory:${botNote.id}` }, '海豚助手私有笔记'],
      [{ open: `memory:${botDocId}` }, '海豚助手私有文档'],
      [{ open: `memory:${autoMemId}` }, '海豚自动记忆标题'],
      [{ open: `episode:${epId}` }, '海豚对话档案'],
      [{ open: `message:${msg.messageId}` }, '海豚聊天原话机密'],
      [{ open: 'entry:ent-1' }, ''],
      [{ open: 'cli:sess:t1' }, ''],
      [{ source: `message:${msg.messageId}` }, '海豚聊天原话机密'],
      [{ query: '海豚', open: `memory:${normalNotes[0]!.id}` }, ''],
      [{}, ''],
    ] as Array<[Record<string, unknown>, string]>) {
      const denied = await callMcp('tools/call', { name: 'nex_find', arguments: args });
      expect(denied.result?.isError).toBe(true);
      if (forbiddenTitle) {
        expect(denied.result?.content?.[0]?.text ?? '').not.toContain(forbiddenTitle);
      }
    }

    // 5. nex_memory_save creates new note, updates/supersedes normal note with memory: prefix, and refuses restricted/bot notes
    const created = await callMcp('tools/call', {
      name: 'nex_memory_save',
      arguments: { title: '外部保存规则', text: '外部助手记录的普通规则', scope: 'workspace', kind: 'rule' },
    });
    expect(created.result?.isError).not.toBe(true);
    const createdId = (JSON.parse(created.result!.content![0]!.text!) as { item: { id: string } }).item.id;
    const superseded = await callMcp('tools/call', {
      name: 'nex_memory_save',
      arguments: { id: `memory:${createdId}`, text: '外部助手改正后的规则', supersede: true },
    });
    expect(superseded.result?.isError).not.toBe(true);
    expect(JSON.parse(superseded.result!.content![0]!.text!)).toMatchObject({ supersededId: createdId });

    const editRestricted = await callMcp('tools/call', {
      name: 'nex_memory_save',
      arguments: { id: `memory:${restrictedNote.id}`, text: '试图篡改受限笔记' },
    });
    expect(editRestricted.result?.isError).toBe(true);
    const editBotNote = await callMcp('tools/call', {
      name: 'nex_memory_save',
      arguments: { id: `memory:${botNote.id}`, text: '试图篡改助手私有笔记' },
    });
    expect(editBotNote.result?.isError).toBe(true);

    // 6. Legacy MCP tools & HTTP endpoints keep their existing behavior, and /connect/api.md documents new & old
    const legacyRecall = await callMcp('tools/call', { name: 'nex_memory_recall', arguments: { query: '海豚架构规范', includeKb: true } });
    expect(legacyRecall.result?.isError).not.toBe(true);
    const legacyHttp = await fetch(`${app.origin}/api/ext/v1/memory/recall?q=${encodeURIComponent('海豚架构规范')}&includeKb=1`, { headers: extHeaders });
    expect(legacyHttp.status).toBe(200);
    const guideRes = await fetch(`${app.origin}/connect/api.md`);
    expect(guideRes.status).toBe(200);
    const guideText = await guideRes.text();
    expect(guideText).toContain('nex_find');
    expect(guideText).toContain('nex_memory_save');
    expect(guideText).toContain('/api/ext/v1/memory/recall');
  }, 60_000);
});
