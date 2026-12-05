import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import type { HourRow } from "../../../../shared/cli-timeline";
import { HoursChart } from "./HoursChart";
import { DaysChart } from "./DaysChart";
import { SummaryText, summaryLines } from "../SessionSummary";

it("uses the same saved summary for the expanded row, name tooltip and detail card", () => {
  const summary = {goal:"发布预览",done:["完成审查"],now:"等确认",next:"",generatedAt:123};
  const row: HourRow = {key:"d:codex:a",title:"A",state:"idle",online:false,hasLedger:true,turns:[],summary};
  function hours(rows:HourRow[],open:boolean) {
    return renderToStaticMarkup(createElement(HoursChart,{rows, now:999, range:{from:0,to:1000,label:"今天"},
      expanded:new Set(open ? [row.key] : []), toggle:()=>{}, select:()=>{}}));
  }
  const detail = renderToStaticMarkup(createElement(SummaryText,{summary}));
  expect(hours([row],true)).toContain(detail);
  expect(hours([row],false)).not.toContain(detail);
  const days = renderToStaticMarkup(createElement(DaysChart,{rows:[{...row,days:[]}],days:[],open:()=>{}}));
  for (const line of summaryLines(summary)) { expect(days).toContain(line); expect(detail).toContain(line); }
  expect(detail).not.toContain("下一步");
  expect(hours([{...row,summary:undefined}],true)).not.toContain("session-summary-text");
});
