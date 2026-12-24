import { randomBytes } from 'node:crypto';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, expect, it, vi } from 'vitest';
import { botSenderHeader, promptSpeaker, SUPERVISOR_SENDER_HEADER, TEAM_REPORT_HEADER, TEAM_SENDER_HEADER } from './cli-agents/sender-label.ts';
import { identity, MATTER_PURPOSE, validateMatter } from './matter-builder.ts';
import { matterBook } from './matter-projects.ts';
import { embedMatterPages, importMatters, matterPages, type SavedMatter } from './matters.ts';
import { MemoryModule } from './memory.ts';
import { NexAgentMemory } from './nexagent-memory.ts';
import { CoreStore } from './store.ts';

const at = Date.parse('2026-12-22T03:00:00Z');
const source = { ref: 'cli:s:t', at };
const sources = new Map([['T1', source]]);
const fact = { section: '已定的', text: '先预演', label: '记录', turns: ['T1'], quote: '' };
const change = {
  action: 'create', slug: 'backup', title: '迁移预演', aliases: ['副本'], conclusion: '先预演', ongoing: false,
  open: '', facts: [fact],
};
const old: SavedMatter = {
  ...change, projectKey: 'demo', bookId: 'b', bookSlug: 'matters-demo', version: 2, updatedAt: at, autoVersion: 1, id: 'd', concludedAt: at, edits: {}, turns: [source], absorbed: ['legacy'],
  body: '- 改成用户的说法\n原样保留\n- 没有解释不得删除\n- 允许移除',
};
const update = { action: 'update', slug: 'backup' };

it('keeps human edits in place, blocks deleted facts and carries fingerprints across versions', () => {
  const base = '- 用户删掉的（查明 12-15）\n- 没有解释不得删除\n- 允许移除';
  const edits = [
    { ...fact, op: 'replace', at: 'L1', text: '改了用户的说法', reason: '改写' },
    { op: 'remove', at: 'L2', reason: '合并' },
    { ...fact, op: 'add', text: '用户删掉的' },
    { op: 'remove', at: 'L3' },
    { op: 'remove', at: 'L4', reason: '已作废' },
    { ...fact, op: 'add', text: '新事实' },
  ];
  const first = validateMatter({ ...update, edits }, sources, old, base);
  const second = validateMatter({ ...update, edits: edits.slice(0, 3) }, sources,
    { ...old, ...first.page, edits: first.edits, version: 3, autoVersion: 3 });
  for (const { page } of [first, second]) {
    expect(page.body).toBe('- 改成用户的说法\n原样保留\n- 没有解释不得删除\n\n## 已定的\n- 新事实（记录 12-22）');
    expect(page.turns).toEqual([source]);
    expect(page.absorbed).toEqual(['legacy']);
  }
  expect(second.changed).toBe(false);
});

it('appends under the matching heading, replaces in place and keeps unrelated lines and blanks', () => {
  const body = '## 已定的\r\n\r\n- 只预演一次 （12-20）\r\n\r\n## 注意\r\n- 慢 （12-20）  \r\n\r\n- 其余不变 （12-20）';
  const saved = { ...old, autoVersion: old.version, body };
  const checked = validateMatter({ ...update, open: '待确认', edits: [
    { ...fact, op: 'add', text: '先备份' },
    { ...fact, op: 'replace', at: 'L3', section: '注意', text: '只做一次预演', reason: '简化说法' },
    { op: 'remove', at: 'L6', reason: '  ' },
    { ...fact, op: 'replace', at: 'L8', text: '不应该出现' },
    { op: 'remove', at: 'L80', reason: '无此行' },
    { ...fact, op: 'replace', at: 'L-1', text: '不应该出现', reason: '无此行' },
    { ...fact, op: 'add', text: '错误来源', turns: ['T9'] },
    { ...fact, op: 'add', text: '备份配置' },
    { ...fact, op: 'add', section: '新栏目', text: '未知性质', label: '新性质' },
  ] }, sources, saved);
  expect(checked.discarded).toBe(5);
  expect(checked.page.body).toBe('## 已定的\r\n\r\n- 只做一次预演（记录 12-22）\r\n- 先备份（记录 12-22）\r\n- 备份配置（记录 12-22）\r\n\r\n## 注意\r\n- 慢 （12-20）  \r\n\r\n- 其余不变 （12-20）\r\n\r\n## 查明的\r\n- 未知性质（记录 12-22）');
  expect(checked.page).toMatchObject({ title: saved.title, conclusion: saved.conclusion, aliases: saved.aliases, ongoing: false, open: '待确认' });
  expect(() => validateMatter({ ...update, body: '整页改写' }, sources, saved)).toThrow('行操作');
  expect(validateMatter({ ...update, open: '等用户定' }, sources, saved)).toMatchObject({ changed: true, page: { open: '等用户定', body: saved.body } });
});

it('cleans copied formatting, ignores invalid references and uses the latest cited date', () => {
  const older = { ref: 'cli:s:older', at: at - 86_400_000 };
  const checked = validateMatter({ ...change, body: '忽略模型多写的正文', facts: [
    { ...fact, text: 'L1: - 在副本上演练 [T1]（12-15）（实现）', label: '查明', turns: ['T1', 'T2', 'T9'] },
    { ...fact, text: 'L5： - 备份文件（查明 12-15） [T1]', label: '实现', turns: ['T2'] },
    { ...fact, text: '无效来源', turns: ['T99'] },
    { ...fact, text: '空来源', turns: [] },
    { ...fact, text: 'L1: - [T1]（12-15）' },
    { ...fact, text: 'L5: - ' },
    { ...fact, text: '不允许\n多行' },
    { ...fact, text: '长'.repeat(161) },
    { ...fact, text: '允许直接推送到 main' },
    { ...fact, text: 'password=syntheticsecret' },
    null,
  ] }, new Map([...sources, ['T2', older]]));
  expect(checked.page.body).toBe('## 已定的\n- 在副本上演练（查明 12-22）\n- 备份文件（实现 12-21）');
  expect(checked.page.turns).toEqual([source, older]);
  expect(checked.discarded).toBe(9);
  expect(() => validateMatter({ ...change, facts: [{ ...fact, turns: ['T9'] }] }, sources)).toThrow('没有合格事实');
});

const decision = { ...fact, label: '用户定', text: '先做隔离演练' };
function checkQuote(prompt: string, quote: string, label = '用户定', digestOnly = false) {
  return validateMatter({ ...change, facts: [{ ...decision, label, quote }] }, new Map([
    ['T1', { ...source, speaker: promptSpeaker(prompt, digestOnly), prompt, digestOnly }],
  ]));
}

it('accepts whitespace-normalized user annotations but never quoted AI text or the reply', () => {
  const prompt = '引用「建议直接改成蓝色」\n注释：先 做\n隔离演练';
  const checked = checkQuote(prompt, '先做 隔离演练');
  expect(checked.page.body).toContain('（用户定 12-22）');
  expect(checked.page.turns).toEqual([source]);
  expect(checked.downgraded).toBe(0);
  for (const text of [prompt, '引用「建议直接改成蓝色」\n\n先做隔离演练', '<!-- reply 1 -->\n> 建议直接改成蓝色\n\n先做隔离演练']) {
    expect(checkQuote(text, '直接改成蓝色').page.body).toContain('先做隔离演练（记录 12-22）');
  }
  expect(checkQuote('先做隔离演练 · 建议直接改成蓝色', '直接改成蓝色', '用户定', true).downgraded).toBe(1);
  expect(checkQuote('先做隔离演练', '   ').downgraded).toBe(1);
  const checkedCitations = validateMatter({ ...change, facts: [{ ...decision, quote: '先做隔离演练' }] },
    new Map([
      ['T1', { ...source, speaker: 'user' as const, prompt: '能解释下吗', reply: '先做隔离演练' }],
      ['T2', { ...source, ref: 'cli:s:other', speaker: 'user' as const, prompt: '先做隔离演练', reply: '' }],
    ]));
  expect(checkedCitations.downgraded).toBe(1);
  expect(checkedCitations.page.body).toContain('先做隔离演练（记录 12-22）');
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
  const result = checkQuote(prompt, '先做隔离演练', '用户同意');
  expect(result.downgraded).toBe(1);
  expect(result.page.body).toBe('## 已定的\n- 先做隔离演练（记录 12-22）');
});

it('changes only short verified decisions into agreements and preserves old and hand-edited labels', () => {
  for (const quote of ['可以', '处 理 吧']) {
    const checked = checkQuote(quote, quote);
    expect(checked).toMatchObject({ shortAgreements: 1, downgraded: 0 });
    expect(checked.page.body).toContain('（用户同意 12-22）');
  }
  expect(checkQuote('先做演练', '先做演练').page.body).toContain('（用户定 12-22）');
  const previous = '- 「用户定」先做隔离演练 （12-20）';
  const edited = '- 「用户同意」保留这条手工注释';
  const checked = validateMatter({ ...update, edits: [
    { ...fact, op: 'replace', at: 'L2', reason: '不能替换用户改动', text: '忽略' },
    { ...decision, op: 'add', text: '采用另一方案', quote: '可以' },
    { ...decision, op: 'replace', at: 'L3', reason: '新决定' },
  ] },
    new Map([['T1', { ...source, speaker: 'user' as const, prompt: '可以' }]]),
    { ...old, body: previous + '\n' + edited + '\n- 原定方案' }, previous + '\n- 原定方案');
  expect(checked.page.body).toBe([previous, edited, '- 先做隔离演练（记录 12-22）', '', '## 已定的', '- 采用另一方案（用户同意 12-22）'].join('\n'));
  expect(checked.downgraded).toBe(1);
  expect(checked.shortAgreements).toBe(1);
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

it('batches distinct turn queries and includes numbered pages for both topics, even after a short agreement', async () => {
  const { db, memory, state } = fixture(3);
  const prompt = '迁移预演', reply = '使用数据库副本' + '。'.repeat(300) + '不进入查询';
  const turns = [
    { prompt, reply },
    { prompt: '可以的', reply: '自动亮度随环境调节' },
    { prompt: TEAM_SENDER_HEADER + '\n工人汇报', reply: '  ' },
  ];
  turns.forEach((turn, i) => db.run('UPDATE cli_agent_turns SET digest_json=? WHERE turn_id=?',
    db.encrypt(JSON.stringify(turn)), 's' + i));
  const seed = { ...change, body: '## 决定\n- 使用副本', concludedAt: at - 1, turns: [], absorbed: [] };
  importMatters(db, { projectKey: 'demo', coveredUntil: 0, pages: [
    seed,
    { ...seed, slug: 'screen', title: '自动亮度', aliases: [], conclusion: '随环境调节', body: '## 屏幕\n- 自动亮度随环境调节' },
    ...Array.from({ length: 8 }, (_, i) => ({ ...seed, slug: 'other-' + i, title: '其他事项' + i, aliases: [], conclusion: '其他结论', body: '其他内容' })),
  ] });
  memory.retrieval.config.defaults = { embedding: { baseUrl: 'http://localhost', model: 'fixture' } };
  const requests: string[][] = [];
  vi.stubGlobal('fetch', async (_url: string, init: RequestInit) => {
    const input: string[] = JSON.parse(String(init.body)).input;
    requests.push(input);
    return Response.json({ data: input.map(text => ({ embedding: text.includes('自动亮度') ? [0, 1] : text.startsWith('其他') ? [-1, 0] : [1, 0] })) });
  });
  try {
    await embedMatterPages(memory.retrieval, () => true);
    requests.length = 0;
    const complete = vi.fn(async (_store: CoreStore, _args: { content: string }) => '{"pages":[]}');
    await new NexAgentMemory(db, memory, complete).tick(undefined, at);
    expect(requests).toEqual([[prompt + '\n' + reply.slice(0, 300), '可以的\n自动亮度随环境调节']]);
    expect(complete).toHaveBeenCalledOnce();
    const { details, turns: material } = JSON.parse(complete.mock.calls[0][1].content);
    expect(material).toHaveLength(2);
    expect(details.slice(0, 2)).toMatchObject([
      { slug: 'backup', body: 'L1: ## 决定\nL2: - 使用副本' },
      { slug: 'screen', body: 'L1: ## 屏幕\nL2: - 自动亮度随环境调节' },
    ]);
    expect(new Set(details.map((d: { slug: string }) => d.slug)).size).toBe(details.length);
    expect(details.length).toBeLessThanOrEqual(6);
    expect(state()?.covered_turn).toBe('s2');
  } finally { vi.unstubAllGlobals(); }
});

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
  const complete = vi.fn(async (_store: CoreStore, _args: { content: string }) => JSON.stringify({ pages: [{
    ...change, facts: [
      { ...decision, quote: '先做隔离演练' },
      { ...decision, text: '采用该方案', turns: ['T4'], quote: '处理吧' },
      { ...fact, turns: [] },
    ],
  }] }));
  try {
    await new NexAgentMemory(db, memory, complete).tick(undefined, at);
    expect(complete).toHaveBeenCalledOnce();
    expect(JSON.parse(complete.mock.calls[0][1].content).turns).toMatchObject([
      { speaker: 'bot' }, { speaker: 'team' }, { speaker: 'system' }, { speaker: 'user' },
    ]);
    expect(state()).toMatchObject({ covered_turn: 's5', last_error: null, failures: 0 });
    expect(log).toHaveBeenCalledWith('[nexagent-matters] quote verification', { downgraded: 1, shortAgreements: 1, discarded: 1 });
    expect(JSON.stringify(log.mock.calls)).not.toContain('先做隔离演练');
    const [saved] = matterPages(db, 'demo');
    expect(saved.body).toContain('先做隔离演练（记录 12-22）');
    expect(saved.body).toContain('采用该方案（用户同意 12-22）');
    expect(JSON.stringify(saved.turns)).not.toContain('处理吧');
  } finally { log.mockRestore(); }
});

it('drains backlog in one tick, excluding hidden and worker sessions', async () => {
  const { db, memory, add, state } = fixture(23);
  add('worker', 'demo', 1);
  add('hidden', 'demo', 1, 1);
  db.run("INSERT INTO cli_team_runs(id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at) VALUES('r','s','dev','test','demo','{}','active',1,1)");
  db.run("INSERT INTO cli_team_workers(id,run_id,name,engine,device_id,session_key,cwd,permissions,status,created_at,updated_at) VALUES('w','r','w','claude','dev','worker','demo','full','active',1,1)");
  const calls: string[][] = [];
  const nex = new NexAgentMemory(db, memory, async (_, args) => {
    const { turns } = JSON.parse(args.content);
    expect(args.purpose).toBe(MATTER_PURPOSE);
    calls.push(turns.map((t: { prompt: string }) => t.prompt));
    return '{"pages":[]}';
  });
  await nex.tick(undefined, at);
  expect(calls.map(batch => batch.length)).toEqual([12, 11]);
  expect(calls.flat().every(s => s.startsWith('s迁移'))).toBe(true);
  expect(state()?.covered_turn).toBe('s22');
});

it('gives any other project its book with its first page, starting where the former extraction stopped', async () => {
  const { db, memory, add } = fixture(0);
  add('o', 'other', 3);
  db.run('INSERT INTO cli_memory_state(id,covered_until,covered_turn,failures,next_at) VALUES(1,?,?,3,?)', at, 'o0', at + 86_400_000);
  const seen: string[][] = [];
  let pages: unknown[] = [];
  const nex = new NexAgentMemory(db, memory, async (_, args) => {
    seen.push(JSON.parse(args.content).turns.map((t: { prompt: string }) => t.prompt));
    return JSON.stringify({ pages });
  });
  const covered = () => db.get("SELECT covered_turn,failures FROM matter_state WHERE project_key='other'");
  await nex.tick(undefined, at);
  // Nothing worth a page: the turns are read, no empty book appears.
  expect(seen).toEqual([['o迁移预演1', 'o迁移预演2']]);
  expect(covered()).toEqual({ covered_turn: 'o2', failures: 0 });
  expect(matterBook(db, 'other')).toBeUndefined();
  add('p', 'other', 4);
  pages = [{ ...change, slug: 'bad', facts: [] }];
  await nex.tick(undefined, at + 600_000);
  expect(matterBook(db, 'other')).toBeUndefined();
  add('q', 'other', 5);
  pages = [change, { ...change, slug: 'restore', title: '备份恢复' }];
  await nex.tick(undefined, at + 1_200_000);
  expect(matterBook(db, 'other')?.slug).toBe('matters-other');
  expect(matterPages(db, 'other').map(page => page.slug).sort()).toEqual(['backup', 'restore']);
  expect(matterPages(db, 'demo')).toEqual([]);
});

it('does not build a deleted book again and keeps projects with the same plain slug apart', async () => {
  const { db, memory, add } = fixture(0);
  const complete = vi.fn(async () => JSON.stringify({ pages: [change] }));
  const nex = new NexAgentMemory(db, memory, complete);
  add('upper', 'Test', 1);
  add('lower', 'test', 1);
  await nex.tick(undefined, at);
  const books = ['Test', 'test'].map(key => String(matterBook(db, key)?.slug));
  expect(new Set(books).size).toBe(2);
  expect(books).toContain('matters-test');
  for (const key of ['Test', 'test']) expect(matterPages(db, key)).toHaveLength(1);
  complete.mockClear();
  db.run("UPDATE kb_books SET status='deleted' WHERE id=?", matterBook(db, 'Test')!.id);
  add('upper2', 'Test', 2);
  await nex.tick(undefined, at + 600_000);
  expect(complete).not.toHaveBeenCalled();
  expect(matterBook(db, 'Test')).toBeUndefined();
  expect(matterPages(db, 'test')).toHaveLength(1);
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

it('reads split or badly closed answers page by page and retries the batch when a page is damaged', async () => {
  const { db, memory, state } = fixture();
  const second = { ...change, slug: 'restore', title: '备份恢复', aliases: [], facts: [{ ...fact, text: '先恢复 {"action":"x"} 再检查' }] };
  const [a, b] = [change, second].map(page => JSON.stringify(page));
  const answers = [`{"pages":[${a}]}\n\n{"pages":[${b.slice(0, -4)}`, `{"pages":[${a}]}]},${b}]}`];
  const nex = new NexAgentMemory(db, memory, async () => answers.shift()!);
  await nex.tick(undefined, at);
  expect(matterPages(db, 'demo')).toEqual([]);
  expect(state()).toMatchObject({ failures: 1, covered_until: 0 });
  await nex.tick(undefined, at + 600_000);
  expect(matterPages(db, 'demo').map(page => page.slug).sort()).toEqual(['backup', 'restore']);
  expect(state()).toMatchObject({ covered_turn: 's0', failures: 0, last_error: null });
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
  await run([{ ...change, slug: 'bad', facts: [{ text: '无来源' }] }, change]);
  expect(state()?.last_error).toBeTruthy();
  const [saved] = matterPages(db, 'demo');
  expect(saved.slug).toBe('backup');
  const rewind = () => db.run("UPDATE matter_state SET covered_until=0,covered_turn=''");
  rewind();
  await run([{ ...update, edits: [{ ...fact, op: 'add', text: '不能覆盖手动编辑' }] }], () => {
    memory.kb.updatePageSync({ book: 'matters-demo', page: 'backup', content: '手动编辑' });
  });
  expect(matterPages(db, 'demo')[0].body).toBe('手动编辑');
  db.run("UPDATE memory_documents SET status='deleted' WHERE id=?", saved.id);
  rewind();
  await run([{ ...change, slug: 'new' }, { ...change, title: '新标题' }]);
  expect(matterPages(db, 'demo')).toEqual([]);
});

it('tracks overflow even before a hand-created page has matter metadata and never overwrites its lines', async () => {
  const { db, memory, add } = fixture();
  const content = '## 用户原文\n\n- 手工记录';
  const { page } = memory.kb.createPageSync({
    book: 'matters-demo', title: '迁移预演', slug: 'backup', summary: '先预演', content,
  });
  const nex = new NexAgentMemory(db, memory, async () => JSON.stringify({ pages: [{ ...update, edits:
    Array.from({ length: 20 }, (_, i) => ({ ...fact, op: 'add', text: '长'.repeat(150) + i })) }] }));
  await nex.tick(undefined, at);
  expect(matterPages(db, 'demo')[0]).toMatchObject({ id: page.id, body: content, version: 1, autoVersion: 0, edits: { overflow: 1 } });
  add('z', 'demo', 1);
  await new NexAgentMemory(db, memory, async () => JSON.stringify({ pages: [{ ...update, edits: [
    { ...fact, op: 'replace', at: 'L3', text: '错误改写', reason: '不应生效' },
    { ...fact, op: 'add', text: '新记录' },
  ] }] })).tick(undefined, at + 600_000);
  expect(matterPages(db, 'demo')[0].body).toBe(content + '\n\n## 已定的\n- 新记录（记录 12-22）');
});

it('leaves an overflowing page and its versions alone, requests compression after two attempts and recovers', async () => {
  const { db, memory, add, state } = fixture(0);
  const body = '## 已定\n\n- ' + '细节'.repeat(1485) + ' （12-20）\n\n## 待办';
  const seed = { ...change, body, concludedAt: at - 1, turns: ['cli:old:t'], absorbed: [] };
  const { documents } = importMatters(db, { projectKey: 'demo', coveredUntil: 0, pages: [
    seed, { ...seed, slug: 'extra', title: '迁移预演注意事项', body: '## 原因\n- 慢 （12-20）' },
  ] });
  const inputs: Array<{ details: Array<{ slug: string; body: string; size: string; requirement?: string }> }> = [];
  const nex = new NexAgentMemory(db, memory, async (_, args) => {
    inputs.push(JSON.parse(args.content));
    if (inputs.length <= 2) return JSON.stringify({ pages: [
      { ...update, title: '这次不能改', edits: [{ ...fact, op: 'add', text: '超长'.repeat(20) }] },
      { ...update, slug: 'extra', open: '第' + inputs.length + '批', edits: [] },
    ] });
    if (inputs.length === 3) return JSON.stringify({ pages: [{ ...update, edits: [
      { op: 'remove', at: 'L1', reason: '去掉重复小标题' },
      { ...fact, op: 'replace', at: 'L3', text: '只预演一次', reason: '精简原有细节' },
      { op: 'remove', at: 'L5', reason: '已结束' },
    ] }] });
    return '{"pages":[]}';
  });
  for (let i = 0; i < 4; i++) {
    add('batch' + i, 'demo', 1);
    await nex.tick(undefined, at + i * 600_000);
    const detail = inputs[i].details.find(d => d.slug === 'backup')!;
    expect(detail).not.toHaveProperty('sources');
    expect(detail.requirement).toBe(i === 2 ? '先精简这一页' : undefined);
    expect(inputs[i].details.find(d => d.slug === 'extra')?.requirement).toBeUndefined();
    const pages = matterPages(db, 'demo');
    const saved = pages.find(p => p.slug === 'backup')!;
    if (i < 2) {
      expect(detail.body).toContain('L1: ## 已定\nL2: \nL3: - 细节');
      expect(detail.size).toBe(body.length + '/3000');
      expect(saved).toMatchObject({ title: change.title, version: 1, body });
      expect(pages.find(p => p.slug === 'extra')?.open).toBe('第' + (i + 1) + '批');
      expect(state()?.last_error).toContain('正文过长');
      expect(db.get('SELECT count(*) n FROM memory_document_versions WHERE document_id=?', documents[0])?.n).toBe(1);
    } else {
      expect(saved.body).toBe('\n- 只预演一次（记录 12-22）\n');
      expect(saved.version).toBe(2);
      expect(saved.edits.overflow).toBeUndefined();
      expect(state()?.last_error).toBeNull();
    }
  }
});

it('keeps processing repo subdirectories even when a project with the same leaf name was deleted', async () => {
  const { db, memory } = fixture(0);
  db.run('UPDATE matter_sorting SET done_at=1');
  importMatters(db, { projectKey: 'web', coveredUntil: 0, pages: [{ ...change, concludedAt: at, turns: [], absorbed: [], body: '## 已定的\n- 旧 web（用户定 12-20）' }] });
  db.run("UPDATE kb_books SET status='deleted' WHERE project_key='web'");
  const addWithRoot = (key: string, cwd: string, root: string | null) => {
    db.run(`INSERT INTO cli_agent_sessions(key,device_id,engine,native_id,config_dir,cwd,state,hidden,last_activity_at,first_seen_at,updated_at,repo_root)
      VALUES(?,'dev','claude',?,'c',?,'idle',0,1,1,1,?)`, key, key, cwd, root);
    db.run("INSERT INTO cli_agent_turns(session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at) VALUES(?,?,?,?,'end',?,?)",
      key, key + '0', at - 1, at, db.encrypt(JSON.stringify({ prompt: key + '前端约定', reply: '共用组件' })), at);
  };
  addWithRoot('sub', '/Users/me/shop/web', '/Users/me/shop');
  addWithRoot('gone', '/Users/me/web', null);
  const complete = vi.fn(async () => JSON.stringify({ pages: [{ ...change, slug: 'shop-web', title: '商店前端', conclusion: '共用组件' }] }));
  await new NexAgentMemory(db, memory, complete).tick(undefined, at);
  expect(complete).toHaveBeenCalledOnce();
  expect(matterPages(db, 'shop').map(p => p.slug)).toEqual(['shop-web']);
  expect(matterBook(db, 'web')).toBeUndefined();
});

it('allows loose-folder create even when another project has a related page with the same slug', async () => {
  const { db, memory, add } = fixture(0);
  db.run('UPDATE matter_sorting SET done_at=1');
  importMatters(db, { projectKey: 'other', coveredUntil: 0, pages: [{ ...change, concludedAt: at - 1, turns: [], absorbed: [], body: '## 已定的\n- 先预演（记录 12-20）' }] });
  add('loose', '/Users/me', 1);
  const complete = vi.fn(async () => JSON.stringify({ pages: [{ ...change, slug: 'backup', title: '新项目预演', conclusion: '独立备份', project: 'shop' }] }));
  await new NexAgentMemory(db, memory, complete).tick(undefined, at);
  expect(matterPages(db, 'shop').map(p => [p.slug, p.title])).toEqual([['backup', '新项目预演']]);
  expect(matterPages(db, 'other')[0].title).toBe('迁移预演');
});

it('protects owner-fixed conclusions and deleted open items from stale auto-upkeep rewrites', () => {
  const fixedAt = at;
  const fixed: SavedMatter = {
    ...old,
    autoVersion: old.version,
    conclusion: '端口改为 443',
    open: '',
    ongoing: false,
    body: '## 已定的\n- 端口改为 443（用户定 12-22）',
    edits: {
      kept: [identity('- 端口改为 443')],
      deleted: [identity('- 端口用 8080'), identity('- 等确认端口')],
      fixedAt,
    },
  };

  // 1. Deleted wording in conclusion/open/fact is always blocked even for newer turns.
  const deletedRetry = validateMatter(
    {
      ...update,
      conclusion: '端口用 8080',
      open: '等确认端口',
      ongoing: true,
      edits: [{ ...fact, op: 'add', text: '端口用 8080', turns: ['T1'] }],
    },
    new Map([['T1', { ref: 'cli:s:newer', at: fixedAt + 60_000 }]]),
    fixed,
  );
  expect(deletedRetry.changed).toBe(false);
  expect(deletedRetry.page).toMatchObject({ conclusion: '端口改为 443', open: '', ongoing: false, body: fixed.body });
  expect(deletedRetry.edits.fixedAt).toBe(fixedAt);

  // 2. Without an accepted fact newer than fixedAt, conclusion rewrite is ignored and fixedAt is kept.
  const staleConclusion = validateMatter(
    {
      ...update,
      conclusion: '旧结论重写',
      edits: [{ ...fact, op: 'add', text: '旧轮补充', turns: ['T1'] }],
    },
    new Map([['T1', { ref: 'cli:s:older', at: fixedAt - 1000 }]]),
    fixed,
  );
  expect(staleConclusion.page.conclusion).toBe('端口改为 443');
  expect(staleConclusion.edits.fixedAt).toBe(fixedAt);

  // 3. A newer fact that does not change conclusion still preserves fixedAt.
  const sideNote = validateMatter(
    {
      ...update,
      edits: [{ ...fact, op: 'add', section: '注意', text: '证书需定期轮换', turns: ['T1'] }],
    },
    new Map([['T1', { ref: 'cli:s:note', at: fixedAt + 60_000 }]]),
    fixed,
  );
  expect(sideNote.page.conclusion).toBe('端口改为 443');
  expect(sideNote.page.body).toContain('证书需定期轮换');
  expect(sideNote.edits.fixedAt).toBe(fixedAt);

  // 4. A genuinely newer accepted fact can supersede the fixed conclusion with a non-deleted wording.
  const superseded = validateMatter(
    {
      ...update,
      conclusion: '端口用 443 并启用 HTTP/3',
      edits: [{ ...fact, op: 'add', section: '已定的', text: '启用 HTTP/3', turns: ['T1'] }],
    },
    new Map([['T1', { ref: 'cli:s:new', at: fixedAt + 120_000 }]]),
    fixed,
  );
  expect(superseded.changed).toBe(true);
  expect(superseded.page.conclusion).toBe('端口用 443 并启用 HTTP/3');
  expect(superseded.edits.fixedAt).toBeUndefined();
});
