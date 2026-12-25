import { BOT_DECISION_MAX, type BotCollaborationDecision } from "../../../shared/bot-collaboration.ts";
import type { AskOption } from "../../../shared/task-asks.ts";
import { IdentityError } from "../identity-provider.ts";
import { hash, id, now, text, type CoreStore, type Row } from "../store.ts";
import type { AgentModule } from "../agents.ts";
import type { GroupChats } from "../groups.ts";
import type { JobModule } from "../jobs.ts";
import { dispatchText } from "./progress-line.ts";
import { DISPATCH_TITLE_MAX, REVIEW_QUESTION_MAX } from "./tool-args.ts";

const processing = "t.ended_at IS NULL AND t.status NOT IN ('paused','needs_reconciliation')";

// A queued topic input / group delivery may not have a task yet. Derive liveness
// from the durable queue, including after restart, cancellation or failed delivery.
export const decisionColumns = `d.question_id,d.options_json,d.answered_id,d.answer_text,d.answer_at,
  CASE WHEN d.status='needs_user' AND d.answer_ref IS NOT NULL THEN
    EXISTS(SELECT 1 FROM tasks t WHERE t.id=d.answer_ref AND t.bot_id=d.bot_id AND ${processing})
    OR EXISTS(SELECT 1 FROM agent_topic_inputs i LEFT JOIN tasks t ON t.id=i.task_id
      WHERE i.bot_id=d.bot_id AND i.client_id=d.answer_ref AND (i.status='pending' OR (i.status='accepted' AND ${processing})))
    OR EXISTS(SELECT 1 FROM group_dispatch_waits w
      WHERE w.group_id=d.group_id AND w.bot_id=d.bot_id AND w.message_id=d.answer_ref)
    OR EXISTS(SELECT 1 FROM group_deliveries g LEFT JOIN tasks t ON t.id=g.task_id
      WHERE g.message_id=d.answer_ref AND g.group_id=d.group_id AND g.bot_id=d.bot_id
        AND (g.status='queued' OR (g.status='running' AND ${processing})))
  ELSE 0 END AS answer_pending`;

// These transitions can happen without settlement, including inside another
// module's transaction. Connection-local triggers cover all cancellation and
// recovery paths. Never query SQLite from inside the SQL callback.
export function watchDispatchAnswers(store: CoreStore, notify: () => void) {
  let scheduled = false;
  const changed = () => {
    if (scheduled) return;
    store.afterCommit(() => {
      if (scheduled) return;
      scheduled = true;
      queueMicrotask(() => { scheduled = false; notify(); });
    });
  };
  store.db.function("dispatch_answer_changed", () => { changed(); return null; });
  store.db.exec(`
    CREATE TEMP TRIGGER dispatch_answer_task AFTER UPDATE OF status ON main.tasks
    WHEN (OLD.status IN ('paused','needs_reconciliation')) <> (NEW.status IN ('paused','needs_reconciliation'))
      AND EXISTS(SELECT 1 FROM bot_cli_dispatches d WHERE d.bot_id=NEW.bot_id AND d.status='needs_user'
        AND d.answer_ref IS NOT NULL AND (d.answer_ref=NEW.id
          OR EXISTS(SELECT 1 FROM agent_topic_inputs WHERE bot_id=d.bot_id AND client_id=d.answer_ref AND task_id=NEW.id)
          OR EXISTS(SELECT 1 FROM group_deliveries WHERE task_id=NEW.id AND message_id=d.answer_ref)))
    BEGIN SELECT dispatch_answer_changed(); END;
    CREATE TEMP TRIGGER dispatch_answer_topic AFTER UPDATE OF status ON main.agent_topic_inputs
    WHEN OLD.status='pending' AND NEW.status='cancelled'
      AND EXISTS(SELECT 1 FROM bot_cli_dispatches WHERE bot_id=NEW.bot_id AND status='needs_user' AND answer_ref=NEW.client_id)
    BEGIN SELECT dispatch_answer_changed(); END;
    CREATE TEMP TRIGGER dispatch_answer_group AFTER UPDATE OF status,bot_id ON main.group_deliveries
    WHEN (OLD.bot_id<>NEW.bot_id OR (OLD.status IN ('queued','running')) <> (NEW.status IN ('queued','running')))
      AND EXISTS(SELECT 1 FROM bot_cli_dispatches WHERE group_id=NEW.group_id AND status='needs_user' AND answer_ref=NEW.message_id)
    BEGIN SELECT dispatch_answer_changed(); END;
    CREATE TEMP TRIGGER dispatch_answer_wait AFTER INSERT ON main.group_dispatch_waits
    WHEN EXISTS(SELECT 1 FROM bot_cli_dispatches WHERE group_id=NEW.group_id AND status='needs_user' AND answer_ref=NEW.message_id)
    BEGIN SELECT dispatch_answer_changed(); END;
    CREATE TEMP TRIGGER dispatch_answer_wait_end AFTER DELETE ON main.group_dispatch_waits
    WHEN EXISTS(SELECT 1 FROM bot_cli_dispatches WHERE group_id=OLD.group_id AND status='needs_user' AND answer_ref=OLD.message_id)
    BEGIN SELECT dispatch_answer_changed(); END;
    CREATE TEMP TRIGGER dispatch_answer_transfer AFTER UPDATE OF bot_id ON main.bot_cli_dispatches
    WHEN OLD.bot_id<>NEW.bot_id AND OLD.status='needs_user' AND OLD.answer_ref IS NOT NULL
    BEGIN SELECT dispatch_answer_changed(); END;
  `);
  return changed;
}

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

// Match the task that actually received the answer. A busy topic only has a
// queue receipt at decision time, and a reset main chat can have a new ID.
export function answeredDispatchContext(store: CoreStore, bot: string, task: string) {
  const rows = store.all(`SELECT d.id,d.session_key,d.question,d.answer_text
    FROM bot_cli_dispatches d JOIN tasks t ON t.id=? AND t.bot_id=d.bot_id AND ${processing}
    WHERE d.bot_id=? AND d.group_id IS NULL AND d.status='needs_user' AND d.answer_ref IS NOT NULL
      AND (d.answer_ref=t.id OR EXISTS(SELECT 1 FROM agent_topic_inputs i
        WHERE i.bot_id=d.bot_id AND i.conversation_id=d.conversation_id AND i.client_id=d.answer_ref
          AND i.status='accepted' AND i.task_id=t.id))
    ORDER BY d.answer_at DESC,d.rowid DESC`, task, bot);
  if (!rows.length) return {};
  const [answeredDispatch, ...otherAnsweredDispatches] = rows.map(row => ({
    dispatchId: String(row.id), key: String(row.session_key),
    question: dispatchText(String(row.question), REVIEW_QUESTION_MAX),
    answer: dispatchText(String(row.answer_text), BOT_DECISION_MAX),
  }));
  return {
    answeredDispatch, ...(otherAnsweredDispatches.length && { otherAnsweredDispatches }),
    answeredDispatchPolicy: "这些资料对应本轮用户答复。按答复用 cli.send 带原 dispatchId 和 key，不带 title 继续，不要重复派活。",
  };
}

export function decideDispatch(store: CoreStore, data: Record<string, unknown>, session: string,
  agents: Pick<AgentModule, "send">, jobs: Pick<JobModule, "input">, groups: Pick<GroupChats, "handle">) {
  const { id: dispatchId, questionId, answer }: BotCollaborationDecision = {
    id: text(data.id, 128), questionId: text(data.questionId, 128), answer: text(data.answer, BOT_DECISION_MAX),
  };
  return store.transaction(() => {
    const row = store.get(`SELECT d.*, ${decisionColumns} FROM bot_cli_dispatches d JOIN bots b ON b.id=d.bot_id
      WHERE d.id=? AND b.workspace_id=? AND b.owner_user_id=? AND b.status='active'`, dispatchId, store.workspace, store.owner);
    const unavailable = new IdentityError(409, "这段对话已经结束，请直接在对话里回复");
    if (!row || store.isExternalBot(String(row.bot_id))) throw unavailable;
    if (row.answered_id === questionId && (row.answer_pending || row.status !== "needs_user")) {
      if (row.answer_text === answer) return { ok: true };
      throw new IdentityError(409, "已经答过了");
    }
    if (decisionView(row).questionId !== questionId) throw new IdentityError(409, "问题已经更新，请看最新的");

    const clientId = id(), bot = String(row.bot_id), conversation = row.conversation_id;
    let ref: string;
    if (row.group_id) {
      if (!store.get(`SELECT 1 FROM native_groups g JOIN group_messages m ON m.group_id=g.id
        WHERE g.id=? AND g.lead_bot_id=? AND g.archived=0 AND m.id=? AND m.deleted_at IS NULL`, row.group_id, bot, row.group_message_id)) throw unavailable;
      // Only the owner's answer is public. Quote the card instead of copying private review material.
      const sent = groups.handle("send", { groupId: row.group_id, mentions: [bot], quoteId: row.group_message_id,
        clientId, content: answer }, { session }) as { id: string };
      ref = sent.id;
    } else {
      const content = `${dispatchText(String(row.title), DISPATCH_TITLE_MAX)}：${answer}`;
      const target = store.get(`SELECT c.status,j.id AS job,j.stopped_at,p.conversation_id AS topic FROM conversations c
        LEFT JOIN agent_jobs j ON j.conversation_id=c.id AND j.bot_id=c.bot_id
        LEFT JOIN agent_topics p ON p.conversation_id=c.id AND p.bot_id=c.bot_id
        WHERE c.id=? AND c.bot_id=?`, conversation, bot);
      if (target?.job) {
        if (target.stopped_at !== null || target.status !== "open") throw unavailable;
        ref = jobs.input(String(target.job), content, clientId, "direct", session).taskId;
      } else if (target?.topic) {
        if (target.status !== "open") throw unavailable;
        ref = agents.send(bot, content, clientId, session, { conversationId: String(conversation) }).taskId ?? clientId;
      } else {
        // Like result delivery, use today's main chat after reset or archive.
        // Legacy group dispatches without group_id must never fall back here.
        if (conversation && store.get(`SELECT 1 FROM tasks t JOIN group_task_origins o ON o.task_id=t.id
          WHERE t.conversation_id=? AND o.execution=1`, conversation)) throw unavailable;
        ref = agents.send(bot, content, clientId, session, { currentMain: true }).taskId;
      }
    }
    // The next token becomes visible only if this delivery ends without reopening the dispatch.
    const at = now();
    store.run(`UPDATE bot_cli_dispatches SET answered_id=?,answer_text=?,answer_at=?,answer_ref=?,question_id=?,updated_at=? WHERE id=?`,
      questionId, answer, at, ref, id(), at, dispatchId);
    return { ok: true };
  });
}
