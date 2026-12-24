import { shanghaiDate } from '../../shared/cli-timeline.ts';
import { withoutWikiMarkup } from '../../shared/library-content.ts';
import type { LibraryCover, LibrarySearchHit, MemoryDetail, MemoryEntry, MemoryFeed, MemoryLine, MemoryOrigin, MemoryProject } from '../../shared/memory-library.ts';
import { looksSecret } from '../../shared/secrets.ts';
import type { CoreContent } from './core-memory.ts';
import { IdentityError } from './identity-provider.ts';
import { appendSection, identity, ownerEdits, SECTIONS } from './matter-builder.ts';
import {
  DAILY, followAlias, freeSlug, matterBook, matterBookDeleted, mergedInto, mergeProjects, moveMatter, NAME_CHARS, namedProject, plainName, projectBook, projectBooks, projectCovers, renameProject, tombstoneMatterBook, unmergeProject,
} from './matter-projects.ts';
import { matterPages, writeMatter, type SavedMatter } from './matters.ts';
import { anchor, coverFor, documentBlocks, identify, pageAnchors, type BookInput } from './memory-library-content.ts';
import { libraryQuote, type LibraryMaterial } from './memory-library.ts';
import { isPermissionMemory } from './memory-scope.ts';
import type { MemoryModule } from './memory.ts';
import { hash, now, text, type CoreStore, type Row } from './store.ts';
import { normalizeProjectKey } from './unified-memory.ts';
import { slugify, VALID_COVERS } from './wiki-kb.ts';

// Everything NexBot remembers as one list, whatever keeps it:
//   document:<id>          a matter page (matters.ts), or a decision document of the former extraction
//   memory:<id>            what an assistant remembered (assistant_memories)
//   note:<id>              what an agent wrote down with `nex memory` (workspace_memories)
//   core:<bot>#<hash>      a line about the user in the core memory, shared or of one assistant
//   core:<bot>:<…>         a line of its topic index that points at nothing
// Documents written by the owner are not memories; the shelf has them (memory-bookshelf.ts).

const ME = 'me';
/** The folder of a repository can be called `me` too. */
const wireKey = (key: string) => key === ME ? '@me' : key;
const projectKey = (wire: string) => wire === '@me' ? ME : wire;
const PAGE_CHARS = 3000, LINE_CHARS = 120, TITLE_CHARS = 40;

const plain = (value: string) => withoutWikiMarkup(value).replace(/\*\*|`/g, '').replace(/\s+/g, ' ').trim();
const clip = (value: string, max: number) => value.length > max ? value.slice(0, max - 1) + '…' : value;
/** A title out of a sentence: up to its first stop when that fits. */
function headline(value: string) {
  if (value.length <= TITLE_CHARS) return value;
  const stop = value.slice(0, TITLE_CHARS).search(/[，。；！？,;!?](?!.*[，。；！？,;!?])/);
  return stop >= 6 ? value.slice(0, stop) : clip(value, TITLE_CHARS);
}
const firstLine = (value: string) => plain(value.split('\n').find((line) => line.trim() && !/^#{1,6}\s/.test(line)) ?? value);
const same = (a: string, b: string) => plainName(a) === plainName(b);

interface Entry extends MemoryEntry {
  /** Everything the search looks through. */
  body: string;
  matter?: SavedMatter;
  material?: LibraryMaterial;
  note?: Row;
  /** The chapter the bookmark is kept by. */
  chapter: string;
  /** Not in any book, so the search of the books does not see it. */
  loose?: boolean;
}

export interface MemoryInventory { materials: LibraryMaterial[]; books: BookInput[] }

export function memoryEntries({ store, core }: MemoryModule, { materials }: MemoryInventory): Entry[] {
  const entries: Entry[] = [], pages = matterPages(store);
  const saved = new Set(store.all('SELECT chapter_id FROM library_reading WHERE saved=1').map((row) => String(row.chapter_id)));
  const add = (entry: Omit<Entry, 'saved'>) => entries.push({ ...entry, saved: saved.has(entry.chapter) });

  for (const page of pages) {
    const title = plain(page.title), conclusion = plain(page.conclusion);
    add({
      id: 'document:' + page.id, project: wireKey(page.projectKey), title, conclusion: same(title, conclusion) ? '' : conclusion, open: plain(page.open), updatedAt: page.concludedAt,
      scope: 'workspace', assistants: [], can: ['fix', 'move', 'delete'], body: [page.aliases.join(' '), page.body].join('\n'), matter: page,
      chapter: pageAnchors(page.bookId, page.id, 'workspace', '').chapter,
    });
  }

  const named = new Map(projectBooks(store).map((book) => [plainName(book.name), book.key]));
  /** `NexBot · 通知`: assistants name the project a topic is about in front of its title. */
  const project = (title: string) => {
    const match = /^([^。！？\n]{2,60}?)(?:\s+[·|｜/]\s+|：\s*|:(?![/:\d])\s*)\S/u.exec(title.trim());
    return match ? named.get(plainName(match[1])) : undefined;
  };
  const special = new Set(store.all('SELECT topic_id FROM assistant_topics WHERE special IS NOT NULL').map((row) => 'memory:' + row.topic_id));
  for (const material of materials) {
    const { item, evidence, aboutUser, projectDecision } = material;
    if (material.profile) {
      // Each line about the user is a memory of its own.
      for (const line of core.read(material.botId ? 'bot' : 'workspace', material.botId).content.about) {
        add({
          id: aboutId(material.botId, line), project: ME, title: plain(line), conclusion: '', open: '', updatedAt: item.updatedAt,
          scope: item.scope, assistants: item.assistants, can: ['fix', 'delete'], body: line, material, chapter: aboutId(material.botId, line), loose: true,
        });
      }
      continue;
    }
    if (item.kind === 'document' && !projectDecision) continue;
    const mine = aboutUser || (evidence.length > 0 && evidence.every((part) => part.aboutUser));
    const title = plain(item.title.replace(/^NexAgent 决定\s*·\s*/, '')), first = clip(firstLine(item.preview ?? item.content), LINE_CHARS);
    add({
      id: item.id, project: mine ? ME : wireKey((projectDecision ? named.get(plainName(title)) : project(item.title)) ?? DAILY),
      title: item.scope === 'restricted' && !title ? '受限内容' : title, conclusion: same(title, first) ? '' : first, open: '', updatedAt: item.updatedAt,
      scope: item.scope, assistants: item.assistants, material,
      // A topic is written from its facts again and again; an answer to it would not last.
      can: projectDecision || special.has(item.id) ? [] : item.kind === 'topic' ? ['delete'] : ['fix', 'delete'],
      body: [item.content, ...evidence.map((part) => part.item.content)].join('\n'), chapter: anchor('chapter', item.id),
    });
  }

  const absorbed = new Set(pages.flatMap((page) => page.absorbed));
  for (const note of store.all(`SELECT * FROM workspace_memories WHERE workspace_id=? AND owner_user_id=? AND status='active' AND scope IN ('workspace','project')`, store.workspace, store.owner)) {
    if (absorbed.has(String(note.id))) continue;
    const content = String(note.content), first = clip(firstLine(content), LINE_CHARS), title = plain(String(note.title)) || headline(first), id = 'note:' + note.id;
    add({
      id, project: note.project_key ? wireKey(String(note.project_key)) : DAILY,
      title, conclusion: same(title, first) || first.startsWith(title.replace(/…$/, '')) && content.length <= title.length + 1 ? '' : first, open: '', updatedAt: Number(note.updated_at),
      scope: note.sensitivity === 'restricted' ? 'restricted' : 'workspace', assistants: [], can: ['fix', 'move', 'delete'], body: content, note, chapter: id, loose: true,
    });
  }
  return entries.sort((a, b) => b.updatedAt - a.updatedAt || a.id.localeCompare(b.id));
}

const aboutId = (botId: string, line: string) => `core:${botId}#${hash(line).slice(0, 24)}`;
const wire = ({ id, project, title, conclusion, open, updatedAt, saved, scope, assistants, can }: Entry): MemoryEntry =>
  ({ id, project, title, conclusion, open, updatedAt, saved, scope, assistants, can });

export function memoryFeed(memory: MemoryModule, inventory: MemoryInventory): MemoryFeed {
  const { store } = memory, items = memoryEntries(memory, inventory).map(wire), books = new Map(projectBooks(store).map((book) => [book.key, book]));
  const covers = projectCovers([...books.values()]), counts = new Map<string, number>([[ME, 0]]);
  const mergedMap = mergedInto(store);
  const mergedFor = (internalKey: string) => {
    const list = mergedMap.get(internalKey);
    return list?.length ? { merged: list.map((entry) => ({ key: wireKey(entry.key), name: entry.name })) } : {};
  };
  for (const { project } of items) counts.set(project, (counts.get(project) ?? 0) + 1);
  // The items are newest first, so the projects come in the order they were last heard of.
  const projects = [...counts].map(([key, count]): MemoryProject => {
    if (key === ME) return { key, kind: 'me', name: '关于我', cover: 'me', count };
    if (key === DAILY) return { key, kind: 'daily', name: DAILY, cover: 'notes', count, ...mergedFor(DAILY) };
    const own = projectKey(key), book = books.get(own), name = book?.name ?? own;
    return { key, kind: 'project', name, cover: covers.get(own) ?? coverFor(name, hash(own)), count, ...mergedFor(own) };
  });
  const last = projects.findIndex(({ kind }) => kind === 'daily');
  if (last >= 0) projects.push(...projects.splice(last, 1));
  const enabled = !!memory.personal.globalSettings().enabled;
  return { enabled, revision: anchor(enabled, projects, items), projects, items };
}

function find(entries: Entry[], id: unknown) {
  const entry = entries.find((item) => item.id === id);
  if (!entry) throw new IdentityError(404, '记忆不存在或已删除');
  return entry;
}

const TAGS: Record<string, string> = { 用户定: '你定的', 用户同意: '你同意的', 查明: '查明', 实现: '实现', 推测: '推测', '建议，用户未定': '建议', 记录: '' };
const TAIL = new RegExp(`\\s*[（(]\\s*(?:性质[：:]\\s*)?(${Object.keys(TAGS).join('|')})?[，,、·\\s]*(?:(\\d{2})-(\\d{2}))?\\s*[）)]\\s*$`);
const EDIT_SUFFIX = new RegExp(`(?:\\s*\\[T\\d+(?:[,，\\s]+T\\d+)*\\]|\\s*[（(]\\s*(?:(?:性质[：:]\\s*)?(?:${Object.keys(TAGS).join('|')})(?:[，,、·\\s]+\\d{2}-\\d{2})?|\\d{2}-\\d{2})\\s*[）)])\\s*$`);
/** The same tag in the middle of running text, also cut off at its end. */
const MARKS = new RegExp(`[（(](?:${Object.keys(TAGS).join('|')})(?: \\d{2}-\\d{2})?(?:[）)]|…?$)|[（(]\\d{2}-\\d{2}[）)]`, 'g');
function stripLineMeta(raw: string): string {
  let value = raw.trim();
  while (EDIT_SUFFIX.test(value)) value = value.replace(EDIT_SUFFIX, '').trimEnd();
  return value;
}

/** Formats a matter page body as clean editable text without trailing tag/date/turn metadata. */
export function editableMatter(body: string): string {
  const sections: { title: string | null; lines: string[] }[] = [];
  let structured = true;
  for (const raw of body.split(/\r?\n/)) {
    const trimmed = raw.trim();
    if (!trimmed) continue;
    const heading = /^#{1,3}\s+(.+)$/.exec(trimmed);
    const bullet = /^[-*]\s+(.+)$/.exec(trimmed);
    if (heading) {
      sections.push({ title: plain(heading[1]), lines: [] });
    } else if (bullet) {
      if (!sections.length) sections.push({ title: null, lines: [] });
      const item = stripLineMeta(bullet[1]);
      if (item) sections.at(-1)!.lines.push(`- ${item}`);
    } else {
      structured = false;
      break;
    }
  }
  if (!structured) {
    return body.split(/\r?\n/).map((raw) => {
      const bullet = /^(\s*[-*]\s+)(.+)$/.exec(raw);
      if (!bullet) return raw;
      const item = stripLineMeta(bullet[2]);
      return item ? `${bullet[1]}${item}` : '';
    }).join('\n').trim();
  }
  const nonEmpty = sections.filter((section) => section.lines.length > 0);
  if (!nonEmpty.length) return body.trim();
  if (nonEmpty.length === 1 && (nonEmpty[0].title === null || nonEmpty[0].title === '已定的')) {
    return nonEmpty[0].lines.join('\n');
  }
  return nonEmpty.map((section) => [
    ...(section.title ? [`## ${section.title}`] : []),
    ...section.lines,
  ].join('\n')).join('\n\n');
}
function memoryLine(raw: string): MemoryLine {
  const match = TAIL.exec(raw), tag = match?.[1], date = match?.[2] ? `${Number(match[2])}/${Number(match[3])}` : '';
  if (!match || (!tag && !date)) return { text: plain(raw), label: '', mine: false };
  const mine = tag === '用户定' || tag === '用户同意', name = tag ? TAGS[tag] : '';
  return { text: plain(raw.slice(0, match.index)), label: mine ? name : [name, date].filter(Boolean).join(' '), mine };
}

/** A page as the builder writes it: headings with one line for each fact. Undefined when it holds anything else. */
function pageSections(body: string) {
  const sections: MemoryDetail['sections'] = [];
  for (const raw of body.split(/\r?\n/)) {
    if (!raw.trim()) continue;
    const heading = /^#{1,3}\s+(.+)$/.exec(raw.trim()), line = /^[-*]\s+(.+)$/.exec(raw.trim());
    if (heading) sections.push({ title: plain(heading[1]), lines: [] });
    else if (line) {
      if (!sections.length) sections.push({ title: '要点', lines: [] });
      sections.at(-1)!.lines.push(memoryLine(line[1]));
    } else return;
  }
  return sections.filter((section) => section.lines.length);
}

function rawBulletLine(body: string): string | undefined {
  let found: string | undefined;
  for (const raw of body.split(/\r?\n/)) {
    const trimmed = raw.trim();
    if (!trimmed || /^#{1,3}\s+/.test(trimmed)) continue;
    const match = /^[-*]\s+(.+)$/.exec(trimmed);
    if (!match || found !== undefined) return undefined;
    found = match[1];
  }
  if (!found) return undefined;
  const tail = TAIL.exec(found), tag = tail?.[1], date = tail?.[2];
  return tail && (tag || date) ? found.slice(0, tail.index).trim() : found.trim();
}

/** True only when a matter page holds a single bullet fact whose text is what the title/conclusion were derived from. */
function singleLineMatter(page: SavedMatter): { line: MemoryLine; raw: string } | undefined {
  const sections = pageSections(page.body), lines = sections?.flatMap((section) => section.lines);
  if (!lines || lines.length !== 1) return undefined;
  const line = lines[0], title = plain(page.title), conclusion = plain(page.conclusion);
  if (!title || !conclusion) return undefined;
  if (!same(title, headline(line.text)) || !same(conclusion, clip(line.text, LINE_CHARS))) return undefined;
  return { line, raw: rawBulletLine(page.body) ?? line.text };
}

function sessionOrigins(store: CoreStore, refs: { ref: string; at: number }[]): MemoryOrigin[] {
  const latest = new Map<string, number>();
  for (const { ref, at } of refs) {
    // cli:<device>:<engine>:<session>:<turn>
    const key = ref.startsWith('cli:') ? ref.split(':').slice(1, 4).join(':') : '';
    if (key) latest.set(key, Math.max(latest.get(key) ?? 0, at));
  }
  const sessions = store.all('SELECT key,title FROM cli_agent_sessions WHERE hidden=0 AND key IN (SELECT value FROM json_each(?))', JSON.stringify([...latest.keys()]));
  return sessions.map((row) => ({ title: plain(String(row.title ?? '')) || '编程会话', at: latest.get(String(row.key))!, sessionKey: String(row.key) }))
    .sort((a, b) => b.at - a.at).slice(0, 8);
}

export function memoryDetail(memory: MemoryModule, inventory: MemoryInventory, id: unknown): MemoryDetail {
  const { store } = memory, entry = find(memoryEntries(memory, inventory), id), { matter, material, note } = entry;
  const detail: MemoryDetail = { ...wire(entry), sections: [], blocks: [], origins: [] };
  const content = matter?.body ?? note?.content ?? (entry.chapter.startsWith('core:') ? '' : material?.item.content) ?? '';
  const sections = matter && pageSections(String(content)), lines = sections?.flatMap((section) => section.lines) ?? [];
  const said = (value: string) => [entry.title, entry.conclusion].some((shown) => shown && same(shown, value));
  if (sections) detail.sections = lines.length === 1 && said(lines[0].text) ? [] : sections;
  else if (!said(plain(String(content)))) detail.blocks = identify(entry.chapter, documentBlocks(String(content), []));
  if (entry.can.includes('fix')) {
    const single = matter ? singleLineMatter(matter) : undefined;
    if (single) detail.editableText = single.raw;
    else if (matter) detail.editableText = editableMatter(matter.body);
    else if (note) detail.editableText = String(note.content);
    else if (entry.id.startsWith('memory:') && material) detail.editableText = material.item.content;
    else if (entry.id.startsWith('core:')) detail.editableText = entry.id.includes('#') ? entry.body : material?.item.content;
  }
  if (matter) detail.origins = sessionOrigins(store, matter.turns);
  else if (note) detail.origins = sessionOrigins(store, [{ ref: 'cli:' + note.source_ref + ':', at: Number(note.created_at) }]);
  else if (material && !entry.chapter.startsWith('core:') && material.contributor && !material.documentId) {
    detail.origins = (material.evidence.length ? material.evidence : [material]).slice(0, 8)
      .map((part) => ({ title: clip(plain(libraryQuote(memory, part) ?? part.contributor ?? ''), 80), at: part.item.updatedAt }));
  }
  const documentId = matter?.id ?? material?.documentId;
  if (documentId) {
    for (const book of inventory.books) {
      const chapter = book.chapters.find((part) => part.documentId === documentId);
      if (chapter) detail.page = { bookId: book.id, chapterId: chapter.id, documentId };
    }
  }
  if (matter) {
    // Reading it here counts as reading the page: a bookmark is only reported again after the next change.
    const { chapter, revision, blocks } = pageAnchors(matter.bookId, matter.id, 'workspace', matter.body);
    store.run('UPDATE library_reading SET seen_revision=?,seen_blocks=? WHERE chapter_id=? AND seen_revision IS NOT ?', revision, JSON.stringify(blocks), chapter, revision);
  }
  return detail;
}

/** The hits of the books with the memory each is in, and the memories that are in no book. */
export function memoryHits(memory: MemoryModule, inventory: MemoryInventory, query: string, hits: LibrarySearchHit[]): LibrarySearchHit[] {
  const entries = memoryEntries(memory, inventory), ids = new Set(entries.map((entry) => entry.id));
  const needle = query.toLowerCase(), words = needle.split(/[\s\p{P}]+/u).filter(Boolean);
  const matches = (value: string) => { const lower = value.toLowerCase(); return lower.includes(needle) ? 2 : words.length && words.every((word) => lower.includes(word)) ? 1 : 0; };
  const chapters = new Map(inventory.books.flatMap((book) => book.chapters.map((chapter) => [chapter.id, chapter] as const)));
  const matters = new Set(projectBooks(memory.store).map((book) => book.id));
  const seen = new Set<string>();
  const found = hits.flatMap((hit) => {
    const chapter = hit.chapterId ? chapters.get(hit.chapterId) : undefined;
    // The index page of a project's matter book is never a user document.
    if (chapter?.isIndex && hit.bookId && matters.has(hit.bookId)) return [];
    const material = chapter?.material, id = hit.itemId ?? material?.item.id;
    const line = material?.profile ? entries.find((entry) => entry.material === material && matches(entry.body)) : undefined;
    const memoryId = line?.id ?? (id && ids.has(id) ? id : undefined);
    if (memoryId) {
      seen.add(memoryId);
      return [{ ...hit, memoryId, snippet: hit.snippet.replace(MARKS, '') }];
    }
    if ((hit.bookId && matters.has(hit.bookId)) || material?.profile || (material && (material.item.kind !== 'document' || material.projectDecision)) || hit.itemId) return [];
    return [hit];
  });
  const loose = entries.flatMap((entry) => {
    const rank = entry.loose && !seen.has(entry.id) ? matches(entry.title + '\n' + entry.body) : 0;
    if (!rank) return [];
    const body = plain(entry.body), at = Math.max(0, body.toLowerCase().indexOf(rank === 2 ? needle : words[0]) - 24);
    return [{ rank, hit: { title: entry.title, snippet: (at ? '…' : '') + clip(body.slice(at), 180), memoryId: entry.id } }];
  }).sort((a, b) => b.rank - a.rank).slice(0, 30);
  return [...found, ...loose.map(({ hit }) => hit)];
}

function checked(value: unknown) {
  const raw = text(value, PAGE_CHARS).trim();
  if (!plain(raw)) throw new IdentityError(400, '请写一句话');
  if (looksSecret(raw)) throw new IdentityError(400, '可能含密码或密钥，没有保存');
  if (raw.split('\n').some(isPermissionMemory)) throw new IdentityError(400, '权限请在设置里改，没有保存');
  return raw;
}
const stripListPrefix = (line: string) => line.replace(/^\s*(?:[-*]|\d+[.)、])\s+/, '').trim();
const cleanLines = (raw: string) => raw.split('\n').map(stripListPrefix).filter((line) => plain(line));
const factLines = (items: string[]) => items.map((line) => `- ${line}（用户定 ${shanghaiDate(now()).slice(5)}）`);

/** What the owner does to a memory. Undefined for a path that is none of these. */
export async function writeMemory(memory: MemoryModule, inventory: () => MemoryInventory, path: string, body: Record<string, unknown>): Promise<Record<string, unknown> | undefined> {
  const { store, kb } = memory;
  const entry = () => find(memoryEntries(memory, inventory()), body.id);
  switch (path) {
    case 'memory-add': {
      const raw = checked(body.text);
      return { ok: true, id: body.project === ME ? addAbout(memory, raw) : addPage(memory, raw, target(store, body.project ?? DAILY).key) };
    }
    case 'memory-fix': {
      const found = entry(), raw = checked(body.text);
      if (!found.can.includes('fix')) throw new IdentityError(400, '这条记忆不能直接改');
      if (found.matter) fixPage(memory, found.matter, raw, body.replace === true);
      else if (found.note) await memory.unified.update({ id: String(found.note.id), content: raw, expectedVersion: Number(found.note.version), actor: 'owner', syncEmbed: false });
      else if (found.id.startsWith('memory:')) {
        const { title, content } = found.material!.item, line = raw.replace(/\s*\n\s*/g, ' ');
        // A title that only repeats the first words would keep saying the old thing.
        memory.personal.correctAsOwner(found.id, content.startsWith(title) ? headline(plain(line)) : title, line);
      }
      else return { ok: true, id: changeCore(memory, found, raw.replace(/\s+/g, ' ')) };
      return { ok: true, id: found.id };
    }
    case 'memory-move': {
      const found = entry();
      if (!found.can.includes('move')) throw new IdentityError(400, '这条记忆不能换项目');
      const place = movePlace(store, body);
      if (found.matter) moveMatter(kb, found.matter.id, place.key, place.name);
      else {
        store.transaction(() => {
          if (place.key !== DAILY && !matterBook(store, place.key)) projectBook(kb, place.key, place.name);
          memory.unified.moveSync(String(found.note!.id), place.key === DAILY ? null : place.key);
        });
      }
      return { ok: true, project: wireKey(place.key) };
    }
    case 'memory-save': {
      if (typeof body.saved !== 'boolean') throw new IdentityError(400, '收藏状态无效');
      const { chapter, matter } = entry(), page = matter && pageAnchors(matter.bookId, matter.id, 'workspace', matter.body);
      store.run(`INSERT INTO library_reading(chapter_id,book_id,saved,seen_revision,seen_blocks) VALUES(?,?,?,?,?)
        ON CONFLICT(chapter_id) DO UPDATE SET saved=excluded.saved,seen_revision=COALESCE(excluded.seen_revision,seen_revision),seen_blocks=COALESCE(excluded.seen_blocks,seen_blocks)`,
        chapter, matter?.bookId ?? 'memory', Number(body.saved), page?.revision ?? null, page ? JSON.stringify(page.blocks) : null);
      return { ok: true };
    }
    case 'memory-done': {
      const { matter } = entry();
      if (!matter) throw new IdentityError(400, '这条记忆没有未完成的事');
      store.run("UPDATE matter_pages SET open='',ongoing=0,updated_at=? WHERE document_id=?", now(), matter.id);
      return { ok: true };
    }
    case 'memory-delete': {
      const found = entry();
      if (!found.can.includes('delete')) throw new IdentityError(400, '这条记忆不能删除');
      if (found.matter) kb.deleteTarget(found.matter.bookId, found.matter.id, undefined, 'owner', undefined, 'book');
      else if (found.note) memory.unified.delete(String(found.note.id), undefined, 'owner');
      else if (found.id.startsWith('memory:')) memory.personal.withdrawAsOwner(found.id);
      else changeCore(memory, found, null);
      return { ok: true };
    }
    case 'project-update': {
      const { key, name } = project(memory, inventory(), body.key);
      if (body.cover !== undefined && (typeof body.cover !== 'string' || !VALID_COVERS.has(body.cover as LibraryCover))) {
        throw new IdentityError(400, '封面无效');
      }
      store.transaction(() => {
        projectBook(kb, key, name);
        renameProject(kb, key, body.name === undefined ? name : text(body.name, 100), body.cover as LibraryCover | undefined);
      });
      return { ok: true };
    }
    case 'project-merge': {
      const from = project(memory, inventory(), body.key), into = target(store, body.into);
      store.transaction(() => {
        if (into.key !== DAILY) projectBook(kb, into.key, into.name);
        mergeProjects(kb, from.key, into.key);
      });
      return { ok: true };
    }
    case 'project-unmerge': {
      const raw = text(body.key, 100);
      if (raw === ME) throw new IdentityError(404, '没有可拆开的合并记录');
      const key = projectKey(raw);
      try {
        unmergeProject(kb, key);
      } catch (error) {
        if (error instanceof IdentityError) throw error;
        if (error instanceof Error && error.message === '没有可拆开的合并记录') throw new IdentityError(404, error.message);
        throw error;
      }
      return { ok: true, key: wireKey(key) };
    }
    case 'project-delete': {
      const { key, name } = project(memory, inventory(), body.key), book = matterBook(store, key);
      store.transaction(() => {
        for (const note of store.all("SELECT id FROM workspace_memories WHERE workspace_id=? AND owner_user_id=? AND status='active' AND scope='project' AND project_key=?", store.workspace, store.owner, key)) {
          memory.unified.delete(String(note.id), undefined, 'owner');
        }
        if (book) kb.deleteTarget(String(book.id), undefined, undefined, 'owner', undefined, 'book');
        else if (key !== DAILY) tombstoneMatterBook(store, key, name);
      });
      return { ok: true };
    }
  }
}

/** An existing project by its key, or `日常`. */
function target(store: CoreStore, value: unknown) {
  const raw = text(value, 100);
  if (raw === ME) throw new IdentityError(400, '不能放进「关于我」');
  const key = projectKey(raw);
  if (key !== DAILY && matterBookDeleted(store, key)) throw new IdentityError(404, '项目已删除');
  const book = projectBooks(store).find((item) => item.key === key);
  if (key !== DAILY && !book && !store.get("SELECT 1 FROM workspace_memories WHERE project_key=? AND status='active' AND workspace_id=? AND owner_user_id=?", key, store.workspace, store.owner)) throw new IdentityError(404, '项目不存在');
  return { key, name: book?.name ?? key };
}

/** Resolves the destination of `memory-move`, allowing `{ project, name }` to restore a project retired when its last item moved out. */
function movePlace(store: CoreStore, body: Record<string, unknown>) {
  if (body.name === undefined) return target(store, body.project);
  if (body.project === undefined) return named(store, body.name);
  const raw = text(body.project, 100);
  if (raw === ME) throw new IdentityError(400, '不能放进「关于我」');
  const key = projectKey(raw);
  if (key === DAILY) return { key: DAILY, name: DAILY };
  if (matterBookDeleted(store, key)) throw new IdentityError(404, '项目已删除');
  const books = projectBooks(store), book = books.find((item) => item.key === key);
  if (book) return { key, name: book.name };
  if (store.get("SELECT 1 FROM workspace_memories WHERE project_key=? AND status='active' AND workspace_id=? AND owner_user_id=?", key, store.workspace, store.owner)) {
    return { key, name: key };
  }
  if (followAlias(store, key) !== key) throw new IdentityError(404, '项目不存在');
  if (normalizeProjectKey(key, { fromPath: true }) !== key) throw new IdentityError(400, '项目标识无效');
  checked(key);
  const cleanName = typeof body.name === 'string' ? body.name.replace(/\s+/g, ' ').trim() : '';
  const wanted = plainName(cleanName);
  if (!cleanName || cleanName.length > NAME_CHARS || !wanted || wanted === DAILY) {
    throw new IdentityError(400, `项目名须为 1 到 ${NAME_CHARS} 个字`);
  }
  checked(cleanName);
  const bookKeys = new Set(books.map((item) => item.key));
  const taken = books.some((item) => item.key !== key && plainName(item.name) === wanted) || store.all(
    "SELECT DISTINCT project_key FROM workspace_memories WHERE workspace_id=? AND owner_user_id=? AND status='active' AND scope='project' AND project_key IS NOT NULL",
    store.workspace, store.owner,
  ).some((row) => {
    const noteKey = String(row.project_key);
    return noteKey !== key && !bookKeys.has(noteKey) && plainName(noteKey) === wanted;
  });
  if (taken) throw new IdentityError(409, '已有同名项目');
  return { key, name: cleanName };
}
function named(store: CoreStore, value: unknown) {
  const place = namedProject(store, value);
  if (!place) throw new IdentityError(400, `项目名须为 1 到 ${NAME_CHARS} 个字`);
  checked(place.name);
  // The owner may start a deleted project again; the name then gets a key of its own.
  return matterBookDeleted(store, place.key) ? { ...place, key: `${place.key.slice(0, 50)}-${hash(place.key + now()).slice(0, 8)}` } : place;
}
function project(memory: MemoryModule, inventory: MemoryInventory, value: unknown) {
  const found = memoryFeed(memory, inventory).projects.find((item) => item.key === value && item.kind === 'project');
  if (!found) throw new IdentityError(404, '项目不存在');
  return { key: projectKey(found.key), name: found.name };
}

function addPage({ store, kb }: MemoryModule, raw: string, key: string) {
  const items = cleanLines(raw);
  if (!items.length) throw new IdentityError(400, '请写一句话');
  const first = plain(items[0]), title = headline(first), lines = factLines(items);
  const body = ['## 已定的', ...lines].join('\n');
  if (!title || body.length > PAGE_CHARS) throw new IdentityError(400, title ? '内容太长，请写成资料' : '请写一句话');
  return store.transaction(() => {
    const book = projectBook(kb, key), at = now();
    // The lines are the owner's: automatic upkeep adds to them and never changes them.
    return 'document:' + writeMatter(kb, key, book, {
      slug: freeSlug(store, book, slugify(title)), title, aliases: [], conclusion: clip(first, LINE_CHARS), open: '', ongoing: false, concludedAt: at, body, turns: [], absorbed: [],
    }, undefined, { kept: lines.map(identity) }, 'owner');
  });
}

function pruneEmptySections(bodyLines: string[]): string[] {
  const out: string[] = [];
  for (let i = 0; i < bodyLines.length; i++) {
    const line = bodyLines[i];
    if (/^#{1,3}\s+/.test(line.trim())) {
      let hasContent = false;
      for (let j = i + 1; j < bodyLines.length; j++) {
        const next = bodyLines[j].trim();
        if (!next) continue;
        if (/^#{1,3}\s+/.test(next)) break;
        hasContent = true;
        break;
      }
      if (!hasContent) continue;
    }
    if (!line.trim() && (!out.length || !out.at(-1)?.trim())) continue;
    out.push(line);
  }
  while (out.length && !out.at(-1)?.trim()) out.pop();
  return out;
}

function fixPage({ store, kb }: MemoryModule, page: SavedMatter, raw: string, replace = false) {
  return store.transaction(() => {
    const at = now(), dateTag = shanghaiDate(at).slice(5);
    const { kept, deleted } = ownerEdits(store, page);
    const single = !!singleLineMatter(page);
    const oldConclusion = plain(page.conclusion);
    const origLines = page.body.split(/\r?\n/);

    if (single) {
      const items = cleanLines(raw);
      if (!items.length) throw new IdentityError(400, '请写一句话');
      const first = plain(items[0]), lines = items.map((line) => `- ${line}（用户定 ${dateTag}）`);
      // The memory is this one sentence: the old wording goes.
      for (const line of origLines) if (line.trim()) { deleted.add(identity(line)); kept.delete(identity(line)); }
      const body = ['## 已定的', ...lines];
      for (const line of body) { kept.add(identity(line)); deleted.delete(identity(line)); }
      if (body.join('\n').length > PAGE_CHARS) throw new IdentityError(400, '这条记忆太长了，请在编辑里精简');
      writeMatter(kb, page.projectKey, page.bookId, {
        ...page, title: headline(first), conclusion: clip(first, LINE_CHARS), concludedAt: at, body: body.join('\n'),
      }, page, { ...page.edits, kept: [...kept], deleted: [...deleted], fixedAt: at }, 'owner');
      return;
    }

    const origHeadings = new Set<string>();
    const oldFacts: { line: string; id: string }[] = [];
    const oldByKey = new Map<string, { line: string; id: string }>();
    for (const line of origLines) {
      const trimmed = line.trim();
      if (!trimmed) continue;
      const heading = /^#{1,3}\s+(.+)$/.exec(trimmed);
      if (heading) {
        const title = plain(heading[1]);
        if (title) origHeadings.add(title);
        continue;
      }
      if (/^#{1,6}\s+/.test(trimmed)) continue;
      const idKey = identity(line);
      const record = { line, id: idKey };
      oldFacts.push(record);
      if (!oldByKey.has(idKey)) oldByKey.set(idKey, record);
      const bullet = /^[-*]\s+(.+)$/.exec(trimmed);
      const normalizedKey = identity('- ' + (bullet ? bullet[1] : trimmed));
      if (!oldByKey.has(normalizedKey)) oldByKey.set(normalizedKey, record);
    }

    if (replace) {
      const defaultSection = origHeadings.size === 1 ? [...origHeadings][0] : '已定的';
      const sections: { title: string; lines: string[] }[] = [];
      const sectionByTitle = new Map<string, { title: string; lines: string[] }>();
      const getSection = (title: string) => {
        let sec = sectionByTitle.get(title);
        if (!sec) {
          sec = { title, lines: [] };
          sections.push(sec);
          sectionByTitle.set(title, sec);
        }
        return sec;
      };
      let currentSection: { title: string; lines: string[] } | undefined;
      const retainedOldIds = new Set<string>();
      const seenNewKeys = new Set<string>();
      const changedLines: string[] = [];
      const remainingLines: string[] = [];

      for (const line of raw.split(/\r?\n/)) {
        const trimmed = line.trim();
        if (!trimmed) continue;
        const heading = /^#{1,3}\s+(.+)$/.exec(trimmed);
        if (heading) {
          const title = plain(heading[1]);
          const valid = title && (origHeadings.has(title) || SECTIONS.includes(title)) ? title : defaultSection;
          currentSection = getSection(valid);
          continue;
        }
        const item = stripLineMeta(stripListPrefix(trimmed));
        if (!plain(item)) continue;
        const candidateKey = identity('- ' + item);
        if (seenNewKeys.has(candidateKey)) continue;
        seenNewKeys.add(candidateKey);
        const sec = currentSection ?? getSection(defaultSection);
        const matched = oldByKey.get(candidateKey);
        if (matched) {
          sec.lines.push(matched.line);
          remainingLines.push(matched.line);
          retainedOldIds.add(matched.id);
          deleted.delete(matched.id);
        } else {
          const formatted = `- ${item}（用户定 ${dateTag}）`;
          sec.lines.push(formatted);
          remainingLines.push(formatted);
          kept.add(identity(formatted));
          deleted.delete(identity(formatted));
          changedLines.push(item);
        }
      }

      const nonEmpty = sections.filter((section) => section.lines.length > 0);
      if (!nonEmpty.length) throw new IdentityError(400, '请写一句话');
      for (const section of nonEmpty) deleted.delete(identity('## ' + section.title));

      const removedLines: string[] = [];
      for (const oldFact of oldFacts) {
        if (!retainedOldIds.has(oldFact.id)) {
          deleted.add(oldFact.id);
          kept.delete(oldFact.id);
          removedLines.push(oldFact.line);
        }
      }

      const nextBody = nonEmpty.map((section) => ['## ' + section.title, ...section.lines].join('\n')).join('\n\n');
      if (nextBody.length > PAGE_CHARS) throw new IdentityError(400, '这条记忆太长了，请在编辑里精简');

      let nextConclusion = page.conclusion;
      if (changedLines.length) {
        nextConclusion = clip(plain(changedLines[0]), LINE_CHARS);
      } else if (removedLines.length) {
        const stillPresent = remainingLines.some((line) => {
          const lineText = plain(stripLineMeta(stripListPrefix(line)));
          return (oldConclusion && (same(lineText, oldConclusion) || same(clip(lineText, LINE_CHARS), oldConclusion))) ||
            identity(line) === identity('- ' + oldConclusion);
        });
        if (!stillPresent) {
          const fallback = clip(plain(stripLineMeta(stripListPrefix(remainingLines[0]))), LINE_CHARS);
          if (fallback) nextConclusion = fallback;
        }
      }

      let nextOpen = page.open;
      let nextOngoing = page.ongoing;
      if (page.open) {
        const openPlain = plain(page.open);
        if (
          deleted.has(identity('- ' + openPlain)) ||
          removedLines.some((line) => same(plain(stripLineMeta(stripListPrefix(line))), openPlain))
        ) {
          nextOpen = '';
          nextOngoing = false;
        }
      }

      writeMatter(kb, page.projectKey, page.bookId, {
        ...page, conclusion: nextConclusion, open: nextOpen, ongoing: nextOngoing, concludedAt: at, body: nextBody,
      }, page, { ...page.edits, kept: [...kept], deleted: [...deleted], fixedAt: at }, 'owner');
      return;
    }

    const items = cleanLines(raw);
    if (!items.length) throw new IdentityError(400, '请写一句话');
    const first = plain(items[0]), lines = items.map((line) => `- ${line}（用户定 ${dateTag}）`);
    const keptBody: string[] = [];
    for (const line of origLines) {
      const trimmed = line.trim();
      if (trimmed && !/^#{1,6}\s+/.test(trimmed) && oldConclusion) {
        const lineText = plain(stripLineMeta(stripListPrefix(trimmed)));
        if (same(lineText, oldConclusion) || same(clip(lineText, LINE_CHARS), oldConclusion) || identity(line) === identity('- ' + oldConclusion)) {
          deleted.add(identity(line));
          kept.delete(identity(line));
          continue;
        }
      }
      keptBody.push(line);
    }
    appendSection(keptBody, '已定的', lines);
    const body = pruneEmptySections(keptBody);
    for (const line of ['## 已定的', ...lines]) { kept.add(identity(line)); deleted.delete(identity(line)); }
    if (body.join('\n').length > PAGE_CHARS) throw new IdentityError(400, '这条记忆太长了，请在编辑里精简');
    writeMatter(kb, page.projectKey, page.bookId, {
      ...page, conclusion: clip(first, LINE_CHARS), concludedAt: at, body: body.join('\n'),
    }, page, { ...page.edits, kept: [...kept], deleted: [...deleted], fixedAt: at }, 'owner');
  });
}

function addAbout({ core }: MemoryModule, raw: string) {
  const line = raw.replace(/\s+/g, ' ').trim(), { content, version } = core.read('workspace');
  if (!content.about.includes(line)) core.replace('workspace', '', { ...content, about: [...content.about, line] }, version);
  return aboutId('', line);
}

/** Rewrites one line of the core memory, or takes it out. */
function changeCore({ core }: MemoryModule, entry: Entry, line: string | null) {
  const botId = entry.material!.botId, scope = botId ? 'bot' : 'workspace', { content, version } = core.read(scope, botId);
  let next: CoreContent, id = entry.id;
  if (entry.id.includes('#')) {
    const at = content.about.findIndex((item) => aboutId(botId, item) === entry.id);
    if (at < 0) throw new IdentityError(409, '内容已变化，请刷新后重试');
    const clean = line === null ? null : line.replace(/\s+/g, ' ').trim();
    next = { ...content, about: clean === null ? content.about.toSpliced(at, 1) : [...new Set(content.about.with(at, clean))] };
    if (clean !== null) id = aboutId(botId, clean);
  } else {
    const at = content.topics.findIndex((item) => !item.ref && item.title === entry.material!.item.title && item.line === entry.material!.item.content);
    if (at < 0) throw new IdentityError(409, '内容已变化，请刷新后重试');
    next = { ...content, topics: line === null ? content.topics.toSpliced(at, 1) : content.topics.with(at, { ...content.topics[at], line }) };
  }
  core.replace(scope, botId, next, version);
  return id;
}
