import { randomUUID } from "node:crypto";
import { describe, expect, it, vi } from "vitest";
import { MAX_SEND_TEXT, utf8ByteLength } from "../../../shared/cli-agents.ts";
import { askForShots, collectShots, mergeShots, SHOTS_AGAIN, SHOTS_REQUEST, shotsView, splitShots, wantsShots, type StoredShots } from "./dispatch-shots.ts";

const png = (width: number, height: number) => {
  const bytes = Buffer.alloc(33);
  Buffer.from([137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13]).copy(bytes);
  bytes.write("IHDR", 12, "latin1");
  bytes.writeUInt32BE(width, 16);
  bytes.writeUInt32BE(height, 20);
  return Buffer.concat([bytes, Buffer.from([0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130])]);
};
const block = (value: unknown) => "\n\n```nex-shots\n" + (typeof value === "string" ? value : JSON.stringify(value)) + "\n```";
const shot = (id: string) => ({ id, width: 390, height: 844 });
const source = (files: Record<string, Buffer>) => ({
  read: vi.fn(async (path: string) => {
    if (!files[path]) throw new Error("not found");
    return { data: files[path].toString("base64"), truncated: false };
  }),
  store: vi.fn(async (_bytes: Buffer) => ({ path: `/api/cli-agents/images/${randomUUID()}` })),
});

describe("before and after pictures of a dispatch", () => {
  it("asks for them when the Bot says so, and otherwise reads the task", () => {
    expect(wantsShots(true, "修解析器", "")).toBe(true);
    expect(wantsShots(false, "改首页样式", "")).toBe(false);
    expect(wantsShots(undefined, "改首页样式", "")).toBe(true);
    expect(wantsShots(undefined, "Polish", "Fix the dark mode colors")).toBe(true);
    expect(wantsShots(undefined, "修解析器", "build the queue, guide users")).toBe(false);
  });

  it("goes out without the request when the prompt is near the limit", () => {
    expect(askForShots("改首页", SHOTS_REQUEST)).toContain("nex-shots");
    const long = "x".repeat(MAX_SEND_TEXT - 100);
    expect(askForShots(long, SHOTS_AGAIN)).toBe(long);
    expect(utf8ByteLength(askForShots("x".repeat(MAX_SEND_TEXT - 4096 - utf8ByteLength(SHOTS_AGAIN)), SHOTS_AGAIN))).toBe(MAX_SEND_TEXT - 4096);
  });

  it("takes the list out of the reply", () => {
    const reply = "改好了。" + block([{ name: " 首  页 ", before: "/tmp/a.png", after: "/tmp/b.png" }, { name: "设置", after: "/tmp/c.png" }, { name: "空的" }, null]);
    expect(splitShots(reply)).toEqual({ text: "改好了。", entries: [{ name: "首 页", before: "/tmp/a.png", after: "/tmp/b.png" }, { name: "设置", after: "/tmp/c.png" }] });
  });

  it("keeps at most three places and leaves a broken list as it was written", () => {
    expect(splitShots(block(Array.from({ length: 5 }, (_, i) => ({ name: `第 ${i} 处`, after: `/tmp/${i}.png` })))).entries).toHaveLength(3);
    const broken = "好了。" + block("[oops");
    expect(splitShots(broken)).toEqual({ text: broken, entries: [] });
    expect(splitShots("没有截图")).toEqual({ text: "没有截图", entries: [] });
  });

  it("stores only real pictures and counts what it could not get", async () => {
    const files = source({ "/tmp/a.png": png(780, 1688), "/tmp/notes": Buffer.from("just text, not a picture") });
    const got = await collectShots([{ name: "首页", before: "/tmp/gone.png", after: "/tmp/a.png" }, { name: "说明", after: "/tmp/notes" }], files, 7);
    expect(got.missed).toBe(2);
    expect(got.shots).toEqual([{ name: "首页", after: { id: expect.any(String), width: 780, height: 1688 }, at: 7 }]);
    expect(files.store).toHaveBeenCalledTimes(1);
  });

  it("stops reading once the time is up", async () => {
    let now = 0;
    const files = source({ "/tmp/a.png": png(10, 10), "/tmp/b.png": png(10, 10) });
    files.read.mockImplementationOnce(async () => { now = 60_000; return { data: png(10, 10).toString("base64"), truncated: false }; });
    const got = await collectShots([{ name: "首页", before: "/tmp/a.png", after: "/tmp/b.png" }], files, 1, () => now);
    expect(got.missed).toBe(1);
    expect(files.read).toHaveBeenCalledTimes(1);
  });

  it("keeps the first 之前, replaces 现在, and marks what a later round did not show again", () => {
    const first: StoredShots[] = [{ name: "首页", before: shot("a"), after: shot("b"), at: 1 }, { name: "设置", after: shot("c"), at: 1 }];
    const merged = mergeShots(first, [{ name: "首页", before: shot("x"), after: shot("d"), at: 2 }]);
    expect(merged).toEqual([{ name: "首页", before: shot("a"), after: shot("d"), at: 2 }, first[1]]);
    expect(shotsView(JSON.stringify(merged), 2)).toEqual({ shots: [{ name: "首页", before: shot("a"), after: shot("d") }, { name: "设置", after: shot("c"), outdated: true }] });
    expect(mergeShots(first, [])).toEqual(first);
    expect(shotsView(null, 1)).toEqual({});
  });
});
