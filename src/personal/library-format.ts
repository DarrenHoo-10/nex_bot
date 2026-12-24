import { titleSlug } from "../../shared/library-content";

export type Format = "标题" | "加粗" | "列表" | "清单" | "引用" | "代码" | "链接页面";

export interface CaretRect {
  left: number;
  right: number;
  top: number;
  bottom: number;
  width: number;
  height: number;
}

export function isZeroRect(rect: Pick<DOMRectReadOnly, "left" | "top" | "width" | "height"> | undefined): boolean {
  return !rect || (rect.height === 0 && rect.width === 0 && rect.top === 0 && rect.left === 0);
}

export function wikiLinkMarkup(page: { title: string; pageSlug?: string }): string {
  const slug = page.pageSlug?.trim() ?? "";
  if (!slug) return "";
  const raw = page.title.trim();
  if (titleSlug(raw) === slug && !/[|[\]\r\n]/.test(raw)) return `[[${raw}]]`;
  const safe = raw.replace(/[|[\]\r\n]+/g, " ").replace(/\s+/g, " ").trim();
  return safe ? `[[${slug}|${safe}]]` : `[[${slug}]]`;
}

const prefixes = { 标题: "## ", 列表: "- ", 清单: "- [ ] ", 引用: "> " };

export function insertion(value: string, start: number, end: number, format: Format) {
  const selected = value.slice(start, end);
  if (format === "链接页面") {
    if (selected.startsWith("[[") && selected.endsWith("]]")) {
      const text = selected.slice(2, -2).split("|").at(-1)!;
      return { start, end, text, from: start, to: start + text.length };
    }
    if (value.slice(Math.max(0, start - 2), start) === "[[") {
      return { start: start - 2, end, text: selected, from: start - 2, to: end - 2 };
    }
    const text = "[[" + selected;
    return { start, end, text, from: start + text.length, to: start + text.length };
  }
  if (format === "加粗" || format === "代码") {
    const wrap = format === "加粗" ? "**" : "`";
    const n = wrap.length;
    if (value.slice(Math.max(0, start - n), start) === wrap && value.slice(end, end + n) === wrap) {
      return { start: start - n, end: end + n, text: selected, from: start - n, to: end - n };
    }
    if (selected.length >= 2 * n && selected.startsWith(wrap) && selected.endsWith(wrap)) {
      return { start, end, text: selected.slice(n, -n), from: start, to: end - 2 * n };
    }
    if (!selected) {
      const left = value.lastIndexOf(wrap, start - n);
      const right = value.indexOf(wrap, start);
      if (left >= 0 && left + n <= start && right >= start && !value.slice(left, right).includes("\n") &&
          value.slice(0, left).split(wrap).length % 2 === 1) {
        return { start: left, end: right + n, text: value.slice(left + n, right), from: start - n, to: start - n };
      }
    }
    return { start, end, text: wrap + selected + wrap, from: start + n, to: end + n };
  }
  const prefix = prefixes[format];
  const left = value.slice(0, start).lastIndexOf("\n") + 1;
  const right = value.indexOf("\n", selected.endsWith("\n") ? end - 1 : end);
  const lines = value.slice(left, right < 0 ? undefined : right).split("\n");
  const remove = lines.every(line => line.startsWith(prefix) && !(format === "列表" && line.startsWith(prefixes.清单)));
  const revised = lines.map(line => remove ? line.slice(prefix.length) : prefix + line.replace(/^(?:#{1,6} |- \[ \] |- |> )/, ""));
  const text = revised.join("\n");
  const from = Math.max(left, start + revised[0].length - lines[0].length);
  const stop = right < 0 ? value.length : right;
  return { start: left, end: stop, text, from, to: Math.max(from, end + text.length - (stop - left)) };
}

export function replaceSelection(area: HTMLTextAreaElement, change: ReturnType<typeof insertion>) {
  const { start, end, text, from, to } = change;
  if (area.value.length + text.length - (end - start) > area.maxLength) return;
  area.focus({ preventScroll: true });
  area.setSelectionRange(start, end);
  let handled = false;
  try { handled = document.execCommand(text ? "insertText" : "delete", false, text); } catch { /* WebView fallback */ }
  if (!handled) area.setRangeText(text, start, end, "end");
  area.scrollTop = 0;
  area.setSelectionRange(from, to);
}

const isHighSurrogate = (code: number) => code >= 0xd800 && code <= 0xdbff;
const isLowSurrogate = (code: number) => code >= 0xdc00 && code <= 0xdfff;

function charBounds(text: string, index: number): [number, number] {
  let start = index;
  let end = index + 1;
  const code = text.charCodeAt(index);
  if (isHighSurrogate(code) && end < text.length && isLowSurrogate(text.charCodeAt(end))) {
    end += 1;
  } else if (isLowSurrogate(code) && start > 0 && isHighSurrogate(text.charCodeAt(start - 1))) {
    start -= 1;
  }
  return [start, end];
}

function measureRange(node: Text, start: number, end: number): CaretRect | undefined {
  const range = document.createRange();
  range.setStart(node, start);
  range.setEnd(node, end);
  const rect = range.getBoundingClientRect?.();
  if (!rect || isZeroRect(rect)) return undefined;
  return { left: rect.left, right: rect.right, top: rect.top, bottom: rect.bottom, width: rect.width, height: rect.height };
}

/** Measure the real, identically wrapped mirror, including newlines and the trailing sentinel. */
export function caretBox(mirror: HTMLElement, offset: number): CaretRect | undefined {
  if (offset < 0) return undefined;
  const walker = document.createTreeWalker(mirror, NodeFilter.SHOW_TEXT);
  let prevNode: Text | null = null;
  let remaining = offset;

  const afterChar = (node: Text, index: number): CaretRect | undefined => {
    const [start, end] = charBounds(node.nodeValue ?? "", index);
    const rect = measureRange(node, start, end);
    return rect && { left: rect.right, right: rect.right, top: rect.top, bottom: rect.bottom, width: 0, height: rect.height };
  };

  const measureWithSentinel = (node: Text, at: number): CaretRect | undefined => {
    const saved = node.nodeValue ?? "";
    try {
      node.nodeValue = saved.slice(0, at) + "\u200b" + saved.slice(at);
      return measureRange(node, at, at + 1);
    } finally {
      node.nodeValue = saved;
    }
  };

  for (let current = walker.nextNode() as Text | null; current; current = walker.nextNode() as Text | null) {
    const text = current.nodeValue ?? "";
    const length = text.length;
    if (length === 0) continue;
    if (remaining < length) {
      if (text[remaining] === "\n") {
        if (remaining > 0 && text[remaining - 1] !== "\n") {
          const rect = afterChar(current, remaining - 1);
          if (rect) return rect;
        } else if (remaining === 0 && prevNode) {
          const prevText = prevNode.nodeValue ?? "";
          if (prevText.length > 0 && prevText[prevText.length - 1] !== "\n") {
            const rect = afterChar(prevNode, prevText.length - 1);
            if (rect) return rect;
          }
        }
        return measureWithSentinel(current, remaining);
      }
      const [start, end] = charBounds(text, remaining);
      return measureRange(current, start, end);
    }
    remaining -= length;
    prevNode = current;
  }

  if (remaining === 0 && prevNode) {
    const prevText = prevNode.nodeValue ?? "";
    if (prevText.length > 0 && prevText[prevText.length - 1] !== "\n") {
      return afterChar(prevNode, prevText.length - 1);
    }
    return measureWithSentinel(prevNode, prevText.length);
  }
  return undefined;
}
