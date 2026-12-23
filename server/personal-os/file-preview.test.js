import { randomBytes } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { expect, it } from "vitest";
import { changeFileAnnotation, filePreview, sharedFileBytes, sharedFileMedia } from "./file-preview.ts";
import { CoreStore } from "./store.ts";
import { chatFileFormat, isChatFilePath } from "../../shared/chat-file-formats.ts";
import { highlightFileSource } from "./file-syntax.ts";
it.each([
    ["src/Main.JAVA", "java"], ["代码/入口.go", "go"], ["types/index.d.ts", "typescript"],
    ["C:\\work\\项目 示例\\main.RS", "rust"], ["/deploy/Dockerfile.prod", "docker"],
    ["go.mod", "gomod"], ["Makefile", "make"], [".env.local", "ini"], ["CMakeLists.txt", "cmake"],
    ["package.json", "json"], ["changes.patch", "diff"], ["records.tsv", "tsv"],
])("recognizes %s as %s", (path, syntax) => {
    expect(isChatFilePath(path)).toBe(true);
    expect(chatFileFormat(path)?.syntax).toBe(syntax);
});
it.each(["run it.md", "file.exe", "assets/photo.png", "https://example.com/demo.go", "foo.go\n", "f(a.ts)"])("leaves %j as ordinary chat text", path => expect(isChatFilePath(path)).toBe(false));
it.each([
    ["Main.java", '/* 🎉 */ public class Main {}', "class"],
    ["main.go", '// 🎉\r\nfunc main() {}', "func"],
    ["app.ts", 'const s = "🎉"; interface Item {}', "interface"],
    ["settings.yaml", '# 🎉\nport: 8000', "port"],
    ["index.html", "<p>It's here</p><input title='🎉'/>", "title"],
    ["config.jsonc", '// 🎉\r\n{"key": true}', '"key"'],
])("highlights exact UTF-16 ranges in %s", (path, code, token) => {
    const spans = highlightFileSource(chatFileFormat(path).syntax, code);
    expect(spans.some(({ start, end }) => code.slice(start, end) === token)).toBe(true);
    for (let i = 0; i < spans.length; i++) {
        expect(spans[i].start).toBeGreaterThanOrEqual(i ? spans[i - 1].end : 0);
        expect(spans[i].end).toBeLessThanOrEqual(code.length);
        expect(spans[i].end).toBeGreaterThan(spans[i].start);
    }
});
it("separates original bytes from text previews and refuses paths outside the share", () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nex-file-viewer-"));
    const store = new CoreStore(dir, randomBytes(32), "fixture-owner");
    try {
        const bot = store.createBot("Reader"), root = path.join(dir, "share"), outside = path.join(dir, "outside");
        mkdirSync(root);
        mkdirSync(outside);
        const pdf = Buffer.from("%PDF-1.7\0");
        writeFileSync(path.join(root, "report.pdf"), pdf);
        writeFileSync(path.join(outside, "hidden.txt"), "outside");
        symlinkSync(outside, path.join(root, "link"), "junction");
        expect(filePreview(store, root, "report.pdf", bot)).toMatchObject({ exists: true, fileKind: "pdf", canDownload: true, content: "" });
        expect(sharedFileBytes(root, "report.pdf").bytes).toEqual(pdf);
        for (const name of ["../outside/hidden.txt", "link/hidden.txt", path.join(outside, "hidden.txt")]) {
            expect(filePreview(store, root, name, bot).exists).toBe(false);
            expect(() => sharedFileBytes(root, name)).toThrow();
            expect(() => sharedFileMedia(root, name)).toThrow();
        }
        writeFileSync(path.join(root, "long.md"), "中".repeat(24_000));
        const old = filePreview(store, root, "long.md", bot);
        if (!old.exists)
            throw new Error("Missing fixture");
        const note = { botId: bot, path: "long.md", id: "old", revision: old.revision, start: 1, end: 2, body: "旧注释" };
        changeFileAnnotation(store, root, note, false);
        writeFileSync(path.join(root, "long.md"), "中".repeat(750_000));
        const current = filePreview(store, root, "long.md", bot);
        if (!current.exists)
            throw new Error("Missing fixture");
        expect(current.annotations).toMatchObject([{ body: "旧注释" }]);
        expect(changeFileAnnotation(store, root, { ...note, revision: current.revision }, true).annotations).toEqual([]);
        expect(filePreview(store, root, "long.md", bot)).toMatchObject({ fileKind: "markdown", truncated: true, canDownload: true });
        // Media can stream from disk. The raw byte reader and ordinary files still have the 8 MB cap.
        const large = Buffer.alloc(8 * 1024 * 1024 + 1);
        writeFileSync(path.join(root, "large.mp3"), large);
        expect(filePreview(store, root, "large.mp3", bot)).toMatchObject({ fileKind: "audio", canDownload: true });
        expect(sharedFileMedia(root, "large.mp3")).toMatchObject({ kind: "audio", name: "large.mp3", size: large.length });
        expect(() => sharedFileBytes(root, "large.mp3")).toThrow("8 MB");
        writeFileSync(path.join(root, "large.pdf"), large);
        expect(filePreview(store, root, "large.pdf", bot)).toMatchObject({ fileKind: "pdf", canDownload: false });
        expect(() => sharedFileBytes(root, "large.pdf")).toThrow("8 MB");
    }
    finally {
        store.close();
        rmSync(dir, { recursive: true, force: true });
    }
});
it("keeps notes with the selected preview revision and assistant, including after reopening", () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nex-file-notes-"));
    const store = new CoreStore(dir, randomBytes(32), "fixture-owner");
    try {
        const bot = store.createBot("Reader"), other = store.createBot("Other");
        const target = "result.json";
        const write = (raw) => writeFileSync(path.join(dir, target), raw);
        write('{"message":"完成🎉"}');
        const preview = filePreview(store, dir, target, bot);
        if (!preview.exists || !preview.formatted)
            throw new Error("Expected a formatted JSON preview");
        const start = preview.formatted.indexOf("🎉");
        expect(preview.highlights?.some(span => span.kind === "string" && span.start <= start && span.end >= start + 2)).toBe(true);
        const note = { id: "comment", botId: bot, path: target, revision: preview.revision, start, end: start + 2, body: "核对结果" };
        const saved = changeFileAnnotation(store, dir, note, false);
        expect(saved.annotations).toEqual([{ id: note.id, start, end: start + 2, body: note.body }]);
        expect(changeFileAnnotation(store, dir, note, false)).toEqual(saved);
        expect(filePreview(store, dir, target, bot)).toMatchObject(saved);
        expect(filePreview(store, dir, target, other)).toMatchObject({ annotations: [] });
        expect(() => changeFileAnnotation(store, dir, { ...note, id: "bad-range", end: 500 }, false)).toThrow();
        write('{"message":9007199254740993}');
        expect(filePreview(store, dir, target, bot)).toMatchObject({ annotations: [], formatted: undefined });
        expect(() => changeFileAnnotation(store, dir, note, false)).toThrow("文件已变化");
        write('{"message":"完成🎉"}');
        expect(changeFileAnnotation(store, dir, note, true)).toEqual({ annotations: [] });
        expect(filePreview(store, dir, target, bot)).toMatchObject({ annotations: [] });
        const source = 'Write-Output "你好🎉"';
        writeFileSync(path.join(dir, "demo.ps1"), Buffer.concat([Buffer.from([0xff, 0xfe]), Buffer.from(source, "utf16le")]));
        expect(filePreview(store, dir, "demo.ps1", bot)).toMatchObject({ format: "PowerShell", content: source });
    }
    finally {
        store.close();
        rmSync(dir, { recursive: true, force: true });
    }
});
