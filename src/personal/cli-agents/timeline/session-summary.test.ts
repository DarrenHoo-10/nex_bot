import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { HOUR_MS as H } from "../../../../shared/cli-timeline";
import { SummaryText, summaryLines } from "../SessionSummary";
import { DaysChart } from "./DaysChart";
import { HoursChart, type HourRowView } from "./HoursChart";
import { buildScale, summaryTip } from "./timeline-model";

const tip = { show() {}, hide() {} };

it("uses one saved summary for the expanded row, the name tooltip and the detail card", () => {
  const summary = { goal: "发布预览", done: ["完成审查"], now: "等确认", next: "", generatedAt: 123 };
  const row: HourRowView = { key: "d:codex:a", title: "A", state: "idle", online: false, hasLedger: true, summary, depth: 0,
    turns: [{ id: "t", s: H, e: 2 * H, kind: "run", outcome: "end", prompt: "检查发布" }] };
  const scale = buildScale(row.turns, 0, 24 * H);
  const hours = (rows: HourRowView[], open: boolean, compact = false) => renderToStaticMarkup(createElement(HoursChart, {
    rows, scale, now: 24 * H, today: "1970-01-02", expanded: new Set(open ? [row.key] : []), compact,
    toggle() {}, toggleAll() {}, select() {}, tip }));
  const expanded = hours([row], true);
  for (const text of [summary.goal, summary.now]) expect(expanded).toContain(text);
  expect(expanded).not.toContain("下一步");
  expect(hours([row], false)).not.toContain(summary.goal);
  // A phone's narrow name column leaves the summary to the detail card.
  expect(hours([row], true, true)).not.toContain(summary.goal);
  expect(hours([{ ...row, summary: undefined }], true)).not.toContain("tl-summary");

  const detail = renderToStaticMarkup(createElement(SummaryText, { summary }));
  const hover = summaryTip(row.title, summary);
  for (const line of summaryLines(summary)) { expect(detail).toContain(line); expect(hover).toContain(line); }
  expect(summaryTip("A")).toBe("A");

  const days = renderToStaticMarkup(createElement(DaysChart, {
    rows: [{ key: row.key, title: "A", state: "idle", summary, depth: 0, days: [{ date: "1970-01-01", turns: 2, activeMs: H }] }],
    days: ["1970-01-01", "1970-01-02"], today: "1970-01-02", openDay() {}, select() {}, tip }));
  expect(days).toContain("1月1日 · 2 段活动 · 共 1 小时");
  expect(days).toContain("今天");
});
