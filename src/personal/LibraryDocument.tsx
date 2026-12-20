import { type ReactNode } from "react";
import { Check, Copy, FileText, Info, Link2, LockKeyhole } from "lucide-react";
import type { LibraryBlock, LibraryBook, LibraryBookSummary, LibraryWikiLink } from "../../shared/memory-library";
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

export function bookOutline(book: LibraryBook) {
  const numbers = book.chapters.length > 1;
  const headings = book.chapters.flatMap((chapter, index) => [
    { key: anchorKey(chapter.id), sub: false, title: title(chapter.title, numbers ? `${index + 1}. ` : "") },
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
function textRenderer(query: string) {
  const needle = query.trim().toLowerCase();
  let count = 0;
  const text = (value: string, rich = true): ReactNode => {
    if (!rich && !needle) return value;
    const parts = rich ? value.split(/(\*\*[^*\n]+\*\*|`[^`\n]+`)/g) : [value];
    const runs = parts.map((part, index) => {
      const style = index % 2 === 0 ? "plain" : part.startsWith("`") ? "code" : "strong";
      return { style, content: style === "plain" ? part : style === "code" ? part.slice(1, -1) : part.slice(2, -2) };
    });
    const plain = needle ? runs.map(run => run.content).join("").toLowerCase() : "";
    let match = needle ? plain.indexOf(needle) : -1, start = 0;
    return runs.map(({ style, content }, index) => {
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
}

export function renderDocument({ book, summary, headings, update, query, sources, related, jump, start }: DocumentProps) {
  const { text, total } = textRenderer(query);
  const titles = new Map(headings.map(heading => [heading.key, heading.title]));
  const states = new Map(summary.chapters.map(chapter => [chapter.id, chapter]));
  const numbering = new Map(book.sourceIds.map((id, index) => [id, index + 1]));
  const count = sourceCount(book);
  const navigateWikiLink = (link: LibraryWikiLink) => {
    if (link.bookId === book.id && jump) jump(anchorKey(link.chapterId));
    else related({ bookId: link.bookId, chapterId: link.chapterId });
  };
  function renderBlock(block: LibraryBlock, key: string) {
    const citations = block.sourceIds.map(id => {
      const number = numbering.get(id);
      return number && <button type="button" className="lib-cite" key={id} aria-label={`查看来源 ${number}`} onClick={() => sources(id)}>[{number}]</button>;
    });
    const rows = block.rows ?? [];
    switch (block.kind) {
      case "heading": return <h3>{text(titles.get(key) ?? block.text)}{citations}</h3>;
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
  const content = <>
    <h1 translate="no">{text(book.title, false)}</h1>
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
          <ChapterStar chapter={state?.revision === chapter.revision ? state : chapter} bookId={book.id} update={update}/>
        </div>
        {chapter.blocks.map(block => {
          const anchor = anchorKey(chapter.id, block.id);
          return <div key={block.id} className="lib-block" data-anchor={anchor} data-chapter={chapter.id} data-block={block.id}
            data-heading={block.kind === "heading" || undefined} translate="no">{renderBlock(block, anchor)}</div>;
        })}
        {((chapter.outLinks?.length ?? 0) > 0 || (chapter.backLinks?.length ?? 0) > 0) && <div className="lib-wiki-links">
          {(chapter.outLinks?.length ?? 0) > 0 && <div className="lib-wiki-link-group">
            <span>关联</span>
            {chapter.outLinks!.map(link => <button type="button" className="lib-wiki-link" key={`out:${link.bookId}:${link.chapterId}`}
              onClick={() => navigateWikiLink(link)}><Link2 size={13}/>{link.linkText || link.title}</button>)}
          </div>}
          {(chapter.backLinks?.length ?? 0) > 0 && <div className="lib-wiki-link-group">
            <span>被引用</span>
            {chapter.backLinks!.map(link => <button type="button" className="lib-wiki-link" key={`back:${link.bookId}:${link.chapterId}`}
              onClick={() => navigateWikiLink(link)}><Link2 size={13}/>{link.title}</button>)}
          </div>}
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
