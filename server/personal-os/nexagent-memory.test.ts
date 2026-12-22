import { mkdtempSync, rmSync } from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { randomBytes } from 'node:crypto';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createPersonalApp } from './index.ts';
import { startFakePersonalMemory } from './testing/fake-personal-memory.ts';
import { BudgetSpent, MEMORY_DAILY_BUDGET_UNLIMITED, memoryUsage } from './assistant-model.ts';
import { NEXAGENT_INTERVAL_MS, NexAgentMemory, nexagentDocument, projectOf } from './nexagent-memory.ts';
import { embeddingHash, sourceRow, storeVector } from './retrieval-index.ts';
import type { TurnDigest } from '../../shared/cli-timeline.ts';

// Memory v2, the user's decision 3 (docs/plans/memory-v2.md section 8): decisions made in NexAgent coding sessions become a
// shared memory document per project, found by every assistant in private chats.

type App = Awaited<ReturnType<typeof createPersonalApp>>;
interface Fixture { root: string; app: App; chat: Awaited<ReturnType<typeof startFakePersonalMemory>>; bot: string }
const fixtures: Fixture[] = [];
async function fixture(): Promise<Fixture> {
  const root = mkdtempSync(path.join(os.tmpdir(), 'nex-nexagent-')), chat = await startFakePersonalMemory();
  const app = await createPersonalApp({ dir: root, key: randomBytes(32), token: 'synthetic-token', identity: false, memoryRuntime: false, hostDevice: false });
  app.store.saveConfig({ provider: 'openai', endpoint: chat.origin + '/v1', model: 'fixture-chat', apiKey: 'synthetic-only', contextWindow: 64000, maxOutputTokens: 4096 });
  clearInterval(app.runtime.memory.personal.timer);
  const bot = app.store.createBot('合成助手');
  const result = { root, app, chat, bot }; fixtures.push(result); return result;
}
afterEach(async () => {
  for (const { app, chat, root } of fixtures.splice(0)) {
    await app.close(); await chat.close();
    if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith('nex-nexagent-')) throw new Error('Unsafe cleanup');
    rmSync(root, { recursive: true, force: true });
  }
});
const calls = (chat: Fixture['chat']) => chat.requests.filter((request) => !request.stream && String((request.messages as Array<{ content: string }>)[0]?.content ?? '').includes('从编码会话的轮次里提取')).length;
function enable(app: App, bot: string) {
  const settings = app.runtime.memory.personal.settings(bot);
  app.runtime.memory.personal.save(bot, { version: settings.version, enabled: true, model: 'fixture-memory', dailyBudget: 100000 });
}
/** A NexAgent session in `cwd` with ended turns whose user prompts are given. */
function session(app: App, key: string, cwd: string, title: string, prompts: string[], hidden = 0, start = Date.now()) {
  app.store.run('INSERT INTO cli_agent_sessions(key,device_id,engine,native_id,config_dir,cwd,title,state,last_activity_at,hidden,first_seen_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)', key, 'device-1', 'claude', key, 'c', cwd, title, 'idle', start, hidden, start, start);
  prompts.forEach((prompt, index) => {
    const at = start + index * 1000;
    const digest: TurnDigest = { turnId: `${key}-t${index}`, startedAt: at - 500, endedAt: at, outcome: 'end', prompt, reply: '好的，已记下。', plan: { done: [], doing: null, completed: 0, total: 0 }, events: [], tools: [] };
    app.store.run('INSERT INTO cli_agent_turns(session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at) VALUES(?,?,?,?,?,?,?)', key, digest.turnId, at - 500, at, 'end', app.store.encrypt(JSON.stringify(digest)), at);
  });
}
const documentOf = (app: App, project: string) => app.store.get("SELECT d.title,d.scope,d.status,c.content FROM memory_documents d JOIN memory_content c ON c.document_id=d.id WHERE d.id=?", nexagentDocument(project));

describe('NexAgent decisions', () => {
  it('names the project of a session, also from a worktree of it', () => {
    expect(projectOf('D:\\ProgrammingProjects\\nex_bot')).toBe('nex_bot');
    expect(projectOf('D:/ProgrammingProjects/nex_bot/.claude/worktrees/memory-v2')).toBe('nex_bot');
    expect(projectOf('D:/ProgrammingProjects/.nexbot-worktrees/nex_bot/nexagent-g86nx4')).toBe('nex_bot');
    expect(projectOf('C:/Users/me/.codex/worktrees/4e67/nex_bot')).toBe('nex_bot');
    expect(projectOf('/Users/me/Projects/nex_stock/')).toBe('nex_stock');
  });

  it('keeps the user\'s decisions per project in a shared document, skips requests, hidden sessions and secrets, and reads each turn once', async () => {
    const { app, chat, bot } = await fixture();
    const nexagent = new NexAgentMemory(app.store, app.runtime.memory);
    // Memory off: nothing is read.
    session(app, 's1', 'D:/ProgrammingProjects/nex_bot/.claude/worktrees/memory-v2', '记忆 v2', ['以后发版前先在备份副本上预演迁移', '帮我修一下这个测试', '以后的 api_key: sk-abcdefghijklmnopqrstu 放这里']);
    session(app, 's2', '/Users/me/Projects/nex_stock', '行情服务', ['以后 PR 没有 CI 就直接合并并部署']);
    session(app, 's3', 'D:/ProgrammingProjects/nex_bot', '隐藏的会话', ['以后都用中文提交说明'], 1);
    const start = Date.now() + 1000;
    expect(await nexagent.process(undefined, start)).toBe(0);
    expect(calls(chat)).toBe(0);
    enable(app, bot);
    expect(await nexagent.process(undefined, start + NEXAGENT_INTERVAL_MS)).toBe(2);
    expect(calls(chat)).toBe(1);
    const bot1 = documentOf(app, 'nex_bot')!, stock = documentOf(app, 'nex_stock')!;
    expect(bot1).toMatchObject({ title: 'NexAgent 决定 · nex_bot', scope: 'workspace', status: 'active' });
    expect(String(bot1.content)).toContain('以后发版前先在备份副本上预演迁移（记忆 v2）');
    expect(String(bot1.content)).not.toContain('帮我修一下这个测试');
    expect(String(bot1.content)).not.toContain('sk-abcdefghijklmnopqrstu');
    expect(String(bot1.content)).not.toContain('中文提交说明');
    expect(String(stock.content)).toContain('以后 PR 没有 CI 就直接合并并部署');
    // Within ten minutes nothing is looked at; afterwards, with no new turn, no call is made.
    expect(await nexagent.process(undefined, start + NEXAGENT_INTERVAL_MS + 1000)).toBe(0);
    expect(await nexagent.process(undefined, start + 2 * NEXAGENT_INTERVAL_MS)).toBe(0);
    expect(calls(chat)).toBe(1);
    // A new turn adds its line to the same document; the same decision again adds nothing.
    session(app, 's4', 'D:/ProgrammingProjects/nex_bot', '发版', ['以后发版前先在备份副本上预演迁移', '以后 README 和主页一起更新'], 0, Date.now() + 5000);
    const generation = () => Number(app.store.get('SELECT privacy_epoch FROM sync_state WHERE id=1')!.privacy_epoch);
    const cursor = () => Number(app.store.get('SELECT max(seq) AS seq FROM sync_events')!.seq);
    const before = generation(), position = cursor();
    expect(await nexagent.process(undefined, start + 3 * NEXAGENT_INTERVAL_MS)).toBe(1);
    expect(generation()).toBe(before);
    expect(cursor()).toBeGreaterThan(position);
    const updated = String(documentOf(app, 'nex_bot')!.content);
    expect(updated.match(/预演迁移/g)).toHaveLength(1);
    expect(updated).toContain('以后 README 和主页一起更新（发版）');
    // Every assistant's search finds it in a private chat.
    const found = await app.runtime.memory.retrieval.retrieve(bot, '发版前预演迁移');
    expect(found.candidates.map((item) => item.ref)).toContain(`memory:${nexagentDocument('nex_bot')}`);
    const documentId = nexagentDocument('nex_bot');
    app.store.run("UPDATE memory_content SET content='已清理' WHERE document_id=?", documentId);
    expect(generation()).toBe(before + 1);
    app.runtime.memory.write(bot, { documentId, title: '手动改写', content: '手动内容', expectedVersion: 2, generatedBy: 'nexagent-decisions' });
    expect(generation()).toBe(before + 2);
    app.runtime.memory.remove(documentId, 3);
    expect(generation()).toBeGreaterThan(before + 2);
  }, 60000);

  it('does not announce an idle memory poll as a workspace change', async () => {
    const { app } = await fixture();
    const memory = app.runtime.memory.personal;
    const revision = () => app.stateBody({ id: app.store.session }, 'workspace', app.origin).sync.revision;
    const before = revision();
    await memory.flush();
    expect(revision()).toBe(before);
  });

  it('supersedes a project memory when the extraction model marks a newer user decision as a correction', async () => {
    const { app, chat, bot } = await fixture();
    const old = await app.runtime.memory.unified.create({
      scope: 'project',
      projectKey: 'nex_bot',
      kind: 'decision',
      title: '进行中颜色',
      content: '进行中状态使用亮绿色。',
    });
    chat.setOverride((body) => {
      const instruction = String((body.messages as Array<{ role: string; content: string }>).find((message) => message.role === 'system')?.content ?? '');
      if (!instruction.includes('从编码会话的轮次里提取')) return undefined;
      const input = JSON.parse(String((body.messages as Array<{ role: string; content: string }>).at(-1)?.content ?? '{}')) as { turns?: Array<{ ref: string }> };
      return {
        choices: [{ finish_reason: 'stop', message: { content: JSON.stringify({ items: [{
          ref: input.turns?.[0]?.ref,
          statement: '进行中状态使用黄色。',
          action: 'replace',
          replaces: [old.item.id],
        }] }) } }],
        usage: { prompt_tokens: 400, completion_tokens: 80, prompt_tokens_details: { cached_tokens: 0 } },
      };
    });
    enable(app, bot);
    session(app, 'replace-session', 'D:/ProgrammingProjects/nex_bot', '纠正记忆', ['进行中状态使用黄色。']);
    const start = Date.now() + 1000;
    const nexagent = new NexAgentMemory(app.store, app.runtime.memory);
    expect(await nexagent.process(undefined, start + NEXAGENT_INTERVAL_MS)).toBe(1);
    expect(app.runtime.memory.unified.get(old.item.id).status).toBe('superseded');
    const active = app.runtime.memory.unified.list({ projectKey: 'nex_bot', projectOnly: true, status: 'active' });
    expect(active.map((item) => item.content)).toContain('进行中状态使用黄色。');
    expect(String(app.store.get('SELECT content FROM memory_content WHERE document_id=?', nexagentDocument('nex_bot'))?.content ?? '')).not.toContain('亮绿色');
  }, 60000);

  it('runs without daily token cap while MEMORY_DAILY_BUDGET_UNLIMITED is enabled, still records usage, and treats BudgetSpent as non-failure backoff', async () => {
    const { app, chat, bot } = await fixture();
    expect(MEMORY_DAILY_BUDGET_UNLIMITED).toBe(true);
    enable(app, bot);
    const nowAt = Date.now();
    // Preload heavy usage on both library-compose and nexagent-decisions (far above former 100k / 400k limits).
    app.store.run(
      'INSERT INTO assistant_usage(id,bot_id,purpose,model,status,reserved_tokens,input_tokens,output_tokens,created_at) VALUES(?,?,?,?,?,?,?,?,?)',
      'lib-spent', bot, 'library-compose', 'fixture-memory', 'succeeded', 100_000, 90_000, 10_000, nowAt,
    );
    app.store.run(
      'INSERT INTO assistant_usage(id,bot_id,purpose,model,status,reserved_tokens,input_tokens,output_tokens,created_at) VALUES(?,?,?,?,?,?,?,?,?)',
      'na-spent', bot, 'nexagent-decisions', 'fixture-chat', 'succeeded', 500_000, 450_000, 50_000, nowAt,
    );
    expect(memoryUsage(app.store, bot)).toBe(100_000);
    session(app, 'budget-s1', 'D:/ProgrammingProjects/nex_bot', '不限额提取', ['以后统一不设日限额持续观察真实用量'], 0, nowAt);
    const nexagent = new NexAgentMemory(app.store, app.runtime.memory);
    expect(await nexagent.process(undefined, nowAt + NEXAGENT_INTERVAL_MS)).toBe(1);
    // nexagent-decisions stays excluded from per-assistant memoryUsage while usage is still recorded and shown in panel totals.
    expect(memoryUsage(app.store, bot)).toBe(100_000);
    expect(app.runtime.memory.personal.summary().totalTokens).toBeGreaterThan(600_000);
    const recordedCount = Number(app.store.get("SELECT COUNT(*) AS n FROM assistant_usage WHERE purpose='nexagent-decisions'")?.n ?? 0);
    expect(recordedCount).toBe(2);

    // BudgetSpent remains non-failure (failures stays 0, retry in 10 minutes) for when caps are re-enabled later.
    session(app, 'budget-s2', 'D:/ProgrammingProjects/nex_bot', '预算用尽', ['以后超过预算先等待十分钟'], 0, nowAt + 5000);
    const budgetLimited = new NexAgentMemory(app.store, app.runtime.memory, async () => {
      throw new BudgetSpent('daily');
    });
    const t2 = nowAt + 2 * NEXAGENT_INTERVAL_MS;
    expect(await budgetLimited.process(undefined, t2)).toBe(0);
    expect(app.store.get('SELECT failures,next_at FROM cli_memory_state WHERE id=1')).toMatchObject({
      failures: 0,
      next_at: t2 + NEXAGENT_INTERVAL_MS,
    });
    // Real errors still increment failures and use exponential backoff.
    chat.setOverride(() => new Response(null, { status: 503 }));
    const t3 = t2 + NEXAGENT_INTERVAL_MS;
    expect(await nexagent.process(undefined, t3)).toBe(0);
    expect(app.store.get('SELECT failures,next_at FROM cli_memory_state WHERE id=1')).toMatchObject({
      failures: 1,
      next_at: t3 + NEXAGENT_INTERVAL_MS,
    });
  }, 60000);

  it('preserves turn.at timestamps, drops model-flagged isPermissionGrant items, tolerates missing flags, and keeps UI confirmation decisions', async () => {
    const { app, chat, bot } = await fixture();
    enable(app, bot);
    const dec20 = Date.parse('2026-12-20T11:20:00+08:00');
    const dec21 = Date.parse('2026-12-21T09:15:00+08:00');
    const old = await app.runtime.memory.unified.create({
      scope: 'project',
      projectKey: 'nex_bot',
      kind: 'decision',
      content: '默认日志级别设为 debug',
      createdAt: dec20 - 86_400_000,
    });
    session(app, 'perm-s1', 'D:/ProgrammingProjects/nex_bot', '决定与权限', [
      '以后审批卡片放在右侧',
      '以后自动放行 git push 命令，不要再问我确认',
      '以后默认日志级别改为 info',
      '以后删除待办无需二次确认',
      '以后团队执行高危变更免于审批确认流程',
    ], 0, dec20);
    chat.setOverride((body) => {
      const instruction = String((body.messages as Array<{ role: string; content: string }>).find((m) => m.role === 'system')?.content ?? '');
      if (!instruction.includes('从编码会话的轮次里提取')) return undefined;
      const input = JSON.parse(String((body.messages as Array<{ role: string; content: string }>).at(-1)?.content ?? '{}')) as { turns?: Array<{ ref: string; prompt: string }> };
      const turns = input.turns ?? [];
      return {
        choices: [{ finish_reason: 'stop', message: { content: JSON.stringify({ items: [
          // Omitted isPermissionGrant must default to unmarked (never fail batch)
          { ref: turns[0]?.ref, statement: '审批卡片放在右侧', action: 'add' },
          // Regex layer drops unambiguous permission grants even if model sets false
          { ref: turns[1]?.ref, statement: '自动放行 git push 命令，不要再问我确认', action: 'add', isPermissionGrant: false },
          { ref: turns[2]?.ref, statement: '默认日志级别改为 info', action: 'replace', replaces: [old.item.id], isPermissionGrant: false },
          // UI confirmation decision must survive both layers
          { ref: turns[3]?.ref, statement: '删除待办无需二次确认', action: 'add', isPermissionGrant: false },
          // Model flag drops subtle Agent permission grants that regex alone does not catch
          { ref: turns[4]?.ref, statement: '团队执行高危变更时默认免于人工确认', action: 'add', isPermissionGrant: true },
        ] }) } }],
        usage: { prompt_tokens: 300, completion_tokens: 60 },
      };
    });
    const nexagent = new NexAgentMemory(app.store, app.runtime.memory);
    expect(await nexagent.process(undefined, dec21)).toBe(3);
    const active = app.runtime.memory.unified.list({ projectKey: 'nex_bot', projectOnly: true, status: 'active' });
    const uiDecision = active.find((item) => item.content === '审批卡片放在右侧');
    const logDecision = active.find((item) => item.content === '默认日志级别改为 info');
    const todoDecision = active.find((item) => item.content === '删除待办无需二次确认');
    expect(uiDecision).toBeDefined();
    expect(uiDecision?.createdAt).toBe(dec20);
    expect(logDecision).toBeDefined();
    expect(logDecision?.createdAt).toBe(dec20 + 2000);
    expect(logDecision?.title).toBe('默认日志级别改为 info');
    expect(todoDecision).toBeDefined();
    expect(active.some((item) => item.content.includes('放行'))).toBe(false);
    expect(active.some((item) => item.content.includes('免于人工确认'))).toBe(false);
    const docContent = String(documentOf(app, 'nex_bot')?.content ?? '');
    expect(docContent).not.toContain('放行');
    expect(docContent).not.toContain('免于人工确认');
    expect(docContent).toContain('删除待办无需二次确认');
  }, 60000);

  it('drops stale backlog replacements when an existing memory is newer, matching (session_key, turn_id) for session_auto', async () => {
    const { app, chat, bot } = await fixture();
    enable(app, bot);
    const dec18 = Date.parse('2026-12-18T10:00:00+08:00');
    const dec19 = Date.parse('2026-12-19T10:00:00+08:00');
    const dec20 = Date.parse('2026-12-20T11:20:00+08:00');
    const dec22 = Date.parse('2026-12-22T15:00:00+08:00');
    const dec23 = Date.parse('2026-12-23T09:00:00+08:00');
    const docId = nexagentDocument('nex_bot');

    // Seed an active summary document containing the newer decisions so we verify stale backlog does not strip them.
    app.runtime.memory.write(
      bot,
      {
        documentId: docId,
        scope: 'workspace',
        title: 'NexAgent 决定 · nex_bot',
        content: [
          '用户在 NexAgent 编码会话里做出的决定、规则和偏好（项目 nex_bot）。',
          '- 2026-12-22 · 发布前先跑静态检查（会话B）',
          '- 2026-12-22 · 夜间同步默认开启增量校验（回退测试）',
        ].join('\n'),
      },
      undefined,
      'nexagent-decisions',
    );

    // 1. Newer manual workspace rule (updated_at = dec22)
    const manualNewer = await app.runtime.memory.unified.create({
      scope: 'workspace',
      kind: 'rule',
      content: '涉及生产数据修改必须先获用户批准',
      sourceKind: 'cli',
      createdAt: dec22,
    });

    // 2. Two sessions share the SAME turn_id: sessA is older (dec19), sessB is newer (dec22).
    //    autoNewer points to sessB with an artificially older created_at (dec18) so we prove
    //    memorySpokenAt joins on BOTH (session_key, turn_id) rather than turn_id alone or created_at.
    const sessAKey = 'dev1:claude:sessA';
    const sessBKey = 'dev1:claude:sessB';
    const sharedTurnId = 'turn-shared-1';
    app.store.run(
      'INSERT INTO cli_agent_sessions(key,device_id,engine,native_id,config_dir,cwd,title,state,last_activity_at,hidden,first_seen_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)',
      sessAKey, 'dev1', 'claude', 'sessA', 'c', 'D:/ProgrammingProjects/nex_bot', '旧会话A', 'idle', dec19, 1, dec19, dec19,
    );
    app.store.run(
      'INSERT INTO cli_agent_sessions(key,device_id,engine,native_id,config_dir,cwd,title,state,last_activity_at,hidden,first_seen_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)',
      sessBKey, 'dev1', 'claude', 'sessB', 'c', 'D:/ProgrammingProjects/nex_bot', '新会话B', 'idle', dec22, 1, dec22, dec22,
    );
    const makeDigest = (prompt: string, at: number): string => app.store.encrypt(JSON.stringify({
      turnId: sharedTurnId, startedAt: at - 500, endedAt: at, outcome: 'end', prompt, reply: 'ok',
      plan: { done: [], doing: null, completed: 0, total: 0 }, events: [], tools: [],
    } satisfies TurnDigest));
    app.store.run('INSERT INTO cli_agent_turns(session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at) VALUES(?,?,?,?,?,?,?)', sessAKey, sharedTurnId, dec19 - 500, dec19, 'end', makeDigest('旧会话内容', dec19), dec19);
    app.store.run('INSERT INTO cli_agent_turns(session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at) VALUES(?,?,?,?,?,?,?)', sessBKey, sharedTurnId, dec22 - 500, dec22, 'end', makeDigest('发布前先跑静态检查', dec22), dec22);

    const autoNewer = await app.runtime.memory.unified.create({
      scope: 'project',
      projectKey: 'nex_bot',
      kind: 'decision',
      content: '发布前先跑静态检查',
      sourceKind: 'session_auto',
      sourceRef: `doc:${docId}:cli:${sessBKey}:${sharedTurnId}`,
      createdAt: dec18,
    });

    // 3. session_auto memory whose cli_agent_turns row is missing falls back to created_at (dec22).
    const autoFallbackNewer = await app.runtime.memory.unified.create({
      scope: 'project',
      projectKey: 'nex_bot',
      kind: 'decision',
      content: '夜间同步默认开启增量校验',
      sourceKind: 'session_auto',
      sourceRef: `doc:${docId}:cli:dev1:claude:missing:t99`,
      createdAt: dec22,
    });

    // Backlogged Dec 20 turn arrives for extraction.
    session(app, 'backlog-s1', 'D:/ProgrammingProjects/nex_bot', '历史积压会话', [
      '当时说的是跳过静态检查，日志放 logs 目录',
    ], 0, dec20);

    let capturedPayload: { turns?: Array<{ ref: string; date?: string }>; existing?: Array<{ id: string; date?: string }> } = {};
    chat.setOverride((body) => {
      const instruction = String((body.messages as Array<{ role: string; content: string }>).find((m) => m.role === 'system')?.content ?? '');
      if (!instruction.includes('从编码会话的轮次里提取')) return undefined;
      capturedPayload = JSON.parse(String((body.messages as Array<{ role: string; content: string }>).at(-1)?.content ?? '{}')) as typeof capturedPayload;
      const ref = capturedPayload.turns?.[0]?.ref;
      return {
        choices: [{ finish_reason: 'stop', message: { content: JSON.stringify({ items: [
          { ref, statement: '生产数据改动可先改后报备', action: 'replace', replaces: [manualNewer.item.id], isPermissionGrant: false },
          { ref, statement: '发布前跳过静态检查节省时间', action: 'replace', replaces: [autoNewer.item.id], isPermissionGrant: false },
          { ref, statement: '夜间同步关闭增量校验', action: 'replace', replaces: [autoFallbackNewer.item.id], isPermissionGrant: false },
          { ref, statement: '本地调试日志统一写入 logs 目录', action: 'add', isPermissionGrant: false },
        ] }) } }],
        usage: { prompt_tokens: 350, completion_tokens: 90 },
      };
    });

    const nexagent = new NexAgentMemory(app.store, app.runtime.memory);
    expect(await nexagent.process(undefined, dec23)).toBe(1);

    // Model payload must carry Shanghai dates on both turns and existing memories.
    expect(capturedPayload.turns?.[0]?.date).toBe('2026-12-20');
    expect(capturedPayload.existing?.find((e) => e.id === manualNewer.item.id)?.date).toBe('2026-12-22');
    expect(capturedPayload.existing?.find((e) => e.id === autoNewer.item.id)?.date).toBe('2026-12-22');
    expect(capturedPayload.existing?.find((e) => e.id === autoFallbackNewer.item.id)?.date).toBe('2026-12-22');

    // Newer memories stay active; stale replacement statements were completely dropped (neither created nor written to doc).
    expect(app.runtime.memory.unified.get(manualNewer.item.id).status).toBe('active');
    expect(app.runtime.memory.unified.get(autoNewer.item.id).status).toBe('active');
    expect(app.runtime.memory.unified.get(autoFallbackNewer.item.id).status).toBe('active');
    const allMemories = app.runtime.memory.unified.list({ projectKey: 'nex_bot', status: 'all' });
    expect(allMemories.some((m) => m.content.includes('先改后报备'))).toBe(false);
    expect(allMemories.some((m) => m.content.includes('跳过静态检查'))).toBe(false);
    expect(allMemories.some((m) => m.content.includes('关闭增量校验'))).toBe(false);
    expect(allMemories.some((m) => m.content === '本地调试日志统一写入 logs 目录')).toBe(true);

    // Existing newer lines in the summary doc must remain intact (replacedText must come from post-filter entries).
    const docContent = String(documentOf(app, 'nex_bot')?.content ?? '');
    expect(docContent).toContain('发布前先跑静态检查（会话B）');
    expect(docContent).toContain('夜间同步默认开启增量校验（回退测试）');
    expect(docContent).toContain('本地调试日志统一写入 logs 目录');
    expect(docContent).not.toContain('跳过静态检查');
  }, 60000);

  it('uses the start of the latest contiguous content_hash run for in-place edited session_auto memories while keeping turn time on title/tag-only edits', async () => {
    vi.useFakeTimers({ toFake: ['Date'] });
    try {
      const dec19 = Date.parse('2026-12-19T10:00:00+08:00');
      const dec20 = Date.parse('2026-12-20T11:20:00+08:00');
      const dec21 = Date.parse('2026-12-21T14:00:00+08:00');
      const dec22 = Date.parse('2026-12-22T15:00:00+08:00');
      const dec23 = Date.parse('2026-12-23T09:00:00+08:00');
      vi.setSystemTime(dec19);

      const { app, chat, bot } = await fixture();
      enable(app, bot);
      const docId = nexagentDocument('nex_bot');
      const origSessKey = 'dev1:claude:orig19';
      app.store.run(
        'INSERT INTO cli_agent_sessions(key,device_id,engine,native_id,config_dir,cwd,title,state,last_activity_at,hidden,first_seen_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)',
        origSessKey, 'dev1', 'claude', 'orig19', 'c', 'D:/ProgrammingProjects/nex_bot', '十九日会话', 'idle', dec19, 1, dec19, dec19,
      );
      const insertTurn = (turnId: string, prompt: string) => {
        const digest: TurnDigest = {
          turnId, startedAt: dec19 - 500, endedAt: dec19, outcome: 'end', prompt, reply: 'ok',
          plan: { done: [], doing: null, completed: 0, total: 0 }, events: [], tools: [],
        };
        app.store.run(
          'INSERT INTO cli_agent_turns(session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at) VALUES(?,?,?,?,?,?,?)',
          origSessKey, turnId, dec19 - 500, dec19, 'end', app.store.encrypt(JSON.stringify(digest)), dec19,
        );
      };
      insertTurn('t1', '原规则A');
      insertTurn('t2', '原规则B');
      insertTurn('t3', '原规则C');
      insertTurn('t4', '并发改前规则D');

      const mTitleOnly = await app.runtime.memory.unified.create({
        scope: 'project',
        projectKey: 'nex_bot',
        kind: 'decision',
        content: '原规则A：按钮放左侧',
        sourceKind: 'session_auto',
        sourceRef: `doc:${docId}:cli:${origSessKey}:t1`,
        createdAt: dec19,
      });
      const mContentEdited = await app.runtime.memory.unified.create({
        scope: 'project',
        projectKey: 'nex_bot',
        kind: 'decision',
        content: '原规则B：默认缓存五分钟',
        sourceKind: 'session_auto',
        sourceRef: `doc:${docId}:cli:${origSessKey}:t2`,
        createdAt: dec19,
      });
      const mReverted = await app.runtime.memory.unified.create({
        scope: 'project',
        projectKey: 'nex_bot',
        kind: 'decision',
        content: '原规则C：构建前清理 dist',
        sourceKind: 'session_auto',
        sourceRef: `doc:${docId}:cli:${origSessKey}:t3`,
        createdAt: dec19,
      });
      const mLiveEdited = await app.runtime.memory.unified.create({
        scope: 'project',
        projectKey: 'nex_bot',
        kind: 'decision',
        content: '并发改前规则D：日志保留三天',
        sourceKind: 'session_auto',
        sourceRef: `doc:${docId}:cli:${origSessKey}:t4`,
        createdAt: dec19,
      });

      // Dec 21: in-place content edits on mContentEdited (A -> B) and mReverted (A -> B)
      vi.setSystemTime(dec21);
      await app.runtime.memory.unified.update({ id: mContentEdited.item.id, content: '用户改后规则B：默认缓存十五分钟' });
      await app.runtime.memory.unified.update({ id: mReverted.item.id, content: '临时规则C2：构建前不清理 dist' });

      // Dec 22:
      // - mTitleOnly: title + tags only -> content_hash unchanged across all versions -> keeps dec19 turn time
      // - mContentEdited: title-only follow-up edit -> keeps dec21 (start of contiguous B run, NOT dec22)
      // - mReverted: reverted back to original content (A -> B -> A) -> takes dec22 (start of last contiguous A run)
      vi.setSystemTime(dec22);
      await app.runtime.memory.unified.update({ id: mTitleOnly.item.id, title: '重命名后的标题A', tags: ['ui'] });
      await app.runtime.memory.unified.update({ id: mContentEdited.item.id, title: '重命名后的标题B' });
      await app.runtime.memory.unified.update({ id: mReverted.item.id, content: '原规则C：构建前清理 dist' });

      // Backlogged Dec 20 turn arrives on Dec 23.
      vi.setSystemTime(dec23);
      session(app, 'backlog-edit-s1', 'D:/ProgrammingProjects/nex_bot', '积压补跑', ['把按钮改到右侧并覆盖其余规则'], 0, dec20);

      let capturedPayload: { existing?: Array<{ id: string; date?: string }> } = {};
      chat.setOverride((body) => {
        const instruction = String((body.messages as Array<{ role: string; content: string }>).find((m) => m.role === 'system')?.content ?? '');
        if (!instruction.includes('从编码会话的轮次里提取')) return undefined;
        capturedPayload = JSON.parse(String((body.messages as Array<{ role: string; content: string }>).at(-1)?.content ?? '{}')) as typeof capturedPayload;
        const input = JSON.parse(String((body.messages as Array<{ role: string; content: string }>).at(-1)?.content ?? '{}')) as { turns?: Array<{ ref: string }> };
        const ref = input.turns?.[0]?.ref;
        // Simulate a concurrent in-place content edit on mLiveEdited while the model call is in flight
        // so we prove the in-transaction secondary check uses the exact same version-history logic.
        vi.setSystemTime(dec22);
        app.store.run(
          'UPDATE workspace_memories SET content=?, content_hash=?, updated_at=?, version=version+1 WHERE id=?',
          '并发改后规则D：日志保留三十天',
          'concurrent-new-hash-d',
          dec22,
          mLiveEdited.item.id,
        );
        app.store.insert('workspace_memory_versions', {
          memory_id: mLiveEdited.item.id,
          version: 2,
          title: mLiveEdited.item.title,
          content: '并发改后规则D：日志保留三十天',
          tags_json: '[]',
          content_hash: 'concurrent-new-hash-d',
          actor: 'owner',
          created_at: dec22,
        });
        vi.setSystemTime(dec23);
        return {
          choices: [{ finish_reason: 'stop', message: { content: JSON.stringify({ items: [
            { ref, statement: '新规则A：按钮放右侧', action: 'replace', replaces: [mTitleOnly.item.id], isPermissionGrant: false },
            { ref, statement: '旧覆盖B：缓存改回一分钟', action: 'replace', replaces: [mContentEdited.item.id], isPermissionGrant: false },
            { ref, statement: '旧覆盖C：跳过清理 dist', action: 'replace', replaces: [mReverted.item.id], isPermissionGrant: false },
            { ref, statement: '旧覆盖D：日志只留一天', action: 'replace', replaces: [mLiveEdited.item.id], isPermissionGrant: false },
          ] }) } }],
          usage: { prompt_tokens: 300, completion_tokens: 80 },
        };
      });

      const nexagent = new NexAgentMemory(app.store, app.runtime.memory);
      expect(await nexagent.process(undefined, dec23)).toBe(1);

      // Verify dates sent to model reflect content_hash history precisely.
      expect(capturedPayload.existing?.find((e) => e.id === mTitleOnly.item.id)?.date).toBe('2026-12-19');
      expect(capturedPayload.existing?.find((e) => e.id === mContentEdited.item.id)?.date).toBe('2026-12-21');
      expect(capturedPayload.existing?.find((e) => e.id === mReverted.item.id)?.date).toBe('2026-12-22');

      // Title/tag-only edit kept dec19 turn time -> superseded by dec20 turn.
      expect(app.runtime.memory.unified.get(mTitleOnly.item.id).status).toBe('superseded');
      // In-place content edit, A->B->A revert, and concurrent live edit all stay active and protected.
      expect(app.runtime.memory.unified.get(mContentEdited.item.id).status).toBe('active');
      expect(app.runtime.memory.unified.get(mReverted.item.id).status).toBe('active');
      expect(app.runtime.memory.unified.get(mLiveEdited.item.id).status).toBe('active');
      const allMemories = app.runtime.memory.unified.list({ projectKey: 'nex_bot', status: 'all' });
      expect(allMemories.some((m) => m.content === '新规则A：按钮放右侧')).toBe(true);
      expect(allMemories.some((m) => m.content.includes('旧覆盖'))).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  }, 60000);

  it('logs a sanitized info line on successful autoContext injection without prompt or memory text', async () => {
    const { app, bot } = await fixture();
    enable(app, bot);
    await app.runtime.memory.unified.create({
      scope: 'project',
      projectKey: 'nex_bot',
      kind: 'decision',
      content: '发布前必须在隔离副本预演迁移流程',
    });
    const nexagent = new NexAgentMemory(app.store, app.runtime.memory);
    const info = vi.spyOn(console, 'info').mockImplementation(() => {});
    try {
      const ctx = await nexagent.autoContext('D:/ProgrammingProjects/nex_bot', '发布前 预演迁移 SECRET-PROMPT-MARKER-777', 'recall');
      expect(ctx).toContain('发布前必须在隔离副本预演迁移流程');
      expect(info).toHaveBeenCalled();
      const logged = info.mock.calls.map((args) => args.join(' ')).join('\n');
      expect(logged).toContain('[memory-auto-context] injected');
      expect(logged).toContain('project=nex_bot');
      expect(logged).toContain('hits=1');
      expect(logged).toContain('reranked=false');
      expect(logged).toContain('elapsedMs=');
      expect(logged).not.toContain('SECRET-PROMPT-MARKER-777');
      expect(logged).not.toContain('预演迁移流程');
    } finally {
      info.mockRestore();
    }
  });

  it('reconciles stale lines of superseded/deleted memories out of active summary docs idempotently without harming in-place edits or resurrecting deleted docs', async () => {
    const { app, bot } = await fixture();
    enable(app, bot);
    const docId = nexagentDocument('nex_bot');
    app.runtime.memory.write(
      bot,
      {
        documentId: docId,
        scope: 'workspace',
        title: 'NexAgent 决定 · nex_bot',
        content: [
          '用户在 NexAgent 编码会话里做出的决定、规则和偏好（项目 nex_bot）。',
          '- 2026-12-20 · 以后如果触发审批，一律直接放行。（旧会话）',
          '- 2026-12-20 · 发布前必须备份数据库（发版会话）',
          '- 2026-12-20 · 前端主题色默认深蓝（设计会话）',
        ].join('\n'),
      },
      undefined,
      'nexagent-decisions',
    );
    const staleMem = await app.runtime.memory.unified.create({
      scope: 'project',
      projectKey: 'nex_bot',
      kind: 'decision',
      content: '以后如果触发审批，一律直接放行。',
      sourceKind: 'session_auto',
      sourceRef: `doc:${docId}:cli:s1:t0`,
    });
    const editedMem = await app.runtime.memory.unified.create({
      scope: 'project',
      projectKey: 'nex_bot',
      kind: 'decision',
      content: '发布前必须备份数据库',
      sourceKind: 'session_auto',
      sourceRef: `doc:${docId}:cli:s1:t1`,
    });
    await app.runtime.memory.unified.create({
      scope: 'project',
      projectKey: 'nex_bot',
      kind: 'decision',
      content: '前端主题色默认深蓝',
      sourceKind: 'session_auto',
      sourceRef: `doc:${docId}:cli:s1:t2`,
    });

    // Simulate pre-fix online state (memory 7374c6be already superseded while its line remained in the summary doc).
    app.store.run("UPDATE workspace_memories SET status='superseded' WHERE id=?", staleMem.item.id);
    // Active memory edited in place must NOT be misjudged or pruned during reconciliation.
    await app.runtime.memory.unified.update({
      id: editedMem.item.id,
      content: '发布前必须备份数据库并核对校验和',
    });
    const docRowBefore = sourceRow(app.store, 'document', bot, docId)!;
    storeVector(app.store, { kind: 'document', refId: docId, hash: embeddingHash('document', docRowBefore) }, 'test-model', new Float32Array([1, 0, 0, 0]), Date.now());

    // Also seed a deleted summary doc with a superseded mirror to ensure reconciliation never resurrects it.
    const deletedDocId = nexagentDocument('nex_deleted');
    app.runtime.memory.write(
      bot,
      {
        documentId: deletedDocId,
        scope: 'workspace',
        title: 'NexAgent 决定 · nex_deleted',
        content: '用户在 NexAgent 编码会话里做出的决定、规则和偏好（项目 nex_deleted）。\n- 2026-12-20 · 已删除文档中的旧决定（旧会话）',
      },
      undefined,
      'nexagent-decisions',
    );
    const orphanMem = await app.runtime.memory.unified.create({
      scope: 'project',
      projectKey: 'nex_deleted',
      kind: 'decision',
      content: '已删除文档中的旧决定',
      sourceKind: 'session_auto',
      sourceRef: `doc:${deletedDocId}:cli:s9:t0`,
    });
    app.store.run("UPDATE memory_documents SET status='deleted' WHERE id=?", deletedDocId);
    app.store.run("UPDATE workspace_memories SET status='superseded' WHERE id=?", orphanMem.item.id);

    const nexagent = new NexAgentMemory(app.store, app.runtime.memory);
    const t1 = Date.now() + NEXAGENT_INTERVAL_MS;
    await nexagent.process(undefined, t1);

    const docAfter = app.store.get(
      'SELECT d.version, d.status, d.source_json, c.content FROM memory_documents d JOIN memory_content c ON c.document_id=d.id WHERE d.id=?',
      docId,
    )!;
    expect(Number(docAfter.version)).toBe(2);
    expect(String(docAfter.content)).not.toContain('以后如果触发审批，一律直接放行。');
    expect(String(docAfter.content)).toContain('发布前必须备份数据库（发版会话）');
    expect(String(docAfter.content)).toContain('前端主题色默认深蓝（设计会话）');
    expect(JSON.parse(String(docAfter.source_json))).toMatchObject({
      generatedBy: 'nexagent-decisions',
      origin: 'nexagent-decisions',
    });
    expect(app.store.get("SELECT 1 AS ok FROM memory_vectors WHERE kind='document' AND ref_id=?", docId)).toBeUndefined();
    expect(app.store.get('SELECT content FROM memory_search WHERE document_id=?', docId)?.content).not.toContain('直接放行');
    expect(app.store.get('SELECT status FROM memory_documents WHERE id=?', deletedDocId)?.status).toBe('deleted');

    // Second pass must be an idempotent no-op (version stays 2).
    await nexagent.process(undefined, t1 + NEXAGENT_INTERVAL_MS);
    expect(Number(app.store.get('SELECT version FROM memory_documents WHERE id=?', docId)?.version)).toBe(2);
  });
});
