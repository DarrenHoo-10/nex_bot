import { randomBytes } from "node:crypto";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { expect, it } from "vitest";
import { changeFileAnnotation, filePreview } from "./file-preview.ts";
import { CoreStore } from "./store.ts";

it("keeps notes with the selected preview revision and assistant, including after reopening", () => {
  const dir = mkdtempSync(path.join(os.tmpdir(), "nex-file-notes-"));
  const store = new CoreStore(dir, randomBytes(32), "fixture-owner");
  try {
    const bot = store.createBot("Reader"), other = store.createBot("Other");
    const target = "result.json";
    const write = (raw: string) => writeFileSync(path.join(dir, target), raw);
    write('{"message":"完成🎉"}');
    const preview = filePreview(store, dir, target, bot);
    if (!preview.exists || !preview.formatted) throw new Error("Expected a formatted JSON preview");
    const start = preview.formatted.indexOf("🎉");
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
  } finally {
    store.close();
    rmSync(dir, { recursive: true, force: true });
  }
});
