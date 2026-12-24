import { randomBytes } from 'node:crypto';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, expect, it, vi } from 'vitest';
import { DAY_MS } from '../../shared/cli-timeline.ts';
import { matterBook, matterBookSlug } from './matter-projects.ts';
import { importMatters, matterPages, Matters, readMatterTurn, writeMatter, type MatterHub } from './matters.ts';
import { MemoryModule } from './memory.ts';
import { NexAgentMemory } from './nexagent-memory.ts';
import { hash, CoreStore } from './store.ts';
import { packVector } from './retrieval-index.ts';
import { serviceOptions } from './service.ts';

const at = Date.now(), projectKey = 'Example.repo', coveredUntil = at - 100;
const page = {
  slug: 'backup', title: '迁移预演', aliases: ['怎样演练'], conclusion: '使用副本', body: '正文只在打开时出现',
  ongoing: true, open: '等确认', turns: ['cli:s:t'], absorbed: [] as string[], concludedAt: at,
};
const everywhere = { key: projectKey, others: true }, here = { key: projectKey, others: false };
const key = randomBytes(32);
let dir: string, store: CoreStore;
function fixture() {
  dir = mkdtempSync(join(tmpdir(), 'nex-matters-'));
  store = new CoreStore(dir, key, 'test');
  store.run('UPDATE workspace_memory_settings SET enabled=1 WHERE id=1');
  return new MemoryModule(store);
}
afterEach(() => {
  store?.close();
  if (dir) rmSync(dir, { recursive: true, force: true });
  vi.unstubAllGlobals();
});

it('opens migration 126 repeatedly, rolls back all imported pages and accepts Core flags', () => {
  fixture();
  expect(serviceOptions(['--import-matters', 'pages.json', '--project', projectKey, '--covered-until', String(coveredUntil)], {}))
    .toMatchObject({ matterImport: { file: 'pages.json', projectKey, coveredUntil } });
  expect(() => importMatters(store, { projectKey, pages: [page, page], coveredUntil })).toThrow();
  expect(matterBook(store, projectKey)).toBeUndefined();
  expect(() => importMatters(store, { projectKey, pages: [{ ...page, aliases: ['password=syntheticsecret'] }], coveredUntil })).toThrow();
  const result = importMatters(store, { projectKey, pages: [page], coveredUntil });
  expect(result.book).toBe('matters-example-repo');
  expect(result.book).toBe(matterBookSlug(projectKey));
  expect(() => importMatters(store, { projectKey, pages: [page], coveredUntil: at })).toThrow();
  store.close();
  store = new CoreStore(dir, key, null);
  expect(store.get('SELECT count(*) n FROM schema_migrations WHERE version=126')?.n).toBe(1);
  expect(store.get('SELECT covered_until FROM matter_state')?.covered_until).toBe(coveredUntil);
  expect(matterPages(store, projectKey)).toHaveLength(1);
});

it('restores either missing half of migration 126 without changing versions 124 and 125', () => {
  fixture();
  const history = () => store.all('SELECT version, checksum, applied_at FROM schema_migrations WHERE version BETWEEN 124 AND 126 ORDER BY version');
  const original = history();
  expect(original.map(row => row.version)).toEqual([124, 125, 126]);
  store.db.exec('DROP TABLE matter_pages');
  store.close();
  store = new CoreStore(dir, key, null);
  expect(history()).toEqual(original);
  expect(store.get("SELECT 1 n FROM sqlite_schema WHERE type='table' AND name='matter_pages'")?.n).toBe(1);

  importMatters(store, { projectKey, pages: [page], coveredUntil });
  store.run('DELETE FROM schema_migrations WHERE version=126');
  store.close();
  store = new CoreStore(dir, key, null);
  expect(history().slice(0, 2)).toEqual(original.slice(0, 2));
  expect(history().map(row => row.version)).toEqual([124, 125, 126]);
  expect(matterPages(store, projectKey)).toMatchObject([{ slug: page.slug, body: page.body }]);
});

it('keeps open clients in place while pages are updated automatically, but not after edits or removals', () => {
  const { kb } = fixture();
  const epoch = () => Number(store.get('SELECT privacy_epoch FROM sync_state WHERE id=1')!.privacy_epoch);
  const cursor = () => Number(store.get('SELECT max(seq) seq FROM sync_events')!.seq);
  const { book, documents: [id] } = importMatters(store, { projectKey, pages: [page], coveredUntil });
  const saved = () => matterPages(store, projectKey)[0];
  const auto = (body: string) => writeMatter(kb, projectKey, String(matterBook(store, projectKey)!.id), { ...saved(), body }, saved());
  const edit = (content: string) => kb.updatePageSync({ book: String(book), page: page.slug, content });
  const before = epoch(), position = cursor();
  auto('自动补充一行');
  auto('自动再补充一行');
  expect(saved().body).toBe('自动再补充一行');
  expect(epoch()).toBe(before);
  expect(cursor()).toBeGreaterThan(position);
  edit('手动改写');
  expect(epoch()).toBe(before + 1);
  auto('手动改写后自动补充');
  expect(epoch()).toBe(before + 1);
  store.run("UPDATE memory_content SET content='已清理' WHERE document_id=?", id);
  expect(epoch()).toBe(before + 2);
  store.run("UPDATE memory_documents SET status='deleted' WHERE id=?", id);
  expect(epoch()).toBe(before + 3);
});

it('uses only titles and recent ongoing work in the entry even in recall mode', async () => {
  const memory = fixture(), nex = new NexAgentMemory(store, memory);
  for (let i = 0; i < 14; i++) memory.unified.createSync({ kind: 'rule', scope: 'workspace', title: '规则' + i, content: '长期正文' + i });
  memory.unified.createSync({ kind: 'decision', scope: 'project', projectKey, title: '决定', content: '不能自动加入' });
  memory.unified.createSync({ kind: 'rule', scope: 'workspace', title: '血压', content: '体检血压' });
  const pages = Array.from({ length: 7 }, (_, i) => ({ ...page, slug: 'b' + i, title: '事项' + i, concludedAt: at - i }));
  importMatters(store, { projectKey, coveredUntil, pages: [...pages, { ...page, concludedAt: at - 22 * DAY_MS }] });
  const recall = vi.spyOn(memory.unified, 'recall');
  const entry = await nex.autoContext('/work/' + projectKey, '迁移预演', 'recall');
  expect(entry.match(/^- 规则/gm)).toHaveLength(12);
  expect(entry.match(/^- 事项/gm)).toHaveLength(5);
  expect(entry).toContain('事项0：等确认');
  expect(entry).not.toMatch(/血压|决定|长期正文|正文只在|迁移预演|使用副本/u);
  expect(entry).toContain('nex memory recall');
  expect(recall).not.toHaveBeenCalled();
  expect(await nex.autoContext('/work/other')).not.toContain('进行中');
  store.run('UPDATE workspace_memory_settings SET enabled=0');
  expect(await nex.autoContext(projectKey)).toBe('');
});

it('falls back to weighted bigrams, excludes absorbed and foreign entries and encrypts query logs', async () => {
  const memory = fixture();
  const absorbed = memory.unified.createSync({ scope: 'workspace', content: '演练已被收录' }).item.id;
  memory.unified.createSync({ scope: 'project', projectKey: 'other', content: '演练其他库' });
  memory.unified.createSync({ scope: 'workspace', content: '演练旧记录' });
  importMatters(store, { projectKey, coveredUntil, pages: [{ ...page, absorbed: [absorbed] }] });
  importMatters(store, { projectKey: 'other', coveredUntil, pages: [page] });
  const api = new Matters(store, 's');
  const result = await api.find('怎样演练', here);
  expect(result.data).toMatchObject({ vector: false, reranked: false, degraded: ['embedding_unavailable'] });
  expect(result.data.hits).toHaveLength(2);
  expect(result.data.hits[0].slug).toBe('backup');
  expect(result.text).not.toContain(page.body);
  expect(api.open('backup', here).text).toContain(page.body);
  // The same page exists in another project: the own one comes first, and the other says where it is and how to open it.
  const all = await api.find('怎样演练', everywhere);
  expect(all.data.hits).toHaveLength(4);
  expect(all.data.hits.slice(0, 2).map(hit => [hit.projectKey, hit.slug])).toEqual([
    [projectKey, 'matters-example-repo/backup'],
    ['other', 'matters-other/backup'],
  ]);
  expect(all.data.hits.slice(2).map(hit => hit.projectKey).sort((a, b) => String(a).localeCompare(String(b)))).toEqual([null, 'other']);
  expect(all.text).toContain('项目 other');
  expect(api.open('matters-other/backup', everywhere).data.projectKey).toBe('other');
  expect(api.open('backup', everywhere).data.projectKey).toBe(projectKey);
  expect(() => api.open('matters-other/backup', here)).toThrow();
  const log = store.get("SELECT query FROM matter_lookups WHERE kind='find'")!;
  expect(store.decrypt(String(log.query))).toBe('怎样演练');
  store.db.exec('DROP TABLE matter_lookups');
  expect((await api.find('演练', everywhere)).ok).toBe(true);
});

it('fuses the joint and best single sentence ranks without a reranker or a similarity threshold', async () => {
  const memory = fixture(), config = memory.retrieval.config;
  config.defaults = { embedding: { baseUrl: 'http://localhost', model: 'fixture' } };
  const fetcher = vi.fn(async () => Response.json({ data: [{ embedding: [1, 0] }] }));
  vi.stubGlobal('fetch', fetcher);
  const { documents } = importMatters(store, { projectKey, coveredUntil, pages: [page] });
  for (const [piece, input] of [[0, '迁移预演\n怎样演练\n使用副本'], [2, '怎样演练']] as const) {
    store.insert('matter_vectors', { document_id: documents[0], model: 'fixture', dims: 2, piece, content_hash: hash(input), vector: packVector(Float32Array.of(-1, 0)) });
  }
  const result = await new Matters(store, 's', undefined, memory.retrieval).find('unrelated', everywhere);
  expect(result.data.hits[0]).toMatchObject({ score: 2 / 31, stages: ['vector', 'best'] });
  expect(fetcher).toHaveBeenCalledTimes(1);
});

it('opens only cited visible turns, prefers the start of the full final answer, and falls back offline', async () => {
  fixture();
  importMatters(store, { projectKey, coveredUntil, pages: [page] });
  store.run("INSERT INTO cli_agent_sessions(key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at) VALUES('s','dev','claude','s','c',?,'idle',1,1,1)", projectKey);
  store.run("INSERT INTO cli_agent_turns VALUES('s','t',1,2,'end',?,2)", store.encrypt(JSON.stringify({ prompt: '摘录', reply: '末尾' })));
  const hub: MatterHub = {
    items: async (_actor, _key, _before, opts) => ({ items: opts?.view === 'detail' ? [] : [
      { id: 'u', turnId: 't', ts: 1, kind: 'user', text: '用户原话' },
      { id: 'a', turnId: 't', ts: 2, kind: 'assistant', replyPhase: 'final', text: '结论' + '例'.repeat(4000) },
    ], more: false }),
    recentItems: () => [{ id: 'cached', turnId: 't', ts: 2, kind: 'assistant', replyPhase: 'final', text: '缓存' }],
  };
  const api = new Matters(store, 's', hub);
  const result = await api.source('cli:s:t', everywhere);
  expect(result.data.item.prompt).toBe('用户原话');
  expect(result.data.item.reply).toHaveLength(3000);
  expect(result.data.item.reply.startsWith('结论')).toBe(true);
  hub.items = async () => { throw new Error('offline'); };
  expect((await api.source('cli:s:t', everywhere)).text).toContain('缓存');
  const row = store.get('SELECT * FROM cli_agent_turns')!;
  expect(await readMatterTurn(store, undefined, row)).toMatchObject({ prompt: '摘录', reply: '末尾' });
  store.run('UPDATE cli_agent_sessions SET hidden=1');
  await expect(api.source('cli:s:t', everywhere)).rejects.toThrow();
});

it('stops excluding absorbed workspace memories after the absorbing matter page is deleted', async () => {
  const memory = fixture();
  const noteId = memory.unified.createSync({ scope: 'workspace', content: '演练已被收录' }).item.id;
  const { documents: [docId] } = importMatters(store, { projectKey, coveredUntil, pages: [{ ...page, absorbed: [noteId] }] });
  const api = new Matters(store, 's');
  expect((await api.find('已被收录', here)).data.hits.some(hit => hit.id === noteId)).toBe(false);
  store.run("UPDATE memory_documents SET status='deleted' WHERE id=?", docId);
  expect((await api.find('已被收录', here)).data.hits.some(hit => hit.id === noteId)).toBe(true);
});

it('backfills project_key in migration 134 for empty or hand-written matters books', () => {
  fixture();
  store.insert('kb_books', {
    id: 'b-titled', ...store.scope(), slug: 'matters-legacy-repo', title: '事项 · Legacy.Repo', description: '',
    scope: 'workspace', bot_id: null, cover: null, index_document_id: null, status: 'active',
    version: 1, created_at: at, updated_at: at, project_key: null,
  });
  store.insert('kb_books', {
    id: 'b-custom', ...store.scope(), slug: 'matters-custom-key', title: '手写书名', description: '',
    scope: 'workspace', bot_id: null, cover: null, index_document_id: null, status: 'active',
    version: 1, created_at: at, updated_at: at, project_key: null,
  });
  store.run('DELETE FROM schema_migrations WHERE version=134');
  store.close();
  store = new CoreStore(dir, key, null);
  expect(store.get('SELECT project_key FROM kb_books WHERE id=?', 'b-titled')?.project_key).toBe('Legacy.Repo');
  expect(store.get('SELECT project_key FROM kb_books WHERE id=?', 'b-custom')?.project_key).toBe('custom-key');
});
