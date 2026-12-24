import { randomBytes } from 'node:crypto';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, expect, it } from 'vitest';
import type { LibraryRequests } from '../../shared/memory-library.ts';
import { identity, validateMatter } from './matter-builder.ts';
import { looseFolder, matterBookDeleted, projectBooks, projectOf, projectResolver } from './matter-projects.ts';
import { copies } from './matter-regroup.ts';
import { importMatters, matterPages, Matters } from './matters.ts';
import { MemoryBookshelf } from './memory-bookshelf.ts';
import { MemoryModule } from './memory.ts';
import { NexAgentMemory } from './nexagent-memory.ts';
import { CoreStore } from './store.ts';

// Which project a page belongs to: sessions, the one sorting of the books made by folder name, and what the owner does.

const at = Date.now();
let dir: string, store: CoreStore | undefined;
afterEach(() => {
  store?.close();
  store = undefined;
  rmSync(dir, { recursive: true, force: true });
});
interface Asked { content: string; instruction: string }
function fixture() {
  dir = mkdtempSync(join(tmpdir(), 'nex-projects-'));
  const db = store = new CoreStore(dir, randomBytes(32), 'test');
  db.saveConfig({ provider: 'openai', endpoint: 'http://127.0.0.1:9999/v1', model: 'fixture-chat', apiKey: 'synthetic-only', contextWindow: 64000, maxOutputTokens: 4096 });
  db.createBot('合成助手');
  db.run('UPDATE workspace_memory_settings SET enabled=1 WHERE id=1');
  const memory = new MemoryModule(db), shelf = new MemoryBookshelf(memory);
  function session(key: string, cwd: string, root: string | null = null, turns = 0) {
    db.run(`INSERT INTO cli_agent_sessions(key,device_id,engine,native_id,config_dir,cwd,title,state,hidden,last_activity_at,first_seen_at,updated_at,repo_root)
      VALUES(?,'dev','claude',?,'c',?,?,'idle',0,?,1,1,?)`, key, key, cwd, key, at, root);
    for (let i = 0; i < turns; i++) db.run("INSERT INTO cli_agent_turns(session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at) VALUES(?,?,?,?,'end',?,?)",
      key, key + i, at + i - 1, at + i, db.encrypt(JSON.stringify({ prompt: key + ' 讨论', reply: '结论' })), at);
  }
  /** Books from before projects were told apart from folders. */
  function former(project: string, ...pages: Record<string, unknown>[]) {
    importMatters(db, { projectKey: project, coveredUntil: at + 1e9, pages: pages.map(page => ({
      aliases: [], open: '', ongoing: false, concludedAt: at - 1000, turns: [], absorbed: [], body: `## 已定的\n- ${String(page.conclusion)}（用户定 12-20）`, ...page })) });
    db.run('UPDATE kb_books SET created_at=1 WHERE project_key=?', project);
  }
  const get = <K extends 'memories' | 'memory' | 'shelf'>(path: K, params: Record<string, string> = {}) =>
    shelf.handle('GET', path, new URLSearchParams(params), {}) as LibraryRequests[K]['response'];
  const post = async <K extends Exclude<keyof LibraryRequests, 'memories' | 'memory' | 'shelf' | 'book' | 'collected'>>(path: K, body: LibraryRequests[K]['body']) => {
    const written = await shelf.handleWrite('POST', path, body as Record<string, unknown>);
    return (written ?? await shelf.handle('POST', path, new URLSearchParams(), body as Record<string, unknown>)) as LibraryRequests[K]['response'];
  };
  const tick = (answer: (asked: Asked) => string, when = at) => new NexAgentMemory(db, memory, async (_, args) => answer(args)).tick(undefined, when);
  const titles = (key: string) => matterPages(db, key).map(page => page.title).sort();
  return { db, memory, shelf, session, former, get, post, tick, titles };
}

it('takes a project from a folder only when the folder says something about it', () => {
  dir = mkdtempSync(join(tmpdir(), 'nex-projects-'));
  for (const path of ['', '/', '/Users', '/Users/me', '/home/me/', '/root', 'C:\\Users\\me', '/Users/me/Desktop', '/private/tmp/a', '/private/var/folders/x/y',
    '/Users/me/Documents/Codex/2026-12-23/new-chat-2', '/Users/me/.zcode/workspace/default']) expect(looseFolder(path), path).toBe(true);
  for (const path of ['demo', '/work/demo', '/Users/me/work/shop', '/Users/me/Documents/notes', 'D:\\Projects\\shop', '/Users/me/.codex/worktrees/4e67/shop']) {
    expect(looseFolder(path), path).toBe(false);
  }
});

it('sorts the books made by folder name once, by rule where it can and with one request for the rest', async () => {
  const { db, session, former, get, post, tick, titles } = fixture();
  former('shop_git', { slug: 'push', title: '推送失败', conclusion: '证书过期' }, { slug: 'ui', title: '侧栏', conclusion: '用色块' });
  former('shop', { slug: 'push', title: '推送静音', conclusion: '子会话不通知' });
  former('topic', { slug: 'editor', title: '编辑页', conclusion: '无边框' });
  former('me', { slug: 'order', title: '商店优先级', conclusion: '先修坏的' }, { slug: 'trip', title: '京都行程', conclusion: '一天两处' }, { slug: 'bill', title: '报销', conclusion: '先交系统' });
  former('new-chat-2', { slug: 'hotel', title: '京都酒店', conclusion: '住四条' });
  former('gone', { slug: 'old', title: '归档的事', conclusion: '已归档' });
  session('a', '/Users/me/work/shop_git', '/Users/me/work/shop_git');
  session('b', '/Users/me/work/shop');
  session('c', '/Users/me/wt/topic', '/Users/me/work/shop_git');
  session('d', '/Users/me');
  session('e', '/Users/me/Documents/Codex/2026-12-23/new-chat-2');
  const saved = get('memories').items.find(item => item.title === '商店优先级')!;
  await post('memory-save', { id: saved.id, saved: true });

  const asked: Asked[] = [];
  await tick(args => { asked.push(args); return 'nonsense'; });
  // The worktree went to its repository by rule. The failure changed nothing else and is not repeated at once.
  expect(titles('shop_git')).toEqual(['侧栏', '推送失败', '编辑页'].sort());
  expect(titles('me')).toHaveLength(3);
  await tick(args => { asked.push(args); return 'nonsense'; }, at + 1000);
  expect(asked).toHaveLength(1);

  const answer = (args: Asked) => {
    asked.push(args);
    const { items } = JSON.parse(args.content) as { items: { id: string; title: string }[] };
    return JSON.stringify({
      projects: [{ name: 'Shop', keys: ['shop_git', 'shop'] }, { name: '乱并', keys: ['shop_git', 'gone'] }],
      items: items.map(({ id, title }) => ({ id, project: title.startsWith('商店') ? 'Shop' : title.startsWith('京都') ? '京都旅行' : title === '归档的事' ? 'gone' : '只有一条' })),
    });
  };
  await tick(answer, at + 700_000);
  expect(asked).toHaveLength(2);
  // Titles and conclusions only, and only of the pages that have to be placed.
  expect(asked[1].content).not.toContain('用户定');
  expect(JSON.parse(asked[1].content).items).toHaveLength(5);
  expect(projectBooks(db).map(book => [book.key, book.name]).sort()).toEqual([['gone', 'gone'], ['shop_git', 'Shop'], ['京都旅行', '京都旅行'], ['日常', '日常']].sort());
  expect(titles('shop_git')).toHaveLength(5);
  expect(titles('京都旅行')).toEqual(['京都行程', '京都酒店'].sort());
  expect(titles('日常')).toEqual(['报销']);
  expect(get('memories').items.find(item => item.id === saved.id)).toMatchObject({ project: 'shop_git', saved: true });
  const resolve = projectResolver(db);
  expect(resolve('/Users/me/work/shop')).toBe('shop_git');
  expect(resolve('/Users/me')).toBeNull();
  await tick(answer, at + 3_000_000);
  expect(asked).toHaveLength(2);
});

it('asks for the project of a page only where the folder does not tell, in the same request', async () => {
  const { db, session, former, tick, titles } = fixture();
  former('shop', { slug: 'push', title: '推送失败', conclusion: '证书过期' });
  db.run('UPDATE matter_sorting SET done_at=1');
  session('chat', '/Users/me/Documents/Codex/2026-12-24/wo-3', null, 1);
  session('repo', '/Users/me/wt/two', '/Users/me/work/shop', 1);
  session('barko', '/Users/me/barko', '/Users/me/barko');
  const page = (slug: string, title: string, project?: string) => ({ action: 'create', slug, title, aliases: [], conclusion: title + '。', open: '', ongoing: false, project,
    facts: [{ section: '查明的', text: title + '细节', label: '查明', turns: ['T1'] }] });
  const seen: Record<string, { projects?: string[]; index: { slug: string }[]; asksProject: boolean }> = {};
  await tick(({ content, instruction }) => {
    const input = JSON.parse(content), who = String(input.turns[0].prompt).split(' ')[0];
    seen[who] = { ...input, asksProject: instruction.includes('project，写它讲的是哪个项目') };
    return JSON.stringify({ pages: who === 'chat' ? [page('push', '改签', 'SHOP'), page('walk', '遛狗路线', 'barko'), page('misc', '电费', '')] : [page('two', '工作树')] });
  });
  expect(seen.chat).toMatchObject({ projects: ['shop', 'barko'], asksProject: true });
  expect(seen.repo.projects).toBeUndefined();
  expect(seen.repo.asksProject).toBe(false);
  expect(titles('shop')).toEqual(['工作树', '推送失败', '改签'].sort());
  expect(titles('barko')).toEqual(['遛狗路线']);
  expect(titles('日常')).toEqual(['电费']);
  // The closest pages are shown whatever project they are in; an address in use there gets a number.
  expect(new Set(matterPages(db, 'shop').map(p => p.slug))).toEqual(new Set(['push', 'push-2', 'two']));
});

it('lists every kind of memory once and lets the owner correct, move, settle and delete it', async () => {
  const { db, memory, former, get, post } = fixture();
  former('shop', { slug: 'push', title: '推送失败', conclusion: '证书过期', open: '等确认', ongoing: true, turns: ['cli:dev:claude:s:t1'] });
  db.run('UPDATE matter_sorting SET done_at=1');
  const note = 'note:' + memory.unified.createSync({ scope: 'project', projectKey: 'solo', content: '周五发版' }).item.id;
  const page = get('memories').items.find(item => item.title === '推送失败')!;
  expect(page).toMatchObject({ project: 'shop', conclusion: '证书过期', open: '等确认', can: ['fix', 'move', 'delete'] });
  expect(get('memories').projects.map(project => [project.kind, project.key, project.count])).toEqual([['me', 'me', 0], ['project', 'solo', 1], ['project', 'shop', 1]]);

  await post('memory-fix', { id: page.id, text: '证书和配置都要换' });
  await post('memory-done', { id: page.id });
  const detail = get('memory', { id: page.id });
  expect(detail).toMatchObject({ title: '推送失败', conclusion: '证书和配置都要换', open: '' });
  expect(detail.sections).toEqual([]);
  expect(detail.editableText).toBe('- 证书和配置都要换');
  // The correction removes the old conclusion wording and records kept/deleted/fixedAt.
  const updatedPage = matterPages(db, 'shop')[0];
  expect(updatedPage.body).not.toContain('证书过期');
  expect(updatedPage.edits.kept?.length).toBeGreaterThan(0);
  expect(updatedPage.edits.deleted?.length).toBeGreaterThan(0);
  expect(updatedPage.edits.fixedAt).toBeGreaterThan(0);

  const { id: line } = await post('memory-add', { text: '回复用中文', project: 'me' });
  const { id: fixed } = await post('memory-fix', { id: line, text: '回复一律用中文' });
  expect(memory.core.read('workspace').content.about).toEqual(['回复一律用中文']);
  await post('memory-delete', { id: fixed });
  expect(memory.core.read('workspace').content.about).toEqual([]);

  const { id: single } = await post('memory-add', { text: '提交说明用中文', project: 'shop' });
  await post('memory-fix', { id: single, text: '提交说明用中文，不超过 50 字' });
  expect(get('memory', { id: single })).toMatchObject({ title: '提交说明用中文，不超过 50 字', conclusion: '', sections: [], blocks: [] });
  await expect(post('memory-add', { text: 'password=syntheticsecret', project: 'shop' })).rejects.toThrow('没有保存');

  await post('memory-move', { id: note, name: '发版 计划' });
  expect(get('memories').projects.map(project => project.name)).toContain('发版 计划');
  const { project } = await post('memory-move', { id: page.id, project: '日常' });
  expect(get('memories').items.find(item => item.id === page.id)?.project).toBe(project);
  expect((await post('search', { query: '周五' })).hits[0].memoryId).toBe(note);

  await post('create-book', { title: '网络拓扑', indexContent: '# 网络拓扑\n\n路由器在**书房**。' });
  expect(get('shelf').books.filter(book => book.kind === 'document').map(book => [book.title, book.preview])).toEqual([['网络拓扑', '路由器在书房。']]);
  expect(get('memories').items.some(item => item.title.includes('拓扑'))).toBe(false);
});

it('renames, joins and deletes projects, and later sessions follow', async () => {
  const { db, session, former, post, tick, titles } = fixture();
  former('shop', { slug: 'push', title: '推送失败', conclusion: '证书过期' });
  former('barko', { slug: 'push', title: '遛狗', conclusion: '早晚各一次' });
  db.run('UPDATE matter_sorting SET done_at=1');
  await post('project-update', { key: 'shop', name: '小店' });
  await expect(post('project-update', { key: 'shop', name: 'Barko' })).rejects.toThrow('同名');
  await post('project-merge', { key: 'barko', into: 'shop' });
  expect(projectBooks(db).map(book => [book.key, book.name])).toEqual([['shop', '小店']]);
  expect(titles('shop')).toEqual(['推送失败', '遛狗'].sort());
  expect(projectResolver(db)('/Users/me/barko')).toBe('shop');
  expect(matterBookDeleted(db, 'barko')).toBe(false);
  const hits = (await new Matters(db, 's').find('遛狗', { key: null, others: true })).data.hits;
  expect(hits[0]).toMatchObject({ title: '遛狗', projectKey: 'shop' });
  await post('project-delete', { key: 'shop' });
  session('later', '/Users/me/barko', null, 1);
  let asked = 0;
  await tick(() => { asked++; return '{"pages":[]}'; });
  expect(asked).toBe(0);
  expect(projectBooks(db)).toEqual([]);
});

it('restricts worktree detection and normalizes resolver paths per device', () => {
  const { db } = fixture();
  expect(looseFolder('/Users/me/.claude/worktrees/feat')).toBe(true);
  expect(looseFolder('/tmp/work/.claude/worktrees/feat')).toBe(true);
  expect(looseFolder('/Users/me/work/shop/.CLAUDE/Worktrees/feat')).toBe(false);
  expect(projectOf('/Users/me/work/shop/.CLAUDE/Worktrees/feat')).toBe('shop');
  expect(projectOf('/Users/me/work/worktrees/a/b/c')).toBe('c');
  expect(projectOf('/Users/me/.codex/worktrees/4e67/shop')).toBe('shop');

  const insert = (key: string, device: string, cwd: string, root: string | null) =>
    db.run(`INSERT INTO cli_agent_sessions(key,device_id,engine,native_id,config_dir,cwd,title,state,hidden,last_activity_at,first_seen_at,updated_at,repo_root)
      VALUES(?,?,'claude',?,'c',?,?,'idle',0,?,1,1,?)`, key, device, key, cwd, key, at, root);
  insert('win', 'devA', 'C:\\work\\sub\\', 'C:\\work\\repoA');
  insert('macA', 'devA', '/work/app', '/work/repoA');
  insert('macB', 'devB', '/work/app', null);
  const resolve = projectResolver(db);
  expect(resolve('c:/work/sub', null, 'devA')).toBe('repoA');
  expect(resolve('/work/app/', null, 'devA')).toBe('repoA');
  expect(resolve('/work/app', null, 'devB')).toBe('app');
});

it('only merges strict repository copies and blocks hijacking daily or active projects in regroup', async () => {
  expect(copies('nex', 'nex_bot')).toBe(false);
  expect(copies('app', 'apple')).toBe(false);
  expect(copies('api', 'api_gateway')).toBe(false);
  expect(copies('doc', 'docker')).toBe(false);
  expect(copies('nex_bot', 'nex_bot_git')).toBe(true);
  expect(copies('nex_bot', 'nex-bot-2')).toBe(true);
  expect(copies('nex_bot', 'nex_bot_copy')).toBe(true);

  const { db, session, former, tick, titles } = fixture();
  former('shop', { slug: 's1', title: '商店一', conclusion: '商店一' });
  former('gone', { slug: 'g1', title: '归档一', conclusion: '归档一' });
  former('me', { slug: 'a', title: '杂项A', conclusion: '杂项A' }, { slug: 'b', title: '杂项B', conclusion: '杂项B' });
  session('s', '/Users/me/work/shop', '/Users/me/work/shop');
  session('g', '/Users/me/work/gone', '/Users/me/work/gone');
  session('d', '/Users/me');
  await tick(() => JSON.stringify({
    projects: [{ name: '日常', keys: ['shop'] }, { name: 'gone', keys: ['shop'] }],
    items: [{ id: '1', project: '日常' }, { id: '2', project: '单条新项目' }, { id: '2', project: '单条新项目' }],
  }));
  expect(titles('shop')).toEqual(['商店一']);
  expect(titles('gone')).toEqual(['归档一']);
  expect(titles('日常')).toEqual(['杂项A', '杂项B']);
  expect(projectBooks(db).map(book => book.key).sort()).toEqual(['gone', 'shop', '日常']);
});

it('preserves multi-fact pages on fix, returns full editableText, handles @me and undo restore, and validates covers/tombstones/search', async () => {
  const { db, memory, get, post } = fixture();
  db.run('UPDATE matter_sorting SET done_at=1');

  const { id: multi } = await post('memory-add', { text: '1. 第一条\n2. 第二条', project: '日常' });
  const multiDetail = get('memory', { id: multi });
  expect(multiDetail.title).toBe('第一条');
  expect(multiDetail.editableText).toBe('- 第一条\n- 第二条');
  await post('memory-fix', { id: multi, text: '补充第三条' });
  expect(get('memory', { id: multi }).sections[0].lines.map(l => l.text)).toEqual(['第二条', '补充第三条']);
  await expect(post('memory-fix', { id: multi, text: '** **' })).rejects.toThrow('请写一句话');

  const longNote = '长笔记'.repeat(60);
  const noteId = 'note:' + memory.unified.createSync({ scope: 'project', projectKey: 'solo', content: longNote }).item.id;
  expect(get('memory', { id: noteId }).editableText).toBe(longNote);
  const longSingle = '单句长记忆'.repeat(30);
  const { id: longDocId } = await post('memory-add', { text: longSingle, project: '日常' });
  expect(get('memory', { id: longDocId }).editableText).toBe(longSingle);

  const { id: about1 } = await post('memory-add', { text: '喜欢简洁', project: 'me' });
  await post('memory-add', { text: '用中文回复', project: 'me' });
  expect(get('memory', { id: about1 }).editableText).toBe('喜欢简洁');
  await post('memory-fix', { id: about1, text: '用中文回复' });
  expect(memory.core.read('workspace').content.about).toEqual(['用中文回复']);
  expect((await post('search', { query: '关于我' })).hits.every(hit => !!hit.memoryId)).toBe(true);

  const movedMe = await post('memory-move', { id: longDocId, name: 'me' });
  expect(movedMe.project).toBe('@me');
  await post('memory-add', { text: 'me 仓库规范', project: '@me' });
  expect(get('memories').items.filter(item => item.project === '@me')).toHaveLength(2);
  await expect(post('memory-move', { id: longDocId, project: 'me' })).rejects.toThrow('关于我');

  importMatters(db, { projectKey: 'alpha', coveredUntil: at, pages: [{
    slug: 'a1', title: 'Alpha事', aliases: [], conclusion: 'Alpha结论', open: '', ongoing: false,
    concludedAt: at, turns: [], absorbed: [], body: '## 已定的\n- Alpha结论（用户定 12-20）',
  }] });
  await post('project-update', { key: 'alpha', name: '阿尔法' });
  const alphaEntry = get('memories').items.find(item => item.project === 'alpha')!;
  await post('memory-move', { id: alphaEntry.id, project: '日常' });
  expect(projectBooks(db).some(book => book.key === 'alpha')).toBe(false);
  await post('memory-move', { id: alphaEntry.id, project: 'alpha', name: '阿尔法' });
  expect(projectBooks(db).find(book => book.key === 'alpha')?.name).toBe('阿尔法');

  await post('memory-move', { id: noteId, project: '日常' });
  await post('memory-move', { id: noteId, project: 'solo', name: 'solo' });
  expect(get('memories').items.find(item => item.id === noteId)?.project).toBe('solo');

  memory.unified.createSync({ scope: 'project', projectKey: 'noteonly', content: '纯笔记项目内容' });
  await expect(post('project-update', { key: 'alpha', cover: 'bad' as never })).rejects.toThrow('封面无效');
  await expect(post('project-update', { key: 'alpha', name: '日常' })).rejects.toThrow('日常');
  await expect(post('project-update', { key: 'alpha', name: '!!!' })).rejects.toThrow('项目名');
  await expect(post('project-update', { key: 'alpha', name: 'noteonly' })).rejects.toThrow('同名');
  db.run("UPDATE kb_books SET cover='corrupt' WHERE project_key='alpha'");
  expect(projectBooks(db).find(book => book.key === 'alpha')?.cover).toBeNull();

  await post('project-delete', { key: 'noteonly' });
  expect(matterBookDeleted(db, 'noteonly')).toBe(true);
  await expect(post('memory-move', { id: alphaEntry.id, project: 'noteonly', name: 'noteonly' })).rejects.toThrow('已删除');
});

it('replaces multi-fact pages cleanly on memory-fix(replace:true) and blocks auto-upkeep rollback', async () => {
  const { db, get, post } = fixture();
  db.run('UPDATE matter_sorting SET done_at=1');
  importMatters(db, { projectKey: 'shop', coveredUntil: at, pages: [{
    slug: 'deploy', title: '发布策略', aliases: [], conclusion: '端口用 8080',
    open: '确认是否启用重试', ongoing: true, concludedAt: at - 1000, turns: [], absorbed: [],
    body: [
      '## 已定的',
      '- 先做隔离演练（查明 12-18）[T1]',
      '- 端口用 8080（查明 12-19）',
      '',
      '## 没定的',
      '- 确认是否启用重试（建议，用户未定 12-19）',
    ].join('\n'),
  }] });

  const entry = get('memories').items.find(item => item.title === '发布策略')!;
  const before = get('memory', { id: entry.id });
  expect(before.editableText).toBe([
    '## 已定的',
    '- 先做隔离演练',
    '- 端口用 8080',
    '',
    '## 没定的',
    '- 确认是否启用重试',
  ].join('\n'));

  await post('memory-fix', {
    id: entry.id,
    replace: true,
    text: '## 已定的\n- 先做隔离演练\n- 端口改为 443\n\n## 没定的\n',
  });

  const saved = matterPages(db, 'shop').find(page => page.slug === 'deploy')!;
  expect(saved.body).toContain('- 先做隔离演练（查明 12-18）[T1]');
  expect(saved.body).toContain('- 端口改为 443（用户定 ');
  expect(saved.body).not.toContain('端口用 8080');
  expect(saved.body).not.toContain('确认是否启用重试');
  expect(saved.body).not.toContain('## 没定的');
  expect(saved.conclusion).toBe('端口改为 443');
  expect(saved.open).toBe('');
  expect(saved.ongoing).toBe(false);
  expect(saved.edits.deleted).toContain(identity('- 端口用 8080'));
  expect(saved.edits.deleted).toContain(identity('- 确认是否启用重试'));
  expect(saved.edits.kept).toContain(identity('- 端口改为 443'));
  expect(saved.edits.fixedAt).toBeGreaterThan(0);

  // Subsequent auto-upkeep cannot re-add deleted facts or roll back the fixed conclusion/open.
  const fixedAt = saved.edits.fixedAt!;
  const attempt = validateMatter(
    {
      action: 'update', slug: 'deploy', conclusion: '端口用 8080', open: '确认是否启用重试', ongoing: true,
      edits: [{ op: 'add', section: '已定的', text: '端口用 8080', label: '查明', turns: ['T1'], quote: '' }],
    },
    new Map([['T1', { ref: 'cli:s:t1', at: fixedAt + 1000 }]]),
    saved,
  );
  expect(attempt.changed).toBe(false);
  expect(attempt.page.conclusion).toBe('端口改为 443');
  expect(attempt.page.open).toBe('');
  expect(attempt.page.ongoing).toBe(false);
  expect(attempt.page.body).toBe(saved.body);

  // Delete-only fix that removes the current conclusion falls back to the first remaining fact.
  await post('memory-fix', { id: entry.id, replace: true, text: '- 先做隔离演练' });
  const afterDeleteOnly = matterPages(db, 'shop').find(page => page.slug === 'deploy')!;
  expect(afterDeleteOnly.conclusion).toBe('先做隔离演练');
  expect(afterDeleteOnly.edits.deleted).toContain(identity('- 端口改为 443'));
});

it('migrates workspace_memories rules from worktree and loose folders during regroup and surfaces them in autoContext', async () => {
  const { db, memory, session, tick } = fixture();
  session('repo', '/Users/me/work/shop', '/Users/me/work/shop');
  session('wt', '/Users/me/wt/feat-rules', '/Users/me/work/shop');
  session('loose', '/Users/me');

  // Worktree folder has no kb_books at all, only a legacy project rule.
  const wtRule = memory.unified.createSync({ scope: 'project', projectKey: 'feat-rules', kind: 'rule', title: '先跑静态检查', content: '推送前先跑静态检查' }).item.id;
  // Loose folder has a pre-upgrade rule (created_at < since) and a post-upgrade note.
  const oldLooseRule = memory.unified.createSync({ scope: 'project', projectKey: 'me', kind: 'rule', title: '回复一律用中文', content: '所有回复一律用中文' }).item.id;
  db.run('UPDATE workspace_memories SET created_at=1 WHERE id=?', oldLooseRule);
  const newLooseRule = memory.unified.createSync({ scope: 'project', projectKey: 'me', kind: 'rule', title: '新规则不动', content: '升级后的笔记保留' }).item.id;
  const since = Number(db.get('SELECT since FROM matter_sorting WHERE id=1')?.since ?? 0);
  db.run('UPDATE workspace_memories SET created_at=? WHERE id=?', since + 10_000, newLooseRule);

  await tick(() => '{"projects":[],"items":[]}');

  expect(db.get('SELECT scope,project_key FROM workspace_memories WHERE id=?', wtRule)).toEqual({ scope: 'project', project_key: 'shop' });
  expect(db.get('SELECT project_key FROM workspace_memory_search WHERE memory_id=?', wtRule)).toEqual({ project_key: 'shop' });
  expect(db.get('SELECT scope,project_key FROM workspace_memories WHERE id=?', oldLooseRule)).toEqual({ scope: 'workspace', project_key: null });
  expect(db.get('SELECT project_key FROM workspace_memory_search WHERE memory_id=?', oldLooseRule)).toEqual({ project_key: '' });
  expect(db.get('SELECT scope,project_key FROM workspace_memories WHERE id=?', newLooseRule)).toEqual({ scope: 'project', project_key: 'me' });

  const ctx = await new NexAgentMemory(db, memory).autoContext('/Users/me/work/shop');
  expect(ctx).toContain('先跑静态检查');
  expect(ctx).toContain('回复一律用中文');
});

it('exposes merged sources in memoryFeed and unmerges projects with pages, notes, cover and child aliases', async () => {
  const { db, memory, former, get, post, titles } = fixture();
  former('shop', { slug: 'push', title: '推送失败', conclusion: '证书过期' });
  former('barko', { slug: 'walk', title: '遛狗', conclusion: '早晚各一次' });
  former('puppy', { slug: 'food', title: '狗粮', conclusion: '换低敏配方' });
  former('solo', { slug: 'misc', title: '临时备忘', conclusion: '周五整理' });
  db.run('UPDATE matter_sorting SET done_at=1');

  await post('project-update', { key: 'shop', name: '小店' });
  await post('project-update', { key: 'barko', name: '巴克', cover: 'tech' });
  const barkoNote = memory.unified.createSync({ scope: 'project', projectKey: 'barko', kind: 'rule', title: '牵绳规则', content: '出门必牵绳' }).item.id;
  const soloNote = memory.unified.createSync({ scope: 'project', projectKey: 'solo', kind: 'rule', title: '备忘规则', content: '每天清理' }).item.id;

  // Chained merge: puppy -> barko -> shop
  await post('project-merge', { key: 'puppy', into: 'barko' });
  expect(get('memories').projects.find(p => p.key === 'barko')?.merged).toEqual([{ key: 'puppy', name: 'puppy' }]);

  await post('project-merge', { key: 'barko', into: 'shop' });
  expect(get('memories').projects.find(p => p.key === 'shop')?.merged).toEqual([
    { key: 'barko', name: '巴克' },
    { key: 'puppy', name: 'puppy' },
  ]);
  expect(db.get('SELECT scope,project_key FROM workspace_memories WHERE id=?', barkoNote)).toEqual({ scope: 'project', project_key: 'shop' });

  // Unmerge barko from shop: restores book name, cover, pages, notes and child alias puppy -> barko.
  const unmerged = await post('project-unmerge', { key: 'barko' });
  expect(unmerged).toEqual({ ok: true, key: 'barko' });
  expect(db.get("SELECT target FROM matter_aliases WHERE project_key='barko'")).toBeUndefined();
  expect(db.get("SELECT target FROM matter_aliases WHERE project_key='puppy'")).toEqual({ target: 'barko' });
  expect(projectBooks(db).find(book => book.key === 'barko')).toMatchObject({ name: '巴克', cover: 'tech' });
  expect(titles('shop')).toEqual(['推送失败']);
  expect(titles('barko')).toEqual(['狗粮', '遛狗'].sort());
  expect(db.get('SELECT scope,project_key FROM workspace_memories WHERE id=?', barkoNote)).toEqual({ scope: 'project', project_key: 'barko' });
  expect(db.get('SELECT project_key FROM workspace_memory_search WHERE memory_id=?', barkoNote)).toEqual({ project_key: 'barko' });
  expect(get('memories').projects.find(p => p.key === 'shop')?.merged).toBeUndefined();
  expect(get('memories').projects.find(p => p.key === 'barko')?.merged).toEqual([{ key: 'puppy', name: 'puppy' }]);

  // Merge into 日常 and unmerge back out.
  await post('project-merge', { key: 'solo', into: '日常' });
  expect(get('memories').projects.find(p => p.kind === 'daily')?.merged).toEqual([{ key: 'solo', name: 'solo' }]);
  expect(db.get('SELECT scope,project_key FROM workspace_memories WHERE id=?', soloNote)).toEqual({ scope: 'workspace', project_key: null });
  await post('project-unmerge', { key: 'solo' });
  expect(get('memories').projects.find(p => p.kind === 'daily')?.merged).toBeUndefined();
  expect(titles('solo')).toEqual(['临时备忘']);
  expect(db.get('SELECT scope,project_key FROM workspace_memories WHERE id=?', soloNote)).toEqual({ scope: 'project', project_key: 'solo' });
  expect(db.get('SELECT project_key FROM workspace_memory_search WHERE memory_id=?', soloNote)).toEqual({ project_key: 'solo' });

  await expect(post('project-unmerge', { key: 'nonexistent' })).rejects.toMatchObject({ status: 404, message: '没有可拆开的合并记录' });
});
