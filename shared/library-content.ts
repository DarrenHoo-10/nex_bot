import type { LibraryBlock, LibraryChapterSummary } from "./memory-library.ts";

export type Passage = Omit<LibraryBlock, "id">;
const bullet = /^\s*[-*+]\s+(.*)/;
const ordered = /^\s*\d+[.)、]\s+(.*)/;
function tableCells(line: string, display: boolean) {
  const row = line.trim().replace(/^\||\|$/g, "");
  if (!display) return row.split("|").map(cell => cell.trim());
  // A label separator is not a column boundary. Keep the original wire format for revisions.
  const cells = [""];
  for (const token of row.split(/(\[\[[^[\]]+\]\]|`[^`]*`|\|)/g)) {
    if (token === "|") cells.push("");
    else cells[cells.length - 1] += token;
  }
  return cells.map(cell => cell.trim());
}
export const fence = /^\s*(`{3,}|~{3,})/;

/** Parse only the block vocabulary both clients support. Embedded HTML and links remain literal text. */
export function documentBlocks(content: string, sourceIds: string[], display = false): Passage[] {
  const cells = (line: string) => tableCells(line, display);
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

export function titleSlug(raw: string) {
  return raw
    .normalize("NFKC")
    .trim()
    .toLowerCase()
    .replace(/[\s/\\]+/g, "-")
    .replace(/[^\p{L}\p{N}_-]+/gu, "-")
    .replace(/-+/g, "-")
    .replace(/^-|-$/g, "")
    .slice(0, 64);
}

type Page = Pick<LibraryChapterSummary, "id" | "title" | "pageSlug" | "documentId">;
export function pageResolver<T extends Page>(pages: T[]) {
  const ids = new Map<string, T>(), slugs = new Map<string, T>(), titles = new Map<string, T | undefined>();
  for (const page of pages) {
    if (!page.documentId) continue;
    ids.set(page.documentId, page);
    if (page.pageSlug) slugs.set(page.pageSlug.toLowerCase(), page);
    const key = page.title.trim().toLowerCase();
    titles.set(key, titles.has(key) ? undefined : page);
  }
  return (target: string) => {
    const key = target.trim().toLowerCase();
    return ids.get(target.trim()) ?? slugs.get(key) ?? titles.get(key);
  };
}

export type PageResolver = (target: string) => Page | undefined;

export function wikiLabel(inner: string, resolve?: PageResolver) {
  const pipe = inner.indexOf("|");
  const target = (pipe < 0 ? inner : inner.slice(0, pipe)).trim();
  const label = pipe < 0 ? "" : inner.slice(pipe + 1).trim();
  const page = resolve?.(target);
  return { content: label || page?.title || target, page };
}

export function withoutWikiMarkup(value: string, resolve?: PageResolver) {
  const parts = value.split(/(\r?\n)/);
  let openFence = "";
  for (let i = 0; i < parts.length; i += 2) {
    const line = parts[i];
    const mark = fence.exec(line)?.[1];
    if (mark) {
      if (!openFence) openFence = mark;
      else if (mark.startsWith(openFence)) openFence = "";
      continue;
    }
    if (openFence) continue;
    parts[i] = line.replace(/`[^`\n]+`|\[\[([^[\]\r\n]+)\]\]/g, (token, inner?: string) =>
      inner === undefined ? token : wikiLabel(inner, resolve).content,
    );
  }
  return parts.join("");
}
