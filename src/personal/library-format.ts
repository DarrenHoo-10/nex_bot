export type Format = "标题" | "加粗" | "列表" | "清单" | "引用" | "代码" | "链接页面";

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

/** Measure the real, identically wrapped mirror, including the trailing newline sentinel. */
export function caretBox(mirror: HTMLElement, offset: number) {
  const walker = document.createTreeWalker(mirror, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const length = node.nodeValue?.length ?? 0;
    if (offset < length) {
      const range = document.createRange();
      range.setStart(node, offset);
      range.setEnd(node, offset + 1);
      return range.getBoundingClientRect?.();
    }
    offset -= length;
  }
}
