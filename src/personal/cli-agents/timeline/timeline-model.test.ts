import { expect, it } from "vitest";
import { HOUR_MS as H, type TimelineSegment } from "../../../../shared/cli-timeline";
import { BREAK_W, CARD_GAP, HOUR_PX, barCandidates, breakLabel, buildScale, cardContent, layoutCards, monthGrid, rangeWindow, scaleTicks,
  sentence, shiftMonth, sortRows, toggleAll, tone } from "./timeline-model";

const M = 60_000;
const run = (over: Partial<TimelineSegment>): TimelineSegment => ({ id: "t", s: 0, e: H, kind: "run", outcome: "end", ...over });
const wait = (over: Partial<TimelineSegment>): TimelineSegment => ({ ...run(over), kind: "wait" });

it("starts at the first activity, pads a quarter hour and folds idle time across all rows", () => {
  const scale = buildScale([{ s: H + 20 * M, e: 2 * H }, { s: 2.5 * H, e: 3 * H }, { s: 20 * H, e: 21 * H }], 0, 24 * H);
  expect(scale.parts.map(p => [p.s / H, p.e / H, p.gap])).toEqual([[1, 4, false], [4, 19, true], [19, 22, false]]);
  expect(scale.parts[1].width).toBe(BREAK_W);
  expect(scale.width).toBe(6 * HOUR_PX + BREAK_W);
  // Epoch 0 is 08:00 in China; the first hour after the fold crosses into a new day and carries the date.
  expect(scaleTicks(scale).map(t => t.label)).toEqual(["09:00", "10:00", "11:00", "1月2日 04:00", "05:00", "06:00"]);
  expect(breakLabel(scale.parts[1])).toBe("15 小时");
});

it("dates midnight and keeps time monotonic through a fold", () => {
  const night = buildScale([{ s: 15 * H, e: 17 * H }], 0, 24 * H);
  expect(scaleTicks(night).find(t => t.ts === 16 * H)).toEqual({ ts: 16 * H, label: "1月2日", major: true });
  const scale = buildScale([{ s: H, e: 2 * H }, { s: 2.75 * H, e: 3 * H }, { s: 12 * H, e: 13 * H }], 0, 24 * H);
  expect(scale.parts.map(p => p.gap)).toEqual([false, true, false]);
  let previous = -1;
  for (let ts = H; ts <= 13 * H; ts += H / 4) {
    expect(scale.x(ts)).toBeGreaterThan(previous);
    previous = scale.x(ts);
  }
});

it("ends a live range an hour after now", () => {
  const scale = buildScale([{ s: 10 * H, e: 11 * H }], 0, 11.5 * H, 11.5 * H);
  expect([scale.start / H, scale.end / H]).toEqual([9, 13]);
  expect(scale.x(11.5 * H)).toBe(2.5 * HOUR_PX);
});

it.each([["修复 foo.ts 的类型错误。下一句", "修复 foo.ts 的类型错误。"], ["升级到 v0.9.74. Next", "升级到 v0.9.74"], ["第一行\r\n第二行", "第一行"]])(
  "takes the first sentence of %s", (text, first) => expect(sentence(text)).toBe(first));

it("labels a bar from plan steps, then the request, then the reply, longest first", () => {
  const row = { state: "running" as const };
  expect(barCandidates(row, run({ outcome: "open", plan: { done: ["接入同步"], doing: "改侧边栏，把数字放右边" } }))).toEqual([
    "接入同步；进行中：改侧边栏，把数字放右边", "进行中：改侧边栏，把数字放右边", "进行中：改侧边栏", "改侧边栏，把数字放右边", "改侧边栏", "接入同步"]);
  // "继续" says nothing about the turn, so the reply speaks for it.
  expect(barCandidates(row, run({ prompt: "继续", reply: "已修复登录页的空指针。还有一处。" }))).toEqual(["已修复登录页的空指针。"]);
  expect(barCandidates(row, run({ prompt: "修复登录页的空指针，顺便补测试" }))).toEqual(["修复登录页的空指针，顺便补测试", "修复登录页的空指针"]);
  expect(barCandidates({ state: "waiting" }, wait({ outcome: "open", prompt: "要执行 git push，是否继续？" })))
    .toEqual(["要执行 git push，是否继续？", "要执行 git push", "等你处理", "等你"]);
  expect(cardContent({ state: "waiting" }, wait({ outcome: "open", prompt: "要执行 git push，是否继续？" })))
    .toEqual({ titles: ["等你处理", "等你"], items: ["要执行 git push，是否继续？"], now: "" });
});

it("keeps a session on one line: a card stops before the next turn and drops its list, then its title", () => {
  const turns = [run({ id: "a", s: H, e: H + 15 * M, prompt: "修复登录", reply: "已修复。" }),
    run({ id: "b", s: 1.5 * H, e: 2 * H, prompt: "补上兼容逻辑，再加测试", plan: { done: ["补上兼容逻辑", "新增两个测试"], doing: null },
      events: [{ ts: 1.9 * H, kind: "commit", label: "提交 3f2a91c" }] })];
  const scale = buildScale(turns, 0, 24 * H);
  const width = (text: string, kind?: string) => text.length * (kind === "time" ? 6 : 12);
  const [a, b] = layoutCards({ state: "idle", online: true }, turns, scale, width, () => "09:00–09:15");
  expect(a.w).toBe(scale.x(1.5 * H) - CARD_GAP - scale.x(H));
  expect(a.mode).toBe("strip");
  // The title is the request's first clause; the plan step it repeats leaves the list.
  expect(b).toMatchObject({ mode: "full", title: "补上兼容逻辑", showTime: true, items: ["新增两个测试", "提交 3f2a91c"] });
});

it("colours live, waiting and finished turns", () => {
  expect(tone({ state: "running", online: true }, run({ outcome: "open" }))).toBe("live");
  expect(tone({ state: "running", online: false }, run({ outcome: "open" }))).toBe("done");
  expect(tone({ state: "waiting", online: true }, wait({ outcome: "open" }))).toBe("wait");
  expect(tone({ state: "idle", online: true }, wait({}))).toBe("waited");
});

it("puts sessions waiting for you first, then running ones, each by latest activity", () => {
  const rows = [{ key: "a", state: "idle", turns: [run({ e: 9 * H })] }, { key: "b", state: "running", turns: [run({ e: 2 * H })] },
    { key: "c", state: "waiting", turns: [run({ e: H })] }, { key: "d", state: "running", turns: [run({ e: 5 * H })] }];
  expect(sortRows(rows).map(r => r.key)).toEqual(["c", "d", "b", "a"]);
  expect(toggleAll(["a", "b"], new Set(["a"]))).toEqual(new Set(["a", "b"]));
  expect(toggleAll(["a"], new Set(["a"]))).toEqual(new Set());
});

it("turns a picked range into a window: hours for one day, days for up to seven", () => {
  const now = Date.parse("2026-12-05T16:40:00+08:00");
  expect(rangeWindow({ kind: "last24" }, now)).toMatchObject({ from: now - 24 * H, to: now, live: true, hours: true, label: "最近 24 小时" });
  expect(rangeWindow({ kind: "days", start: "2026-12-05", end: "2026-12-05" }, now)).toMatchObject({ live: true, hours: true, label: "今天", to: now });
  expect(rangeWindow({ kind: "days", start: "2026-12-04", end: "2026-12-04" }, now)).toMatchObject({ live: false, hours: true, label: "昨天" });
  const week = rangeWindow({ kind: "days", start: "2026-11-29", end: "2026-12-05" }, now);
  expect(week).toMatchObject({ hours: false, label: "11月29日 – 12月5日", to: now });
  expect(week.days).toHaveLength(7);
  const grid = monthGrid("2026-12-01");
  expect([grid.length, grid[0], grid[1]]).toEqual([42, "2026-11-30", "2026-12-01"]);
  expect([shiftMonth("2026-12-01", 1), shiftMonth("2026-01-01", -1)]).toEqual(["2027-01-01", "2025-12-01"]);
});
