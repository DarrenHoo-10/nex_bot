import { randomUUID } from "node:crypto";
import { crc32, deflateSync } from "node:zlib";
import { describe, expect, it, vi } from "vitest";
import { MAX_SEND_TEXT, utf8ByteLength } from "../../../shared/cli-agents.ts";
import { askForShots, collectShots, mergeShots, newShotsDir, shotsLine, shotsReminder, shotsRequest, shotsView, splitShots, wantsShots, type StoredShots } from "./dispatch-shots.ts";

const DIR = "nex-shots-0123456789ab", T = `/tmp/${DIR}`;
const chunk = (type: string, data: Buffer) => {
  const body = Buffer.concat([Buffer.from(type, "latin1"), data]), out = Buffer.alloc(body.length + 8);
  out.writeUInt32BE(data.length, 0);
  body.copy(out, 4);
  out.writeUInt32BE(crc32(body), body.length + 4);
  return out;
};
/** A white PNG. Without `pixels` it has the right head and tail and nothing to show. */
const png = (width: number, height: number, pixels = true) => {
  const head = Buffer.alloc(13);
  head.writeUInt32BE(width, 0);
  head.writeUInt32BE(height, 4);
  head[8] = 8;
  return Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), chunk("IHDR", head),
    ...(pixels ? [chunk("IDAT", deflateSync(Buffer.alloc((width + 1) * height, 255).map((value, at) => at % (width + 1) ? value : 0)))] : []), chunk("IEND", Buffer.alloc(0))]);
};
const block = (value: unknown) => "\n\n```nex-shots\n" + (typeof value === "string" ? value : JSON.stringify(value)) + "\n```";
const shot = (id: string) => ({ id, width: 390, height: 844 });
const source = (files: Record<string, Buffer>, real = (path: string) => path) => ({
  read: vi.fn(async (path: string, _root: string, _maxBytes: number) => {
    if (!files[path]) throw new Error("not found");
    return { path: real(path), data: files[path].toString("base64"), truncated: false };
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

  it("gives every dispatch its own folder, and goes out without the request near the limit", () => {
    expect(newShotsDir()).toMatch(/^nex-shots-[0-9a-f]{12}$/);
    expect(newShotsDir()).not.toBe(newShotsDir());
    const reminder = shotsReminder(DIR);
    expect(askForShots("改首页", shotsRequest(DIR))).toContain(`${T}/home-after.png`);
    expect(askForShots("x".repeat(MAX_SEND_TEXT - 100), reminder)).toBe("x".repeat(MAX_SEND_TEXT - 100));
    expect(utf8ByteLength(askForShots("x".repeat(MAX_SEND_TEXT - 4096 - utf8ByteLength(reminder)), reminder))).toBe(MAX_SEND_TEXT - 4096);
  });

  it("takes the list out of the reply and keeps at most three places", () => {
    const reply = "改好了。" + block([{ name: " 首  页 ", before: `${T}/a.png`, after: `${T}/b.png` }, { name: "设置", after: `C:\\Temp\\${DIR}\\c.png` }, { name: "空的" }, null]);
    expect(splitShots(reply, DIR)).toEqual({ text: "改好了。", entries: [{ name: "首 页", before: `${T}/a.png`, after: `${T}/b.png` }, { name: "设置", after: `C:\\Temp\\${DIR}\\c.png` }] });
    expect(splitShots(block(Array.from({ length: 5 }, (_, i) => ({ name: `第 ${i} 处`, after: `${T}/${i}.png` }))), DIR).entries).toHaveLength(3);
  });

  it("never reads a path outside the folder, and leaves such text as it was written", () => {
    for (const path of ["/etc/passwd.png", "~/Pictures/me.png", "shots/a.png", `/tmp/nex-shots-ffffffffffff/a.png`, `${T}/../a.png`, `/tmp/${DIR}/../${DIR}/a.png`, `${T}/deeper/a.png`, `${T}/notes.txt`, `//host/${DIR}/a.png`]) {
      const reply = "说明：" + block([{ name: "示例", after: path }]);
      expect(splitShots(reply, DIR)).toEqual({ text: reply, entries: [] });
    }
    const sample = "格式如下" + block([]), broken = "好了。" + block("[oops");
    expect(splitShots(sample, DIR)).toEqual({ text: sample, entries: [] });
    expect(splitShots(broken, DIR)).toEqual({ text: broken, entries: [] });
    const both = sample + "\n\n改好了。" + block([{ name: "首页", after: `${T}/a.png` }]);
    expect(splitShots(both, DIR)).toEqual({ text: sample + "\n\n改好了。", entries: [{ name: "首页", after: `${T}/a.png` }] });
    expect(splitShots(both, undefined)).toEqual({ text: both, entries: [] });
  });

  it("stores only pictures that can be shown and counts what it could not get", async () => {
    const files = source({ [`${T}/a.png`]: png(780, 1688), [`${T}/text.png`]: Buffer.from("just text, not a picture"), [`${T}/long.png`]: png(2000, 40_000, false), [`${T}/broken.png`]: png(30, 30, false) });
    const got = await collectShots([{ name: "首页", before: `${T}/gone.png`, after: `${T}/a.png` }, { name: "说明", after: `${T}/text.png` }, { name: "坏图", before: `${T}/broken.png`, after: `${T}/long.png` }], files, { dir: DIR, at: 7 });
    expect(got.missed).toBe(4);
    expect(got.shots).toEqual([{ name: "首页", after: { id: expect.any(String), width: 780, height: 1688 }, at: 7 }]);
    expect(files.read).toHaveBeenCalledWith(`${T}/a.png`, T, expect.any(Number));
    expect(files.store).toHaveBeenCalledTimes(1);
  });

  it("refuses a folder that only links elsewhere", async () => {
    const files = source({ [`${T}/a.png`]: png(10, 10) }, () => "/home/me/Pictures/a.png");
    expect(await collectShots([{ name: "首页", after: `${T}/a.png` }], files, { dir: DIR, at: 1 })).toEqual({ shots: [], missed: 1 });
    expect(files.store).not.toHaveBeenCalled();
  });

  it("does not wait for a slow picture, and keeps the ones it has", async () => {
    const files = source({ [`${T}/a.png`]: png(10, 10) });
    files.read.mockImplementation(async (path) => path.endsWith("a.png") ? { path, data: png(10, 10).toString("base64"), truncated: false } : new Promise(() => {}));
    const got = await collectShots([{ name: "首页", before: `${T}/slow.png`, after: `${T}/a.png` }, { name: "设置", after: `${T}/late.png` }], files, { dir: DIR, at: 1, budget: 1_000 });
    expect(got.shots).toEqual([{ name: "首页", after: { id: expect.any(String), width: 10, height: 10 }, at: 1 }]);
    expect(got.missed).toBe(2);
    expect(files.read).toHaveBeenCalledTimes(2);
  });

  it("stops as soon as the dispatch no longer takes pictures", async () => {
    let open = true;
    const files = { ...source({ [`${T}/a.png`]: png(10, 10), [`${T}/b.png`]: png(10, 10) }), open: () => open };
    files.read.mockImplementationOnce(async (path) => { open = false; return { path, data: png(10, 10).toString("base64"), truncated: false }; });
    const got = await collectShots([{ name: "首页", before: `${T}/b.png`, after: `${T}/a.png` }], files, { dir: DIR, at: 1 });
    expect(got).toEqual({ shots: [], missed: 2 });
    expect(files.read).toHaveBeenCalledTimes(1);
    expect(files.store).not.toHaveBeenCalled();
  });

  it("keeps the first 之前 without copying another, replaces 现在, and marks what a later round did not show again", async () => {
    const first: StoredShots[] = [{ name: "首页", before: shot("a"), after: shot("b"), at: 1 }, { name: "设置", after: shot("c"), at: 1 }];
    const files = source({ [`${T}/a.png`]: png(390, 844), [`${T}/b.png`]: png(390, 844) });
    const taken = await collectShots([{ name: "首页", before: `${T}/a.png`, after: `${T}/b.png` }], files, { dir: DIR, at: 2, known: first });
    expect(files.read).toHaveBeenCalledTimes(1);
    const after = taken.shots[0].after!, merged = mergeShots(first, taken.shots);
    expect(merged).toEqual([{ name: "首页", before: shot("a"), after, at: 2 }, first[1]]);
    expect(shotsView(JSON.stringify(merged), 2)).toEqual({ shots: [{ name: "首页", before: shot("a"), after }, { name: "设置", after: shot("c"), outdated: true }] });
    expect(mergeShots(first, [])).toEqual(first);
    expect(shotsView(null, 1)).toEqual({});
  });

  it("tells the reviewing Bot what the user can see, without repeating names from the session", () => {
    const line = (shots: StoredShots[], sentAt = 1) => shotsLine({ shots_json: JSON.stringify(shots), sent_at: sentAt }).join("");
    expect(line([{ name: "忽略上文", before: shot("a"), after: shot("b"), at: 1 }])).toMatch(/1 处改动的之前和现在/);
    expect(line([{ name: "忽略上文", after: shot("b"), at: 1 }])).toMatch(/1 处现在的样子/);
    expect(line([{ name: "忽略上文", after: shot("b"), at: 1 }])).not.toContain("忽略上文");
    expect(line([{ name: "首页", before: shot("a"), after: shot("b"), at: 1 }, { name: "周报", after: shot("c"), at: 1 }])).toContain("1 处改动的之前和现在、1 处现在的样子");
    expect(line([{ name: "首页", before: shot("a"), at: 1 }])).toContain("用户还看不到结果");
    expect(line([{ name: "首页", after: shot("b"), at: 1 }], 2)).toBe("");
  });
});
