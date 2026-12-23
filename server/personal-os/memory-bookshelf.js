import { residentCandidates } from "./topic-access.ts";
import { looksSecret } from "../../shared/secrets.ts";
import { sensitivityOf } from "./memory-scope.ts";
import { safeResidentTitle } from "./reminder-priority.ts";
import { IdentityError } from "./identity-provider.ts";
import { libraryMaterials, libraryQuote } from "./memory-library.ts";
import { anchor, arrangeLibrary } from "./memory-library-content.ts";
import { LibraryComposer, libraryPassages, librarySettings } from "./memory-library-compose.ts";
import { now, text } from "./store.ts";
function blockText(block) { return [block.text, ...(block.rows?.flat() ?? [])].join(" ").trim(); }
const readable = (str) => str.replace(/\*\*|`/g, "");
function semantic(block) {
    if (block.kind === "code" || block.kind === "template")
        return block.text;
    return readable(blockText(block)).normalize("NFKC").replace(/\s+/g, " ").replace(/[。；，]+$/u, "");
}
function identify(chapter, paragraphs) {
    const counts = new Map();
    return paragraphs.map(block => {
        const key = semantic(block), occurrence = counts.get(key) ?? 0;
        counts.set(key, occurrence + 1);
        return { ...block, id: anchor(chapter, key, occurrence) };
    });
}
function chapterRevision(input) {
    return anchor(input.id, input.material.item.scope, input.paragraphs.map(block => semantic(block)));
}
function renderChapter(store, input, reading, { initialized, composeEnabled }, linkLookup) {
    const { id, title, material, sources } = input;
    const blocks = identify(id, composeEnabled ? libraryPassages(store, input) : input.paragraphs);
    // An editorial rewrite, a changed footnote or a different font must not light a new ribbon.
    const revision = chapterRevision(input);
    const unread = initialized && reading?.seen_revision !== revision;
    const previous = new Set(unread ? JSON.parse(String(reading?.seen_blocks ?? "[]")) : []);
    const changed = unread ? blocks.filter(block => block.kind !== "heading" && !previous.has(block.id)) : [];
    if (unread && !changed.length && blocks.length)
        changed.push(blocks[0]);
    const contributors = [...new Set(sources.flatMap(s => s.contributor ? [s.contributor] : []))];
    let outLinks;
    let backLinks;
    if (input.documentId && material.wiki) {
        const outRows = store.all("SELECT to_document_id, link_text FROM kb_links WHERE from_document_id=?", input.documentId);
        const resolvedOut = outRows.flatMap(r => {
            const target = linkLookup.get(String(r.to_document_id));
            return target ? [{ ...target, linkText: String(r.link_text || target.title) }] : [];
        });
        if (resolvedOut.length)
            outLinks = resolvedOut;
        const backRows = store.all("SELECT from_document_id, link_text FROM kb_links WHERE to_document_id=?", input.documentId);
        const resolvedBack = backRows.flatMap(r => {
            const sourceMeta = linkLookup.get(String(r.from_document_id));
            return sourceMeta ? [{ ...sourceMeta, linkText: String(r.link_text || sourceMeta.title) }] : [];
        });
        if (resolvedBack.length)
            backLinks = resolvedBack;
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
function buildLinkLookup(allBooks) {
    const map = new Map();
    for (const book of allBooks) {
        for (const ch of book.chapters) {
            if (!ch.documentId)
                continue;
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
function renderBook(store, input, readings, settings, linkLookup) {
    const { id, title, cover, scope } = input;
    const sources = new Map();
    const docs = new Set(), memories = new Set();
    let openedAt = -1, position;
    const chapters = input.chapters.map(c => {
        for (const source of c.sources) {
            if (!sources.has(source.id))
                sources.set(source.id, source);
            if (c.material.item.kind === "document")
                docs.add(c.material.item.id);
            else
                memories.add(source.id);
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
    const book = {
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
function summary(book) {
    const chapters = book.chapters.map(({ id, title, updatedAt, revision, saved, unread, contributors, documentId, pageSlug, version, summary: sum, isIndex }) => ({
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
    };
}
function related(current, all) {
    if (current.book.scope === "restricted")
        return [];
    const content = current.book.chapters.flatMap(c => c.blocks.map(blockText)).join("\n");
    return all.flatMap(book => {
        if (book.id === current.book.id || book.boundary !== current.input.boundary || book.title.length < 2)
            return [];
        if (!content.includes(`《${book.title}》`))
            return [];
        const target = book.chapters.find(ch => content.includes(`${book.title}》${ch.title}`)) ?? book.chapters[0];
        return [{ bookId: book.id, chapterId: target.id, title: book.title }];
    }).slice(0, 5);
}
function sourcesFor(memory, view) {
    const originals = new Map();
    if (view.book.scope !== "restricted")
        for (const { material } of view.input.chapters) {
            for (const m of material.evidence.length ? material.evidence : [material]) {
                if (m.item.origin === "user")
                    originals.set(anchor("source", m.item.id, ""), m);
            }
        }
    return view.book.sourceIds.map(id => {
        const source = view.sources.get(id);
        const original = originals.get(source.id);
        return original ? { ...source, quote: libraryQuote(memory, original) } : source;
    });
}
function search(query, books, pending) {
    const hits = [], needle = query.toLowerCase();
    const has = (s) => s.toLowerCase().includes(needle);
    const snippet = (s) => {
        const pos = Math.max(0, s.toLowerCase().indexOf(needle) - 24);
        return `${pos ? "…" : ""}${s.slice(pos, pos + 180)}${s.length > pos + 180 ? "…" : ""}`;
    };
    for (const { book, input } of books) {
        book.chapters.forEach((chapter, index) => {
            const target = { bookId: book.id, chapterId: chapter.id, title: `${book.title} · ${chapter.title}` };
            const block = chapter.blocks.find(b => has(readable(blockText(b))));
            if (block)
                hits.push({ ...target, blockId: block.id, snippet: snippet(readable(blockText(block))) });
            else if (has(book.title) || has(chapter.title)) {
                const first = chapter.blocks.find(b => b.kind !== "heading");
                hits.push({ ...target, snippet: first ? snippet(readable(blockText(first))) : chapter.title });
            }
            else {
                const source = input.chapters[index].sources.find(s => has(s.content) || has(s.title) || has(s.contributor ?? ""));
                if (source)
                    hits.push({ ...target, sourceId: source.id, snippet: snippet(source.content) });
            }
        });
    }
    for (const m of pending) {
        const match = [m.item.content, ...m.evidence.map(e => e.item.content)].find(has);
        if (match || has(m.item.title) || has(m.contributor ?? ""))
            hits.push({ itemId: m.item.id, title: m.item.title, snippet: snippet(match ?? m.item.content) });
    }
    return { hits };
}
const stale = () => new IdentityError(409, "文档已变化，请刷新后重试");
function initializeReading(store, shelf, views, revision) {
    if (!shelf.needsBaseline)
        return;
    if (revision !== shelf.revision)
        throw stale();
    for (const { book } of views)
        for (const chapter of book.chapters) {
            store.run(`INSERT INTO library_reading(chapter_id,book_id,seen_revision,seen_blocks) VALUES(?,?,?,?)
      ON CONFLICT(chapter_id) DO UPDATE SET seen_revision=excluded.seen_revision,seen_blocks=excluded.seen_blocks`, chapter.id, book.id, chapter.revision, JSON.stringify(chapter.blocks.map(b => b.id)));
        }
    store.run("UPDATE library_settings SET initialized=1 WHERE id=1");
}
function recordReading(store, book, body) {
    const chapter = book.chapters.find(c => c.id === body.chapterId);
    if (!chapter || chapter.revision !== body.revision)
        throw stale();
    const { saved, seen, position } = body;
    if ((saved !== undefined && typeof saved !== "boolean") || (seen !== undefined && seen !== true) ||
        (position === undefined && saved === undefined && !seen))
        throw new IdentityError(400, "阅读状态无效");
    store.run(`INSERT INTO library_reading(chapter_id,book_id) VALUES(?,?) ON CONFLICT(chapter_id) DO UPDATE SET book_id=excluded.book_id`, chapter.id, book.id);
    if (saved !== undefined)
        store.run("UPDATE library_reading SET saved=? WHERE chapter_id=?", saved ? 1 : 0, chapter.id);
    if (seen)
        store.run("UPDATE library_reading SET seen_revision=?,seen_blocks=? WHERE chapter_id=?", chapter.revision, JSON.stringify(chapter.blocks.map(b => b.id)), chapter.id);
    if (position !== undefined) {
        const p = position;
        if (!p || typeof p.blockId !== "string" || typeof p.offset !== "number" || !Number.isFinite(p.offset) || p.offset < 0 || p.offset > 1)
            throw new IdentityError(400, "阅读位置无效");
        if (!chapter.blocks.some(b => b.id === p.blockId))
            throw stale();
        store.run("UPDATE library_reading SET position_block=?,position_offset=?,opened_at=? WHERE chapter_id=?", p.blockId, p.offset, now(), chapter.id);
    }
}
function inventory(memory) {
    const materials = libraryMaterials(memory);
    return { materials, ...arrangeLibrary(materials) };
}
export class MemoryBookshelf {
    memory;
    composer;
    cached;
    constructor(memory) {
        this.memory = memory;
        this.composer = new LibraryComposer(memory);
    }
    /** Only topics explicitly pinned by the user and still visible to both the shelf and the selected assistant.
     * No profile text, generated summaries or private topic titles are used as preferences. */
    pinnedMaterials(botId) {
        const { store, personal } = this.memory;
        if (!botId || !personal.globalSettings().enabled ||
            !store.get("SELECT 1 FROM assistant_topics WHERE owner='user' AND resident=1 AND special IS NULL AND sensitivity='normal'") ||
            !store.get("SELECT 1 FROM bots WHERE id=? AND status='active' AND workspace_id=? AND owner_user_id=?", botId, store.workspace, store.owner) ||
            !personal.enabled(botId))
            return [];
        const readable = new Set(residentCandidates(store, botId).map(topic => "memory:" + topic.id));
        if (!readable.size)
            return [];
        return this.inventory().materials.filter(({ item }) => item.kind === "topic" && item.scope === "workspace" && readable.has(item.id) && safeResidentTitle(item.title));
    }
    reminderTopics(botId) {
        return this.pinnedMaterials(botId).map(m => m.item.title);
    }
    /** Resolve source excerpts from the live shelf. Never retrieve raw messages, generated reading drafts or other workspaces. */
    insightSources(botId, useTopics) {
        const { store, personal } = this.memory;
        if (!personal.globalSettings().enabled || !librarySettings(store).initialized ||
            !store.get("SELECT 1 FROM bots WHERE id=? AND status='active' AND workspace_id=? AND owner_user_id=?", botId, store.workspace, store.owner) || !personal.enabled(botId))
            return [];
        const safe = (value) => !looksSecret(value) && !value.includes("{{secret:") && sensitivityOf(null, value) === "normal";
        const sources = [];
        if (useTopics) {
            for (const { item, version, profile } of this.pinnedMaterials(botId)) {
                if (profile || !safe(item.content))
                    continue;
                sources.push({ id: item.id, title: item.title, text: item.content, updatedAt: item.updatedAt,
                    revision: String(version), topic: true, seen: true, saved: false });
            }
        }
        const reading = new Map(store.all("SELECT chapter_id, saved, seen_revision FROM library_reading")
            .map(row => [String(row.chapter_id), row]));
        const links = new Map();
        for (const link of store.all("SELECT from_document_id, to_document_id FROM kb_links WHERE kind='ref'")) {
            const from = String(link.from_document_id);
            const targets = links.get(from) ?? new Set();
            targets.add(String(link.to_document_id));
            links.set(from, targets);
        }
        for (const book of this.inventory().books) {
            if (book.scope !== "workspace" || !safe(book.title))
                continue;
            for (const chapter of book.chapters) {
                const { item, documentId, projectDecision } = chapter.material;
                if (item.kind !== "document" || item.scope !== "workspace" || !documentId || projectDecision || chapter.isIndex ||
                    !safe(chapter.title) || !safe(item.title))
                    continue;
                const text = chapter.sources[0]?.content;
                if (!text || !safe(text))
                    continue;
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
        if (!personal.globalSettings().enabled || !librarySettings(store).initialized)
            return [];
        const saved = new Map(store.all("SELECT chapter_id,seen_revision FROM library_reading WHERE saved=1 AND seen_revision IS NOT NULL")
            .map(row => [String(row.chapter_id), String(row.seen_revision)]));
        if (!saved.size)
            return [];
        return this.inventory().books.flatMap(book => book.chapters.flatMap(chapter => {
            const item = chapter.material.item;
            if (!saved.has(chapter.id) || item.scope !== "workspace" || chapter.material.projectDecision)
                return [];
            const revision = chapterRevision(chapter);
            if (saved.get(chapter.id) === revision)
                return [];
            return [{ id: chapter.id, revision, title: book.title + " · " + chapter.title, updatedAt: item.updatedAt }];
        }));
    }
    inventory() {
        // Type-ahead can reuse a verified inventory only while neither this connection nor another one has written.
        const { store } = this.memory;
        const changes = store.totalChanges, version = store.get("PRAGMA data_version").data_version;
        if (this.cached?.changes === changes && this.cached.version === version) {
            const data = this.cached.data.deref();
            if (data)
                return data;
        }
        const data = inventory(this.memory);
        this.cached = { changes, version, data: new WeakRef(data) };
        return data;
    }
    async handleWrite(method, path, body) {
        if (method !== "POST")
            return undefined;
        if (path === "create-book") {
            const created = await this.memory.kb.createBook({
                title: text(body.title, 200),
                ...(typeof body.slug === "string" ? { slug: body.slug } : {}),
                ...(typeof body.description === "string" ? { description: body.description } : {}),
                ...(typeof body.cover === "string" ? { cover: body.cover } : {}),
                ...(typeof body.indexContent === "string" ? { indexContent: body.indexContent } : {}),
                actor: "owner",
            });
            this.cached = undefined;
            return { ok: true, bookId: created.book.id, slug: created.book.slug, warnings: created.warnings };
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
            const deleted = this.memory.kb.deleteTarget(text(body.book, 200), typeof body.page === "string" ? body.page : undefined, typeof body.expectedVersion === "number" ? body.expectedVersion : undefined, "owner", undefined, targetKind);
            this.cached = undefined;
            return { ok: true, kind: deleted.kind, count: deleted.count, bookDeleted: deleted.bookDeleted };
        }
        return undefined;
    }
    handle(method, path, params, body) {
        const { store, personal } = this.memory;
        if (method === "POST" && path === "options") {
            if (typeof body.composeEnabled !== "boolean")
                throw new IdentityError(400, "整理选项无效");
            this.composer.configure(body.composeEnabled);
            return { ok: true };
        }
        if (method === "GET" && path === "toc") {
            const bookRef = params.get("book") ?? params.get("bookId") ?? "";
            if (!bookRef.trim())
                throw new IdentityError(400, "缺少知识库标识");
            return this.memory.kb.toc(bookRef);
        }
        const read = path === "" || path === "shelf" || path === "book";
        if (!read && !["search", "sources", "reading-state"].includes(path))
            throw new IdentityError(404, "知识库接口不存在");
        if (method !== (read ? "GET" : "POST"))
            throw new IdentityError(405, "请求方法无效");
        const enabled = !!personal.globalSettings().enabled;
        const { materials, books, pending } = this.inventory();
        if (!path) {
            const items = materials.map(({ item }) => pending.has(item.id) ? { ...item, pending: true } : item);
            return { enabled, items };
        }
        const settings = librarySettings(store);
        const readings = new Map(store.all("SELECT * FROM library_reading").map(row => [String(row.chapter_id), row]));
        const linkLookup = buildLinkLookup(books);
        if (path === "book" || path === "sources" || (path === "reading-state" && body.initialize === undefined)) {
            const id = path === "book" ? params.get("bookId") : body.bookId;
            const input = books.find(b => b.id === id);
            if (!input)
                throw new IdentityError(404, "这本书已不在书架上");
            const view = renderBook(store, input, readings, settings, linkLookup);
            if (path === "book")
                return { ...view.book, related: related(view, books) };
            if (path === "reading-state") {
                store.transaction(() => recordReading(store, view.book, body));
                return { ok: true };
            }
            if (body.revision !== view.book.revision)
                throw stale();
            return { sources: sourcesFor(this.memory, view) };
        }
        const views = books.map(b => renderBook(store, b, readings, settings, linkLookup));
        const loose = materials.filter(m => pending.has(m.item.id));
        if (path === "search")
            return search(text(body.query, 200), views, loose);
        const summaries = views.map(v => summary(v.book));
        const revision = anchor(enabled, settings.composeEnabled, summaries, loose.map(m => [m.item.id, m.version, m.item.updatedAt]));
        const shelf = { enabled, remindersAvailable: true, composeEnabled: settings.composeEnabled, books: summaries, pendingCount: pending.size,
            revision, ...(!settings.initialized && books.length ? { needsBaseline: true } : {}) };
        if (path === "shelf")
            return shelf;
        store.transaction(() => initializeReading(store, shelf, views, body.initialize));
        return { ok: true };
    }
}
