import { pageResolver, withoutWikiMarkup } from "../../shared/library-content.ts";
import type {
  LibraryBook, LibraryBookSummary, LibraryChapter, LibraryChapterSummary,
  LibraryCover, LibrarySearchHit, LibrarySource, LibraryWikiLink, MemoryLibrarySnapshot, MemoryShelf,
} from "../../shared/memory-library.ts";
import { residentCandidates } from "./topic-access.ts";
import { looksSecret } from "../../shared/secrets.ts";
import { sensitivityOf } from "./memory-scope.ts";
import type { InsightSource } from "./knowledge-insights.ts";
import { safeResidentTitle } from "./reminder-priority.ts";
import { IdentityError } from "./identity-provider.ts";
import { memoryDetail, memoryFeed, memoryHits, writeMemory } from "./memory-feed.ts";
import { projectBooks } from "./matter-projects.ts";
import { libraryMaterials, libraryQuote, type LibraryMaterial } from "./memory-library.ts";
import { anchor, arrangeLibrary, blockText, chapterRevision, identify, type BookInput, type ChapterInput } from "./memory-library-content.ts";
import { LibraryComposer, libraryPassages, librarySettings } from "./memory-library-compose.ts";
import type { MemoryModule } from "./memory.ts";
import { now, text, type CoreStore, type Row } from "./store.ts";

function renderChapter(
  store: CoreStore,
  input: ChapterInput,
  reading: Row | undefined,
  { initialized, composeEnabled }: ReturnType<typeof librarySettings>,
  linkLookup: Map<string, { bookId: string; bookSlug: string; chapterId: string; pageSlug: string; title: string }>,
): LibraryChapter {
  const { id, title, material, sources } = input;
  const blocks = identify(id, composeEnabled ? libraryPassages(store, input) : input.paragraphs);
  // An editorial rewrite, a changed footnote or a different font must not light a new ribbon.
  const revision = chapterRevision(input);
  const unread = initialized && reading?.seen_revision !== revision;
  const previous = new Set<string>(unread ? JSON.parse(String(reading?.seen_blocks ?? "[]")) : []);
  const changed = unread ? blocks.filter(block => block.kind !== "heading" && !previous.has(block.id)) : [];
  if (unread && !changed.length && blocks.length) changed.push(blocks[0]);
  const contributors = [...new Set(sources.flatMap(s => s.contributor ? [s.contributor] : []))];

  let outLinks: LibraryWikiLink[] | undefined;
  let backLinks: LibraryWikiLink[] | undefined;
  if (input.documentId && material.wiki) {
    const outRows = store.all("SELECT to_document_id, link_text FROM kb_links WHERE from_document_id=?", input.documentId);
    const resolvedOut = outRows.flatMap(r => {
      const target = linkLookup.get(String(r.to_document_id));
      return target ? [{ ...target, linkText: String(r.link_text || target.title) }] : [];
    });
    if (resolvedOut.length) outLinks = resolvedOut;
    const backRows = store.all("SELECT from_document_id, link_text FROM kb_links WHERE to_document_id=?", input.documentId);
    const resolvedBack = backRows.flatMap(r => {
      const sourceMeta = linkLookup.get(String(r.from_document_id));
      return sourceMeta ? [{ ...sourceMeta, linkText: String(r.link_text || sourceMeta.title) }] : [];
    });
    if (resolvedBack.length) backLinks = resolvedBack;
  }

  return {
    id,
    title,
    revision,
    updatedAt: material.item.updatedAt,
    contributors,
    saved: !!reading?.saved,
    unread,
    blocks,
    changedBlockIds: changed.map(block => block.id),
    ...(input.documentId ? { documentId: input.documentId } : {}),
    ...(input.pageSlug ? { pageSlug: input.pageSlug } : {}),
    ...(input.version !== undefined ? { version: input.version } : {}),
    ...(input.summary ? { summary: input.summary } : {}),
    ...(input.isIndex ? { isIndex: true } : {}),
    ...(input.rawContent !== undefined ? { rawContent: input.rawContent } : {}),
    ...(outLinks ? { outLinks } : {}),
    ...(backLinks ? { backLinks } : {}),
  };
}

function buildLinkLookup(allBooks: BookInput[]) {
  const map = new Map<string, { bookId: string; bookSlug: string; chapterId: string; pageSlug: string; title: string }>();
  for (const book of allBooks) {
    for (const ch of book.chapters) {
      if (!ch.documentId) continue;
      map.set(ch.documentId, {
        bookId: book.id,
        bookSlug: book.bookSlug ?? book.id,
        chapterId: ch.id,
        pageSlug: ch.pageSlug ?? ch.id,
        title: ch.title,
      });
    }
  }
  return map;
}

function renderBook(
  store: CoreStore,
  input: BookInput,
  readings: Map<string, Row>,
  settings: ReturnType<typeof librarySettings>,
  linkLookup: Map<string, { bookId: string; bookSlug: string; chapterId: string; pageSlug: string; title: string }>,
) {
  const { id, title, cover, scope } = input;
  const sources = new Map<string, LibrarySource>();
  const docs = new Set<string>(), memories = new Set<string>();
  let openedAt = -1, position: LibraryBook["position"];
  const chapters = input.chapters.map(c => {
    for (const source of c.sources) {
      if (!sources.has(source.id)) sources.set(source.id, source);
      if (c.material.item.kind === "document") docs.add(c.material.item.id); else memories.add(source.id);
    }
    const reading = readings.get(c.id);
    const chapter = renderChapter(store, c, reading, settings, linkLookup);
    if (reading?.position_block && Number(reading.opened_at) > openedAt) {
      const block = chapter.blocks.find(b => b.id === reading.position_block);
      openedAt = Number(reading.opened_at);
      position = { chapterId: c.id, blockId: block?.id ?? chapter.blocks[0]?.id ?? "", offset: block ? Number(reading.position_offset) : 0 };
    }
    return chapter;
  });
  const revision = anchor(id, title, input.chapters.map(c => c.fingerprint), chapters.map(c => c.blocks.map(b => [b.id, b.sourceIds])), [...sources.values()]);
  const citations = new Set([...chapters.flatMap(ch => ch.blocks.flatMap(block => block.sourceIds)), ...sources.keys()]);
  const book: LibraryBook = {
    id,
    title,
    cover,
    scope,
    revision,
    chapters,
    position,
    updatedAt: chapters.reduce((last, ch) => Math.max(last, ch.updatedAt), 0),
    memoryCount: memories.size,
    documentCount: docs.size,
    sourceIds: [...citations],
    related: [],
    ...(input.bookSlug ? { bookSlug: input.bookSlug } : {}),
    ...(input.wikiBook ? { wikiBook: true } : {}),
    ...(input.editable ? { editable: true } : {}),
  };
  return { book, sources, input };
}

type Rendered = ReturnType<typeof renderBook>;
function summary({ book, input }: Rendered, matters: Set<string>): LibraryBookSummary {
  const document = !matters.has(input.id) && input.chapters.every(({ material }) => material.item.kind === "document" && !material.projectDecision);
  const first = document && book.chapters.length === 1 ? book.chapters[0].blocks.filter(block => block.kind !== "heading").map(blockText).join(" ") : "";
  const chapters: LibraryChapterSummary[] = book.chapters.map(({ id, title, updatedAt, revision, saved, unread, contributors, documentId, pageSlug, version, summary: sum, isIndex }) =>
    ({
      id,
      title,
      updatedAt,
      revision,
      saved,
      unread,
      contributors,
      ...(documentId ? { documentId } : {}),
      ...(pageSlug ? { pageSlug } : {}),
      ...(version !== undefined ? { version } : {}),
      ...(sum ? { summary: sum } : {}),
      ...(isIndex ? { isIndex: true } : {}),
    }));
  return {
    id: book.id,
    title: book.title,
    cover: book.cover,
    scope: book.scope,
    revision: book.revision,
    updatedAt: book.updatedAt,
    position: book.position,
    chapters,
    ...(book.bookSlug ? { bookSlug: book.bookSlug } : {}),
    ...(book.wikiBook ? { wikiBook: true } : {}),
    ...(book.editable ? { editable: true } : {}),
    kind: document ? "document" : "memory",
    ...(first ? { preview: withoutWikiMarkup(first).replace(/\*\*|`/g, "").replace(/\s+/g, " ").trim().slice(0, 120) } : {}),
  };
}

function related(current: Rendered, all: BookInput[]) {
  if (current.book.scope === "restricted") return [];
  const content = current.book.chapters.flatMap(c => c.blocks.map(blockText)).join("\n");
  return all.flatMap(book => {
    if (book.id === current.book.id || book.boundary !== current.input.boundary || book.title.length < 2) return [];
    if (!content.includes(`《${book.title}》`)) return [];
    const target = book.chapters.find(ch => content.includes(`${book.title}》${ch.title}`)) ?? book.chapters[0];
    return [{ bookId: book.id, chapterId: target.id, title: book.title }];
  }).slice(0, 5);
}

function sourcesFor(memory: MemoryModule, view: Rendered) {
  const originals = new Map<string, LibraryMaterial>();
  if (view.book.scope !== "restricted") for (const { material } of view.input.chapters) {
    for (const m of material.evidence.length ? material.evidence : [material]) {
      if (m.item.origin === "user") originals.set(anchor("source", m.item.id, ""), m);
    }
  }
  return view.book.sourceIds.map(id => {
    const source = view.sources.get(id)!;
    const original = originals.get(source.id);
    return original ? { ...source, quote: libraryQuote(memory, original) } : source;
  });
}

function search(query: string, books: Rendered[], pending: LibraryMaterial[], semanticIds: string[] = []) {
  const direct: LibrarySearchHit[] = [], partial: LibrarySearchHit[] = [];
  const needle = query.toLowerCase(), words = needle.split(/[\s\p{P}]+/u).filter(Boolean);
  const extra = new Map<string, LibrarySearchHit>(), matched = new Set<string>();
  const rank = (fields: string[]) => {
    const lower = fields.map(value => value.toLowerCase());
    const has = (term: string) => lower.some(value => value.includes(term));
    if (has(needle)) return direct;
    if (words.length && words.every(has)) return partial;
  };
  const matches = (value: string, exact: boolean) => exact ? value.toLowerCase().includes(needle)
    : words.some(word => value.toLowerCase().includes(word));
  const snippet = (value: string) => {
    const lower = value.toLowerCase();
    const start = lower.indexOf(needle);
    const offset = start >= 0 ? start : words.map(word => lower.indexOf(word)).find(i => i >= 0) ?? 0;
    const pos = Math.max(0, offset - 24);
    return (pos ? "…" : "") + value.slice(pos, pos + 180) + (value.length > pos + 180 ? "…" : "");
  };
  for (const { book, input } of books) {
    const resolve = pageResolver(book.chapters);
    const clean = (s: string) => withoutWikiMarkup(s, resolve).replace(/\*\*|`/g, "");
    book.chapters.forEach((chapter, index) => {
      const target = { bookId: book.id, chapterId: chapter.id, title: book.title + " · " + chapter.title };
      const blocks = chapter.blocks.map(block =>
        block.kind === "code" || block.kind === "template" ? blockText(block) : clean(blockText(block)),
      );
      const sources = input.chapters[index].sources.map(source => ({
        id: source.id, content: clean(source.content), title: source.title, contributor: source.contributor ?? "",
      }));
      const group = rank([book.title, chapter.title, ...blocks, ...sources.flatMap(s => [s.content, s.title, s.contributor])]);
      const doc = input.chapters[index].material.documentId;
      const first = blocks[chapter.blocks.findIndex(b => b.kind !== "heading")] ?? blocks[0] ?? chapter.title;
      if (!group) {
        if (doc && semanticIds.includes(doc) && !extra.has(doc)) extra.set(doc, { ...target, snippet: snippet(first) });
        return;
      }
      if (doc) matched.add(doc);
      const has = (value: string) => matches(value, group === direct);
      const i = blocks.findIndex(has);
      if (i >= 0) group.push({ ...target, blockId: chapter.blocks[i].id, snippet: snippet(blocks[i]) });
      else {
        const source = !has(book.title) && !has(chapter.title) && sources.find(s => [s.content, s.title, s.contributor].some(has));
        group.push(source ? { ...target, sourceId: source.id, snippet: snippet(source.content) } : { ...target, snippet: snippet(first) });
      }
    });
  }
  for (const m of pending) {
    const parts = [m, ...m.evidence];
    const texts = parts.map(part => withoutWikiMarkup(part.item.content));
    const group = rank([...texts, ...parts.flatMap(part => [part.item.title, part.contributor ?? ""])]);
    if (group) group.push({ itemId: m.item.id, title: m.item.title, snippet: snippet(texts.find(s => matches(s, group === direct)) ?? texts[0]) });
  }
  const hits = [...direct, ...partial];
  for (const id of new Set(semanticIds)) {
    const hit = extra.get(id);
    if (hit && !matched.has(id)) hits.push(hit);
  }
  return { hits };
}

async function semanticDocuments(memory: MemoryModule, query: string) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 3000);
  try {
    const result = await Promise.race([
      memory.kb.search(query, undefined, 10, controller.signal, "all").catch(() => undefined),
      new Promise<undefined>(resolve => controller.signal.addEventListener("abort", () => resolve(undefined), { once: true })),
    ]);
    return result?.vector ? result.hits.map(hit => hit.documentId) : [];
  } catch {
    return [];
  } finally {
    clearTimeout(timer);
  }
}

const stale = () => new IdentityError(409, "文档已变化，请刷新后重试");
function initializeReading(store: CoreStore, shelf: MemoryShelf, views: Rendered[], revision: unknown) {
  if (!shelf.needsBaseline) return;
  if (revision !== shelf.revision) throw stale();
  for (const { book } of views) for (const chapter of book.chapters) {
    store.run(`INSERT INTO library_reading(chapter_id,book_id,seen_revision,seen_blocks) VALUES(?,?,?,?)
      ON CONFLICT(chapter_id) DO UPDATE SET seen_revision=excluded.seen_revision,seen_blocks=excluded.seen_blocks`,
      chapter.id, book.id, chapter.revision, JSON.stringify(chapter.blocks.map(b => b.id)));
  }
  store.run("UPDATE library_settings SET initialized=1 WHERE id=1");
}

function recordReading(store: CoreStore, book: LibraryBook, body: Record<string, unknown>) {
  const chapter = book.chapters.find(c => c.id === body.chapterId);
  if (!chapter || chapter.revision !== body.revision) throw stale();
  const { saved, seen, position } = body;
  if ((saved !== undefined && typeof saved !== "boolean") || (seen !== undefined && seen !== true) ||
      (position === undefined && saved === undefined && !seen)) throw new IdentityError(400, "阅读状态无效");
  store.run(`INSERT INTO library_reading(chapter_id,book_id) VALUES(?,?) ON CONFLICT(chapter_id) DO UPDATE SET book_id=excluded.book_id`, chapter.id, book.id);
  if (saved !== undefined) store.run("UPDATE library_reading SET saved=? WHERE chapter_id=?", saved ? 1 : 0, chapter.id);
  if (seen) store.run("UPDATE library_reading SET seen_revision=?,seen_blocks=? WHERE chapter_id=?", chapter.revision, JSON.stringify(chapter.blocks.map(b => b.id)), chapter.id);
  if (position !== undefined) {
    const p = position as { blockId?: unknown; offset?: unknown } | null;
    if (!p || typeof p.blockId !== "string" || typeof p.offset !== "number" || !Number.isFinite(p.offset) || p.offset < 0 || p.offset > 1) throw new IdentityError(400, "阅读位置无效");
    if (!chapter.blocks.some(b => b.id === p.blockId)) throw stale();
    store.run("UPDATE library_reading SET position_block=?,position_offset=?,opened_at=? WHERE chapter_id=?", p.blockId, p.offset, now(), chapter.id);
  }
}

function inventory(memory: MemoryModule) {
  const materials = libraryMaterials(memory);
  return { materials, ...arrangeLibrary(materials) };
}

export class MemoryBookshelf {
  readonly composer: LibraryComposer;
  private cached?: { changes: number; version: Row["data_version"]; data: WeakRef<ReturnType<typeof inventory>> };
  constructor(readonly memory: MemoryModule) { this.composer = new LibraryComposer(memory, () => this.inventory()); }

  /** Only topics explicitly pinned by the user and still visible to both the shelf and the selected assistant.
   * No profile text, generated summaries or private topic titles are used as preferences. */
  private pinnedMaterials(botId: string): LibraryMaterial[] {
    const { store, personal } = this.memory;
    if (!botId || !personal.globalSettings().enabled ||
        !store.get("SELECT 1 FROM assistant_topics WHERE owner='user' AND resident=1 AND special IS NULL AND sensitivity='normal'") ||
        !store.get("SELECT 1 FROM bots WHERE id=? AND status='active' AND workspace_id=? AND owner_user_id=?", botId, store.workspace, store.owner) ||
        !personal.enabled(botId)) return [];
    const readable = new Set(residentCandidates(store, botId).map(topic => "memory:" + topic.id));
    if (!readable.size) return [];
    return this.inventory().materials.filter(({ item }) =>
      item.kind === "topic" && item.scope === "workspace" && readable.has(item.id) && safeResidentTitle(item.title));
  }

  reminderTopics(botId: string): string[] {
    return this.pinnedMaterials(botId).map(m => m.item.title);
  }

  /** Resolve source excerpts from the live shelf. Never retrieve raw messages, generated reading drafts or other workspaces. */
  insightSources(botId: string, useTopics: boolean): InsightSource[] {
    const { store, personal } = this.memory;
    if (!personal.globalSettings().enabled || !librarySettings(store).initialized ||
        !store.get("SELECT 1 FROM bots WHERE id=? AND status='active' AND workspace_id=? AND owner_user_id=?",
          botId, store.workspace, store.owner) || !personal.enabled(botId)) return [];
    const safe = (value: string) => !looksSecret(value) && !value.includes("{{secret:") && sensitivityOf(null, value) === "normal";
    const sources: InsightSource[] = [];
    if (useTopics) {
      for (const { item, version, profile } of this.pinnedMaterials(botId)) {
        if (profile || !safe(item.content)) continue;
        sources.push({ id: item.id, title: item.title, text: item.content, updatedAt: item.updatedAt,
          revision: String(version), topic: true, seen: true, saved: false });
      }
    }
    const reading = new Map(store.all("SELECT chapter_id, saved, seen_revision FROM library_reading")
      .map(row => [String(row.chapter_id), row]));
    const links = new Map<string, Set<string>>();
    for (const link of store.all("SELECT from_document_id, to_document_id FROM kb_links WHERE kind='ref'")) {
      const from = String(link.from_document_id);
      const targets = links.get(from) ?? new Set<string>();
      targets.add(String(link.to_document_id));
      links.set(from, targets);
    }
    for (const book of this.inventory().books) {
      if (book.scope !== "workspace" || !safe(book.title)) continue;
      for (const chapter of book.chapters) {
        const { item, documentId, projectDecision } = chapter.material;
        if (item.kind !== "document" || item.scope !== "workspace" || !documentId || projectDecision || chapter.isIndex ||
            !safe(chapter.title) || !safe(item.title)) continue;
        const text = chapter.sources[0]?.content;
        if (!text || !safe(text)) continue;
        const state = reading.get(chapter.id);
        const revision = chapterRevision(chapter);
        sources.push({ id: chapter.id, bookId: book.id, documentId, revision, text, updatedAt: item.updatedAt,
          title: book.title === chapter.title ? book.title : book.title + " · " + chapter.title,
          saved: !!state?.saved && !!state.seen_revision, seen: state?.seen_revision === revision,
          links: links.get(documentId) });
      }
    }
    return sources;
  }

  /** Reuse the reader's visibility, baseline and semantic revision. Never read generated drafts for notifications. */
  savedChanges() {
    const { store, personal } = this.memory;
    if (!personal.globalSettings().enabled || !librarySettings(store).initialized) return [];
    const saved = new Map(store.all("SELECT chapter_id,seen_revision FROM library_reading WHERE saved=1 AND seen_revision IS NOT NULL")
      .map(row => [String(row.chapter_id), String(row.seen_revision)]));
    if (!saved.size) return [];
    return this.inventory().books.flatMap(book => book.chapters.flatMap(chapter => {
      const item = chapter.material.item;
      if (!saved.has(chapter.id) || item.scope !== "workspace" || chapter.material.projectDecision) return [];
      const revision = chapterRevision(chapter);
      if (saved.get(chapter.id) === revision) return [];
      return [{ id: chapter.id, revision, title: book.title + " · " + chapter.title, updatedAt: item.updatedAt }];
    }));
  }

  private inventory() {
    // Type-ahead can reuse a verified inventory only while neither this connection nor another one has written.
    const { store } = this.memory;
    const changes = store.contentChanges, version = store.get("PRAGMA data_version")!.data_version;
    if (this.cached?.changes === changes && this.cached.version === version) {
      const data = this.cached.data.deref();
      if (data) return data;
    }
    const data = inventory(this.memory);
    this.cached = { changes, version, data: new WeakRef(data) };
    return data;
  }

  async handleWrite(method: string, path: string, body: Record<string, unknown>): Promise<Record<string, unknown> | undefined> {
    if (method !== "POST") return undefined;
    if (path === "delete-memory") {
      if (typeof body.id !== "string" || !body.id.startsWith("memory:")) throw new IdentityError(400, "自动记忆标识无效");
      this.memory.personal.withdrawAsOwner(body.id);
      this.cached = undefined;
      return { ok: true };
    }
    const memory = await writeMemory(this.memory, () => this.inventory(), path, body);
    if (memory) {
      this.cached = undefined;
      return memory;
    }
    if (path === "create-book") {
      const created = await this.memory.kb.createBook({
        title: text(body.title, 200),
        ...(typeof body.slug === "string" ? { slug: body.slug } : {}),
        ...(typeof body.description === "string" ? { description: body.description } : {}),
        ...(typeof body.cover === "string" ? { cover: body.cover as LibraryCover } : {}),
        ...(typeof body.indexContent === "string" ? { indexContent: body.indexContent } : {}),
        actor: "owner",
      });
      this.cached = undefined;
      return { ok: true, bookId: created.book.id, slug: created.book.slug, warnings: created.warnings };
    }
    if (path === "update-book") {
      if ((body.title !== undefined && typeof body.title !== "string") ||
          (body.content !== undefined && typeof body.content !== "string") ||
          (body.expectedVersion !== undefined && !Number.isSafeInteger(body.expectedVersion))) {
        throw new IdentityError(400, "知识库参数无效");
      }
      const book = text(body.book, 200);
      const updated = await this.memory.kb.updateBook({
        book, title: body.title, content: body.content, cover: body.cover as LibraryCover | undefined,
        expectedVersion: body.expectedVersion as number | undefined,
      });
      this.cached = undefined;
      return { ok: true, bookId: book, documentId: updated.page.id, version: updated.page.version, warnings: updated.warnings };
    }
    if (path === "create-page") {
      const targetKind = body.targetKind === "book" || body.targetKind === "legacy_doc" ? body.targetKind : undefined;
      const created = await this.memory.kb.createPage({
        book: text(body.book, 200),
        ...(targetKind ? { targetKind } : {}),
        autoCreateBook: false,
        title: text(body.title, 200),
        content: text(body.content, 50_000),
        ...(typeof body.slug === "string" ? { slug: body.slug } : {}),
        ...(typeof body.summary === "string" ? { summary: body.summary } : {}),
        ...(typeof body.isIndex === "boolean" ? { isIndex: body.isIndex } : {}),
        ...(typeof body.order === "number" ? { order: body.order } : {}),
        actor: "owner",
      });
      this.cached = undefined;
      const shelfBook = this.inventory().books.find((b) => b.id === created.book.id);
      const chapterId = shelfBook?.chapters.find((c) => c.documentId === created.page.id)?.id;
      return {
        ok: true,
        bookId: created.book.id,
        documentId: created.page.id,
        ...(chapterId ? { chapterId } : {}),
        pageSlug: created.page.slug,
        version: created.page.version,
        warnings: created.warnings,
      };
    }
    if (path === "update-page") {
      const targetKind = body.targetKind === "book" || body.targetKind === "legacy_doc" ? body.targetKind : undefined;
      const updated = await this.memory.kb.updatePage({
        book: text(body.book, 200),
        ...(targetKind ? { targetKind } : {}),
        ...(typeof body.page === "string" ? { page: body.page } : {}),
        ...(typeof body.title === "string" ? { title: body.title } : {}),
        ...(typeof body.content === "string" ? { content: body.content } : {}),
        ...(typeof body.summary === "string" ? { summary: body.summary } : {}),
        ...(typeof body.order === "number" ? { order: body.order } : {}),
        ...(typeof body.expectedVersion === "number" ? { expectedVersion: body.expectedVersion } : {}),
        actor: "owner",
      });
      this.cached = undefined;
      return { ok: true, documentId: updated.page.id, version: updated.page.version, warnings: updated.warnings };
    }
    if (path === "delete") {
      const targetKind = body.targetKind === "book" || body.targetKind === "legacy_doc" ? body.targetKind : undefined;
      const deleted = this.memory.kb.deleteTarget(
        text(body.book, 200),
        typeof body.page === "string" ? body.page : undefined,
        typeof body.expectedVersion === "number" ? body.expectedVersion : undefined,
        "owner",
        undefined,
        targetKind,
      );
      this.cached = undefined;
      return { ok: true, kind: deleted.kind, count: deleted.count, bookDeleted: deleted.bookDeleted };
    }
    return undefined;
  }

  handle(method: string, path: string, params: URLSearchParams, body: Record<string, unknown>) {
    const { store, personal } = this.memory;
    if (method === "POST" && path === "options") {
      if (typeof body.composeEnabled !== "boolean") throw new IdentityError(400, "整理选项无效");
      this.composer.configure(body.composeEnabled);
      return { ok: true };
    }
    if (method === "GET" && path === "collected") {
      const matters = new Set(store.all("SELECT document_id FROM matter_pages").map(row => String(row.document_id)));
      const collected = this.inventory().materials.filter(({ item, documentId }) =>
        item.kind === "topic" || item.kind === "fact" || item.kind === "experience" || (documentId && matters.has(documentId)));
      const items = collected.slice(0, 3).map(({ item, contributor }) => ({
        id: item.id, title: item.scope === "restricted" ? "受限内容" : item.title,
        source: item.kind === "document" ? "编程会话" : contributor!, updatedAt: item.updatedAt,
      }));
      return { total: collected.length, items };
    }
    if (method === "GET" && path === "toc") {
      const bookRef = params.get("book") ?? params.get("bookId") ?? "";
      if (!bookRef.trim()) throw new IdentityError(400, "缺少知识库标识");
      return this.memory.kb.toc(bookRef);
    }
    if (method === "GET" && path === "memories") return memoryFeed(this.memory, this.inventory());
    if (method === "GET" && path === "memory") return memoryDetail(this.memory, this.inventory(), params.get("id"));
    const read = path === "" || path === "shelf" || path === "book";
    if (!read && !["search", "sources", "reading-state"].includes(path)) throw new IdentityError(404, "知识库接口不存在");
    if (method !== (read ? "GET" : "POST")) throw new IdentityError(405, "请求方法无效");
    const enabled = !!personal.globalSettings().enabled;
    const { materials, books, pending } = this.inventory();
    if (!path) {
      const items = materials.map(({ item }) => pending.has(item.id) ? { ...item, pending: true } : item);
      return { enabled, items, canDeleteMemory: true } satisfies MemoryLibrarySnapshot;
    }
    const settings = librarySettings(store);
    const readings = new Map(store.all("SELECT * FROM library_reading").map(row => [String(row.chapter_id), row]));
    const linkLookup = buildLinkLookup(books);
    if (path === "book" || path === "sources" || (path === "reading-state" && body.initialize === undefined)) {
      const id = path === "book" ? params.get("bookId") : body.bookId;
      const input = books.find(b => b.id === id);
      if (!input) throw new IdentityError(404, "这本书已不在书架上");
      const view = renderBook(store, input, readings, settings, linkLookup);
      if (path === "book") return { ...view.book, related: related(view, books) };
      if (path === "reading-state") {
        store.transaction(() => recordReading(store, view.book, body));
        return { ok: true };
      }
      if (body.revision !== view.book.revision) throw stale();
      return { sources: sourcesFor(this.memory, view) };
    }
    const views = books.map(b => renderBook(store, b, readings, settings, linkLookup));
    const loose = materials.filter(m => pending.has(m.item.id));
    if (path === "search") {
      const query = text(body.query, 200);
      const result = search(query, views, loose);
      const complete = ({ hits }: typeof result) => ({ hits: memoryHits(this.memory, this.inventory(), query, hits) });
      if (result.hits.length >= 5 || Array.from(query).length < 2) return complete(result);
      return semanticDocuments(this.memory, query).then(ids => {
        // Recheck visibility after asynchronous retrieval, even if it timed out.
        const current = this.inventory();
        const latestSettings = librarySettings(store);
        if (current.books === books && latestSettings.composeEnabled === settings.composeEnabled &&
            latestSettings.initialized === settings.initialized) {
          return complete(ids.length ? search(query, views, loose, ids) : result);
        }
        const latestReadings = new Map(store.all("SELECT * FROM library_reading").map(row => [String(row.chapter_id), row]));
        const lookup = buildLinkLookup(current.books);
        return complete(search(query, current.books.map(b => renderBook(store, b, latestReadings, latestSettings, lookup)),
          current.materials.filter(m => current.pending.has(m.item.id)), ids));
      });
    }
    const matters = new Set(projectBooks(store).map(book => book.id));
    const summaries = views.map(view => summary(view, matters));
    const revision = anchor(enabled, settings.composeEnabled, summaries, loose.map(m => [m.item.id, m.version, m.item.updatedAt]));
    const shelf: MemoryShelf = { enabled, remindersAvailable: true, composeEnabled: settings.composeEnabled, books: summaries, pendingCount: pending.size,
      revision, ...(!settings.initialized && books.length ? { needsBaseline: true } : {}) };
    if (path === "shelf") return shelf;
    store.transaction(() => initializeReading(store, shelf, views, body.initialize));
    return { ok: true };
  }
}
