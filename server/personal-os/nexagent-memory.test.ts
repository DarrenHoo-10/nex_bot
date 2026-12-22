import { mkdtempSync, rmSync } from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { randomBytes } from 'node:crypto';
import { afterEach, describe, expect, it } from 'vitest';
import { createPersonalApp } from './index.ts';
import { startFakePersonalMemory } from './testing/fake-personal-memory.ts';
import { BudgetSpent, memoryUsage, NEXAGENT_DECISIONS_DAILY_TOKENS } from './assistant-model.ts';
import { NEXAGENT_INTERVAL_MS, NexAgentMemory, nexagentDocument, projectOf } from './nexagent-memory.ts';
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

  it('uses an isolated 400k daily budget, keeps memory panel totals, and does not count BudgetSpent as a failure', async () => {
    const { app, chat, bot } = await fixture();
    enable(app, bot);
    const nowAt = Date.now();
    // Exhaust the first assistant's 100k per-assistant memory budget with library work.
    app.store.run(
      'INSERT INTO assistant_usage(id,bot_id,purpose,model,status,reserved_tokens,input_tokens,output_tokens,created_at) VALUES(?,?,?,?,?,?,?,?,?)',
      'lib-spent', bot, 'library-compose', 'fixture-memory', 'succeeded', 100_000, 90_000, 10_000, nowAt,
    );
    expect(memoryUsage(app.store, bot)).toBe(100_000);
    session(app, 'budget-s1', 'D:/ProgrammingProjects/nex_bot', '独立预算', ['以后统一走独立预算提取'], 0, nowAt);
    const nexagent = new NexAgentMemory(app.store, app.runtime.memory);
    expect(await nexagent.process(undefined, nowAt + NEXAGENT_INTERVAL_MS)).toBe(1);
    // nexagent-decisions must not consume the assistant's daily budget, while panel totals still include it.
    expect(memoryUsage(app.store, bot)).toBe(100_000);
    expect(app.runtime.memory.personal.summary().totalTokens).toBeGreaterThan(100_000);

    // Exhaust the dedicated 400k nexagent-decisions daily budget: no failure increment, retry in 10 minutes.
    app.store.run(
      'INSERT INTO assistant_usage(id,bot_id,purpose,model,status,reserved_tokens,input_tokens,output_tokens,created_at) VALUES(?,?,?,?,?,?,?,?,?)',
      'na-spent', bot, 'nexagent-decisions', 'fixture-chat', 'succeeded', NEXAGENT_DECISIONS_DAILY_TOKENS, NEXAGENT_DECISIONS_DAILY_TOKENS, 0, nowAt,
    );
    session(app, 'budget-s2', 'D:/ProgrammingProjects/nex_bot', '预算用尽', ['以后超过预算先等待十分钟'], 0, nowAt + 5000);
    const t2 = nowAt + 2 * NEXAGENT_INTERVAL_MS;
    expect(await nexagent.process(undefined, t2)).toBe(0);
    expect(app.store.get('SELECT failures,next_at FROM cli_memory_state WHERE id=1')).toMatchObject({
      failures: 0,
      next_at: t2 + NEXAGENT_INTERVAL_MS,
    });
    // Real errors still increment failures and use exponential backoff.
    app.store.run("DELETE FROM assistant_usage WHERE id='na-spent'");
    chat.setOverride(() => new Response(null, { status: 503 }));
    const t3 = t2 + NEXAGENT_INTERVAL_MS;
    expect(await nexagent.process(undefined, t3)).toBe(0);
    expect(app.store.get('SELECT failures,next_at FROM cli_memory_state WHERE id=1')).toMatchObject({
      failures: 1,
      next_at: t3 + NEXAGENT_INTERVAL_MS,
    });
    expect(new BudgetSpent('x')).toBeInstanceOf(Error);
  }, 60000);

  it('preserves turn.at timestamps for created and superseded decisions and filters out permission grants', async () => {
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
    ], 0, dec20);
    chat.setOverride((body) => {
      const instruction = String((body.messages as Array<{ role: string; content: string }>).find((m) => m.role === 'system')?.content ?? '');
      if (!instruction.includes('从编码会话的轮次里提取')) return undefined;
      const input = JSON.parse(String((body.messages as Array<{ role: string; content: string }>).at(-1)?.content ?? '{}')) as { turns?: Array<{ ref: string; prompt: string }> };
      const turns = input.turns ?? [];
      return {
        choices: [{ finish_reason: 'stop', message: { content: JSON.stringify({ items: [
          { ref: turns[0]?.ref, statement: '审批卡片放在右侧', action: 'add' },
          { ref: turns[1]?.ref, statement: '自动放行 git push 命令，不要再问我确认', action: 'add' },
          { ref: turns[2]?.ref, statement: '默认日志级别改为 info', action: 'replace', replaces: [old.item.id] },
        ] }) } }],
        usage: { prompt_tokens: 300, completion_tokens: 60 },
      };
    });
    const nexagent = new NexAgentMemory(app.store, app.runtime.memory);
    expect(await nexagent.process(undefined, dec21)).toBe(2);
    const active = app.runtime.memory.unified.list({ projectKey: 'nex_bot', projectOnly: true, status: 'active' });
    const uiDecision = active.find((item) => item.content === '审批卡片放在右侧');
    const logDecision = active.find((item) => item.content === '默认日志级别改为 info');
    expect(uiDecision).toBeDefined();
    expect(uiDecision?.createdAt).toBe(dec20);
    expect(logDecision).toBeDefined();
    expect(logDecision?.createdAt).toBe(dec20 + 2000);
    expect(logDecision?.title).toBe('默认日志级别改为 info');
    expect(active.some((item) => item.content.includes('放行'))).toBe(false);
    expect(String(documentOf(app, 'nex_bot')?.content ?? '')).not.toContain('放行');
  }, 60000);
});
