//! Read-only eligibility and queue-head peeks for automatic first-send memory
//! context. Eligibility checks never take row locks.
use super::*;
use core_domain::domains::cli_sessions::auto_context as rules;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoContextSession {
    pub exists: bool,
    pub disqualified: bool,
    pub state: Option<String>,
    pub cwd: String,
    pub busy_op: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueAutoContextCandidate {
    pub entry_id: String,
    pub version: i64,
    pub raw_text: String,
    pub cwd: String,
    pub request_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueAutoContextPeek {
    /// Session itself is disqualified (worker, group, public, bot, derived,
    /// archived/deleted/non-main/multi-segment/handoff, or stopped).
    Disqualified,
    /// Nothing claimable right now (not idle, paused, changing, pending card,
    /// awaiting turn end, claimed op in flight, or queue empty).
    NotReady,
    /// Next claimable entry is not a plain human send (compact, steer,
    /// regenerate, guidance, or non-human actor).
    SkipEntry(QueueAutoContextCandidate),
    /// Next claimable entry is a plain human `send` eligible for context lookup.
    Candidate(QueueAutoContextCandidate),
}

pub struct FirstSendPrefix<'a> {
    pub candidate: &'a QueueAutoContextCandidate,
    pub prefix: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimAutoContext {
    /// Envelope prefix was applied to the dispatched `send` args (and paste offsets).
    Applied { prefix_len: usize },
    /// A plain human `send` was claimed without a prefix; consume fresh state once sent.
    ConsumePlainSend,
    /// The unlocked peek is stale. End this transaction before reading again.
    QueueChanged,
    /// Nothing claimed or claimed op is control/compact/steer/regenerate; keep fresh state.
    Preserve,
    /// Session itself is disqualified; consume fresh state immediately.
    Disqualified,
}

const SESSION_ELIGIBILITY_QUERY: &str = r#"
SELECT
  s.key IS NOT NULL,
  s.state,
  coalesce(s.cwd, ''),
  (
    coalesce(s.derived, false)
    OR coalesce(s.hidden <> 0, false)
    OR coalesce(s.state = 'stopped', false)
    OR EXISTS(
      SELECT 1 FROM app.cli_agent_workbench b
      WHERE b.wid = app.current_wid()
        AND (
          b.session_key = $1
          OR b.id IN (
            SELECT seg.workbench_id
            FROM app.cli_agent_workbench_segments seg
            WHERE seg.wid = app.current_wid() AND seg.session_key = $1
          )
        )
        AND (
          b.deleted_at IS NOT NULL
          OR b.archived <> 0
          OR b.kind <> 'main'
          OR b.parent_id IS NOT NULL
          OR b.pending_handoff_json IS NOT NULL
          OR EXISTS(
            SELECT 1 FROM app.cli_agent_workbench_segments other_seg
            WHERE other_seg.wid = b.wid
              AND other_seg.workbench_id = b.id
              AND other_seg.session_key <> $1
          )
        )
    )
    OR EXISTS(
      SELECT 1 FROM app.group_cli_sessions g
      WHERE g.wid = app.current_wid() AND g.session_key = $1
    )
    OR EXISTS(
      SELECT 1 FROM app.cli_team_workers tw
      WHERE tw.wid = app.current_wid() AND tw.session_key = $1
    )
    OR EXISTS(
      SELECT 1 FROM app.cli_team_runs tr
      WHERE tr.wid = app.current_wid() AND tr.lead_key = $1
    )
    OR EXISTS(
      SELECT 1
      FROM app.cli_agent_workbench bw
      JOIN app.cli_team_workers tw
        ON tw.wid = bw.wid AND tw.workbench_id = bw.id
      WHERE bw.wid = app.current_wid() AND bw.session_key = $1
    )
    OR EXISTS(
      SELECT 1 FROM app.bot_cli_sessions bs
      WHERE bs.wid = app.current_wid() AND bs.session_key = $1
    )
    OR EXISTS(
      SELECT 1 FROM app.bot_cli_dispatches bd
      WHERE bd.wid = app.current_wid() AND bd.session_key = $1
    )
    OR EXISTS(
      SELECT 1 FROM app.cli_agent_ops o
      WHERE o.wid = app.current_wid()
        AND o.session_key = $1
        AND o.op = 'start'
        AND o.status = 'succeeded'
        AND (
          o.group_id IS NOT NULL
          OR o.created_by LIKE 'team:%'
          OR o.created_by LIKE 'group:%'
          OR o.created_by LIKE 'bot:%'
          OR o.created_by = 'workbench'
          OR CASE WHEN pg_input_is_valid(o.args_json, 'jsonb')
            THEN o.args_json::jsonb ?| ARRAY['forkFrom','parentId','team','handoffContext']
            ELSE true END
          OR EXISTS(
            SELECT 1 FROM app.cli_team_dispatches td
            WHERE td.wid = o.wid AND td.start_op_id = o.id
          )
        )
    )
  ),
  EXISTS(
    SELECT 1 FROM app.cli_agent_ops o
    WHERE o.wid = app.current_wid()
      AND o.session_key = $1
      AND o.status = 'sent'
      AND o.op NOT IN ('interrupt', 'stop_session')
  )
FROM (VALUES ($1::text)) AS target(session_key)
LEFT JOIN app.cli_agent_sessions s
  ON s.wid = app.current_wid() AND s.key = target.session_key
"#;

// Only the original HTTP launch can establish ownership. An imported
// directory row, a continue or a missing receipt proves nothing. Even a
// failed/unknown direct send may have reached the device, and the operation
// metadata alone cannot distinguish a command from ordinary text. The only
// exception is a confirmed queue send with its original, decryptable body.
const MAX_PRIOR_CONTROLS: usize = 32;
const RECOVER_START: &str = r#"
SELECT o.created_by, o.created_at, o.args_json, s.engine, r.source_key, r.reply,
  ARRAY(
    SELECT q.body FROM app.cli_agent_outbox q
    WHERE q.wid=s.wid AND q.session_key=s.key AND q.seq<>0 AND q.status='confirmed'
    LIMIT $3
  )
FROM app.cli_agent_sessions s
JOIN app.cli_agent_ops o ON o.wid=s.wid AND o.session_key=s.key AND o.device_id=s.device_id
JOIN app.cli_op_receipts r ON r.wid=o.wid AND r.op_id=o.id
WHERE s.wid=app.current_wid() AND s.key=$1
  AND s.hidden=0 AND NOT s.derived AND s.state<>'stopped'
  AND o.op='start' AND o.status='succeeded' AND o.group_id IS NULL
  AND o.created_at >= $2 AND o.created_at <= s.first_seen_at
  AND o.finished_at >= o.created_at AND r.reply IS NOT NULL
  AND NOT EXISTS (
    SELECT FROM app.cli_agent_ops prev
    WHERE prev.wid=s.wid AND prev.session_key=s.key AND prev.id<>o.id
      AND (prev.op IN ('start','continue','steer','stop_session','archive','delete')
           OR prev.op='send' AND (
             prev.status<>'succeeded' OR prev.created_by<>'user' OR NOT EXISTS (
               SELECT FROM app.cli_agent_outbox sent
               WHERE sent.wid=prev.wid AND sent.op_id=prev.id AND sent.session_key=s.key
                 AND sent.seq<>0 AND sent.status='confirmed'
             )
           )
           OR prev.group_id IS NOT NULL)
  )
  AND NOT EXISTS (
    SELECT FROM app.cli_agent_outbox q WHERE q.wid=s.wid AND q.session_key=s.key
      AND q.seq<>0 AND NOT (
        q.status IN ('pending','withdrawn') AND q.op_id IS NULL
        OR q.status='confirmed' AND EXISTS (
          SELECT FROM app.cli_agent_ops sent
          WHERE sent.wid=q.wid AND sent.id=q.op_id AND sent.session_key=s.key AND sent.op='send'
        )
      )
  )
  AND NOT EXISTS (SELECT FROM app.cli_agent_turns t WHERE t.wid=s.wid AND t.session_key=s.key)
  AND NOT EXISTS (SELECT FROM app.cli_agent_conversation c WHERE c.wid=s.wid AND c.session_key=s.key)
  AND NOT EXISTS (SELECT FROM app.cli_agent_items i WHERE i.wid=s.wid AND i.session_key=s.key)
"#;

const PEEK_HEAD_QUERY: &str = r#"
SELECT to_jsonb(o) || jsonb_build_object('state', s.state)
FROM app.cli_agent_outbox o
JOIN app.cli_agent_queue_state q ON o.wid = q.wid AND o.workbench_id = q.workbench_id
JOIN app.cli_agent_sessions s ON o.wid = s.wid AND o.session_key = s.key
JOIN app.cli_agent_workbench w ON w.wid = o.wid AND w.id = o.workbench_id
WHERE o.wid = app.current_wid()
  AND o.workbench_id = $1
  AND o.session_key = $2
  AND w.archived = 0
  AND q.paused = 0
  AND o.status IN ('pending', 'claimed')
  AND (
    o.status <> 'pending'
    OR o.delivery = 'steer' AND s.state IN ('running', 'waiting')
    OR o.revises_message_id IS NOT NULL
    OR NOT EXISTS(
      SELECT FROM app.cli_turn_wait t
      WHERE t.wid = w.wid AND t.session_key = w.session_key
    )
  )
ORDER BY
  CASE
    WHEN o.status = 'claimed' THEN 0
    WHEN o.revises_message_id IS NOT NULL
      OR o.delivery = 'steer' AND s.state IN ('running', 'waiting') THEN 1
    ELSE 2
  END,
  o.seq,
  o.id
LIMIT 1
"#;

impl<M> PgTx<M> {
    /// Return the original login ID, timestamp and cwd, never a grant. The hub
    /// must match a real owner context and apply the usual scope checks.
    pub async fn cli_auto_context_start(
        &mut self,
        key: &str,
        earliest: i64,
        cipher: &WorkspaceCipher,
    ) -> Result<Option<(String, i64, String)>> {
        let row: Option<(String, i64, String, String, String, String, Vec<String>)> =
            sqlx::query_as(RECOVER_START)
                .bind(key)
                .bind(earliest)
                .bind((MAX_PRIOR_CONTROLS + 1) as i64)
                .fetch_optional(self.connection())
                .await
                .map_err(db_error)?;
        let Some((actor, created, args, engine, source, reply, previous)) = row else {
            return Ok(None);
        };
        let Ok(args) = serde_json::from_str::<Value>(&args) else {
            return Ok(None);
        };
        // HTTP without a client requestId uses the signed request UUID.
        let user_start = source
            .strip_prefix("user:start:")
            .is_some_and(|id| !id.is_empty())
            || Uuid::try_parse(&source).is_ok_and(|id| !id.is_nil() && id.to_string() == source);
        if !user_start
            || args["human"] != true
            || args["engine"] != engine
            || !rules::is_fresh_start_args(&args)
            || !args["ref"].is_null()
        {
            return Ok(None);
        }
        let Ok(receipt) = cipher.decrypt_json::<Value>(&reply) else {
            return Ok(None);
        };
        let result = &receipt["result"];
        if receipt["ok"] != true
            || result["key"] != key
            || session_key(key).map(|(_, r)| r) != result["ref"].as_str()
        {
            return Ok(None);
        }
        // Bound recovery work and treat unknown history as already used.
        if previous.len() > MAX_PRIOR_CONTROLS
            || !previous.iter().all(|encoded| {
                cipher.decrypt_json::<Value>(encoded).is_ok_and(|body| {
                    body["actor"] == "user"
                        && body["text"]
                            .as_str()
                            .is_some_and(rules::is_skippable_control_input)
                })
            })
        {
            return Ok(None);
        }
        Ok(Some((
            actor,
            created,
            result["cwd"].as_str().unwrap_or_default().to_owned(),
        )))
    }

    pub async fn cli_auto_context_session(&mut self, key: &str) -> Result<AutoContextSession> {
        let (exists, state, cwd, disqualified, busy_op): (
            bool,
            Option<String>,
            String,
            bool,
            bool,
        ) = sqlx::query_as(SESSION_ELIGIBILITY_QUERY)
            .bind(key)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
        Ok(AutoContextSession {
            exists,
            disqualified,
            state,
            cwd,
            busy_op,
        })
    }

    pub async fn cli_auto_context_peek(
        &mut self,
        key: &str,
        cipher: &WorkspaceCipher,
    ) -> Result<QueueAutoContextPeek> {
        let session = self.cli_auto_context_session(key).await?;
        if session.disqualified {
            return Ok(QueueAutoContextPeek::Disqualified);
        }
        if !session.exists || session.busy_op {
            return Ok(QueueAutoContextPeek::NotReady);
        }
        let Some(board) = self.cli_resolve_board(key).await? else {
            return Ok(QueueAutoContextPeek::NotReady);
        };
        if board["archived"] != 0
            || !board["pending_handoff_json"].is_null()
            || board["kind"] != "main"
            || !board["parent_id"].is_null()
        {
            return Ok(QueueAutoContextPeek::Disqualified);
        }
        if board["session_key"] != key {
            return Ok(QueueAutoContextPeek::NotReady);
        }
        let wb = field(&board, "id")?;
        let changing: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.cli_board_changes WHERE wid = app.current_wid() AND workbench_id = $1)",
        )
        .bind(wb)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if changing {
            return Ok(QueueAutoContextPeek::NotReady);
        }
        let row: Option<Value> = sqlx::query_scalar(PEEK_HEAD_QUERY)
            .bind(wb)
            .bind(key)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
        let Some(row) = row else {
            return Ok(QueueAutoContextPeek::NotReady);
        };
        if row["status"] != "pending" {
            return Ok(QueueAutoContextPeek::NotReady);
        }
        let body: Value = cipher.decrypt_json(field(&row, "body")?)?;
        let candidate = QueueAutoContextCandidate {
            entry_id: field(&row, "id")?.to_owned(),
            version: counter(&row["version"])?,
            raw_text: field(&body, "text")?.to_owned(),
            cwd: session.cwd,
            request_id: field(&row, "request_id")?.to_owned(),
        };
        if row["seq"] == 0
            || row["delivery"] == "steer"
            || !row["revises_message_id"].is_null()
            || body["regenerate"] == true
            || body["interruptWaiting"] == true
            || body["questionId"].is_string()
            || body["afterInterrupt"].is_string()
        {
            return Ok(QueueAutoContextPeek::SkipEntry(candidate));
        }
        if row["state"] != "idle" {
            return Ok(QueueAutoContextPeek::NotReady);
        }
        let pending_card: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.cli_agent_requests WHERE wid = app.current_wid() AND session_key = $1 AND status = 'pending' AND expires_at > $2)",
        )
        .bind(key)
        .bind(now_ms())
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if pending_card {
            return Ok(QueueAutoContextPeek::NotReady);
        }
        if !rules::is_plain_human_send_request_id(&candidate.request_id)
            || body["actor"] != "user"
            || body["noQueueFallback"] == true
            || recovery::strict(&row, &body)
        {
            return Ok(QueueAutoContextPeek::SkipEntry(candidate));
        }
        if candidate.raw_text.is_empty() {
            return Err(CoreError::Invalid);
        }
        Ok(QueueAutoContextPeek::Candidate(candidate))
    }
}
