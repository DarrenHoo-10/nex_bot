import { openIssues, severeIssue, type ReviewMember } from "../review-phase";
import "./review-issues.css";

const SHOWN_ISSUES = 3;
/** What the reviewer sent back, under the reviewer, until it is fixed. */
export function ReviewIssues({ member }: { member: ReviewMember }) {
  const issues = openIssues(member);
  if (!issues.length) return null;
  return <ul className="review-issues" aria-label="审查发现的问题">
    {issues.slice(0, SHOWN_ISSUES).map((entry, index) => <li key={index} title={entry.issue}>{severeIssue(entry.severity) ? <b>严重</b> : null}{entry.issue}</li>)}
    {issues.length > SHOWN_ISSUES ? <li className="is-more">还有 {issues.length - SHOWN_ISSUES} 个</li> : null}
  </ul>;
}
