import { mkdtempSync, rmSync } from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { randomBytes } from 'node:crypto';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { SessionManager, type FileEntry } from '@earendil-works/pi-coding-agent';
import { createPersonalApp } from './index.ts';
import { CoreStore, id, now } from './store.ts';
import { isHandoverRequest, sseHandoverResponse, startFakePersonalMemory } from './testing/fake-personal-memory.ts';
import {
  HANDOVER_PREPARE_NEW_TOKENS,
  parseHandover,
} from './handover-format.ts';
import {
  getPreparedHandover,
  savePreparedHandover,
} from './handover.ts';
import {
  MAINTAIN_IDLE_MS,
  handoverKeepCut,
  newTokensSinceLastHandover,
} from './context-tools.ts';
import { applyModelNoteChanges, listActiveNoteItems } from './note-items.ts';
import { archiveText, episodeText } from './episodes.ts';
import { tokens } from './token-estimate.ts';

type Fake = Awaited<ReturnType<typeof startFakePersonalMemory>>;
type App = Awaited<ReturnType<typeof createPersonalApp>>;
type Fixture = { root: string; fake: Fake; app: App; bot: string };

const fixtures: Fixture[] = [];
const HOUR = 3_600_000;
const realNow = Date.now.bind(Date);
let skew = 0;
const advance = (ms: number) => { skew += ms; };

beforeEach(() => {
  skew = 0;
  vi.spyOn(Date, 'now').mockImplementation(() => realNow() + skew);
});

async function fixture(extra: Record<string, unknown> = {}) {
  const root = mkdtempSync(path.join(os.tmpdir(), 'nex-handover-'));
  const fake = await startFakePersonalMemory();
  const app = await createPersonalApp({
    dir: root,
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
    contextWindow: 200_000,
    maxOutputTokens: 8192,
    ...extra,
  });
  const bot = app.store.createBot('交接测试助手');
  clearInterval(app.runtime.memory.personal.timer);
  const result = { root, fake, app, bot };
  fixtures.push(result);
  return result;
}

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

async function wait(check: () => boolean, app: App, limit = 25_000) {
  const until = realNow() + limit;
  while (!check()) {
    const failed = app.store.get("SELECT result_summary FROM tasks WHERE status='failed'");
    if (failed) throw new Error(String(failed.result_summary));
    if (realNow() > until) {
      throw new Error(
        'Fixture timeout: ' +
          JSON.stringify(app.store.all('SELECT status,result_summary FROM tasks')) +
          JSON.stringify(app.store.all('SELECT status,reason,error FROM maintenance_runs')),
      );
    }
    await sleep(30);
  }
}

afterEach(async () => {
  vi.restoreAllMocks();
  for (const { app, fake, root } of fixtures.splice(0)) {
    await app.close();
    await fake.close();
    if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith('nex-handover-')) {
      throw new Error('Unsafe cleanup');
    }
    rmSync(root, { recursive: true, force: true });
  }
});

const turn = async (app: App, bot: string, text: string, key: string) => {
  const task = app.agents.send(bot, text, key).taskId;
  await wait(() => app.store.get('SELECT status FROM tasks WHERE id=?', task)?.status === 'succeeded', app);
  await wait(() => !app.runtime.workers.size, app);
  return task;
};

const topicTurn = async (app: App, bot: string, text: string, key: string, conversationId?: string) => {
  const sent = app.agents.send(bot, text, key, undefined, conversationId ? { conversationId } : { newConversation: true });
  await wait(() => Boolean(app.store.get("SELECT task_id FROM agent_topic_inputs WHERE bot_id=? AND client_id=? AND status='accepted'", bot, key)), app);
  const taskId = String(app.store.get('SELECT task_id FROM agent_topic_inputs WHERE bot_id=? AND client_id=?', bot, key)!.task_id);
  await wait(() => app.store.get('SELECT status FROM tasks WHERE id=?', taskId)?.status === 'succeeded', app);
  await wait(() => !app.runtime.workers.size, app);
  return { taskId, conversationId: sent.conversationId };
};

const handovers = (fake: Fake) => fake.requests.filter(isHandoverRequest);
const chatCalls = (fake: Fake) => fake.requests.filter((row) => row.stream && !isHandoverRequest(row));
const nonStreamCalls = (fake: Fake) => fake.requests.filter((row) => !row.stream);
const conversationOf = (app: App, bot: string) => app.agents.mainConversation(bot);
const runtimeOf = (app: App, conversationId: string) =>
  String(app.store.get("SELECT id FROM runtime_sessions WHERE conversation_id=? AND status='active'", conversationId)!.id);
const stored = (app: App, conversationId: string) => app.runtime.projection.load(runtimeOf(app, conversationId))!;
const withoutSystem = (request: Record<string, unknown>) =>
  JSON.stringify((request.messages as Array<{ role: string }>).filter((m) => m.role !== 'system' && m.role !== 'developer'));

const finishedMaintenance = (app: App, runs = 1) =>
  wait(
    () =>
      Number(app.store.get("SELECT COUNT(*) n FROM maintenance_runs WHERE status<>'active'")!.n) >= runs &&
      !app.runtime.maintenance.size,
    app,
  );

describe('Handover parsing and retention rules', () => {
  it('parses all sections, tolerates missing sections and extra prose, and rejects empty/no-heading/too-long outputs', () => {
    const known = new Set(['u1', 'u2', 'a1', 't1']);
    const validUsers = new Set(['entry:u1', 'entry:u2']);
    const output = [
      '以下是整理好的交接说明（多余前导文字不报错）：',
      '',
      '## 标题',
      '排查 PR 监视与发布流水线',
      '',
      '## 要求',
      '- 严禁开启每 5 分钟 AI 补查 entry:u1',
      '- 不要未经确认自动部署（出处：entry:u2）',
      '- 出处不是用户消息的约束留在正文 entry:a1',
      '- 没有出处的约束也留在正文',
      '',
      '## 已定',
      '- 改用 webhook 触发（原因：轮询费钱且容易超时） entry:u1',
      '',
      '## 没做完',
      '- 验证 Mac Air 发布脚本权限 entry:u2',
      '',
      '## 做过',
      '- ［成功］检查 launchd 状态，PID 4321 正常 entry:t1',
      '- ［失败］SSH 连 Tokyo 节点，连接超时 entry:t1',
      '- ［不确定］等待 Cloudflare 缓存刷新 entry:a1',
      '',
      '## 确切信息',
      '- Core 端口 127.0.0.1:8799，分支 feat/handover-note entry:u1',
      '',
      '## 补充备注',
      '- 多余分节也不会报错',
    ].join('\n');

    const parsed = parseHandover(output, { known, validUserEntryRefs: validUsers, originalTokens: 5000 });
    expect(parsed.archive.title).toBe('排查 PR 监视与发布流水线');
    expect(parsed.promotedRules).toEqual([
      { text: '严禁开启每 5 分钟 AI 补查', source: 'entry:u1' },
      { text: '不要未经确认自动部署', source: 'entry:u2' },
    ]);
    expect(parsed.keptRuleLines).toEqual([
      '- 出处不是用户消息的约束留在正文 entry:a1',
      '- 没有出处的约束也留在正文',
    ]);
    expect(parsed.body).not.toContain('严禁开启每 5 分钟 AI 补查');
    expect(parsed.body).not.toContain('不要未经确认自动部署');
    expect(parsed.body).toContain('出处不是用户消息的约束留在正文 entry:a1');
    expect(parsed.body).toContain('没有出处的约束也留在正文');
    expect(parsed.body).toContain('## 补充备注');

    expect(parsed.archive.decisions).toEqual([
      { decision: '改用 webhook 触发 entry:u1', reason: '轮询费钱且容易超时' },
    ]);
    expect(parsed.archive.openItems).toEqual(['验证 Mac Air 发布脚本权限 entry:u2']);
    expect(parsed.archive.operations.map((op) => op.outcome)).toEqual(['success', 'failure', 'unknown']);
    expect(parsed.archive.operations[1].operation).toContain('SSH 连 Tokyo 节点');
    expect(parsed.archive.refs).toEqual(['entry:u1', 'entry:u2', 'entry:a1', 'entry:t1']);
    expect(parsed.archive.brief).toContain('验证 Mac Air 发布脚本权限');
    expect(parsed.archive.brief).toContain('改用 webhook 触发');
    expect(archiveText(parsed.archive)).toContain('[成功] 检查 launchd 状态');
    expect(archiveText(parsed.archive)).toContain('[失败] SSH 连 Tokyo 节点');
    expect(archiveText(parsed.archive)).toContain('[结果未知] 等待 Cloudflare 缓存刷新');

    // Missing sections do not error.
    const partial = parseHandover('前导文字\n\n## 确切信息\n- /opt/nexbot entry:u1', {
      known,
      validUserEntryRefs: validUsers,
      originalTokens: 5000,
    });
    expect(partial.archive.title).toContain('/opt/nexbot');
    expect(partial.archive.decisions).toEqual([]);
    expect(partial.archive.openItems).toEqual([]);
    expect(partial.archive.operations).toEqual([]);

    // Empty, no `## ` heading, or >= originalTokens all fail.
    expect(() => parseHandover('', { known, validUserEntryRefs: validUsers })).toThrow('空');
    expect(() => parseHandover('   \n  ', { known, validUserEntryRefs: validUsers })).toThrow('空');
    expect(() => parseHandover('纯段落没有任何分节标题', { known, validUserEntryRefs: validUsers })).toThrow('分节标题');
    expect(() => parseHandover(output, { known, validUserEntryRefs: validUsers, originalTokens: tokens(output) })).toThrow('更长');
  });

  it('retains uncovered turns after prepared handover, retains latest 2 complete turns, respects tailBudgetFor, and never splits tool calls', () => {
    const manager = SessionManager.inMemory('/handover-tail-test');
    const addTurn = (label: string, repeat = 10, withTool = false) => {
      const inp = manager.appendCustomMessageEntry('nex.input', `${label} ` + '词'.repeat(repeat), false, { inputId: label, hash: 'h', seq: 1 });
      let callId: string | undefined;
      if (withTool) {
        callId = manager.appendMessage({
          role: 'assistant',
          stopReason: 'toolUse',
          timestamp: 1,
          content: [{ type: 'toolCall', id: `tc-${label}`, name: 'broker', arguments: { action: 'device.info' } }],
        } as never);
        manager.appendMessage({
          role: 'toolResult',
          toolCallId: `tc-${label}`,
          toolName: 'broker',
          timestamp: 2,
          isError: false,
          content: [{ type: 'text', text: `TOOL-${label}` }],
        });
      }
      const reply = manager.appendMessage({
        role: 'assistant',
        content: [{ type: 'text', text: `REPLY-${label}` }],
        stopReason: 'stop',
        timestamp: 3,
      } as never);
      return { inp, callId, reply };
    };

    const t1 = addTurn('T1');
    const t2 = addTurn('T2', 10, true);
    const t3 = addTurn('T3');
    const t4 = addTurn('T4');
    const t5 = addTurn('T5');
    const live = manager.appendCustomMessageEntry('nex.input', 'T6-LIVE', false, { inputId: 'T6', hash: 'h', seq: 6 });

    const entries = manager.buildContextEntries();
    const proj = new Map(manager.buildSessionProjection().entries.map((item) => [item.sourceEntry.id, item.messages]));
    const liveSet = new Set(['T6']);

    // Prepared handover covered through T5 -> keeps latest 2 complete turns (T4, T5) + live.
    const cutTwo = handoverKeepCut(entries, { lastEntryId: t5.reply, tailBudget: 50_000, projection: proj, protectedInputs: liveSet });
    expect(entries[cutTwo].id).toBe(t4.inp);

    // Prepared handover covered through T2, user chatted T3/T4/T5 afterwards -> keeps all uncovered (T3, T4, T5) + live.
    const cutUncovered = handoverKeepCut(entries, { lastEntryId: t2.reply, tailBudget: 50_000, projection: proj, protectedInputs: liveSet });
    expect(entries[cutUncovered].id).toBe(t3.inp);

    // Tight tailBudget reduces latest 2 turns via tailCut (never keeps more than budget allows, stops at live).
    const cutTight = handoverKeepCut(entries, { lastEntryId: t5.reply, tailBudget: 1, projection: proj, protectedInputs: liveSet });
    expect(entries[cutTight].id).toBe(live);

    // Even if lastEntry fell inside T2 (between toolCall and toolResult), cut snaps back to T2's turn start.
    const cutMidTool = handoverKeepCut(entries, { lastEntryId: t2.callId!, tailBudget: 50_000, projection: proj, protectedInputs: liveSet });
    expect(entries[cutMidTool].id).toBe(t2.inp);

    // New tokens since last handover ignores retained turns already covered by sourceLast.
    manager.appendCompaction('OLD-HANDOVER', t4.inp, 1000, { sourceFirst: t1.inp, sourceLast: t5.reply } as never);
    const all = [manager.getHeader()!, ...manager.getEntries()] as FileEntry[];
    const freshAfterSwap = newTokensSinceLastHandover(all, null, 1);
    expect(freshAfterSwap.newTokens).toBeLessThan(200);
  });
});

describe('Chat-model-only streaming handover, context attachments, and rule/note updates', () => {
  it('sends handover prompt to the chat model only (streaming, maxOutputTokens), includes prefix, notes, and job reports with detail', async () => {
    const { app, fake, bot } = await fixture({ contextWindow: 120_000, maxOutputTokens: 6144 });
    // Configure distinct memory and backup models to prove compaction ignores them completely.
    app.store.saveConfig({ provider: 'openai', endpoint: fake.origin + '/v1', model: 'fixture-memory', contextWindow: 16_000, maxOutputTokens: 1024 });
    app.store.saveConfig({ provider: 'openai', endpoint: fake.origin + '/v1', model: 'fixture-chat', contextWindow: 120_000, maxOutputTokens: 6144 });
    app.runtime.memory.personal.saveGlobal({ version: 0, enabled: false, model: 'fixture-memory', fallbackModel: 'backup-memory' });

    const conv = conversationOf(app, bot);
    await turn(app, bot, '请以后不要自动部署，先汇报结果。' + '背景资料'.repeat(80), 'attach-1');
    const firstTask = String(app.store.get('SELECT id FROM tasks WHERE conversation_id=? ORDER BY created_at ASC LIMIT 1', conv)!.id);

    // Seed working note items (rule, open, fact) and a completed background job report with detail.
    applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: conv,
      botId: bot,
      taskId: firstTask,
      args: {
        scope: 'context',
        changes: [
          { op: 'add', kind: 'open', text: '旧待办：核对端口' },
          { op: 'add', kind: 'fact', text: '旧事实：测试目录 /tmp/a' },
        ],
      },
      canMutateRule: true,
    });
    const bg = app.jobs.start({ botId: bot, title: '巡检集群', prompt: '检查健康状态', sourceKey: 'handover-bg-report' });
    const bgMsgId = app.agents.publishReport(bot, 'assistant', 'result', '后台任务「巡检集群」\n集群正常', 'job-report:rep-handover-1', bg.taskId)!;
    app.store.insert('agent_job_reports', {
      id: 'rep-handover-1',
      job_id: bg.jobId,
      task_id: bg.taskId,
      state: 'ready',
      summary: '集群正常',
      question: null,
      waiting_for: null,
      automatic: 0,
      detail: 'JOB-DETAIL-SECRET-MARKER：节点 A/B 均返回 200，耗时 12ms',
      message_id: bgMsgId,
      created_at: now(),
    });

    const userEntry = stored(app, conv).find((entry) => entry.type === 'custom_message' && entry.customType === 'nex.input')!;
    // Add existing duplicate rule to verify deduplication.
    applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: conv,
      botId: bot,
      taskId: firstTask,
      args: {
        scope: 'context',
        changes: [{ op: 'add', kind: 'rule', text: '已有规矩不重复', source: `entry:${userEntry.id}` }],
      },
      canMutateRule: true,
    });

    fake.handoverScripts.push([
      '## 标题',
      '集群巡检与发布约束',
      '## 要求',
      `- 不要自动部署 entry:${userEntry.id}`,
      `- 已有规矩不重复 entry:${userEntry.id}`,
      '- 没有有效出处的规则留在正文',
      '## 已定',
      `- 先汇报再部署（原因：主人明确要求） entry:${userEntry.id}`,
      '## 没做完',
      `- 核对端口 entry:${userEntry.id}`,
      '## 做过',
      `- ［成功］后台巡检集群，节点 A/B 返回 200 entry:${userEntry.id}`,
      '## 确切信息',
      `- /tmp/a entry:${userEntry.id}`,
    ].join('\n'));

    app.agents.newTopic(bot);
    await turn(app, bot, '开启新话题：看下一个项目', 'attach-2');

    const reqs = handovers(fake);
    expect(reqs).toHaveLength(1);
    expect(reqs[0].model).toBe('fixture-chat');
    expect(reqs[0].stream).toBe(true);
    expect(Number(reqs[0].max_tokens)).toBe(6144);
    expect(nonStreamCalls(fake)).toHaveLength(0);
    expect(fake.requests.some((r) => r.model === 'fixture-memory' || r.model === 'backup-memory')).toBe(false);

    const handoverPayload = JSON.stringify(reqs[0].messages);
    expect(handoverPayload).toContain('请以后不要自动部署');
    expect(handoverPayload).toContain('[o1] 旧待办：核对端口');
    expect(handoverPayload).toContain('[f2] 旧事实：测试目录 /tmp/a');
    expect(handoverPayload).toContain('JOB-DETAIL-SECRET-MARKER');

    // Rules promoted (valid source added, duplicate skipped, existing rule kept); old open/fact retired.
    const active = listActiveNoteItems(app.store, conv);
    expect(active.map((item) => ({ kind: item.kind, text: item.text }))).toEqual([
      { kind: 'rule', text: '已有规矩不重复' },
      { kind: 'rule', text: '不要自动部署' },
    ]);
    expect(app.store.get("SELECT delete_reason FROM conversation_note_items WHERE conversation_id=? AND id='o1'", conv)?.delete_reason).toBe('已并入交接说明');
    expect(app.store.get("SELECT delete_reason FROM conversation_note_items WHERE conversation_id=? AND id='f2'", conv)?.delete_reason).toBe('已并入交接说明');

    // Invalid-source rule stays in handover body; episode archive saved with decisions and operations.
    const nextChat = withoutSystem(chatCalls(fake).at(-1)!);
    expect(nextChat).toContain('没有有效出处的规则留在正文');
    expect(nextChat).not.toContain('已有规矩不重复');
    const ep = app.store.get('SELECT * FROM conversation_episodes WHERE conversation_id=?', conv)!;
    expect(ep.title).toBe('集群巡检与发布约束');
    expect(episodeText(ep)).toContain('先汇报再部署');
    expect(episodeText(ep)).toContain('[成功] 后台巡检集群');
  }, 120_000);
});

describe('Background pre-generation, swap timing, topics, interruption, timeout, and cleanup', () => {
  it('pre-generates after 50 min idle when >8k new tokens without changing context, supports topics, and excludes jobs/routines/delegations/groups', async () => {
    const { app, fake, bot } = await fixture({ contextWindow: 200_000, contextBudget: 180_000 });
    expect(MAINTAIN_IDLE_MS).toBe(50 * 60_000);

    // Main conversation: > 8000 tokens below S.
    await turn(app, bot, 'PREP-MAIN-1 ' + '主对话资料'.repeat(2400), 'prep-main-1');
    await turn(app, bot, 'PREP-MAIN-2 ' + '主对话资料'.repeat(2400), 'prep-main-2');
    const mainConv = conversationOf(app, bot);
    const beforeProjection = stored(app, mainConv);
    expect(newTokensSinceLastHandover(beforeProjection, null, 1).newTokens).toBeGreaterThan(HANDOVER_PREPARE_NEW_TOKENS);

    // Topic conversation is eligible too.
    const topic1 = await topicTurn(app, bot, 'PREP-TOPIC-1 ' + '话题资料'.repeat(4800), 'prep-topic-1');
    expect(app.runtime.maintenancePlan(topic1.conversationId)?.verdict.reason).toBe('prepare');

    // Background job, routine, delegated child, and group execution conversations are NOT eligible.
    const job = app.jobs.start({ botId: bot, title: '后台不预生成', prompt: '执行任务', sourceKey: 'no-prep-job' });
    const jobConv = String(app.store.get('SELECT conversation_id FROM tasks WHERE id=?', job.taskId)!.conversation_id);
    await wait(() => app.store.get('SELECT status FROM tasks WHERE id=?', job.taskId)?.status === 'succeeded', app);
    const routineTask = app.agents.startRoutine(bot, '定时不预生成 ' + '内容'.repeat(3000), '巡检', 'no-prep-routine');
    const routineConv = String(app.store.get('SELECT conversation_id FROM tasks WHERE id=?', routineTask)!.conversation_id);
    app.store.run("UPDATE tasks SET status='succeeded',ended_at=? WHERE id=?", now(), routineTask);
    const groupConv = app.store.createConversation(bot, '群执行');
    const groupTask = app.store.accept(groupConv, '群执行 ' + '内容'.repeat(3000), 'no-prep-group');
    app.store.run("UPDATE tasks SET status='succeeded',ended_at=? WHERE id=?", now(), groupTask);
    app.store.insert('group_roots', { id: 'gr-1', used: 0, stopped: 0, session_id: app.store.session });
    app.store.insert('group_task_origins', { task_id: groupTask, root_id: 'gr-1', group_id: 'g-1', execution: 1 });
    expect(app.runtime.maintenancePlan(jobConv)).toBeUndefined();
    expect(app.runtime.maintenancePlan(routineConv)).toBeUndefined();
    expect(app.runtime.maintenancePlan(groupConv)).toBeUndefined();

    // Advance 51 min -> background prepares handover for mainConv without touching its projection.
    app.runtime.clock = () => Date.now() + 51 * 60_000;
    app.runtime.scheduleMaintenance(mainConv);
    await finishedMaintenance(app, 1);

    expect(app.store.get('SELECT status,reason FROM maintenance_runs WHERE conversation_id=?', mainConv)).toMatchObject({
      status: 'ended',
      reason: 'prepare',
    });
    const prepared = getPreparedHandover(app.store, mainConv);
    expect(prepared).toBeDefined();
    expect(prepared!.model).toBe('fixture-chat');
    expect(prepared!.body).toContain('## 标题');
    // Current projection was NOT modified during background preparation.
    expect(stored(app, mainConv)).toEqual(beforeProjection);
    expect(app.store.all('SELECT * FROM conversation_episodes')).toHaveLength(0);
    // Usage was recorded in assistant_usage with purpose='maintain'.
    expect(app.store.get("SELECT status,purpose FROM assistant_usage WHERE conversation_id=? AND purpose='maintain'", mainConv)).toMatchObject({
      status: 'succeeded',
      purpose: 'maintain',
    });

    // Return within < 1 hour (20 min) -> prepared handover is NOT swapped in; context stays unchanged.
    app.runtime.clock = () => Date.now();
    advance(20 * 60_000);
    await turn(app, bot, '二十分钟后回来', 'prep-main-short');
    expect(app.store.all('SELECT * FROM conversation_episodes')).toHaveLength(0);
    expect(getPreparedHandover(app.store, mainConv)).toBeDefined();
    expect(withoutSystem(chatCalls(fake).at(-1)!)).toContain('PREP-MAIN-1');
  }, 180_000);

  it('checks 1-hour savings threshold (skips when small, swaps when >50% and >=30k saved) and discards stale/diverged prepared handovers', async () => {
    const { app, fake, bot } = await fixture({ contextWindow: 200_000, contextBudget: 180_000 });
    const conv = conversationOf(app, bot);

    // Case 1: 1 hour passed, prepared exists, but savings < 30k tokens -> do NOT swap.
    await turn(app, bot, 'SMALL-1 ' + '简短资料'.repeat(800), 'small-1');
    await turn(app, bot, 'SMALL-2 ' + '简短资料'.repeat(800), 'small-2');
    await turn(app, bot, 'SMALL-3 ' + '简短资料'.repeat(800), 'small-3');
    const smallEntries = stored(app, conv).filter((e) => e.type !== 'session');
    const smallFirst = smallEntries.find((e) => e.type === 'custom_message')!;
    const smallLast = smallEntries.at(-1)!;
    savePreparedHandover(app.store, {
      conversationId: conv,
      botId: bot,
      firstEntry: smallFirst.id,
      lastEntry: smallLast.id,
      startedAt: Date.parse(smallFirst.timestamp),
      endedAt: Date.parse(smallLast.timestamp),
      body: '## 标题\n小对话交接\n## 已定\n- 继续',
      model: 'fixture-chat',
      inputTokens: 100,
      outputTokens: 20,
      cacheRead: 0,
      cacheWrite: 0,
      durationMs: 100,
      notesSnapshot: {},
      createdAt: Date.now(),
    });
    advance(2 * HOUR);
    await turn(app, bot, '一小时后回来但省得不够', 'small-4');
    expect(app.store.all('SELECT * FROM conversation_episodes')).toHaveLength(0);
    expect(withoutSystem(chatCalls(fake).at(-1)!)).toContain('SMALL-1');

    // Case 2: Large conversation where swapping saves >50% AND >=30k tokens after 1 hour -> swaps directly without calling model.
    const big = await fixture({ contextWindow: 200_000, contextBudget: 180_000 });
    const bigConv = conversationOf(big.app, big.bot);
    for (let i = 0; i < 6; i++) {
      await turn(big.app, big.bot, `HUGE-${i} ` + '海量日志'.repeat(3000), `huge-${i}`);
    }
    const bigEntries = stored(big.app, bigConv).filter((e) => e.type !== 'session');
    const bigFirst = bigEntries.find((e) => e.type === 'custom_message')!;
    const bigLast = bigEntries.at(-1)!;
    savePreparedHandover(big.app.store, {
      conversationId: bigConv,
      botId: big.bot,
      firstEntry: bigFirst.id,
      lastEntry: bigLast.id,
      startedAt: Date.parse(bigFirst.timestamp),
      endedAt: Date.parse(bigLast.timestamp),
      body: '## 标题\n大对话交接\n## 已定\n- 已完成海量日志排查',
      model: 'fixture-chat',
      inputTokens: 50000,
      outputTokens: 200,
      cacheRead: 40000,
      cacheWrite: 0,
      durationMs: 500,
      notesSnapshot: {},
      createdAt: Date.now(),
    });
    advance(90 * 60_000);
    const beforeCalls = handovers(big.fake).length;
    await turn(big.app, big.bot, '一个半小时后回来', 'huge-next');
    expect(handovers(big.fake)).toHaveLength(beforeCalls);
    expect(big.app.store.all('SELECT * FROM conversation_episodes')).toHaveLength(1);
    expect(getPreparedHandover(big.app.store, bigConv)).toBeUndefined();
    const sent = withoutSystem(chatCalls(big.fake).at(-1)!);
    expect(sent).toContain('已完成海量日志排查');
    expect(sent).not.toContain('HUGE-0');
    expect(sent).toContain('HUGE-5');

    // Case 3: Prepared handover whose entry is missing/diverged is discarded and treated as absent.
    savePreparedHandover(big.app.store, {
      conversationId: bigConv,
      botId: big.bot,
      firstEntry: 'missing-entry-first',
      lastEntry: 'missing-entry-last',
      startedAt: 1,
      endedAt: 2,
      body: '## 标题\n失效交接',
      model: 'fixture-chat',
      inputTokens: 1,
      outputTokens: 1,
      cacheRead: 0,
      cacheWrite: 0,
      durationMs: 1,
      notesSnapshot: {},
      createdAt: Date.now(),
    });
    advance(7 * HOUR);
    await turn(big.app, big.bot, '分支变化后回来', 'huge-stale');
    expect(getPreparedHandover(big.app.store, bigConv)).toBeUndefined();
    expect(handovers(big.fake)).toHaveLength(beforeCalls);
  }, 180_000);

  it('aborts handover when stream stalls past idle timeout, and stops background handover immediately when user sends a topic message', async () => {
    // Part 1: 90s idle watchdog (configured shorter on runtime for test determinism).
    const idleFx = await fixture({ contextWindow: 120_000 });
    idleFx.app.runtime.handoverIdleTimeoutMs = 250;
    await turn(idleFx.app, idleFx.bot, 'IDLE-ONE ' + '资料'.repeat(80), 'idle-1');
    idleFx.fake.setOverride((body) =>
      isHandoverRequest(body)
        ? sseHandoverResponse('## 标题\n卡住的流', { chunks: ['## 标题\n', '卡住的流'], hangAfterFirstChunkMs: 5000 })
        : undefined,
    );
    idleFx.app.agents.newTopic(idleFx.bot);
    // Foreground handover stalls -> aborts after idle timeout -> chat turn STILL succeeds with original context.
    const t = await turn(idleFx.app, idleFx.bot, 'IDLE-TWO 即使交接超时也能正常回复', 'idle-2');
    expect(idleFx.app.store.get('SELECT status FROM tasks WHERE id=?', t)?.status).toBe('succeeded');
    expect(idleFx.app.store.all('SELECT * FROM conversation_episodes')).toHaveLength(0);
    expect(withoutSystem(chatCalls(idleFx.fake).at(-1)!)).toContain('IDLE-ONE');
    expect(idleFx.app.store.get('SELECT last_error FROM compaction_failures')?.last_error).toContain('无新内容');

    // Part 2: User message in a topic stops in-flight background preparation immediately.
    const topicFx = await fixture({ contextWindow: 200_000, contextBudget: 180_000 });
    const topic = await topicTurn(topicFx.app, topicFx.bot, 'TOPIC-STOP-1 ' + '话题长资料'.repeat(4800), 'ts-1');
    topicFx.fake.setOverride(async (body) => {
      if (isHandoverRequest(body)) {
        return sseHandoverResponse('## 标题\n慢流', { chunks: ['## 标题\n', '慢流'], hangAfterFirstChunkMs: 6000 });
      }
      return undefined;
    });
    topicFx.app.runtime.clock = () => Date.now() + 51 * 60_000;
    topicFx.app.runtime.scheduleMaintenance(topic.conversationId);
    await wait(() => topicFx.app.runtime.maintenance.has(topic.conversationId) && handovers(topicFx.fake).length > 0, topicFx.app);
    const run = topicFx.app.runtime.maintenance.get(topic.conversationId)!;
    topicFx.fake.setOverride(undefined);
    topicFx.app.runtime.clock = () => Date.now();
    const sent = topicFx.app.agents.send(topicFx.bot, '用户立刻在话题里发消息', 'ts-2', undefined, { conversationId: topic.conversationId });
    expect(run.stopped).toBe(true);
    await wait(() => !topicFx.app.runtime.maintenance.size && !topicFx.app.runtime.workers.size, topicFx.app);
    expect(sent.conversationId).toBe(topic.conversationId);
    expect(topicFx.app.store.get('SELECT status FROM maintenance_runs WHERE conversation_id=?', topic.conversationId)?.status).toBe('interrupted');
  }, 120_000);

  it('retains episode archive fields for long-term memory, migrates 135->136 cleanly, and removes prepared handovers on forget, group delete, and bot delete', async () => {
    const { app, fake, bot } = await fixture();
    const conv = conversationOf(app, bot);
    const memory = app.runtime.memory.personal;
    memory.saveGlobal({ version: 0, enabled: true, model: 'fixture-memory' });

    await turn(app, bot, 'MEM-EP-1：决定用 Redis 缓存并检查端口 6379 ' + '背景'.repeat(60), 'mem-ep-1');
    const userEntry = stored(app, conv).find((e) => e.type === 'custom_message')!;
    fake.handoverScripts.push([
      '## 标题',
      'Redis 缓存决策',
      '## 已定',
      `- 采用 Redis 缓存（原因：降低数据库压力） entry:${userEntry.id}`,
      '## 没做完',
      `- 配置哨兵模式 entry:${userEntry.id}`,
      '## 做过',
      `- ［成功］检查端口 6379 连通性 entry:${userEntry.id}`,
    ].join('\n'));
    app.agents.newTopic(bot);
    await turn(app, bot, 'MEM-EP-2：换下一个议题', 'mem-ep-2');
    const ep = app.store.get('SELECT * FROM conversation_episodes WHERE conversation_id=?', conv)!;
    expect(ep.title).toBe('Redis 缓存决策');
    app.store.run('UPDATE assistant_memory_settings SET next_attempt=0');
    await memory.flush();
    const derived = app.store.all('SELECT * FROM assistant_memories WHERE refs_json LIKE ?', `%episode:${ep.id}%`);
    expect(derived.length).toBeGreaterThan(0);

    // Seed a prepared handover and verify forget removes it.
    savePreparedHandover(app.store, {
      conversationId: conv,
      botId: bot,
      firstEntry: userEntry.id,
      lastEntry: userEntry.id,
      startedAt: 1,
      endedAt: 2,
      body: '## 标题\n待清理交接',
      model: 'fixture-chat',
      inputTokens: 10,
      outputTokens: 5,
      cacheRead: 0,
      cacheWrite: 0,
      durationMs: 10,
      notesSnapshot: {},
      createdAt: Date.now(),
    });
    expect(getPreparedHandover(app.store, conv)).toBeDefined();
    const plan = app.runtime.memory.privacy.preview(bot, { query: 'MEM-EP-1' });
    app.runtime.memory.forget(bot, { query: 'MEM-EP-1' }, plan.revision);
    expect(getPreparedHandover(app.store, conv)).toBeUndefined();

    // Group delete removes prepared handovers for group execution conversations.
    const group = app.groups.handle(
      'create',
      { name: '清理交接群', memberIds: [bot], clientId: 'grp-handover-create' },
      { session: app.store.session },
    ) as { id: string };
    const groupConv = app.store.createConversation(bot, '群交接会话');
    const groupTask = app.store.accept(groupConv, '群任务', 'grp-handover-task');
    app.store.run("UPDATE tasks SET status='succeeded',ended_at=? WHERE id=?", now(), groupTask);
    const rootId = id();
    app.store.insert('group_roots', { id: rootId, used: 0, stopped: 0, session_id: app.store.session });
    app.store.insert('group_task_origins', { task_id: groupTask, root_id: rootId, group_id: group.id, execution: 1 });
    savePreparedHandover(app.store, {
      conversationId: groupConv,
      botId: bot,
      firstEntry: 'e1',
      lastEntry: 'e2',
      startedAt: 1,
      endedAt: 2,
      body: '## 标题\n群交接',
      model: 'fixture-chat',
      inputTokens: 1,
      outputTokens: 1,
      cacheRead: 0,
      cacheWrite: 0,
      durationMs: 1,
      notesSnapshot: {},
      createdAt: now(),
    });
    expect(getPreparedHandover(app.store, groupConv)).toBeDefined();
    app.groups.handle('delete', { groupId: group.id, version: 1, clientId: 'grp-handover-del' }, { session: app.store.session });
    expect(getPreparedHandover(app.store, groupConv)).toBeUndefined();

    // Assistant deletion removes prepared handovers for the deleted bot.
    const disposable = app.store.createBot('待删交接助手');
    const dispConv = app.agents.mainConversation(disposable);
    savePreparedHandover(app.store, {
      conversationId: dispConv,
      botId: disposable,
      firstEntry: 'e1',
      lastEntry: 'e2',
      startedAt: 1,
      endedAt: 2,
      body: '## 标题\n旧助手交接',
      model: 'fixture-chat',
      inputTokens: 1,
      outputTokens: 1,
      cacheRead: 0,
      cacheWrite: 0,
      durationMs: 1,
      notesSnapshot: {},
      createdAt: now(),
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
    await api('bots/lifecycle/execute', { requestId: 'del-bot-handover', previewId: preview.previewId });
    const deadline = realNow() + 20_000;
    while (realNow() < deadline) {
      if ((await api('bots/lifecycle/operations/del-bot-handover')).status === 'completed') break;
      await sleep(30);
    }
    expect(app.store.get('SELECT COUNT(*) n FROM conversation_handovers WHERE bot_id=?', disposable)!.n).toBe(0);

    // Migration 135 -> 136 creates conversation_handovers and allows maintenance_runs.reason='prepare'.
    app.store.db.exec('DROP TABLE conversation_handovers; DELETE FROM schema_migrations WHERE version=136;');
    const reopened = new CoreStore(app.store.dir, app.store.key, 'synthetic-token');
    try {
      expect(reopened.get("SELECT name FROM sqlite_master WHERE type='table' AND name='conversation_handovers'")).toBeDefined();
      expect(String(reopened.get("SELECT sql FROM sqlite_schema WHERE type='table' AND name='maintenance_runs'")?.sql)).toContain("'prepare'");
    } finally {
      reopened.close();
    }
  }, 120_000);
});
