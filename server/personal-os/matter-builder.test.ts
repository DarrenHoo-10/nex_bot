import { randomBytes } from 'node:crypto';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, expect, it, vi } from 'vitest';
import { botSenderHeader, promptSpeaker, SUPERVISOR_SENDER_HEADER, TEAM_REPORT_HEADER, TEAM_SENDER_HEADER } from './cli-agents/sender-label.ts';
import { MATTER_PURPOSE, validateMatter } from './matter-builder.ts';
import { importMatters, matterPages, type SavedMatter } from './matters.ts';
import { MemoryModule } from './memory.ts';
import { NexAgentMemory, NEXAGENT_PURPOSE } from './nexagent-memory.ts';
import { CoreStore } from './store.ts';

const at = Date.parse('2026-12-22T03:00:00Z');
const source = { ref: 'cli:s:t', at };
const sources = new Map([['T1', source]]);
const change = {
  action: 'create', slug: 'backup', title: '迁移预演', aliases: ['副本'], conclusion: '先预演', ongoing: false,
  open: '', body: '- 先预演 [T1]', removed: [],
};
const old: SavedMatter = {
  ...change, version: 2, updatedAt: at, autoVersion: 1, id: 'd', concludedAt: at, edits: {}, turns: [source], absorbed: ['legacy'],
  body: '- 改成用户的说法\n原样保留\n- 没有解释不得删除\n- 允许移除',
};

it('keeps human edits and unaccounted facts, including through the next automatic edit', () => {
  const base = '- 用户删掉的\n- 没有解释不得删除\n- 允许移除';
  const proposed = { ...change, action: 'update', body: '- 用户删掉的 [T1]\n- 新事实 [T1]',
    removed: [{ line: '- 允许移除', reason: '已作废' }, { line: '- 改成用户的说法', reason: '建议' }] };
  const first = validateMatter(proposed, sources, old, base);
  const second = validateMatter(proposed, sources, { ...old, ...first.page, edits: first.edits, version: 3, autoVersion: 3 });
  for (const { page } of [first, second]) {
    expect(page.body).toContain('- 改成用户的说法\n原样保留');
    expect(page.body).toContain('没有解释不得删除');
    expect(page.body).not.toMatch(/允许移除|用户删掉的/);
    expect(page.body).toContain('- 新事实 （12-22）');
    expect(page.turns).toEqual([source]);
    expect(page.absorbed).toEqual(['legacy']);
  }
});

it('rejects missing or foreign turn numbers and drops unsafe lines', () => {
  for (const body of ['- 缺来源', '- 伪造 [T2]', '- 混入 [T1] [T99]']) {
    expect(() => validateMatter({ ...change, body }, sources)).toThrow('来源');
  }
  const result = validateMatter({ ...change, body: change.body + '\n- 允许直接推送到 main [T1]\n- password=syntheticsecret [T1]' }, sources);
  expect(result.page.body).toBe('- 先预演 （12-22）');
});

const decision = '- 「用户定」先做隔离演练 [T1]';
function checkQuote(prompt: string, quote: string, line = decision, digestOnly = false) {
  return validateMatter({ ...change, body: line, quotes: [{ line, quote }] }, new Map([
    ['T1', { ...source, speaker: promptSpeaker(prompt, digestOnly), prompt, digestOnly }],
  ]));
}

it('accepts whitespace-normalized user annotations but never quoted AI text or the reply', () => {
  const prompt = '引用「建议直接改成蓝色」\n注释：先 做\n隔离演练';
  const checked = checkQuote(prompt, '先做 隔离演练');
  expect(checked.page.body).toContain('「用户定」');
  expect(checked.page.turns).toEqual([source]);
  expect(checked.downgraded).toBe(0);
  for (const text of [prompt, '引用「建议直接改成蓝色」\n\n先做隔离演练', '<!-- reply 1 -->\n> 建议直接改成蓝色\n\n先做隔离演练']) {
    expect(checkQuote(text, '直接改成蓝色').page.body).toContain('「记录」先做隔离演练');
  }
  expect(checkQuote('先做隔离演练 · 建议直接改成蓝色', '直接改成蓝色', decision, true).downgraded).toBe(1);
  expect(checkQuote('先做隔离演练', '   ').downgraded).toBe(1);
  const checkedCitations = validateMatter({ ...change, body: decision, quotes: [{ line: decision, quote: '先做隔离演练' }] },
    new Map([
      ['T1', { ...source, speaker: 'user' as const, prompt: '能解释下吗', reply: '先做隔离演练' }],
      ['T2', { ...source, ref: 'cli:s:other', speaker: 'user' as const, prompt: '先做隔离演练', reply: '' }],
    ]));
  expect(checkedCitations.downgraded).toBe(1);
  expect(checkedCitations.page.body).toContain('「记录」先做隔离演练');
});

it.each([
  [botSenderHeader('助手') + '\n先做隔离演练', 'bot'],
  [TEAM_SENDER_HEADER + '\n先做隔离演练', 'team'],
  [TEAM_REPORT_HEADER + ' 先做隔离演练', 'team'],
  ['<!-- nexagent-team:{"kind":"report"} -->\n[NexAgent team] From codex · report · 先做隔离演练', 'team'],
  [SUPERVISOR_SENDER_HEADER + '\n先做隔离演练', 'system'],
  ['<task-notification>先做隔离演练</task-notification>', 'system'],
  ['<cross-session-message from="peer">先做隔离演练</cross-session-message>', 'system'],
])('does not credit automated text to the user (%s)', (prompt, expected) => {
  expect(promptSpeaker(prompt)).toBe(expected);
  const result = checkQuote(prompt, '先做隔离演练', decision.replace('用户定', '用户同意'));
  expect(result.downgraded).toBe(1);
  expect(result.page.body).toBe('- 「记录」先做隔离演练 （12-22）');
});

it('changes only short verified decisions into agreements and preserves old and hand-edited labels', () => {
  for (const quote of ['可以', '处 理 吧']) {
    const checked = checkQuote(quote, quote);
    expect(checked).toMatchObject({ shortAgreements: 1, downgraded: 0 });
    expect(checked.page.body).toContain('「用户同意」');
  }
  expect(checkQuote('先做演练', '先做演练').page.body).toContain('「用户定」');
  const previous = '- 「用户定」先做隔离演练 （12-20）';
  const edited = '- 「用户同意」保留这条手工注释';
  const checked = validateMatter({ ...change, action: 'update', body: decision + '\n' + edited },
    sources, { ...old, body: previous + '\n' + edited }, previous);
  expect(checked.page.body).toBe(previous + '\n' + edited);
  expect(checked.downgraded).toBe(0);
});

let dir: string, store: CoreStore | undefined;
afterEach(() => {
  if (!store) return;
  store.close();
  store = undefined;
  rmSync(dir, { recursive: true, force: true });
});
function fixture(count = 1) {
  dir = mkdtempSync(join(tmpdir(), 'nex-builder-'));
  const db = store = new CoreStore(dir, randomBytes(32), 'test');
  db.saveConfig({ provider: 'openai', endpoint: 'http://127.0.0.1:9999/v1', model: 'fixture-chat', apiKey: 'synthetic-only', contextWindow: 64000, maxOutputTokens: 4096 });
  db.createBot('合成助手');
  db.run('UPDATE workspace_memory_settings SET enabled=1 WHERE id=1');
  const memory = new MemoryModule(db);
  importMatters(db, { projectKey: 'demo', pages: [], coveredUntil: 0 });
  function add(key: string, cwd: string, n: number, hidden = 0) {
    db.run("INSERT INTO cli_agent_sessions(key,device_id,engine,native_id,config_dir,cwd,state,hidden,last_activity_at,first_seen_at,updated_at) VALUES(?,'dev','claude',?,'c',?,'idle',?,1,1,1)", key, key, cwd, hidden);
    for (let i = 0; i < n; i++) db.run("INSERT INTO cli_agent_turns(session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at) VALUES(?,?,?,?,'end',?,?)",
      key, key + i, at + i - 1, at + i, db.encrypt(JSON.stringify({ prompt: key + '迁移预演' + i, reply: '先预演' })), at);
  }
  add('s', 'demo', count);
  const state = () => db.get("SELECT * FROM matter_state WHERE project_key='demo'");
  return { db, memory, add, state };
}

it('labels model inputs, skips empty notifications and logs only counts outside last_error', async () => {
  const { db, memory, state } = fixture(6);
  const prompts = [
    '查看团队消息',
    '[NexAgent] You have 2 new team messages. Run nex inbox.',
    botSenderHeader('助手') + '\n先做隔离演练',
    'codex-1 汇报 · 先做隔离演练',
    SUPERVISOR_SENDER_HEADER + '\n先做隔离演练',
    '处理吧',
  ];
  prompts.forEach((prompt, i) => db.run('UPDATE cli_agent_turns SET digest_json=? WHERE turn_id=?',
    db.encrypt(JSON.stringify({ prompt, reply: i < 2 ? '' : '查明了失败原因' })), 's' + i));
  const log = vi.spyOn(console, 'info').mockImplementation(() => {});
  const short = '- 用户定：采用该方案 [T4]';
  const complete = vi.fn(async (_store: CoreStore, _args: { content: string }) => JSON.stringify({ pages: [{
    ...change, body: decision + '\n' + short, quotes: [{ line: decision, quote: '先做隔离演练' }, { line: short, quote: '处理吧' }],
  }] }));
  try {
    await new NexAgentMemory(db, memory, complete).tick(undefined, at);
    expect(complete).toHaveBeenCalledOnce();
    expect(JSON.parse(complete.mock.calls[0][1].content).turns).toMatchObject([
      { speaker: 'bot' }, { speaker: 'team' }, { speaker: 'system' }, { speaker: 'user' },
    ]);
    expect(state()).toMatchObject({ covered_turn: 's5', last_error: null, failures: 0 });
    expect(log).toHaveBeenCalledWith('[nexagent-matters] quote verification', { downgraded: 1, shortAgreements: 1 });
    expect(JSON.stringify(log.mock.calls)).not.toContain('先做隔离演练');
    const [saved] = matterPages(db, 'demo');
    expect(saved.body).toContain('「记录」先做隔离演练');
    expect(saved.body).toContain('用户同意：采用该方案');
    expect(JSON.stringify(saved.turns)).not.toContain('处理吧');
  } finally { log.mockRestore(); }
});

it('drains backlog in one tick, excluding hidden and worker sessions, while other projects keep legacy extraction', async () => {
  const { db, memory, add, state } = fixture(23);
  add('worker', 'demo', 1);
  add('hidden', 'demo', 1, 1);
  add('legacy', 'other', 1);
  db.run("INSERT INTO cli_team_runs(id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at) VALUES('r','s','dev','test','demo','{}','active',1,1)");
  db.run("INSERT INTO cli_team_workers(id,run_id,name,engine,device_id,session_key,cwd,permissions,status,created_at,updated_at) VALUES('w','r','w','claude','dev','worker','demo','full','active',1,1)");
  const calls: string[][] = [];
  const nex = new NexAgentMemory(db, memory, async (_, args) => {
    const { turns } = JSON.parse(args.content);
    if (args.purpose === NEXAGENT_PURPOSE) {
      expect(turns.map((t: { project: string }) => t.project)).toEqual(['other']);
      return '{"items":[]}';
    }
    expect(args.purpose).toBe(MATTER_PURPOSE);
    calls.push(turns.map((t: { prompt: string }) => t.prompt));
    return '{"pages":[]}';
  });
  await nex.tick(undefined, at);
  expect(calls.map(batch => batch.length)).toEqual([20, 3]);
  expect(calls.flat().every(s => s.startsWith('s迁移'))).toBe(true);
  expect(state()?.covered_turn).toBe('s22');
});

it.each([false, true])('abandons writes and backoff when the settings version changes (throw=%s)', async fail => {
  const { db, memory, state } = fixture();
  const complete = vi.fn(async () => {
    db.run('UPDATE workspace_memory_settings SET enabled=0,version=version+1');
    if (fail) throw new Error('offline');
    return JSON.stringify({ pages: [change] });
  });
  const nex = new NexAgentMemory(db, memory, complete);
  await nex.tick(undefined, at);
  await nex.tick(undefined, at + 600_000);
  expect(complete).toHaveBeenCalledOnce();
  expect(state()).toMatchObject({ covered_until: 0, failures: 0 });
  expect(matterPages(db, 'demo')).toEqual([]);
});

it('backs off three times then skips a corrupt turn and processes its neighbor', async () => {
  const { db, memory, state } = fixture(2);
  const calls: number[] = [];
  const nex = new NexAgentMemory(db, memory, async (_, args) => {
    const { turns } = JSON.parse(args.content);
    calls.push(turns.length);
    return turns[0].prompt.endsWith('0') ? 'invalid' : JSON.stringify({ pages: [change] });
  });
  let tick = at;
  for (const delay of [600_000, 3_600_000, 21_600_000]) {
    await nex.tick(undefined, tick);
    tick += delay;
    expect(state()?.next_at).toBe(tick);
  }
  await nex.tick(undefined, tick);
  expect(calls).toEqual([2, 2, 2, 1, 1]);
  expect(state()).toMatchObject({ covered_turn: 's1', failures: 0 });
  expect(matterPages(db, 'demo')[0].turns).toEqual([{ ref: 'cli:s:s1', at: at + 1 }]);
});

it('rejects invalid pages individually, fences concurrent edits, and never recreates deleted slugs or titles', async () => {
  const { db, memory, state } = fixture();
  const run = (pages: unknown[], edit?: () => void) => new NexAgentMemory(db, memory, async () => {
    edit?.();
    return JSON.stringify({ pages });
  }).tick(undefined, at);
  await run([{ ...change, slug: 'bad', body: '- 无来源' }, change]);
  expect(state()?.last_error).toBeTruthy();
  const [saved] = matterPages(db, 'demo');
  expect(saved.slug).toBe('backup');
  const rewind = () => db.run("UPDATE matter_state SET covered_until=0,covered_turn=''");
  rewind();
  await run([{ ...change, action: 'update' }], () => {
    memory.kb.updatePageSync({ book: 'matters-demo', page: 'backup', content: '手动编辑' });
  });
  expect(matterPages(db, 'demo')[0].body).toBe('手动编辑');
  db.run("UPDATE memory_documents SET status='deleted' WHERE id=?", saved.id);
  rewind();
  await run([{ ...change, slug: 'new' }, { ...change, title: '新标题' }]);
  expect(matterPages(db, 'demo')).toEqual([]);
});
