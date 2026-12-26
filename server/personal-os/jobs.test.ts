import { mkdtempSync, rmSync } from 'node:fs';
import { createServer } from 'node:http';
import path from 'node:path';
import os from 'node:os';
import { randomBytes } from 'node:crypto';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createPersonalApp } from './index.ts';
import { startFakeModel, type FakeModel, type FakeScript } from '../runtime/pi/p0/fake-model.ts';
import { leaseResources } from './device-leases.ts';
import { ownerMayCall } from './policy.ts';
import { ChatFiles } from './chat-files.ts';
import { todoSchema } from './todo-schema.ts';
import type { TodoItem } from '../../shared/personal-todos.ts';

type App = Awaited<ReturnType<typeof createPersonalApp>>;
const token = 'synthetic-jobs-token';
const fixtures: Array<{ root: string; app: App; close: () => Promise<void>; release: Array<() => void> }> = [];

/**
 * A fake model per lane: a job's requests all carry its brief (`后台任务「title」。`), so each job gets its own
 * script queue and parallel jobs stay deterministic. Everything else (the main chat, delegated peers) is `main`.
 */
async function router() {
  const main = await startFakeModel(), lanes = new Map<string, FakeModel>();
  const server = createServer((request, response) => { void (async () => {
    let body = ''; for await (const chunk of request) body += String(chunk);
    const lane = [...lanes].find(([title]) => body.includes(`后台任务「${title}」。`))?.[1] ?? main;
    const abort = new AbortController(); request.once('close', () => { if (!response.writableFinished) abort.abort(); });
    try {
      const upstream = await fetch(lane.origin + request.url, { method: request.method, headers: { 'Content-Type': 'application/json' }, body: body || undefined, signal: abort.signal });
      response.writeHead(upstream.status, { 'Content-Type': upstream.headers.get('content-type') ?? 'application/json' });
      if (upstream.body) for await (const chunk of upstream.body) response.write(chunk);
      response.end();
    } catch { response.destroy(); }
  })(); });
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  return {
    main, origin: `http://127.0.0.1:${(server.address() as { port: number }).port}`,
    async lane(title: string, ...scripts: FakeScript[]) { const fake = lanes.get(title) ?? await startFakeModel(); lanes.set(title, fake); fake.scripts.push(...scripts); return fake; },
    async close() { server.closeAllConnections(); await new Promise<void>(resolve => server.close(() => resolve())); for (const fake of [main, ...lanes.values()]) await fake.close(); },
  };
}
async function fixture(options: { hostDevice?: boolean; provider?: 'openai' | 'anthropic' } = {}) {
  const root = mkdtempSync(path.join(os.tmpdir(), 'nex-jobs-')), key = randomBytes(32), model = await router();
  const start = async () => {
    const app = await createPersonalApp({ dir: root, key, token, identity: false, memoryRuntime: false, hostDevice: options.hostDevice === true ? undefined : false,
      modelCatalog: { fetchDisabled: true, readSnapshot: () => undefined, log: () => {} } });
    clearInterval(app.runtime.memory.personal.timer);
    return app;
  };
  const app = await start();
  app.store.saveConfig({ provider: options.provider ?? 'openai', endpoint: model.origin + '/v1', model: 'fake', apiKey: 'synthetic-only' });
  const bot = app.store.createBot('后台合成助手');
  const owned = { root, app, close: () => model.close(), release: [] as Array<() => void> }; fixtures.push(owned);
  const gate = () => new Promise<void>(resolve => owned.release.push(resolve));
  const request = (route: string, data?: unknown, auth = true) => fetch(owned.app.origin + '/api/' + route, { headers: { 'Content-Type': 'application/json', ...(auth ? { Authorization: `Bearer ${token}` } : {}) }, ...(data === undefined ? {} : { method: 'POST', body: JSON.stringify(data) }) });
  return {
    get app() { return owned.app; }, model, bot, gate, request, owned,
    async restart() { await owned.app.close(); owned.app = await start(); return owned.app; },
  };
}
async function wait(check: () => boolean, app: () => App) {
  const deadline = Date.now() + 25_000;
  while (!check()) {
    if (Date.now() > deadline) throw new Error('Isolated job fixture timeout: ' + JSON.stringify(app().store.all('SELECT id,status,result_summary FROM tasks')));
    await new Promise(resolve => setTimeout(resolve, 25));
  }
}
const tool = (id: string, args: Record<string, unknown>): FakeScript => ({ kind: 'openai-tool', calls: [{ id, name: 'broker', args: JSON.stringify(args) }] });
const say = (text: string, waitFor?: Promise<void>): FakeScript => ({ kind: 'openai-text', text, ...(waitFor ? { waitFor } : {}) });
const task = (app: App, id: string) => app.store.get('SELECT * FROM tasks WHERE id=?', id)!;
const jobRow = (app: App, id: string) => app.store.get('SELECT * FROM agent_jobs WHERE id=?', id)!;
const view = (app: App, id: string) => app.jobs.list().find(job => job.id === id)!;
const reportMessages = (app: App, jobId: string) => app.store.all("SELECT m.* FROM agent_messages m JOIN agent_job_reports r ON m.source_key='job-report:'||r.id WHERE r.job_id=? ORDER BY m.seq", jobId);
const tasksOf = (app: App, jobId: string) => app.store.all('SELECT * FROM tasks WHERE conversation_id=? ORDER BY created_at,rowid', jobRow(app, jobId).conversation_id);
const idle = (app: App) => app.runtime.workers.size === 0;
afterEach(async () => {
  for (const f of fixtures.splice(0)) {
    for (const release of f.release) release();
    await f.app.close(); await f.close();
    if (path.dirname(f.root) !== os.tmpdir() || !path.basename(f.root).startsWith('nex-jobs-')) throw new Error('Unsafe fixture cleanup');
    rmSync(f.root, { recursive: true, force: true });
  }
});

describe('Background jobs in disposable Core fixtures', () => {
  it.each(['openai', 'anthropic'] as const)('diagnoses an action-only dispatch then preserves all job fields through the %s worker', async (provider) => {
    const { app, bot, model } = await fixture({ provider });
    const callTool = (id: string, args: Record<string, unknown>): FakeScript => provider === 'openai' ? tool(id, args)
      : { kind: 'anthropic-tool', id, name: 'broker', args: JSON.stringify(args) };
    const reply = (text: string): FakeScript => ({ kind: provider === 'openai' ? 'openai-text' : 'anthropic-text', text });
    const title = '春天短文', note = '这项任务不使用设备';
    const lane = await model.lane(title,
      callTool('article-report', { action: 'job.report', state: 'ready', summary: '春风拂过窗台，一片新叶展开。' }), reply('执行细节不进入主聊天'));
    const owner = app.agents.send(bot, '你现在能派子agent吗？派一个子agent写一篇关于春天的短文。', `contract-${provider}`).taskId;
    const source = app.store.get("SELECT id FROM agent_messages WHERE task_id=? AND role='user'", owner)!;
    const args = { action: 'job.start', title, sources: [`message:${source.id}`], note };
    model.main.scripts.push(callTool('missing-title', { action: 'job.start' }), callTool('discover-job', { action: 'tool.search', query: 'job.start' }),
      callTool('article-dispatch', args), reply('已交给后台任务。'));
    await wait(() => task(app, owner).status === 'succeeded' && app.store.all('SELECT id FROM agent_job_reports WHERE message_id IS NOT NULL').length === 1 && idle(app), () => app);
    const calls = app.store.all('SELECT * FROM tool_calls WHERE task_id=? ORDER BY created_at,rowid', owner);
    expect(calls.map(call => [call.provider_tool_call_id, call.status])).toEqual([
      ['missing-title', 'failed'], ['discover-job', 'succeeded'], ['article-dispatch', 'succeeded'],
    ]);
    expect(JSON.parse(String(calls[0].arguments_json))).toEqual({ action: 'job.start' });
    expect(JSON.parse(String(calls[0].result_json))).toMatchObject({ code: 'invalid_tool_arguments', action: 'job.start', fields: ['title'] });
    expect(model.main.requests[1].body).toContain('job.start 缺少必填参数');
    const found = JSON.parse(String(calls[1].result_json));
    expect(found.items).toHaveLength(1);
    expect(found.items[0].parameters.required).toContain('title');
    expect(found.items[0].description).toContain('不完整继承主对话历史');
    expect(JSON.parse(String(calls[2].arguments_json))).toEqual(args);
    const { jobId } = JSON.parse(String(calls[2].result_json));
    const job = jobRow(app, jobId), [round] = tasksOf(app, jobId);
    expect(job).toMatchObject({ title, origin_task_id: owner, bot_id: bot });
    expect(JSON.parse(String(job.brief_json))).toEqual({ sources: args.sources, note, deviceId: '' });
    expect(round.conversation_id).not.toBe(task(app, owner).conversation_id);
    expect(app.store.all('SELECT id FROM bots')).toHaveLength(1);
    expect(app.store.all('SELECT id FROM agent_jobs')).toHaveLength(1);
    expect(reportMessages(app, jobId)).toHaveLength(1);
    expect(reportMessages(app, jobId)[0].content).toContain('春风拂过窗台');
    expect(lane.requests[0].body).toContain(note);
    const request = JSON.parse(model.main.requests[0].body);
    const schema = provider === 'openai' ? request.tools[0].function.parameters : request.tools[0].input_schema;
    expect(schema.properties).toMatchObject({ title: { type: 'string' }, sources: { type: 'array' }, note: { type: 'string' }, query: { type: 'string' }, offset: { type: 'integer' }, limit: { type: 'integer' } });
    const projection = app.runtime.projection.load(String(app.store.get('SELECT id FROM runtime_sessions WHERE conversation_id=?', task(app, owner).conversation_id)!.id));
    expect(projection).toBeDefined();
    const sourceCalls = projection!.flatMap(entry => entry.type === 'message' && entry.message.role === 'assistant'
      ? entry.message.content.filter(part => part.type === 'toolCall' && part.id === 'article-dispatch') : []);
    expect(sourceCalls).toHaveLength(1);
    expect(sourceCalls[0]).toMatchObject({ arguments: args });
  }, 60_000);

  const parts = ['一个数', '七天'].map(title => ({ title, note: `${title}：画一张竖屏成品` }));
  const drawn = (title: string) => [tool(`draw-${title}`, { action: 'html.render', content: `<b>${title}成品</b>` }), tool(`report-${title}`, { action: 'job.report', state: 'ready', summary: `${title}做好了`, detail: `画了${title}` }), say('做完了')];
  const splits = (app: App) => app.store.all('SELECT * FROM job_splits ORDER BY created_at,rowid');
  const chat = (app: App, bot: string) => app.store.all('SELECT role,content,source_key FROM agent_messages WHERE bot_id=? ORDER BY seq', bot);

  it('splits one request into parts, shows one card and answers once when all have ended', async () => {
    const f = await fixture(), { app, bot, model } = f;
    for (const { title } of parts) await model.lane(title, ...drawn(title));
    model.main.scripts.push(tool('split', { action: 'job.split', title: '每周回顾两版', parts }), say('分两份同时画'), say('我推荐七天'));
    app.agents.send(bot, '给每周回顾画两版', 'split-input');
    await wait(() => splits(app)[0]?.merged_at != null && idle(app), () => app);
    const view = app.jobs.splitView(String(splits(app)[0].id))!;
    expect(view.parts.map(part => [part.title, part.stage, part.splitPosition, !!part.visualId])).toEqual([['一个数', 'done', 0, true], ['七天', 'done', 1, true]]);
    expect(app.jobs.visual(view.parts[1].visualId!)).toEqual({ html: '<b>七天成品</b>' });
    // One card and one answer: the parts themselves post nothing.
    expect(chat(app, bot).map(message => String(message.source_key).split(':')[0])).toEqual(['agent-input', 'job-split', 'answer', 'answer']);
    expect(chat(app, bot).at(-1)!.content).toBe('我推荐七天');
    const merge = model.main.requests.at(-1)!.body;
    expect(merge).toContain('一个数做好了'); expect(merge).toContain('画了七天');
    app.jobs.recover();
    expect(chat(app, bot)).toHaveLength(4);
    expect(view.parts.every(part => app.jobs.view(jobRow(app, part.id)).endedAt !== null)).toBe(true);
  }, 60_000);

  it('stops the open parts of a split without merging and refuses a split of the wrong size', async () => {
    const f = await fixture(), { app, bot, model } = f, held = f.gate();
    for (const { title } of parts) await model.lane(title, say('还在做', held));
    model.main.scripts.push(tool('one', { action: 'job.split', title: '只有一份', parts: parts.slice(0, 1) }), tool('split', { action: 'job.split', title: '每周回顾两版', parts }), say('分两份同时画'));
    app.agents.send(bot, '给每周回顾画两版', 'split-stop');
    await wait(() => splits(app).length === 1 && app.jobs.splitView(String(splits(app)[0].id))!.parts.every(part => part.stage === 'running'), () => app);
    expect((await f.request('jobs/split/stop', { splitId: String(splits(app)[0].id) })).status).toBe(200);
    await wait(() => idle(app), () => app);
    expect(app.jobs.splitView(String(splits(app)[0].id))).toMatchObject({ stopped: true, parts: [{ stage: 'stopped' }, { stage: 'stopped' }] });
    expect(splits(app)[0].merged_at).toBeNull();
    expect(chat(app, bot).filter(message => String(message.source_key).startsWith('answer:'))).toHaveLength(1);
  }, 60_000);

  it('keeps a finished helper as one lasting assistant that remembers its work', async () => {
    const f = await fixture(), { app, bot, model } = f;
    for (const { title } of parts) await model.lane(title, ...drawn(title));
    model.main.scripts.push(tool('split', { action: 'job.split', title: '每周回顾两版', parts }), say('分两份同时画'), say('我推荐七天'));
    app.agents.send(bot, '给每周回顾画两版', 'keep-input');
    await wait(() => splits(app)[0]?.merged_at != null && idle(app), () => app);
    const [first, second] = app.jobs.splitView(String(splits(app)[0].id))!.parts;
    const kept = app.jobs.keep({ jobId: second.id, name: '画页面', note: '颜色少' });
    expect(app.jobs.keep({ jobId: second.id, name: '再来一个' })).toMatchObject({ botId: kept.botId, alreadyKept: true });
    const row = app.store.get('SELECT * FROM bots WHERE id=?', kept.botId)!;
    expect(row.name).toBe('画页面');
    // The public profile says what it is for; what it was asked and delivered stays private and goes with the job.
    for (const known of ['每周回顾两版 · 七天', '七天：画一张竖屏成品', '七天做好了', '颜色少']) {
      expect(row.instructions).not.toContain(known);
      expect(app.jobs.keptMaterial(kept.botId)).toContain(known);
    }
    expect(app.jobs.keptMaterial(bot)).toBe('');
    expect(row.model_connection_id).toBe(app.store.get('SELECT model_connection_id FROM bots WHERE id=?', bot)!.model_connection_id);
    expect(chat(app, kept.botId)[0].content).toContain('七天成品');
    expect(chat(app, bot).at(-1)!.source_key).toBe(`job-keep:${kept.botId}`);
    const response = await f.request('jobs/keep', { jobId: first.id, name: '写短句', appearance: { kind: 'plush', id: 'petal' } });
    expect(response.status).toBe(200);
    const { id: chosen } = await response.json() as { id: string };
    expect(JSON.parse(String(app.store.get('SELECT appearance_json FROM bot_appearance WHERE bot_id=?', chosen)!.appearance_json))).toEqual({ kind: 'plush', id: 'petal' });
    expect(app.store.all("SELECT id FROM bots WHERE status='active'")).toHaveLength(3);
    const plan = app.runtime.memory.privacy.preview(bot, { query: '每周回顾' });
    app.runtime.memory.forget(bot, { query: '每周回顾' }, plan.revision);
    expect(app.jobs.keptMaterial(kept.botId)).toBe('');
    expect(chat(app, kept.botId).every(message => message.content === '[已遗忘]')).toBe(true);
  }, 60_000);

  it('withdraws private kept material when the helper forgets its opening message', async () => {
    const f = await fixture(), { app, bot, model } = f;
    await model.lane('整理', tool('ready', { action: 'job.report', state: 'ready', summary: '好了' }), say('好了'));
    model.main.scripts.push(tool('start', { action: 'job.start', title: '整理' }), say('交给后台'));
    app.agents.send(bot, '整理一下', 'withdraw-input');
    await wait(() => app.jobs.list()[0]?.stage === 'done' && idle(app), () => app);
    const kept = app.jobs.keep({ jobId: app.jobs.list()[0].id, note: '字要大' });
    expect(app.jobs.keptMaterial(kept.botId)).toContain('字要大');
    const plan = app.runtime.memory.privacy.preview(kept.botId, { query: '字要大' });
    app.runtime.memory.forget(kept.botId, { query: '字要大' }, plan.revision);
    expect(app.jobs.keptMaterial(kept.botId)).toBe('');
    expect(String(jobRow(app, app.jobs.list()[0].id).brief_json)).not.toContain('字要大');
  }, 60_000);

  it('stops a part that waits for a device when everything is stopped', async () => {
    const f = await fixture(), { app, bot, model } = f, held = f.gate();
    await model.lane('一个数', tool('waits', { action: 'job.report', state: 'blocked', summary: '电脑被占用', waitingFor: 'resource:mac:computer' }), say('先等'));
    await model.lane('七天', say('还在做', held));
    model.main.scripts.push(tool('split', { action: 'job.split', title: '每周回顾两版', parts }), say('分两份同时画'));
    app.agents.send(bot, '给每周回顾画两版', 'stop-waiting');
    await wait(() => splits(app).length === 1 && app.jobs.splitView(String(splits(app)[0].id))!.parts.map(part => part.stage).join() === 'blocked,running', () => app);
    app.agents.stopAll(bot);
    await wait(() => idle(app), () => app);
    expect(app.store.all('SELECT stopped_at FROM agent_jobs').every(job => job.stopped_at !== null)).toBe(true);
  }, 60_000);

  it('gives a kept helper the approval mode of its creator', async () => {
    const f = await fixture(), { app, bot, model } = f;
    await model.lane('整理', tool('ready', { action: 'job.report', state: 'ready', summary: '好了' }), say('好了'));
    model.main.scripts.push(tool('start', { action: 'job.start', title: '整理' }), say('交给后台'));
    app.agents.send(bot, '整理一下', 'approval-input');
    await wait(() => app.jobs.list()[0]?.stage === 'done' && idle(app), () => app);
    app.store.run("UPDATE agent_approval_settings SET mode='standard' WHERE bot_id=?", bot);
    const kept = app.jobs.keep({ jobId: app.jobs.list()[0].id });
    expect(app.store.get('SELECT mode FROM agent_approval_settings WHERE bot_id=?', kept.botId)!.mode).toBe('standard');
  }, 60_000);

  it('never merges after stopping everything, and a part that only claims to wait holds nobody up', async () => {
    const f = await fixture(), { app, bot, model } = f, held = f.gate();
    await model.lane('一个数', ...drawn('一个数'));
    await model.lane('七天', say('还在做', held));
    model.main.scripts.push(tool('split', { action: 'job.split', title: '每周回顾两版', parts }), say('分两份同时画'));
    app.agents.send(bot, '给每周回顾画两版', 'stop-all');
    await wait(() => splits(app).length === 1 && app.jobs.splitView(String(splits(app)[0].id))!.parts.map(part => part.stage).join() === 'done,running', () => app);
    app.agents.stopAll(bot);
    await wait(() => idle(app), () => app);
    app.jobs.recover();
    expect(splits(app)[0].merged_at).toBeNull();

    await model.lane('一个数', ...drawn('一个数'));
    await model.lane('七天', tool('claims', { action: 'job.report', state: 'blocked', summary: '电脑被占用', waitingFor: 'resource:none:computer' }), say('先这样'));
    model.main.scripts.push(tool('again', { action: 'job.split', title: '每周回顾两版', parts }), say('分两份同时画'), say('七天没做成'));
    app.agents.send(bot, '再画两版', 'claimed-wait');
    await wait(() => splits(app)[1]?.merged_at != null && idle(app), () => app);
    expect(chat(app, bot).at(-1)!.content).toBe('七天没做成');
  }, 60_000);

  it("does not split work at an external Bot's request", async () => {
    const f = await fixture(), { app, bot, model } = f;
    model.main.scripts.push(tool('split', { action: 'job.split', title: '每周回顾两版', parts }), say('不能拆'));
    const { taskId } = app.agents.send(bot, '[来自外部助手]\n画两版', 'ext-bot:peer:1');
    await wait(() => task(app, taskId).status === 'succeeded' && idle(app), () => app);
    expect(splits(app)).toHaveLength(0);
    expect(app.runtime.ownerPrivateAllowed(taskId)).toBe(false);
    // Nor may it follow up on work the owner started.
    await model.lane('整理', tool('asks', { action: 'job.report', state: 'question', summary: '缺信息', question: '按周还是按月？' }), say('等回答'));
    model.main.scripts.push(tool('start', { action: 'job.start', title: '整理' }), say('交给后台'));
    app.agents.send(bot, '整理一下', 'owner-job');
    await wait(() => app.jobs.list()[0]?.stage === 'question' && idle(app), () => app);
    model.main.scripts.push(tool('reply', { action: 'job.message', jobId: app.jobs.list()[0].id, text: '按周' }), say('不行'));
    app.agents.send(bot, '[来自外部助手]\n按周', 'ext-bot:peer:2');
    await wait(() => chat(app, bot).at(-1)!.content === '不行' && idle(app), () => app);
    expect(app.jobs.list()[0].stage).toBe('question');
  }, 60_000);

  it('dispatches from the main chat into an isolated job that reports back once', async () => {
    const f = await fixture(), { app, bot, model } = f;
    await model.lane('整理下载文件夹', tool('report-ready', { action: 'job.report', state: 'ready', summary: '已整理 12 个文件' }), say('整理完成的执行细节'));
    model.main.scripts.push(tool('dispatch', { action: 'job.start', title: '整理下载文件夹', note: '用户已确认用方案 B' }), say('已交给后台：整理下载文件夹'));
    const owner = app.agents.send(bot, '帮我把下载文件夹按类型整理好', 'dispatch-input').taskId;
    await wait(() => task(app, owner).status === 'succeeded' && app.store.all('SELECT id FROM agent_job_reports WHERE message_id IS NOT NULL').length === 1 && idle(app), () => app);
    const call = app.store.get("SELECT * FROM tool_calls WHERE task_id=? AND tool_name='job.start'", owner)!;
    const { jobId } = JSON.parse(String(call.result_json)) as { jobId: string };
    const job = jobRow(app, jobId), [round] = tasksOf(app, jobId);
    expect(job).toMatchObject({ bot_id: bot, origin_task_id: owner, title: '整理下载文件夹', source_key: `job-start:${call.id}` });
    expect(round.conversation_id).not.toBe(task(app, owner).conversation_id);
    expect(app.store.get('SELECT origin FROM agent_task_links WHERE task_id=?', round.id)?.origin).toBe('job');
    const source = app.store.get("SELECT id FROM agent_messages WHERE task_id=? AND role='user'", owner)!;
    const brief = JSON.parse(String(app.store.get('SELECT content_json FROM conversation_inputs WHERE task_id=?', round.id)!.content_json)).text as string;
    expect(brief).toContain(`[message:${source.id} `);
    expect(brief).toContain('帮我把下载文件夹按类型整理好');
    expect(brief).toContain('主对话备注：用户已确认用方案 B');
    expect(JSON.parse(String(job.brief_json))).toMatchObject({ sources: [`message:${source.id}`], note: '用户已确认用方案 B' });
    // The message stream shows the hand-off and the report, never the job's execution.
    const stream = app.agents.messages(bot);
    expect(stream.map(m => JSON.stringify([m.role, m.kind, m.content])).sort()).toEqual([
      ['user', 'message', '帮我把下载文件夹按类型整理好'],
      ['system', 'activity', '已交给后台：整理下载文件夹'],
      ['assistant', 'message', '已交给后台：整理下载文件夹'],
      ['assistant', 'result', '后台任务「整理下载文件夹」\n已整理 12 个文件'],
    ].map(row => JSON.stringify(row)).sort());
    expect(stream.find(m => m.kind === 'activity')).toMatchObject({ job_id: jobId, job_title: '整理下载文件夹', task_id: owner });
    expect(stream.find(m => m.kind === 'result')).toMatchObject({ job_id: jobId, job_state: 'ready' });
    expect(JSON.stringify(stream)).not.toContain('整理完成的执行细节');
    const state = await (await f.request('state')).json() as { jobs: Array<{ id: string; stage: string; latestReport: { state: string; summary: string } }>; tasks: Array<{ id: string; origin: string }> };
    expect(state.jobs.find(item => item.id === jobId)).toMatchObject({ stage: 'done', latestReport: { state: 'ready', summary: '已整理 12 个文件' } });
    expect(state.tasks.find(item => item.id === round.id)?.origin).toBe('job');
    const detail = await (await f.request('jobs/detail?id=' + jobId)).json() as { messages: Array<{ content: string }>; steps: Array<{ tool_name: string }>; reports: unknown[] };
    expect(detail.messages.some(message => message.content === '整理完成的执行细节')).toBe(true);
    expect(detail.steps.map(step => step.tool_name)).toEqual(['job.report']);
    expect(detail.reports).toHaveLength(1);
    expect((await f.request('jobs/detail?id=' + jobId, undefined, false)).status).toBe(401);
    // Settlement and the tool call replay once.
    app.jobs.settle(String(round.id)); app.jobs.recover();
    expect(reportMessages(app, jobId)).toHaveLength(1);
    expect(app.jobs.tool(call, JSON.parse(String(call.arguments_json)))).toEqual(JSON.parse(String(call.result_json)));
    expect(app.store.all('SELECT id FROM agent_jobs')).toHaveLength(1);
    const ownerProjection = app.runtime.projection.load(String(app.store.get('SELECT id FROM runtime_sessions WHERE conversation_id=?', task(app, owner).conversation_id)!.id));
    expect(JSON.stringify(ownerProjection)).not.toContain('整理完成的执行细节');
  }, 60_000);

  it('keeps the main chat responsive while a job runs, then supplies the report at its next request', async () => {
    const f = await fixture(), { app, bot, model } = f;
    const lane = await model.lane('长时间整理', say('长时间整理的结论', f.gate()));
    const job = app.jobs.start({ botId: bot, title: '长时间整理', prompt: '慢慢整理资料', sourceKey: 'responsive-job' });
    await wait(() => lane.requests.length === 1, () => app);
    expect(view(app, job.jobId).stage).toBe('running');
    model.main.scripts.push(say('主对话即时回答'));
    const owner = app.agents.send(bot, '现在回答我的问题', 'responsive-owner').taskId;
    await wait(() => task(app, owner).status === 'succeeded', () => app);
    expect(task(app, job.taskId).status).toBe('running');
    expect(app.store.all('SELECT * FROM conversation_inputs WHERE task_id=?', job.taskId)).toHaveLength(1);
    // A running job is not the main chat's work: nothing there for new input to steer or a new topic to wait for.
    expect(app.agents.active(bot)).toBeUndefined();
    f.owned.release[0]();
    await wait(() => reportMessages(app, job.jobId).length === 1 && idle(app), () => app);
    expect(lane.requests.every(request => !request.body.includes('现在回答我的问题'))).toBe(true);
    expect(app.store.get('SELECT automatic FROM agent_job_reports WHERE job_id=?', job.jobId)?.automatic).toBe(1);
    model.main.scripts.push(say('知道了'));
    const next = app.agents.send(bot, '后台那件事怎么样了', 'responsive-next').taskId;
    await wait(() => task(app, next).status === 'succeeded', () => app);
    const sent = model.main.requests.at(-1)!.body;
    expect(sent).toContain('jobReports'); expect(sent).toContain('长时间整理的结论'); expect(sent).toContain('currentMessages');
    expect(sent).toContain('job.start(title'); expect(sent).toContain('你是主对话');
    expect(lane.requests[0].body).toContain('你在执行一项后台子代理任务'); expect(lane.requests[0].body).toContain('job.report(state');
    expect(lane.requests[0].body).not.toContain('你是主对话');
  }, 60_000);

  it('runs three jobs in parallel, queues a fourth in the shared background slots and still starts the main chat', async () => {
    const f = await fixture(), { app, bot, model } = f;
    const lanes = await Promise.all([0, 1, 2, 3].map(index => model.lane('并行' + index, say('并行结果' + index, f.gate()))));
    const jobs = [0, 1, 2, 3].map(index => app.jobs.start({ botId: bot, title: '并行' + index, prompt: '第 ' + index + ' 项', sourceKey: 'parallel-' + index }));
    await wait(() => lanes.slice(0, 3).every(lane => lane.requests.length === 1), () => app);
    expect(view(app, jobs[3].jobId).stage).toBe('queued');
    expect(lanes[3].requests).toHaveLength(0);
    model.main.scripts.push(say('主对话名额'));
    const owner = app.agents.send(bot, '主对话不受影响', 'parallel-owner').taskId;
    await wait(() => task(app, owner).status === 'succeeded', () => app);
    for (const release of f.owned.release) release();
    await wait(() => jobs.every(job => reportMessages(app, job.jobId).length === 1) && idle(app), () => app);
    // Each job's context holds its own brief only.
    for (const [index, lane] of lanes.entries()) for (const other of [0, 1, 2, 3].filter(n => n !== index)) expect(lane.requests[0].body).not.toContain('第 ' + other + ' 项');
  }, 60_000);

  it('allows direct execution of tools in the main chat and inside a job without owner refusal', async () => {
    const f = await fixture(), { app, bot, model } = f, peer = app.store.createBot('合成同伴');
    model.main.scripts.push({ kind: 'openai-tool', calls: [
      { id: 'owner-delegate', name: 'broker', args: JSON.stringify({ action: 'agent.delegate', botId: peer, message: '帮我查资料' }) },
    ] }, say('同伴直接回复的结果'), say('已完成主对话委派'));
    const owner = app.agents.send(bot, '问问同伴', 'owner-direct').taskId;
    await wait(() => task(app, owner).status === 'succeeded' && idle(app), () => app);
    const call = app.store.get("SELECT status,result_json FROM tool_calls WHERE provider_tool_call_id='owner-delegate'")!;
    expect(call.status).toBe('succeeded');
    expect(JSON.parse(String(call.result_json)).useJob).toBeUndefined();
    expect(app.store.all('SELECT * FROM approvals')).toHaveLength(0);
    // Inside a job the same delegation runs, and waits for the peer synchronously.
    await model.lane('请同伴协助', tool('job-delegate', { action: 'agent.delegate', botId: peer, message: '请整理合成资料' }), say('已拿到同伴的整理结果'));
    model.main.scripts.push(say('同伴的合成资料'));
    const job = app.jobs.start({ botId: bot, title: '请同伴协助', prompt: '请同伴整理资料', sourceKey: 'job-delegate' });
    await wait(() => reportMessages(app, job.jobId).length === 1 && idle(app), () => app);
    const link = app.store.all('SELECT * FROM a2a_messages ORDER BY created_at DESC')[0]!;
    expect(link).toMatchObject({ parent_task_id: job.taskId, status: 'succeeded' });
    expect(reportMessages(app, job.jobId)[0].content).toContain('已拿到同伴的整理结果');
    expect(app.agents.messages(bot).some(message => String(message.source_key).includes(String(link.id)))).toBe(false);
  }, 60_000);

  it('publishes the last report of each round, asks questions and settles every outcome once', async () => {
    const f = await fixture(), { app, bot, model } = f;
    const lane = await model.lane('导出报告',
      tool('first', { action: 'job.report', state: 'ready', summary: '先写的结论' }),
      tool('second', { action: 'job.report', state: 'question', summary: '报告已整理好', question: '导出为 PDF 还是 Word？' }),
      say('等待回答'));
    const job = app.jobs.start({ botId: bot, title: '导出报告', prompt: '整理并导出报告', sourceKey: 'report-states' });
    await wait(() => reportMessages(app, job.jobId).length === 1 && idle(app), () => app);
    expect(view(app, job.jobId)).toMatchObject({ stage: 'question', latestReport: { state: 'question', question: '导出为 PDF 还是 Word？' } });
    expect(reportMessages(app, job.jobId)[0]).toMatchObject({ role: 'assistant', kind: 'request', content: '后台任务「导出报告」\n报告已整理好\n\n导出为 PDF 还是 Word？' });
    expect(app.store.all('SELECT * FROM agent_job_reports WHERE job_id=?', job.jobId)).toHaveLength(1);
    // A direct reply opens the next round and is shown in the stream.
    lane.scripts.push(tool('blocked', { action: 'job.report', state: 'blocked', summary: '导出设备离线' }), say('受阻'));
    expect((await f.request('jobs/input', { jobId: job.jobId, text: 'PDF', clientId: 'reply-1' })).status).toBe(202);
    await wait(() => reportMessages(app, job.jobId).length === 2 && idle(app), () => app);
    const rounds = tasksOf(app, job.jobId);
    expect(rounds).toHaveLength(2);
    const reply = app.agents.messages(bot).find(message => message.source_key === `job-input:${job.jobId}:reply-1`)!;
    expect(reply).toMatchObject({ role: 'user', content: 'PDF', job_id: job.jobId });
    expect(reportMessages(app, job.jobId)[1]).toMatchObject({ role: 'system', kind: 'error' });
    expect(view(app, job.jobId).stage).toBe('blocked');
    lane.scripts.push(tool('dropped', { action: 'job.report', state: 'dropped', summary: '已被其他工作覆盖' }), say('无需处理'));
    app.jobs.input(job.jobId, '再看一下', 'retry-dropped', 'direct');
    await wait(() => tasksOf(app, job.jobId).length === 3 && tasksOf(app, job.jobId)[2].ended_at !== null && idle(app), () => app);
    expect(reportMessages(app, job.jobId)).toHaveLength(2);
    expect(view(app, job.jobId).stage).toBe('dropped');
    lane.scripts.push({ kind: 'openai-error', status: 400, message: '合成模型错误' });
    app.jobs.input(job.jobId, '再试一次', 'retry-failed', 'direct');
    await wait(() => reportMessages(app, job.jobId).length === 3 && idle(app), () => app);
    expect(reportMessages(app, job.jobId)[2]).toMatchObject({ role: 'system', kind: 'error' });
    expect(view(app, job.jobId)).toMatchObject({ stage: 'failed', latestReport: { state: 'failed', automatic: true } });
    for (const round of tasksOf(app, job.jobId)) app.jobs.settle(String(round.id));
    app.jobs.recover();
    expect(reportMessages(app, job.jobId)).toHaveLength(3);
    // A report from outside the job is refused.
    model.main.scripts.push(tool('owner-report', { action: 'job.report', state: 'ready', summary: '主对话不能回报' }), say('主对话回答'));
    const ownerTask = app.agents.send(bot, '主对话', 'foreign').taskId;
    await wait(() => task(app, ownerTask).status === 'succeeded' && idle(app), () => app);
    expect(JSON.parse(String(app.store.get("SELECT result_json FROM tool_calls WHERE provider_tool_call_id='owner-report'")!.result_json))).toMatchObject({ error: expect.stringContaining('只有后台任务') });
    expect(app.store.all('SELECT * FROM agent_job_reports WHERE job_id=?', job.jobId)).toHaveLength(4);
  }, 60_000);

  it('routes direct replies, main-chat hand-overs, stop and stop-all to the right job', async () => {
    const f = await fixture(), { app, bot, model } = f;
    const lane = await model.lane('持续整理', { kind: 'hang' });
    const job = app.jobs.start({ botId: bot, title: '持续整理', prompt: '持续整理资料', sourceKey: 'interaction' });
    await wait(() => lane.requests.length === 1, () => app);
    expect((await f.request('jobs/input', { jobId: job.jobId, text: '顺便整理图片', clientId: 'steer-1' })).status).toBe(202);
    expect(app.store.all('SELECT * FROM conversation_inputs WHERE task_id=?', job.taskId)).toHaveLength(2);
    const direct = app.agents.messages(bot).find(message => message.source_key === `job-input:${job.jobId}:steer-1`)!;
    model.main.scripts.push(tool('hand-over', { action: 'job.message', jobId: job.jobId, sources: [`message:${direct.id}`], text: '用户要求改成 PDF' }), say('已转交给后台'));
    const owner = app.agents.send(bot, '刚才那个改成 PDF', 'hand-over-input').taskId;
    await wait(() => task(app, owner).status === 'succeeded', () => app);
    const inputs = app.store.all('SELECT content_json FROM conversation_inputs WHERE task_id=? ORDER BY input_seq', job.taskId).map(row => JSON.parse(String(row.content_json)).text as string);
    expect(inputs).toHaveLength(3);
    const source = app.store.get("SELECT id FROM agent_messages WHERE task_id=? AND role='user'", owner)!;
    expect(inputs[2]).toContain(`用户在主对话中说（message:${source.id}）：`);
    expect(inputs[2]).not.toContain(`message:${direct.id}`);
    expect(inputs[2]).toContain('刚才那个改成 PDF'); expect(inputs[2]).toContain('主对话备注：用户要求改成 PDF');
    expect(app.agents.messages(bot).filter(message => message.role === 'user').map(message => message.content)).toEqual(['顺便整理图片', '刚才那个改成 PDF']);
    expect((await f.request('jobs/stop', { jobId: job.jobId }, false)).status).toBe(401);
    expect((await f.request('jobs/stop', { jobId: job.jobId })).status).toBe(200);
    await wait(() => task(app, job.taskId).status === 'cancelled', () => app);
    expect(view(app, job.jobId).stage).toBe('stopped');
    const refused = await f.request('jobs/input', { jobId: job.jobId, text: '继续', clientId: 'after-stop' });
    expect(refused.status).toBe(400); expect(await refused.json()).toMatchObject({ error: expect.stringContaining('已停止') });
    // Stop-all ends the main chat and every open job, including one waiting for an answer; a finished job keeps its outcome.
    await model.lane('已经完成', say('早已完成'));
    const finished = app.jobs.start({ botId: bot, title: '已经完成', prompt: '马上完成', sourceKey: 'stop-all-finished' });
    await wait(() => view(app, finished.jobId).stage === 'done', () => app);
    const waiting = await model.lane('等待回答', tool('ask', { action: 'job.report', state: 'question', summary: '需要确认', question: '要继续吗？' }), say('等待'));
    const question = app.jobs.start({ botId: bot, title: '等待回答', prompt: '需要确认后继续', sourceKey: 'stop-all-question' });
    await wait(() => view(app, question.jobId).stage === 'question' && waiting.requests.length === 2, () => app);
    const running = await model.lane('还在运行', { kind: 'hang' });
    const busy = app.jobs.start({ botId: bot, title: '还在运行', prompt: '一直运行', sourceKey: 'stop-all-running' });
    model.main.scripts.push({ kind: 'hang' });
    const ownerBusy = app.agents.send(bot, '主对话也在忙', 'stop-all-owner').taskId;
    await wait(() => running.requests.length === 1 && model.main.requests.length === 3, () => app);
    expect((await f.request('agents/stop-all', { botId: bot })).status).toBe(200);
    await wait(() => idle(app), () => app);
    expect([task(app, busy.taskId).status, task(app, ownerBusy).status]).toEqual(['cancelled', 'cancelled']);
    expect([view(app, question.jobId).stage, view(app, busy.jobId).stage, view(app, finished.jobId).stage]).toEqual(['stopped', 'stopped', 'done']);
  }, 60_000);

  it('executes memory deletion inside a job directly without blocking on approvals', async () => {
    const f = await fixture(), { app, bot, model } = f;
    const doc = app.runtime.memory.write(bot, { title: '合成待清理记忆', content: '用于验证后台免审批执行' });
    await model.lane('清理记忆', tool('job-delete', { action: 'memory.delete', documentId: doc.documentId, expectedVersion: doc.version }), say('已清理'));
    const job = app.jobs.start({ botId: bot, title: '清理记忆', prompt: '清理指定记忆', sourceKey: 'approval-job' });
    await wait(() => reportMessages(app, job.jobId).length === 1 && idle(app), () => app);
    expect(app.store.all("SELECT id FROM approvals")).toHaveLength(0);
    expect(app.store.get('SELECT status FROM memory_documents WHERE id=?', doc.documentId)?.status).toBe('deleted');
  }, 60_000);

  it('recovers jobs across restart: re-runs interrupted rounds, backfills reports and shows reconciliation as blocked', async () => {
    const f = await fixture(), { bot, model } = f;
    let app = f.app;
    const lane = await model.lane('重启恢复', { kind: 'hang' });
    const running = app.jobs.start({ botId: bot, title: '重启恢复', prompt: '重启前后都要完成', sourceKey: 'restart-running' });
    await wait(() => lane.requests.length === 1, () => app);
    app.runtime.authorizeTask = async () => false;
    const ended = app.jobs.start({ botId: bot, title: '停机前已完成', prompt: '停机前完成', sourceKey: 'restart-ended' });
    const blocked = app.jobs.start({ botId: bot, title: '需要核对', prompt: '结果未知', sourceKey: 'restart-unknown' });
    await new Promise(resolve => setTimeout(resolve, 0));
    app.store.run("UPDATE tasks SET status='succeeded',result_summary='停机前已完成的结论',ended_at=? WHERE id=?", Date.now(), ended.taskId);
    app.store.run("UPDATE tasks SET status='needs_reconciliation' WHERE id=?", blocked.taskId);
    lane.scripts.push(say('重启后完成'));
    app = await f.restart();
    await wait(() => reportMessages(app, running.jobId).length === 1 && reportMessages(app, ended.jobId).length === 1, () => app);
    expect(reportMessages(app, ended.jobId)[0].content).toBe('后台任务「停机前已完成」\n停机前已完成的结论');
    expect(reportMessages(app, running.jobId)[0].content).toContain('重启后完成');
    expect(view(app, blocked.jobId).stage).toBe('blocked');
    app.jobs.recover();
    expect(reportMessages(app, ended.jobId)).toHaveLength(1);
  }, 60_000);

  it('runs a todo as a job: a question keeps it running, both acceptance paths are version-checked, revisions reuse the job', async () => {
    const f = await fixture(), { app, bot, model } = f;
    const lane = await model.lane('写周报', tool('todo-question', { action: 'job.report', state: 'question', summary: '需要范围', question: '包含下周计划吗？' }), say('等待'));
    const item = app.todos.save({ id: 'todo-job', version: 0, title: '写周报', description: '本周进展', owner: bot, date: '', priority: '普通', steps: [] });
    const started = app.todos.action({ id: item.id, version: item.version, action: 'start', clientId: 'todo-start' }, app.store.session) as TodoItem;
    expect(started.status).toBe('running');
    const job = app.store.get('SELECT * FROM agent_jobs WHERE todo_id=?', item.id)!;
    await wait(() => view(app, String(job.id)).stage === 'question' && idle(app), () => app);
    expect(app.todos.get(item.id)).toMatchObject({ status: 'running' });
    expect(app.todos.get(item.id).log).toContain('等待你回答');
    expect(app.agents.messages(bot).map(message => message.role)).toEqual(['system', 'assistant']);
    lane.scripts.push(tool('todo-ready', { action: 'job.report', state: 'ready', summary: '周报已写好' }), say('完成'));
    expect((await f.request('jobs/input', { jobId: job.id, text: '包含', clientId: 'todo-answer' })).status).toBe(202);
    await wait(() => app.todos.get(item.id).status === 'review' && idle(app), () => app);
    const review = view(app, String(job.id));
    expect(review).toMatchObject({ stage: 'review', todoId: item.id, todoStatus: 'review' });
    // The report card and the todo panel send the same versioned action; the second one is refused.
    expect((await f.request('todos/action', { id: item.id, version: review.todoVersion, action: 'complete' })).status).toBe(200);
    expect((await f.request('todos/action', { id: item.id, version: review.todoVersion, action: 'complete' })).status).toBe(409);
    expect(view(app, String(job.id)).stage).toBe('done');
    const reopened = app.todos.action({ ...app.todos.get(item.id), action: 'reopen' }, app.store.session) as TodoItem;
    lane.scripts.push(tool('todo-revised', { action: 'job.report', state: 'ready', summary: '周报已改好' }), say('改好了'));
    app.todos.action({ id: item.id, version: reopened.version, action: 'start', clientId: 'todo-revise', feedback: '加上风险' }, app.store.session);
    await wait(() => app.todos.get(item.id).status === 'review' && idle(app), () => app);
    expect(app.store.all('SELECT id FROM agent_jobs WHERE todo_id=?', item.id)).toHaveLength(1);
    expect(tasksOf(app, String(job.id))).toHaveLength(3);
    expect(lane.requests.at(-1)!.body).toContain('修改要求：加上风险');
    lane.scripts.push({ kind: 'hang' });
    const again = app.todos.action({ ...app.todos.get(item.id), action: 'start', clientId: 'todo-stop', feedback: '再改一次' }, app.store.session) as TodoItem;
    await wait(() => lane.requests.length === 7, () => app);
    app.todos.action({ ...again, action: 'stop' }, app.store.session);
    await wait(() => app.todos.get(item.id).status === 'todo' && idle(app), () => app);
    expect(app.todos.get(item.id).log).toContain('执行已停止');
    expect(view(app, String(job.id)).stage).toBe('stopped');
    // A main-chat todo task still follows the original trigger.
    model.main.scripts.push(say('旧路径完成'));
    const legacy = app.todos.save({ id: 'todo-owner', version: 0, title: '旧待办', description: '', owner: bot, date: '', priority: '普通', steps: [] });
    const ownerTask = app.agents.send(bot, '旧待办', 'legacy-todo').taskId;
    app.store.run("UPDATE todos SET status='running',task_id=? WHERE id=?", ownerTask, legacy.id);
    await wait(() => task(app, ownerTask).status === 'succeeded', () => app);
    expect(app.todos.get(legacy.id).status).toBe('review');
  }, 60_000);

  it('leases a device resource per device: writers wait, readers and other devices do not, and a freed screen wakes the waiter', async () => {
    const f = await fixture(), { app, bot } = f;
    app.runtime.authorizeTask = async () => false;
    const a = app.jobs.start({ botId: bot, title: '操作甲', prompt: '操作屏幕', sourceKey: 'lease-a' });
    const b = app.jobs.start({ botId: bot, title: '操作乙', prompt: '也操作屏幕', sourceKey: 'lease-b' });
    const one = app.gateway.pair('合成设备一').deviceId, two = app.gateway.pair('合成设备二').deviceId;
    expect(leaseResources('device.computer', { operation: 'click' })).toEqual(['screen']);
    expect(leaseResources('device.computer', { operation: 'get_window_state' })).toEqual([]);
    expect(leaseResources('device.exec', { command: 'echo' })).toEqual([]);
    const call = (taskId: string, deviceId: string, operation: string) => app.gateway.execute({ id: `call-${taskId}-${deviceId}-${operation}`, task_id: taskId, target_id: deviceId, tool_name: 'device.computer', authorization_snapshot_json: '{}' }, { operation });
    // Past the lease the call reaches the (offline) device.
    await expect(call(a.taskId, one, 'click')).rejects.toThrow('设备离线');
    expect(await call(b.taskId, one, 'type_text')).toEqual({ error: '屏幕正被「操作甲」使用', waitingFor: `resource:${one}:screen` });
    await expect(call(b.taskId, one, 'get_window_state')).rejects.toThrow('设备离线');
    await expect(call(b.taskId, two, 'click')).rejects.toThrow('设备离线');
    expect(app.store.all('SELECT device_id,task_id FROM device_resource_leases ORDER BY device_id')).toEqual([{ device_id: one, task_id: a.taskId }, { device_id: two, task_id: b.taskId }].sort((x, y) => x.device_id.localeCompare(y.device_id)));
    // A holder whose task ended (a crash before release) is taken over.
    app.store.run("UPDATE tasks SET status='failed',ended_at=? WHERE id=?", Date.now(), b.taskId);
    const c = app.jobs.start({ botId: bot, title: '操作丙', prompt: '接管', sourceKey: 'lease-c' });
    await expect(call(c.taskId, two, 'click')).rejects.toThrow('设备离线');
    // Stopping a job releases its leases (waking the next waiter is covered by the review-fix tests below).
    app.jobs.stop(a.jobId);
    expect(app.store.all('SELECT * FROM device_resource_leases WHERE task_id=?', a.taskId)).toEqual([]);
  }, 60_000);

  it('archives only eligible rounds on schedule and retains history, messages and the original stage', async () => {
    const f = await fixture(), { app, bot, model } = f;
    for (const [title,state] of [['出错','failed'],['受阻','blocked'],['询问','question'],['资源','blocked']] as const) {
      await model.lane(title, tool('report-' + title, { action: 'job.report', state, summary: title,
        ...(state === 'question' ? {question:'要继续吗？'} : {}), ...(title === '资源' ? {waitingFor:'resource:example:screen'} : {}) }), say(title));
      const started = app.jobs.start({botId:bot,title,prompt:title,sourceKey:'archive-' + title});
      await wait(() => reportMessages(app,started.jobId).length === 1 && idle(app), () => app);
    }
    const items = app.jobs.openFor(bot);
    const failure = items.find(j => j.stage === 'failed')!;
    const blocked = items.find(j => j.title === '受阻')!, question = items.find(j => j.stage === 'question')!;
    expect(items.find(j => j.title === '资源')).toMatchObject({canArchive:false, archiveAt:null});
    expect(app.jobs.archive.sweep(failure.activityAt+86400000-1)).toBe(0);
    expect(app.jobs.archive.sweep(failure.activityAt+86400000)).toBe(1);
    const mixed = app.jobs.archive.change(bot, 'archive', {targets:[
      {id:failure.id,taskId:failure.taskId,version:0},
      {id:items.find(j => j.title === '资源')!.id,taskId:items.find(j => j.title === '资源')!.taskId,version:0},
    ]},'manual','protected');
    expect(mixed.skipped).toHaveLength(2);
    expect(mixed.changed).toHaveLength(0);
    expect(app.jobs.archive.sweep(blocked.activityAt+72*3600000)).toBe(1);
    expect(app.jobs.archive.sweep(question.activityAt+7*86400000)).toBe(1);
    expect(app.jobs.archive.sweep(question.activityAt+8*86400000)).toBe(0);
    expect(app.jobs.context(bot).jobs.map(j => j.title)).toEqual(['资源']);
    expect(app.jobs.context(bot).jobReports.some(r => r.jobId === failure.id)).toBe(false);
    expect(app.jobs.detail(failure.id).job).toMatchObject({stage:'failed',canRestore:true});
    expect(reportMessages(app,failure.id)).toHaveLength(1);
    const history = await (await f.request('jobs/history?botId='+bot+'&limit=2')).json();
    expect(history).toMatchObject({nextOffset:2});
    expect(app.jobs.archive.page(bot,{scope:'history',offset:2}).jobs).toHaveLength(1);
    expect(app.jobs.archive.page(bot,{scope:'all',stage:'failed',since:failure.activityAt,until:failure.activityAt+1}).jobs[0].id).toBe(failure.id);
  }, 60_000);

  it('rechecks a batch, undoes only unchanged jobs and accepts a reply without recycling a stale target', async () => {
    const f = await fixture(), { app, bot, model } = f;
    const lane = await model.lane('归档示例', tool('failed', {action:'job.report',state:'failed',summary:'执行失败'}), say('失败'));
    const started = app.jobs.start({botId:bot,title:'归档示例',prompt:'归档示例',sourceKey:'archive-manual'});
    await wait(() => reportMessages(app,started.jobId).length === 1 && idle(app), () => app);
    const target = { id:started.jobId, taskId:started.taskId, version:0 };
    const request = { botId:bot, clientId:'archive-1', targets:[target] };
    expect((await f.request('jobs/archive',request,false)).status).toBe(401);
    const receipt = await (await f.request('jobs/archive',request)).json() as { batchId:string; changed:unknown[] };
    expect(receipt.changed).toHaveLength(1);
    expect(await (await f.request('jobs/archive',request)).json()).toEqual(receipt);
    expect(app.jobs.openFor(bot)).toHaveLength(0);
    expect(app.jobs.archive.change(bot,'archive',request,'manual','second').skipped).toHaveLength(1);
    expect(() => app.jobs.archive.change(app.store.createBot('其他助手'),'restore',{batchId:receipt.batchId},'manual','wrong')).toThrow();
    const undo = {botId:bot,clientId:'undo',batchId:receipt.batchId};
    expect((await f.request('jobs/restore',undo)).status).toBe(200);
    expect(app.jobs.openFor(bot)[0]).toMatchObject({id:target.id,version:2,canArchive:true});
    expect(tasksOf(app,target.id)).toHaveLength(1);
    expect(app.jobs.archive.sweep()).toBe(0);
    const again = app.jobs.archive.change(bot,'archive',{targets:[{...target,version:2}]},'manual','again');
    expect(app.jobs.archive.change(bot,'restore',undo,'manual','old-undo').skipped).toHaveLength(1);
    lane.scripts.push(say('完成'));
    app.jobs.input(target.id,'继续','from-report','direct');
    expect(app.jobs.archive.change(bot,'restore',{batchId:again.batchId},'manual','late').skipped).toHaveLength(1);
    expect(app.jobs.archive.get(target.id).archivedAt).toBeNull();
    expect(() => app.jobs.input(target.id,'再试一次','stale','direct',undefined,false,{taskId:target.taskId,version:3})).toThrow('已变化');
    await wait(() => reportMessages(app,target.id).length === 2 && idle(app), () => app);
  }, 60_000);

  it('lets the owner chat archive and undo by receipt but rejects a worker and cross-bot targets', async () => {
    const f = await fixture(), { app, bot, model } = f;
    await model.lane('整理资料', tool('report', {action:'job.report',state:'blocked',summary:'等待补充'}), say('等待'));
    const item = app.jobs.start({botId:bot,title:'整理资料',prompt:'整理资料',sourceKey:'archive-agent'});
    await wait(() => reportMessages(app,item.jobId).length === 1 && idle(app), () => app);
    const targets = [{id:item.jobId,taskId:item.taskId,version:0}];
    const archive = {action:'job.archive',targets};
    const other = app.store.createBot('其他助手');
    expect(() => app.jobs.archive.change(other,'archive',archive,'manual','other')).toThrow('无权');
    await model.lane('后台调用', tool('denied',archive),say('结束'));
    const worker = app.jobs.start({botId:bot,title:'后台调用',prompt:'后台调用',sourceKey:'archive-worker'});
    await wait(() => task(app,worker.taskId).ended_at != null && idle(app), () => app);
    expect(app.jobs.archive.get(item.jobId).archivedAt).toBeNull();
    model.main.scripts.push(tool('list',{action:'job.list'}),tool('archive',archive),say('已归档'));
    const owner = app.agents.send(bot,'把整理资料归档','archive-owner');
    await wait(() => task(app,owner.taskId!).ended_at != null && idle(app), () => app);
    const archived = app.jobs.archive.get(item.jobId);
    expect(archived).toMatchObject({archiveSource:'agent',canRestore:true});
    expect(app.store.get("SELECT message_id FROM job_archive_batches WHERE id=?", archived.archiveBatchId)?.message_id).toBe(owner.messageId);
    model.main.scripts.push(tool('restore',{action:'job.restore',batchId:archived.archiveBatchId}),say('已撤销'));
    const restore = app.agents.send(bot,'撤销刚才的归档','restore-owner');
    await wait(() => task(app,restore.taskId!).ended_at != null && idle(app), () => app);
    expect(app.jobs.archive.get(item.jobId)).toMatchObject({archivedAt:null,stage:'blocked',version:2});
    expect(tasksOf(app,item.jobId)).toHaveLength(1);
  }, 60_000);

  it('migrates a database from before background jobs without changing existing rows', async () => {
    const f = await fixture(), { bot, model } = f;
    let app = f.app;
    model.main.scripts.push(say('迁移前的回答'));
    const owner = app.agents.send(bot, '迁移前的消息', 'before-migration').taskId;
    await wait(() => task(app, owner).status === 'succeeded' && idle(app), () => app);
    const item = app.todos.save({ id: 'todo-before', version: 0, title: '迁移前待办', description: '', owner: bot, date: '', priority: '普通', steps: [] });
    // Rewind the database to migration 42.
    const oldTrigger = /CREATE TRIGGER todo_task_ended[\s\S]*?END;/.exec(todoSchema)![0];
    app.store.db.exec(`DROP TABLE job_archive_batches; DROP TABLE job_archive_state; DROP INDEX job_latest_round;
      DROP TABLE device_resource_leases; DROP TABLE job_tool_receipts; DROP TABLE agent_job_reports; DROP TABLE agent_jobs; DROP TRIGGER todo_task_ended;
      CREATE TABLE agent_task_links_old (task_id TEXT PRIMARY KEY, bot_id TEXT NOT NULL REFERENCES agent_inboxes(bot_id), origin TEXT NOT NULL CHECK(origin IN ('owner','routine')), source_key TEXT NOT NULL UNIQUE, FOREIGN KEY(task_id,bot_id) REFERENCES tasks(id,bot_id)) STRICT;
      INSERT INTO agent_task_links_old SELECT * FROM agent_task_links; DROP TABLE agent_task_links; ALTER TABLE agent_task_links_old RENAME TO agent_task_links;
      ${oldTrigger} DELETE FROM schema_migrations WHERE version IN (43,107,135);`);
    const links = app.store.all('SELECT * FROM agent_task_links ORDER BY task_id'), todos = app.store.all('SELECT * FROM todos ORDER BY id');
    expect(String(app.store.get("SELECT sql FROM sqlite_master WHERE name='agent_task_links'")?.sql)).not.toContain("'job'");
    app = await f.restart();
    expect(app.store.all('SELECT * FROM agent_task_links ORDER BY task_id')).toEqual(links);
    expect(app.store.all('SELECT * FROM todos ORDER BY id')).toEqual(todos);
    expect(String(app.store.get("SELECT sql FROM sqlite_master WHERE name='agent_task_links'")?.sql)).toContain("'job'");
    expect(app.store.get('SELECT version FROM schema_migrations WHERE version=43')).toBeDefined();
    expect(app.store.all('PRAGMA foreign_key_check')).toEqual([]);
    expect(app.todos.get(item.id).status).toBe('todo');
    expect(app.agents.messages(bot).map(message => message.content)).toEqual(['迁移前的消息', '迁移前的回答']);
  }, 60_000);
});

/** A paired device whose local grant offers computer use, without a live connection (calls past the lease fail offline). */
function computerDevice(app: App, name: string) {
  const device = app.gateway.pair(name).deviceId;
  app.store.run("INSERT INTO device_local_grants(device_id,local_grant_id,workspace_id,owner_user_id,policy_version,scope_json,status,reported_at) VALUES(?,'shared',?,?,1,?,'active',?)", device, app.store.workspace, app.store.owner, JSON.stringify({ root: 'shared', info: true, read: true, exec: true, computer: true, identity: { supported: ['device.computer'] } }), Date.now());
  return device;
}
const firstInput = (app: App, taskId: string) => JSON.parse(String(app.store.get('SELECT content_json FROM conversation_inputs WHERE task_id=? ORDER BY input_seq LIMIT 1', taskId)!.content_json)).text as string;

describe('Background jobs: review fixes', () => {
  it('wakes waiters one after another, even when a woken job never takes the resource, and never on a claimed wait', async () => {
    const f = await fixture(), { app, bot, model } = f;
    const device = computerDevice(app, '合成电脑'), key = `resource:${device}:screen`;
    const holderLane = await model.lane('占用屏幕', { kind: 'hang' });
    const holder = app.jobs.start({ botId: bot, title: '占用屏幕', prompt: '一直操作屏幕', sourceKey: 'holder' });
    await wait(() => holderLane.requests.length === 1, () => app);
    app.store.run('INSERT INTO device_resource_leases(device_id,resource,task_id,acquired_at) VALUES(?,?,?,?)', device, 'screen', holder.taskId, Date.now());
    const click = (id: string) => tool(id, { action: 'device.computer', deviceId: device, operation: 'click', parameters: { x: 1, y: 1 } });
    const blocked = (id: string) => tool(id, { action: 'job.report', state: 'blocked', summary: '屏幕被占用', detail: '调用 device.computer 失败：屏幕正被其他任务占用', waitingFor: key });
    // The earliest job claims to wait without a conflict of its own: it is never woken for the resource.
    await model.lane('声称等待', blocked('claim-block'), say('等待'));
    const claimed = app.jobs.start({ botId: bot, title: '声称等待', prompt: '直接回报受阻', sourceKey: 'claimed' });
    await wait(() => view(app, claimed.jobId).stage === 'blocked', () => app);
    await model.lane('等屏幕甲', click('a-click'), blocked('a-block'), say('等待'), say('甲已不再需要屏幕'));
    const a = app.jobs.start({ botId: bot, title: '等屏幕甲', prompt: '操作屏幕甲', sourceKey: 'waiter-a' });
    await wait(() => view(app, a.jobId).stage === 'blocked', () => app);
    await model.lane('等屏幕乙', click('b-click'), blocked('b-block'), say('等待'), say('乙继续完成'));
    const b = app.jobs.start({ botId: bot, title: '等屏幕乙', prompt: '操作屏幕乙', sourceKey: 'waiter-b' });
    await wait(() => view(app, b.jobId).stage === 'blocked', () => app);
    expect(JSON.parse(String(app.store.get("SELECT result_json FROM tool_calls WHERE provider_tool_call_id='b-click'")!.result_json))).toMatchObject({ waitingFor: key, error: '屏幕正被「占用屏幕」使用' });
    app.jobs.stop(holder.jobId);
    // 甲 is woken first and ends without taking the screen; that alone wakes 乙.
    await wait(() => tasksOf(app, b.jobId).length === 2 && tasksOf(app, b.jobId)[1].ended_at !== null, () => app);
    expect(tasksOf(app, a.jobId)).toHaveLength(2);
    expect(firstInput(app, String(tasksOf(app, a.jobId)[1].id))).toBe('屏幕已空闲，可以继续。');
    expect(firstInput(app, String(tasksOf(app, b.jobId)[1].id))).toBe('屏幕已空闲，可以继续。');
    expect(Number(tasksOf(app, a.jobId)[1].ended_at)).toBeLessThanOrEqual(Number(tasksOf(app, b.jobId)[1].created_at));
    expect(tasksOf(app, claimed.jobId)).toHaveLength(1);
    expect(view(app, b.jobId).stage).toBe('done');
  }, 60_000);

  it('lets others take the screen from a holder waiting for approval or paused, but not from one that needs reconciliation', async () => {
    const f = await fixture(), { app, bot } = f;
    app.runtime.authorizeTask = async () => false;
    const a = app.jobs.start({ botId: bot, title: '持有者', prompt: '持有屏幕', sourceKey: 'stall-a' });
    const b = app.jobs.start({ botId: bot, title: '后来者', prompt: '也要屏幕', sourceKey: 'stall-b' });
    const one = app.gateway.pair('合成设备').deviceId;
    let n = 0;
    const call = (taskId: string) => app.gateway.execute({ id: `stall-${n++}`, task_id: taskId, target_id: one, tool_name: 'device.computer', authorization_snapshot_json: '{}' }, { operation: 'click' });
    const holder = () => app.store.get('SELECT task_id FROM device_resource_leases WHERE device_id=?', one)?.task_id;
    await expect(call(a.taskId)).rejects.toThrow('设备离线');
    expect(holder()).toBe(a.taskId);
    expect(await call(b.taskId)).toMatchObject({ error: '屏幕正被「持有者」使用' });
    for (const status of ['awaiting_approval', 'paused']) {
      app.store.run('UPDATE device_resource_leases SET task_id=? WHERE device_id=?', a.taskId, one);
      app.store.run('UPDATE tasks SET status=? WHERE id=?', status, a.taskId);
      await expect(call(b.taskId)).rejects.toThrow('设备离线');
      expect(holder()).toBe(b.taskId);
    }
    app.store.run('UPDATE device_resource_leases SET task_id=? WHERE device_id=?', a.taskId, one);
    app.store.run("UPDATE tasks SET status='needs_reconciliation' WHERE id=?", a.taskId);
    expect(await call(b.taskId)).toMatchObject({ error: '屏幕正被「持有者」使用，需先核对它的执行结果' });
    expect(holder()).toBe(a.taskId);
  }, 60_000);

  it('keeps a stopped round\'s lease until the device reports its in-flight call', async () => {
    const f = await fixture({ hostDevice: true }), { app, bot, model } = f;
    await wait(() => app.node.status === '已连接', () => app);
    let started = false;
    const done = f.gate();
    app.node.computer.available = () => true;
    app.node.computer.execute = async () => { started = true; await done; return { text: '合成点击完成', images: [], isError: false, errorCode: undefined, structured: undefined }; };
    app.node.configure({ ...app.node.config!, computer: true });
    await wait(() => app.node.status === '已连接' && app.gateway.inventory()[0]?.granted.computer === true, () => app);
    const device = app.gateway.hostDeviceId!;
    await model.lane('慢点击', tool('slow-click', { action: 'device.computer', deviceId: device, operation: 'click', parameters: { pid: 1, window_id: 2 } }), say('点击完成'));
    const job = app.jobs.start({ botId: bot, title: '慢点击', prompt: '点一下', sourceKey: 'slow-click' });
    await wait(() => started, () => app);
    const leases = () => app.store.all('SELECT * FROM device_resource_leases WHERE task_id=?', job.taskId);
    expect(leases()).toHaveLength(1);
    app.jobs.stop(job.jobId);
    await wait(() => task(app, job.taskId).status === 'cancelled', () => app);
    // The device has not confirmed the click yet: the screen stays with the stopped round.
    expect(leases()).toHaveLength(1);
    expect(app.jobs.leases.free(device, 'screen')).toBe(false);
    f.owned.release[0]();
    await wait(() => leases().length === 0, () => app);
    expect(app.store.get("SELECT d.status FROM device_calls d JOIN tool_calls c ON c.id=d.id WHERE c.task_id=?", job.taskId)?.status).not.toBe('delivered');
  }, 60_000);

  it('never reopens a todo the user accepted, and resumes one that went back to 未开始 with an event', async () => {
    const f = await fixture(), { app, bot, model } = f;
    const lane = await model.lane('写周报', tool('ready', { action: 'job.report', state: 'ready', summary: '周报已写好' }), say('完成'));
    const item = app.todos.save({ id: 'todo-accepted', version: 0, title: '写周报', description: '', owner: bot, date: '', priority: '普通', steps: [] });
    app.todos.action({ id: item.id, version: item.version, action: 'start', clientId: 'accepted-start' }, app.store.session);
    await wait(() => app.todos.get(item.id).status === 'review' && idle(app), () => app);
    const accepted = app.todos.action({ ...app.todos.get(item.id), action: 'complete' }, app.store.session) as TodoItem;
    const job = app.store.get('SELECT * FROM agent_jobs WHERE todo_id=?', item.id)!;
    lane.scripts.push(say('补充完成'));
    app.jobs.input(String(job.id), '再补一句结尾', 'after-accept', 'direct');
    await wait(() => tasksOf(app, String(job.id)).length === 2 && tasksOf(app, String(job.id))[1].ended_at !== null && idle(app), () => app);
    expect(app.todos.get(item.id)).toMatchObject({ status: 'done', version: accepted.version, log: accepted.log });
    // A todo the job could not finish goes back to 未开始; a reply to the job resumes it.
    const retry = await model.lane('整理发票', tool('blocked', { action: 'job.report', state: 'blocked', summary: '设备离线' }), say('受阻'));
    const other = app.todos.save({ id: 'todo-blocked', version: 0, title: '整理发票', description: '', owner: bot, date: '', priority: '普通', steps: [] });
    app.todos.action({ id: other.id, version: other.version, action: 'start', clientId: 'blocked-start' }, app.store.session);
    await wait(() => app.todos.get(other.id).status === 'todo' && idle(app), () => app);
    retry.scripts.push(tool('ready-2', { action: 'job.report', state: 'ready', summary: '发票已整理' }), say('完成'));
    const otherJob = app.store.get('SELECT * FROM agent_jobs WHERE todo_id=?', other.id)!;
    app.jobs.input(String(otherJob.id), '设备已在线', 'blocked-reply', 'direct');
    expect(app.todos.get(other.id).status).toBe('running');
    await wait(() => app.todos.get(other.id).status === 'review' && idle(app), () => app);
    expect(app.todos.get(other.id).log).toContain('继续执行');
  }, 60_000);

  it('allows any delegation directly in the main chat', async () => {
    expect(ownerMayCall('agent.delegate', { botId: 'b', message: '那个项目怎么部署？', topic: 'memory:x' })).toBe(true);
    expect(ownerMayCall('agent.delegate', { botId: 'b', message: '整'.repeat(301), topic: 'memory:x' })).toBe(true);
    expect(ownerMayCall('agent.delegate', { botId: 'b', message: '帮我查资料' })).toBe(true);
    expect(ownerMayCall('memory.search', { query: 'x' })).toBe(true);
  }, 60_000);

  it('lists jobs and builds the main chat\'s job context with a fixed number of queries', async () => {
    const f = await fixture(), { app, bot } = f, other = app.store.createBot('另一位助手');
    app.runtime.authorizeTask = async () => false;
    for (let i = 0; i < 20; i++) app.jobs.start({ botId: bot, title: '批量' + i, prompt: '第 ' + i + ' 项', sourceKey: 'batch-' + i });
    for (let i = 0; i < 5; i++) app.jobs.start({ botId: other, title: '他人' + i, prompt: '他人 ' + i, sourceKey: 'other-' + i });
    await new Promise(resolve => setTimeout(resolve, 0));
    const get = vi.spyOn(app.store, 'get'), all = vi.spyOn(app.store, 'all');
    const queries = () => get.mock.calls.length + all.mock.calls.length;
    expect(app.jobs.list()).toHaveLength(25);
    expect(queries()).toBeLessThanOrEqual(6);
    get.mockClear(); all.mockClear();
    const context = app.jobs.context(bot);
    expect(queries()).toBeLessThanOrEqual(7);
    expect(context.jobs).toHaveLength(20);
    expect(context.jobs.every(job => job.title.startsWith('批量'))).toBe(true);
    get.mockRestore(); all.mockRestore();
  }, 60_000);

  it('never rolls back a task\'s end when settling its job fails, and recovery publishes the report once', async () => {
    const f = await fixture(), { app, bot, model } = f;
    const settle = vi.spyOn(app.jobs, 'settle').mockImplementation(() => { throw new Error('synthetic settlement failure'); });
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    await model.lane('结算失败', say('已经完成'));
    const job = app.jobs.start({ botId: bot, title: '结算失败', prompt: '完成即可', sourceKey: 'settle-failure' });
    model.main.scripts.push(say('主对话回答'));
    const owner = app.agents.send(bot, '主对话也结束', 'settle-owner').taskId;
    await wait(() => task(app, job.taskId).status === 'succeeded' && task(app, owner).status === 'succeeded' && idle(app), () => app);
    await new Promise(resolve => setTimeout(resolve, 20));
    expect(settle).toHaveBeenCalled();
    expect(task(app, job.taskId).ended_at).not.toBeNull();
    expect(reportMessages(app, job.jobId)).toHaveLength(0);
    settle.mockRestore(); warn.mockRestore();
    app.jobs.recover(); app.jobs.recover();
    expect(reportMessages(app, job.jobId)).toHaveLength(1);
    expect(reportMessages(app, job.jobId)[0].content).toBe('后台任务「结算失败」\n已经完成');
  }, 60_000);

  it('stops the job when its round is cancelled from outside the job controls (an old client\'s stop key)', async () => {
    const f = await fixture(), { app, bot, model } = f;
    const lane = await model.lane('旧客户端停止', { kind: 'hang' });
    const job = app.jobs.start({ botId: bot, title: '旧客户端停止', prompt: '一直运行', sourceKey: 'old-client-stop' });
    await wait(() => lane.requests.length === 1, () => app);
    expect((await f.request('cancel', { taskId: job.taskId })).status).toBe(200);
    await wait(() => jobRow(app, job.jobId).stopped_at !== null, () => app);
    expect(view(app, job.jobId)).toMatchObject({ stage: 'stopped', endedAt: expect.any(Number) });
    expect(() => app.jobs.input(job.jobId, '继续', 'after-cancel', 'direct')).toThrow('已停止');
  }, 60_000);

  it('treats a failed job as open: it stays in the main chat\'s context and stop-all ends it', async () => {
    const f = await fixture(), { app, bot, model } = f;
    await model.lane('会失败', { kind: 'openai-error', status: 400, message: '合成模型错误' });
    const job = app.jobs.start({ botId: bot, title: '会失败', prompt: '会失败的工作', sourceKey: 'failing' });
    await wait(() => reportMessages(app, job.jobId).length === 1 && idle(app), () => app);
    expect(view(app, job.jobId)).toMatchObject({ stage: 'failed', endedAt: null });
    expect(app.jobs.context(bot).jobs.map(item => item.id)).toEqual([job.jobId]);
    app.agents.stopAll(bot);
    expect(view(app, job.jobId).stage).toBe('stopped');
  }, 60_000);

  it('shows a business error for upstream 500s in new and saved job rounds', async () => {
    const f = await fixture({ provider: 'anthropic' }), { app, bot, model } = f;
    const upstreamDetail = 'write tcp 192.0.2.10:1234: use of closed network connection';
    await model.lane('连接异常验证', { kind: 'anthropic-error', status: 500, message: upstreamDetail });
    const job = app.jobs.start({ botId: bot, title: '连接异常验证', prompt: '执行任务', sourceKey: 'provider-500' });
    await wait(() => reportMessages(app, job.jobId).length === 1 && idle(app), () => app);

    const businessError = '模型连接异常';
    expect(task(app, job.taskId).result_summary).toBe(businessError);
    expect(reportMessages(app, job.jobId)[0].content).toBe(`后台任务「连接异常验证」\n${businessError}`);
    expect(app.store.get('SELECT status FROM model_invocations')?.status).toBe('failed');

    const oldDetail = '500 ' + JSON.stringify({ type: 'error', error: { type: 'api_error', message: upstreamDetail } });
    app.store.run('UPDATE tasks SET result_summary=? WHERE id=?', oldDetail, job.taskId);
    app.store.run('UPDATE agent_job_reports SET summary=? WHERE task_id=?', oldDetail, job.taskId);
    app.store.run("UPDATE transcript SET content=? WHERE task_id=? AND role='system'", oldDetail, job.taskId);
    app.store.message(String(task(app, job.taskId).conversation_id), job.taskId, 'assistant', oldDetail, 'answer:synthetic-quoted-error');

    const response = await f.request(`jobs/detail?id=${job.jobId}`);
    expect(response.status).toBe(200);
    const detail = await response.json();
    expect(detail).toMatchObject({
      job: { stage: 'failed', latestReport: { summary: businessError } },
      task: { status: 'failed', result_summary: businessError },
      reports: [{ summary: businessError }],
      messages: expect.arrayContaining([
        expect.objectContaining({ role: 'system', content: businessError }),
        expect.objectContaining({ role: 'assistant', content: oldDetail }),
      ]),
    });
  }, 60_000);

  it('publishes a job round\'s generated image with its report and binds the attachment to it', async () => {
    const f = await fixture(), { app, bot } = f;
    app.runtime.authorizeTask = async () => false;
    const job = app.jobs.start({ botId: bot, title: '画图', prompt: '画一张图', sourceKey: 'job-media' });
    const files = new ChatFiles(app.store);
    const png = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aEtcAAAAASUVORK5CYII=';
    const file = files.upload({ botId: bot, name: '合成图片.png', data: png }, app.store.session);
    const content = `![生成图片](/api/attachments/${file.id})`;
    app.store.message(String(task(app, job.taskId).conversation_id), job.taskId, 'assistant', content, 'image:synthetic-job-image');
    app.runtime.onResult?.(task(app, job.taskId), 'assistant', content, 'image:synthetic-job-image');
    expect(app.store.all("SELECT * FROM agent_messages WHERE source_key='image:synthetic-job-image'")).toHaveLength(0);
    app.runtime.finishTask(job.taskId, 'succeeded', '图片已画好');
    await wait(() => reportMessages(app, job.jobId).length === 1, () => app);
    const report = reportMessages(app, job.jobId)[0];
    expect(report.content).toBe(`后台任务「画图」\n图片已画好\n\n${content}`);
    expect(files.authorize(file.id, bot).message_id).toBe(report.id);
  }, 60_000);
});
