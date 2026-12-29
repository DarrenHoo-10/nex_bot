//! Only the stopped Node knows the receiver which accepted an old input.
//! Never infer a missing receipt from the currently configured app.
use super::*;

pub(in crate::import) const DRAIN: &str = "回到旧 Core 核对收件和任务，等待处理完毕或明确取消。结果不明时先对账，不要重发。正常停机后重新取快照。";

type Block = (&'static str, &'static str, &'static str, u64);

/// Both the offline inventory and the first-cut commands use this read
/// transaction. Report fixed labels and counts only, never source fields.
pub(in crate::import) fn inspect(db: &rusqlite::Connection) -> Result<Vec<Block>> {
    let mut out = Vec::new();
    let tables = db
        .prepare("SELECT name FROM pragma_table_list WHERE schema='main' AND type='table'")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<BTreeSet<String>>>()?;
    let mut add = |table, column, code, count| {
        if count > 0 {
            out.push((table, column, code, count));
        }
    };
    if tables.contains("personal_feishu_messages") {
        // delivery.ts repairs old pending rows without a payload to ignored
        // or routed. Neither is a retry. Routed rows are checked at D07 below.
        let (pending, unknown) = db.query_row(
            "SELECT count(*) FILTER(WHERE state IN ('pending','retry') AND payload IS NOT NULL),
                    count(*) FILTER(WHERE state IS NULL OR (state='retry' AND payload IS NULL)
                       OR state NOT IN ('pending','retry','routed','ignored','failed','cancelled','social_sent'))
               FROM personal_feishu_messages",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        add(
            "personal_feishu_messages",
            "state",
            "channel_pending",
            pending,
        );
        add(
            "personal_feishu_messages",
            "state",
            "channel_unknown",
            unknown,
        );
    }
    if tables.contains("personal_wecom_messages") {
        let n = db.query_row(
            "SELECT count(*) FROM personal_wecom_messages WHERE state='processing'",
            [],
            |r| r.get(0),
        )?;
        add("personal_wecom_messages", "state", "channel_unknown", n);
    }
    if tables.contains("feishu_router_inbox") {
        // A pinned shared delivery has a separate G recovery path. A target
        // or binding that was never captured cannot be supplied by import.
        let n = db.query_row(
            "SELECT count(*) FROM feishu_router_inbox r
             WHERE r.state='retry' OR (r.state='pending' AND
               (coalesce(binding_version,0)<1 OR coalesce(target_issuer,'')=''
                OR coalesce(target_subject,'')='' OR coalesce(actor_open_id,'')=''
                OR NOT CASE WHEN json_valid(payload) THEN
                  CASE json_extract(payload,'$.message.chat_type')
                    WHEN 'p2p' THEN EXISTS(
                       SELECT 1 FROM feishu_account_bindings a WHERE a.enabled=1
                         AND a.app_id=r.app_id AND a.tenant_key=r.tenant_key AND a.open_id=r.actor_open_id
                         AND a.issuer=r.target_issuer AND a.subject=r.target_subject AND a.version=r.binding_version)
                    WHEN 'group' THEN r.binding_version=1 AND EXISTS(
                       SELECT 1 FROM feishu_group_claims g WHERE g.enabled=1
                         AND g.app_id=r.app_id AND g.tenant_key=r.tenant_key AND g.chat_id=r.chat_id
                         AND g.issuer=r.target_issuer AND g.subject=r.target_subject AND g.actor_open_id=r.actor_open_id)
                    ELSE 0 END ELSE 0 END))",
            [],
            |r| r.get(0),
        )?;
        add("feishu_router_inbox", "state", "channel_pending", n);
    }
    if tables.contains("agent_topic_inputs") || tables.contains("conversation_inputs") {
        // An input can be waiting in the topic queue with no task yet. Once
        // accepted, match the exact client and task, never a sibling message.
        let mut markers = vec![
            "SELECT task_id FROM agent_topic_inputs WHERE status='accepted'
             AND (client_id GLOB 'feishu:*' OR client_id GLOB 'wecom:*')",
            "SELECT task_id FROM conversation_inputs WHERE status='accepted'
             AND (client_message_id GLOB 'feishu:*' OR client_message_id GLOB 'wecom:*')",
        ];
        if tables.contains("personal_wecom_messages") {
            markers.push("SELECT task_id FROM personal_wecom_messages WHERE state='completed' AND task_id IS NOT NULL");
        }
        if tables.contains("personal_wecom_task_origins") {
            markers.push("SELECT task_id FROM personal_wecom_task_origins");
        }
        if tables.contains("personal_feishu_messages") {
            markers.push("SELECT task_id FROM personal_feishu_messages WHERE task_id IS NOT NULL AND state IN ('routed','pending')");
        }
        let q=format!("WITH marked(id) AS ({}),
             topics AS (SELECT conversation_id FROM agent_topics
                WHERE CASE WHEN json_valid(source_context)
                    THEN json_extract(source_context,'$.channel') END IN ('wecom','feishu')),
             queued AS (SELECT i.status,i.task_id,i.bot_id,i.conversation_id,i.client_id
                FROM agent_topic_inputs i WHERE i.status IN ('pending','accepted')
                AND (i.client_id GLOB 'feishu:*' OR i.client_id GLOB 'wecom:*'
                    OR i.conversation_id IN topics OR i.task_id IN marked)),
             actual AS (SELECT c.id,c.status,c.task_id,d.status delivery,t.status task
                FROM conversation_inputs c
                LEFT JOIN runtime_input_deliveries d ON d.input_id=c.id AND d.bot_id=c.bot_id
                    AND d.conversation_id=c.conversation_id AND d.workspace_id=c.workspace_id
                    AND d.owner_user_id=c.owner_user_id
                LEFT JOIN tasks t ON t.id=c.task_id
                WHERE c.status='accepted' AND (c.client_message_id GLOB 'feishu:*'
                    OR c.client_message_id GLOB 'wecom:*' OR c.task_id IN marked OR c.conversation_id IN topics))
            SELECT
                (SELECT count(*) FROM queued WHERE status='pending'),
                (SELECT count(*) FROM queued q LEFT JOIN tasks t ON t.id=q.task_id
                  WHERE q.status='accepted' AND coalesce(t.status,'') NOT IN ('succeeded','failed','cancelled')
                  AND NOT EXISTS(SELECT 1 FROM conversation_inputs c
                    WHERE c.conversation_id=q.conversation_id AND c.client_message_id=q.client_id
                      AND c.bot_id=q.bot_id AND c.task_id=q.task_id)),
                (SELECT count(*) FROM actual WHERE delivery IN ('pending','applied')),
                (SELECT count(*) FROM actual WHERE coalesce(delivery,'') NOT IN ('consumed','discarded','pending','applied')
                    AND coalesce(task,'') NOT IN ('succeeded','failed','cancelled')),
                (SELECT count(*) FROM tasks t WHERE t.status IN ('queued','running','cancelling','paused','needs_reconciliation')
                   AND (t.id IN marked OR t.conversation_id IN topics)
                   AND NOT EXISTS (SELECT 1 FROM actual a WHERE a.task_id=t.id
                       AND coalesce(a.delivery,'') NOT IN ('consumed','discarded')))",
            markers.join(" UNION "));
        let (queued, missing, waiting, unknown, active) = db.query_row(&q, [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?;
        add("agent_topic_inputs", "status", "channel_pending", queued);
        add(
            "agent_topic_inputs",
            "client_id",
            "channel_unknown",
            missing,
        );
        add(
            "runtime_input_deliveries",
            "status",
            "channel_pending",
            waiting,
        );
        add(
            "runtime_input_deliveries",
            "status",
            "channel_unknown",
            unknown,
        );
        add("tasks", "status", "channel_active", active);
    }
    Ok(out)
}

pub(in crate::import) fn require_drained(db: &rusqlite::Connection) -> Result<()> {
    let blocks = inspect(db)?;
    if blocks.is_empty() {
        return Ok(());
    }
    for (table, column, reason, n) in blocks {
        eprintln!("preflight table={table} column={column} check={reason} count={n}");
    }
    eprintln!("{DRAIN}");
    Err(Error::Integrity)
}
