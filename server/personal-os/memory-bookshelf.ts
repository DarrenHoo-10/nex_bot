import type {
  LibraryBlock, LibraryBook, LibraryBookSummary, LibraryChapter, LibraryChapterSummary,
  LibrarySearchHit, LibrarySource, MemoryLibrarySnapshot, MemoryShelf,
} from "../../shared/memory-library.ts";
import { IdentityError } from "./identity-provider.ts";
import { libraryMaterials, libraryQuote, type LibraryMaterial } from "./memory-library.ts";
import { anchor, arrangeLibrary, type BookInput, type ChapterInput, type Passage } from "./memory-library-content.ts";
import { LibraryComposer, libraryPassages, librarySettings } from "./memory-library-compose.ts";
import type { MemoryModule } from "./memory.ts";
import { now, text, type CoreStore, type Row } from "./store.ts";

function blockText(block: Passage) { return [block.text, ...(block.rows?.flat() ?? [])].join(" ").trim(); }
const readable = (str: string) => str.replace(/\*\*|`/g, "");
function semantic(block: Passage) {
  if (block.kind === "code" || block.kind === "template") return block.text;
  return readable(blockText(block)).normalize("NFKC").replace(/\s+/g, " ").replace(/[。；，]+$/u, "");
}

function identify(chapter: string, paragraphs: Passage[]): LibraryBlock[] {
  const counts = new Map<string, number>();
  return paragraphs.map(block => {
    const key = semantic(block), occurrence = counts.get(key) ?? 0;
    counts.set(key, occurrence + 1);
    return { ...block, id: anchor(chapter, key, occurrence) };
  });
}

function renderChapter(store: CoreStore, input: ChapterInput, reading: Row | undefined, { initialized, composeEnabled }: ReturnType<typeof librarySettings>): LibraryChapter {
  const { id, title, material, sources } = input;
  const blocks = identify(id, composeEnabled ? libraryPassages(store, input) : input.paragraphs);
  // An editorial rewrite, a changed footnote or a different font must not light a new ribbon.
  const revision = anchor(id, material.item.scope, input.paragraphs.map(block => semantic(block)));
  const unread = initialized && reading?.seen_revision !== revision;
  const previous = new Set<string>(unread ? JSON.parse(String(reading?.seen_blocks ?? "[]")) : []);
  const changed = unread ? blocks.filter(block => block.kind !== "heading" && !previous.has(block.id)) : [];
  if (unread && !changed.length && blocks.length) changed.push(blocks[0]);
  const contributors = [...new Set(sources.flatMap(s => s.contributor ? [s.contributor] : []))];
  return { id, title, revision, updatedAt: material.item.updatedAt, contributors, saved: !!reading?.saved,
    unread, blocks, changedBlockIds: changed.map(block => block.id) };
}

function renderBook(store: CoreStore, input: BookInput, readings: Map<string, Row>, settings: ReturnType<typeof librarySettings>) {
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
    const chapter = renderChapter(store, c, reading, settings);
    if (reading?.position_block && Number(reading.opened_at) > openedAt) {
      const block = chapter.blocks.find(b => b.id === reading.position_block);
      openedAt = Number(reading.opened_at);
      position = { chapterId: c.id, blockId: block?.id ?? chapter.blocks[0]?.id ?? "", offset: block ? Number(reading.position_offset) : 0 };
    }
    return chapter;
  });
  const revision = anchor(id, title, input.chapters.map(c => c.fingerprint), chapters.map(c => c.blocks.map(b => [b.id, b.sourceIds])), [...sources.values()]);
  const citations = new Set([...chapters.flatMap(ch => ch.blocks.flatMap(block => block.sourceIds)), ...sources.keys()]);
  const book: LibraryBook = { id, title, cover, scope, revision, chapters, position,
    updatedAt: chapters.reduce((last, ch) => Math.max(last, ch.updatedAt), 0), memoryCount: memories.size,
    documentCount: docs.size, sourceIds: [...citations], related: [] };
  return { book, sources, input };
}

type Rendered = ReturnType<typeof renderBook>;
function summary(book: LibraryBook): LibraryBookSummary {
  const chapters: LibraryChapterSummary[] = book.chapters.map(({ id, title, updatedAt, revision, saved, unread, contributors }) =>
    ({ id, title, updatedAt, revision, saved, unread, contributors }));
  return { id: book.id, title: book.title, cover: book.cover, scope: book.scope, revision: book.revision,
    updatedAt: book.updatedAt, position: book.position, chapters };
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

function search(query: string, books: Rendered[], pending: LibraryMaterial[]) {
  const hits: LibrarySearchHit[] = [], needle = query.toLowerCase();
  const has = (s: string) => s.toLowerCase().includes(needle);
  const snippet = (s: string) => {
    const pos = Math.max(0, s.toLowerCase().indexOf(needle) - 24);
    return `${pos ? "…" : ""}${s.slice(pos, pos + 180)}${s.length > pos + 180 ? "…" : ""}`;
  };
  for (const { book, input } of books) {
    book.chapters.forEach((chapter, index) => {
      const target = { bookId: book.id, chapterId: chapter.id, title: `${book.title} · ${chapter.title}` };
      const block = chapter.blocks.find(b => has(readable(blockText(b))));
      if (block) hits.push({ ...target, blockId: block.id, snippet: snippet(readable(blockText(block))) });
      else if (has(book.title) || has(chapter.title)) {
        const first = chapter.blocks.find(b => b.kind !== "heading");
        hits.push({ ...target, snippet: first ? snippet(readable(blockText(first))) : chapter.title });
      } else {
        const source = input.chapters[index].sources.find(s => has(s.content) || has(s.title) || has(s.contributor ?? ""));
        if (source) hits.push({ ...target, sourceId: source.id, snippet: snippet(source.content) });
      }
    });
  }
  for (const m of pending) {
    const match = [m.item.content, ...m.evidence.map(e => e.item.content)].find(has);
    if (match || has(m.item.title) || has(m.contributor ?? "")) hits.push({ itemId: m.item.id, title: m.item.title, snippet: snippet(match ?? m.item.content) });
  }
  return { hits };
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
  constructor(readonly memory: MemoryModule) { this.composer = new LibraryComposer(memory); }

  private inventory() {
    // Type-ahead can reuse a verified inventory only while neither this connection nor another one has written.
    const { store } = this.memory;
    const changes = store.totalChanges, version = store.get("PRAGMA data_version")!.data_version;
    if (this.cached?.changes === changes && this.cached.version === version) {
      const data = this.cached.data.deref();
      if (data) return data;
    }
    const data = inventory(this.memory);
    this.cached = { changes, version, data: new WeakRef(data) };
    return data;
  }

  handle(method: string, path: string, params: URLSearchParams, body: Record<string, unknown>) {
    const { store, personal } = this.memory;
    if (method === "POST" && path === "options") {
      if (typeof body.composeEnabled !== "boolean") throw new IdentityError(400, "整理选项无效");
      this.composer.configure(body.composeEnabled);
      return { ok: true };
    }
    const read = path === "" || path === "shelf" || path === "book";
    if (!read && !["search", "sources", "reading-state"].includes(path)) throw new IdentityError(404, "知识库接口不存在");
    if (method !== (read ? "GET" : "POST")) throw new IdentityError(405, "请求方法无效");
    const enabled = !!personal.globalSettings().enabled;
    const { materials, books, pending } = this.inventory();
    if (!path) {
      const items = materials.map(({ item }) => pending.has(item.id) ? { ...item, pending: true } : item);
      return { enabled, items } satisfies MemoryLibrarySnapshot;
    }
    const settings = librarySettings(store);
    const readings = new Map(store.all("SELECT * FROM library_reading").map(row => [String(row.chapter_id), row]));
    if (path === "book" || path === "sources" || (path === "reading-state" && body.initialize === undefined)) {
      const id = path === "book" ? params.get("bookId") : body.bookId;
      const input = books.find(b => b.id === id);
      if (!input) throw new IdentityError(404, "这本书已不在书架上");
      const view = renderBook(store, input, readings, settings);
      if (path === "book") return { ...view.book, related: related(view, books) };
      if (path === "reading-state") {
        store.transaction(() => recordReading(store, view.book, body));
        return { ok: true };
      }
      if (body.revision !== view.book.revision) throw stale();
      return { sources: sourcesFor(this.memory, view) };
    }
    const views = books.map(b => renderBook(store, b, readings, settings));
    const loose = materials.filter(m => pending.has(m.item.id));
    if (path === "search") return search(text(body.query, 200), views, loose);
    const summaries = views.map(v => summary(v.book));
    const revision = anchor(enabled, settings.composeEnabled, summaries, loose.map(m => [m.item.id, m.version, m.item.updatedAt]));
    const shelf: MemoryShelf = { enabled, composeEnabled: settings.composeEnabled, books: summaries, pendingCount: pending.size,
      revision, ...(!settings.initialized && books.length ? { needsBaseline: true } : {}) };
    if (path === "shelf") return shelf;
    store.transaction(() => initializeReading(store, shelf, views, body.initialize));
    return { ok: true };
  }
}
