import { BOT_DECISION_MAX } from "../../../shared/bot-collaboration.ts";
import type { AskOption } from "../../../shared/task-asks.ts";
import { IdentityError } from "../identity-provider.ts";
import { hash, id, now, text, type CoreStore, type Row } from "../store.ts";
import type { AgentModule } from "../agents.ts";
import type { GroupChats } from "../groups.ts";
import type { JobModule } from "../jobs.ts";

// A queued topic input / group delivery may not have a task yet. Derive liveness
// from the durable queue, including after restart, cancellation or failed delivery.
export const decisionColumns = `d.question_id,d.options_json,d.answered_id,d.answer_text,d.answer_at,
  CASE WHEN d.status='needs_user' AND d.answer_ref IS NOT NULL THEN
    EXISTS(SELECT 1 FROM tasks t WHERE t.id=d.answer_ref AND t.ended_at IS NULL)
    OR EXISTS(SELECT 1 FROM agent_topic_inputs i LEFT JOIN tasks t ON t.id=i.task_id
      WHERE i.bot_id=d.bot_id AND i.client_id=d.answer_ref AND (i.status='pending' OR (i.status='accepted' AND t.ended_at IS NULL)))
    OR EXISTS(SELECT 1 FROM group_deliveries g LEFT JOIN tasks t ON t.id=g.task_id
      WHERE g.message_id=d.answer_ref AND g.group_id=d.group_id AND g.bot_id=d.bot_id
        AND g.status IN ('queued','running') AND t.ended_at IS NULL)
  ELSE 0 END AS answer_pending`;

export function decisionView(row: Row) {
  const waiting = row.status === "needs_user" && !!row.question && !row.answer_pending;
  return {
    ...(waiting && {
      question: String(row.question),
      questionId: String(row.question_id ?? hash(JSON.stringify([row.id, row.question, row.updated_at]))),
      ...(row.options_json ? { options: JSON.parse(String(row.options_json)) as AskOption[] } : {}),
    }),
    ...(row.answer_text ? { answer: { text: String(row.answer_text), at: Number(row.answer_at), pending: !!row.answer_pending } } : {}),
  };
}

export function decideDispatch(store: CoreStore, data: Record<string, unknown>, session: string,
  agents: Pick<AgentModule, "send">, jobs: Pick<JobModule, "input">, groups: Pick<GroupChats, "handle">) {
  const dispatchId = text(data.id, 128), questionId = text(data.questionId, 128), answer = text(data.answer, BOT_DECISION_MAX);
  return store.transaction(() => {
    const row = store.get(`SELECT d.*, ${decisionColumns} FROM bot_cli_dispatches d JOIN bots b ON b.id=d.bot_id
      WHERE d.id=? AND b.workspace_id=? AND b.owner_user_id=? AND b.status='active'`, dispatchId, store.workspace, store.owner);
    const conflict = new IdentityError(409, "问题已失效或已经答过了");
    if (!row || store.isExternalBot(String(row.bot_id))) throw conflict;
    const view = decisionView(row);
    if (row.answered_id === questionId && (row.answer_pending || row.status !== "needs_user") && row.answer_text === answer) return { ok: true };
    if (view.questionId !== questionId) throw conflict;

    const clientId = id(), bot = String(row.bot_id), conversation = row.conversation_id;
    const content = `${row.title}（${row.question}）：${answer}`;
    let ref: string;
    if (row.group_id) {
      if (!store.get(`SELECT 1 FROM native_groups g JOIN group_messages m ON m.group_id=g.id
        WHERE g.id=? AND g.lead_bot_id=? AND g.archived=0 AND m.id=? AND m.deleted_at IS NULL`, row.group_id, bot, row.group_message_id)) throw conflict;
      // Only the owner's answer is public. Quote the card instead of copying private review material.
      const sent = groups.handle("send", { groupId: row.group_id, mentions: [bot], quoteId: row.group_message_id,
        clientId, content: answer }, { session }) as { id: string };
      ref = sent.id;
    } else {
      const job = store.get("SELECT id FROM agent_jobs WHERE conversation_id=? AND bot_id=?", conversation, bot);
      if (job) ref = jobs.input(String(job.id), content, clientId, "direct", session).taskId;
      else if (store.get("SELECT 1 FROM agent_topics WHERE conversation_id=? AND bot_id=?", conversation, bot)) {
        ref = agents.send(bot, content, clientId, session, { conversationId: String(conversation) }).taskId ?? clientId;
      } else {
        if (conversation && !store.get("SELECT 1 FROM assistant_conversations WHERE bot_id=? AND conversation_id=?", bot, conversation)
          && !store.get("SELECT 1 FROM a2a_messages a JOIN tasks t ON t.id=a.child_task_id WHERE t.conversation_id=? AND t.bot_id=?", conversation, bot)) throw conflict;
        ref = agents.send(bot, content, clientId, session).taskId;
      }
    }
    // The next token becomes visible only if this delivery ends without reopening the dispatch.
    const at = now();
    store.run(`UPDATE bot_cli_dispatches SET answered_id=?,answer_text=?,answer_at=?,answer_ref=?,question_id=?,updated_at=? WHERE id=?`,
      questionId, answer, at, ref, id(), at, dispatchId);
    return { ok: true };
  });
}
