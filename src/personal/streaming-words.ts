// Streaming replies settle word by word (after beautifului.dev's Streaming Text): while a reply is
// still arriving, each word of the Markdown is its own span, so only newly added words mount and
// fade in. Code stays untouched. Styles: motion.css (.sw).
import type { Element, ElementContent, Root } from "hast";

const SKIP = new Set(["code", "pre", "kbd", "samp", "script", "style", "svg", "math", "iframe"]);
type Segmenter = { segment(text: string): Iterable<{ segment: string }> };
const segmenter: Segmenter | undefined = typeof Intl !== "undefined" && "Segmenter" in Intl
  ? new (Intl as unknown as { Segmenter: new (locale: string, options: { granularity: "word" }) => Segmenter }).Segmenter("zh", { granularity: "word" })
  : undefined;

/** Words for both scripts: Chinese by the platform's word breaker, others at spaces. */
export function streamWords(text: string): string[] {
  if (segmenter) return Array.from(segmenter.segment(text), (part) => part.segment);
  return text.match(/[　-鿿＀-￯]|\s+|[^\s　-鿿＀-￯]+/g) ?? [text];
}

function wrap(node: Root | Element) {
  const children: ElementContent[] = [];
  for (const child of node.children) {
    if (child.type === "text") {
      for (const part of streamWords(child.value)) {
        children.push(part.trim()
          ? { type: "element", tagName: "span", properties: { className: ["sw"] }, children: [{ type: "text", value: part }] }
          : { type: "text", value: part });
      }
      continue;
    }
    if (child.type === "element" && !SKIP.has(child.tagName)) wrap(child);
    children.push(child as ElementContent);
  }
  node.children = children as typeof node.children;
}

export function rehypeStreamWords() {
  return (tree: Root) => wrap(tree);
}
