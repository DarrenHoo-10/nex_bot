import { describe, expect, it } from "vitest";
import { canPreviewFile, fileKind, fileMime, findFileRefs, parseFileRef, relativeInside, resolveFileRef } from "./cli-files.ts";

describe("parseFileRef", () => {
  it("reads lines and columns in the forms agents write", () => {
    expect(parseFileRef("README.md:12-13")).toEqual({ path: "README.md", line: 12, endLine: 13 });
    expect(parseFileRef("javascript:note.md:12")).toBeUndefined();
    expect(parseFileRef("src/a.ts:42")).toEqual({ path: "src/a.ts", line: 42 });
    expect(parseFileRef("src/a.ts:42:7")).toEqual({ path: "src/a.ts", line: 42, column: 7 });
    expect(parseFileRef("src/a.ts#L12-L20")).toEqual({ path: "src/a.ts", line: 12, endLine: 20 });
    expect(parseFileRef("/home/u/a.py:3")).toEqual({ path: "/home/u/a.py", line: 3 });
  });

  it("accepts file URLs, Windows paths and plain names", () => {
    expect(parseFileRef("file:///C:/x/a.ts")).toEqual({ path: "C:/x/a.ts" });
    expect(parseFileRef("file:///home/u/a.md")).toEqual({ path: "/home/u/a.md" });
    expect(parseFileRef(String.raw`C:\Users\me\.claude\plans\x.md`)).toEqual({ path: String.raw`C:\Users\me\.claude\plans\x.md` });
    expect(parseFileRef(String.raw`D:\Program Files\x\a.txt`)).toEqual({ path: String.raw`D:\Program Files\x\a.txt` });
    expect(parseFileRef("README.md")).toEqual({ path: "README.md" });
    expect(parseFileRef("docs/My%20File.md", { loose: true })).toEqual({ path: "docs/My File.md" });
  });

  it("leaves web addresses, commands, anchors and versions alone", () => {
    for (const value of ["https://x.com/a.ts", "mailto:a@b.c", "javascript:alert(1)", "#heading", "docs/", "v1.2.3", "example.com", "C:12", "foo", "file://host/share/a.txt", "git add src/a.ts"]) {
      expect(parseFileRef(value), value).toBeUndefined();
    }
    expect(parseFileRef("github.com/x/y.ts", { loose: true })).toBeUndefined();
  });
});

describe("findFileRefs", () => {
  it("finds paths glued to Chinese text and drops sentence punctuation", () => {
    expect(findFileRefs("已更新src/personal/a.tsx:12和shared/b.ts。").map((match) => match.text)).toEqual(["src/personal/a.tsx:12", "shared/b.ts"]);
    expect(findFileRefs("see ./docs/x.md.").map((match) => match.ref.path)).toEqual(["./docs/x.md"]);
    expect(findFileRefs("打开 C:/work/a.html 看看").map((match) => match.ref.path)).toEqual(["C:/work/a.html"]);
  });

  it("needs a folder and a known extension", () => {
    expect(findFileRefs("版本 1.2.3、node 24、e.g. foo/bar、README.md 和 github.com/x/y.ts")).toEqual([]);
  });
});

describe("paths", () => {
  it("resolves against a folder in its own style", () => {
    expect(resolveFileRef(String.raw`D:\repo\docs`, "../src/a.ts")).toBe(String.raw`D:\repo\src\a.ts`);
    expect(resolveFileRef("/home/u/repo", "./a/b.md")).toBe("/home/u/repo/a/b.md");
    expect(resolveFileRef("docs", "../report.pdf")).toBe("report.pdf");
    expect(resolveFileRef("docs", "../../report.pdf")).toBe("../report.pdf");
    expect(resolveFileRef("/x", "/abs.ts")).toBe("/abs.ts");
    expect(resolveFileRef("/x", "~/a.md")).toBe("~/a.md");
  });

  it("tells whether a path lies inside a folder", () => {
    expect(relativeInside(String.raw`D:\Repo`, String.raw`d:\repo\docs\x.html`)).toBe("docs/x.html");
    expect(relativeInside("/a/b", "/a/b/c/d.html")).toBe("c/d.html");
    expect(relativeInside("/a/b", "/a/bc/d.html")).toBeUndefined();
  });

  it("distinguishes files with a viewer from download-only attachments", () => {
    for (const ext of ["doc", "docx", "XLS", "xlsx", "ppt", "pptx", "pdf", "html", "svg", "mp3", "json", "md"]) {
      expect(canPreviewFile(`报告.${ext}`)).toBe(true);
    }
    for (const ext of ["zip", "tgz", "exe", "wasm", "otf"]) expect(canPreviewFile(`file.${ext}`)).toBe(false);
  });

  it("names kinds and content types", () => {
    expect([fileKind("a.HTML"), fileKind("x.md"), fileKind("y.png"), fileKind("z.ts"), fileKind("q.zip")]).toEqual(["html", "markdown", "image", "text", "binary"]);
    expect(fileMime("app.mjs")).toBe("text/javascript; charset=utf-8");
    expect(fileMime("logo.png")).toBe("image/png");
  });
});
