// @vitest-environment node
import React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import Markdown from "react-markdown";
import remarkGfm from "remark-gfm";
import rehypeRaw from "rehype-raw";
import { describe, expect, it } from "vitest";
import { fileAwareUrlTransform, remarkFileRefs, remarkWindowsPaths } from "./markdown-file-refs";
import { rehypeStaticHTML } from "./static-html";
import { parseFileRef } from "../../shared/cli-files";

const render = (source: string, files = true) => renderToStaticMarkup(React.createElement(Markdown, {
  remarkPlugins: files ? [remarkGfm, remarkWindowsPaths, remarkFileRefs] : [remarkGfm, remarkWindowsPaths],
  rehypePlugins: [rehypeRaw, rehypeStaticHTML],
  urlTransform: fileAwareUrlTransform,
  children: source,
}));

describe("file references in Markdown", () => {
  it("keeps a file link's target as a file reference, never as a navigable href", () => {
    const html = render("[原型](docs/design/page.html) 和 [计划](C:\\Users\\me\\.claude\\plans\\x.md) 和 [行](file:///home/u/a.ts#L3)");
    expect(html).toContain('data-file-ref="docs/design/page.html"');
    // Markdown percent-encodes link targets; the renderer decodes them back (parseFileRef loose)
    const windows = /data-file-ref="(C:[^"]+)"/.exec(html)?.[1] ?? "";
    expect(parseFileRef(windows, { loose: true })).toEqual({ path: "C:\\Users\\me\\.claude\\plans\\x.md" });
    expect(html).toContain('data-file-ref="file:///home/u/a.ts#L3"');
    expect(html).not.toMatch(/href="(?!https?:)/);
  });

  it("leaves web links, anchors and unsafe schemes as before", () => {
    const html = render("[站点](https://example.com/a.ts) [锚点](#part) [坏](javascript:alert(1))");
    expect(html).toContain('href="https://example.com/a.ts"');
    expect(html).not.toContain("data-file-ref");
    expect(html).not.toContain("javascript:");
  });

  it("links paths written as plain text only when asked", () => {
    expect(render("已更新src/personal/a.tsx:12和 README.md。")).toContain('data-file-ref="src/personal/a.tsx:12"');
    expect(render("已更新src/personal/a.tsx:12。", false)).not.toContain("data-file-ref");
    expect(render("版本 1.2.3，见 `src/a.ts` 与 https://x.com/b.ts")).not.toContain("data-file-ref");
  });

  it("drops a smuggled file reference attribute from raw HTML", () => {
    expect(render('<a data-file-ref="C:\\x.txt">x</a>')).not.toContain("data-file-ref");
  });
});
