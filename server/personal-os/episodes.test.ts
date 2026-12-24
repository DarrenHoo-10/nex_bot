import { mkdtempSync, rmSync } from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { randomBytes } from 'node:crypto';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { SessionManager, type FileEntry } from '@earendil-works/pi-coding-agent';
import { createPersonalApp } from './index.ts';
import { isHandoverRequest, sseHandoverResponse, startFakePersonalMemory } from './testing/fake-personal-memory.ts';
import { hash } from './store.ts';
import { archiveText, episodeHash, episodeText, EPISODE_GAP_MS } from './episodes.ts';
import { parseHandover } from './handover-format.ts';
import { savePreparedHandover } from './handover.ts';
import { episodeStart } from './context-tools.ts';
import { tokens } from './token-estimate.ts';

type Fixture = { root: string; fake: Awaited<ReturnType<typeof startFakePersonalMemory>>; app: Awaited<ReturnType<typeof createPersonalApp>>; bot: string };
type App = Fixture['app'];
const fixtures: Fixture[] = [];
const HOUR = 3_600_000;
// Core stamps inputs with Date.now(); the clock is injected by skewing it. Workers are separate processes and keep real time.
const realNow = Date.now.bind(Date);
let skew = 0;
const advance = (ms: number) => { skew += ms; };
beforeEach(() => { skew = 0; vi.spyOn(Date, 'now').mockImplementation(() => realNow() + skew); });

async function fixture(extra: Record<string, unknown> = {}) {
  const root = mkdtempSync(path.join(os.tmpdir(), 'nex-episodes-')), fake = await startFakePersonalMemory();
  const app = await createPersonalApp({ dir: root, key: randomBytes(32), token: 'synthetic-token', identity: false, memoryRuntime: false, hostDevice: false });
  app.store.saveConfig({ provider: 'openai', endpoint: fake.origin + '/v1', model: 'fixture-chat', apiKey: 'synthetic-only', contextWindow: 64000, maxOutputTokens: 4096, ...extra });
  const bot = app.store.createBot('合成个人助手'); clearInterval(app.runtime.memory.personal.timer);
  // Background maintenance would add summarizer calls of its own; these tests look at the turn path.
  app.runtime.maintenanceIdle = 600_000;
  const result = { root, fake, app, bot }; fixtures.push(result); return result;
}
async function wait(check: () => boolean, app: App, limit = 25000) {
  const until = realNow() + limit;
  while (!check()) {
    const failed = app.store.get("SELECT result_summary FROM tasks WHERE status='failed'"); if (failed) throw new Error(String(failed.result_summary));
    if (realNow() > until) throw new Error('Fixture timeout: ' + JSON.stringify(app.store.all('SELECT status,result_summary FROM tasks')));
    await new Promise(resolve => setTimeout(resolve, 30));
  }
}
afterEach(async () => {
  vi.restoreAllMocks();
  for (const { app, fake, root } of fixtures.splice(0)) { await app.close(); await fake.close(); if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith('nex-episodes-')) throw new Error('Unsafe cleanup'); rmSync(root, { recursive: true, force: true }); }
});

const turn = async (app: App, bot: string, text: string, key: string) => {
  const task = app.agents.send(bot, text, key).taskId;
  await wait(() => app.store.get('SELECT status FROM tasks WHERE id=?', task)?.status === 'succeeded', app);
  await wait(() => !app.runtime.workers.size, app);
  return task;
};
const count = (app: App, table: string, where = '1=1') => Number(app.store.get(`SELECT COUNT(*) n FROM ${table} WHERE ${where}`)!.n);
const streamed = (fake: Fixture['fake']) => fake.requests.filter(row => row.stream && !isHandoverRequest(row));
const handoverRequests = (fake: Fixture['fake']) => fake.requests.filter(isHandoverRequest);
const summarizers = (fake: Fixture['fake']) => fake.requests.filter(row => !row.stream);
type Wire = Array<{ role: string; content: string }>;
const instructionOf = (request: Record<string, unknown>) => String((request.messages as Wire).find(message => message.role === 'system')?.content ?? '');
const withoutSystem = (request: Record<string, unknown>) => JSON.stringify((request.messages as Wire).filter(message => message.role !== 'system' && message.role !== 'developer'));
const runtimeOf = (app: App, bot: string) => String(app.store.get('SELECT id FROM runtime_sessions WHERE bot_id=?', bot)!.id);
const stored = (app: App, bot: string) => app.runtime.projection.load(runtimeOf(app, bot))!;
const episodes = (app: App) => app.store.all('SELECT * FROM conversation_episodes ORDER BY created_at');
const episodeCompaction = (entries: FileEntry[]) => entries.find(entry => entry.type === 'compaction' && (entry.details as { episode?: string } | undefined)?.episode);
const noteItems = (app: App, bot: string) => app.store.all('SELECT * FROM conversation_note_items WHERE bot_id=? AND deleted_at IS NULL ORDER BY seq', bot);
const conversationOf = (app: App, bot: string) => String(app.store.get('SELECT id FROM conversations WHERE bot_id=?', bot)!.id);
const post = (app: App, route: string, data: unknown, token = 'synthetic-token') => fetch(app.origin + '/api/agents/' + route, { method: 'POST', headers: { Authorization: 'Bearer ' + token, 'Content-Type': 'application/json' }, body: JSON.stringify(data) });
/** The volatile reminder of a request: the one user message that carries it. */
const volatileOf = (request: Record<string, unknown>) => String((request.messages as Wire).find(message => message.role === 'user' && String(message.content).includes('<system-reminder>'))?.content);
// ~9,600 tokens: exceeds the 8,000-token minimum so foreground new-topic handovers invoke the model.
const topicBulk = (label: string) => `${label} ` + '背景资料'.repeat(1600);
// ~28,000 tokens: two of them in one conversation exceed the 51,200-token input budget of the 64,000-token window, which is what makes a turn reduce.
const bulk = (label: string) => `${label} ` + '合成资料'.repeat(4700);
/** One memory pump run (it waits 30 s between runs of the same assistant). */
const pump = async (app: App) => { app.store.run('UPDATE assistant_memory_settings SET next_attempt=0'); await app.runtime.memory.personal.flush(); };

describe('Episode archives', () => {
  describe('handover archive parsing', () => {
    const known = new Set(['aaaa1111', 'bbbb2222']);
    const validUsers = new Set(['entry:aaaa1111']);
    const sample = [
      '说明前缀多余文字不影响解析。',
      '## 标题',
      '合成标题',
      '## 要求',
      '- 严禁自动部署 entry:aaaa1111',
      '- 没有合法出处的规则留在正文 entry:bbbb2222',
      '## 已定',
      '- 决定一（原因：原因一） entry:aaaa1111',
      '## 没做完',
      '- 待办一 entry:aaaa1111',
      '## 做过',
      '- ［成功］memory.read DOC-1 entry:aaaa1111',
      '- ［失败］device.exec F-2 设备离线 entry:unknown',
      '- ［不确定］web.fetch 状态未知 entry:bbbb2222',
      '## 确切信息',
      '- 路径 /opt/app entry:aaaa1111',
    ].join('\n');
    it('parses sections into an episode archive, promotes valid user rules and drops unknown entry refs', () => {
      const parsed = parseHandover(sample, { known, validUserEntryRefs: validUsers, originalTokens: 5000 });
      expect(parsed.promotedRules).toEqual([{ text: '严禁自动部署', source: 'entry:aaaa1111' }]);
      expect(parsed.keptRuleLines).toEqual(['- 没有合法出处的规则留在正文 entry:bbbb2222']);
      expect(parsed.body).not.toContain('严禁自动部署');
      expect(parsed.body).toContain('没有合法出处的规则留在正文');
      expect(parsed.archive).toMatchObject({ title: '合成标题', openItems: ['待办一 entry:aaaa1111'], refs: ['entry:aaaa1111', 'entry:bbbb2222'] });
      expect(parsed.archive.decisions).toEqual([{ decision: '决定一 entry:aaaa1111', reason: '原因一' }]);
      expect(parsed.archive.operations.map(item => item.outcome)).toEqual(['success', 'failure', 'unknown']);
      expect(parsed.body).not.toContain('entry:unknown');
      expect(parsed.archive.operations[1].operation).not.toContain('entry:unknown');
      expect(archiveText(parsed.archive)).toContain('[失败] device.exec F-2 设备离线');
      expect(archiveText(parsed.archive)).toContain('（原因：原因一）');
    });
    it('rejects empty text, text without any ## heading, or text not shorter than original', () => {
      for (const output of ['', '   ', '没有任何分节标题的正文']) {
        expect(() => parseHandover(output, { known, validUserEntryRefs: validUsers }), output).toThrow();
      }
      expect(() => parseHandover(sample, { known, validUserEntryRefs: validUsers, originalTokens: 10 })).toThrow('更长');
    });
    it('tolerates missing sections and keeps the brief within 300 tokens', () => {
      const sparse = parseHandover('## 已定\n- ' + '很长的决定'.repeat(500), { known, validUserEntryRefs: validUsers });
      expect(sparse.archive.title.length).toBeGreaterThan(0);
      expect(tokens(sparse.archive.brief)).toBeLessThanOrEqual(300);
      expect(sparse.archive.brief.endsWith('…')).toBe(true);
    });
    it('hashes everything an archive says', () => {
      const row = { title: 't', summary: 's', open_items: '[]', refs_json: '[]', detail_json: '{}' };
      expect(episodeHash(row)).toBe(hash(episodeText(row)));
      for (const field of Object.keys(row)) expect(episodeHash({ ...row, [field]: 'changed' })).not.toBe(episodeHash(row));
    });
    it('finds where an episode really starts through summary compactions, and stops at the previous episode boundary', () => {
      const manager = SessionManager.inMemory('/episodes-test');
      const input = (text: string) => manager.appendCustomMessageEntry('nex.input', text, false, { inputId: text, hash: 'h', seq: 1 });
      const a = input('a'); manager.appendMessage({ role: 'assistant', content: [{ type: 'text', text: 'x' }], stopReason: 'stop', timestamp: 1 } as never);
      const b = input('b');
      const entries = () => [manager.getHeader()!, ...manager.getEntries()] as FileEntry[];
      manager.appendCompaction('S1', b, 1, { sourceFirst: a, sourceLast: b } as never);
      const c = input('c');
      const first = manager.getEntries().find(entry => entry.type === 'compaction')!;
      expect(episodeStart(entries(), first)).toBe(a);
      manager.appendCompaction('S2', c, 1, { sourceFirst: first.id, sourceLast: c } as never);
      const second = manager.getEntries().filter(entry => entry.type === 'compaction')[1];
      expect(episodeStart(entries(), second)).toBe(a);
      manager.appendCompaction('S3', c, 1, { sourceFirst: second.id, sourceLast: c, episode: 'e1' } as never);
      const boundary = manager.getEntries().filter(entry => entry.type === 'compaction')[2];
      expect(episodeStart(entries(), boundary)).toBe(c);
      const d = input('d');
      expect(episodeStart(entries(), manager.getEntries().find(entry => entry.id === d)!)).toBe(d);
    });
  });

  describe('boundary', () => {
    it('swaps in a prepared handover after a 6-hour gap without calling a model, archives the episode and keeps the last two turns', async () => {
      const f = await fixture(), { app, fake, bot } = f;
      expect(EPISODE_GAP_MS).toBe(6 * HOUR);
      fake.scripts.push('第一轮回答', '第二轮回答', '第三轮回答', '新段落回答', '续聊回答');
      await turn(app, bot, 'EP1-FIRST：最早的讨论内容', 'ep-1');
      await turn(app, bot, 'EP1-SECOND：第二轮讨论', 'ep-2');
      await turn(app, bot, 'EP1-THIRD：第三轮讨论', 'ep-3');
      expect(episodes(app)).toHaveLength(0);
      const conv = conversationOf(app, bot);
      const beforeEntries = stored(app, bot).filter(entry => entry.type !== 'session');
      const firstInput = beforeEntries.find(entry => entry.type === 'custom_message' && entry.content === 'EP1-FIRST：最早的讨论内容')!;
      const lastEntry = beforeEntries.at(-1)!;
      savePreparedHandover(app.store, {
        conversationId: conv,
        botId: bot,
        firstEntry: firstInput.id,
        lastEntry: lastEntry.id,
        startedAt: Date.parse(firstInput.timestamp),
        endedAt: Date.parse(lastEntry.timestamp),
        body: [
          '## 标题',
          '合成段落档案',
          '## 要求',
          `- 只讨论不部署 entry:${firstInput.id}`,
          '## 已定',
          `- 只讨论，不部署（原因：用户要求保持只读） entry:${firstInput.id}`,
          '## 没做完',
          `- 验证长期记忆 entry:${firstInput.id}`,
          '## 做过',
          `- ［成功］memory.read 读取合成资料 DOC-SYNTH-1 entry:${firstInput.id}`,
          `- ［失败］device.exec 保存文件 /tmp/synthetic.txt 设备离线 entry:${firstInput.id}`,
        ].join('\n'),
        model: 'fixture-chat',
        inputTokens: 500,
        outputTokens: 120,
        cacheRead: 200,
        cacheWrite: 0,
        durationMs: 400,
        notesSnapshot: {},
        gatheredAt: Date.now(),
        createdAt: Date.now(),
      });
      advance(6 * HOUR);
      const beforeReqs = fake.requests.length;
      const fourth = await turn(app, bot, 'EP2-FIRST：另一个话题', 'ep-4');
      // Zero handover model calls on swap — only the chat answer ran.
      expect(handoverRequests(fake)).toHaveLength(0);
      expect(summarizers(fake)).toHaveLength(0);
      expect(fake.requests.slice(beforeReqs)).toHaveLength(1);
      const [episode] = episodes(app);
      expect(episodes(app)).toHaveLength(1);
      expect(episode).toMatchObject({ bot_id: bot, title: '合成段落档案', conversation_id: conv });
      expect(Number(episode.ended_at)).toBeGreaterThanOrEqual(Number(episode.started_at));
      expect(String(episode.summary)).toContain('（原因：用户要求保持只读）');
      expect(String(episode.summary)).toContain('[成功] memory.read 读取合成资料 DOC-SYNTH-1');
      expect(String(episode.summary)).toContain('[失败] device.exec 保存文件 /tmp/synthetic.txt 设备离线');
      expect(JSON.parse(String(episode.open_items))).toEqual([`验证长期记忆 entry:${firstInput.id}`]);
      expect(Number(episode.tokens)).toBe(tokens(String(episode.summary)));
      // Boundary compaction keeps latest two complete turns (EP1-SECOND, EP1-THIRD) and drops EP1-FIRST.
      const entries = stored(app, bot);
      const compaction = episodeCompaction(entries)!;
      expect(compaction).toBeDefined();
      expect(compaction.type === 'compaction' && compaction.summary).toContain('episode:' + episode.id);
      const request = withoutSystem(streamed(fake).at(-1)!);
      expect(request).toContain('EP2-FIRST');
      expect(request).toContain('EP1-SECOND');
      expect(request).toContain('EP1-THIRD');
      expect(request).not.toContain('EP1-FIRST');
      // Valid `## 要求` promoted into working note rule; prepared handover consumed.
      expect(noteItems(app, bot)).toMatchObject([{ id: 'r1', kind: 'rule', text: '只讨论不部署', source: `entry:${firstInput.id}`, task_id: fourth }]);
      expect(count(app, 'conversation_handovers')).toBe(0);
      expect(app.store.get('SELECT task_id,summary FROM context_checkpoints')).toMatchObject({ task_id: fourth });
      expect(app.agents.search(bot, 'entry:' + episode.first_entry)[0].content).toContain('EP1-FIRST');
      expect(count(app, 'conversation_episode_search')).toBe(1);
      // Next turn right away continues normally without rewriting.
      await turn(app, bot, 'EP2-SECOND：接着聊', 'ep-5');
      expect(episodes(app)).toHaveLength(1);
      expect(handoverRequests(fake)).toHaveLength(0);
      expect(withoutSystem(streamed(fake).at(-1)!)).toContain('EP2-FIRST');
    }, 90000);

    it('continues directly without waiting or calling a model after 6 hours when no prepared handover exists', async () => {
      const f = await fixture(), { app, fake, bot } = f;
      await turn(app, bot, 'GAP-FIRST', 'gap-1');
      advance(7 * HOUR);
      await turn(app, bot, 'GAP-SECOND', 'gap-2');
      expect(episodes(app)).toHaveLength(0);
      expect(handoverRequests(fake)).toHaveLength(0);
      expect(summarizers(fake)).toHaveLength(0);
      expect(episodeCompaction(stored(app, bot))).toBeUndefined();
      expect(withoutSystem(streamed(fake).at(-1)!)).toContain('GAP-FIRST');
      // A task that resumes with its input already applied is not a boundary either.
      const task = String(app.store.get('SELECT id FROM tasks ORDER BY created_at DESC LIMIT 1')!.id);
      expect(app.runtime.episodes.boundary(task)).toBeUndefined();
    }, 90000);

    it('reports the gap and the explicit topic as the reason, and ignores marks that were passed by', async () => {
      const f = await fixture(), { app, bot } = f;
      await turn(app, bot, 'REASON-FIRST', 'reason-1');
      const conversation = String(app.store.get('SELECT conversation_id FROM runtime_sessions WHERE bot_id=?', bot)!.conversation_id);
      // Inputs are accepted without starting a worker, so only the decision is looked at.
      expect(app.agents.newTopic(bot)).toEqual({ marked: true });
      expect(count(app, 'conversation_topic_marks')).toBe(1);
      const topicTask = app.store.accept(conversation, 'REASON-TOPIC', 'reason-2');
      expect(app.runtime.episodes.boundary(topicTask)).toMatchObject({ reason: 'topic' });
      app.runtime.cancel(topicTask);
      expect(app.store.get('SELECT status FROM tasks WHERE id=?', topicTask)?.status).toBe('cancelled');
      // The mark was for that input; a later one finds it stale and removes it.
      advance(7 * HOUR);
      const gapTask = app.store.accept(conversation, 'REASON-GAP', 'reason-3');
      expect(app.runtime.episodes.boundary(gapTask)).toMatchObject({ reason: 'gap' });
      expect(count(app, 'conversation_topic_marks')).toBe(0);
      app.runtime.cancel(gapTask);
    }, 90000);
  });

  describe('explicit new topic', () => {
    it('needs authentication, marks the current conversation and opens an episode at the next input only', async () => {
      const f = await fixture(), { app, fake, bot } = f;
      expect((await post(app, 'topic', { botId: bot }, 'invalid')).status).toBe(401);
      expect((await post(app, 'topic', { botId: bot }, '')).status).toBe(401);
      // Nothing to separate yet.
      expect(await (await post(app, 'topic', { botId: bot })).json()).toEqual({ marked: false });
      expect(count(app, 'conversation_topic_marks')).toBe(0);
      expect((await post(app, 'topic', { botId: 'unknown-bot' })).status).toBe(404);
      fake.scripts.push('第一段回答', '第二段回答', '第三段回答');
      await turn(app, bot, topicBulk('TOPIC-FIRST：旧话题内容'), 'topic-1');
      expect(await (await post(app, 'topic', { botId: bot })).json()).toEqual({ marked: true });
      expect(count(app, 'conversation_topic_marks')).toBe(1);
      // No time has passed: only the mark opens the episode.
      await turn(app, bot, 'TOPIC-SECOND：新话题', 'topic-2');
      expect(episodes(app)).toHaveLength(1);
      expect(count(app, 'conversation_topic_marks')).toBe(0);
      expect(episodeCompaction(stored(app, bot))).toBeDefined();
      const request = withoutSystem(streamed(fake).at(-1)!);
      expect(request).toContain('TOPIC-SECOND'); expect(request).not.toContain('TOPIC-FIRST');
      // One-shot: the following input continues the new episode.
      await turn(app, bot, 'TOPIC-THIRD：继续新话题', 'topic-3');
      expect(episodes(app)).toHaveLength(1);
      expect(handoverRequests(fake)).toHaveLength(1);
      expect(summarizers(fake)).toHaveLength(0);
    }, 90000);

    it('is refused while the conversation is working', async () => {
      const f = await fixture(), { app, bot } = f;
      await turn(app, bot, 'BUSY-FIRST', 'busy-1');
      const task = app.agents.send(bot, 'BUSY-SECOND', 'busy-2').taskId;
      expect((await post(app, 'topic', { botId: bot })).status).toBe(400);
      expect(count(app, 'conversation_topic_marks')).toBe(0);
      await wait(() => app.store.get('SELECT status FROM tasks WHERE id=?', task)?.status === 'succeeded', app);
    }, 90000);
  });

  describe('failures never fail the turn', () => {
    it('keeps the episode open on invalid, empty, or truncated handovers during new topic and archives on retry', async () => {
      const f = await fixture(), { app, fake, bot } = f;
      let mode: 'no-heading' | 'empty' | 'length' | 'valid' = 'no-heading';
      fake.setOverride(body => {
        if (!isHandoverRequest(body)) return undefined;
        if (mode === 'no-heading') return sseHandoverResponse('没有任何分节标题的正文');
        if (mode === 'empty') return sseHandoverResponse('');
        if (mode === 'length') return sseHandoverResponse('## 标题\n被截断', { finishReason: 'length' });
        return undefined;
      });
      await turn(app, bot, topicBulk('OPEN-ONE：第一个话题'), 'open-1');
      for (const [index, next] of (['no-heading', 'empty', 'length'] as const).entries()) {
        mode = next;
        app.agents.newTopic(bot);
        const task = await turn(app, bot, `OPEN-${index + 2}：之后的话题`, `open-${index + 2}`);
        expect(app.store.get('SELECT status FROM tasks WHERE id=?', task)?.status).toBe('succeeded');
        expect(episodes(app)).toHaveLength(0);
        expect(count(app, 'conversation_episode_search')).toBe(0);
        expect(episodeCompaction(stored(app, bot))).toBeUndefined();
        expect(withoutSystem(streamed(fake).at(-1)!)).toContain('OPEN-ONE');
        expect(handoverRequests(fake)).toHaveLength(index + 1);
        expect(count(app, 'context_checkpoints')).toBe(0);
        expect(noteItems(app, bot)).toHaveLength(0);
      }
      mode = 'valid';
      app.agents.newTopic(bot);
      await turn(app, bot, 'OPEN-LAST：最后的话题', 'open-last');
      const [episode] = episodes(app);
      expect(episodes(app)).toHaveLength(1);
      const entries = stored(app, bot), ids = entries.flatMap(entry => entry.type === 'session' ? [] : [entry.id]);
      const first = entries.find(entry => entry.type === 'custom_message' && String(entry.content).startsWith('OPEN-ONE：第一个话题'))!;
      expect(episode.first_entry).toBe(first.id);
      expect(ids.indexOf(String(episode.last_entry))).toBeLessThan(ids.indexOf(entries.find(entry => entry.type === 'custom_message' && entry.content === 'OPEN-LAST：最后的话题')!.id));
      const request = withoutSystem(streamed(fake).at(-1)!);
      expect(request).toContain('OPEN-LAST'); expect(request).not.toContain('OPEN-ONE');
    }, 180000);

  });

  describe('search', () => {
    it('expands episode:<id> to the archive for its own assistant only, and finds archives by text with a bounded result', async () => {
      const f = await fixture(), { app, fake, bot } = f;
      fake.scripts.push('第一段回答 ' + '详细记录'.repeat(80), '第二段回答');
      await turn(app, bot, topicBulk('SEARCH-ONE：旧内容'), 'search-1');
      app.agents.newTopic(bot);
      await turn(app, bot, 'SEARCH-TWO：新内容', 'search-2');
      const [episode] = episodes(app);
      const [found] = app.agents.search(bot, 'episode:' + episode.id) as unknown as Array<Record<string, unknown>>;
      expect(found).toMatchObject({ id: episode.id, ref: 'episode:' + episode.id, title: '合成段落档案', conversationId: episode.conversation_id, firstEntry: episode.first_entry, lastEntry: episode.last_entry });
      expect((found.openItems as string[])[0]).toContain('验证长期记忆');
      expect((found.decisions as unknown[]).length).toBe(1);
      expect((found.operations as Array<{ outcome: string; operation: string }>).map(item => [item.outcome, item.operation.includes('DOC-SYNTH-1') || item.operation.includes('/tmp/synthetic.txt')])).toEqual([['success', true], ['failure', true]]);
      expect(String(found.content)).toContain('标题：合成段落档案');
      expect(app.agents.search(bot, 'episode:missing')).toEqual([]);
      expect(app.agents.search(app.store.createBot('另一助手'), 'episode:' + episode.id)).toEqual([]);
      // The tool: a plain text query returns summary hits next to messages; an expansion query keeps its exact shape.
      fake.scripts.push({ action: 'memory.search', args: { query: '合成段落档案 验证' } }, { action: 'memory.search', args: { query: 'episode:' + episode.id } }, '已检索');
      await turn(app, bot, '检索之前的段落', 'search-3');
      const results = app.store.all("SELECT arguments_json,result_json FROM tool_calls WHERE tool_name='memory.search' ORDER BY created_at").map(row => JSON.parse(String(row.result_json)) as {
        hits?: Array<{ ref: string; title: string; date: string; source: string; conclusion: string }>;
        hint?: string;
        episodes?: Array<{ ref: string; title: string; summary: string }>;
        messages: Array<Record<string, unknown>>;
      });
      expect(results[0].hits?.map(item => item.ref)).toEqual(['episode:' + episode.id]);
      expect(results[0].hits?.[0]).toMatchObject({ title: '合成段落档案', source: '对话档案' });
      expect(results[0].hits?.[0].conclusion).toContain('验证长期记忆');
      expect(results[0].episodes).toBeUndefined();
      expect(results[0].hint).toBeTruthy();
      expect(results[1].episodes).toEqual([]);
      expect(results[1].messages[0]).toMatchObject({ id: episode.id, ref: 'episode:' + episode.id });
    }, 90000);

    it('ranks archives and bounds how many and how large they are', async () => {
      const { app, bot } = await fixture();
      const conversation = 'synthetic-conversation';
      const save = (index: number, title: string, body: string) => app.runtime.episodes.save({ botId: bot, conversationId: conversation, firstEntry: 'f' + index, lastEntry: 'l' + index, startedAt: 1000 + index, endedAt: 2000 + index, archive: { title, brief: body, topics: [], decisions: [], operations: [], openItems: [], refs: [] } });
      const best = save(0, '部署服务器排查', '部署服务器排查的完整记录 部署 服务器 排查');
      for (let index = 1; index <= 8; index++) save(index, `部署记录${index}`, '部署相关的次要记录 ' + '细节'.repeat(index * 400));
      save(9, '无关话题', '午餐菜单');
      const found = app.runtime.episodes.search(bot, '部署服务器排查');
      expect(found.length).toBeLessThanOrEqual(5);
      expect(found[0].ref).toBe('episode:' + best);
      expect(found.some(item => item.title === '无关话题')).toBe(false);
      expect(tokens(found)).toBeLessThanOrEqual(3000 + 400);
      expect(app.runtime.episodes.search(bot, '午餐').map(item => item.title)).toEqual(['无关话题']);
      expect(app.runtime.episodes.search(bot, '')).toEqual([]);
      expect(app.runtime.episodes.search(app.store.createBot('另一助手'), '部署')).toEqual([]);
      // Saving the same range again replaces the earlier attempt, in the table and in the index.
      const again = save(0, '部署服务器排查', '新的版本');
      expect(again).not.toBe(best);
      expect(count(app, 'conversation_episodes', "last_entry='l0'")).toBe(1);
      expect(count(app, 'conversation_episode_search', `episode_id='${best}'`)).toBe(0);
    });
  });

  describe('forgetting', () => {
    it('removes archives, their index and memories resting on them when a forget plan reaches the assistant', async () => {
      const f = await fixture(), { app, fake, bot } = f, memory = app.runtime.memory.personal;
      memory.saveGlobal({ version: 0, enabled: true, model: 'fixture-memory' });
      fake.scripts.push('第一段回答 ' + '详细记录'.repeat(80), '第二段回答');
      await turn(app, bot, topicBulk('FORGET-ONE：旧内容'), 'forget-1');
      app.agents.newTopic(bot);
      await turn(app, bot, 'FORGET-TWO：新内容', 'forget-2');
      const [episode] = episodes(app);
      await pump(app);
      const ref = 'episode:' + episode.id;
      const derived = () => app.store.all('SELECT * FROM assistant_memories').filter(row => String(row.refs_json).includes(ref));
      expect(derived().length).toBeGreaterThan(0);
      app.agents.newTopic(bot);
      expect(count(app, 'conversation_topic_marks')).toBe(1);
      // The query matches the archive's own text, not any message: the archive is derived data and is reached all the same.
      const plan = app.runtime.memory.privacy.preview(bot, { query: '合成段落档案' });
      expect(plan.bots).toEqual([bot]);
      app.runtime.memory.forget(bot, { query: '合成段落档案' }, plan.revision);
      expect(episodes(app)).toHaveLength(0);
      expect(count(app, 'conversation_episode_search')).toBe(0);
      expect(count(app, 'conversation_topic_marks')).toBe(0);
      expect(derived()).toHaveLength(0);
      expect(app.agents.search(bot, 'episode:' + episode.id)).toEqual([]);
      expect(() => memory.source(bot, ref)).toThrow('已遗忘');
      expect(app.runtime.episodes.search(bot, '合成段落档案')).toEqual([]);
    }, 90000);

    it('leaves other assistants archives alone', async () => {
      const { app, bot } = await fixture(), other = app.store.createBot('另一助手');
      const save = (botId: string, last: string) => app.runtime.episodes.save({ botId, conversationId: 'c-' + botId, firstEntry: 'f', lastEntry: last, startedAt: 1, endedAt: 2, archive: { title: '共同话题', brief: '共同话题', topics: [], decisions: [], operations: [], openItems: [], refs: [] } });
      save(bot, 'a'); const kept = save(other, 'b');
      expect([...app.runtime.episodes.forgetBot(bot)]).toHaveLength(1);
      expect(episodes(app).map(row => row.id)).toEqual([kept]);
      expect(count(app, 'conversation_episode_search')).toBe(1);
    });
  });

  describe('long-term memory sources', () => {
    it('retains closed episode archives as the assistant\'s reading, whose sources are verified by id and hash', async () => {
      const f = await fixture(), { app, fake, bot } = f, memory = app.runtime.memory.personal;
      memory.saveGlobal({ version: 0, enabled: true, model: 'fixture-memory' });
      fake.scripts.push('第一段回答 ' + '详细记录'.repeat(80), '第二段回答');
      await turn(app, bot, topicBulk('RETAIN-ONE：旧内容'), 'retain-1');
      app.agents.newTopic(bot);
      await turn(app, bot, 'RETAIN-TWO：新内容', 'retain-2');
      const [episode] = episodes(app), ref = 'episode:' + episode.id;
      expect(memory.settings(bot).episode_cursor).toBe(0);
      await pump(app);
      const rows = app.store.all('SELECT * FROM assistant_memories WHERE refs_json LIKE ?', `%${ref}%`);
      expect(rows.length).toBeGreaterThan(0);
      // An archive is a summary, not the user's own words: what comes of it is the assistant's reading, filed by what it is
      // about (memory v2), and the source carries the id and the hash of the archive's text.
      const row = rows.find(item => item.asserted_by === 'assistant')!;
      expect(row).toBeDefined();
      expect(JSON.parse(String(row.refs_json))).toEqual([{ id: ref, hash: hash(episodeText(episode)) }]);
      expect(memory.rows(bot).some(item => item.id === row.id)).toBe(true);
      expect(Number(memory.settings(bot).episode_cursor)).toBe(Number(episode.created_at));
      expect(app.runtime.memory.expand(bot, ref).content).toBe(episodeText(episode));
      expect(() => app.runtime.memory.expand(app.store.createBot('另一助手'), ref)).toThrow();
      const recalled = await memory.recall(bot, '合成段落档案 验证长期记忆');
      expect(recalled.flatMap(item => item.refs)).toContain(ref);
      // The archive is read once.
      const before = fake.requests.length;
      await pump(app);
      expect(fake.requests.slice(before).filter(request => instructionOf(request).includes('从新增原文提取'))).toHaveLength(0);
      // A changed archive no longer supports the memory: it is hidden, not served.
      app.store.run("UPDATE conversation_episodes SET summary=summary||'（被篡改）' WHERE id=?", episode.id);
      expect(memory.rows(bot).some(item => item.id === row.id)).toBe(false);
      expect((await memory.recall(bot, '合成段落档案 验证长期记忆')).flatMap(item => item.refs)).not.toContain(ref);
    }, 90000);

    it('rejects a retain whose archive changed while the model was working, and reads it again later', async () => {
      const f = await fixture(), { app, fake, bot } = f, memory = app.runtime.memory.personal;
      memory.saveGlobal({ version: 0, enabled: true, model: 'fixture-memory' });
      fake.scripts.push('第一段回答 ' + '详细记录'.repeat(80), '第二段回答');
      await turn(app, bot, topicBulk('TAMPER-ONE：旧内容'), 'tamper-1');
      app.agents.newTopic(bot);
      await turn(app, bot, 'TAMPER-TWO：新内容', 'tamper-2');
      const [episode] = episodes(app), ref = 'episode:' + episode.id;
      // Messages first, so that only the archive is left to retain.
      await pump(app);
      app.store.run('DELETE FROM assistant_memories WHERE refs_json LIKE ?', `%${ref}%`);
      app.store.run('UPDATE assistant_memory_settings SET episode_cursor=0 WHERE bot_id=?', bot);
      fake.setOverride(body => {
        if (!body.stream && instructionOf(body).includes('从新增原文提取') && String((body.messages as Wire).at(-1)?.content).includes('"role":"episode"')) app.store.run("UPDATE conversation_episodes SET title=title||'（改）' WHERE id=?", episode.id);
        return undefined;
      });
      await pump(app);
      expect(app.store.all('SELECT * FROM assistant_memories WHERE refs_json LIKE ?', `%${ref}%`)).toHaveLength(0);
      expect(memory.settings(bot).last_error).toContain('来源已变化');
      expect(Number(memory.settings(bot).episode_cursor)).toBe(0);
    }, 90000);

    it('does not retain archives that existed before the memory was switched on, or that hold secrets', async () => {
      const f = await fixture(), { app, fake, bot } = f, memory = app.runtime.memory.personal;
      const save = (last: string, body: string) => app.runtime.episodes.save({ botId: bot, conversationId: 'c', firstEntry: 'f', lastEntry: last, startedAt: 1, endedAt: 2, archive: { title: '旧段落', brief: body, topics: [], decisions: [], operations: [], openItems: [], refs: [] } });
      save('old', '开启记忆之前的段落');
      memory.saveGlobal({ version: 0, enabled: true, model: 'fixture-memory' });
      expect(Number(memory.settings(bot).episode_cursor)).toBeGreaterThan(0);
      save('secret', '配置里写着 password: hunter2hunter2');
      save('plain', '开启之后的普通段落');
      await pump(app);
      const sent = fake.requests.filter(request => instructionOf(request).includes('从新增原文提取')).map(request => String((request.messages as Wire).at(-1)?.content)).join('\n');
      expect(sent).toContain('开启之后的普通段落');
      expect(sent).not.toContain('开启记忆之前的段落'); expect(sent).not.toContain('hunter2');
      expect(memory.settings(bot).last_error).toBeNull();
      expect(Number(memory.settings(bot).episode_cursor)).toBe(Number(app.store.get("SELECT created_at FROM conversation_episodes WHERE last_entry='plain'")!.created_at));
    }, 90000);
  });

  describe('recall', () => {
    it('puts the archives that fit the input into the volatile reminder only, once per task; an unrelated input recalls nothing', async () => {
      const f = await fixture(), { app, fake, bot } = f;
      app.runtime.memory.personal.saveGlobal({ version: 0, enabled: true });
      fake.scripts.push('第一段回答 ' + '详细记录'.repeat(80), '第二段回答', '第三段回答');
      await turn(app, bot, topicBulk('RECALL-ONE：旧内容'), 'recall-1');
      app.agents.newTopic(bot);
      await turn(app, bot, 'RECALL-TWO：新内容', 'recall-2');
      const [episode] = episodes(app);
      await turn(app, bot, '继续 合成段落档案 里待验证的长期记忆', 'recall-3');
      const request = streamed(fake).at(-1)!, wire = request.messages as Wire;
      const volatile = wire.filter(message => message.role === 'user' && String(message.content).includes('<system-reminder>'));
      expect(volatile).toHaveLength(1);
      expect(String(volatile[0].content)).toContain('可能与本次输入有关的记忆');
      expect(String(volatile[0].content)).toContain('[episode:' + episode.id + ']');
      expect(String(volatile[0].content)).not.toContain('relatedEpisodes');
      // Not in the stable prompt, nor anywhere else in the request.
      const stable = wire.filter(message => message.role === 'system').map(message => String(message.content)).join('\n');
      expect(stable).not.toContain('episode:' + episode.id); expect(stable).not.toContain('合成段落档案');
      expect(wire.filter(message => String(message.content).includes('[episode:' + episode.id + ']'))).toHaveLength(1);
      // A turn that has nothing to do with it recalls nothing.
      await turn(app, bot, '今天午餐吃什么', 'recall-4');
      expect(volatileOf(streamed(fake).at(-1)!)).not.toContain('可能与本次输入有关的记忆');
    }, 90000);

    it('recalls at most 5 archives as title and one-line conclusion only, without full body', async () => {
      const { app, fake, bot } = await fixture();
      app.runtime.memory.personal.saveGlobal({ version: 0, enabled: true });
      for (let index = 0; index < 6; index++) app.runtime.episodes.save({ botId: bot, conversationId: 'c', firstEntry: 'f' + index, lastEntry: 'l' + index, startedAt: index, endedAt: index + 1, archive: { title: `项目记录${index}`, brief: `项目进展${index}摘要。` + '详细内容EPISODE_BODY_TAIL'.repeat(400), topics: ['项目'], decisions: [], operations: [], openItems: [], refs: [] } });
      const task = await turn(app, bot, '项目进展如何', 'recall-bound');
      const row = app.store.get('SELECT * FROM task_recall WHERE task_id=?', task)!, block = String(row.block);
      expect(block).toContain('可能与本次输入有关的记忆');
      expect(block).not.toContain('（原文见 episode:');
      expect(block).not.toContain('EPISODE_BODY_TAIL');
      const lines = block.split('\n').slice(1);
      expect(lines).toHaveLength(5);
      for (const line of lines) expect(line).toMatch(/^- \[episode:[^\]]+\] \d{4}-\d{2}-\d{2} 对话档案｜项目记录\d：/);
      expect(tokens(block)).toBe(Number(row.tokens));
      expect(volatileOf(streamed(fake).at(-1)!)).toContain(block);
    });
  });

  describe('handover rules, notes and chat-model-only execution', () => {
    const folding = {};
    it('promotes valid rules from handover, retires unchanged pre-handover open/fact items, and keeps modified items', async () => {
      const f = await fixture(folding), { app, fake, bot } = f;
      fake.scripts.push(
        { action: 'memory.write', args: { scope: 'context', changes: [{ op: 'add', kind: 'open', text: '旧待办' }, { op: 'add', kind: 'fact', text: '旧事实' }] } },
        '第一轮完成',
      );
      await turn(app, bot, bulk('NOTE-ONE：第一轮'), 'note-1');
      const userEntry = stored(app, bot).find(entry => entry.type === 'custom_message' && String(entry.content).startsWith('NOTE-ONE'))!;
      // Edit o1 while handover is written; f2 stays unchanged and gets retired with "已并入交接说明".
      fake.setOverride((body) => {
        if (!isHandoverRequest(body)) return undefined;
        app.store.run("UPDATE conversation_note_items SET text='新改过的待办',updated_at=updated_at+10 WHERE bot_id=? AND id='o1'", bot);
        return sseHandoverResponse(`## 标题\n交接摘要\n\n## 要求\n- 严禁自动推送 entry:${userEntry.id}\n- 无出处规则留正文\n\n## 已定\n- 只讨论不部署 entry:${userEntry.id}`);
      });
      const task = await turn(app, bot, bulk('NOTE-TWO：第二轮'), 'note-2');
      expect(handoverRequests(fake)).toHaveLength(1);
      expect(summarizers(fake)).toHaveLength(0);
      const active = noteItems(app, bot);
      expect(active.map(row => ({ id: row.id, kind: row.kind, text: row.text }))).toEqual([
        { id: 'o1', kind: 'open', text: '新改过的待办' },
        { id: 'r3', kind: 'rule', text: '严禁自动推送' },
      ]);
      expect(app.store.get("SELECT delete_reason FROM conversation_note_items WHERE bot_id=? AND id='f2'", bot)?.delete_reason).toBe('已并入交接说明');
      const summary = String(app.store.get('SELECT summary FROM context_checkpoints WHERE task_id=?', task)!.summary);
      expect(summary).toContain('无出处规则留正文');
      expect(summary).not.toContain('严禁自动推送');
      expect(volatileOf(streamed(fake).at(-1)!)).toContain('要求：\\n- [r3] 严禁自动推送');
    }, 120000);

    it('collapses older tool results locally without calling a handover model or touching note items', async () => {
      const f = await fixture(), { app, fake, bot } = f;
      const doc = app.runtime.memory.write(bot, { title: '长资料', content: 'DIGEST-BODY ' + '资料'.repeat(1500) });
      fake.scripts.push({ action: 'memory.read', args: { documentId: doc.documentId } }, '第一轮完成', '第二轮完成', '第三轮完成');
      await turn(app, bot, 'DIGEST-ONE：读取资料', 'digest-1');
      await turn(app, bot, bulk('DIGEST-TWO：继续'), 'digest-2');
      await turn(app, bot, bulk('DIGEST-THREE：继续'), 'digest-3');
      expect(summarizers(fake)).toHaveLength(0);
      expect(stored(app, bot).some(entry => entry.type === 'context_edit' && JSON.stringify(entry).includes('工具结果已收起'))).toBe(true);
    }, 120000);

    it('always uses the conversation chat model (streaming, full maxOutputTokens) and never calls the memory or backup model', async () => {
      const f = await fixture(), { app, fake, bot } = f;
      app.store.saveConfig({ provider: 'openai', endpoint: fake.origin + '/v1', model: 'fixture-memory', contextWindow: 16000, maxOutputTokens: 2048 });
      app.store.saveConfig({ provider: 'openai', endpoint: fake.origin + '/v1', model: 'fixture-chat', contextWindow: 64000, maxOutputTokens: 6144 });
      app.runtime.memory.personal.saveGlobal({ version: 0, enabled: false, model: 'fixture-memory', fallbackModel: 'backup-memory' });
      await turn(app, bot, topicBulk('CHAT-ONLY-1'), 'chat-only-1');
      app.agents.newTopic(bot);
      await turn(app, bot, 'CHAT-ONLY-2 新话题', 'chat-only-2');
      const calls = handoverRequests(fake);
      expect(calls).toHaveLength(1);
      expect(calls[0].model).toBe('fixture-chat');
      expect(calls[0].stream).toBe(true);
      expect(Number(calls[0].max_tokens)).toBe(6144);
      expect(fake.requests.some(row => row.model === 'fixture-memory' || row.model === 'backup-memory')).toBe(false);
      expect(summarizers(fake)).toHaveLength(0);
    }, 120000);

    it('merges previous handover summary in subsequent new-topic handover without re-reading archived originals', async () => {
      const f = await fixture(), { app, fake, bot } = f;
      await turn(app, bot, bulk('REUSE-ONE：最早的内容'), 'reuse-1');
      await turn(app, bot, bulk('REUSE-TWO：随后的内容'), 'reuse-2');
      expect(stored(app, bot).some(entry => entry.type === 'compaction')).toBe(true);
      app.agents.newTopic(bot);
      await turn(app, bot, 'REUSE-THREE：新话题', 'reuse-3');
      const lastHandover = handoverRequests(fake).at(-1)!;
      const payload = JSON.stringify(lastHandover.messages);
      expect(payload).toContain('合成段落档案');
      expect(payload).not.toContain('REUSE-ONE：最早的内容');
      expect(payload).toContain('REUSE-TWO：随后的内容');
      const allEpisodes = episodes(app);
      expect(allEpisodes.length).toBeGreaterThanOrEqual(2);
      const ids = stored(app, bot).flatMap(entry => entry.type === 'session' ? [] : [entry.id]);
      expect(ids.indexOf(String(allEpisodes[1].first_entry))).toBeGreaterThan(ids.indexOf(String(allEpisodes[0].last_entry)));
    }, 180000);
  });
});
