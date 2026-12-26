import { pageResolver, titleSlug } from "../../shared/library-content.ts";
import { anchor, coverFor, documentBlocks, documentParts, pageAnchors, revisionFor } from "./memory-library-content.ts";
// LLM Wiki Knowledge Base service: manages multi-page books (`kb_books`),
// wiki pages (`memory_documents` linked via `book_id` + `page_slug`), automatic
// `[[page]]` cross-link extraction (`kb_links`) with backlinks & broken-link audits,
// hybrid search (BM25 + local vectors + RRF + Rerank), and full compatibility with
// legacy standalone `memory_documents` books on the NexBot bookshelf.
import type { LibraryCover } from "../../shared/memory-library.ts";
import { looksSecret } from "../../shared/secrets.ts";
import { embedTexts } from "./embeddings.ts";
import { IdentityError } from "./identity-provider.ts";
import { invalidateTaskRecalls } from "./recall-schema.ts";
import { rerankDocuments } from "./rerank.ts";
import { RetrievalConfig } from "./retrieval-config.ts";
import { EMBED_CHARS, documentVisibleSql, dropVectors, indexBody, matchExpression, queryTerms, storeVector, unpackVector } from "./retrieval-index.ts";
import { dropDocumentChunksTx, embedSingleDocumentChunks, searchDocumentChunks, syncDocumentChunksTx } from "./document-chunks.ts";
import { defaultAccessLevelForDocument, parseDocumentAccessLevel, type DocumentAccessLevel } from "./document-access.ts";
import { RRF_K, RERANK_DOC_TOKENS, RERANK_THRESHOLD, VECTOR_ONLY_MIN_SIMILARITY } from "./retrieval.ts";
import { hash, id, now, text, type CoreStore, type Row } from "./store.ts";
import { clipTokens } from "./token-estimate.ts";
import { findDocMirrorMemoryIds, retractWorkspaceMemoriesTx } from "./unified-memory.ts";

/** Hard character guard per KB page (raised from 20k to 50k). */
export const MEMORY_DOC_MAX_CHARS = 50_000;
/** Soft LLM Wiki recommendation threshold: encourage splitting large docs into indexed pages. */
export const WIKI_PAGE_SOFT_WARN_CHARS = 12_000;

export interface KbBookSummary {
  id: string;
  slug: string;
  title: string;
  description: string;
  scope: "workspace" | "bot";
  cover: LibraryCover | null;
  pageCount: number;
  totalChars: number;
  version: number;
  updatedAt: number;
  legacyDocumentId?: string;
}

export interface KbLinkRef {
  documentId: string;
  bookSlug: string;
  pageSlug: string;
  title: string;
  linkText: string;
  kind: "index" | "ref" | "supersedes";
}

export interface KbPageSummary {
  id: string;
  bookId: string;
  slug: string;
  title: string;
  summary: string;
  order: number;
  isIndex: boolean;
  chars: number;
  version: number;
  updatedAt: number;
  outLinkCount: number;
  backLinkCount: number;
}

export interface KbPageDetail extends KbPageSummary {
  bookSlug: string;
  bookTitle: string;
  content: string;
  outLinks: KbLinkRef[];
  backLinks: KbLinkRef[];
  brokenLinks: string[];
}

export interface KbTocResult {
  book: KbBookSummary;
  indexPage: KbPageSummary | null;
  pages: KbPageSummary[];
  brokenLinks: Array<{ fromSlug: string; target: string }>;
  orphanSlugs: string[];
}

export interface KbSearchHit {
  bookId: string;
  bookSlug: string;
  bookTitle: string;
  documentId: string;
  pageSlug: string;
  pageTitle: string;
  summary: string;
  snippet: string;
  score: number;
  stages: string[];
  version: number;
  updatedAt: number;
}

export interface KbMutationWarning {
  warnings: string[];
}

export interface KbDeleteSnapshot {
  kind: "book" | "page" | "legacy_doc";
  targetId: string;
  bookId: string | null;
  version: number;
  pageIds?: string[];
  title: string;
  detail: string;
}

function assertNoKbSecretFields(fields: Array<[string, string | undefined | null]>): void {
  for (const [label, value] of fields) {
    if (typeof value === "string" && value.trim() && looksSecret(value)) {
      throw new Error(`${label}包含疑似密钥或凭据，已拒绝写入；请使用 nex secret 管理凭据`);
    }
  }
}

export const VALID_COVERS = new Set<LibraryCover>(["me", "nex", "invest", "work", "tech", "travel", "read", "notes"]);
const FENCE_RE = /^\s*(`{3,}|~{3,})/;
const WIKI_LINK_RE = /\[\[([^[\]\r\n]+)\]\]/g;

export function slugify(raw: string, fallbackPrefix = "item"): string {
  const normalized = titleSlug(raw);
  return normalized || `${fallbackPrefix}-${hash(raw).slice(0, 8)}`;
}

/** Extracts `[[target]]` or `[[target|label]]` outside fenced code blocks. */
export function extractWikiLinks(markdown: string): Array<{ target: string; label: string }> {
  const lines = markdown.replace(/\r\n?/g, "\n").split("\n");
  let openFence = "";
  const seen = new Set<string>();
  const links: Array<{ target: string; label: string }> = [];
  for (const line of lines) {
    const mark = FENCE_RE.exec(line)?.[1];
    if (mark) {
      if (!openFence) openFence = mark;
      else if (mark.startsWith(openFence)) openFence = "";
      continue;
    }
    if (openFence) continue;
    // Strip inline code spans before scanning wiki links.
    const withoutCode = line.replace(/`[^`]*`/g, "");
    for (const match of withoutCode.matchAll(WIKI_LINK_RE)) {
      const inner = match[1]!.trim();
      if (!inner) continue;
      const pipe = inner.indexOf("|");
      const target = (pipe >= 0 ? inner.slice(0, pipe) : inner).trim();
      const label = (pipe >= 0 ? inner.slice(pipe + 1) : target).trim();
      if (!target || /^(?:\/|[A-Za-z]:\\|workspace\/)/.test(target)) continue;
      const key = `${target.toLowerCase()}|${label}`;
      if (seen.has(key)) continue;
      seen.add(key);
      links.push({ target, label });
    }
  }
  return links;
}

function makeSnippet(content: string, query: string, maxLen = 200): string {
  const clean = content.replace(/\s+/g, " ").trim();
  if (clean.length <= maxLen) return clean;
  const idx = query.trim() ? clean.toLowerCase().indexOf(query.trim().toLowerCase()) : -1;
  if (idx < 0) return `${clean.slice(0, maxLen - 1)}…`;
  const start = Math.max(0, idx - 40);
  return `${start > 0 ? "…" : ""}${clean.slice(start, start + maxLen)}${start + maxLen < clean.length ? "…" : ""}`;
}

function dot(a: Float32Array, b: Float32Array): number {
  let sum = 0;
  for (let i = 0; i < a.length; i++) sum += a[i]! * b[i]!;
  return sum;
}

/** Excludes documents whose originating chat turn has a pending deletion review (matches memory-library.ts & retrieval-index.ts). */
const docVisibleSql = documentVisibleSql;
const DOC_VISIBLE_SQL = docVisibleSql("d");

function isNexAgentDecisionDoc(doc: Row): boolean {
  if (String(doc.id ?? "").startsWith("nexagent-")) return true;
  try {
    const parsed = JSON.parse(String(doc.source_json ?? "{}"));
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
      const rec = parsed as Record<string, unknown>;
      return rec.generatedBy === "nexagent-decisions" || rec.origin === "nexagent-decisions";
    }
  } catch {
    // ignore malformed metadata
  }
  return false;
}

function resolvePageId(pages: Row[]) {
  const resolve = pageResolver(pages.map(p => ({
    id: String(p.id), documentId: String(p.id), pageSlug: p.page_slug ? String(p.page_slug) : undefined, title: String(p.title),
  })));
  return (target: string) => resolve(target)?.documentId;
}

/** Rebuilds persistent `kb_links` edges for all active pages in `bookId` inside an existing transaction. */
export function refreshBookLinksTx(store: CoreStore, bookId: string): void {
  const pages = store.all(
    `SELECT d.id, d.title, d.page_slug, c.content
     FROM memory_documents d JOIN memory_content c ON c.document_id = d.id
     WHERE d.book_id=? AND d.status='active'`,
    bookId,
  );
  const book = store.get("SELECT index_document_id FROM kb_books WHERE id=?", bookId);
  const resolveTarget = resolvePageId(pages);
  store.run("DELETE FROM kb_links WHERE book_id=?", bookId);
  for (const p of pages) {
    const fromId = String(p.id);
    const isIndex = String(book?.index_document_id ?? "") === fromId;
    for (const link of extractWikiLinks(String(p.content ?? ""))) {
      const toId = resolveTarget(link.target);
      if (!toId || toId === fromId) continue;
      store.run(
        "INSERT OR IGNORE INTO kb_links(from_document_id, to_document_id, book_id, link_text, kind) VALUES (?, ?, ?, ?, ?)",
        fromId,
        toId,
        bookId,
        link.label,
        isIndex ? "index" : "ref",
      );
    }
  }
}

export class WikiKnowledgeService {
  readonly retrievalConfig: RetrievalConfig;

  constructor(readonly store: CoreStore, retrievalConfig?: RetrievalConfig) {
    this.retrievalConfig = retrievalConfig ?? new RetrievalConfig(store);
  }

  /** Lists all explicit Wiki books plus legacy standalone active `memory_documents`. */
  listBooks(query?: string, scope?: "workspace" | "bot"): KbBookSummary[] {
    const out: KbBookSummary[] = [];
    const wikiBooks = this.store.all(
      `SELECT b.*,
              COUNT(d.id) AS page_count,
              COALESCE(SUM(length(c.content)), 0) AS total_chars,
              COALESCE(MAX(d.updated_at), b.updated_at) AS last_updated
       FROM kb_books b
       LEFT JOIN memory_documents d ON d.book_id = b.id AND d.status = 'active' AND ${DOC_VISIBLE_SQL}
       LEFT JOIN memory_content c ON c.document_id = d.id
       WHERE b.workspace_id=? AND b.owner_user_id=? AND b.status='active'
       GROUP BY b.id
       HAVING COUNT(d.id) > 0
       ORDER BY last_updated DESC, b.title`,
      this.store.workspace,
      this.store.owner,
    );
    for (const row of wikiBooks) {
      const bookScope = row.scope === "bot" ? "bot" : "workspace";
      if (scope && bookScope !== scope) continue;
      out.push({
        id: String(row.id),
        slug: String(row.slug),
        title: String(row.title),
        description: String(row.description ?? ""),
        scope: bookScope,
        cover: row.cover && VALID_COVERS.has(String(row.cover) as LibraryCover) ? (String(row.cover) as LibraryCover) : null,
        pageCount: Number(row.page_count ?? 0),
        totalChars: Number(row.total_chars ?? 0),
        version: Number(row.version ?? 1),
        updatedAt: Number(row.last_updated ?? row.updated_at ?? 0),
      });
    }

    const legacyDocs = this.store.all(
      `SELECT d.id, d.title, d.scope, d.version, d.updated_at, length(c.content) AS chars
       FROM memory_documents d
       JOIN memory_content c ON c.document_id = d.id
       WHERE d.workspace_id=? AND d.owner_user_id=? AND d.status='active' AND d.book_id IS NULL AND ${DOC_VISIBLE_SQL}
       ORDER BY d.updated_at DESC, d.title`,
      this.store.workspace,
      this.store.owner,
    );
    for (const doc of legacyDocs) {
      const docScope = doc.scope === "bot" ? "bot" : "workspace";
      if (scope && docScope !== scope) continue;
      out.push({
        id: String(doc.id),
        slug: slugify(String(doc.title), "doc"),
        title: String(doc.title),
        description: "",
        scope: docScope,
        cover: null,
        pageCount: 1,
        totalChars: Number(doc.chars ?? 0),
        version: Number(doc.version ?? 1),
        updatedAt: Number(doc.updated_at ?? 0),
        legacyDocumentId: String(doc.id),
      });
    }

    if (query?.trim()) {
      const q = query.trim().toLowerCase();
      return out.filter(
        (b) =>
          b.title.toLowerCase().includes(q) ||
          b.slug.toLowerCase().includes(q) ||
          b.description.toLowerCase().includes(q),
      );
    }
    return out;
  }

  /** Creates a new explicit Wiki book container + initial index page atomically in one transaction. */
  async createBook(input: Parameters<WikiKnowledgeService["createBookSync"]>[0]) {
    const result = this.createBookSync(input);
    const { id, version, title, content } = result.indexPage;
    const embedding = this.embedDocument(id, version, title, content).catch(() => {});
    if (input.syncEmbed) await embedding;
    return result;
  }

  createBookSync(input: {
    title: string;
    slug?: string;
    description?: string;
    scope?: "workspace" | "bot";
    botId?: string | null;
    cover?: LibraryCover;
    indexContent?: string;
    actor?: string;
    syncEmbed?: boolean;
  }): { book: KbBookSummary; indexPage: KbPageDetail; warnings: string[] } {
    assertNoKbSecretFields([
      ["知识库书名", input.title],
      ["知识库标识", input.slug],
      ["知识库简介", input.description],
      ["索引页正文", input.indexContent],
    ]);
    const title = text(input.title, 200);
    let slug = slugify(input.slug?.trim() || title, "book");
    const description = typeof input.description === "string" ? input.description.trim().slice(0, 500) : "";
    const scope = input.scope === "bot" ? "bot" : "workspace";
    const botId = this.validateScopeBotId(scope, input.botId);
    const cover = input.cover && VALID_COVERS.has(input.cover) ? input.cover : null;
    const actor = input.actor?.trim() || "owner";
    const indexTitle = title.length <= 194 ? `${title} · 总览` : title;
    const rawIndexContent = input.indexContent?.trim() ? input.indexContent : "# " + title;
    const indexContent = text(rawIndexContent, MEMORY_DOC_MAX_CHARS);
    const indexSummary = (description || `${title} 索引页`).slice(0, 300);
    const ts = now();
    const bookId = id();
    const docId = id();
    const contentHash = hash(indexContent);
    const sourceJson = JSON.stringify({ actor, callId: null, kind: "wiki" });

    const brokenLinks = this.store.transaction(() => {
      const conflict = this.store.get(
        "SELECT id FROM kb_books WHERE workspace_id=? AND owner_user_id=? AND slug=? AND status='active'",
        this.store.workspace,
        this.store.owner,
        slug,
      );
      if (conflict && input.slug?.trim()) throw new Error(`知识库标识「${slug}」已存在`);
      if (this.hasActiveBookTitle(title)) throw new Error(`知识库「${title}」已存在`);
      if (conflict) {
        // A renamed book keeps its slug; its former title must stay usable.
        slug = this.allocateUniqueBookSlug(slug);
      }

      this.store.insert("kb_books", {
        id: bookId,
        ...this.store.scope(),
        slug,
        title,
        description,
        scope,
        bot_id: botId,
        cover,
        index_document_id: null,
        status: "active",
        version: 1,
        created_at: ts,
        updated_at: ts,
      });
      const accessLevel = defaultAccessLevelForDocument({
        id: docId,
        title: indexTitle,
        content: indexContent,
        bookCover: cover,
        sourceJson,
      });
      this.store.insert("memory_documents", {
        id: docId,
        ...this.store.scope(),
        scope,
        bot_id: botId,
        title: indexTitle,
        storage_key: `memory/${docId}`,
        content_hash: contentHash,
        source_json: sourceJson,
        access_level: accessLevel,
        status: "active",
        created_at: ts,
        updated_at: ts,
        version: 1,
        book_id: bookId,
        page_slug: "index",
        page_order: 0,
        summary: indexSummary,
      });
      this.store.run(
        "INSERT INTO memory_content(document_id, content) VALUES (?, ?) ON CONFLICT(document_id) DO UPDATE SET content=excluded.content",
        docId,
        indexContent,
      );
      this.store.run("DELETE FROM memory_search WHERE document_id=?", docId);
      this.store.run("INSERT INTO memory_search(document_id, title, content) VALUES (?, ?, ?)", docId, indexTitle, indexContent);
      dropVectors(this.store, "document", docId);
      syncDocumentChunksTx(this.store, docId, indexContent, ts);
      this.store.insert("memory_document_versions", {
        document_id: docId,
        version: 1,
        title: indexTitle,
        content: indexContent,
        content_hash: contentHash,
      });
      this.store.run("UPDATE kb_books SET index_document_id=? WHERE id=?", docId, bookId);
      const broken = this.refreshBookLinks(bookId);
      this.store.audit("kb.book.create", "kb_book", bookId, { scope, indexDocumentId: docId, version: 1 });
      return broken;
    });

    const warnings = this.buildPageWarnings(indexContent, "index", brokenLinks);
    const indexPage = this.readByDocumentId(docId);
    const book = this.listBooks().find((b) => b.id === bookId)!;
    return { book, indexPage, warnings };
  }

  /** Creates a Wiki page inside an existing book (promoting legacy docs or creating a book atomically). */
  async createPage(input: Parameters<WikiKnowledgeService["createPageSync"]>[0]) {
    const result = this.createPageSync(input);
    const { id, version, title, content } = result.page;
    const embedding = this.embedDocument(id, version, title, content).catch(() => {});
    if (input.syncEmbed) await embedding;
    return result;
  }

  createPageSync(input: {
    book: string;
    targetKind?: "book" | "legacy_doc";
    autoCreateBook?: boolean;
    title: string;
    slug?: string;
    content: string;
    summary?: string;
    order?: number;
    isIndex?: boolean;
    scope?: "workspace" | "bot";
    requiredScope?: "workspace" | "bot";
    botId?: string | null;
    accessLevel?: DocumentAccessLevel;
    actor?: string;
    syncEmbed?: boolean;
  }): { page: KbPageDetail; book: KbBookSummary } & KbMutationWarning {
    assertNoKbSecretFields([
      ["页面标题", input.title],
      ["页面标识", input.slug],
      ["页面摘要", input.summary],
      ["知识库正文", input.content],
    ]);
    const content = text(input.content, MEMORY_DOC_MAX_CHARS);
    const pageTitle = text(input.title, 200);
    let pageSlug = slugify(input.slug?.trim() || (input.isIndex ? "index" : pageTitle), "page");
    const summary = typeof input.summary === "string" ? input.summary.trim().slice(0, 300) : "";
    const actor = input.actor?.trim() || "owner";
    const requestedScope = input.scope === "bot" ? "bot" : "workspace";
    const requestedBotId = input.scope === "bot" ? this.validateScopeBotId("bot", input.botId) : null;
    const allowAutoCreate = input.autoCreateBook !== false && !input.targetKind;
    const ts = now();
    const docId = id();
    const contentHash = hash(content);
    const sourceJson = JSON.stringify({ actor, callId: null, kind: "wiki" });

    const { bookId, brokenLinks } = this.store.transaction(() => {
      let bookRow: Row | undefined;
      if (input.targetKind === "book") {
        bookRow = this.findWikiBookById(input.book);
        if (!bookRow) throw new IdentityError(409, "知识库已变化，请刷新后重试");
        if (input.requiredScope && (bookRow.scope === "bot" ? "bot" : "workspace") !== input.requiredScope) {
          throw new Error("当前入口仅允许修改工作区共享知识库（scope=workspace）");
        }
      } else if (input.targetKind === "legacy_doc") {
        const legacy = this.findLegacyDocById(input.book);
        if (!legacy) throw new IdentityError(409, "文档已变化或已升级，请刷新后重试");
        if (input.requiredScope && (legacy.scope === "bot" ? "bot" : "workspace") !== input.requiredScope) {
          throw new Error("当前入口仅允许修改工作区共享知识库（scope=workspace）");
        }
        if (pageSlug === "index") {
          throw new Error(`知识库「${legacy.title}」的索引页「index」将保留原文档，请为新专题页指定不同的标识`);
        }
        bookRow = this.promoteLegacyDocumentTx(legacy);
      } else {
        bookRow = this.findWikiBookRow(input.book);
        if (bookRow) {
          if (input.requiredScope && (bookRow.scope === "bot" ? "bot" : "workspace") !== input.requiredScope) {
            throw new Error("当前入口仅允许修改工作区共享知识库（scope=workspace）");
          }
        } else {
          const legacy = this.findLegacyDocRow(input.book);
          if (legacy) {
            if (input.requiredScope && (legacy.scope === "bot" ? "bot" : "workspace") !== input.requiredScope) {
              throw new Error("当前入口仅允许修改工作区共享知识库（scope=workspace）");
            }
            if (pageSlug === "index") {
              throw new Error(`知识库「${legacy.title}」的索引页「index」将保留原文档，请为新专题页指定不同的标识`);
            }
            bookRow = this.promoteLegacyDocumentTx(legacy);
          } else if (allowAutoCreate) {
            if (input.requiredScope && requestedScope !== input.requiredScope) {
              throw new Error("当前入口仅允许创建工作区共享知识库（scope=workspace）");
            }
            const newBookTitle = text(input.book, 200);
            assertNoKbSecretFields([["知识库书名", newBookTitle]]);
            const newBookSlug = this.allocateUniqueBookSlug(slugify(newBookTitle, "book"));
            const newBookId = id();
            this.store.insert("kb_books", {
              id: newBookId,
              ...this.store.scope(),
              slug: newBookSlug,
              title: newBookTitle,
              description: "",
              scope: requestedScope,
              bot_id: requestedBotId,
              cover: null,
              index_document_id: null,
              status: "active",
              version: 1,
              created_at: ts,
              updated_at: ts,
            });
            this.store.audit("kb.book.create", "kb_book", newBookId, { scope: requestedScope, version: 1 });
            bookRow = this.store.get("SELECT * FROM kb_books WHERE id=?", newBookId)!;
          } else {
            throw new IdentityError(409, "知识库不存在或已变化，请刷新后重试");
          }
        }
      }

      const taken = (slug: string) => this.store.get(
        "SELECT id FROM memory_documents WHERE book_id=? AND page_slug=? AND status='active'",
        bookRow!.id,
        slug,
      );
      const dup = taken(pageSlug);
      if (dup && (input.slug?.trim() || input.isIndex)) {
        throw new Error(`知识库「${bookRow.title}」中已存在页面「${pageSlug}」，请使用 update 更新`);
      }
      if (this.hasActivePageTitle(String(bookRow.id), pageTitle)) {
        throw new Error(`知识库「${bookRow.title}」中已存在同名页面「${pageTitle}」，请使用 update 更新`);
      }
      if (dup) {
        // As with books: a renamed page keeps its slug.
        const base = pageSlug.slice(0, 58);
        for (let suffix = 2; taken(pageSlug); suffix++) pageSlug = `${base}-${suffix}`;
      }

      const nextOrder =
        typeof input.order === "number" && Number.isFinite(input.order)
          ? Math.round(input.order)
          : input.isIndex
            ? 0
            : Number(
                this.store.get(
                  "SELECT COALESCE(MAX(page_order), 0) + 10 AS n FROM memory_documents WHERE book_id=? AND status='active'",
                  bookRow.id,
                )?.n ?? 10,
              );

      const explicitLevel = input.accessLevel !== undefined ? parseDocumentAccessLevel(input.accessLevel) : undefined;
      const accessLevel = explicitLevel ?? defaultAccessLevelForDocument({
        id: docId,
        title: pageTitle,
        content,
        bookCover: bookRow.cover ? String(bookRow.cover) : null,
        isMatter: actor === "nexagent-matters",
        sourceJson,
      });
      this.store.insert("memory_documents", {
        id: docId,
        ...this.store.scope(),
        scope: bookRow.scope === "bot" ? "bot" : "workspace",
        bot_id: bookRow.scope === "bot" ? bookRow.bot_id : null,
        title: pageTitle,
        storage_key: `memory/${docId}`,
        content_hash: contentHash,
        source_json: sourceJson,
        access_level: accessLevel,
        status: "active",
        created_at: ts,
        updated_at: ts,
        version: 1,
        book_id: bookRow.id,
        page_slug: pageSlug,
        page_order: nextOrder,
        summary,
      });
      this.store.run(
        "INSERT INTO memory_content(document_id, content) VALUES (?, ?) ON CONFLICT(document_id) DO UPDATE SET content=excluded.content",
        docId,
        content,
      );
      this.store.run("DELETE FROM memory_search WHERE document_id=?", docId);
      this.store.run("INSERT INTO memory_search(document_id, title, content) VALUES (?, ?, ?)", docId, pageTitle, content);
      dropVectors(this.store, "document", docId);
      syncDocumentChunksTx(this.store, docId, content, ts);
      this.store.insert("memory_document_versions", {
        document_id: docId,
        version: 1,
        title: pageTitle,
        content,
        content_hash: contentHash,
      });
      if (input.isIndex || !bookRow.index_document_id) {
        this.store.run(
          "UPDATE kb_books SET index_document_id=?, updated_at=?, version=version+1 WHERE id=?",
          docId,
          ts,
          bookRow.id,
        );
      } else {
        this.store.run("UPDATE kb_books SET updated_at=?, version=version+1 WHERE id=?", ts, bookRow.id);
      }
      const broken = this.refreshBookLinks(String(bookRow.id));
      this.store.audit("kb.page.create", "memory", docId, {
        bookId: String(bookRow.id),
        version: 1,
      });
      return { bookId: String(bookRow.id), brokenLinks: broken };
    });

    const warnings = this.buildPageWarnings(content, pageSlug, brokenLinks);
    const page = this.readByDocumentId(docId);
    const book = this.listBooks().find((b) => b.id === bookId)!;
    return { page, book, warnings };
  }

  /** Book edits share the index page version, transaction and indexing pipeline. */
  async updateBook(input: {
    book: string; title?: string; cover?: LibraryCover; content?: string; expectedVersion?: number;
  }) {
    const book = this.findWikiBookById(input.book);
    if (!book?.index_document_id) throw new IdentityError(409, "知识库已变化，请刷新后重试");
    if (input.cover !== undefined && !VALID_COVERS.has(input.cover)) throw new IdentityError(400, "封面无效");
    const title = input.title === undefined ? String(book.title) : text(input.title, 200);
    return this.updatePage({
      book: String(book.id), targetKind: "book", page: String(book.index_document_id),
      expectedVersion: input.expectedVersion, content: input.content?.trim() === "" ? "# " + title : input.content,
      // A cover that was only derived from the title must not change with it.
      bookUpdate: { title, cover: input.cover ?? (book.cover ? undefined : coverFor(String(book.title), String(book.id))) },
    });
  }

  async updatePage(input: Parameters<WikiKnowledgeService["updatePageSync"]>[0]) {
    const result = this.updatePageSync(input);
    const { id, version, title, content } = result.page;
    const embedding = this.embedDocument(id, version, title, content).catch(() => {});
    if (input.syncEmbed) await embedding;
    return result;
  }

  updatePageSync(input: {
    book: string;
    targetKind?: "book" | "legacy_doc";
    page?: string;
    title?: string;
    content?: string;
    summary?: string;
    order?: number;
    expectedVersion?: number;
    preserveWhitespace?: boolean;
    bookUpdate?: { title: string; cover?: LibraryCover };
    requiredScope?: "workspace" | "bot";
    actor?: string;
    syncEmbed?: boolean;
  }): { page: KbPageDetail } & KbMutationWarning {
    assertNoKbSecretFields([
      ["知识库书名", input.bookUpdate?.title],
      ["页面标题", input.title],
      ["页面摘要", input.summary],
      ["知识库正文", input.content],
    ]);
    const resolved = this.resolvePage(input.book, input.page, input.targetKind);
    if (isNexAgentDecisionDoc(resolved.doc)) {
      throw new Error("自动生成的项目决定文档为系统聚合视图，不支持通过知识库通用编辑修改");
    }
    const actualScope = (resolved.bookRow?.scope ?? resolved.doc.scope) === "bot" ? "bot" : "workspace";
    if (input.requiredScope && actualScope !== input.requiredScope) {
      throw new Error("当前入口仅允许修改工作区共享知识库（scope=workspace）");
    }
    const oldContent = String(resolved.doc.content ?? "");
    let nextContent = oldContent;
    if (input.content !== undefined) {
      const trimmed = text(input.content, MEMORY_DOC_MAX_CHARS);
      nextContent = input.preserveWhitespace ? input.content : trimmed;
    }
    const edit = input.bookUpdate;
    if (edit?.cover !== undefined && !VALID_COVERS.has(edit.cover)) {
      throw new IdentityError(400, "封面无效");
    }
    const oldBookTitle = resolved.bookRow ? String(resolved.bookRow.title) : "";
    const oldDocTitle = String(resolved.doc.title);
    if (edit && input.content === undefined && oldContent === "# " + oldBookTitle) {
      nextContent = "# " + edit.title;
    }
    const syncOverviewTitle = !!edit && oldDocTitle === oldBookTitle + " · 总览";
    const syncPlainBookTitle = !!edit && oldDocTitle === oldBookTitle;
    const nextTitle = syncOverviewTitle
      ? (edit.title.length <= 194 ? edit.title + " · 总览" : edit.title)
      : syncPlainBookTitle
        ? edit.title
        : input.title !== undefined ? text(input.title, 200) : oldDocTitle;
    const nextSummary = input.summary !== undefined ? input.summary.trim().slice(0, 300) : String(resolved.doc.summary ?? "");
    const nextOrder = input.order !== undefined && Number.isFinite(input.order) ? Math.round(input.order) : Number(resolved.doc.page_order ?? 0);
    const currentVersion = Number(resolved.doc.version);
    if (input.expectedVersion !== undefined && input.expectedVersion !== currentVersion) {
      throw new IdentityError(409, `页面版本已变化（当前 v${currentVersion}，请先读取后再更新）`);
    }

    const ts = now();
    const nextVersion = currentVersion + 1;
    const contentHash = hash(nextContent);
    const docId = String(resolved.doc.id);
    const actor = input.actor?.trim() || "owner";
    // Rewrite source_json with callId: null so private edits revoke any previous group-chat public visibility.
    const nextSourceJson = JSON.stringify({ actor, callId: null, kind: "wiki" });

    const brokenLinks = this.store.transaction(() => {
      if (resolved.bookRow) {
        if (edit && edit.title.trim().toLowerCase() !== oldBookTitle.trim().toLowerCase() &&
            this.hasActiveBookTitle(edit.title, String(resolved.bookRow.id))) {
          throw new IdentityError(400, `知识库「${edit.title}」已存在`);
        }
        if (!edit && input.title !== undefined && nextTitle.trim().toLowerCase() !== oldDocTitle.trim().toLowerCase() &&
            this.hasActivePageTitle(String(resolved.bookRow.id), nextTitle, docId)) {
          throw new IdentityError(400, `知识库「${resolved.bookRow.title}」中已存在同名页面「${nextTitle}」`);
        }
      }
      const upd = this.store.run(
        `UPDATE memory_documents
         SET title=?, content_hash=?, source_json=?, summary=?, page_order=?, updated_at=?, version=?
         WHERE id=? AND version=? AND status='active'`,
        nextTitle,
        contentHash,
        nextSourceJson,
        nextSummary,
        nextOrder,
        ts,
        nextVersion,
        docId,
        currentVersion,
      );
      if (upd.changes !== 1) throw new IdentityError(409, "页面版本冲突，请重试");
      this.store.run(
        "INSERT INTO memory_content(document_id, content) VALUES (?, ?) ON CONFLICT(document_id) DO UPDATE SET content=excluded.content",
        docId,
        nextContent,
      );
      this.store.run("DELETE FROM memory_search WHERE document_id=?", docId);
      this.store.run("INSERT INTO memory_search(document_id, title, content) VALUES (?, ?, ?)", docId, nextTitle, nextContent);
      dropVectors(this.store, "document", docId);
      syncDocumentChunksTx(this.store, docId, nextContent, ts);
      this.store.insert("memory_document_versions", {
        document_id: docId,
        version: nextVersion,
        title: nextTitle,
        content: nextContent,
        content_hash: contentHash,
      });
      let broken: Array<{ fromSlug: string; target: string }> = [];
      if (resolved.bookRow) {
        if (edit) {
          const result = this.store.run(
            `UPDATE kb_books SET title=?, cover=COALESCE(?,cover), updated_at=?, version=version+1
             WHERE id=? AND index_document_id=? AND status='active'`,
            edit.title, edit.cover ?? null, ts, resolved.bookRow.id, docId,
          );
          if (!result.changes) throw new IdentityError(409, "知识库已变化，请刷新后重试");
          this.store.audit("kb.book.update", "kb_book", String(resolved.bookRow.id), { actor, documentId: docId });
        } else {
          this.store.run("UPDATE kb_books SET updated_at=?, version=version+1 WHERE id=?", ts, resolved.bookRow.id);
        }
        broken = this.refreshBookLinks(String(resolved.bookRow.id));
      }
      this.store.audit("kb.page.update", "memory", docId, {
        actor,
        bookId: resolved.bookRow ? String(resolved.bookRow.id) : null,
        version: nextVersion,
      });
      return broken;
    });

    const pageSlug = String(resolved.doc.page_slug ?? slugify(nextTitle, "page"));
    const warnings = this.buildPageWarnings(nextContent, pageSlug, brokenLinks);
    const page = this.readByDocumentId(docId);
    return { page, warnings };
  }

  /** Soft-deletes a page or an entire book. Verifies immutable approval snapshot inside transaction when provided. */
  deleteTarget(
    bookRef: string,
    pageRef?: string,
    expectedVersion?: number,
    actor = "owner",
    expectedSnapshot?: KbDeleteSnapshot,
    targetKind?: "book" | "legacy_doc",
    requiredScope?: "workspace" | "bot",
  ): { deleted: true; kind: "book" | "page"; title: string; count: number; bookDeleted: boolean } {
    const ts = now();

    if (expectedSnapshot) {
      return this.store.transaction(() => {
        if (expectedSnapshot.kind === "book") {
          const bookRow = this.store.get(
            "SELECT * FROM kb_books WHERE id=? AND workspace_id=? AND owner_user_id=? AND status='active'",
            expectedSnapshot.targetId,
            this.store.workspace,
            this.store.owner,
          );
          if (!bookRow || Number(bookRow.version) !== expectedSnapshot.version) {
            throw new IdentityError(409, "审批期间知识库已发生变化，已中止删除，请重新发起确认");
          }
          if (requiredScope && (bookRow.scope === "bot" ? "bot" : "workspace") !== requiredScope) {
            throw new Error("当前入口仅允许删除工作区共享知识库（scope=workspace）");
          }
          const hiddenPending = this.store.get(
            `SELECT COUNT(*) AS n FROM memory_documents d WHERE d.book_id=? AND d.status='active' AND NOT (${DOC_VISIBLE_SQL})`,
            bookRow.id,
          );
          if (Number(hiddenPending?.n ?? 0) > 0) {
            throw new Error("该知识库存在待删除复核中的页面，已中止整书删除，请在复核完成后重试");
          }
          const activePages = this.store
            .all("SELECT id FROM memory_documents WHERE book_id=? AND status='active' ORDER BY id", bookRow.id)
            .map((p) => String(p.id));
          const expectedPages = [...(expectedSnapshot.pageIds ?? [])].sort();
          if (activePages.length !== expectedPages.length || activePages.some((pid, i) => pid !== expectedPages[i])) {
            throw new IdentityError(409, "审批期间知识库页面清单已变化，已中止删除，请重新发起确认");
          }
          for (const docId of activePages) {
            this.softDeleteDocTx(docId, ts);
          }
          this.store.run("DELETE FROM kb_links WHERE book_id=?", bookRow.id);
          this.store.run("UPDATE kb_books SET status='deleted', index_document_id=NULL, version=version+1, updated_at=? WHERE id=?", ts, bookRow.id);
          this.store.audit("kb.book.delete", "kb_book", String(bookRow.id), {
            actor,
            pagesDeleted: activePages.length,
          });
          return { deleted: true as const, kind: "book" as const, title: String(bookRow.title), count: activePages.length, bookDeleted: true };
        }

        const docRow = this.store.get(
          `SELECT d.* FROM memory_documents d WHERE d.id=? AND d.workspace_id=? AND d.owner_user_id=? AND d.status='active' AND ${DOC_VISIBLE_SQL}`,
          expectedSnapshot.targetId,
          this.store.workspace,
          this.store.owner,
        );
        if (!docRow || Number(docRow.version) !== expectedSnapshot.version) {
          throw new IdentityError(409, "审批期间页面版本已发生变化，已中止删除，请重新发起确认");
        }
        if (requiredScope && (docRow.scope === "bot" ? "bot" : "workspace") !== requiredScope) {
          throw new Error("当前入口仅允许删除工作区共享知识库（scope=workspace）");
        }
        const liveBookId = docRow.book_id ? String(docRow.book_id) : null;
        if (liveBookId !== expectedSnapshot.bookId) {
          throw new IdentityError(409, "审批期间文档结构已发生变化（例如已升级为多页知识库），已中止删除，请重新发起确认");
        }
        const upd = this.store.run(
          "UPDATE memory_documents SET status='deleted', version=version+1, updated_at=? WHERE id=? AND version=? AND status='active'",
          ts,
          docRow.id,
          expectedSnapshot.version,
        );
        if (upd.changes !== 1) throw new IdentityError(409, "页面版本冲突，请重试");
        this.cleanupDeletedDocArtifactsTx(String(docRow.id));
        const bookDeleted = liveBookId ? this.syncBookAfterDocumentChange(liveBookId, String(docRow.id), true, ts) : true;
        this.store.audit("kb.page.delete", "memory", String(docRow.id), {
          actor,
          bookId: liveBookId,
          previousVersion: expectedSnapshot.version,
          bookDeleted,
        });
        return { deleted: true as const, kind: "page" as const, title: String(docRow.title), count: 1, bookDeleted };
      });
    }

    const wikiBook = targetKind === "legacy_doc" ? undefined : targetKind === "book" ? this.findWikiBookById(bookRef) : this.findWikiBookRow(bookRef);
    if (targetKind === "book" && !wikiBook) throw new IdentityError(409, "知识库已变化，请刷新后重试");
    if (wikiBook && !pageRef?.trim()) {
      return this.store.transaction(() => {
        const liveBook = this.store.get("SELECT * FROM kb_books WHERE id=? AND status='active'", wikiBook.id);
        if (!liveBook) throw new Error("知识库已不存在");
        if (requiredScope && (liveBook.scope === "bot" ? "bot" : "workspace") !== requiredScope) {
          throw new Error("当前入口仅允许删除工作区共享知识库（scope=workspace）");
        }
        if (expectedVersion !== undefined && Number(liveBook.version) !== expectedVersion) {
          throw new IdentityError(409, `知识库版本已变化（当前 v${liveBook.version}）`);
        }
        const hiddenPending = this.store.get(
          `SELECT COUNT(*) AS n FROM memory_documents d WHERE d.book_id=? AND d.status='active' AND NOT (${DOC_VISIBLE_SQL})`,
          wikiBook.id,
        );
        if (Number(hiddenPending?.n ?? 0) > 0) {
          throw new Error("该知识库存在待删除复核中的页面，请在复核完成后再执行整书删除");
        }
        const pages = this.store.all("SELECT id FROM memory_documents WHERE book_id=? AND status='active'", wikiBook.id);
        for (const p of pages) {
          this.softDeleteDocTx(String(p.id), ts);
        }
        this.store.run("DELETE FROM kb_links WHERE book_id=?", wikiBook.id);
        this.store.run("UPDATE kb_books SET status='deleted', index_document_id=NULL, version=version+1, updated_at=? WHERE id=?", ts, wikiBook.id);
        this.store.audit("kb.book.delete", "kb_book", String(wikiBook.id), {
          actor,
          pagesDeleted: pages.length,
        });
        return { deleted: true as const, kind: "book" as const, title: String(wikiBook.title), count: pages.length, bookDeleted: true };
      });
    }

    const resolved = this.resolvePage(bookRef, pageRef, targetKind);
    const actualScope = (resolved.bookRow?.scope ?? resolved.doc.scope) === "bot" ? "bot" : "workspace";
    if (requiredScope && actualScope !== requiredScope) {
      throw new Error("当前入口仅允许删除工作区共享知识库（scope=workspace）");
    }
    const docId = String(resolved.doc.id);
    const currentVersion = Number(resolved.doc.version);
    if (expectedVersion !== undefined && expectedVersion !== currentVersion) {
      throw new IdentityError(409, `页面版本已变化（当前 v${currentVersion}）`);
    }
    return this.store.transaction(() => {
      const res = this.store.run(
        "UPDATE memory_documents SET status='deleted', version=version+1, updated_at=? WHERE id=? AND version=? AND status='active'",
        ts,
        docId,
        currentVersion,
      );
      if (res.changes !== 1) throw new IdentityError(409, "页面版本冲突，请重试");
      this.cleanupDeletedDocArtifactsTx(docId);
      const bookDeleted = resolved.bookRow ? this.syncBookAfterDocumentChange(String(resolved.bookRow.id), docId, true, ts) : true;
      this.store.audit("kb.page.delete", "memory", docId, {
        actor,
        bookId: resolved.bookRow ? String(resolved.bookRow.id) : null,
        previousVersion: currentVersion,
        bookDeleted,
      });
      return { deleted: true as const, kind: "page" as const, title: String(resolved.doc.title), count: 1, bookDeleted };
    });
  }

  /** Keeps kb_books & kb_links consistent when a document belonging to a Wiki book is updated or deleted via any path. */
  syncBookAfterDocumentChange(bookId: string, docId: string, deleted: boolean, ts = now()): boolean {
    const bookRow = this.store.get("SELECT * FROM kb_books WHERE id=? AND status='active'", bookId);
    if (!bookRow) return false;
    if (deleted) {
      this.store.run("DELETE FROM kb_links WHERE from_document_id=? OR to_document_id=?", docId, docId);
      const remaining = this.store.all(
        "SELECT id FROM memory_documents WHERE book_id=? AND status='active' ORDER BY page_order ASC, created_at ASC",
        bookId,
      );
      if (!remaining.length) {
        this.store.run("DELETE FROM kb_links WHERE book_id=?", bookId);
        this.store.run("UPDATE kb_books SET status='deleted', index_document_id=NULL, updated_at=?, version=version+1 WHERE id=?", ts, bookId);
        return true;
      }
      if (String(bookRow.index_document_id ?? "") === docId) {
        this.store.run("UPDATE kb_books SET index_document_id=?, updated_at=?, version=version+1 WHERE id=?", remaining[0]!.id, ts, bookId);
      } else {
        this.store.run("UPDATE kb_books SET updated_at=?, version=version+1 WHERE id=?", ts, bookId);
      }
      this.refreshBookLinks(bookId);
      return false;
    }
    this.store.run("UPDATE kb_books SET updated_at=?, version=version+1 WHERE id=?", ts, bookId);
    this.refreshBookLinks(bookId);
    return false;
  }

  /** Returns the Table of Contents, page summaries, and link health for a book. */
  toc(bookRef: string): KbTocResult {
    const wikiBook = this.findWikiBookRow(bookRef);
    if (!wikiBook) {
      const legacy = this.findLegacyDocRow(bookRef);
      if (!legacy) throw new Error(`未找到知识库「${bookRef}」`);
      const book = this.listBooks().find((b) => b.id === String(legacy.id))!;
      const page: KbPageSummary = {
        id: String(legacy.id),
        bookId: String(legacy.id),
        slug: slugify(String(legacy.title), "doc"),
        title: String(legacy.title),
        summary: String(legacy.summary ?? ""),
        order: 0,
        isIndex: true,
        chars: String(legacy.content ?? "").length,
        version: Number(legacy.version ?? 1),
        updatedAt: Number(legacy.updated_at ?? 0),
        outLinkCount: 0,
        backLinkCount: 0,
      };
      return { book, indexPage: page, pages: [page], brokenLinks: [], orphanSlugs: [] };
    }

    const bookId = String(wikiBook.id);
    const book = this.listBooks().find((b) => b.id === bookId);
    if (!book) {
      throw new Error(`知识库「${wikiBook.title}」当前暂无可见页面（可能正在删除复核中）`);
    }
    const rows = this.store.all(
      `SELECT d.id, d.title, d.page_slug, d.page_order, d.summary, d.version, d.updated_at, c.content,
              (SELECT COUNT(*) FROM kb_links l JOIN memory_documents t ON t.id = l.to_document_id WHERE l.from_document_id = d.id AND t.status='active' AND ${docVisibleSql("t")}) AS out_count,
              (SELECT COUNT(*) FROM kb_links l JOIN memory_documents t ON t.id = l.from_document_id WHERE l.to_document_id = d.id AND t.status='active' AND ${docVisibleSql("t")}) AS back_count
       FROM memory_documents d
       JOIN memory_content c ON c.document_id = d.id
       WHERE d.book_id=? AND d.status='active' AND ${DOC_VISIBLE_SQL}
       ORDER BY (d.id = ?) DESC, d.page_order ASC, d.created_at ASC`,
      bookId,
      wikiBook.index_document_id ?? "",
    );

    const pages: KbPageSummary[] = rows.map((r) => ({
      id: String(r.id),
      bookId,
      slug: String(r.page_slug ?? slugify(String(r.title), "page")),
      title: String(r.title),
      summary: String(r.summary ?? ""),
      order: Number(r.page_order ?? 0),
      isIndex: String(r.id) === String(wikiBook.index_document_id ?? ""),
      chars: String(r.content ?? "").length,
      version: Number(r.version ?? 1),
      updatedAt: Number(r.updated_at ?? 0),
      outLinkCount: Number(r.out_count ?? 0),
      backLinkCount: Number(r.back_count ?? 0),
    }));

    const brokenLinks = this.computeBrokenLinks(bookId);
    const orphanSlugs = pages.filter((p) => !p.isIndex && p.backLinkCount === 0).map((p) => p.slug);
    return {
      book,
      indexPage: pages.find((p) => p.isIndex) ?? pages[0] ?? null,
      pages,
      brokenLinks,
      orphanSlugs,
    };
  }

  /** Reads a specific page (or index page) with resolved outLinks, backLinks, and brokenLinks. */
  read(bookRef: string, pageRef?: string, targetKind?: "book" | "legacy_doc"): KbPageDetail {
    const resolved = this.resolvePage(bookRef, pageRef, targetKind);
    return this.buildPageDetail(resolved.doc, resolved.bookRow);
  }

  /** Reads an active KB page directly by immutable document ID (immune to title/slug renames). */
  readByDocumentId(docId: string): KbPageDetail {
    const doc = this.store.get(
      `SELECT d.*, c.content FROM memory_documents d JOIN memory_content c ON c.document_id=d.id
       WHERE d.id=? AND d.workspace_id=? AND d.owner_user_id=? AND d.status='active' AND ${DOC_VISIBLE_SQL}`,
      docId,
      this.store.workspace,
      this.store.owner,
    );
    if (!doc) throw new Error("页面不存在或已删除");
    const bookRow = doc.book_id
      ? this.store.get("SELECT * FROM kb_books WHERE id=? AND status='active'", doc.book_id)
      : undefined;
    return this.buildPageDetail(doc, bookRow);
  }

  private buildPageDetail(doc: Row, bookRow?: Row): KbPageDetail {
    const docId = String(doc.id);
    const bookId = bookRow ? String(bookRow.id) : docId;
    const bookSlug = bookRow ? String(bookRow.slug) : slugify(String(doc.title), "doc");
    const bookTitle = bookRow ? String(bookRow.title) : String(doc.title);
    const pageSlug = String(doc.page_slug ?? slugify(String(doc.title), "page"));

    const outLinks = this.store
      .all(
        `SELECT l.to_document_id AS doc_id, l.link_text, l.kind, d.title, d.page_slug, b.slug AS book_slug
         FROM kb_links l
         JOIN memory_documents d ON d.id = l.to_document_id AND d.status='active' AND ${DOC_VISIBLE_SQL}
         LEFT JOIN kb_books b ON b.id = d.book_id
         WHERE l.from_document_id=?`,
        docId,
      )
      .map((r): KbLinkRef => ({
        documentId: String(r.doc_id),
        bookSlug: String(r.book_slug ?? bookSlug),
        pageSlug: String(r.page_slug ?? slugify(String(r.title), "page")),
        title: String(r.title),
        linkText: String(r.link_text || r.title),
        kind: (String(r.kind) as KbLinkRef["kind"]) || "ref",
      }));

    const backLinks = this.store
      .all(
        `SELECT l.from_document_id AS doc_id, l.link_text, l.kind, d.title, d.page_slug, b.slug AS book_slug
         FROM kb_links l
         JOIN memory_documents d ON d.id = l.from_document_id AND d.status='active' AND ${DOC_VISIBLE_SQL}
         LEFT JOIN kb_books b ON b.id = d.book_id
         WHERE l.to_document_id=?`,
        docId,
      )
      .map((r): KbLinkRef => ({
        documentId: String(r.doc_id),
        bookSlug: String(r.book_slug ?? bookSlug),
        pageSlug: String(r.page_slug ?? slugify(String(r.title), "page")),
        title: String(r.title),
        linkText: String(r.link_text || r.title),
        kind: (String(r.kind) as KbLinkRef["kind"]) || "ref",
      }));

    const brokenLinks = bookRow
      ? this.computeBrokenLinks(bookId).filter((b) => b.fromSlug === pageSlug).map((b) => b.target)
      : [];

    const content = String(doc.content ?? "");
    return {
      id: docId,
      bookId,
      bookSlug,
      bookTitle,
      slug: pageSlug,
      title: String(doc.title),
      summary: String(doc.summary ?? ""),
      order: Number(doc.page_order ?? 0),
      isIndex: bookRow ? String(bookRow.index_document_id ?? "") === docId : true,
      chars: content.length,
      version: Number(doc.version ?? 1),
      updatedAt: Number(doc.updated_at ?? 0),
      outLinkCount: outLinks.length,
      backLinkCount: backLinks.length,
      content,
      outLinks,
      backLinks,
      brokenLinks,
    };
  }

  /** Hybrid search across KB books & pages (FTS5 BM25 + document vectors + RRF + Rerank). */
  async search(query: string, bookRef?: string, limit = 10, signal?: AbortSignal, scope: "workspace" | "bot" | "all" = "workspace"): Promise<{
    hits: KbSearchHit[];
    vector: boolean;
    reranked: boolean;
    degraded: string[];
  }> {
    const cleanQuery = query.trim().slice(0, 500);
    if (!cleanQuery) return { hits: [], vector: false, reranked: false, degraded: [] };
    const topK = Math.max(1, Math.min(30, Math.round(limit)));

    let filterSql = `d.workspace_id=? AND d.owner_user_id=? AND d.status='active' AND ${DOC_VISIBLE_SQL}`;
    const filterArgs: Array<string | number> = [this.store.workspace, this.store.owner];
    if (scope !== "all") {
      filterSql += " AND d.scope=?";
      filterArgs.push(scope);
    }
    if (bookRef?.trim()) {
      const wiki = this.findWikiBookRow(bookRef);
      if (wiki) {
        filterSql += " AND d.book_id=?";
        filterArgs.push(String(wiki.id));
      } else {
        const legacy = this.findLegacyDocRow(bookRef);
        if (!legacy) return { hits: [], vector: false, reranked: false, degraded: [] };
        filterSql += " AND d.id=?";
        filterArgs.push(String(legacy.id));
      }
    }

    const terms = queryTerms(cleanQuery);
    const bm25Rows = this.lexicalDocRows(terms, filterSql, filterArgs, 40);
    const degraded: string[] = [];
    let vectorUsed = false;
    let queryVec: Float32Array | undefined;
    const vectorRanked: Array<{ row: Row; similarity: number }> = [];
    const embeddingCfg = this.retrievalConfig.embedding();
    if (embeddingCfg) {
      try {
        const { vectors } = await embedTexts(embeddingCfg, [cleanQuery], signal);
        const qVec = vectors[0];
        if (qVec) {
          queryVec = qVec;
          vectorUsed = true;
          const stored = this.store.all(
            `SELECT v.ref_id, v.vector, v.content_hash AS v_hash
             FROM memory_vectors v
             JOIN memory_documents d ON d.id = v.ref_id
             WHERE v.kind='document' AND v.model=? AND v.dims=? AND ${filterSql}`,
            embeddingCfg.model,
            qVec.length,
            ...filterArgs,
          );
          const scored: Array<{ id: string; vHash: string; similarity: number }> = [];
          for (const row of stored) {
            const vec = unpackVector(row.vector, qVec.length);
            if (!vec) continue;
            scored.push({
              id: String(row.ref_id),
              vHash: String(row.v_hash ?? ""),
              similarity: dot(qVec, vec),
            });
          }
          scored.sort((a, b) => b.similarity - a.similarity);
          const topScored = scored.slice(0, 50);
          if (topScored.length) {
            const placeholders = topScored.map(() => "?").join(",");
            const fullRows = this.store.all(
              `SELECT d.id, d.title, d.summary, d.version, d.updated_at, d.book_id, d.page_slug,
                      b.slug AS book_slug, b.title AS book_title, c.content
               FROM memory_documents d
               JOIN memory_content c ON c.document_id = d.id
               LEFT JOIN kb_books b ON b.id = d.book_id
               WHERE d.id IN (${placeholders}) AND d.status='active'`,
              ...topScored.map((s) => s.id),
            );
            const byId = new Map(fullRows.map((r) => [String(r.id), r]));
            for (const s of topScored) {
              const row = byId.get(s.id);
              if (!row) continue;
              const digest = hash(indexBody(String(row.title), String(row.content)).slice(0, EMBED_CHARS));
              if (s.vHash !== digest) continue;
              vectorRanked.push({ row, similarity: s.similarity });
            }
          }
        }
      } catch {
        degraded.push("embedding");
      }
    }

    const rerankCfg = this.retrievalConfig.rerank();
    const fused = new Map<string, { row: Row; score: number; stages: Set<string>; similarity?: number }>();
    bm25Rows.forEach((row, idx) => {
      const key = String(row.id);
      const entry = fused.get(key) ?? { row, score: 0, stages: new Set<string>() };
      entry.score += 1 / (RRF_K + idx + 1);
      entry.stages.add("bm25");
      fused.set(key, entry);
    });
    vectorRanked.slice(0, 40).forEach(({ row, similarity }, idx) => {
      const key = String(row.id);
      const entry = fused.get(key) ?? { row, score: 0, stages: new Set<string>() };
      entry.score += 1 / (RRF_K + idx + 1);
      entry.stages.add("vector");
      entry.similarity = similarity;
      fused.set(key, entry);
    });

    // Re-validate candidate documents AND their live book metadata (status, scope, visibility, version, book ownership)
    // before sending text to reranker and before returning hits after any await.
    const revalidateDocs = <T extends { row: Row }>(list: T[]): T[] => {
      if (!list.length) return [];
      const docIds = list.map((c) => String(c.row.id));
      const ph = docIds.map(() => "?").join(",");
      const liveRows = this.store.all(
        `SELECT d.id, d.version, d.book_id, b.status AS book_status, b.slug AS book_slug, b.title AS book_title
         FROM memory_documents d
         LEFT JOIN kb_books b ON b.id = d.book_id
         WHERE d.id IN (${ph}) AND ${filterSql}`,
        ...docIds,
        ...filterArgs,
      );
      const byId = new Map(liveRows.map((r) => [String(r.id), r]));
      const kept: T[] = [];
      for (const c of list) {
        const live = byId.get(String(c.row.id));
        if (!live) continue;
        if (Number(live.version ?? 1) !== Number(c.row.version ?? 1)) continue;
        if (String(live.book_id ?? "") !== String(c.row.book_id ?? "")) continue;
        if (live.book_id && live.book_status !== "active") continue;
        kept.push({
          ...c,
          row: {
            ...c.row,
            book_slug: live.book_slug ?? null,
            book_title: live.book_title ?? null,
          },
        });
      }
      return kept;
    };

    let candidates = revalidateDocs([...fused.values()].sort((a, b) => b.score - a.score).slice(0, 20));
    const bestChunkByDoc = new Map<string, ReturnType<typeof searchDocumentChunks>[number]>();
    if (candidates.length) {
      const chunkHits = searchDocumentChunks(
        this.store,
        candidates.map(({ row }) => ({ id: String(row.id), content: String(row.content ?? "") })),
        cleanQuery,
        { queryVector: queryVec, model: embeddingCfg?.model, maxPerDoc: 1 },
      );
      for (const ch of chunkHits) {
        if (!bestChunkByDoc.has(ch.documentId)) bestChunkByDoc.set(ch.documentId, ch);
      }
    }
    let reranked = false;
    if (rerankCfg && candidates.length > 0) {
      try {
        const docs = candidates.map(({ row }) => {
          const hit = bestChunkByDoc.get(String(row.id));
          return clipTokens(hit ? `${row.title}\n${hit.headingPath ? `${hit.headingPath}\n` : ""}${hit.content}` : `${row.title}\n${row.content}`, RERANK_DOC_TOKENS);
        });
        const { scores } = await rerankDocuments(rerankCfg, cleanQuery, docs, signal);
        reranked = true;
        candidates = revalidateDocs(
          candidates
            .map((c, idx) => {
              const s = scores[idx];
              if (typeof s === "number") c.stages.add("rerank");
              return { ...c, score: typeof s === "number" ? s : c.score };
            })
            .filter((c) => c.score >= RERANK_THRESHOLD)
            .sort((a, b) => b.score - a.score),
        );
      } catch {
        degraded.push("rerank");
        candidates = revalidateDocs(candidates);
      }
    }
    if (!reranked) {
      candidates = candidates.filter(
        (c) => c.stages.has("bm25") || (c.similarity !== undefined && c.similarity >= VECTOR_ONLY_MIN_SIMILARITY),
      );
    }

    const hits: KbSearchHit[] = candidates.slice(0, topK).map(({ row, score, stages }) => {
      const chunkHit = bestChunkByDoc.get(String(row.id));
      return {
        bookId: String(row.book_id ?? row.id),
        bookSlug: String(row.book_slug ?? slugify(String(row.title), "doc")),
        bookTitle: String(row.book_title ?? row.title),
        documentId: String(row.id),
        pageSlug: String(row.page_slug ?? slugify(String(row.title), "page")),
        pageTitle: String(row.title),
        summary: String(row.summary ?? ""),
        snippet: chunkHit ? chunkHit.content : makeSnippet(String(row.content ?? ""), cleanQuery),
        score: Number(score.toFixed(4)),
        stages: [...stages],
        version: Number(row.version ?? 1),
        updatedAt: Number(row.updated_at ?? 0),
      };
    });

    return { hits, vector: vectorUsed, reranked, degraded };
  }

  /** Describes and snapshots the exact immutable target for Delete confirmation cards without mutating state. */
  previewDelete(bookRef: string, pageRef?: string, targetKind?: "book" | "legacy_doc", requiredScope?: "workspace" | "bot"): KbDeleteSnapshot {
    const wikiBook = targetKind === "legacy_doc" ? undefined : targetKind === "book" ? this.findWikiBookById(bookRef) : this.findWikiBookRow(bookRef);
    if (targetKind === "book" && !wikiBook) throw new IdentityError(409, "知识库已变化，请刷新后重试");
    if (wikiBook && !pageRef?.trim()) {
      if (requiredScope && (wikiBook.scope === "bot" ? "bot" : "workspace") !== requiredScope) {
        throw new Error("当前入口仅允许删除工作区共享知识库（scope=workspace）");
      }
      const hiddenPending = this.store.get(
        `SELECT COUNT(*) AS n FROM memory_documents d WHERE d.book_id=? AND d.status='active' AND NOT (${DOC_VISIBLE_SQL})`,
        wikiBook.id,
      );
      if (Number(hiddenPending?.n ?? 0) > 0) {
        throw new Error("该知识库存在待删除复核中的页面，请在复核完成后再执行整书删除");
      }
      const pages = this.store.all(
        `SELECT d.id, d.title FROM memory_documents d WHERE d.book_id=? AND d.status='active' AND ${DOC_VISIBLE_SQL} ORDER BY d.page_order ASC, d.id ASC`,
        wikiBook.id,
      );
      const pageIds = pages.map((p) => String(p.id)).sort();
      return {
        kind: "book",
        targetId: String(wikiBook.id),
        bookId: String(wikiBook.id),
        version: Number(wikiBook.version ?? 1),
        pageIds,
        title: String(wikiBook.title),
        detail: `将删除整本知识库「${wikiBook.title}」（v${wikiBook.version}，含 ${pages.length} 篇页面${pages.length ? `：${pages.slice(0, 5).map((p) => p.title).join("、")}${pages.length > 5 ? "…" : ""}` : ""}）并清理检索索引。`,
      };
    }
    const resolved = this.resolvePage(bookRef, pageRef, targetKind);
    const actualScope = (resolved.bookRow?.scope ?? resolved.doc.scope) === "bot" ? "bot" : "workspace";
    if (requiredScope && actualScope !== requiredScope) {
      throw new Error("当前入口仅允许删除工作区共享知识库（scope=workspace）");
    }
    const title = String(resolved.doc.title);
    const version = Number(resolved.doc.version);
    const bookName = resolved.bookRow ? String(resolved.bookRow.title) : title;
    return {
      kind: resolved.bookRow ? "page" : "legacy_doc",
      targetId: String(resolved.doc.id),
      bookId: resolved.bookRow ? String(resolved.bookRow.id) : null,
      version,
      title,
      detail: `将删除知识库「${bookName}」中的页面「${title}」（v${version}，${String(resolved.doc.content ?? "").length} 字符）并清理检索索引。`,
    };
  }

  private validateScopeBotId(scope: "workspace" | "bot", botId?: string | null): string | null {
    if (scope !== "bot") return null;
    const candidate = typeof botId === "string" ? botId.trim() : "";
    if (!candidate) throw new Error("scope='bot' 时必须指定有效的 botId");
    const exists = this.store.get(
      "SELECT id FROM bots WHERE id=? AND status!='deleted' AND workspace_id=? AND owner_user_id=?",
      candidate,
      this.store.workspace,
      this.store.owner,
    );
    if (!exists) throw new Error("指定的助手不存在或已删除");
    return candidate;
  }

  private hasActiveBookTitle(title: string, excludeBookId?: string): boolean {
    const target = title.trim().toLowerCase();
    const rows = this.store.all(
      "SELECT id, title FROM kb_books WHERE workspace_id=? AND owner_user_id=? AND status='active'",
      this.store.workspace,
      this.store.owner,
    );
    return rows.some((row) => String(row.id) !== excludeBookId && String(row.title).trim().toLowerCase() === target);
  }

  private hasActivePageTitle(bookId: string, title: string, excludeDocId?: string): boolean {
    const target = title.trim().toLowerCase();
    const rows = this.store.all(
      "SELECT id, title FROM memory_documents WHERE book_id=? AND status='active'",
      bookId,
    );
    return rows.some((row) => String(row.id) !== excludeDocId && String(row.title).trim().toLowerCase() === target);
  }

  private allocateUniqueBookSlug(baseSlug: string): string {
    let candidate = baseSlug;
    let suffix = 2;
    while (
      this.store.get(
        "SELECT id FROM kb_books WHERE workspace_id=? AND owner_user_id=? AND slug=? AND status='active'",
        this.store.workspace,
        this.store.owner,
        candidate,
      )
    ) {
      candidate = `${baseSlug.slice(0, 58)}-${suffix++}`;
    }
    return candidate;
  }

  private cleanupDeletedDocArtifactsTx(docId: string): void {
    this.store.run("DELETE FROM memory_search WHERE document_id=?", docId);
    dropVectors(this.store, "document", docId);
    dropDocumentChunksTx(this.store, docId);
    this.store.run("DELETE FROM assistant_topic_members WHERE kind='document' AND ref_id=?", docId);
    this.store.run("DELETE FROM assistant_topic_member_scan WHERE kind='document' AND ref_id=?", docId);
    retractWorkspaceMemoriesTx(this.store, findDocMirrorMemoryIds(this.store, docId), "delete");
    invalidateTaskRecalls(this.store, [`memory:${docId}`]);
  }

  private softDeleteDocTx(docId: string, ts: number): void {
    this.store.run("UPDATE memory_documents SET status='deleted', version=version+1, updated_at=? WHERE id=? AND status='active'", ts, docId);
    this.cleanupDeletedDocArtifactsTx(docId);
  }

  private buildPageWarnings(content: string, pageSlug: string, brokenLinks: Array<{ fromSlug: string; target: string }>): string[] {
    const warnings: string[] = [];
    if (content.length > WIKI_PAGE_SOFT_WARN_CHARS) {
      warnings.push(
        `当前页正文已达 ${content.length} 字符（建议每页 2,000–6,000 字符），推荐按 LLM Wiki 思路拆分为多个专题页并用 [[页标识]] 互相索引。`,
      );
    }
    const pageBroken = brokenLinks.filter((b) => b.fromSlug === pageSlug).map((b) => b.target);
    if (pageBroken.length) {
      warnings.push(`检测到未解析的双链目标：${pageBroken.slice(0, 12).join("、")}${pageBroken.length > 12 ? ` 等 ${pageBroken.length} 处` : ""}`);
    }
    return warnings;
  }

  private findWikiBookById(bookId: string): Row | undefined {
    const clean = bookId.trim();
    if (!clean) return undefined;
    return this.store.get(
      "SELECT * FROM kb_books WHERE workspace_id=? AND owner_user_id=? AND status='active' AND id=?",
      this.store.workspace,
      this.store.owner,
      clean,
    );
  }

  private findLegacyDocById(docId: string): Row | undefined {
    const clean = docId.trim();
    if (!clean) return undefined;
    return this.store.get(
      `SELECT d.*, c.content FROM memory_documents d JOIN memory_content c ON c.document_id=d.id
       WHERE d.workspace_id=? AND d.owner_user_id=? AND d.status='active' AND d.book_id IS NULL AND d.id=? AND ${DOC_VISIBLE_SQL}`,
      this.store.workspace,
      this.store.owner,
      clean,
    );
  }

  /** Strict precedence resolution: exact ID -> exact case-insensitive slug -> unique case-insensitive title. */
  private findWikiBookRow(ref: string): Row | undefined {
    const clean = ref.trim();
    if (!clean) return undefined;
    const byId = this.findWikiBookById(clean);
    if (byId) return byId;
    const bySlug = this.store.get(
      "SELECT * FROM kb_books WHERE workspace_id=? AND owner_user_id=? AND status='active' AND lower(slug)=lower(?)",
      this.store.workspace,
      this.store.owner,
      clean,
    );
    if (bySlug) return bySlug;
    const byTitle = this.store.all(
      "SELECT * FROM kb_books WHERE workspace_id=? AND owner_user_id=? AND status='active' AND lower(title)=lower(?)",
      this.store.workspace,
      this.store.owner,
      clean,
    );
    if (byTitle.length > 1) throw new Error(`存在多个同名知识库「${clean}」，请改用唯一 slug 或 ID 指定`);
    return byTitle[0];
  }

  private findLegacyDocRow(ref: string): Row | undefined {
    const clean = ref.trim();
    if (!clean) return undefined;
    const rows = this.store.all(
      `SELECT d.*, c.content FROM memory_documents d JOIN memory_content c ON c.document_id=d.id
       WHERE d.workspace_id=? AND d.owner_user_id=? AND d.status='active' AND d.book_id IS NULL AND ${DOC_VISIBLE_SQL}`,
      this.store.workspace,
      this.store.owner,
    );
    const byId = rows.find((r) => String(r.id) === clean);
    if (byId) return byId;
    const lower = clean.toLowerCase();
    const byTitle = rows.filter((r) => String(r.title).toLowerCase() === lower);
    if (byTitle.length > 1) throw new Error(`存在多篇同名文档「${clean}」，请改用文档 ID 指定`);
    if (byTitle.length === 1) return byTitle[0];
    const byDerivedSlug = rows.filter((r) => slugify(String(r.title), "doc") === lower);
    if (byDerivedSlug.length > 1) throw new Error(`标识「${clean}」匹配到多篇文档，请改用文档 ID 指定`);
    return byDerivedSlug[0];
  }

  /** Must be invoked inside an existing store.transaction(). */
  private promoteLegacyDocumentTx(doc: Row): Row {
    if (isNexAgentDecisionDoc(doc)) {
      throw new Error("自动生成的项目决定文档为系统聚合视图，不支持升级或添加子页面");
    }
    const bookId = id();
    const title = String(doc.title);
    const slug = this.allocateUniqueBookSlug(slugify(title, "book"));
    const ts = now();
    this.store.insert("kb_books", {
      id: bookId,
      ...this.store.scope(),
      slug,
      title,
      description: "",
      scope: doc.scope === "bot" ? "bot" : "workspace",
      bot_id: doc.scope === "bot" ? doc.bot_id : null,
      cover: null,
      index_document_id: String(doc.id),
      status: "active",
      version: 1,
      created_at: Number(doc.created_at ?? ts),
      updated_at: ts,
    });
    this.store.run(
      "UPDATE memory_documents SET book_id=?, page_slug='index', page_order=0 WHERE id=?",
      bookId,
      doc.id,
    );
    this.moveReadingTx(doc, bookId);
    return this.store.get("SELECT * FROM kb_books WHERE id=?", bookId)!;
  }

  private moveReadingTx(doc: Row, bookId: string) {
    const item = { id: "document:" + doc.id, title: String(doc.title), content: String(doc.content) };
    const scope = doc.scope === "bot" ? "bot" : "workspace";
    const oldBook = anchor("book", scope === "bot" ? "bot:" + doc.bot_id : scope, item.id);
    const rows = this.store.all("SELECT * FROM library_reading WHERE book_id=?", oldBook);
    if (!rows.length) return;
    const revisions = new Map(rows.map(row => [row.chapter_id, row.seen_revision]));
    const seen = documentParts(item).every(({ id, section }) =>
      revisions.get(id) === revisionFor(id, scope, documentBlocks(section.text, [])));
    const { chapter, revision, blocks } = pageAnchors(bookId, String(doc.id), scope, item.content);
    const openedTimes = rows
      .filter(row => row.opened_at !== null && row.opened_at !== undefined)
      .map(row => Number(row.opened_at))
      .filter(Number.isFinite);
    const openedAt = openedTimes.length ? Math.max(...openedTimes) : null;
    const positionBlock = openedAt !== null ? (blocks[0] ?? null) : null;
    const positionOffset = positionBlock !== null ? 0 : null;
    this.store.run("DELETE FROM library_reading WHERE book_id=?", oldBook);
    this.store.run(
      "INSERT INTO library_reading(chapter_id,book_id,saved,seen_revision,seen_blocks,position_block,position_offset,opened_at) VALUES(?,?,?,?,?,?,?,?)",
      chapter, bookId, rows.some(row => row.saved) ? 1 : 0, seen ? revision : null,
      seen ? JSON.stringify(blocks) : null, positionBlock, positionOffset, openedAt,
    );
  }

  private resolvePage(bookRef: string, pageRef?: string, targetKind?: "book" | "legacy_doc"): { bookRow?: Row; doc: Row } {
    if (targetKind === "legacy_doc") {
      const legacy = this.findLegacyDocById(bookRef);
      if (!legacy) throw new IdentityError(409, "文档已变化或已升级，请刷新后重试");
      return { doc: legacy };
    }
    const wikiBook = targetKind === "book" ? this.findWikiBookById(bookRef) : this.findWikiBookRow(bookRef);
    if (!wikiBook) {
      if (targetKind === "book") throw new IdentityError(409, "知识库已变化，请刷新后重试");
      const legacy = this.findLegacyDocRow(bookRef);
      if (!legacy) throw new Error(`未找到知识库「${bookRef}」`);
      const requested = pageRef?.trim();
      if (requested) {
        const lower = requested.toLowerCase();
        const matchesLegacy =
          requested === String(legacy.id) ||
          lower === "index" ||
          lower === String(legacy.title).toLowerCase() ||
          lower === slugify(String(legacy.title), "doc");
        if (!matchesLegacy) {
          throw new Error(`单篇知识库「${legacy.title}」中不存在页面「${requested}」`);
        }
      }
      return { doc: legacy };
    }
    const pages = this.store.all(
      `SELECT d.*, c.content FROM memory_documents d JOIN memory_content c ON c.document_id=d.id
       WHERE d.book_id=? AND d.status='active' AND ${DOC_VISIBLE_SQL} ORDER BY d.page_order ASC, d.created_at ASC`,
      wikiBook.id,
    );
    if (!pages.length) throw new Error(`知识库「${wikiBook.title}」暂无页面`);
    if (!pageRef?.trim()) {
      const indexDoc = pages.find((p) => String(p.id) === String(wikiBook.index_document_id ?? "")) ?? pages[0]!;
      return { bookRow: wikiBook, doc: indexDoc };
    }
    const raw = pageRef.trim();
    const byId = pages.find((p) => String(p.id) === raw);
    if (byId) return { bookRow: wikiBook, doc: byId };
    if (targetKind === "book") {
      throw new IdentityError(409, "页面已变化或已删除，请刷新后重试");
    }
    const target = raw.toLowerCase();
    const bySlug = pages.find((p) => String(p.page_slug ?? "").toLowerCase() === target);
    if (bySlug) return { bookRow: wikiBook, doc: bySlug };
    const byTitle = pages.filter((p) => String(p.title).trim().toLowerCase() === target);
    if (byTitle.length > 1) throw new Error(`知识库「${wikiBook.title}」中存在多个同名页面「${raw}」，请改用页标识或 ID`);
    if (byTitle.length === 1) return { bookRow: wikiBook, doc: byTitle[0]! };
    throw new Error(`知识库「${wikiBook.title}」中未找到页面「${pageRef}」`);
  }

  private refreshBookLinks(bookId: string): Array<{ fromSlug: string; target: string }> {
    // Maintain persistent graph edges across all active pages (including pages temporarily hidden by a pending
    // chat-deletion review, so deciding "keep" preserves their links). Read/TOC queries apply DOC_VISIBLE_SQL.
    refreshBookLinksTx(this.store, bookId);
    return this.computeBrokenLinks(bookId);
  }

  private computeBrokenLinks(bookId: string): Array<{ fromSlug: string; target: string }> {
    const pages = this.store.all(
      `SELECT d.id, d.title, d.page_slug, c.content
       FROM memory_documents d JOIN memory_content c ON c.document_id = d.id
       WHERE d.book_id=? AND d.status='active' AND ${DOC_VISIBLE_SQL}`,
      bookId,
    );
    const resolveTarget = resolvePageId(pages);
    const broken: Array<{ fromSlug: string; target: string }> = [];
    for (const p of pages) {
      const fromSlug = String(p.page_slug ?? slugify(String(p.title), "page"));
      for (const link of extractWikiLinks(String(p.content ?? ""))) {
        if (!resolveTarget(link.target)) broken.push({ fromSlug, target: link.target });
      }
    }
    return broken;
  }

  private async embedDocument(docId: string, expectedVersion: number, title: string, content: string): Promise<void> {
    const cfg = this.retrievalConfig.embedding();
    if (!cfg) return;
    const startFingerprint = this.retrievalConfig.embeddingFingerprint(cfg);
    const input = indexBody(title, content).slice(0, EMBED_CHARS);
    if (!input.trim()) return;
    const digest = hash(input);
    const preCurrent = this.store.get(
      `SELECT d.status, d.version, d.title, c.content
       FROM memory_documents d JOIN memory_content c ON c.document_id=d.id
       WHERE d.id=? AND d.status='active' AND ${DOC_VISIBLE_SQL}`,
      docId,
    );
    if (!preCurrent || Number(preCurrent.version) !== expectedVersion) return;
    if (hash(indexBody(String(preCurrent.title ?? ""), String(preCurrent.content ?? "")).slice(0, EMBED_CHARS)) !== digest) return;
    const { vectors } = await embedTexts(cfg, [input]);
    const vec = vectors[0];
    if (!vec) return;
    this.store.transaction(() => {
      const liveCfg = this.retrievalConfig.embedding();
      if (
        !liveCfg ||
        this.retrievalConfig.embeddingFingerprint(liveCfg) !== startFingerprint ||
        (liveCfg.dimensions && liveCfg.dimensions !== vec.length)
      ) {
        return;
      }
      const current = this.store.get(
        `SELECT d.status, d.version, d.title, c.content
         FROM memory_documents d JOIN memory_content c ON c.document_id=d.id
         WHERE d.id=? AND d.status='active' AND ${DOC_VISIBLE_SQL}`,
        docId,
      );
      if (!current || Number(current.version) !== expectedVersion) return;
      const liveDigest = hash(indexBody(String(current.title ?? ""), String(current.content ?? "")).slice(0, EMBED_CHARS));
      if (liveDigest !== digest) return;
      // Write through shared storeVector so vectorCache(store) is invalidated for all assistants.
      storeVector(this.store, { kind: "document", refId: docId, hash: digest }, cfg.model, vec, now());
    });
    await embedSingleDocumentChunks(this.store, this.retrievalConfig, docId, expectedVersion).catch(() => {});
  }

  private lexicalDocRows(
    terms: { long: string[]; short: string[] },
    filterSql: string,
    filterArgs: Array<string | number>,
    limit: number,
  ): Row[] {
    if (terms.long.length) {
      return this.store.all(
        `SELECT d.id, d.title, d.summary, d.version, d.updated_at, d.book_id, d.page_slug,
                b.slug AS book_slug, b.title AS book_title, c.content
         FROM memory_search
         JOIN memory_documents d ON d.id = memory_search.document_id
         JOIN memory_content c ON c.document_id = d.id
         LEFT JOIN kb_books b ON b.id = d.book_id
         WHERE memory_search MATCH ? AND ${filterSql}
         ORDER BY bm25(memory_search, 0.0, 4.0, 1.0) LIMIT ?`,
        matchExpression(terms.long),
        ...filterArgs,
        limit,
      );
    }
    if (!terms.short.length) return [];
    const likes = terms.short.map((t) => `%${t.replace(/[\\%_]/g, "\\$&")}%`);
    const clause = likes.map(() => "(memory_search.title LIKE ? ESCAPE '\\' OR memory_search.content LIKE ? ESCAPE '\\')").join(" OR ");
    return this.store.all(
      `SELECT d.id, d.title, d.summary, d.version, d.updated_at, d.book_id, d.page_slug,
              b.slug AS book_slug, b.title AS book_title, c.content
       FROM memory_search
       JOIN memory_documents d ON d.id = memory_search.document_id
       JOIN memory_content c ON c.document_id = d.id
       LEFT JOIN kb_books b ON b.id = d.book_id
       WHERE (${clause}) AND ${filterSql}
       ORDER BY d.updated_at DESC LIMIT ?`,
      ...likes.flatMap((l) => [l, l]),
      ...filterArgs,
      limit,
    );
  }
}
