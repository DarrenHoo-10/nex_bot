// Structured collaboration ("协作") message card rendered in TranscriptView
// with a unified neutral surface and restrained dot-and-text status markers.
import { lazy, Suspense, useState } from "react";
import {
  AlertTriangle,
  Bell,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  ChevronUp,
  ClipboardCheck,
  FileCode2,
  HelpCircle,
  MessageSquareReply,
  Send,
  Wrench,
  XCircle,
} from "lucide-react";
import type { CliSessionKey } from "../../../shared/cli-agents";
import { HarnessMark } from "./tokendance/HarnessMark";
import { TEAM_WORKER_STATUS_LABEL, type CliTeamCard, type CliTeamCardKind, type CliTeamWorkerStatus, type ResolveTeamCardSession } from "./team";
import { usePhoneWidth } from "./use-phone-width";
import "./team-card.css";

const RichText = lazy(() => import("../AgentDesktop").then((module) => ({ default: module.RichText })));

const CARD_KIND_BADGE: Record<CliTeamCardKind, string> = {
  task: "派发",
  report: "汇报",
  review: "审查",
  followup: "修改",
  question: "提问",
  answer: "答复",
  nudge: "催促",
  escalation: "异常",
  done: "交付",
};

function cardIcon(card: CliTeamCard) {
  if (card.outcome === "failed") return XCircle;
  switch (card.kind) {
    case "task":
      return Send;
    case "report":
    case "done":
      return CheckCircle2;
    case "review":
      return ClipboardCheck;
    case "followup":
      return Wrench;
    case "question":
      return HelpCircle;
    case "answer":
      return MessageSquareReply;
    case "nudge":
      return Bell;
    case "escalation":
      return AlertTriangle;
  }
}

const MAX_BRIEF_FILES = 4;

function severityTone(severity: string): "high" | "medium" | "low" {
  const sev = severity.toLowerCase();
  if (sev === "p0" || sev === "p1" || sev === "critical" || sev === "high") return "high";
  if (sev === "p2" || sev === "medium") return "medium";
  return "low";
}

function normalizeComparableText(text: string): string {
  return text
    .replace(/(^|\n)\s*#{1,6}\s+/g, "$1")
    .replace(/(^|\n)\s*(?:[-*•]|\d+[.)、])\s+/g, "$1")
    .replace(/\*\*([^*]+)\*\*/g, "$1")
    .replace(/__([^_]+)__/g, "$1")
    .replace(/`([^`]+)`/g, "$1")
    .replace(/\s+/g, " ")
    .trim()
    .toLowerCase();
}

function workerStatusTone(status: CliTeamWorkerStatus): "running" | "waiting" | "reported" | "failed" | "stopped" {
  switch (status) {
    case "starting":
    case "running":
      return "running";
    case "waiting":
      return "waiting";
    case "reported":
      return "reported";
    case "failed":
      return "failed";
    case "stopped":
      return "stopped";
  }
}

export function TeamMessageCard({
  card,
  dispatch,
  onSelectSession,
  resolveSession,
}: {
  card: CliTeamCard;
  dispatch?: { current: boolean; status: CliTeamWorkerStatus };
  onSelectSession?(key: CliSessionKey): void;
  resolveSession: ResolveTeamCardSession;
}) {
  const [expanded, setExpanded] = useState(false);
  const Icon = cardIcon(card);
  const jumpKey = resolveSession(card);
  const badge = card.outcome === "failed" ? "失败" : CARD_KIND_BADGE[card.kind];
  const isDispatch = card.kind === "task" || card.kind === "followup";
  const isReportLike = card.kind === "report" || card.kind === "review" || card.kind === "escalation";
  const isSummaryCard = isDispatch || isReportLike;
  const isBlocked = card.kind === "escalation" || Boolean(card.blocker && card.outcome !== "succeeded");

  // A saved report belongs to its run even after the native session is reused.
  // Only the current assignment may show live activity or act as a shortcut.
  const dispatchStatus = dispatch?.current || dispatch?.status === "reported" ? dispatch.status : undefined;
  const statusPill = card.outcome === "failed"
    ? { label: "失败", tone: "failed" as const }
    : isBlocked
      ? { label: "已阻塞", tone: "failed" as const }
      : card.outcome === "succeeded"
        ? { label: "已完成", tone: "reported" as const }
        : dispatchStatus
          ? { label: TEAM_WORKER_STATUS_LABEL[dispatchStatus], tone: workerStatusTone(dispatchStatus) }
          : null;

  const normGoal = card.goal ? normalizeComparableText(card.goal) : "";
  const normBrief = card.brief ? normalizeComparableText(card.brief) : "";
  const normBlocker = card.blocker ? normalizeComparableText(card.blocker) : "";

  const showDispatchBrief = isDispatch
    ? (card.brief && normBrief !== normGoal ? card.brief : (!card.goal ? card.body : undefined))
    : undefined;
  const showReportBrief = isReportLike
    ? (card.brief && normBrief !== normBlocker ? card.brief : (!card.blocker ? card.body : undefined))
    : undefined;
  const showGenericBody = !isSummaryCard ? (card.brief || card.body) : undefined;

  const renderedFallbackBody = Boolean(
    card.body && (
      (isDispatch && !card.brief && !card.goal)
      || (isReportLike && !card.brief && !card.blocker)
    ),
  );

  const findingCounts = card.findingCounts ?? [];
  const totalFindings = findingCounts.reduce((sum, entry) => sum + entry.count, 0);
  const showReviewStrip = card.kind === "review" && (findingCounts.length > 0 || card.outcome !== "failed");
  const showBlockerBox = Boolean(card.blocker || card.needsHelp);

  const visibleSummaryText = normalizeComparableText(
    [card.goal, showDispatchBrief, showReportBrief, card.blocker, card.needsHelp].filter(Boolean).join(" "),
  );
  const normBody = card.body ? normalizeComparableText(card.body) : "";
  const hasExtraBody = Boolean(
    isSummaryCard
    && card.body
    && !renderedFallbackBody
    && normBody.length > 0
    && (!visibleSummaryText || !visibleSummaryText.includes(normBody)),
  );
  const allFiles = card.files ?? [];
  const visibleFiles = expanded ? allFiles : allFiles.slice(0, MAX_BRIEF_FILES);
  const hiddenFiles = Math.max(0, allFiles.length - visibleFiles.length);
  const hasExtraFiles = allFiles.length > MAX_BRIEF_FILES;
  const hasFindingsDetails = Boolean(card.findings?.length);
  const canExpand = isSummaryCard && (hasExtraBody || hasExtraFiles || hasFindingsDetails);

  // Only the live row synthesized from a worker is a navigation shortcut.
  // Actual task mail retains the full envelope and disclosure controls.
  const narrow = usePhoneWidth();
  const assignment = narrow && dispatch?.current && card.kind === "task" && !!card.assignee;
  const showDispatchMeta = !assignment && isDispatch && Boolean(card.assignee);
  const showReportMeta = isReportLike && Boolean(card.workerName || card.taskTitle);
  const hasContent = Boolean(
    showDispatchMeta
    || showReportMeta
    || (isDispatch && (card.goal || showDispatchBrief))
    || showReviewStrip
    || showReportBrief
    || showBlockerBox
    || showGenericBody
    || visibleFiles.length
    || canExpand,
  );

  const taskTitle = card.taskTitle || card.subtitle || card.heading;
  const assignmentLabel = assignment && <>
    {card.targetEngine && <HarnessMark agentId={card.targetEngine} size="md"/>}
    <span className="na-assignment-copy">
      <strong>{taskTitle}</strong>
      <span>{card.heading}{card.role && ` · ${card.role}`}</span>
    </span>
    {statusPill && <span className="na-team-status" data-tone={statusPill.tone}>{statusPill.label}</span>}
  </>;

  return (
    <article
      className="na-team-card"
      data-kind={card.kind}
      data-assignment={assignment ? "1" : undefined}
      data-outcome={card.outcome}
      data-blocked={isBlocked ? "1" : undefined}
      data-brief={isSummaryCard ? "1" : undefined}
      data-has-findings={totalFindings > 0 ? "1" : undefined}
      data-testid="cli-team-card"
    >
      {assignment ? (
        jumpKey && onSelectSession ? (
          <button type="button" className="na-assignment" onClick={() => onSelectSession(jumpKey)}>
            <span className="na-sr">打开子会话，</span>
            {assignmentLabel}
            <ChevronRight size={16} aria-hidden="true"/>
          </button>
        ) : <div className="na-assignment">{assignmentLabel}</div>
      ) : <header className="na-team-card-head">
        <span className="na-team-card-mark" aria-hidden="true">
          {card.actorEngine ? <HarnessMark agentId={card.actorEngine} size="sm" /> : <Icon size={16} />}
        </span>
        <span className="na-team-card-tag">{badge}</span>
        <div className="na-team-card-heading">
          <strong>{card.heading}</strong>
          {card.subtitle ? <span className="na-team-card-sub">· {card.subtitle}</span> : null}
        </div>
        <div className="na-team-card-right">
          {statusPill ? (
            <span className="na-team-status" data-tone={statusPill.tone}>
              {statusPill.label}
            </span>
          ) : null}
          {jumpKey && onSelectSession ? (
            <button
              type="button"
              className="na-team-card-jump"
              aria-label={`打开关联会话：${card.subtitle || card.heading}`}
              onClick={() => onSelectSession(jumpKey)}
            >
              <span>查看</span>
              <ChevronRight size={13} aria-hidden="true" />
            </button>
          ) : null}
        </div>
      </header>}

      {hasContent ? (
        <div className="na-team-card-content">
          {showDispatchMeta ? (
            <div className="na-team-card-meta" aria-label="派发对象">
              <span className="na-team-meta-item">
                <span className="na-team-meta-label">指派</span>
                {card.targetEngine ? <HarnessMark agentId={card.targetEngine} size="sm" /> : null}
                <span className="na-team-meta-value">{card.assignee}</span>
                {card.role ? <span className="na-team-meta-role">· {card.role}</span> : null}
              </span>
            </div>
          ) : null}

          {showReportMeta ? (
            <div className="na-team-card-meta" aria-label="汇报信息">
              {card.workerName ? (
                <span className="na-team-meta-item">
                  <span className="na-team-meta-label">工人</span>
                  <span className="na-team-meta-value">{card.workerName}</span>
                  {card.role ? <span className="na-team-meta-role">· {card.role}</span> : null}
                </span>
              ) : null}
              {card.taskTitle ? (
                <span className="na-team-meta-item">
                  <span className="na-team-meta-label">任务</span>
                  <span className="na-team-meta-value">{card.taskTitle}</span>
                </span>
              ) : null}
            </div>
          ) : null}

          {isDispatch && (card.goal || showDispatchBrief) ? (
            <div className="na-team-kv-list">
              {card.goal ? (
                <div className="na-team-kv">
                  <span className="na-team-kv-label">目标</span>
                  <span className="na-team-kv-value is-goal">{card.goal}</span>
                </div>
              ) : null}
              {showDispatchBrief ? (
                card.goal ? (
                  <div className="na-team-kv">
                    <span className="na-team-kv-label">内容</span>
                    <div className="na-team-kv-value na-team-card-body markdown">
                      <Suspense fallback={<p className="cli-plain">{showDispatchBrief}</p>}>
                        <RichText value={showDispatchBrief} />
                      </Suspense>
                    </div>
                  </div>
                ) : (
                  <div className="na-team-card-body markdown">
                    <Suspense fallback={<p className="cli-plain">{showDispatchBrief}</p>}>
                      <RichText value={showDispatchBrief} />
                    </Suspense>
                  </div>
                )
              ) : null}
            </div>
          ) : null}

          {showReviewStrip ? (
            <div className="na-team-brief-counts" aria-label="审查问题简报">
              {findingCounts.length > 0 ? (
                <>
                  <span className="na-team-brief-total">发现 {totalFindings} 个问题</span>
                  {findingCounts.map((entry) => (
                    <span key={entry.severity} className="na-team-severity-pill" data-severity={severityTone(entry.severity)}>
                      {/^P\d$/i.test(entry.label) ? `${entry.count} 个 ${entry.label}` : `${entry.count} 个${entry.label}优先级`}
                    </span>
                  ))}
                </>
              ) : (
                <span className="na-team-severity-pill" data-severity="clean">未发现问题</span>
              )}
            </div>
          ) : null}

          {showReportBrief ? (
            <div className="na-team-card-body markdown">
              <Suspense fallback={<p className="cli-plain">{showReportBrief}</p>}>
                <RichText value={showReportBrief} />
              </Suspense>
            </div>
          ) : null}

          {showBlockerBox ? (
            <div className="na-team-blocker-box" role="status" aria-label="阻塞与协助信息">
              {card.blocker ? (
                <div className="na-team-blocker-row">
                  <span className="na-team-blocker-label">
                    <AlertTriangle size={12} aria-hidden="true" />
                    阻塞原因
                  </span>
                  <span className="na-team-blocker-text">{card.blocker}</span>
                </div>
              ) : null}
              {card.needsHelp ? (
                <div className="na-team-blocker-row">
                  <span className="na-team-blocker-label" data-kind="help">
                    <HelpCircle size={12} aria-hidden="true" />
                    需要协助
                  </span>
                  <span className="na-team-blocker-text">{card.needsHelp}</span>
                </div>
              ) : null}
            </div>
          ) : null}

          {showGenericBody ? (
            <div className="na-team-card-body markdown">
              <Suspense fallback={<p className="cli-plain">{showGenericBody}</p>}>
                <RichText value={showGenericBody} />
              </Suspense>
            </div>
          ) : null}

          {visibleFiles.length ? (
            <div className="na-team-files" aria-label="涉及文件">
              {visibleFiles.map((file) => (
                <span key={file} className="na-team-file">
                  <FileCode2 size={12} aria-hidden="true" />
                  <span>{file}</span>
                </span>
              ))}
              {hiddenFiles > 0 ? <span className="na-team-file">+{hiddenFiles} 个文件</span> : null}
            </div>
          ) : null}

          {expanded ? (
            <div className="na-team-card-details" data-testid="cli-team-card-details">
              {card.findings?.length ? (
                <ul className="na-team-findings" aria-label="审查问题详情">
                  {card.findings.map((finding, idx) => (
                    <li key={`${finding.file}:${finding.line ?? idx}`} className="na-team-finding">
                      <span className="na-team-severity" data-severity={severityTone(finding.severity)}>
                        {finding.severity.toUpperCase()}
                      </span>
                      <div className="na-team-finding-detail">
                        <span className="na-team-finding-loc">
                          {finding.file}{finding.line ? `:${finding.line}` : ""}
                        </span>
                        <span>{finding.issue}</span>
                      </div>
                    </li>
                  ))}
                </ul>
              ) : null}
              {hasExtraBody && card.body ? (
                <div className="na-team-card-body markdown">
                  <Suspense fallback={<p className="cli-plain">{card.body}</p>}>
                    <RichText value={card.body} />
                  </Suspense>
                </div>
              ) : null}
            </div>
          ) : null}

          {canExpand ? (
            <div className="na-team-card-footer">
              <button
                type="button"
                className="na-team-card-toggle"
                aria-expanded={expanded}
                onClick={() => setExpanded((value) => !value)}
              >
                {expanded ? <ChevronUp size={13} aria-hidden="true" /> : <ChevronDown size={13} aria-hidden="true" />}
                <span>{expanded ? "收起详情" : "查看详情"}</span>
              </button>
            </div>
          ) : null}
        </div>
      ) : null}
    </article>
  );
}
