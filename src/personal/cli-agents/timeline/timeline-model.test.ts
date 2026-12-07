import { expect, it } from "vitest";
import type { CliSessionKey } from "../../../../shared/cli-agents";
import { HOUR_MS as H, type TimelineSegment } from "../../../../shared/cli-timeline";
import { BREAK_W, CARD_GAP, HOUR_PX, arrangeRows, barCandidates, blockTone, blocks, breakLabel, buildScale, cardContent, describeBlock, fitText,
  layoutCards, monthGrid, rangeWindow, scaleTicks, sentence, shiftMonth, toggleAll, tone, type Block } from "./timeline-model";

const M = 60_000;
const run = (over: Partial<TimelineSegment>): TimelineSegment => ({ id: "t", s: 0, e: H, kind: "run", outcome: "end", ...over });
const wait = (over: Partial<TimelineSegment>): TimelineSegment => ({ ...run(over), kind: "wait" });
const one = (...turns: TimelineSegment[]): Block => ({ id: "x", s: 0, e: H, turns });
const key = (id: string) => `d:claude:${id}` as CliSessionKey;
const width = (text: string, kind?: string) => [...text].length * (kind === "time" ? 6 : 12);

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

it("merges turns under a quarter hour apart into one stretch of work, waits included", () => {
  const turns = [run({ id: "a", s: 0, e: 5 * M }), run({ id: "b", s: 12 * M, e: 20 * M }), wait({ id: "w", s: 20 * M, e: 30 * M, outcome: "open" }),
    run({ id: "c", s: 50 * M, e: 60 * M })];
  const list = blocks(turns);
  expect(list.map(b => [b.id, b.s / M, b.e / M, b.turns.length])).toEqual([["a", 0, 30, 3], ["c", 50, 60, 1]]);
  // A block keeps its waits striped inside; one made of a wait alone is the wait.
  expect(blockTone({ state: "waiting", online: true }, list[0])).toBe("done");
  expect(blockTone({ state: "waiting", online: true }, one(turns[2]))).toBe("wait");
  expect(blockTone({ state: "running", online: true }, one(run({ outcome: "open" })))).toBe("live");
});

it("words a bar from the plan, the request, a team message, the reply, then commits, keeping to the first that has words", () => {
  const row = { state: "running" as const, online: true, title: "会话时间线（第二期）" };
  expect(barCandidates(row, one(run({ outcome: "open", plan: { done: ["接入同步"], doing: "改侧边栏，把数字放右边" } })))).toEqual([
    ["接入同步；进行中：改侧边栏，把数字放右边", "进行中：改侧边栏，把数字放右边", "进行中：改侧边栏", "改侧边栏，把数字放右边", "改侧边栏"]]);
  // "继续" says nothing about the turn, so the reply speaks for it.
  expect(barCandidates(row, one(run({ prompt: "继续", reply: "已修复登录页的空指针。还有一处。" })))).toEqual([["已修复登录页的空指针。"], ["继续"]]);
  expect(barCandidates(row, one(run({ prompt: "修复登录页的空指针，顺便补测试", reply: "已修复。" })))[0]).toEqual(["修复登录页的空指针，顺便补测试", "修复登录页的空指针"]);
  // A team message reads as one line; one that only repeats the row's own title keeps who sent it.
  const followup = '<!-- nexagent-team:{"kind":"followup","heading":"主会话 → Codex · 实现","subtitle":"跟进要求 · 会话时间线（第二期）"} -->\n'
    + "[NexAgent team] From lead · message · 跟进要求 · 会话时间线（第二期）\n\n请修复审查意见：时间线滚动后标题错位。";
  expect(barCandidates(row, one(run({ prompt: followup })))[0]).toEqual(["跟进 · 请修复审查意见：时间线滚动后标题错位。", "跟进 · 请修复审查意见"]);
  const clipped = '<!-- nexagent-team:{"kind":"followup","heading":"主会话 → Codex · 实现","subtitle":"跟进要求 · 会话时间线（第二期）"';
  expect(barCandidates(row, one(run({ prompt: clipped })))[0]).toEqual(["跟进"]);
  const waiting = { state: "waiting" as const, online: true, title: "A" };
  const ask = wait({ outcome: "open", prompt: "要执行 git push，是否继续？" });
  expect(barCandidates(waiting, one(ask))).toEqual([["要执行 git push，是否继续？", "要执行 git push", "等你处理", "等你"]]);
  expect(cardContent(waiting, one(ask))).toEqual({ titles: [["等你处理", "等你"]], items: [], now: "", wait: "要执行 git push，是否继续？" });
});

it("cuts a request short rather than swap it for a shorter reply", () => {
  expect(fitText([["修复登录页的空指针，顺便补测试", "修复登录页的空指针"], ["已修复。"]], 80, width)).toBe("修复登录页…");
  expect(fitText([["修复登录页的空指针"], ["已修复。"]], 40, width)).toBe("");
  expect(fitText([[], ["已修复。"]], 80, width)).toBe("已修复。");
});

it("keeps a session on one line: a card stops before the next block and drops its list, then its title", () => {
  const turns = [run({ id: "a", s: H, e: H + 10 * M, prompt: "修复登录", reply: "已修复。" }),
    run({ id: "b", s: 1.5 * H, e: 1.75 * H, prompt: "补上兼容逻辑，再加测试", plan: { done: ["补上兼容逻辑", "新增两个测试"], doing: null } }),
    run({ id: "c", s: 1.8 * H, e: 2 * H, prompt: "再跑一遍 lint", events: [{ ts: 1.9 * H, kind: "commit", label: "提交 3f2a91c" }] })];
  const scale = buildScale(turns, 0, 24 * H);
  const list = blocks(turns);
  expect(list.map(b => b.turns.length)).toEqual([1, 2]);
  const [a, b] = layoutCards({ state: "idle", online: true, title: "A" }, list, scale, width, () => "09:00–09:15");
  expect(a.w).toBe(scale.x(1.5 * H) - CARD_GAP - scale.x(H));
  expect(a.mode).toBe("strip");
  // Titled by the block's first request (its first clause here); the list holds what came after, in order.
  expect(b).toMatchObject({ mode: "full", title: "补上兼容逻辑", showTime: true, items: ["新增两个测试", "再跑一遍 lint", "提交 3f2a91c"], height: 106 });
});

it("lists a request sent again once, and ends a list of team messages with the reply", () => {
  const row = { state: "idle" as const, online: true, title: "审查：待办改版" };
  const again = cardContent(row, one(run({ id: "1", prompt: "时间线你自己实现吧，现在这个效果太差了" }),
    run({ id: "2", prompt: "时间线你自己实现吧，现在这个效果太差了，UI完全不符合要求" }), run({ id: "3", prompt: "顺便看下手机端" })));
  expect(again.items).toEqual(["顺便看下手机端"]);
  const team = [run({ id: "t1", s: H, e: H + 20 * M, prompt: "[NexAgent] The lead assigned you a task. Run `nex task` and follow it." }),
    run({ id: "t2", s: H + 25 * M, e: 2 * H, reply: "复审通过，没有新问题。",
      prompt: '<!-- nexagent-team:{"kind":"followup","heading":"主会话 → Claude · 审查","subtitle":"跟进要求 · 审查：待办改版"} -->' })];
  const [card] = layoutCards(row, blocks(team), buildScale(team, 0, 24 * H), width, () => "09:00–10:00");
  expect(card).toMatchObject({ title: "接到任务", items: ["跟进", "复审通过，没有新问题。"] });
});

it("lists a block's turns on hover, without routine pings", () => {
  const row = { state: "idle" as const, online: true, title: "A", hasLedger: true };
  const b = { id: "x", s: 9 * H, e: 9.5 * H, turns: [
    run({ s: 9 * H, e: 9.2 * H, prompt: "修复登录页", events: [{ ts: 9.1 * H, kind: "commit", label: "提交 abc1234" }] }),
    run({ s: 9.3 * H, e: 9.5 * H, prompt: "[NexAgent] You have 1 new team message. Run `nex inbox`." })] };
  expect(describeBlock(row, b, "17:00–17:30")).toBe("17:00–17:30 · 30 分钟 · 2 轮\n17:00 修复登录页\n17:06 提交 abc1234");
});

it("colours live, waiting and finished turns", () => {
  expect(tone({ state: "running", online: true }, run({ outcome: "open" }))).toBe("live");
  expect(tone({ state: "running", online: false }, run({ outcome: "open" }))).toBe("done");
  expect(tone({ state: "waiting", online: true }, wait({ outcome: "open" }))).toBe("wait");
  expect(tone({ state: "idle", online: true }, wait({}))).toBe("waited");
});

it("orders sessions like the list: waiting, then running, by latest activity, with workers right under their lead", () => {
  const rows = [{ key: key("a"), title: "a", state: "idle", turns: [run({ e: 9 * H })] }, { key: key("b"), title: "b", state: "running", turns: [run({ e: 2 * H })] },
    { key: key("w"), title: "[NexAgent] The lead assigned you a task. Run `nex task` and follow it.", state: "waiting", turns: [run({ e: H })] },
    { key: key("d"), title: "d", state: "running", turns: [run({ e: 5 * H })] }];
  const names = new Map([[key("w"), { title: "实现 · 会话时间线", parent: key("a") }]]);
  expect(arrangeRows(rows, k => names.get(k)).map(r => [r.key, r.title, r.depth])).toEqual([
    [key("a"), "a", 0], [key("w"), "实现 · 会话时间线", 1], [key("d"), "d", 0], [key("b"), "b", 0]]);
  // Without a name the session's own title is cleaned; a loop of parents still shows everyone.
  expect(arrangeRows([rows[2]]).map(r => r.title)).toEqual(["接到任务"]);
  const loop = arrangeRows([{ key: key("x"), title: "x", state: "idle" }, { key: key("y"), title: "y", state: "idle" }],
    k => ({ title: k, parent: k === key("x") ? key("y") : key("x") }));
  expect(loop.map(r => r.key).sort()).toEqual([key("x"), key("y")]);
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
