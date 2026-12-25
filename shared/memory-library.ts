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
  /** Written by the owner or imported (`document`), or the book form of memories, which `MemoryFeed` lists one by one. */
  kind?: "document" | "memory";
  /** The first words of a document of one page. */
  preview?: string;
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
  /** Id of the `MemoryEntry` this hit is in; absent for documents. */
  memoryId?: string;
}
/** What the memories are sorted by: the user, a project, or neither. */
export interface MemoryProject {
  key: string;
  kind: "me" | "project" | "daily";
  name: string;
  cover: LibraryCover;
  count: number;
  merged?: { key: string; name: string }[];
}
export type MemoryAction = "fix" | "move" | "delete";
export interface MemoryEntry {
  id: string;
  /** Key of its `MemoryProject`. */
  project: string;
  title: string;
  /** One sentence. Empty when the title says it all. */
  conclusion: string;
  /** What is still missing. Empty when nothing is. */
  open: string;
  updatedAt: number;
  saved: boolean;
  scope: MemoryLibraryItem["scope"];
  /** Who uses it, when that is not every assistant. */
  assistants: string[];
  can: MemoryAction[];
}
/** GET memories. `items` are newest first; `projects` are in display order and include empty ones only for `me`. */
export interface MemoryFeed {
  enabled: boolean;
  revision: string;
  projects: MemoryProject[];
  items: MemoryEntry[];
}
/** `label` is the short tag at the end of a line: 你定的 / 你同意的 / 查明 12/23. `mine`: the user said or agreed to it. */
export interface MemoryLine {
  text: string;
  label: string;
  mine: boolean;
}
/** The conversation a memory comes from. `sessionKey` opens a coding session that still exists. */
export interface MemoryOrigin {
  title: string;
  at: number;
  sessionKey?: string;
}
/** GET memory?id= */
export interface MemoryDetail extends MemoryEntry {
  /** Either `sections`, or `blocks` when the text is not made of plain lines. Both are empty for a memory of one line. */
  sections: { title: string; lines: MemoryLine[] }[];
  blocks: LibraryBlock[];
  origins: MemoryOrigin[];
  /** Unclipped editable text for fixable entries (all fixable matter pages, notes, memories and core lines). */
  editableText?: string;
  /** Its page in a book: what the editor and sharing work on. */
  page?: { bookId: string; chapterId: string; documentId: string };
}

/** The whole text, or a list of phrases of which only those that suit the chat are given. */
export type LibraryShareUsage = "full" | "phrases";
/** A group chat an assistant is in, and whether and how it may use one document. */
export interface LibraryShareGroup {
  appId: string;
  chatId: string;
  name: string;
  assistant: string;
  shared: boolean;
  usage: LibraryShareUsage;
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

/** Paths relative to /api/memory/library/. Only collected, shelf, book, memories and memory are GET requests. */
export interface LibraryRequests {
  collected: { response: { total: number; items: { id: string; title: string; source: string; updatedAt: number }[] } };
  "delete-memory": { body: { id: string }; response: { ok: true } };
  memories: { response: MemoryFeed };
  memory: { query: { id: string }; response: MemoryDetail };
  /** Without `project` it is kept as loose. Key `me` keeps it as a fact about the user. */
  "memory-add": { body: { text: string; project?: string }; response: { ok: true; id: string } };
  /** Replaces what the memory says. The id can change. */
  "memory-fix": { body: { id: string; text: string; replace?: boolean }; response: { ok: true; id: string } };
  /** To an existing project by key, or to a new one by name. */
  "memory-move": { body: { id: string; project?: string; name?: string }; response: { ok: true; project: string } };
  "memory-save": { body: { id: string; saved: boolean }; response: { ok: true } };
  /** Nothing is missing any more: clears `open`. */
  "memory-done": { body: { id: string }; response: { ok: true } };
  "memory-delete": { body: { id: string }; response: { ok: true } };
  "project-update": { body: { key: string; name?: string; cover?: LibraryCover }; response: { ok: true } };
  "project-merge": { body: { key: string; into: string }; response: { ok: true } };
  "project-unmerge": { body: { key: string }; response: { ok: true; key: string } };
  "project-delete": { body: { key: string }; response: { ok: true } };
  shelf: { response: MemoryShelf };
  book: { query: { bookId: string }; response: LibraryBook };
  search: { body: { query: string }; response: { hits: LibrarySearchHit[] } };
  sources: { body: { bookId: string; revision: string }; response: { sources: LibrarySource[] } };
  "reading-state": { body: LibraryReadingUpdate | { initialize: string }; response: { ok: true } };
  options: { body: { composeEnabled: boolean }; response: { ok: true } };
  shares: { body: { documentId: string; appId: string; chatId: string; shared: boolean; usage?: LibraryShareUsage; confirmed?: boolean }; response: LibraryShares };
  "create-book": { body: { title: string; slug?: string; description?: string; cover?: LibraryCover; indexContent?: string }; response: { ok: true; bookId: string; slug: string; warnings: string[] } };
  "create-page": { body: { book: string; targetKind?: "book" | "legacy_doc"; title: string; slug?: string; content: string; summary?: string; isIndex?: boolean; order?: number }; response: { ok: true; bookId: string; documentId: string; chapterId?: string; pageSlug: string; version: number; warnings: string[] } };
  "update-book": { body: { book: string; title?: string; cover?: LibraryCover; content?: string; expectedVersion?: number }; response: { ok: true; bookId: string; documentId: string; version: number; warnings: string[] } };
  "update-page": { body: { book: string; targetKind?: "book" | "legacy_doc"; page?: string; title?: string; content?: string; summary?: string; order?: number; expectedVersion?: number }; response: { ok: true; documentId: string; version: number; warnings: string[] } };
  delete: { body: { book: string; targetKind?: "book" | "legacy_doc"; page?: string; expectedVersion?: number }; response: { ok: true; kind: "book" | "page"; count: number; bookDeleted: boolean } };
}
