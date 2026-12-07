import { defaultUrlTransform } from "react-markdown";
import { findFileRefs, parseFileRef } from "../../shared/cli-files";
import { windowsPathDestinations } from "../../shared/markdown-windows-paths";

interface MdNode { type: string; value?: string; url?: string; children?: MdNode[] }
// Inside these a path is already a link, a code span or the definition of one.
const SKIP = new Set(["link", "linkReference", "definition", "inlineCode", "code", "html"]);

/** Paths written as plain text become links (rehypeStaticHTML then keeps them as file references). */
export function remarkFileRefs() {
  const walk = (node: MdNode) => {
    if (!node.children || SKIP.has(node.type)) return;
    const next: MdNode[] = [];
    for (const child of node.children) {
      if (child.type !== "text" || !child.value) { walk(child); next.push(child); continue; }
      const matches = findFileRefs(child.value);
      if (!matches.length) { next.push(child); continue; }
      let offset = 0;
      for (const match of matches) {
        if (match.start > offset) next.push({ type: "text", value: child.value.slice(offset, match.start) });
        next.push({ type: "link", url: match.text, children: [{ type: "text", value: match.text }] });
        offset = match.end;
      }
      if (offset < child.value.length) next.push({ type: "text", value: child.value.slice(offset) });
    }
    node.children = next;
  };
  return (tree: MdNode) => { walk(tree); };
}

/** `C:\Users\me\.claude\x.md` in a link keeps its separators (see shared/markdown-windows-paths.ts). */
export function remarkWindowsPaths(this: { data(): object }) {
  const data = this.data() as { fromMarkdownExtensions?: unknown[] };
  (data.fromMarkdownExtensions ??= []).push(windowsPathDestinations);
}

/** react-markdown drops `file:` and drive-letter targets as unsafe; a file reference is kept
 * (it never becomes an href: rehypeStaticHTML moves it to `data-file-ref`). */
export function fileAwareUrlTransform(url: string, key: string): string {
  return key === "href" && parseFileRef(url, { loose: true }) ? url : defaultUrlTransform(url);
}
