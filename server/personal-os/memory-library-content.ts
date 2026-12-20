import type { LibraryBlock, LibraryCover, LibrarySource, MemoryLibraryItem } from "../../shared/memory-library.ts";
import type { LibraryMaterial } from "./memory-library.ts";
import { hash } from "./store.ts";

export type Passage = Omit<LibraryBlock, "id">;
export interface ChapterInput {
  id: string;
  title: string;
  material: LibraryMaterial;
  sources: LibrarySource[];
  paragraphs: Passage[];
  fingerprint: string;
  documentId?: string;
  pageSlug?: string;
  pageOrder?: number;
  isIndex?: boolean;
  summary?: string;
  version?: number;
  rawContent?: string;
}
export interface BookInput {
  id: string;
  title: string;
  scope: MemoryLibraryItem["scope"];
  boundary: string;
  cover: LibraryCover;
  chapters: ChapterInput[];
  bookSlug?: string;
  wikiBook?: boolean;
  editable?: boolean;
}

export const anchor = (...parts: unknown[]) => hash(JSON.stringify(parts)).slice(0, 32);
const normalized = (s: string) => s.normalize("NFKC").trim().toLowerCase();
const prefix = (title: string) => /^([^。！？\n]{2,60}?)(?:\s+[·|｜/]\s+|：\s*|:(?![/:\d])\s*)(\S.*)$/u.exec(title.trim());
const projectTitle = (m: LibraryMaterial) => m.item.origin === "nexagent" ? m.item.title.replace(/^NexAgent 决定\s*·\s*/, "").trim() : "";
const boundaryOf = ({ item, botId }: LibraryMaterial) => item.scope === "restricted" ? item.id : item.scope === "bot" ? `bot:${botId}` : "workspace";

// Cover selection is decorative. A keyword match here must never merge materials or affect access.
function coverFor(title: string, key: string): LibraryCover {
  if (/关于我|个人偏好/.test(title)) return "me";
  if (/nexbot|nexagent|nex_bot/i.test(title)) return "nex";
  if (/投资|财报|金融|市场|研究/.test(title)) return "invest";
  if (/工作|计划|日程|日常|周报|会议/.test(title)) return "work";
  if (/技术|工程|开发|项目|环境|部署|代码/.test(title)) return "tech";
  if (/旅行|出行|行程|出游/.test(title)) return "travel";
  if (/阅读|读书|摘录|写作/.test(title)) return "read";
  const other: LibraryCover[] = ["notes", "work", "tech", "read", "travel", "invest"];
  return other[parseInt(key.slice(0, 4), 16) % other.length];
}

const bullet = /^\s*[-*+]\s+(.*)/;
const ordered = /^\s*\d+[.)、]\s+(.*)/;
const cells = (line: string) => line.trim().replace(/^\||\|$/g, "").split("|").map(cell => cell.trim());
const fence = /^\s*(`{3,}|~{3,})/;

/** Parse only the block vocabulary both clients support. Embedded HTML and links remain literal text. */
export function documentBlocks(content: string, sourceIds: string[]): Passage[] {
  const lines = content.replace(/\r\n?/g, "\n").split("\n"), out: Passage[] = [];
  const isTable = (i: number) => lines[i].includes("|") && !!lines[i + 1]?.includes("|") && cells(lines[i + 1]).every(c => /^:?-{3,}:?$/.test(c));
  const add = (kind: Passage["kind"], text: string, rows?: string[][]) => {
    if (text.trim() || rows?.length) out.push({ kind, text, sourceIds: kind === "heading" ? [] : sourceIds, ...(rows ? { rows } : {}) });
  };
  for (let i = 0; i < lines.length;) {
    const line = lines[i], opening = fence.exec(line)?.[1];
    if (!line.trim()) { i++; continue; }
    if (opening) {
      const start = ++i;
      while (i < lines.length && !lines[i].trimStart().startsWith(opening)) i++;
      const language = line.trim().slice(opening.length).trim().toLowerCase();
      add(language === "template" || language === "模板" ? "template" : "code", lines.slice(start, i).join("\n"));
      i++;
    } else if (/^#{1,6}\s+/.test(line)) {
      add("heading", line.replace(/^#{1,6}\s+/, "").trim()); i++;
    } else if (isTable(i)) {
      const rows = [cells(line)]; i += 2;
      while (i < lines.length && lines[i].includes("|") && cells(lines[i]).length === rows[0].length) rows.push(cells(lines[i++]));
      add("table", "", rows);
    } else if (bullet.test(line) || ordered.test(line)) {
      const pattern = bullet.test(line) ? bullet : ordered;
      const entries: string[] = [];
      while (i < lines.length && pattern.test(lines[i])) entries.push(lines[i++].replace(pattern, "$1"));
      const checks = entries.every(entry => /^\[ \]\s+/.test(entry));
      add(checks ? "checklist" : pattern === bullet ? "list" : "ordered", "", entries.map(entry => [checks ? entry.slice(3).trim() : entry]));
    } else if (line.startsWith(">")) {
      const entries: string[] = [];
      while (i < lines.length && lines[i].startsWith(">")) entries.push(lines[i++].replace(/^>\s?/, ""));
      const value = entries.join("\n");
      add(/^\[!(?:NOTE|IMPORTANT|TIP)\]/i.test(value) ? "callout" : "quote", value.replace(/^\[!(?:NOTE|IMPORTANT|TIP)\]\s*/i, ""));
    } else {
      const start = i++;
      while (i < lines.length && lines[i].trim() && !/^(?:#{1,6}\s|>)/.test(lines[i]) && !fence.test(lines[i]) &&
        !bullet.test(lines[i]) && !ordered.test(lines[i]) && !isTable(i)) i++;
      add("paragraph", lines.slice(start, i).join("\n").trim());
    }
  }
  if (out.length && out.every(block => block.kind === "heading")) return [{ kind: "paragraph", text: content, sourceIds }];
  return out;
}

function documentSections(item: MemoryLibraryItem) {
  const lines = item.content.replace(/\r\n?/g, "\n").split("\n");
  const headings: { at: number; depth: number; title: string }[] = [];
  let open = "";
  lines.forEach((line, at) => {
    const mark = fence.exec(line)?.[1];
    if (mark) { if (!open) open = mark; else if (mark.startsWith(open)) open = ""; return; }
    const heading = !open && /^(#{1,2})\s+(.+)/.exec(line);
    if (heading) headings.push({ at, depth: heading[1].length, title: heading[2].trim() });
  });
  if (headings[0]?.at === 0 && headings[0].title === item.title) { lines[0] = ""; headings.shift(); }
  const depth = headings.some(h => h.depth === 1) ? 1 : 2;
  const boundaries = headings.filter(h => h.depth === depth);
  const sections = [{ at: -1, title: "概述" }, ...boundaries].flatMap(({ title, at }, i) => {
    const text = lines.slice(at + 1, boundaries[i]?.at).join("\n").trim();
    return text || at >= 0 ? [{ title, text: text || title }] : [];
  });
  return sections.length ? sections : [{ title: "正文", text: item.content }];
}

function source(material: LibraryMaterial, chapterId: string, content = material.item.content, part = ""): LibrarySource {
  const { item, contributor } = material;
  return { id: anchor("source", item.id, part), chapterId, origin: item.origin, title: item.title,
    contributor, updatedAt: item.updatedAt, content };
}

function chapter(material: LibraryMaterial, title: string, id: string, sources: LibrarySource[], paragraphs: Passage[]): ChapterInput {
  const fingerprint = anchor("library-edition-1", id, title, material.item.scope, material.botId, material.item.assistants,
    sources.map(s => [s.id, s.content, s.origin]), paragraphs);
  return { id, title, material, sources, paragraphs, fingerprint };
}

function prose(sentences: string[]) {
  return sentences.map((line, i) => i === sentences.length - 1 || /[.!?。！？；;：:]$/.test(line) ? line : line + "。").join("");
}

function projectSection(statement: string) {
  if (/^(?:这次|本次|这轮|此次|临时|仅今天)/.test(statement)) return "当次安排";
  const explicit = prefix(statement);
  if (explicit && explicit[1].length <= 16) return explicit[1];
  if (/提交|推送|构建|打包|发布|发版|部署/.test(statement) && /检查|验证|测试|分支|版本|平台|打包|构建|发布|部署/.test(statement)) return "提交与发布";
  if (/界面|页面|布局|按钮|侧栏|书架|导航|标题|交互|阅读|UI\b/.test(statement) && /显示|隐藏|展示|点击|切换|滚动|打开|收起|样式|入口|布局|模式/.test(statement)) return "界面与交互";
  if (/权限|访问|授权|凭据|隐私/.test(statement) && /允许|禁止|可见|只能|不可|需要|隔离/.test(statement)) return "权限与范围";
  return "项目约定";
}

function projectChapters(material: LibraryMaterial): ChapterInput[] {
  const { item } = material;
  const groups = new Map<string, Map<string, string>>();
  for (const line of item.content.split("\n")) {
    const match = /^- (\d{4}-\d\d-\d\d) · (.+)$/.exec(line.trim());
    if (!match) continue;
    const statement = match[2].replace(/（[^（）]+）$/, "").trim() || match[2];
    const name = projectSection(statement), entries = groups.get(name) ?? new Map<string, string>();
    const text = name === "当次安排" ? `${match[1]}：${statement}` : statement;
    entries.set(text, line.slice(2)); groups.set(name, entries);
  }
  return [...groups].map(([title, entries]) => {
    const id = anchor(item.id, normalized(title));
    const sources = [...entries].map(([text, line]) => source(material, id, line, text));
    const sentences = [...entries.keys()], paragraphs: Passage[] = [];
    for (let i = 0; i < sentences.length; i += 3) {
      paragraphs.push({ kind: "paragraph", text: prose(sentences.slice(i, i + 3)), sourceIds: sources.slice(i, i + 3).map(s => s.id) });
    }
    return chapter(material, title, id, sources, paragraphs);
  });
}

function chaptersFor(material: LibraryMaterial, title: string): ChapterInput[] {
  const { item } = material;
  if (material.wiki) {
    const id = anchor("wiki-page", material.wiki.bookId, material.wiki.documentId);
    const ref = source(material, id, item.content, material.wiki.pageSlug);
    return [{
      ...chapter(material, item.title, id, [ref], documentBlocks(item.content, [ref.id])),
      documentId: material.wiki.documentId,
      pageSlug: material.wiki.pageSlug,
      pageOrder: material.wiki.pageOrder,
      isIndex: material.wiki.isIndex,
      summary: material.wiki.summary,
      version: material.version,
      rawContent: item.content,
    }];
  }
  if (item.origin === "nexagent") {
    const grouped = projectChapters(material);
    if (grouped.length) return grouped;
  }
  if (item.kind === "document") {
    const occurrence = new Map<string, number>();
    return documentSections(item).map((section, idx) => {
      const key = normalized(section.title), index = occurrence.get(key) ?? 0;
      occurrence.set(key, index + 1);
      const id = anchor(item.id, key, index), ref = source(material, id, section.text, id);
      return {
        ...chapter(material, section.title, id, [ref], documentBlocks(section.text, [ref.id])),
        ...(material.documentId && idx === 0
          ? { documentId: material.documentId, version: material.version, rawContent: item.content, summary: material.summary ?? "" }
          : {}),
      };
    });
  }
  const id = anchor("chapter", item.id);
  const sources = (material.evidence.length ? material.evidence : [material]).map(input => source(input, id));
  const content = material.profile ? prose(item.content.split("\n")) : item.content;
  return [chapter(material, title, id, sources, documentBlocks(content, sources.map(s => s.id)))];
}

export function arrangeLibrary(materials: LibraryMaterial[]) {
  const books = new Map<string, BookInput>(), pending = new Set<string>();
  const bindings = new Map<string, LibraryMaterial[]>();
  const groupKey = (m: LibraryMaterial, name: string) => anchor(boundaryOf(m), normalized(name));
  const place = (m: LibraryMaterial, key: string, title: string, heading: string) => {
    const boundary = boundaryOf(m), id = anchor("book", boundary, key);
    const book: BookInput = books.get(id) ?? { id, title, boundary, scope: m.item.scope, cover: coverFor(title, id), chapters: [] };
    book.chapters.push(...chaptersFor(m, heading)); books.set(id, book);
  };
  const projects = new Map<string, LibraryMaterial | null>();
  for (const m of materials) {
    const title = projectTitle(m);
    if (title) {
      const key = groupKey(m, title);
      projects.set(key, projects.has(key) ? null : m);
    }
    if (m.item.kind === "topic") {
      const name = prefix(m.item.title)?.[1];
      if (name) {
        const key = groupKey(m, name);
        bindings.set(key, [...(bindings.get(key) ?? []), m]);
      }
    }
  }
  // Recent updates reorder the index, not the manuscript or its footnotes.
  for (const m of materials.slice().sort((a, b) => a.createdAt - b.createdAt || a.item.id.localeCompare(b.item.id))) {
    const { item } = m;
    if (m.wiki) {
      const boundary = boundaryOf(m), id = m.wiki.bookId;
      const book: BookInput = books.get(id) ?? {
        id,
        title: m.wiki.bookTitle,
        boundary,
        scope: item.scope,
        cover: m.wiki.cover ?? coverFor(m.wiki.bookTitle, id),
        chapters: [],
        bookSlug: m.wiki.bookSlug,
        wikiBook: true,
        editable: true,
      };
      book.chapters.push(...chaptersFor(m, item.title));
      books.set(id, book);
    } else if (item.kind === "document") {
      place(m, item.id, projectTitle(m) || item.title, item.title);
      const docBookId = anchor("book", boundaryOf(m), item.id);
      const docBook = books.get(docBookId);
      if (docBook && item.origin !== "nexagent") docBook.editable = true;
    } else if (m.profile) {
      place(m, "profile", item.title, "概况");
    } else if (item.kind === "topic") {
      const match = prefix(item.title), key = match ? groupKey(m, match[1]) : "";
      const project = projects.get(key), peers = bindings.get(key) ?? [];
      if (match && (project || new Set(peers.map(p => normalized(p.item.title))).size > 1)) {
        place(m, project?.item.id ?? key, project ? projectTitle(project) : match[1], match[2]);
      } else if (item.scope === "workspace" && m.evidence.length && m.evidence.every(e => e.aboutUser)) {
        place(m, "profile", "关于我", item.title);
      } else if (m.evidence.length > 1 || item.content.includes("\n") || item.content.length >= 80 || item.scope === "restricted") {
        place(m, item.id, item.title, "概述");
      } else pending.add(item.id);
    } else pending.add(item.id);
  }
  for (const book of books.values()) {
    if (book.wikiBook) {
      book.chapters.sort((a, b) => Number(!!b.isIndex) - Number(!!a.isIndex) || (a.pageOrder ?? 0) - (b.pageOrder ?? 0) || a.material.createdAt - b.material.createdAt);
    } else {
      book.chapters.sort((a, b) => Number(!!b.material.profile) - Number(!!a.material.profile));
    }
  }
  const ordered = [...books.values()].sort((a, b) => Number(b.title === "关于我") - Number(a.title === "关于我") || a.title.localeCompare(b.title, "zh-CN") || a.id.localeCompare(b.id));
  return { books: ordered, pending };
}
