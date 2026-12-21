import { publicModelFailure } from "./model-errors.ts";
import { formatBotTitle, formatErrorLine, notificationText, stripReportHeading } from "./notification-preview.ts";
import { isExternalGroupConversationSql, type CoreStore, type Row } from "./store.ts";
import type { Vault } from "./vault.ts";

// Inbox visibility and read cursors, not the deduplicated Live Activity rows, determine delivery.
export function unreadBotMessage(store: CoreStore, target: { messageId: string } | { botId: string }) {
  return store.get(
    `SELECT m.id, m.bot_id, b.name, m.seq, m.content, m.kind, m.source_key,
            r.state AS job_state, r.summary AS job_summary, r.question AS job_question,
            j.title AS job_title, o.name AS routine_name, t.status AS task_status
     FROM visible_agent_messages m
     JOIN bots b ON b.id = m.bot_id
     JOIN agent_inboxes i ON i.bot_id = m.bot_id
     LEFT JOIN agent_topics p ON p.conversation_id = m.conversation_id
     LEFT JOIN agent_job_reports r ON m.source_key LIKE 'job-report:%' AND r.id = substr(m.source_key, length('job-report:') + 1)
     LEFT JOIN agent_jobs j ON j.id = r.job_id
     LEFT JOIN routine_occurrences o ON o.task_id = m.task_id
     LEFT JOIN tasks t ON t.id = m.task_id
     WHERE ${"messageId" in target ? "m.id" : "m.bot_id"} = ? AND b.status = 'active'
       AND m.seq > COALESCE(p.read_seq, i.read_seq)
       AND m.content <> '[已遗忘]' AND trim(m.content) <> ''
       AND NOT EXISTS (SELECT 1 FROM memory_forgotten_tasks f WHERE f.task_id = m.task_id)
       AND NOT ${isExternalGroupConversationSql("m.conversation_id", "gp")}
       AND (
         (m.source_key LIKE 'knowledge-reminder:%' AND m.role='system' AND m.task_id IS NULL AND m.conversation_id IS NULL) OR
         (m.source_key LIKE 'answer:%' AND m.role = 'assistant') OR
         ((m.source_key LIKE 'job-report:%' OR (m.source_key LIKE 'routine-report:%' AND COALESCE(t.status, '') <> 'cancelled'))
          AND (m.role = 'assistant' OR (m.role = 'system' AND m.kind = 'error')))
       )
     ORDER BY m.seq DESC LIMIT 1`,
    "messageId" in target ? target.messageId : target.botId,
  );
}

export function botMessagePreview(vault: Pick<Vault, "allMaskEntries">, row: Row) {
  const job = String(row.source_key).startsWith("job-report:");
  const routine = String(row.source_key).startsWith("routine-report:");
  const report = job || routine;
  const content = String(row.content);
  const clean = (value: string, question = false) => notificationText(vault, value, question);
  const headingName = routine ? /^定时任务「([^」\n]+)」/.exec(content)?.[1] : undefined;
  const subject = job ? row.job_title : routine ? (row.routine_name ?? headingName) : undefined;
  const title = formatBotTitle(clean, row.name, report ? subject : undefined);
  if (String(row.source_key).startsWith("knowledge-reminder:")) {
    return { report: false, urgent: false, title, body: "有新的主动提醒，打开 NexBot 查看" };
  }
  const summary = report ? String(row.job_summary ?? stripReportHeading(content)) : content;
  if (report && (row.kind === "error" || row.job_state === "failed" || row.job_state === "blocked" || (routine && row.task_status === "failed"))) {
    const reason = row.job_state === "failed" ? publicModelFailure(summary) : summary;
    const body = formatErrorLine(notificationText(vault, reason), row.job_state === "blocked" ? "任务暂时受阻" : "运行出错");
    return { report, urgent: true, title, body };
  }
  if (job && row.job_state === "question") {
    const body = notificationText(vault, String(row.job_question || summary), true) || "有个问题等你确认";
    return { report, urgent: true, title, body };
  }
  const body = notificationText(vault, summary, false, { skipHollow: report })
    || (report ? "查看最新回复" : "发来新消息");
  return { report, urgent: false, title, body };
}
