//! Authoritative read queries for D03 APNs alerts and Live Activity payloads.
use crate::{
    ReadTx,
    postgres::{PgTx, db_error},
};
use core_domain::{Result, domains::sync_push::NotificationRules};
use sqlx::Row;

pub struct PushAlertDevice {
    pub cli_enabled: bool,
    pub reply_all: bool,
    pub reply_bots: Vec<String>,
    pub muted_bots: Vec<String>,
    pub rules: Option<NotificationRules>,
    pub features: Vec<String>,
}

pub struct PushApprovalAlert {
    pub id: String,
    pub argument_hash: String,
    pub bot_id: String,
    pub bot_name: String,
    pub tool_name: String,
    pub arguments_json: String,
    pub authorization_snapshot_json: String,
    pub device_name: Option<String>,
}

pub struct PushReplyAlert {
    pub bot_id: String,
    pub bot_name: String,
    pub content: String,
    pub kind: String,
    pub source_key: String,
    pub job_state: Option<String>,
    pub job_summary: Option<String>,
    pub job_question: Option<String>,
    pub job_title: Option<String>,
    pub routine_name: Option<String>,
    pub task_status: Option<String>,
    pub duration_ms: Option<i64>,
}

pub struct PushCliCard {
    pub session_key: String,
    pub session_cwd: String,
    pub kind: String,
    pub tool: String,
    pub summary_enc: Option<String>,
    pub options_enc: Option<String>,
    pub session_title: Option<String>,
    pub device_id: String,
    pub device_name: Option<String>,
    pub worker_name: Option<String>,
}

pub struct PushCliAttention {
    pub session_title: Option<String>,
    pub device_id: String,
    pub state: String,
    pub online: bool,
    pub device_name: Option<String>,
    pub seen_at: i64,
    pub turn_ended_at: i64,
    pub turn_reason: Option<String>,
    pub turn_error: Option<String>,
    pub asked: bool,
    pub reply_enc: Option<String>,
    pub turn_duration_ms: Option<i64>,
}

pub struct PushActivityDevice {
    pub bot_enabled: bool,
    pub cli_enabled: bool,
    pub appearance: String,
    pub rules: Option<NotificationRules>,
}

pub struct PushActivityApproval {
    pub id: String,
    pub argument_hash: String,
    pub created_at: i64,
    pub bot_id: String,
    pub tool_name: String,
    pub arguments_json: String,
    pub authorization_snapshot_json: String,
    pub bot_name: String,
    pub job_id: Option<String>,
    pub job_title: Option<String>,
    pub routine_name: Option<String>,
    pub device_name: Option<String>,
}

pub struct PushActivityJob {
    pub job_id: String,
    pub bot_id: String,
    pub job_title: String,
    pub bot_name: String,
    pub task_status: String,
    pub started_at: i64,
    pub activity_at: i64,
}

pub struct PushActivityJobReport {
    pub job_id: String,
    pub bot_id: String,
    pub job_title: String,
    pub bot_name: String,
    pub state: String,
    pub summary: String,
    pub question: Option<String>,
    pub message_id: String,
    pub reported_at: i64,
}

pub struct PushActivityRoutineReport {
    pub message_id: String,
    pub bot_name: String,
    pub routine_name: Option<String>,
    pub task_status: Option<String>,
    pub bot_id: String,
    pub kind: String,
    pub content: String,
    pub reported_at: i64,
}

impl<M: Send> PgTx<M> {
    pub async fn push_alert_device(
        &mut self,
        version: uuid::Uuid,
        digest: &str,
        session: &str,
        at: i64,
    ) -> Result<Option<PushAlertDevice>> {
        let wid = self.context().wid();
        let row: Option<(
            bool,
            bool,
            Vec<String>,
            Vec<String>,
            Option<serde_json::Value>,
            Vec<String>,
        )> = sqlx::query_as(
            "SELECT cli_enabled, reply_all_bots, reply_bot_ids, muted_bot_ids, rules_json, features
             FROM app.apns_devices
             WHERE wid=$1 AND binding=$2 AND token_hash=$3 AND session_id=$4
               AND alerts_enabled AND retry_after<=$5",
        )
        .bind(wid)
        .bind(version)
        .bind(digest)
        .bind(session)
        .bind(at)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        Ok(row.map(
            |(cli_enabled, reply_all, reply_bots, muted_bots, rules_json, features)| {
                let rules = rules_json
                    .as_ref()
                    .and_then(|v| serde_json::from_value::<NotificationRules>(v.clone()).ok());
                PushAlertDevice {
                    cli_enabled,
                    reply_all,
                    reply_bots,
                    muted_bots,
                    rules,
                    features,
                }
            },
        ))
    }

    pub async fn push_approval_alert(
        &mut self,
        approval_id: &str,
        at: i64,
    ) -> Result<Option<PushApprovalAlert>> {
        let wid = self.context().wid();
        let row = sqlx::query(
            "SELECT a.id, a.argument_hash, b.id AS bot_id, b.name AS bot_name,
                    t.tool_name, t.arguments_json, t.authorization_snapshot_json,
                    d.name AS device_name
             FROM app.approvals a
             JOIN app.tool_calls t ON (t.wid,t.id)=(a.wid,a.tool_call_id)
             JOIN app.tasks tk ON (tk.wid,tk.id)=(t.wid,t.task_id)
             JOIN app.bots b ON (b.wid,b.id)=(t.wid,t.bot_id)
             LEFT JOIN app.devices d ON d.wid=t.wid
               AND t.tool_name LIKE 'device.%'
               AND d.status <> 'revoked'
               AND d.id = CASE
                 WHEN pg_input_is_valid(t.arguments_json, 'jsonb')
                      AND jsonb_typeof(t.arguments_json::jsonb) = 'object'
                      AND NULLIF(btrim(t.arguments_json::jsonb->>'deviceId'), '') IS NOT NULL
                 THEN btrim(t.arguments_json::jsonb->>'deviceId')
                 ELSE NULL
               END
             WHERE a.wid=$1 AND a.id=$2 AND a.status='pending' AND a.expires_at>$3
               AND tk.ended_at IS NULL AND b.status='active'
               AND NOT EXISTS(SELECT FROM app.chat_external e WHERE e.conversation_id=t.conversation_id)
               AND NOT EXISTS(SELECT FROM app.group_task_origins g WHERE g.wid=t.wid AND g.task_id=t.task_id AND g.execution=1)
               AND NOT EXISTS(SELECT FROM app.approval_reviews ar WHERE ar.wid=a.wid AND ar.source='NexBot' AND ar.request_id=a.id AND ar.deadline>$3)",
        )
        .bind(wid)
        .bind(approval_id)
        .bind(at)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(PushApprovalAlert {
            id: row.try_get("id").map_err(db_error)?,
            argument_hash: row.try_get("argument_hash").map_err(db_error)?,
            bot_id: row.try_get("bot_id").map_err(db_error)?,
            bot_name: row.try_get("bot_name").map_err(db_error)?,
            tool_name: row.try_get("tool_name").map_err(db_error)?,
            arguments_json: row.try_get("arguments_json").map_err(db_error)?,
            authorization_snapshot_json: row
                .try_get::<Option<String>, _>("authorization_snapshot_json")
                .map_err(db_error)?
                .unwrap_or_default(),
            device_name: row.try_get("device_name").map_err(db_error)?,
        }))
    }

    pub async fn push_reply_alert(&mut self, message_id: &str) -> Result<Option<PushReplyAlert>> {
        let wid = self.context().wid();
        let row = sqlx::query(
            "SELECT m.id, m.bot_id, b.name, m.content, m.kind, m.source_key,
                    r.state AS job_state, r.summary AS job_summary, r.question AS job_question,
                    j.title AS job_title, o.name AS routine_name, t.status AS task_status,
                    CASE WHEN t.created_at IS NOT NULL AND t.created_at > 0
                         THEN GREATEST(0::bigint, COALESCE(t.ended_at, m.created_at) - t.created_at)
                    END AS duration_ms
             FROM app.chat_visible m
             JOIN app.bots b ON b.wid=$1 AND b.id=m.bot_id
             JOIN app.inbox i ON i.wid=$1 AND i.bot_id=m.bot_id
             LEFT JOIN app.agent_topics p ON p.wid=$1 AND p.conversation_id=m.conversation_id
             LEFT JOIN app.agent_job_reports r ON r.wid=$1 AND m.source_key LIKE 'job-report:%'
               AND r.id=substr(m.source_key, length('job-report:') + 1)
             LEFT JOIN app.agent_jobs j ON j.wid=$1 AND j.id=r.job_id
             LEFT JOIN app.routine_occurrences o ON o.wid=$1 AND o.task_id=m.task_id
             LEFT JOIN app.tasks t ON t.wid=$1 AND t.id=m.task_id
             WHERE m.id=$2 AND b.status='active'
               AND m.seq > coalesce(p.read_seq, i.read_seq)
               AND m.content <> '[已遗忘]' AND trim(m.content) <> ''
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=$1 AND f.task_id=m.task_id)
               AND NOT EXISTS(SELECT FROM app.chat_external e WHERE e.conversation_id=m.conversation_id)
               AND (
                 (m.source_key LIKE 'knowledge-reminder:%' AND m.role='system' AND m.task_id IS NULL AND m.conversation_id IS NULL) OR
                 (m.source_key LIKE 'memory-health:%' AND m.role='system' AND m.task_id IS NULL AND m.conversation_id IS NULL
                  AND EXISTS(SELECT FROM app.memory_alerts a WHERE a.wid=$1 AND a.cleared_at IS NULL
                             AND m.source_key='memory-health:'||a.todo_id)) OR
                 (m.source_key LIKE 'answer:%' AND m.role='assistant') OR
                 ((m.source_key LIKE 'job-report:%' OR (m.source_key LIKE 'routine-report:%' AND coalesce(t.status,'')<>'cancelled'))
                  AND (m.role='assistant' OR (m.role='system' AND m.kind='error')))
               )
             ORDER BY m.seq DESC LIMIT 1",
        )
        .bind(wid)
        .bind(message_id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(PushReplyAlert {
            bot_id: row.try_get("bot_id").map_err(db_error)?,
            bot_name: row.try_get("name").map_err(db_error)?,
            content: row.try_get("content").map_err(db_error)?,
            kind: row.try_get("kind").map_err(db_error)?,
            source_key: row.try_get("source_key").map_err(db_error)?,
            job_state: row.try_get("job_state").map_err(db_error)?,
            job_summary: row.try_get("job_summary").map_err(db_error)?,
            job_question: row.try_get("job_question").map_err(db_error)?,
            job_title: row.try_get("job_title").map_err(db_error)?,
            routine_name: row.try_get("routine_name").map_err(db_error)?,
            task_status: row.try_get("task_status").map_err(db_error)?,
            duration_ms: row.try_get("duration_ms").map_err(db_error)?,
        }))
    }

    async fn resolve_cli_card_target(
        &mut self,
        source_key: &str,
        fallback_title: Option<String>,
        fallback_device_id: String,
        fallback_device_name: Option<String>,
    ) -> Result<Option<(String, Option<String>, String, Option<String>, Option<String>)>> {
        let roots = self.cli_mobile_roots(&[source_key.to_owned()]).await?;
        if roots.contains(source_key) {
            return Ok(Some((
                source_key.to_owned(),
                fallback_title,
                fallback_device_id,
                fallback_device_name,
                None,
            )));
        }
        // Forward unheld team worker cards onto their mobile-eligible lead session.
        let wid = self.context().wid();
        let worker_row = sqlx::query(
            "SELECT tr.lead_key, w.name AS worker_name,
                    COALESCE((SELECT wb.title FROM app.cli_agent_workbench wb
                      WHERE wb.wid=ls.wid AND wb.session_key=ls.key
                        AND wb.deleted_at IS NULL AND btrim(wb.title)<>''
                      ORDER BY wb.updated_at DESC, wb.legacy_seq DESC LIMIT 1), ls.title) AS lead_title,
                    ls.device_id AS lead_device_id,
                    ld.name AS lead_device_name
             FROM app.cli_team_workers w
             JOIN app.cli_team_runs tr ON (tr.wid, tr.id) = (w.wid, w.run_id)
             JOIN app.cli_agent_sessions ls ON (ls.wid, ls.key) = (tr.wid, tr.lead_key)
             LEFT JOIN app.devices ld ON (ld.wid, ld.id) = (ls.wid, ls.device_id) AND ld.status <> 'revoked'
             WHERE w.wid = $1 AND w.session_key = $2 AND ls.hidden = 0
             ORDER BY (tr.status = 'active') DESC,
                      (tr.status = 'paused') DESC,
                      COALESCE(w.parked, false) ASC,
                      w.created_at DESC
             LIMIT 1",
        )
        .bind(wid)
        .bind(source_key)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some(row) = worker_row else {
            return Ok(None);
        };
        let lead_key: String = row.try_get("lead_key").map_err(db_error)?;
        let lead_roots = self.cli_mobile_roots(&[lead_key.clone()]).await?;
        if !lead_roots.contains(&lead_key) {
            return Ok(None);
        }
        Ok(Some((
            lead_key,
            row.try_get("lead_title").map_err(db_error)?,
            row.try_get("lead_device_id").map_err(db_error)?,
            row.try_get("lead_device_name").map_err(db_error)?,
            Some(row.try_get("worker_name").map_err(db_error)?),
        )))
    }

    pub async fn push_cli_card(&mut self, card_id: &str, at: i64) -> Result<Option<PushCliCard>> {
        let wid = self.context().wid();
        let row = sqlx::query(
            "SELECT r.session_key, s.cwd AS session_cwd, r.kind, r.tool, r.summary_json, r.options_json,
                    COALESCE((SELECT w.title FROM app.cli_agent_workbench w
                      WHERE w.wid=s.wid AND w.session_key=s.key
                        AND w.deleted_at IS NULL AND btrim(w.title)<>''
                      ORDER BY w.updated_at DESC, w.legacy_seq DESC LIMIT 1), s.title) AS title,
                    s.device_id, d.name AS device_name
             FROM app.cli_agent_requests r
             JOIN app.cli_agent_sessions s ON (s.wid,s.key)=(r.wid,r.session_key)
             JOIN app.devices d ON (d.wid,d.id)=(s.wid,s.device_id) AND d.status='bound'
             JOIN app.cli_links l ON (l.wid,l.device_id,l.socket)=(d.wid,d.id,d.connection)
             WHERE r.wid=$1 AND r.id=$2 AND r.status='pending' AND NOT r.team_held
               AND r.expires_at>$3 AND s.hidden=0 AND s.state<>'stopped' AND NOT s.derived
               AND NOT EXISTS(SELECT FROM app.approval_reviews ar
                 WHERE (ar.wid,ar.source,ar.request_id)=(r.wid,split_part(r.session_key,':',2),r.id)
                   AND ar.deadline>$3)",
        )
        .bind(wid)
        .bind(card_id)
        .bind(at)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        if let Some(row) = row {
            let source_key: String = row.try_get("session_key").map_err(db_error)?;
            let session_cwd: String = row.try_get("session_cwd").map_err(db_error)?;
            let Some((session_key, session_title, device_id, device_name, worker_name)) = self
                .resolve_cli_card_target(
                    &source_key,
                    row.try_get("title").map_err(db_error)?,
                    row.try_get("device_id").map_err(db_error)?,
                    row.try_get("device_name").map_err(db_error)?,
                )
                .await?
            else {
                return Ok(None);
            };
            return Ok(Some(PushCliCard {
                session_key,
                session_cwd,
                kind: row.try_get("kind").map_err(db_error)?,
                tool: row.try_get("tool").map_err(db_error)?,
                summary_enc: Some(row.try_get("summary_json").map_err(db_error)?),
                options_enc: row.try_get("options_json").map_err(db_error)?,
                session_title,
                device_id,
                device_name,
                worker_name,
            }));
        }

        // Fall back to pending CLI vault cards (secret-fill / secret-reveal).
        let vault_row = sqlx::query(
            "SELECT substr(r.requester, 5) AS session_key, s.cwd AS session_cwd, r.kind,
                    COALESCE((SELECT w.title FROM app.cli_agent_workbench w
                      WHERE w.wid=s.wid AND w.session_key=s.key
                        AND w.deleted_at IS NULL AND btrim(w.title)<>''
                      ORDER BY w.updated_at DESC, w.legacy_seq DESC LIMIT 1), s.title) AS title,
                    s.device_id, d.name AS device_name
             FROM app.vault_requests r
             JOIN app.cli_agent_sessions s ON (s.wid,s.key)=(r.wid,substr(r.requester, 5))
             JOIN app.devices d ON (d.wid,d.id)=(s.wid,s.device_id) AND d.status='bound'
             JOIN app.cli_links l ON (l.wid,l.device_id,l.socket)=(d.wid,d.id,d.connection)
             WHERE r.wid=$1 AND r.cli_request_id=$2 AND r.status='pending'
               AND r.expires_at>$3 AND r.requester LIKE 'cli:%'
               AND s.hidden=0 AND s.state<>'stopped' AND NOT s.derived
             ORDER BY r.created_at DESC LIMIT 1",
        )
        .bind(wid)
        .bind(card_id)
        .bind(at)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some(vrow) = vault_row else {
            return Ok(None);
        };
        let source_key: String = vrow.try_get("session_key").map_err(db_error)?;
        let session_cwd: String = vrow.try_get("session_cwd").map_err(db_error)?;
        let Some((session_key, session_title, device_id, device_name, worker_name)) = self
            .resolve_cli_card_target(
                &source_key,
                vrow.try_get("title").map_err(db_error)?,
                vrow.try_get("device_id").map_err(db_error)?,
                vrow.try_get("device_name").map_err(db_error)?,
            )
            .await?
        else {
            return Ok(None);
        };
        let reveal = vrow.try_get::<String, _>("kind").map_err(db_error)? == "reveal";
        Ok(Some(PushCliCard {
            session_key,
            session_cwd,
            kind: if reveal {
                "secret-reveal".into()
            } else {
                "secret-fill".into()
            },
            tool: if reveal {
                "nexbot:secret:reveal".into()
            } else {
                "nexbot:secret:fill".into()
            },
            summary_enc: None,
            options_enc: None,
            session_title,
            device_id,
            device_name,
            worker_name,
        }))
    }

    pub async fn push_cli_attention(
        &mut self,
        key: &str,
        since: i64,
    ) -> Result<Option<PushCliAttention>> {
        let roots = self.cli_mobile_roots(&[key.to_owned()]).await?;
        if !roots.contains(key) {
            return Ok(None);
        }
        let wid = self.context().wid();
        let row = sqlx::query(
            "SELECT COALESCE((SELECT w.title FROM app.cli_agent_workbench w
                      WHERE w.wid=s.wid AND w.session_key=s.key
                        AND w.deleted_at IS NULL AND btrim(w.title)<>''
                      ORDER BY w.updated_at DESC, w.legacy_seq DESC LIMIT 1), s.title) AS title,
                    s.device_id, s.state, d.name AS device_name,
                    EXISTS(SELECT FROM app.devices x
                      JOIN app.cli_links l ON (l.wid,l.device_id,l.socket)=(x.wid,x.id,x.connection)
                      WHERE x.wid=s.wid AND x.id=s.device_id AND x.status='bound') AS online,
                    a.seen_at, a.turn_ended_at, a.turn_reason, a.turn_error,
                    COALESCE(a.asked, false) AS asked, a.reply,
                    CASE WHEN a.turn_ended_at IS NOT NULL THEN COALESCE(
                      (SELECT GREATEST(0::bigint, COALESCE(t.ended_at, a.turn_ended_at) - t.started_at)
                       FROM app.cli_agent_turns t
                       WHERE t.wid = s.wid AND t.session_key = s.key
                         AND t.started_at <= a.turn_ended_at
                       ORDER BY t.started_at DESC, t.legacy_seq DESC LIMIT 1),
                      (SELECT GREATEST(0::bigint, COALESCE(sp.ended_at, a.turn_ended_at) - sp.started_at)
                       FROM app.cli_agent_spans sp
                       WHERE sp.wid = s.wid AND sp.session_key = s.key
                         AND sp.started_at <= a.turn_ended_at
                       ORDER BY sp.started_at DESC, sp.id DESC LIMIT 1)
                    ) END AS turn_duration_ms
             FROM app.cli_agent_sessions s
             LEFT JOIN app.devices d ON (d.wid,d.id)=(s.wid,s.device_id) AND d.status<>'revoked'
             LEFT JOIN app.cli_session_attention a ON (a.wid,a.session_key)=(s.wid,s.key)
             WHERE s.wid=$1 AND s.key=$2 AND s.hidden=0 AND s.state<>'stopped' AND NOT s.derived
               AND NOT EXISTS(SELECT FROM app.bot_cli_dispatches bd WHERE bd.wid=s.wid AND bd.session_key=s.key
                 AND bd.created_at<=$3 AND bd.updated_at>=$3)",
        )
        .bind(wid)
        .bind(key)
        .bind(since)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(PushCliAttention {
            session_title: row.try_get("title").map_err(db_error)?,
            device_id: row.try_get("device_id").map_err(db_error)?,
            state: row.try_get("state").map_err(db_error)?,
            online: row.try_get("online").map_err(db_error)?,
            device_name: row.try_get("device_name").map_err(db_error)?,
            seen_at: row
                .try_get::<Option<i64>, _>("seen_at")
                .map_err(db_error)?
                .unwrap_or(0),
            turn_ended_at: row
                .try_get::<Option<i64>, _>("turn_ended_at")
                .map_err(db_error)?
                .unwrap_or(0),
            turn_reason: row.try_get("turn_reason").map_err(db_error)?,
            turn_error: row.try_get("turn_error").map_err(db_error)?,
            asked: row.try_get("asked").map_err(db_error)?,
            reply_enc: row.try_get("reply").map_err(db_error)?,
            turn_duration_ms: row.try_get("turn_duration_ms").map_err(db_error)?,
        }))
    }

    pub async fn push_cli_decide(
        &mut self,
        key: &str,
        decision_id: Option<&str>,
    ) -> Result<Option<Option<String>>> {
        let wid = self.context().wid();
        let row: Option<(Option<String>,)> = sqlx::query_as(
            "SELECT g.decision_reason
             FROM app.cli_team_reviews g
             JOIN app.cli_team_runs r ON (r.wid,r.id)=(g.wid,g.run_id)
             WHERE g.wid=$1 AND r.lead_key=$2 AND r.status IN ('active','paused')
               AND g.phase='needs_decision' AND ($3::text IS NULL OR g.decision_id=$3)
             ORDER BY g.updated_at DESC, g.implementer ASC
             LIMIT 1",
        )
        .bind(wid)
        .bind(key)
        .bind(decision_id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        Ok(row.map(|(reason,)| reason))
    }

    pub async fn push_cli_has_any_pending_request(&mut self, key: &str, at: i64) -> Result<bool> {
        let wid = self.context().wid();
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM app.cli_agent_requests
              WHERE wid=$1 AND session_key=$2 AND status='pending' AND expires_at>$3)",
        )
        .bind(wid)
        .bind(key)
        .bind(at)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }

    pub async fn push_activity_device(
        &mut self,
        version: uuid::Uuid,
        digest: &str,
        session: &str,
        seq: Option<i64>,
        is_start: bool,
        at: i64,
    ) -> Result<Option<PushActivityDevice>> {
        let wid = self.context().wid();
        let row: Option<(bool, bool, String, Option<serde_json::Value>)> = if is_start {
            sqlx::query_as(
                "SELECT activity_bot_enabled, activity_cli_enabled, appearance, rules_json
                 FROM app.apns_devices
                 WHERE wid=$1 AND binding=$2 AND start_hash=$3 AND session_id=$4
                   AND start_token IS NOT NULL AND (activity_bot_enabled OR activity_cli_enabled)
                   AND ($5::bigint IS NULL OR activity_seq=$5)
                   AND activity_start_retry_at <= $6
                   AND (activity_hash IS NULL OR activity_token IS NULL
                        OR (CASE WHEN activity_token_at > 0 THEN activity_token_at ELSE updated_at END) + $7 <= $6)",
            )
            .bind(wid)
            .bind(version)
            .bind(digest)
            .bind(session)
            .bind(seq)
            .bind(at)
            .bind(core_domain::domains::sync_push::LIVE_TOKEN_MAX_AGE_MS)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
        } else {
            sqlx::query_as(
                "SELECT activity_bot_enabled, activity_cli_enabled, appearance, rules_json
                 FROM app.apns_devices
                 WHERE wid=$1 AND binding=$2 AND activity_hash=$3 AND session_id=$4
                   AND activity_token IS NOT NULL AND (activity_bot_enabled OR activity_cli_enabled)
                   AND ($5::bigint IS NULL OR activity_seq=$5)",
            )
            .bind(wid)
            .bind(version)
            .bind(digest)
            .bind(session)
            .bind(seq)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
        };
        Ok(row.map(
            |(bot_enabled, cli_enabled, appearance, rules_json)| PushActivityDevice {
                bot_enabled,
                cli_enabled,
                appearance,
                rules: rules_json
                    .and_then(|v| serde_json::from_value::<NotificationRules>(v).ok()),
            },
        ))
    }

    pub async fn push_activity_approvals(&mut self, at: i64) -> Result<Vec<PushActivityApproval>> {
        let wid = self.context().wid();
        let rows = sqlx::query(
            "SELECT a.id, a.argument_hash, a.created_at, t.bot_id, t.tool_name,
                    t.arguments_json, t.authorization_snapshot_json, b.name AS bot_name,
                    j.id AS job_id, j.title AS job_title, o.name AS routine_name,
                    d.name AS device_name
             FROM app.approvals a
             JOIN app.tool_calls t ON (t.wid,t.id)=(a.wid,a.tool_call_id)
             JOIN app.tasks tk ON (tk.wid,tk.id)=(t.wid,t.task_id)
             JOIN app.bots b ON (b.wid,b.id)=(t.wid,t.bot_id)
             LEFT JOIN app.agent_jobs j ON j.wid=t.wid AND j.conversation_id=t.conversation_id AND j.stopped_at IS NULL
             LEFT JOIN app.routine_occurrences o ON o.wid=t.wid AND o.task_id=t.task_id
             LEFT JOIN app.devices d ON d.wid=t.wid
               AND t.tool_name LIKE 'device.%'
               AND d.status <> 'revoked'
               AND d.id = CASE
                 WHEN pg_input_is_valid(t.arguments_json, 'jsonb')
                      AND jsonb_typeof(t.arguments_json::jsonb) = 'object'
                      AND NULLIF(btrim(t.arguments_json::jsonb->>'deviceId'), '') IS NOT NULL
                 THEN btrim(t.arguments_json::jsonb->>'deviceId')
                 ELSE NULL
               END
             WHERE a.wid=$1 AND a.status='pending' AND a.expires_at>$2 AND tk.ended_at IS NULL
               AND b.status='active'
               AND NOT EXISTS(SELECT FROM app.chat_external e WHERE e.conversation_id=t.conversation_id)
               AND NOT EXISTS(SELECT FROM app.group_task_origins g WHERE g.wid=t.wid AND g.task_id=t.task_id AND g.execution=1)
               AND NOT EXISTS(SELECT FROM app.approval_reviews ar WHERE ar.wid=a.wid AND ar.source='NexBot' AND ar.request_id=a.id AND ar.deadline>$2)
             ORDER BY a.created_at DESC, a.legacy_seq DESC",
        )
        .bind(wid)
        .bind(at)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        rows.into_iter()
            .map(|row| {
                Ok(PushActivityApproval {
                    id: row.try_get("id").map_err(db_error)?,
                    argument_hash: row.try_get("argument_hash").map_err(db_error)?,
                    created_at: row.try_get("created_at").map_err(db_error)?,
                    bot_id: row.try_get("bot_id").map_err(db_error)?,
                    tool_name: row.try_get("tool_name").map_err(db_error)?,
                    arguments_json: row.try_get("arguments_json").map_err(db_error)?,
                    authorization_snapshot_json: row
                        .try_get::<Option<String>, _>("authorization_snapshot_json")
                        .map_err(db_error)?
                        .unwrap_or_default(),
                    bot_name: row.try_get("bot_name").map_err(db_error)?,
                    job_id: row.try_get("job_id").map_err(db_error)?,
                    job_title: row.try_get("job_title").map_err(db_error)?,
                    routine_name: row.try_get("routine_name").map_err(db_error)?,
                    device_name: row.try_get("device_name").map_err(db_error)?,
                })
            })
            .collect()
    }

    pub async fn push_activity_jobs(&mut self) -> Result<Vec<PushActivityJob>> {
        let wid = self.context().wid();
        let rows = sqlx::query(
            "SELECT j.id AS job_id, j.bot_id, j.title AS job_title, b.name AS bot_name,
                    t.status AS task_status, t.created_at AS started_at,
                    greatest(j.created_at, coalesce(j.progress_at, 0), coalesce(t.created_at, 0)) AS activity_at
             FROM app.agent_jobs j
             JOIN app.bots b ON (b.wid,b.id)=(j.wid,j.bot_id)
             JOIN LATERAL (
               SELECT q.id, q.status, q.created_at, q.ended_at
               FROM app.tasks q WHERE q.wid=j.wid AND q.conversation_id=j.conversation_id
               ORDER BY q.created_at DESC, q.id DESC LIMIT 1
             ) t ON true
             WHERE j.wid=$1 AND b.status='active' AND j.stopped_at IS NULL
               AND t.ended_at IS NULL AND t.status<>'cancelled'
               AND NOT EXISTS(SELECT FROM app.chat_external e WHERE e.conversation_id=j.conversation_id)
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=j.wid AND f.task_id=t.id)
             ORDER BY t.created_at DESC, j.legacy_seq DESC",
        )
        .bind(wid)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        rows.into_iter()
            .map(|row| {
                Ok(PushActivityJob {
                    job_id: row.try_get("job_id").map_err(db_error)?,
                    bot_id: row.try_get("bot_id").map_err(db_error)?,
                    job_title: row.try_get("job_title").map_err(db_error)?,
                    bot_name: row.try_get("bot_name").map_err(db_error)?,
                    task_status: row.try_get("task_status").map_err(db_error)?,
                    started_at: row.try_get("started_at").map_err(db_error)?,
                    activity_at: row.try_get("activity_at").map_err(db_error)?,
                })
            })
            .collect()
    }

    pub async fn push_activity_job_reports(
        &mut self,
        alert_since: i64,
    ) -> Result<Vec<PushActivityJobReport>> {
        let wid = self.context().wid();
        let rows = sqlx::query(
            "SELECT j.id AS job_id, j.bot_id, j.title AS job_title, b.name AS bot_name,
                    r.state AS report_state, r.summary, r.question,
                    m.id AS message_id, m.created_at AS reported_at
             FROM app.agent_jobs j
             JOIN app.bots b ON (b.wid,b.id)=(j.wid,j.bot_id)
             JOIN LATERAL (
               SELECT q.id, q.task_id, q.state, q.summary, q.question, q.message_id
               FROM app.agent_job_reports q WHERE q.wid=j.wid AND q.job_id=j.id
               ORDER BY q.created_at DESC, q.legacy_seq DESC LIMIT 1
             ) r ON true
             JOIN app.chat_visible m ON m.id=r.message_id
             JOIN app.inbox i ON i.wid=j.wid AND i.bot_id=m.bot_id
             LEFT JOIN app.agent_topics p ON p.wid=j.wid AND p.conversation_id=m.conversation_id
             LEFT JOIN app.job_archive_state a ON a.wid=j.wid AND a.job_id=j.id AND a.task_id=r.task_id
             WHERE j.wid=$1 AND b.status='active' AND j.stopped_at IS NULL
               AND a.archived_at IS NULL
               AND m.content<>'[已遗忘]' AND m.seq > coalesce(p.read_seq, i.read_seq)
               AND m.created_at >= $2
               AND (r.state IN ('ready','question','blocked','failed') OR (r.state='dropped' AND j.todo_id IS NOT NULL))
               AND NOT EXISTS(SELECT FROM app.chat_external e WHERE e.conversation_id=j.conversation_id)
               AND NOT EXISTS(SELECT FROM app.chat_external e WHERE e.conversation_id=m.conversation_id)
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=j.wid AND f.task_id=r.task_id)
             ORDER BY m.created_at DESC, m.rowid DESC",
        )
        .bind(wid)
        .bind(alert_since)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        rows.into_iter()
            .map(|row| {
                Ok(PushActivityJobReport {
                    job_id: row.try_get("job_id").map_err(db_error)?,
                    bot_id: row.try_get("bot_id").map_err(db_error)?,
                    job_title: row.try_get("job_title").map_err(db_error)?,
                    bot_name: row.try_get("bot_name").map_err(db_error)?,
                    state: row.try_get("report_state").map_err(db_error)?,
                    summary: row.try_get("summary").map_err(db_error)?,
                    question: row.try_get("question").map_err(db_error)?,
                    message_id: row.try_get("message_id").map_err(db_error)?,
                    reported_at: row.try_get("reported_at").map_err(db_error)?,
                })
            })
            .collect()
    }

    pub async fn push_activity_routine_reports(
        &mut self,
        alert_since: i64,
        done_since: i64,
    ) -> Result<Vec<PushActivityRoutineReport>> {
        let wid = self.context().wid();
        let rows = sqlx::query(
            "WITH ranked AS (
               SELECT m.id AS message_id, b.name AS bot_name, o.name AS routine_name, t.status AS task_status,
                      ROW_NUMBER() OVER (PARTITION BY o.routine_id, CASE WHEN o.routine_id IS NULL THEN m.id END
                                         ORDER BY m.created_at DESC, m.rowid DESC) AS position
               FROM app.chat_visible m
               JOIN app.bots b ON b.wid=$1 AND b.id=m.bot_id
               JOIN app.inbox i ON i.wid=$1 AND i.bot_id=m.bot_id
               LEFT JOIN app.agent_topics p ON p.wid=$1 AND p.conversation_id=m.conversation_id
               LEFT JOIN app.tasks t ON t.wid=$1 AND t.id=m.task_id
               LEFT JOIN app.routine_occurrences o ON o.wid=$1 AND o.task_id=m.task_id
               WHERE b.status='active' AND m.source_key LIKE 'routine-report:%'
                 AND (m.role='assistant' OR (m.role='system' AND m.kind='error'))
                 AND coalesce(t.status,'')<>'cancelled'
                 AND m.content<>'[已遗忘]' AND m.seq > coalesce(p.read_seq, i.read_seq)
                 AND m.created_at >= CASE WHEN m.kind='error' OR t.status='failed' THEN $2 ELSE $3 END
                 AND NOT EXISTS(SELECT FROM app.chat_external e WHERE e.conversation_id=m.conversation_id)
                 AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=$1 AND f.task_id=m.task_id)
             )
             SELECT r.message_id, r.bot_name, r.routine_name, r.task_status,
                    m.bot_id, m.kind, m.content, m.created_at
             FROM ranked r
             JOIN app.chat_visible m ON m.id=r.message_id
             WHERE r.position=1",
        )
        .bind(wid)
        .bind(alert_since)
        .bind(done_since)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        rows.into_iter()
            .map(|row| {
                Ok(PushActivityRoutineReport {
                    message_id: row.try_get("message_id").map_err(db_error)?,
                    bot_name: row.try_get("bot_name").map_err(db_error)?,
                    routine_name: row.try_get("routine_name").map_err(db_error)?,
                    task_status: row.try_get("task_status").map_err(db_error)?,
                    bot_id: row.try_get("bot_id").map_err(db_error)?,
                    kind: row.try_get("kind").map_err(db_error)?,
                    content: row.try_get("content").map_err(db_error)?,
                    reported_at: row.try_get("created_at").map_err(db_error)?,
                })
            })
            .collect()
    }

    pub async fn push_bot_appearance(
        &mut self,
        bot_id: &str,
    ) -> Result<(Option<String>, Option<String>)> {
        let wid = self.context().wid();
        let saved: Option<String> = sqlx::query_scalar(
            "SELECT appearance_json FROM app.bot_appearance WHERE wid=$1 AND bot_id=$2",
        )
        .bind(wid)
        .bind(bot_id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        if saved.is_some() {
            return Ok((saved, None));
        }
        let first_id: Option<String> = sqlx::query_scalar(
            "SELECT id FROM app.bots WHERE wid=$1 ORDER BY created_at, id LIMIT 1",
        )
        .bind(wid)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        Ok((None, first_id))
    }
}
