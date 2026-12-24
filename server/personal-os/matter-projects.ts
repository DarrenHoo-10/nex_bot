import { DAY_MS } from '../../shared/cli-timeline.ts';
import type { LibraryCover } from '../../shared/memory-library.ts';
import { IdentityError } from './identity-provider.ts';
import { pageAnchors } from './memory-library-content.ts';
import { invalidateTaskRecalls } from './recall-schema.ts';
import { dropVectors } from './retrieval-index.ts';
import { hash, id, now, type CoreStore, type Row } from './store.ts';
import { normalizeProjectKey } from './unified-memory.ts';
import { refreshBookLinksTx, slugify, VALID_COVERS, type WikiKnowledgeService } from './wiki-kb.ts';

// Which project a coding session, and so what is learned in it, belongs to. A project is a book of matter pages
// (matters.ts): its key is the name of the repository or a name chosen when the pages were sorted, the book's title is
// the name shown to the user, and two projects can be made one.

/** What belongs to no project. */
export const DAILY = '日常';
const TITLE = '事项 · ';
export const NAME_CHARS = 24;

const segments = (path: string) => path.replace(/^[\\/]{2}\?[\\/]/, '').replace(/\\/g, '/').split('/').filter(Boolean);

function isLooseParts(parts: string[]): boolean {
  const lower = parts.map((part) => part.toLowerCase());
  if (/^[a-z]:$/.test(lower[0] ?? '')) lower.shift();
  const clean = '/' + lower.join('/');
  if (/^\/(?:private\/)?(?:tmp|var\/(?:folders|tmp))(?:\/|$)/.test(clean) || /\/appdata\/local\/temp(?:\/|$)/.test(clean)) return true;
  if (/\/documents\/codex\/\d{4}-\d{2}-\d{2}(?:\/|$)/.test(clean)) return true;
  const home = /^\/(?:(?:users|home)(?:\/[^/]+)?|root|var\/root)(?=\/|$)/.exec(clean)?.[0];
  if (home === undefined) return clean === '/';
  const inside = clean.slice(home.length);
  return !inside || /^\/(?:desktop|documents|downloads)$/.test(inside) || inside.startsWith('/.');
}

/** The repository a linked worktree in a known place belongs to (`<repo>/.claude/worktrees/<name>`, `.nexbot-worktrees/<repo>/<name>`, `.codex/worktrees/<id>/<repo>`). */
function worktreeRepository(parts: string[]) {
  const at = (name: string) => parts.findIndex((part) => part.toLowerCase() === name);
  const claude = parts.findIndex((part, index) => part.toLowerCase() === '.claude' && parts[index + 1]?.toLowerCase() === 'worktrees');
  if (claude > 0 && !isLooseParts(parts.slice(0, claude))) return parts[claude - 1];
  const nexbot = at('.nexbot-worktrees');
  if (nexbot >= 0 && parts[nexbot + 1]) return parts[nexbot + 1];
  const worktrees = parts.findIndex((part, index) => index > 0 && part.toLowerCase() === 'worktrees' && parts[index - 1].toLowerCase() === '.codex');
  if (worktrees > 0 && parts.length > worktrees + 2) return parts[worktrees + 2];
}

/** The name of the folder a session works in, of the repository for a worktree. */
export function projectOf(cwd: unknown): string {
  const parts = segments(String(cwd ?? ''));
  return worktreeRepository(parts) ?? parts.at(-1) ?? '未知项目';
}
/** What the reading progress of the coding sessions is kept by (matter_state). */
export const folderKeyOf = (cwd: unknown) => normalizeProjectKey(projectOf(cwd), { fromPath: true });

/** A folder that says nothing about the project: a home folder, one an app made for a single chat, a temporary one. */
export function looseFolder(path: string): boolean {
  const parts = segments(path);
  if (worktreeRepository(parts)) return false;
  return isLooseParts(parts);
}

function normalizePath(raw: unknown): string {
  let p = String(raw ?? '').trim().replace(/^[\\/]{2}\?[\\/]/, '').replace(/\\/g, '/');
  p = p.replace(/\/+$/g, (_match: string, offset: number) => (offset === 0 || (offset === 2 && /^[A-Za-z]:$/.test(p.slice(0, 2))) ? '/' : ''));
  return p.replace(/^([A-Za-z]):(?=\/|$)/, (_match: string, drive: string) => drive.toLowerCase() + ':');
}

export type ProjectResolver = (cwd: unknown, repoRoot?: unknown, deviceId?: unknown) => string | null;

/** Project of a folder, as things stand now; null when only the content can tell. */
export function projectResolver(store: CoreStore): ProjectResolver {
  const byDevice = new Map<string, string>(), byPath = new Map<string, string>();
  for (const row of store.all('SELECT device_id,cwd,repo_root FROM cli_agent_sessions WHERE repo_root IS NOT NULL ORDER BY last_activity_at')) {
    const path = normalizePath(row.cwd), root = String(row.repo_root);
    if (!path) continue;
    if (row.device_id) byDevice.set(`${row.device_id}\0${path}`, root);
    byPath.set(path, root);
  }
  const aliases = aliasesOf(store);
  return (cwd, repoRoot, deviceId) => {
    const clean = normalizePath(cwd);
    const dev = typeof deviceId === 'string' && deviceId ? deviceId : '';
    const root = repoRoot || (dev ? byDevice.get(`${dev}\0${clean}`) : byPath.get(clean));
    const path = String(root ?? cwd ?? '');
    const key = looseFolder(path) ? null : folderKeyOf(path);
    return key && (aliases.get(key) ?? key);
  };
}

const aliasesOf = (store: CoreStore) => new Map(store.all('SELECT project_key,target FROM matter_aliases').map((row) => [String(row.project_key), String(row.target)]));
export const followAlias = (store: CoreStore, key: string) => String(store.get('SELECT target FROM matter_aliases WHERE project_key=?', key)?.target ?? key);

export const matterBookSlug = (key: string) => slugify('matters-' + key).replace(/-$/, '');
/** For a project whose plain slug another one uses (`Test` and `test`). */
const ownBookSlug = (key: string) => matterBookSlug(key).slice(0, 55) + '-' + hash(key).slice(0, 8);

export interface ProjectBook { id: string; slug: string; key: string; name: string; cover: LibraryCover | null }

/** Every project that has a book. */
export function projectBooks(store: CoreStore): ProjectBook[] {
  return store.all(`SELECT id,slug,title,cover,project_key FROM kb_books WHERE workspace_id=? AND owner_user_id=? AND scope='workspace'
    AND status='active' AND project_key IS NOT NULL ORDER BY created_at,id`, store.workspace, store.owner).map((row) => ({
    id: String(row.id), slug: String(row.slug), key: String(row.project_key), name: projectName(String(row.title)),
    cover: row.cover && VALID_COVERS.has(String(row.cover) as LibraryCover) ? (String(row.cover) as LibraryCover) : null,
  }));
}
/** What a project is shown with: the cover it was given, or else the companion the fewest others have. `travel` and `notes` also stand for the user and for loose things. */
const PALETTE: LibraryCover[] = ['nex', 'tech', 'work', 'read', 'travel', 'notes'];
export function projectCovers(books: ProjectBook[]) {
  const used = new Map<LibraryCover, number>([['travel', 1], ['notes', 1]]), covers = new Map<string, LibraryCover>();
  const take = (key: string, cover: LibraryCover) => { covers.set(key, cover); used.set(cover, (used.get(cover) ?? 0) + 1); };
  for (const { key, cover } of books) if (cover) take(key, cover);
  for (const { key, name, cover } of books) if (!cover && key !== DAILY) {
    take(key, /nex_?bot|nexagent/i.test(name) ? 'nex' : PALETTE.reduce((best, next) => (used.get(next) ?? 0) < (used.get(best) ?? 0) ? next : best));
  }
  return covers;
}
const projectName = (title: string) => title.startsWith(TITLE) ? title.slice(TITLE.length) : title;

export function matterBook(store: CoreStore, key: string) {
  // A book made by hand at the project's address is taken up with its first page.
  return !key ? undefined : store.get(`SELECT id,slug FROM kb_books WHERE workspace_id=? AND owner_user_id=? AND scope='workspace' AND status='active'
    AND (project_key=? OR (project_key IS NULL AND slug=?)) ORDER BY project_key IS NULL,created_at LIMIT 1`, store.workspace, store.owner, key, matterBookSlug(key));
}

export function createMatterBook(kb: WikiKnowledgeService, key: string, name = key, actor?: string) {
  const { store } = kb, plain = matterBookSlug(key);
  return store.transaction(() => {
    const taken = store.get("SELECT 1 FROM kb_books WHERE workspace_id=? AND owner_user_id=? AND status='active' AND slug=?", store.workspace, store.owner, plain);
    const { book } = kb.createBookSync({ slug: taken ? ownBookSlug(key) : plain, title: TITLE + name, ...(actor ? { actor } : {}) });
    store.run('UPDATE kb_books SET project_key=? WHERE id=?', key, book.id);
    const cover = projectCovers(projectBooks(store)).get(key);
    if (cover) store.run('UPDATE kb_books SET cover=? WHERE id=?', cover, book.id);
    return book;
  });
}

/** The owner deleted this project's book: it is not built again. Its page rows outlive a deletion, also one that clears the slug. */
export function matterBookDeleted(store: CoreStore, key: string) {
  return !matterBook(store, key) && !!store.get(`SELECT 1 WHERE EXISTS (SELECT 1 FROM matter_pages WHERE project_key=?)
    OR EXISTS (SELECT 1 FROM kb_books WHERE workspace_id=? AND owner_user_id=? AND scope='workspace' AND status='deleted' AND (project_key=? OR slug=?))`,
    key, store.workspace, store.owner, key, matterBookSlug(key));
}

/** Leaves a deleted book tombstone when removing a project that only had `workspace_memories` notes. */
export function tombstoneMatterBook(store: CoreStore, key: string, name = key) {
  if (!key || key === DAILY || matterBook(store, key) || matterBookDeleted(store, key)) return;
  const ts = now(), bookId = id();
  store.insert('kb_books', {
    id: bookId, ...store.scope(), slug: `deleted-${bookId}`, title: TITLE + name, description: '',
    scope: 'workspace', bot_id: null, cover: null, index_document_id: null, status: 'deleted',
    version: 1, created_at: ts, updated_at: ts, project_key: key,
  });
  store.audit('kb.book.delete', 'kb_book', bookId, { actor: 'owner', pagesDeleted: 0, projectKey: key });
}

export const plainName = (value: string) => value.normalize('NFKC').toLowerCase().replace(/[^\p{L}\p{N}]+/gu, '');

/** The project a name stands for: an existing one by key or by the name shown, else a new key. Null for a name that cannot be used. */
export function namedProject(store: CoreStore, raw: unknown): { key: string; name: string; exists: boolean } | null {
  const name = typeof raw === 'string' ? raw.replace(/\s+/g, ' ').trim() : '';
  if (!name || name.length > NAME_CHARS) return null;
  const wanted = plainName(name);
  if (!wanted) return null;
  if (wanted === DAILY) return { key: DAILY, name: DAILY, exists: true };
  const books = projectBooks(store);
  const book = books.find((entry) => entry.key === name || entry.name === name) ?? books.find((entry) => plainName(entry.name) === wanted || plainName(entry.key) === wanted);
  if (book) return { key: book.key, name: book.name, exists: true };
  const known = normalizeProjectKey(name);
  if (!known) return null;
  const key = followAlias(store, known);
  return { key, name, exists: key !== known };
}

/** The name shown to the user. The key stays, so what is learned later still arrives. */
export function renameProject(kb: WikiKnowledgeService, key: string, raw: string, cover?: LibraryCover) {
  const { store } = kb, book = matterBook(store, key), name = raw.replace(/\s+/g, ' ').trim();
  if (!book) throw new IdentityError(404, '项目不存在或已删除');
  const wanted = plainName(name);
  if (!name || name.length > NAME_CHARS || !wanted) throw new IdentityError(400, `项目名须为 1 到 ${NAME_CHARS} 个字`);
  if (wanted === DAILY) throw new IdentityError(400, `不能改名为「${DAILY}」`);
  if (cover !== undefined && !VALID_COVERS.has(cover)) throw new IdentityError(400, '封面无效');
  const books = projectBooks(store);
  const takenByBook = books.some((entry) => entry.key !== key && plainName(entry.name) === wanted);
  const bookKeys = new Set(books.map((entry) => entry.key));
  const takenByNote = store.all(
    `SELECT DISTINCT project_key FROM workspace_memories WHERE workspace_id=? AND owner_user_id=? AND status='active' AND scope='project' AND project_key IS NOT NULL`,
    store.workspace, store.owner,
  ).some((entry) => {
    const noteKey = String(entry.project_key);
    return noteKey !== key && !bookKeys.has(noteKey) && plainName(noteKey) === wanted;
  });
  if (takenByBook || takenByNote) throw new IdentityError(400, '已有同名项目');
  const row = store.get('SELECT cover,index_document_id AS page FROM kb_books WHERE id=?', book.id)!;
  // The companion it has been shown with stays.
  const kept = row.cover ? undefined : projectCovers(books).get(key);
  kb.updatePageSync({ book: String(book.id), targetKind: 'book', page: String(row.page), bookUpdate: { title: TITLE + name, cover: cover ?? kept } });
}

/** Repositories worked in lately that have no pages yet. */
export function newRepositories(store: CoreStore, at: number) {
  const resolve = projectResolver(store), known = new Set(projectBooks(store).map((book) => book.key));
  const keys = store.all('SELECT device_id,cwd,repo_root FROM cli_agent_sessions WHERE hidden=0 AND last_activity_at>=? ORDER BY last_activity_at DESC', at - 90 * DAY_MS)
    .flatMap((row) => resolve(row.cwd, row.repo_root, row.device_id) ?? []);
  return [...new Set(keys)].filter((key) => !known.has(key) && key !== DAILY && !matterBookDeleted(store, key)).slice(0, 40);
}

/** The book of a project, made when it has none yet. */
export function projectBook(kb: WikiKnowledgeService, key: string, name = key, actor?: string) {
  const book = matterBook(kb.store, key);
  if (book) kb.store.run('UPDATE kb_books SET project_key=? WHERE id=? AND project_key IS NULL', key, book.id);
  return String((book ?? createMatterBook(kb, key, name, actor)).id);
}

/** A page address that is free in the book, also of pages the owner deleted there. */
export function freeSlug(store: CoreStore, book: string, slug: string) {
  let candidate = slug;
  for (let n = 2; store.get('SELECT 1 FROM memory_documents WHERE book_id=? AND page_slug=?', book, candidate); n++) candidate = `${slug.slice(0, 58)}-${n}`;
  return candidate;
}

/**
 * Moves a page to another project. Its text, versions, sources and vectors stay; bookmark and reading position go along.
 * The book it leaves is put away once nothing is left in it.
 */
export function moveMatter(kb: WikiKnowledgeService, documentId: string, key: string, name = key) {
  const { store } = kb;
  return store.transaction(() => {
    const doc = store.get(`SELECT d.id,d.book_id,d.page_slug,d.title,d.scope,c.content FROM memory_documents d JOIN memory_content c ON c.document_id=d.id
      WHERE d.id=? AND d.workspace_id=? AND d.owner_user_id=? AND d.status='active'`, documentId, store.workspace, store.owner);
    const from = doc && projectBooks(store).find((book) => book.id === doc.book_id);
    if (!doc || !from) throw new Error('记忆不存在或已删除');
    if (from.key === key) return from.key;
    const target = projectBook(kb, key, name);
    store.run('UPDATE memory_documents SET book_id=?,page_slug=? WHERE id=?', target, freeSlug(store, target, String(doc.page_slug)), documentId);
    store.run('UPDATE matter_pages SET project_key=? WHERE document_id=?', key, documentId);
    if (!store.get('SELECT 1 FROM matter_pages WHERE document_id=?', documentId)) {
      // A page the owner wrote into the book by hand: version zero keeps all of its lines.
      store.run(`INSERT INTO matter_pages(document_id,project_key,concluded_at,auto_version,updated_at)
        SELECT id,?,updated_at,0,updated_at FROM memory_documents WHERE id=?`, key, documentId);
    }
    moveReading(store, doc, from.id, target);
    store.audit('kb.page.move', 'memory', documentId, { from: from.key, to: key });
    settleBook(store, from);
    store.run('UPDATE kb_books SET updated_at=?,version=version+1 WHERE id=?', now(), target);
    refreshBookLinksTx(store, target);
    return key;
  });
}

function moveReading(store: CoreStore, doc: Row, from: string, to: string) {
  const scope = doc.scope === 'bot' ? 'bot' : 'workspace', content = String(doc.content);
  const before = pageAnchors(from, String(doc.id), scope, content), after = pageAnchors(to, String(doc.id), scope, content);
  const row = store.get('SELECT * FROM library_reading WHERE chapter_id=?', before.chapter);
  if (!row) return;
  // An unread change stays unread: its old revision differs from the present one either way.
  const seen = row.seen_revision === before.revision, block = after.blocks[before.blocks.indexOf(String(row.position_block ?? ''))];
  store.run('DELETE FROM library_reading WHERE chapter_id IN (?,?)', before.chapter, after.chapter);
  store.run('INSERT INTO library_reading(chapter_id,book_id,saved,seen_revision,seen_blocks,position_block,position_offset,opened_at) VALUES(?,?,?,?,?,?,?,?)',
    after.chapter, to, row.saved, seen ? after.revision : row.seen_revision, seen ? JSON.stringify(after.blocks) : null,
    block ?? null, block ? row.position_offset : null, row.opened_at);
}

/** After pages left a book: it goes when only its unwritten first page remains. This is not the owner deleting the project, so it can be built again. */
function settleBook(store: CoreStore, book: ProjectBook) {
  const rest = store.all(`SELECT d.id,d.page_slug='index' AND c.content='# '||b.title AS blank FROM memory_documents d JOIN memory_content c ON c.document_id=d.id
    JOIN kb_books b ON b.id=d.book_id WHERE d.book_id=? AND d.status='active'`, book.id);
  if (rest.some((row) => !row.blank)) {
    store.run('UPDATE kb_books SET updated_at=?,version=version+1 WHERE id=?', now(), book.id);
    refreshBookLinksTx(store, book.id);
    return;
  }
  for (const { id } of rest) {
    store.run("UPDATE memory_documents SET status='deleted',version=version+1,updated_at=? WHERE id=?", now(), id);
    store.run('DELETE FROM memory_search WHERE document_id=?', id);
    dropVectors(store, 'document', String(id));
  }
  invalidateTaskRecalls(store, rest.map(({ id }) => `memory:${id}`));
  store.run('DELETE FROM kb_links WHERE book_id=?', book.id);
  store.run("UPDATE kb_books SET status='deleted',project_key=NULL,slug='retired-'||id,index_document_id=NULL,version=version+1,updated_at=? WHERE id=?", now(), book.id);
  // Pages the owner had deleted here keep their titles from being written again, wherever the matter comes up next.
  store.run("UPDATE matter_pages SET project_key='' WHERE project_key=?", book.key);
}

/** Moves everything a book holds and puts the book away. */
export function emptyBook(kb: WikiKnowledgeService, book: ProjectBook, into: string) {
  const { store } = kb;
  for (const { id } of store.all("SELECT id FROM memory_documents WHERE book_id=? AND status='active' AND page_slug<>'index' ORDER BY created_at,id", book.id)) moveMatter(kb, String(id), into);
  if (store.get("SELECT 1 FROM kb_books WHERE id=? AND status='active'", book.id)) settleBook(store, book);
}

/** Moves active project-scoped `workspace_memories` from `key` to `into` (or workspace scope when `into === DAILY`). */
export function moveProjectNotes(store: CoreStore, key: string, into: string, options?: { before?: number }): string[] {
  if (!key || key === into) return [];
  return store.transaction(() => {
    const before = options?.before;
    const rows = before === undefined
      ? store.all(
          "SELECT id FROM workspace_memories WHERE workspace_id=? AND owner_user_id=? AND status='active' AND scope='project' AND project_key=? ORDER BY created_at,id",
          store.workspace, store.owner, key,
        )
      : store.all(
          "SELECT id FROM workspace_memories WHERE workspace_id=? AND owner_user_id=? AND status='active' AND scope='project' AND project_key=? AND created_at<? ORDER BY created_at,id",
          store.workspace, store.owner, key, before,
        );
    const ids = rows.map((row) => String(row.id));
    if (!ids.length) return [];
    const scope = into === DAILY ? 'workspace' : 'project';
    const nextKey = into === DAILY ? null : into;
    const searchKey = into === DAILY ? '' : into;
    const jsonIds = JSON.stringify(ids);
    store.run(
      'UPDATE workspace_memories SET scope=?,project_key=? WHERE id IN (SELECT value FROM json_each(?))',
      scope, nextKey, jsonIds,
    );
    store.run(
      'UPDATE workspace_memory_search SET project_key=? WHERE memory_id IN (SELECT value FROM json_each(?))',
      searchKey, jsonIds,
    );
    return ids;
  });
}

/** Makes one project of two. What is learned later in the folders of the first goes to the second as well. */
export function mergeProjects(kb: WikiKnowledgeService, key: string, into: string) {
  const { store } = kb;
  return store.transaction(() => {
    if (key === into || key === DAILY) throw new Error('不能并入这个项目');
    const book = projectBooks(store).find((entry) => entry.key === key);
    if (!matterBook(store, into) && into !== DAILY) throw new Error('要并入的项目不存在');
    const name = book?.name ?? key;
    const cover = book?.cover ?? null;
    const documents = book
      ? store.all("SELECT id FROM memory_documents WHERE book_id=? AND status='active' AND page_slug<>'index' ORDER BY created_at,id", book.id)
          .map((row) => String(row.id))
      : [];
    const aliases = store.all('SELECT project_key FROM matter_aliases WHERE target=? ORDER BY project_key', key)
      .map((row) => String(row.project_key));
    if (book) emptyBook(kb, book, into);
    const notes = moveProjectNotes(store, key, into);
    store.run('UPDATE matter_aliases SET target=? WHERE target=?', into, key);
    store.run('DELETE FROM matter_aliases WHERE project_key=?', into);
    store.run('INSERT INTO matter_aliases(project_key,target) VALUES(?,?) ON CONFLICT(project_key) DO UPDATE SET target=excluded.target', key, into);
    store.audit('memory.project.merge', 'memory_project', key, { into, name, cover, documents, notes, aliases });
    return { key, into, name };
  });
}

/** Projects that have been merged into each target key, paired with their previous display name. */
export function mergedInto(store: CoreStore): Map<string, { key: string; name: string }[]> {
  const rows = store.all('SELECT project_key,target FROM matter_aliases ORDER BY project_key');
  const map = new Map<string, { key: string; name: string }[]>();
  for (const row of rows) {
    const key = String(row.project_key), into = String(row.target);
    const audit = store.get(
      `SELECT details_json FROM audit_records WHERE workspace_id=? AND action='memory.project.merge' AND entity_id=? ORDER BY created_at DESC,rowid DESC LIMIT 1`,
      store.workspace, key,
    );
    let name = key;
    if (audit?.details_json) {
      try {
        const parsed = JSON.parse(String(audit.details_json)) as { name?: unknown };
        if (typeof parsed.name === 'string' && parsed.name.trim()) name = parsed.name.trim();
      } catch { /* fallback to key */ }
    }
    const list = map.get(into);
    if (list) list.push({ key, name });
    else map.set(into, [{ key, name }]);
  }
  return map;
}

/** Splits a previously merged project back out, restoring its alias, pages, notes, cover and child aliases when still present. */
export function unmergeProject(kb: WikiKnowledgeService, key: string) {
  const { store } = kb;
  return store.transaction(() => {
    const aliasRow = store.get('SELECT target FROM matter_aliases WHERE project_key=?', key);
    if (!aliasRow) throw new Error('没有可拆开的合并记录');
    const into = String(aliasRow.target);
    store.run('DELETE FROM matter_aliases WHERE project_key=?', key);
    const audit = store.get(
      `SELECT details_json FROM audit_records WHERE workspace_id=? AND action='memory.project.merge' AND entity_id=? ORDER BY created_at DESC,rowid DESC LIMIT 1`,
      store.workspace, key,
    );
    let details: { into?: unknown; name?: unknown; cover?: unknown; documents?: unknown; notes?: unknown; aliases?: unknown } = {};
    if (audit?.details_json) {
      try {
        const parsed = JSON.parse(String(audit.details_json));
        if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) details = parsed;
      } catch { /* ignore malformed details */ }
    }
    const subAliases = Array.isArray(details.aliases)
      ? details.aliases.filter((v): v is string => typeof v === 'string' && !!v && v !== key && v !== into)
      : [];
    for (const child of subAliases) {
      store.run('UPDATE matter_aliases SET target=? WHERE project_key=? AND target=?', key, child, into);
    }
    const rawName = typeof details.name === 'string' ? details.name.replace(/\s+/g, ' ').trim() : '';
    const wanted = plainName(rawName);
    const activeBooks = projectBooks(store);
    const activeBookKeys = new Set(activeBooks.map((book) => book.key));
    const activeNoteKeys = store.all(
      "SELECT DISTINCT project_key FROM workspace_memories WHERE workspace_id=? AND owner_user_id=? AND status='active' AND scope='project' AND project_key IS NOT NULL",
      store.workspace, store.owner,
    ).map((row) => String(row.project_key)).filter((k) => !activeBookKeys.has(k));
    const nameValid = !!rawName && rawName.length <= NAME_CHARS && !!wanted && wanted !== DAILY;
    const nameTaken = nameValid && (
      activeBooks.some((book) => book.key !== key && plainName(book.name) === wanted) ||
      activeNoteKeys.some((noteKey) => noteKey !== key && plainName(noteKey) === wanted)
    );
    const restoreName = nameValid && !nameTaken ? rawName : key;

    const intoBook = matterBook(store, into);
    const hadBook = !!matterBook(store, key);
    const docIds = Array.isArray(details.documents)
      ? details.documents.filter((v): v is string => typeof v === 'string' && !!v)
      : [];
    const restoredDocs: string[] = [];
    for (const docId of docIds) {
      const live = intoBook && store.get(
        "SELECT 1 FROM memory_documents WHERE id=? AND book_id=? AND workspace_id=? AND owner_user_id=? AND status='active' AND page_slug<>'index'",
        docId, intoBook.id, store.workspace, store.owner,
      );
      if (!live) continue;
      moveMatter(kb, docId, key, restoreName);
      restoredDocs.push(docId);
    }
    const rawCover = typeof details.cover === 'string' && VALID_COVERS.has(details.cover as LibraryCover)
      ? (details.cover as LibraryCover) : undefined;
    if (rawCover && restoredDocs.length > 0 && !hadBook) {
      const restoredBook = matterBook(store, key);
      if (restoredBook) store.run('UPDATE kb_books SET cover=? WHERE id=?', rawCover, restoredBook.id);
    }

    const noteIds = Array.isArray(details.notes)
      ? details.notes.filter((v): v is string => typeof v === 'string' && !!v)
      : [];
    const restoredNotes: string[] = [];
    if (noteIds.length) {
      const liveNotes = into === DAILY
        ? store.all(
            `SELECT id FROM workspace_memories WHERE id IN (SELECT value FROM json_each(?))
             AND workspace_id=? AND owner_user_id=? AND status='active' AND scope='workspace' AND project_key IS NULL`,
            JSON.stringify(noteIds), store.workspace, store.owner,
          )
        : store.all(
            `SELECT id FROM workspace_memories WHERE id IN (SELECT value FROM json_each(?))
             AND workspace_id=? AND owner_user_id=? AND status='active' AND scope='project' AND project_key=?`,
            JSON.stringify(noteIds), store.workspace, store.owner, into,
          );
      const moveIds = liveNotes.map((row) => String(row.id));
      if (moveIds.length) {
        const jsonIds = JSON.stringify(moveIds);
        store.run(
          "UPDATE workspace_memories SET scope='project',project_key=? WHERE id IN (SELECT value FROM json_each(?))",
          key, jsonIds,
        );
        store.run(
          'UPDATE workspace_memory_search SET project_key=? WHERE memory_id IN (SELECT value FROM json_each(?))',
          key, jsonIds,
        );
        restoredNotes.push(...moveIds);
      }
    }
    store.audit('memory.project.unmerge', 'memory_project', key, { from: into, documents: restoredDocs, notes: restoredNotes });
    return { key, from: into, documents: restoredDocs, notes: restoredNotes };
  });
}
