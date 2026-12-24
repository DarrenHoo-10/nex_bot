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
  HANDOVER_FOREGROUND_EXTENDED_TIMEOUT_MS,
  HANDOVER_FOREGROUND_TIMEOUT_MS,
  HANDOVER_INSTRUCTION,
  HANDOVER_PREPARE_MAX_AGE_MS,
  HANDOVER_PREPARE_NEW_TOKENS,
  buildHandoverEntryIndex,
  handoverMinOutputReserve,
  handoverReasoning,
  parseHandover,
  unwrapCodeFence,
} from './handover-format.ts';
import {
  getPreparedHandover,
  savePreparedHandover,
} from './handover.ts';
import {
  MAINTAIN_IDLE_MS,
  branchOf,
  episodeStart,
  handoverKeepCut,
  newTokensSinceLastHandover,
  projectEntries,
} from './context-tools.ts';
import { applyModelNoteChanges, listActiveNoteItems, promoteHandoverRules } from './note-items.ts';
import { StockHistory, type HistoryTransport } from './stock-history.ts';
import { archiveText, episodeText } from './episodes.ts';
import { tokens } from './token-estimate.ts';

type Fake = Awaited<ReturnType<typeof startFakePersonalMemory>>;
type App = Awaited<ReturnType<typeof createPersonalApp>>;
type Fixture = { root: string; fake: Fake; app: App; bot: string };

const fixtures: Fixture[] = [];
const HOUR = 3_600_000;
const DAY = 24 * HOUR;
// ~9,600 tokens: exceeds HANDOVER_PREPARE_NEW_TOKENS (8,000) for foreground handover tests.
const topicBulk = (label: string) => `${label} ` + '背景资料'.repeat(1600);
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
    await turn(app, bot, topicBulk('请以后不要自动部署，先汇报结果。'), 'attach-1');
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
    // Entry index includes user entry with MM-DD HH:mm timestamp and summary snippet.
    expect(handoverPayload).toMatch(new RegExp(`entry:${userEntry.id} 主人 \\d{2}-\\d{2} \\d{2}:\\d{2}：请以后不要自动部署`));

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
      gatheredAt: Date.now(),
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
      gatheredAt: Date.now(),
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
      gatheredAt: Date.now(),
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
    await turn(idleFx.app, idleFx.bot, topicBulk('IDLE-ONE'), 'idle-1');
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

    await turn(app, bot, topicBulk('MEM-EP-1：决定用 Redis 缓存并检查端口 6379'), 'mem-ep-1');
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
      gatheredAt: Date.now(),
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
      gatheredAt: now(),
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
      gatheredAt: now(),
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

    // Migration 135 -> 136 creates conversation_handovers (with gathered_at) and allows maintenance_runs.reason='prepare'.
    app.store.db.exec('DROP TABLE conversation_handovers; DELETE FROM schema_migrations WHERE version=136;');
    const reopened = new CoreStore(app.store.dir, app.store.key, 'synthetic-token');
    try {
      expect(reopened.get("SELECT name FROM sqlite_master WHERE type='table' AND name='conversation_handovers'")).toBeDefined();
      expect(reopened.get("SELECT 1 FROM pragma_table_info('conversation_handovers') WHERE name='gathered_at'")).toBeDefined();
      expect(String(reopened.get("SELECT sql FROM sqlite_schema WHERE type='table' AND name='maintenance_runs'")?.sql)).toContain("'prepare'");
    } finally {
      reopened.close();
    }
  }, 120_000);
});

describe('Review fixes: entry index, headings, reserve, heartbeats, thresholds, overlap, rules, auxiliary model, and startup stagger', () => {
  it('builds one-line entry index with timestamps, omits tool-only assistant entries, marks failed tools, collapses newlines, and redacts secrets', () => {
    const manager = SessionManager.inMemory('/handover-index-test');
    const u1 = manager.appendCustomMessageEntry(
      'nex.input',
      '第一行主人要求\n第二行补充说明：不要自动部署，总共超过四十个字符用来验证截断边界零一二三四五六七八九十',
      false,
      { inputId: 'i1', hash: 'h1', seq: 1 },
    );
    const toolOnlyAssistant = manager.appendMessage({
      role: 'assistant',
      stopReason: 'toolUse',
      timestamp: 2,
      content: [
        { type: 'thinking', thinking: '内部思考不应出现在索引里' },
        { type: 'toolCall', id: 'tc-ok', name: 'broker', arguments: { action: 'device.exec', cmd: 'ls' } },
        { type: 'toolCall', id: 'tc-fail', name: 'broker', arguments: { action: 'web.fetch', url: 'https://example.test' } },
      ],
    } as never);
    const trOk = manager.appendMessage({
      role: 'toolResult',
      toolCallId: 'tc-ok',
      toolName: 'broker',
      timestamp: 3,
      isError: false,
      content: [{ type: 'text', text: '{"ok":true,"out":"line1\\nline2 这里有很多输出用来验证三十字截断效果"}' }],
    });
    const trFail = manager.appendMessage({
      role: 'toolResult',
      toolCallId: 'tc-fail',
      toolName: 'broker',
      timestamp: 4,
      isError: true,
      content: [{ type: 'text', text: 'HTTP 504\n网关超时' }],
    });
    const aText = manager.appendMessage({
      role: 'assistant',
      stopReason: 'stop',
      timestamp: 5,
      content: [{ type: 'text', text: '已查完设备\n结果正常，下面继续整理后续步骤和验证清单详情' }],
    } as never);
    const uSecret = manager.appendCustomMessageEntry(
      'nex.input',
      '临时贴一下 key：sk-1234567890abcdefghijklmnop 请别存下来',
      false,
      { inputId: 'i2', hash: 'h2', seq: 2 },
    );
    const aMasked = manager.appendMessage({
      role: 'assistant',
      stopReason: 'stop',
      timestamp: 6,
      content: [{ type: 'text', text: '已使用配置 api_key: [已隐藏:prod] 访问成功，并替换掉 RAW_VAULT_TOKEN' }],
    } as never);

    const all = [manager.getHeader()!, ...manager.getEntries()] as FileEntry[];
    const lines = buildHandoverEntryIndex(projectEntries(all), {
      formatTime: () => '12-24 09:30',
      mask: (text) => text.replace(/RAW_VAULT_TOKEN/g, '[已隐藏:vault]'),
    });

    // User entry carries MM-DD HH:mm timestamp, newlines collapsed, truncated at 40 chars.
    const u1Line = lines.find((line) => line.startsWith(`entry:${u1} `))!;
    expect(u1Line).toBeDefined();
    expect(u1Line).toMatch(new RegExp(`^entry:${u1} 主人 12-24 09:30：第一行主人要求 第二行补充说明`));
    expect(u1Line).not.toContain('\n');
    expect(u1Line.endsWith('…')).toBe(true);

    // Assistant entry with only thinking + toolCalls (no text) is omitted.
    expect(lines.some((line) => line.includes(`entry:${toolOnlyAssistant}`))).toBe(false);

    // Successful & failed tool results show resolved action, failure marker, and 30-char summary.
    const okLine = lines.find((line) => line.startsWith(`entry:${trOk} `))!;
    expect(okLine).toContain(`entry:${trOk} 工具 device.exec：`);
    expect(okLine).not.toContain('失败');
    const failLine = lines.find((line) => line.startsWith(`entry:${trFail} `))!;
    expect(failLine).toBe(`entry:${trFail} 工具 web.fetch（失败）：HTTP 504 网关超时`);

    // Assistant text reply shows `你：` and 30-char summary with newlines collapsed.
    const aLine = lines.find((line) => line.startsWith(`entry:${aText} `))!;
    expect(aLine).toContain(`entry:${aText} 你：已查完设备 结果正常`);
    expect(aLine.endsWith('…')).toBe(true);

    // Raw secret is omitted; already-masked placeholder is kept; vault masker runs cleanly.
    const secretLine = lines.find((line) => line.startsWith(`entry:${uSecret} `))!;
    expect(secretLine).toBe(`entry:${uSecret} 主人 12-24 09:30：[含密钥已省略]`);
    expect(secretLine).not.toContain('sk-1234567890');
    const maskedLine = lines.find((line) => line.startsWith(`entry:${aMasked} `))!;
    expect(maskedLine).toContain('[已隐藏:prod]');
    expect(maskedLine).toContain('[已隐藏:vault]');
    expect(maskedLine).not.toContain('RAW_VAULT_TOKEN');
  });

  it('tolerates code-fenced handovers, numbered headings, and parenthetical heading notes', () => {
    const known = new Set(['u1']);
    const validUsers = new Set(['entry:u1']);
    const fenced = [
      '```markdown',
      '## 一、标题（简述）',
      '容错标题测试',
      '## 2. 要求（补充）',
      `- 严禁跳过静态检查 entry:u1`,
      '## （三）已定 (最终结论)：',
      `- 维持流式通道（原因：避免 100 秒断流） entry:u1`,
      '## 4）没做完（待跟进）',
      `- 补齐测试 entry:u1`,
      '## 5、做过（含结果）',
      `- ［成功］检查代码 entry:u1`,
      '## 6. 确切信息',
      `- 分支 feat/handover-note entry:u1`,
      '```',
    ].join('\n');

    expect(unwrapCodeFence(fenced).startsWith('## 一、标题')).toBe(true);
    const parsed = parseHandover(fenced, { known, validUserEntryRefs: validUsers, originalTokens: 5000 });
    expect(parsed.archive.title).toBe('容错标题测试');
    expect(parsed.promotedRules).toEqual([{ text: '严禁跳过静态检查', source: 'entry:u1' }]);
    expect(parsed.archive.decisions).toEqual([{ decision: '维持流式通道 entry:u1', reason: '避免 100 秒断流' }]);
    expect(parsed.archive.openItems).toEqual(['补齐测试 entry:u1']);
    expect(parsed.archive.operations).toHaveLength(1);
    expect(parsed.archive.operations[0].outcome).toBe('success');
    expect(parsed.body).not.toContain('```');
  });

  it('never re-adds deleted rules or pre-edit rule history texts when promoting handover rules', async () => {
    const { app, bot } = await fixture();
    const conv = conversationOf(app, bot);
    await turn(app, bot, '规则测试基线', 'rule-dedupe-1');
    const taskId = String(app.store.get('SELECT id FROM tasks WHERE conversation_id=? LIMIT 1', conv)!.id);
    const userEntry = stored(app, conv).find((entry) => entry.type === 'custom_message' && entry.customType === 'nex.input')!;
    const ref = `entry:${userEntry.id}`;

    // Add r1 and edit it (archiving "旧版规矩一" into conversation_note_item_history); add r2 and delete it.
    applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: conv,
      botId: bot,
      taskId,
      args: {
        scope: 'context',
        changes: [
          { op: 'add', kind: 'rule', text: '旧版规矩一', source: ref },
          { op: 'add', kind: 'rule', text: '已删除规矩二', source: ref },
        ],
      },
      canMutateRule: true,
    });
    applyModelNoteChanges(app.store, app.runtime.projection, {
      conversationId: conv,
      botId: bot,
      taskId,
      args: {
        scope: 'context',
        changes: [
          { op: 'edit', id: 'r1', text: '新版规矩一', source: ref },
          { op: 'remove', id: 'r2', reason: '主人取消了这条要求', source: ref },
        ],
      },
      canMutateRule: true,
    });

    const added = promoteHandoverRules(app.store, {
      conversationId: conv,
      botId: bot,
      owner: 'handover-test',
      validUserEntryRefs: new Set([ref]),
      rules: [
        { text: '旧版规矩一', source: ref },
        { text: '新版规矩一', source: ref },
        { text: '已删除规矩二', source: ref },
        { text: '全新规矩三', source: ref },
      ],
    });
    expect(added).toEqual(['r3']);
    expect(listActiveNoteItems(app.store, conv).map((item) => item.text)).toEqual(['新版规矩一', '全新规矩三']);
  }, 60_000);

  it('captures background job reports arriving after preparation and before activation in the next handover', async () => {
    const { app, fake, bot } = await fixture({ contextWindow: 200_000, contextBudget: 180_000 });
    const conv = conversationOf(app, bot);
    await turn(app, bot, 'BETWEEN-1 ' + '背景资料'.repeat(2400), 'between-1');
    await turn(app, bot, 'BETWEEN-2 ' + '背景资料'.repeat(2400), 'between-2');

    // Step 1: Background prepares Handover 1 at T1.
    app.runtime.clock = () => Date.now() + 51 * 60_000;
    app.runtime.scheduleMaintenance(conv);
    await finishedMaintenance(app, 1);
    const prepared = getPreparedHandover(app.store, conv)!;
    expect(prepared).toBeDefined();
    expect(prepared.gatheredAt).toBeGreaterThan(0);

    // Step 2: A background job finishes AFTER preparation (gatheredAt) and BEFORE user returns to activate it.
    advance(2 * HOUR);
    const bg = app.jobs.start({ botId: bot, title: '离开期间完成的任务', prompt: '核查磁盘', sourceKey: 'between-prep-activate' });
    const bgMsgId = app.agents.publishReport(bot, 'assistant', 'result', '后台任务「离开期间完成的任务」\n磁盘余量 42GB', 'job-report:rep-between-1', bg.taskId)!;
    const reportCreatedAt = prepared.gatheredAt + 60_000;
    app.store.insert('agent_job_reports', {
      id: 'rep-between-1',
      job_id: bg.jobId,
      task_id: bg.taskId,
      state: 'ready',
      summary: '磁盘余量 42GB',
      question: null,
      waiting_for: null,
      automatic: 0,
      detail: 'BETWEEN-REPORT-DETAIL：/data 剩余 42GB，无异常',
      message_id: bgMsgId,
      created_at: reportCreatedAt,
    });

    // Step 3: User returns after 6h total -> Handover 1 activates with context_checkpoints.created_at === prepared.gatheredAt.
    advance(5 * HOUR);
    app.runtime.clock = () => Date.now();
    await turn(app, bot, topicBulk('BETWEEN-3：回来继续工作'), 'between-3');
    const cp = app.store.get('SELECT created_at FROM context_checkpoints WHERE conversation_id=? ORDER BY rowid DESC LIMIT 1', conv)!;
    expect(Number(cp.created_at)).toBe(prepared.gatheredAt);

    // Step 4: Next handover request MUST include the report that arrived between prepare and activate.
    app.agents.newTopic(bot);
    await turn(app, bot, 'BETWEEN-4：切换新话题', 'between-4');
    const lastHandover = handovers(fake).at(-1)!;
    const payload = JSON.stringify(lastHandover.messages);
    expect(payload).toContain('离开期间完成的任务');
    expect(payload).toContain('BETWEEN-REPORT-DETAIL');
  }, 180_000);

  it('does not collapse unmodified content when maxOutputTokens is very large, and keeps heartbeat-only streams alive past idle timeout', async () => {
    // Unit check for handoverMinOutputReserve.
    expect(handoverMinOutputReserve(200_000, 128_000)).toBe(30_000);
    expect(handoverMinOutputReserve(1_000_000, 128_000)).toBe(32_000);
    expect(handoverMinOutputReserve(16_000, 8_000)).toBe(2_400);
    expect(handoverMinOutputReserve(200_000, 8_000)).toBe(8_000);

    // E2E: large maxOutputTokens (64k on 100k window) at ~60% usage -> remaining ~40k >= minReserve (15k) -> NO collapse!
    const { app, fake, bot } = await fixture({ contextWindow: 100_000, maxOutputTokens: 64_000 });
    const doc = app.runtime.memory.write(bot, { title: '大文档', content: 'LARGE-RESERVE-DOC ' + '大段资料'.repeat(2000) });
    fake.scripts.push({ action: 'memory.read', args: { documentId: doc.documentId } }, '第一轮完成', '第二轮完成', '新话题回答');
    await turn(app, bot, 'RESERVE-1 ' + '补充说明'.repeat(3000), 'reserve-1');
    await turn(app, bot, 'RESERVE-2 ' + '补充说明'.repeat(2000), 'reserve-2');
    const conv = conversationOf(app, bot);

    // Also exercise Item 4 (heartbeat chunks keep the stream alive past handoverIdleTimeoutMs = 250ms).
    app.runtime.handoverIdleTimeoutMs = 250;
    fake.setOverride((body) =>
      isHandoverRequest(body)
        ? sseHandoverResponse('## 标题\n大输出上限与心跳保活\n## 已定\n- 未收起原文且心跳不断流', {
            heartbeats: { count: 7, intervalMs: 80, frame: ': keep-alive\n\n' },
          })
        : undefined,
    );
    app.agents.newTopic(bot);
    await turn(app, bot, 'RESERVE-3：新话题', 'reserve-3');

    const req = handovers(fake).at(-1)!;
    expect(req).toBeDefined();
    // Output cap adapts to available headroom rather than collapsing to fit 64,000.
    expect(Number(req.max_tokens)).toBeGreaterThanOrEqual(15_000);
    expect(Number(req.max_tokens)).toBeLessThanOrEqual(64_000);
    const payload = JSON.stringify(req.messages);
    expect(payload).toContain('LARGE-RESERVE-DOC');
    expect(payload).not.toContain('工具结果已收起');
    expect(stored(app, conv).some((entry) => entry.type === 'context_edit')).toBe(false);
    expect(app.store.all('SELECT * FROM conversation_episodes WHERE conversation_id=?', conv)).toHaveLength(1);
  }, 180_000);

  it('skips foreground handover below 8,000 calibrated tokens, and keeps consecutive episode archive ranges non-overlapping', async () => {
    // Part 1: Foreground newTopic below 8,000 tokens does NOT call the model and keeps original context.
    const smallFx = await fixture({ contextWindow: 120_000 });
    await turn(smallFx.app, smallFx.bot, 'SHORT-TOPIC-1：不到八千字', 'short-topic-1');
    smallFx.app.agents.newTopic(smallFx.bot);
    await turn(smallFx.app, smallFx.bot, 'SHORT-TOPIC-2：切换新话题', 'short-topic-2');
    expect(handovers(smallFx.fake)).toHaveLength(0);
    expect(smallFx.app.store.all('SELECT * FROM conversation_episodes')).toHaveLength(0);
    expect(withoutSystem(chatCalls(smallFx.fake).at(-1)!)).toContain('SHORT-TOPIC-1');

    // Part 2: Unit check of episodeStart advancing past sourceLast when tail turns are kept.
    const mgr = SessionManager.inMemory('/non-overlap-unit');
    const e1 = mgr.appendCustomMessageEntry('nex.input', 't1', false, { inputId: '1', hash: 'h', seq: 1 });
    const e2 = mgr.appendMessage({ role: 'assistant', content: [{ type: 'text', text: 'a1' }], stopReason: 'stop', timestamp: 1 } as never);
    const e3 = mgr.appendCustomMessageEntry('nex.input', 't2', false, { inputId: '2', hash: 'h', seq: 2 });
    const e4 = mgr.appendMessage({ role: 'assistant', content: [{ type: 'text', text: 'a2' }], stopReason: 'stop', timestamp: 2 } as never);
    mgr.appendCompaction('HANDOVER-1', e3, 500, { sourceFirst: e1, sourceLast: e4, episode: 'ep-1' } as never);
    const e5 = mgr.appendCustomMessageEntry('nex.input', 't3', false, { inputId: '3', hash: 'h', seq: 3 });
    const e6 = mgr.appendMessage({ role: 'assistant', content: [{ type: 'text', text: 'a3' }], stopReason: 'stop', timestamp: 3 } as never);
    const allUnit = [mgr.getHeader()!, ...mgr.getEntries()] as FileEntry[];
    const comp = mgr.getEntries().find((entry) => entry.type === 'compaction')!;
    expect(e2).toBeTruthy();
    expect(episodeStart(allUnit, comp, e6)).toBe(e5);

    // Part 3: E2E mid-turn fold writes details.episode (without consuming topic mark) and subsequent handover does not overlap.
    const seqFx = await fixture({ contextWindow: 64_000, maxOutputTokens: 4096 });
    const conv = conversationOf(seqFx.app, seqFx.bot);
    await turn(seqFx.app, seqFx.bot, 'SEQ-1 ' + '合成资料'.repeat(4700), 'seq-1');
    await turn(seqFx.app, seqFx.bot, 'SEQ-2 ' + '合成资料'.repeat(4700), 'seq-2');
    // Mid-turn fold closed Episode 1 and wrote `details.episode` on the compaction entry.
    const firstCompaction = stored(seqFx.app, conv).find((entry) => entry.type === 'compaction');
    expect(firstCompaction).toBeDefined();
    expect((firstCompaction?.type === 'compaction' ? (firstCompaction.details as { episode?: string } | undefined)?.episode : undefined)).toBeTruthy();
    expect(seqFx.app.store.all('SELECT * FROM conversation_episodes WHERE conversation_id=?', conv)).toHaveLength(1);
    // Add another >8k turn and trigger second handover via newTopic.
    await turn(seqFx.app, seqFx.bot, topicBulk('SEQ-3：后续新内容'), 'seq-3');
    seqFx.app.agents.newTopic(seqFx.bot);
    await turn(seqFx.app, seqFx.bot, 'SEQ-4：新话题', 'seq-4');
    const eps = seqFx.app.store.all('SELECT first_entry,last_entry FROM conversation_episodes WHERE conversation_id=? ORDER BY created_at ASC, rowid ASC', conv);
    expect(eps).toHaveLength(2);
    const branchIds = branchOf(stored(seqFx.app, conv)).map((entry) => entry.id);
    expect(branchIds.indexOf(String(eps[1].first_entry))).toBeGreaterThan(branchIds.indexOf(String(eps[0].last_entry)));
  }, 180_000);

  it('uses shared auxiliaryModel (memory model + fallback) for Stock manual compaction instead of switching to chat model', async () => {
    const { app, fake, bot } = await fixture({ contextWindow: 120_000, maxOutputTokens: 8192 });
    app.store.saveConfig({ provider: 'openai', endpoint: fake.origin + '/v1', model: 'fixture-memory', contextWindow: 32_000, maxOutputTokens: 4096 });
    app.store.saveConfig({ provider: 'openai', endpoint: fake.origin + '/v1', model: 'fixture-chat', contextWindow: 120_000, maxOutputTokens: 8192 });

    // Without memory model configured, auxiliaryModel falls back to the bot's chat model.
    expect(app.runtime.memory.personal.auxiliaryModel(bot).model).toBe('fixture-chat');

    // With memory model configured, auxiliaryModel selects it (and StockHistory.compact uses it).
    app.runtime.memory.personal.saveGlobal({ version: 0, enabled: false, model: 'fixture-memory' });
    const aux = app.runtime.memory.personal.auxiliaryModel(bot);
    expect(aux.model).toBe('fixture-memory');
    expect(aux.window).toBe(32_000);

    app.store.insert('user_sessions', {
      id: 'stock-owner',
      workspace_id: app.store.workspace,
      user_id: app.store.owner,
      token_hash: 'h-stock-owner',
      protocol: 'local',
      revocation_mode: 'local',
      created_at: Date.now(),
      expires_at: Date.now() + HOUR,
    });
    const events = Array.from({ length: 14 }, (_, idx) => ({
      id: idx + 1,
      cursor: idx + 1,
      sessionId: 'legacy-stock',
      role: (idx % 2 === 0 ? 'user' : 'assistant') as 'user' | 'assistant',
      content: `stock research ${idx + 1} ` + 'evidence '.repeat(80),
      createdAt: 1_700_000_000_000 + idx,
    }));
    const transport: HistoryTransport = {
      historyScope: async () => ({ issuer: 'https://identity.example.test', subject: 'stock-owner', instanceId: 'stock-aux' }),
      historyPage: async (_session, after, limit) => {
        const rows = events.filter((row) => row.cursor > after).slice(0, limit);
        return { messages: rows, nextCursor: rows.at(-1)?.cursor ?? after, hasMore: false, cursorVersion: 2 };
      },
    };
    const stockHistory = new StockHistory(app.store, app.agents, app.runtime, transport);
    try {
      await stockHistory.sync('stock-owner');
      const before = fake.requests.length;
      const compacted = await stockHistory.compact('stock-owner', 'legacy-stock');
      expect(compacted.compacted).toBe(true);
      const compactCall = fake.requests.slice(before).find((req) => !req.stream);
      expect(compactCall?.model).toBe('fixture-memory');
    } finally {
      await stockHistory.close();
    }
  }, 60_000);

  it('limits prepare to conversations active within 3 days (leaving budget unrestricted) and staggers startup maintenance by 30s each', async () => {
    const { app, bot } = await fixture({ contextWindow: 200_000, contextBudget: 180_000 });
    expect(HANDOVER_PREPARE_MAX_AGE_MS).toBe(3 * DAY);

    // Create 3 topic conversations that all qualify for `prepare` (>8k new tokens, below S).
    const t1 = await topicTurn(app, bot, 'STAGGER-1 ' + '准备资料'.repeat(4800), 'stagger-1');
    const t2 = await topicTurn(app, bot, 'STAGGER-2 ' + '准备资料'.repeat(4800), 'stagger-2');
    const t3 = await topicTurn(app, bot, 'STAGGER-3 ' + '准备资料'.repeat(4800), 'stagger-3');
    // Create 1 old topic (> 3 days idle) for `prepare` -> must be excluded.
    const oldPrep = await topicTurn(app, bot, 'OLD-PREP ' + '准备资料'.repeat(4800), 'old-prep');

    // Age t1/t2/t3 by 2 hours (eligible, long idle), and oldPrep by 4 days (> 3 days).
    const ageConv = (conversationId: string, ageMs: number) => {
      app.store.run('UPDATE model_invocations SET finished_at=finished_at-? WHERE run_id IN (SELECT id FROM task_runs WHERE conversation_id=?)', ageMs, conversationId);
      app.store.run('UPDATE tasks SET created_at=created_at-?,ended_at=ended_at-? WHERE conversation_id=?', ageMs, ageMs, conversationId);
    };
    for (const c of [t1.conversationId, t2.conversationId, t3.conversationId]) ageConv(c, 2 * HOUR);
    ageConv(oldPrep.conversationId, 4 * DAY);

    expect(app.runtime.maintenancePlan(oldPrep.conversationId)).toBeUndefined();

    // Budget (above S) is NOT restricted by the 3-day window.
    const budgetFx = await fixture({ contextWindow: 200_000, contextBudget: 8_000 });
    const budgetConv = conversationOf(budgetFx.app, budgetFx.bot);
    await turn(budgetFx.app, budgetFx.bot, 'OLD-BUDGET-1 ' + '内容'.repeat(300), 'old-budget-1');
    await turn(budgetFx.app, budgetFx.bot, 'OLD-BUDGET-2', 'old-budget-2');
    budgetFx.app.store.run('UPDATE model_invocations SET finished_at=finished_at-?', 4 * DAY);
    budgetFx.app.store.run('UPDATE tasks SET created_at=created_at-?,ended_at=ended_at-?', 4 * DAY, 4 * DAY);
    expect(budgetFx.app.runtime.maintenancePlan(budgetConv)?.verdict.reason).toBe('budget');

    // Startup maintenance staggers armed conversations: 1st = maintenanceStartup, 2nd = +30s, 3rd = +60s.
    for (const c of [t1.conversationId, t2.conversationId, t3.conversationId, oldPrep.conversationId]) {
      app.runtime.clearMaintenanceTimer(c);
    }
    const fixedNow = Date.now();
    app.runtime.clock = () => fixedNow;
    app.runtime.scheduleStartupMaintenance();

    expect(app.runtime.maintenanceDue.has(oldPrep.conversationId)).toBe(false);
    const dues = [t1.conversationId, t2.conversationId, t3.conversationId]
      .map((c) => app.runtime.maintenanceDue.get(c)!)
      .sort((a, b) => a - b);
    expect(dues).toHaveLength(3);
    expect(dues[0]).toBe(fixedNow + app.runtime.maintenanceStartup);
    expect(dues[1] - dues[0]).toBe(30_000);
    expect(dues[2] - dues[1]).toBe(30_000);
  }, 180_000);
});

describe('Trial-run fixes (items 12-15): one-off rule boundary, dangling 出处 cleanup, unknown ref stripping, foreground reasoning & 3m->5m timeout', () => {
  it('excludes one-off tasks from `## 要求` in HANDOVER_INSTRUCTION, cleans dangling 出处/punctuation in rules, and strips fabricated entry refs everywhere without empty brackets', () => {
    // Item 12: HANDOVER_INSTRUCTION distinguishes long-term rules from one-off tasks and task-scoped limits.
    expect(HANDOVER_INSTRUCTION).toContain('只写以后还要遵守的要求、做事方式和明确不许做的事');
    expect(HANDOVER_INSTRUCTION).toContain('一次性的任务不算');
    expect(HANDOVER_INSTRUCTION).toContain('没办完的写进“没做完”');
    expect(HANDOVER_INSTRUCTION).toContain('办完的写进“做过”');
    expect(HANDOVER_INSTRUCTION).toContain('只对当前这件事有效的限制，写进“没做完”对应条目里');

    // Items 13 & 15: cleanRuleText drops dangling "出处"/"（出处：）"/extra punctuation; unknown entry:<id> stripped cleanly.
    const known = new Set(['u1', 't1']);
    const validUsers = new Set(['entry:u1']);
    const output = [
      '## 标题',
      '排查 157 账号登录与发布（entry:fake0）',
      '',
      '## 要求',
      '- 遇到大改动先不处理具体问题。出处 entry:u1',
      '- 严禁直接推主分支（出处：） entry:u1',
      '- 汇报要简洁，出处：entry:u1, entry:fake1',
      '- 写文档要标明出处 entry:u1',
      '- 无真实出处的约束（出处：entry:fake2）',
      '- 编造引用的约束 [entry:fake3]',
      '',
      '## 已定',
      '- 先停掉定时巡检（原因：太吵，entry:fake4） entry:u1',
      '- 采用灰度发布（entry:fake5）',
      '',
      '## 没做完',
      '- 验证 157 账号权限（出处：entry:fake6）',
      '- 对照日志（entry:fake7, entry:t1）',
      '',
      '## 做过',
      '- ［成功］检查状态 entry:fake8',
      '- ［失败］拉取镜像（entry:fake9） entry:t1',
      '',
      '## 确切信息',
      '- 端口 8799（entry:fake10）',
      '- entry:fake11',
    ].join('\n');

    const parsed = parseHandover(output, { known, validUserEntryRefs: validUsers, originalTokens: 5000 });

    // Item 13: no dangling 出处 or empty source wrappers; genuine phrase "标明出处" preserved.
    expect(parsed.promotedRules).toEqual([
      { text: '遇到大改动先不处理具体问题。', source: 'entry:u1' },
      { text: '严禁直接推主分支', source: 'entry:u1' },
      { text: '汇报要简洁', source: 'entry:u1' },
      { text: '写文档要标明出处', source: 'entry:u1' },
    ]);

    // Item 15: fabricated refs gone from body, kept rules, and every archive field; no empty brackets left behind.
    expect(parsed.archive.title).toBe('排查 157 账号登录与发布');
    expect(parsed.keptRuleLines).toEqual([
      '- 无真实出处的约束',
      '- 编造引用的约束',
    ]);
    expect(parsed.archive.decisions).toEqual([
      { decision: '先停掉定时巡检 entry:u1', reason: '太吵' },
      { decision: '采用灰度发布', reason: '' },
    ]);
    expect(parsed.archive.openItems).toEqual([
      '验证 157 账号权限',
      '对照日志（entry:t1）',
    ]);
    expect(parsed.archive.operations.map((op) => ({ outcome: op.outcome, operation: op.operation }))).toEqual([
      { outcome: 'success', operation: '检查状态' },
      { outcome: 'failure', operation: '拉取镜像 entry:t1' },
    ]);
    expect(parsed.archive.refs).toEqual(['entry:u1', 'entry:t1']);

    const serialized = JSON.stringify({
      body: parsed.body,
      promotedRules: parsed.promotedRules,
      keptRuleLines: parsed.keptRuleLines,
      archive: parsed.archive,
    });
    expect(serialized).not.toMatch(/entry:fake\d+/);
    expect(serialized).not.toContain('（）');
    expect(serialized).not.toContain('()');
    expect(serialized).not.toContain('[]');
    expect(serialized).not.toContain('（出处：）');
    expect(parsed.body).toContain('- 端口 8799');
    expect(parsed.body).not.toContain('- \n');
  });

  it('lowers OpenAI foreground handover reasoning to low (preserving off, Anthropic, and background) and extends foreground timeout from 3m to 5m only once body text streams', async () => {
    // Unit checks for Item 14 reasoning selection and timeout constants.
    expect(HANDOVER_FOREGROUND_TIMEOUT_MS).toBe(3 * 60_000);
    expect(HANDOVER_FOREGROUND_EXTENDED_TIMEOUT_MS).toBe(5 * 60_000);
    expect(handoverReasoning('openai', 'high', false)).toBe('low');
    expect(handoverReasoning('openai', 'medium', false)).toBe('low');
    expect(handoverReasoning('openai', 'max', false)).toBe('low');
    expect(handoverReasoning('openai', 'off', false)).toBeUndefined();
    expect(handoverReasoning('openai', undefined, false)).toBeUndefined();
    expect(handoverReasoning('anthropic', 'high', false)).toBe('high');
    expect(handoverReasoning('anthropic', 'max', false)).toBe('max');
    expect(handoverReasoning('anthropic', 'off', false)).toBeUndefined();
    expect(handoverReasoning('openai', 'high', true)).toBe('high');
    expect(handoverReasoning('anthropic', 'high', true)).toBe('high');

    // E2E Part 1: OpenAI foreground handover lowers high -> low, while background prepare keeps high, and off stays unset.
    const { app, fake, bot } = await fixture({ contextWindow: 200_000, contextBudget: 180_000 });
    const connId = String(app.store.defaultConnection()!.id);
    app.store.saveBotModel(bot, { connectionId: connId, model: 'fixture-chat', reasoning: 'high', version: 0 });

    await turn(app, bot, topicBulk('REASON-1：开启高思考'), 'reason-1');
    expect(chatCalls(fake).at(-1)!.reasoning_effort).toBe('high');

    // Foreground newTopic handover -> OpenAI lowers to `low`.
    app.agents.newTopic(bot);
    await turn(app, bot, topicBulk('REASON-2：前台交接应降到 low'), 'reason-2');
    expect(handovers(fake)).toHaveLength(1);
    expect(handovers(fake)[0].reasoning_effort).toBe('low');

    // Background prepare handover -> keeps conversation's `high`.
    const conv = conversationOf(app, bot);
    app.runtime.clock = () => Date.now() + 51 * 60_000;
    app.runtime.scheduleMaintenance(conv);
    await finishedMaintenance(app, 1);
    expect(handovers(fake)).toHaveLength(2);
    expect(handovers(fake)[1].reasoning_effort).toBe('high');

    // When conversation reasoning is `off`, foreground handover leaves reasoning_effort unset.
    const offBot = app.store.createBot('关闭思考助手');
    app.store.saveBotModel(offBot, { connectionId: connId, model: 'fixture-chat', reasoning: 'off', version: 0 });
    app.runtime.clock = () => Date.now();
    await turn(app, offBot, topicBulk('REASON-OFF-1'), 'reason-off-1');
    app.agents.newTopic(offBot);
    await turn(app, offBot, 'REASON-OFF-2', 'reason-off-2');
    expect(handovers(fake).at(-1)!.reasoning_effort).toBeUndefined();

    // E2E Part 2: Foreground 3m -> 5m extension (shortened to 250ms soft / 700ms extended / 500ms idle).
    const extFx = await fixture({ contextWindow: 120_000 });
    extFx.app.runtime.handoverForegroundTimeoutMs = 250;
    extFx.app.runtime.handoverForegroundExtendedTimeoutMs = 700;
    extFx.app.runtime.handoverIdleTimeoutMs = 500;
    await turn(extFx.app, extFx.bot, topicBulk('EXT-1：测试前台时限放宽'), 'ext-1');

    // Case A: Body text already streaming before soft timeout (250ms) and finishes at ~400ms (< 700ms) -> SUCCEEDS.
    extFx.fake.setOverride((body) =>
      isHandoverRequest(body)
        ? sseHandoverResponse('', {
            chunks: ['## 标题\n放宽时限成功\n', '## 已定\n- 正文已输出时延长至五分钟'],
            delayMs: 400,
          })
        : undefined,
    );
    extFx.app.agents.newTopic(extFx.bot);
    await turn(extFx.app, extFx.bot, topicBulk('EXT-2：应当成功'), 'ext-2');
    expect(extFx.app.store.all('SELECT * FROM conversation_episodes')).toHaveLength(1);

    // Case B: Only heartbeats past soft timeout (250ms) with NO body text yet -> ABORTS at soft timeout.
    extFx.fake.setOverride((body) =>
      isHandoverRequest(body)
        ? sseHandoverResponse('## 标题\n太晚才出正文', {
            heartbeats: { count: 6, intervalMs: 80, frame: ': keep-alive\n\n' },
          })
        : undefined,
    );
    extFx.app.agents.newTopic(extFx.bot);
    await turn(extFx.app, extFx.bot, topicBulk('EXT-3：无正文应在软时限中断'), 'ext-3');
    expect(extFx.app.store.all('SELECT * FROM conversation_episodes')).toHaveLength(1);
    expect(extFx.app.store.get('SELECT last_error FROM compaction_failures ORDER BY updated_at DESC LIMIT 1')?.last_error).toContain('总时限');

    // Case C: Body text starts before 250ms but keeps trickling past extended hard timeout (700ms) -> ABORTS at 700ms.
    extFx.fake.setOverride((body) =>
      isHandoverRequest(body)
        ? sseHandoverResponse('', {
            chunks: ['## 标题\n', '第一段\n', '第二段\n', '第三段\n', '第四段'],
            delayMs: 250,
          })
        : undefined,
    );
    extFx.app.agents.newTopic(extFx.bot);
    await turn(extFx.app, extFx.bot, 'EXT-4：超过五分钟硬上限中断', 'ext-4');
    expect(handovers(extFx.fake)).toHaveLength(3);
    expect(extFx.app.store.all('SELECT * FROM conversation_episodes')).toHaveLength(1);
  }, 180_000);
});
