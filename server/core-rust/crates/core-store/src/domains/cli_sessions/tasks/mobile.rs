use super::*;
use core_domain::domains::{
    sync_push::preview::{
        NotificationTextOptions, mobile_device_subtitle, mobile_session_title, notification_text,
        notification_text_with_options,
    },
    vault::Masks,
};
use sqlx::Row;

const GRACE: i64 = 20_000;
const LATEST: i64 = 120_000;

impl<M> PgTx<M> {
    pub async fn cli_mobile_deadline(&mut self) -> Result<Option<i64>> {
        sqlx::query_scalar(
            "SELECT min(due_at) FROM app.cli_mobile_pending WHERE wid=app.current_wid()",
        )
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }

    pub async fn cli_mobile_due(&mut self, at: i64) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_mobile_pending p WHERE p.wid=app.current_wid() AND p.due_at<=$1 AND (p.due_at<$2 OR NOT EXISTS(
        SELECT FROM app.cli_agent_supervision_actions a WHERE a.wid=p.wid AND a.session_key=p.session_key AND a.status='pending')))")
        .bind(at).bind(at-LATEST).fetch_one(self.connection()).await.map_err(db_error)
    }
}
impl PgWrite {
    pub(super) async fn mobile_pending(
        &mut self,
        key: &str,
        event: &Value,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        let end = counter(&event["endedAt"])?;
        let row: Option<(i64, bool, bool, Option<String>)> = sqlx::query_as(
            "SELECT turn_ended_at, turn_by_bot=0 AND turn_reason IN ('end','error'),
                    COALESCE(asked, false), turn_reason
             FROM app.cli_session_attention
             WHERE wid=app.current_wid() AND session_key=$1 AND turn_device_ended_at=$2",
        )
        .bind(key)
        .bind(end)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some((ended, eligible, asked, turn_reason)) = row else {
            return Ok(());
        };
        let due = ended + GRACE;
        if !eligible {
            let source = format!("grace:{}", hash(&json!([key, ended]).to_string()));
            return self
                .cli_schedule("attention", key, &source, &json!({"mobile":true}), due, c)
                .await;
        }
        let lead_error = turn_reason.as_deref() == Some("error")
            && self.cli_is_lead_error(key, ended).await?;
        if asked || lead_error {
            let phase = if lead_error { "error" } else { "asked" };
            if self
                .maybe_queue_immediate_turn_push(key, ended, Some(end), phase, now_ms())
                .await?
            {
                return Ok(());
            }
        }
        let n=sqlx::query("INSERT INTO app.cli_mobile_pending AS p(wid,session_key,ended_at,due_at,asked,preview)
         SELECT app.current_wid(),$1,$2,$3,$5,NULL WHERE NOT EXISTS(SELECT FROM app.cli_tasks WHERE wid=app.current_wid() AND kind='attention' AND source_key=$4)
         ON CONFLICT(wid,session_key) DO UPDATE SET ended_at=$2,due_at=$3,desktop_seen=false,asked=$5,preview=NULL WHERE p.ended_at<$2")
            .bind(key).bind(ended).bind(due).bind(format!("mobile:{}",hash(&json!([key,ended]).to_string()))).bind(asked).execute(self.connection()).await.map_err(db_error)?;
        if n.rows_affected() == 1 {
            let source = format!("mobile:{}", hash(&json!([key, ended]).to_string()));
            self.cli_schedule("attention", key, &source, &json!({"mobile":true}), due, c)
                .await?;
        }
        Ok(())
    }
    /// Called in the same transaction as cli_mark("seen"). A desktop auto
    /// read preserves phone notification eligibility only during grace.
    pub async fn cli_mobile_seen(&mut self, key: Option<&str>, desktop_auto: bool) -> Result<()> {
        if let Some(key) = key
            && desktop_auto
        {
            sqlx::query("UPDATE app.cli_mobile_pending SET desktop_seen=true WHERE wid=app.current_wid() AND session_key=$1 AND due_at>$2")
                .bind(key).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
            sqlx::query("DELETE FROM app.cli_mobile_pending WHERE wid=app.current_wid() AND session_key=$1 AND (due_at<=$2 OR asked OR EXISTS(SELECT FROM app.cli_agent_requests r WHERE r.wid=app.current_wid() AND r.session_key=$1 AND r.kind='question' AND r.status='pending'))")
                .bind(key).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        } else {
            sqlx::query("DELETE FROM app.cli_mobile_pending WHERE wid=app.current_wid() AND ($1::text IS NULL OR session_key=$1)")
                .bind(key).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(())
    }
    pub async fn cli_retire_mobile(&mut self) -> Result<()> {
        sqlx::query(
            "DELETE FROM app.cli_mobile_pending WHERE wid=app.current_wid() AND desktop_seen",
        )
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    pub async fn cli_mobile_batch(&mut self, at: i64, c: &WorkspaceCipher) -> Result<Vec<Value>> {
        self.cli_mobile_batch_with_masks(at, c, &Masks::default())
            .await
    }

    pub async fn cli_mobile_batch_with_masks(
        &mut self,
        at: i64,
        c: &WorkspaceCipher,
        masks: &Masks,
    ) -> Result<Vec<Value>> {
        // Consume due pending rows atomically. Because raw reply + asked live on
        // app.cli_session_attention, APNs payload rendering still reads the real
        // conclusion after cli_mobile_pending is drained.
        let due_rows = sqlx::query(
            "WITH due AS (
               DELETE FROM app.cli_mobile_pending
               WHERE wid=app.current_wid() AND session_key=ANY(ARRAY(
                 SELECT session_key FROM app.cli_mobile_pending p
                 WHERE wid=app.current_wid() AND due_at<=$1
                   AND (due_at<$2 OR NOT EXISTS(
                     SELECT FROM app.cli_agent_supervision_actions c
                     WHERE c.wid=p.wid AND c.session_key=p.session_key AND c.status='pending'))
                 ORDER BY due_at, session_key LIMIT 200 FOR UPDATE SKIP LOCKED))
               RETURNING wid, session_key, ended_at, due_at, desktop_seen, preview
             )
             SELECT d.session_key, d.ended_at, d.preview AS legacy_preview,
                    a.phase AS att_phase, a.turn_reason, a.turn_error, a.turn_device_ended_at,
                    COALESCE(a.asked, false) AS asked, a.reply AS reply_enc,
                    COALESCE(
                      (SELECT GREATEST(0::bigint, COALESCE(t.ended_at, d.ended_at) - t.started_at)
                       FROM app.cli_agent_turns t
                       WHERE t.wid = d.wid AND t.session_key = d.session_key
                         AND t.started_at <= d.ended_at
                       ORDER BY t.started_at DESC, t.legacy_seq DESC LIMIT 1),
                      (SELECT GREATEST(0::bigint, COALESCE(sp.ended_at, d.ended_at) - sp.started_at)
                       FROM app.cli_agent_spans sp
                       WHERE sp.wid = d.wid AND sp.session_key = d.session_key
                         AND sp.started_at <= d.ended_at
                       ORDER BY sp.started_at DESC, sp.id DESC LIMIT 1)
                    ) AS turn_duration_ms,
                    s.title AS session_title, s.device_id,
                    (SELECT w.title FROM app.cli_agent_workbench w
                     WHERE w.wid=d.wid AND w.session_key=d.session_key
                       AND w.deleted_at IS NULL AND btrim(w.title)<>''
                     ORDER BY w.updated_at DESC, w.legacy_seq DESC LIMIT 1) AS wb_title,
                    (SELECT dev.name FROM app.devices dev
                     WHERE dev.wid=d.wid AND dev.id=s.device_id AND dev.status<>'revoked') AS device_name
             FROM due d
             JOIN app.cli_session_attention a ON (a.wid, a.session_key)=(d.wid, d.session_key)
             JOIN app.cli_agent_sessions s ON (s.wid, s.key)=(d.wid, d.session_key)
             WHERE d.due_at>=$2
               AND a.turn_ended_at=d.ended_at
               AND a.turn_ended_at>=$2
               AND a.turn_by_bot=0
               AND a.turn_reason IN ('end','error')
               AND (a.seen_at<d.ended_at OR d.desktop_seen)
               AND NOT s.derived AND s.hidden=0 AND s.state NOT IN ('running','waiting','stopped')
               AND NOT EXISTS(SELECT FROM app.cli_agent_requests r
                 WHERE r.wid=d.wid AND r.session_key=d.session_key AND r.status='pending' AND r.expires_at>$1)
               AND NOT EXISTS(SELECT FROM app.cli_agent_supervision_actions c
                 WHERE c.wid=d.wid AND c.session_key=d.session_key AND c.status IN ('pending','sent')
                   AND c.ended_at=a.turn_device_ended_at)
               AND NOT EXISTS(SELECT FROM app.cli_agent_workbench w
                 JOIN app.cli_agent_outbox q ON (q.wid,q.workbench_id)=(w.wid,w.id)
                 WHERE w.wid=d.wid AND w.session_key=d.session_key AND q.status IN ('pending','claimed','uncertain'))
             ORDER BY (a.phase='error' AND a.turn_reason='error') DESC, d.ended_at DESC, d.session_key",
        )
        .bind(at)
        .bind(at.saturating_sub(LATEST))
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;

        if due_rows.is_empty() {
            return Ok(vec![]);
        }

        let keys: Vec<String> = due_rows
            .iter()
            .filter_map(|r| r.try_get::<String, _>("session_key").ok())
            .collect();
        let roots = self.cli_mobile_roots(&keys).await?;

        let mut out = Vec::with_capacity(due_rows.len());
        for row in due_rows {
            let key: String = row.try_get("session_key").map_err(db_error)?;
            if !roots.contains(&key) {
                continue;
            }
            let ended_at: i64 = row.try_get("ended_at").map_err(db_error)?;
            let legacy_preview: Option<String> = row.try_get("legacy_preview").map_err(db_error)?;
            let att_phase: Option<String> = row.try_get("att_phase").map_err(db_error)?;
            let turn_reason: String = row.try_get("turn_reason").map_err(db_error)?;
            let turn_error: Option<String> = row.try_get("turn_error").map_err(db_error)?;
            let turn_device_ended_at: Option<i64> =
                row.try_get("turn_device_ended_at").map_err(db_error)?;
            let mut asked: bool = row.try_get("asked").map_err(db_error)?;
            let mut reply_enc: Option<String> = row.try_get("reply_enc").map_err(db_error)?;
            let turn_duration_ms: Option<i64> =
                row.try_get("turn_duration_ms").map_err(db_error)?;
            let session_title: String = row.try_get("session_title").map_err(db_error)?;
            let wb_title: Option<String> = row.try_get("wb_title").map_err(db_error)?;
            let device_id: String = row.try_get("device_id").map_err(db_error)?;
            let device_name: Option<String> = row.try_get("device_name").map_err(db_error)?;

            let is_error = att_phase.as_deref() == Some("error") && turn_reason == "error";

            // A lead session finishing its dispatch turn while workers are still
            // running/starting (or lead mail is pending) must NOT push; the later
            // summary turn once workers finish or are parked will push once.
            if !asked
                && !(is_error && self.cli_is_lead_error(&key, ended_at).await?)
                && self.cli_lead_team_working(&key, at).await?
            {
                continue;
            }

            // Transcript items can arrive slightly after cli.turn: retry once at 20s grace expiry.
            if !is_error && reply_enc.is_none() {
                let dev_end = turn_device_ended_at.unwrap_or(ended_at);
                if let Some(extracted) = self
                    .extract_turn_reply(&key, dev_end, None, ended_at, c)
                    .await?
                {
                    let sealed = c.encrypt(&extracted.text)?;
                    sqlx::query(
                        "UPDATE app.cli_session_attention
                         SET asked = $3, reply = $4
                         WHERE wid = app.current_wid() AND session_key = $1
                           AND turn_ended_at = $2 AND reply IS NULL",
                    )
                    .bind(&key)
                    .bind(ended_at)
                    .bind(extracted.asked)
                    .bind(&sealed)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                    asked = extracted.asked;
                    reply_enc = Some(sealed);
                }
            }

            let phase = if is_error {
                "error"
            } else if asked {
                "asked"
            } else {
                "done"
            };
            let rank = if is_error {
                0
            } else if asked {
                15
            } else {
                20
            };

            let raw_title = wb_title.as_deref().unwrap_or(&session_title);
            let mobile_title = mobile_session_title(masks, raw_title);
            let mobile_subtitle = device_name
                .as_deref()
                .and_then(|n| mobile_device_subtitle(masks, n, Some(&device_id)));
            let mobile_preview = if is_error {
                turn_error
                    .as_deref()
                    .map(|e| notification_text(masks, e, false, false))
                    .filter(|s| !s.is_empty())
            } else {
                reply_enc
                    .as_deref()
                    .or(legacy_preview.as_deref())
                    .and_then(|enc| c.decrypt(enc).ok())
                    .map(|raw| {
                        notification_text_with_options(
                            masks,
                            &raw,
                            asked,
                            NotificationTextOptions {
                                truncated_head: false,
                                skip_hollow: !asked,
                            },
                        )
                    })
                    .filter(|s| !s.is_empty())
            };

            let mut item = json!({
                "key": key,
                "phase": phase,
                "rank": rank,
                "counted": is_error,
                "since": ended_at,
                "mobileTitle": mobile_title,
            });
            if let Some(sub) = mobile_subtitle {
                item["mobileSubtitle"] = json!(sub);
            }
            if let Some(prev) = mobile_preview {
                item["mobilePreview"] = json!(prev);
            }
            if let Some(dur) = turn_duration_ms {
                item["turnDurationMs"] = json!(dur);
            }
            if is_error
                && let Some(err) = turn_error.as_deref()
                && !notification_text(masks, err, false, false).is_empty()
            {
                item["error"] = json!(err);
            }

            self.queue_apple_if_enabled(
                &format!("{key}:{phase}:{ended_at}"),
                crate::domains::sync_push::Audience::Cli,
                at,
            )
            .await?;
            out.push(item);
        }

        if !out.is_empty() {
            self.notify_push_activity();
        }
        Ok(out)
    }
}
