import type { SessionSummary } from "../../../shared/cli-timeline";

export function summaryLines(summary: SessionSummary) {
  return [summary.goal,...summary.done.map(item => "• "+item),"当前："+summary.now,...(summary.next ? ["下一步："+summary.next] : [])];
}
export function SummaryText({summary}: {summary: SessionSummary}) {
  return <div className="session-summary-text">{summaryLines(summary).map((line,i) => <div key={i}>{line}</div>)}</div>;
}
