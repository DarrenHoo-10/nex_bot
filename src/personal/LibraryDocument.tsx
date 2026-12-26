import { documentBlocks, pageResolver, wikiLabel, type PageResolver, type Passage } from "../../shared/library-content";
import { type ReactNode } from "react";
import { Check, Copy, FileText, Info, Pencil, LockKeyhole } from "lucide-react";
import type { LibraryBlock, LibraryBook, LibraryBookSummary, LibraryChapter } from "../../shared/memory-library";
import { useCopyFeedback } from "../lib/copy-text";
import { BrandMark } from "./components/BrandMark";
import { ChapterStar, type ReadingTarget, type UpdateReading } from "./library-ui";

export function sourceCount(book: LibraryBook) {
  return [book.memoryCount ? `${book.memoryCount} 条记忆` : "", book.documentCount ? `${book.documentCount} 份文档` : ""].filter(Boolean).join(" · ");
}

export function anchorKey(chapter: string, block = "") {
  return JSON.stringify([chapter, block]);
}

function title(text: string, prefix: string) {
  return /^\s*(?:\d+(?:[.)、\s]|$)|第.+章)/.test(text) ? text : prefix + text;
}

export function overviewBody(title: string, raw: string) {
  const match = /^#[ \t]+([^\r\n]+)(?:\r?\n|$)/.exec(raw);
  return match?.[1].trim() === title ? raw.slice(match[0].length).replace(/^(?:[ \t]*\r?\n)+/, "") : raw;
}

function blockSignature(block: Pick<LibraryBlock, "kind" | "text" | "rows">) {
  return [block.text, ...(block.rows?.flat() ?? [])].join(" ").normalize("NFKC").replace(/\s+/g, " ").trim();
}

/** Display-only repairs keep the original anchors, revision and raw manuscript intact. */
export function readingCopy(book: LibraryBook): LibraryBook {
  if (!book.wikiBook) return book;
  return { ...book, chapters: book.chapters.map(chapter => {
    const raw = chapter.rawContent;
    if (raw === undefined || !chapter.blocks.length) return chapter;
    const body = chapter.isIndex ? overviewBody(book.title, raw) : raw;
    if (body === raw && !(chapter.blocks.some(block => block.kind === "table") && /(?:\[\[[^[\]\n]*\||`[^`\n]*\|)/.test(body))) return chapter;
    const originals = chapter.blocks.slice(body !== raw && chapter.blocks[0]?.kind === "heading" ? 1 : 0);
    const parsed = documentBlocks(body, [], true);
    const changed = new Set(chapter.changedBlockIds);
    const absorbedChanged = new Set<string>();
    const blocks: LibraryBlock[] = [];
    let index = 0;
    for (let p = 0; p < parsed.length; p++) {
      const block = parsed[p];
      const extra = Math.max(0, (originals.length - index) - (parsed.length - p));
      const limit = Math.min(originals.length - 1, index + extra);
      const sig = blockSignature(block);
      let match = -1;
      for (let k = index; k <= limit; k++) {
        if (originals[k].kind === block.kind && blockSignature(originals[k]) === sig) {
          match = k;
          break;
        }
      }
      if (match < 0) {
        for (let k = index; k <= limit; k++) {
          if (originals[k].kind === block.kind) {
            match = k;
            break;
          }
        }
      }
      if (match > index && blocks.length) {
        for (let s = index; s < match; s++) {
          if (changed.has(originals[s].id)) absorbedChanged.add(blocks[blocks.length - 1].id);
        }
      }
      if (match >= 0) index = match;
      const original = originals[index++] ?? chapter.blocks[0];
      blocks.push({ ...block, id: original.id, sourceIds: original.sourceIds });
    }
    if (index < originals.length && blocks.length) {
      for (let s = index; s < originals.length; s++) {
        if (changed.has(originals[s].id)) absorbedChanged.add(blocks[blocks.length - 1].id);
      }
    }
    const visible = blocks.filter(block => changed.has(block.id) || absorbedChanged.has(block.id)).map(block => block.id);
    const changedBlockIds = changed.size && !visible.length && blocks.length ? [blocks[0].id]
      : blocks.length ? visible : chapter.changedBlockIds;
    return { ...chapter, blocks, changedBlockIds };
  }) };
}

export function bookOutline(book: LibraryBook) {
  const numbers = book.chapters.length > 1;
  const headings = book.chapters.flatMap((chapter, index) => [
    { key: anchorKey(chapter.id), sub: false, title: title(chapter.isIndex ? "总览" : chapter.title, numbers ? `${index + 1}. ` : "") },
    ...chapter.blocks.filter(block => block.kind === "heading").map((block, sub) => ({
      key: anchorKey(chapter.id, block.id), sub: true, title: title(block.text, numbers ? `${index + 1}.${sub + 1} ` : ""),
    })),
  ]);
  if (book.related.length) headings.push({ key: "related", sub: false, title: "相关文档" });
  return headings;
}

function CopyBlock({ block, children, citations }: { block: LibraryBlock; children: ReactNode; citations: ReactNode }) {
  const { copy, state } = useCopyFeedback(block.text);
  const code = block.kind === "code";
  return <div className="lib-code">
    <div><span>{code ? "代码" : "模板"}{citations}</span>
      <button type="button" aria-label={code ? "复制代码" : "复制模板"} onClick={copy}>
        {state === "copied" ? <Check size={14}/> : <Copy size={14}/>}
        <span role="status">{state === "copied" ? "已复制" : state === "failed" ? "复制失败" : "复制"}</span>
      </button>
    </div>
    {code ? <pre translate="no">{children}</pre> : <p translate="no">{children}</p>}
  </div>;
}

// Match the visible string once per paragraph, then distribute each match across
// the formatted runs. A phrase split by **bold** or `code` is still a single hit.
function textRenderer(query: string, resolve: PageResolver, jump?: (key: string) => void) {
  const needle = query.trim().toLowerCase();
  let count = 0;
  const text = (value: string, rich = true): ReactNode => {
    if (!rich && !needle) return value;
    const runs: { content: string; style: "plain" | "code" | "strong"; link?: string }[] = [];
    function parse(input: string, strong = false) {
      const style = strong ? "strong" : "plain";
      let offset = 0;
      for (const match of input.matchAll(/`[^`\n]+`|\[\[[^[\]\r\n]+\]\]|\*\*[^*\n]+\*\*/g)) {
        const token = match[0];
        if (match.index > offset) runs.push({ style, content: input.slice(offset, match.index) });
        if (token.startsWith("[[")) {
          const { content, page } = wikiLabel(token.slice(2, -2), resolve);
          runs.push({ style, content, link: page?.id });
        } else if (token.startsWith("**")) parse(token.slice(2, -2), true);
        else runs.push({ style: "code", content: token.slice(1, -1) });
        offset = match.index + token.length;
      }
      if (offset < input.length) runs.push({ style, content: input.slice(offset) });
    }
    if (rich) parse(value);
    else runs.push({ style: "plain", content: value });
    const plain = needle ? runs.map(run => run.content).join("").toLowerCase() : "";
    let match = needle ? plain.indexOf(needle) : -1, start = 0;
    return runs.map(({ style, content, link }, index) => {
      const end = start + content.length;
      let cursor = start;
      const elements: ReactNode[] = [];
      while (match >= 0 && match < end) {
        if (match > cursor) elements.push(content.slice(cursor - start, match - start));
        const right = Math.min(end, match + needle.length);
        elements.push(<mark key={count} data-hit={count}>{content.slice(Math.max(0, match - start), right - start)}</mark>);
        cursor = right;
        if (right < match + needle.length) break;
        count++;
        match = plain.indexOf(needle, right);
      }
      elements.push(content.slice(cursor - start));
      start = end;
      if (link) {
        const label = style === "strong" ? <strong>{elements}</strong> : elements;
        return jump ? <button type="button" key={index} className="lib-wiki-link" onClick={() => jump(anchorKey(link))}>{label}</button>
          : <span key={index} className="lib-wiki-link">{label}</span>;
      }
      if (style === "strong") return <strong key={index}>{elements}</strong>;
      if (style === "code") return <code key={index}>{elements}</code>;
      return elements;
    });
  };
  return { text, total: () => count };
}

interface DocumentProps {
  book: LibraryBook;
  summary: LibraryBookSummary;
  headings: ReturnType<typeof bookOutline>;
  update: UpdateReading;
  query: string;
  sources(id?: string): void;
  related(next: ReadingTarget): void;
  jump?(anchor: string): void;
  start(): void;
  edit(chapter: LibraryChapter): void;
}

export function renderDocument({ book, summary, headings, update, query, sources, related, jump, start, edit }: DocumentProps) {
  const { text, total } = textRenderer(query, pageResolver(book.chapters), jump);
  const titles = new Map(headings.map(heading => [heading.key, heading.title]));
  const states = new Map(summary.chapters.map(chapter => [chapter.id, chapter]));
  const numbering = new Map(book.sourceIds.map((id, index) => [id, index + 1]));
  const count = sourceCount(book);
  function editButton(chapter?: LibraryChapter) {
    if (!book.editable || chapter?.rawContent === undefined) return null;
    return <button type="button" className="lib-edit" onClick={() => edit(chapter)}><Pencil size={14}/>编辑</button>;
  }
  function renderBlock(block: LibraryBlock, key: string) {
    const citations = block.sourceIds.map(id => {
      const number = numbering.get(id);
      return number && <button type="button" className="lib-cite" key={id} aria-label={`查看来源 ${number}`} onClick={() => sources(id)}>[{number}]</button>;
    });
    return blockContent(block, text, citations, titles.get(key));
  }
  const content = <>
    <div className="lib-book-title"><h1 translate="no">{text(book.title, false)}</h1>
      {!book.wikiBook && editButton(book.chapters.find(ch => ch.rawContent !== undefined))}</div>
    <div className="lib-byline">
      <span><BrandMark size={23}/>NexBot</span>
      {!!book.sourceIds.length && <button type="button" onClick={() => sources()}>{count ? `整理自 ${count}` : "来源"}</button>}
      {book.scope === "restricted" && <span><LockKeyhole size={13}/>受限</span>}
      {book.scope === "bot" && <span>助手专属</span>}
    </div>
    {book.chapters.map(chapter => {
      const key = anchorKey(chapter.id);
      const state = states.get(chapter.id);
      return <section className="lib-chapter" key={chapter.id}>
        <div className="lib-chapter-title" data-anchor={key} data-heading="true" data-chapter={chapter.id}>
          <h2 translate="no">{text(titles.get(key) ?? chapter.title, false)}</h2>
          {book.wikiBook && editButton(chapter)}
          <ChapterStar chapter={state?.revision === chapter.revision ? state : chapter} bookId={book.id} update={update}/>
        </div>
        {chapter.blocks.map(block => {
          const anchor = anchorKey(chapter.id, block.id);
          return <div key={block.id} className="lib-block" data-anchor={anchor} data-chapter={chapter.id} data-block={block.id}
            data-heading={block.kind === "heading" || undefined} translate="no">{renderBlock(block, anchor)}</div>;
        })}
        {chapter.isIndex && !chapter.blocks.length && <div className="lib-empty-index" data-anchor={chapter.changedBlockIds[0] ? anchorKey(chapter.id, chapter.changedBlockIds[0]) : undefined}
          data-chapter={chapter.id} data-block={chapter.changedBlockIds[0]}>还没有内容
          {book.editable && chapter.rawContent !== undefined && <button type="button" className="lib-link" onClick={() => edit(chapter)}>开始写</button>}
        </div>}
        {!!chapter.backLinks?.length && <div className="lib-wiki-links">
          被引用
          {chapter.backLinks.map(link => <button type="button" className="lib-wiki-link" key={link.chapterId}
            onClick={() => link.bookId === book.id && jump ? jump(anchorKey(link.chapterId))
              : related({ bookId: link.bookId, chapterId: link.chapterId })}>{book.chapters.find(c => c.id === link.chapterId)?.isIndex ? "总览" : link.title}</button>)}
        </div>}
      </section>;
    })}
    {book.related.length > 0 && <section className="lib-related">
      <h2 data-anchor="related" data-heading="true">{text("相关文档")}</h2>
      {book.related.map(link => <button type="button" key={`${link.bookId}:${link.chapterId}`} translate="no"
        onClick={() => related({ bookId: link.bookId, chapterId: link.chapterId })}><FileText size={16}/>{text(link.title, false)}</button>)}
    </section>}
    <footer>
      {!!book.sourceIds.length && <button type="button" onClick={() => sources()}>查看全部来源 ({book.sourceIds.length})</button>}
      <button type="button" onClick={start}>回到开头</button>
    </footer>
  </>;
  return { content, count: total() };
}

export function LibraryPreview({ title, body, book }: { title: string; body: string; book?: LibraryBook }) {
  return <>
    <h1 translate="no">{title}</h1>
    <LibraryBlocks blocks={documentBlocks(body, [], true)} book={book}/>
  </>;
}

export function LibraryBlocks({ blocks, book }: { blocks: Passage[]; book?: LibraryBook }) {
  const { text } = textRenderer("", pageResolver(book?.chapters ?? []));
  return blocks.map((block, i) => <div className="lib-block" key={i} translate="no">
    {blockContent({ ...block, id: String(i) }, text, null)}
  </div>);
}

function blockContent(block: LibraryBlock, text: ReturnType<typeof textRenderer>["text"], citations: ReactNode, heading?: string) {
  const rows = block.rows ?? [];
  switch (block.kind) {
    case "heading": return <h3>{text(heading ?? block.text)}{citations}</h3>;
    case "quote": return <blockquote>{text(block.text)}{citations}</blockquote>;
    case "callout": return <div className="lib-callout"><Info size={18}/><span>{text(block.text)}{citations}</span></div>;
    case "code": case "template": return <CopyBlock block={block} citations={citations}>{text(block.text, false)}</CopyBlock>;
    case "table": {
      const columns = rows[0]?.length ?? 0;
      return <><div className="lib-table"><table style={{ minWidth: `${columns * 6.4}em` }}>
        <thead><tr>{rows[0]?.map((cell, column) => <th key={column} scope="col">{text(cell)}{rows.length === 1 && column === columns - 1 && citations}</th>)}</tr></thead>
        <tbody>{rows.slice(1).map((row, index) => <tr key={index}>{row.map((cell, column) => {
          const Cell = column ? "td" : "th";
          return <Cell key={column} scope={column ? undefined : "row"}>{text(cell)}{index === rows.length - 2 && column === row.length - 1 && citations}</Cell>;
        })}</tr>)}</tbody>
      </table></div>{!rows.length && <p>{text(block.text)}{citations}</p>}</>;
    }
    case "ordered": case "list": case "checklist": {
      const Tag = block.kind === "ordered" ? "ol" : "ul";
      if (!rows.length) return <p>{text(block.text)}{citations}</p>;
      return <Tag className={block.kind === "checklist" ? "lib-checklist" : undefined}>{rows.map((row, index) => <li key={index}>
        {block.kind === "checklist" ? <label><input type="checkbox"/><span>{text(row.join(" "))}</span></label> : text(row.join(" "))}
        {index === rows.length - 1 && citations}
      </li>)}</Tag>;
    }
    case "paragraph": return <p>{text(block.text)}{citations}</p>;
  }
}
