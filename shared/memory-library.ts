export interface MemoryEvidence {
  content: string;
  origin: "user" | "assistant" | "tool" | "conversation";
  assistant: string;
  updatedAt: number;
}

export interface MemoryLibraryItem {
  id: string;
  kind: "core" | "topic" | "fact" | "experience" | "document";
  title: string;
  content: string;
  preview?: string;
  updatedAt: number;
  origin: MemoryEvidence["origin"] | "core" | "summary" | "nexagent" | "manual";
  scope: "workspace" | "bot" | "restricted";
  assistants: string[];
  evidence: MemoryEvidence[];
  pending?: boolean;
}

export interface MemoryLibrarySnapshot {
  canDeleteMemory?: boolean;
  enabled: boolean;
  items: MemoryLibraryItem[];
}

export type LibraryCover = "me" | "nex" | "invest" | "work" | "tech" | "travel" | "read" | "notes";
export interface LibraryPosition {
  chapterId: string;
  blockId: string;
  /** Fraction of the block above the visible area, independent of font size. */
  offset: number;
}
export interface LibraryWikiLink {
  bookId: string;
  bookSlug: string;
  chapterId: string;
  pageSlug: string;
  title: string;
  linkText: string;
}
export interface LibraryChapterSummary {
  id: string;
  title: string;
  revision: string;
  updatedAt: number;
  contributors: string[];
  saved: boolean;
  unread: boolean;
  documentId?: string;
  pageSlug?: string;
  version?: number;
  summary?: string;
  isIndex?: boolean;
}
export interface LibraryBookSummary {
  id: string;
  title: string;
  cover: LibraryCover;
  scope: MemoryLibraryItem["scope"];
  revision: string;
  updatedAt: number;
  chapters: LibraryChapterSummary[];
  position?: LibraryPosition;
  bookSlug?: string;
  wikiBook?: boolean;
  editable?: boolean;
}
export interface MemoryShelf {
  enabled: boolean;
  composeEnabled: boolean;
  needsBaseline?: boolean;
  remindersAvailable?: boolean;
  revision: string;
  pendingCount: number;
  books: LibraryBookSummary[];
}
export interface LibraryBlock {
  id: string;
  kind: "heading" | "paragraph" | "quote" | "code" | "list" | "ordered" | "table" | "callout" | "template" | "checklist";
  /** Plain text, optionally containing inline **emphasis** and `code`; never HTML. */
  text: string;
  /** First row is the table header. Lists have one cell per row. */
  rows?: string[][];
  sourceIds: string[];
}
export interface LibraryChapter extends LibraryChapterSummary {
  blocks: LibraryBlock[];
  changedBlockIds: string[];
  rawContent?: string;
  outLinks?: LibraryWikiLink[];
  backLinks?: LibraryWikiLink[];
}
export interface LibraryBook extends LibraryBookSummary {
  chapters: LibraryChapter[];
  memoryCount: number;
  documentCount: number;
  /** Document-wide numbering in order of first appearance. */
  sourceIds: string[];
  related: { bookId: string; chapterId: string; title: string }[];
}
export interface LibrarySource {
  id: string;
  chapterId: string;
  origin: MemoryLibraryItem["origin"];
  title: string;
  contributor?: string;
  updatedAt: number;
  content: string;
  /** Only verbatim material from a verified user message. */
  quote?: string;
}
export interface LibrarySearchHit {
  title: string;
  snippet: string;
  bookId?: string;
  chapterId?: string;
  blockId?: string;
  sourceId?: string;
  /** A memory which does not yet belong to a book. */
  itemId?: string;
}
/** A group chat an assistant is in, and whether it may use one document. */
export interface LibraryShareGroup {
  appId: string;
  chatId: string;
  name: string;
  assistant: string;
  shared: boolean;
}
export interface LibraryShares {
  documentId: string;
  title: string;
  /** What makes the document sensitive; opening it then needs a confirmation, once. */
  sensitiveWords: string[];
  groups: LibraryShareGroup[];
}
export interface LibraryReadingUpdate {
  bookId: string;
  chapterId: string;
  revision: string;
  saved?: boolean;
  seen?: boolean;
  position?: { blockId: string; offset: number };
}

/** Paths relative to /api/memory/library/. Only shelf and book are GET requests. */
export interface LibraryRequests {
  collected: { response: { total: number; items: { id: string; title: string; source: string; updatedAt: number }[] } };
  "delete-memory": { body: { id: string }; response: { ok: true } };
  shelf: { response: MemoryShelf };
  book: { query: { bookId: string }; response: LibraryBook };
  search: { body: { query: string }; response: { hits: LibrarySearchHit[] } };
  sources: { body: { bookId: string; revision: string }; response: { sources: LibrarySource[] } };
  "reading-state": { body: LibraryReadingUpdate | { initialize: string }; response: { ok: true } };
  options: { body: { composeEnabled: boolean }; response: { ok: true } };
  shares: { body: { documentId: string; appId: string; chatId: string; shared: boolean; confirmed?: boolean }; response: LibraryShares };
  "create-book": { body: { title: string; slug?: string; description?: string; cover?: LibraryCover; indexContent?: string }; response: { ok: true; bookId: string; slug: string; warnings: string[] } };
  "create-page": { body: { book: string; targetKind?: "book" | "legacy_doc"; title: string; slug?: string; content: string; summary?: string; isIndex?: boolean; order?: number }; response: { ok: true; bookId: string; documentId: string; chapterId?: string; pageSlug: string; version: number; warnings: string[] } };
  "update-book": { body: { book: string; title?: string; cover?: LibraryCover; content?: string; expectedVersion?: number }; response: { ok: true; bookId: string; documentId: string; version: number; warnings: string[] } };
  "update-page": { body: { book: string; targetKind?: "book" | "legacy_doc"; page?: string; title?: string; content?: string; summary?: string; order?: number; expectedVersion?: number }; response: { ok: true; documentId: string; version: number; warnings: string[] } };
  delete: { body: { book: string; targetKind?: "book" | "legacy_doc"; page?: string; expectedVersion?: number }; response: { ok: true; kind: "book" | "page"; count: number; bookDeleted: boolean } };
}
