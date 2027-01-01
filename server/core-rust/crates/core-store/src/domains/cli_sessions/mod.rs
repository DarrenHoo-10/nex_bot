use crate::postgres::{PgTx, PgWrite, db_error};
use core_domain::{
    CoreError, Result,
    domains::{cli_sessions::*, sync_push::now_ms},
    legacy_crypto::WorkspaceCipher,
};
use serde_json::{Value, json};
mod approval;
mod attention;
pub use attention::*;
mod auto_context;
pub use auto_context::{
    AutoContextSession, ClaimAutoContext, FirstSendPrefix, QueueAutoContextCandidate,
    QueueAutoContextPeek,
};
mod history;
pub use history::PreparedHistory;
use uuid::Uuid;

fn device_busy() -> CoreError {
    CoreError::Cli {
        code: core_wire::public::CliErrorCode::Busy,
        message: "".into(),
    }
}

fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str().ok_or(CoreError::Invalid)
}
fn list<'a>(v: &'a Value, k: &str, max: usize) -> Result<&'a Vec<Value>> {
    v[k].as_array()
        .filter(|l| l.len() <= max)
        .ok_or(CoreError::Invalid)
}
fn counter(v: &Value) -> Result<i64> {
    v.as_i64()
        .filter(|n| (0..=9007199254740991).contains(n))
        .ok_or(CoreError::Invalid)
}
fn json_text(v: &Value, k: &str) -> Option<String> {
    match v.get(k) {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(other) => Some(other.to_string()),
    }
}

mod directory;
pub use directory::PreparedDirectory;

const UNKNOWN_PAGE: &str = "SELECT created_at,id FROM app.cli_agent_ops WHERE wid=app.current_wid() AND device_id=$1 AND status='unknown' AND (created_at,id)>($2,$3) ORDER BY created_at,id LIMIT 51";

const HISTORY_PAGE: &str = "SELECT body,epoch FROM app.cli_agent_items
 WHERE wid=app.current_wid() AND session_key=$1 AND ($2::text IS NULL OR (seq,ts,legacy_seq)<
 (SELECT seq,ts,legacy_seq FROM app.cli_agent_items WHERE wid=app.current_wid() AND session_key=$1 AND item_id=$2))
 ORDER BY seq DESC,ts DESC,legacy_seq DESC LIMIT 41";

/// A damaged launch is never equivalent to an external, unrecorded session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum CliSessionPermission {
    #[default]
    Unrecorded,
    Recorded(String),
    Recovered(String),
    Unknown,
}

impl CliSessionPermission {
    pub fn inherited(&self) -> Result<Option<&str>> {
        match self {
            Self::Unrecorded => Ok(None),
            Self::Recorded(mode) => Ok(Some(mode)),
            Self::Recovered(mode) if matches!(mode.as_str(), "readonly" | "plan") => Ok(Some(mode)),
            Self::Recovered(_) | Self::Unknown => Err(CoreError::Cli {
                code: core_wire::public::CliErrorCode::Invalid,
                message: "无法确认会话权限，请重新选择权限模式".into(),
            }),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CliSessionSettings {
    pub permissions: CliSessionPermission,
    pub effort: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CliSessionMatterRow {
    pub document_id: String,
    pub title: String,
    pub conclusion: String,
    pub open: String,
    pub updated_at: i64,
    pub turns_json: String,
    pub source_json: String,
    pub project_key: String,
    pub book_title: String,
}

#[derive(Debug, Clone, Default)]
pub struct CliSessionProjectContext {
    pub repo_roots: Vec<(String, String, String)>,
    pub aliases: Vec<(String, String)>,
    pub books: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct CliSessionMeta {
    pub engine: String,
    pub state: String,
    pub live_in: Option<String>,
    pub config_dir: String,
    pub permissions: CliSessionPermission,
    pub effort: Option<String>,
}

pub fn normalize_permission_mode(raw: &str) -> Option<&'static str> {
    match raw {
        "auto" | "ask" => Some("ask"),
        "full" => Some("full"),
        "readonly" => Some("readonly"),
        "edits" => Some("edits"),
        "plan" => Some("plan"),
        _ => None,
    }
}

impl<M> PgTx<M> {
    pub async fn cli_unknown(
        &mut self,
        device: &str,
        round: &sync::Round,
    ) -> Result<Vec<(i64, String)>> {
        if round.id.is_none() {
            return sqlx::query_as("SELECT created_at,id FROM app.cli_agent_ops WHERE wid=app.current_wid() AND device_id=$1 AND status='unknown' ORDER BY created_at DESC,legacy_seq DESC LIMIT 50").bind(device).fetch_all(self.connection()).await.map_err(db_error);
        }
        let (ts, id) = round.cursor.clone().unwrap_or((i64::MIN, String::new()));
        sqlx::query_as(UNKNOWN_PAGE)
            .bind(device)
            .bind(ts)
            .bind(id)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)
    }
    /// Batch-loads the latest encrypted turn digest plus the latest completed (`outcome='end'`)
    /// turn digest per session (at most 2 rows per session, newest-first) using `cli_turn_time`.
    pub async fn cli_latest_turn_digests(
        &mut self,
        keys: &[String],
    ) -> Result<Vec<(String, String)>> {
        if keys.is_empty() {
            return Ok(vec![]);
        }
        sqlx::query_as(
            "SELECT t.session_key, t.digest_json
             FROM (
               SELECT k.session_key, d.digest_json, d.started_at, d.legacy_seq
               FROM UNNEST($1::text[]) AS k(session_key)
               CROSS JOIN LATERAL (
                 SELECT digest_json, started_at, legacy_seq
                 FROM app.cli_agent_turns
                 WHERE wid=app.current_wid() AND session_key=k.session_key
                 ORDER BY started_at DESC, legacy_seq DESC
                 LIMIT 1
               ) d
               UNION
               SELECT k.session_key, d.digest_json, d.started_at, d.legacy_seq
               FROM UNNEST($1::text[]) AS k(session_key)
               CROSS JOIN LATERAL (
                 SELECT digest_json, started_at, legacy_seq
                 FROM app.cli_agent_turns
                 WHERE wid=app.current_wid() AND session_key=k.session_key AND outcome='end'
                 ORDER BY started_at DESC, legacy_seq DESC
                 LIMIT 1
               ) d
             ) t
             ORDER BY t.session_key, t.started_at DESC, t.legacy_seq DESC",
        )
        .bind(keys)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)
    }
    /// Batch-filters out group-chat sessions and their dispatched team worker sessions
    /// (matching TS `group_cli_scope`). Always runs fresh against PostgreSQL so group
    /// isolation is never served from stale cache.
    pub async fn cli_allowed_enrichment_keys(&mut self, keys: &[String]) -> Result<Vec<String>> {
        if keys.is_empty() {
            return Ok(vec![]);
        }
        sqlx::query_scalar(
            "SELECT t.k
             FROM UNNEST($1::text[]) AS t(k)
             WHERE NOT EXISTS (
               SELECT 1 FROM app.group_cli_sessions g
               WHERE g.wid=app.current_wid()
                 AND g.session_key=t.k
             )
               AND NOT EXISTS (
               SELECT 1 FROM app.cli_team_workers w
               JOIN app.cli_team_runs r ON r.wid=w.wid AND r.id=w.run_id
               JOIN app.group_cli_sessions g ON g.wid=r.wid AND g.session_key=r.lead_key
               WHERE w.wid=app.current_wid()
                 AND w.session_key=t.k
             )
               AND NOT EXISTS (
               SELECT 1 FROM app.group_cli_sessions g
               JOIN app.cli_team_runs r ON r.wid=g.wid AND r.lead_key=g.session_key
               JOIN app.cli_team_workers w ON w.wid=r.wid AND w.run_id=r.id
               JOIN app.cli_team_dispatches d ON d.wid=w.wid AND d.worker_id=w.id
               JOIN app.cli_agent_ops op ON op.wid=d.wid AND op.id=d.start_op_id
               WHERE g.wid=app.current_wid()
                 AND op.status='succeeded'
                 AND op.session_key=t.k
             )",
        )
        .bind(keys)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)
    }
    /// Loads visible workspace matter pages for `owner` using `domains::memory::DOCUMENT_VISIBLE`
    /// so deleted/blocked/pending-review/private sources are never exposed to sidebar titles or briefs.
    pub async fn cli_visible_matter_rows(
        &mut self,
        owner: &str,
    ) -> Result<Vec<CliSessionMatterRow>> {
        let query = format!(
            "SELECT d.id, d.title, coalesce(d.summary, ''), p.open,
                    GREATEST(d.updated_at, p.updated_at) AS updated_at,
                    p.turns_json, d.source_json,
                    coalesce(p.project_key, ''), coalesce(k.title, '')
             FROM app.matter_pages p
             JOIN app.memory_documents d ON d.wid=p.wid AND d.id=p.document_id
             LEFT JOIN app.kb_books k ON k.wid=d.wid AND k.id=d.book_id
             WHERE p.wid=app.current_wid()
               AND d.scope='workspace'
               AND coalesce(d.page_slug,'')<>'index'
               AND d.id NOT LIKE 'nexagent-%'
               AND coalesce(d.source_json::jsonb->>'generatedBy','')<>'nexagent-decisions'
               AND coalesce(d.source_json::jsonb->>'origin','')<>'nexagent-decisions'
               AND (d.book_id IS NULL OR (k.owner_user_id=$1 AND k.scope='workspace' AND k.workspace_id='personal' AND k.status='active'))
               AND {}
             ORDER BY GREATEST(d.updated_at, p.updated_at) DESC
             LIMIT 500",
            crate::domains::memory::DOCUMENT_VISIBLE
        );
        let rows: Vec<(
            String,
            String,
            String,
            String,
            i64,
            String,
            String,
            String,
            String,
        )> = sqlx::query_as(&query)
            .bind(owner)
            .bind(false)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        Ok(rows
            .into_iter()
            .map(
                |(
                    document_id,
                    title,
                    conclusion,
                    open,
                    updated_at,
                    turns_json,
                    source_json,
                    project_key,
                    book_title,
                )| {
                    CliSessionMatterRow {
                        document_id,
                        title,
                        conclusion,
                        open,
                        updated_at,
                        turns_json,
                        source_json,
                        project_key,
                        book_title,
                    }
                },
            )
            .collect())
    }
    /// Batch-loads visible workspace matter pages and filters out group-chat sessions
    /// and their dispatched team worker sessions (matching TS `group_cli_scope`).
    /// Reuses `domains::memory::DOCUMENT_VISIBLE` so deleted/blocked/pending-review/private
    /// sources are never exposed to sidebar titles or briefs.
    pub async fn cli_visible_session_matters(
        &mut self,
        owner: &str,
        keys: &[String],
    ) -> Result<(Vec<String>, Vec<CliSessionMatterRow>)> {
        let allowed_keys = self.cli_allowed_enrichment_keys(keys).await?;
        if allowed_keys.is_empty() {
            return Ok((vec![], vec![]));
        }
        let matters = self.cli_visible_matter_rows(owner).await?;
        Ok((allowed_keys, matters))
    }
    /// Batch-loads existing repo roots, `matter_aliases`, and active workspace KB book names
    /// for sidebar `projectName` resolution without adding tables or columns.
    pub async fn cli_project_context(&mut self, owner: &str) -> Result<CliSessionProjectContext> {
        let repo_roots: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT device_id, cwd, repo_root
             FROM app.cli_agent_sessions
             WHERE wid=app.current_wid()
               AND repo_root IS NOT NULL
               AND repo_root <> ''
             ORDER BY last_activity_at DESC
             LIMIT 5000",
        )
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let aliases: Vec<(String, String)> = sqlx::query_as(
            "SELECT project_key, target
             FROM app.matter_aliases
             WHERE wid=app.current_wid()",
        )
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let books: Vec<(String, String)> = sqlx::query_as(
            "SELECT project_key, title
             FROM app.kb_books
             WHERE wid=app.current_wid()
               AND owner_user_id=$1
               AND scope='workspace'
               AND workspace_id='personal'
               AND status='active'
               AND project_key IS NOT NULL
               AND project_key <> ''
             ORDER BY created_at ASC, id ASC",
        )
        .bind(owner)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        Ok(CliSessionProjectContext {
            repo_roots,
            aliases,
            books,
        })
    }
    pub async fn cli_page(
        &mut self,
        key: &str,
        before: Option<&str>,
        compact: bool,
        cipher: &WorkspaceCipher,
    ) -> Result<Value> {
        if compact {
            let rows:Vec<(String,i64,String)>=sqlx::query_as("WITH turns AS (
 SELECT turn_id,max(seq) a,max(ts) b,max(legacy_seq) c FROM app.cli_current_conversation
 WHERE wid=app.current_wid() AND session_key=$1 GROUP BY turn_id),
 page AS (SELECT * FROM turns WHERE $2::text IS NULL OR (a,b,c)<(SELECT a,b,c FROM turns WHERE turn_id=$2)
 ORDER BY a DESC,b DESC,c DESC LIMIT 21)
 SELECT i.body,i.epoch,i.turn_id FROM page p JOIN app.cli_current_conversation i ON i.wid=app.current_wid() AND i.session_key=$1 AND i.turn_id=p.turn_id
 ORDER BY p.a DESC,p.b DESC,p.c DESC,i.seq DESC,i.ts DESC,i.legacy_seq DESC LIMIT 20001")
 .bind(key).bind(before).fetch_all(self.connection()).await.map_err(db_error)?;
            let mut items = vec![];
            let mut last = None;
            let mut count = 0;
            let mut more = false;
            let mut epoch = None;
            let mut turn_start = 0;
            for (body, e, id) in rows {
                if last.as_ref() != Some(&id) {
                    count += 1;
                    if count > 20 {
                        more = true;
                        break;
                    }
                    last = Some(id);
                    turn_start = items.len();
                }
                items.push(cipher.decrypt_json::<Value>(&body)?);
                if items.len() > 20000 {
                    if turn_start == 0 {
                        return Err(CoreError::TooLarge);
                    }
                    items.truncate(turn_start);
                    last = items
                        .last()
                        .and_then(|v| v["turnId"].as_str().map(str::to_owned));
                    more = true;
                    break;
                }
                epoch = Some(e);
            }
            items.reverse();
            let mut v = json!({"items":items,"more":more,"view":"conversation"});
            if let Some(e) = epoch {
                v["epoch"] = json!(e);
            }
            if more {
                v["nextBefore"] = json!(last)
            }
            return Ok(v);
        }
        let rows: Vec<(String, i64)> = sqlx::query_as(HISTORY_PAGE)
            .bind(key)
            .bind(before)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        let mut v = json!({"items":rows.iter().take(40).rev().map(|r|cipher.decrypt_json::<Value>(&r.0)).collect::<Result<Vec<_>>>()?,"more":rows.len()>40});
        if let Some((_, e)) = rows.first() {
            v["epoch"] = json!(e)
        }
        Ok(v)
    }
}

impl PgWrite {
    // D04 installs this generation before the CLI hello. Lock the same row
    // as attach_device so an old lane cannot commit behind a replacement.
    pub async fn cli_pin_device(&mut self, device: &str, socket: Uuid) -> Result<bool> {
        Ok(sqlx::query(
            "SELECT 1 FROM app.devices WHERE wid=app.current_wid()
            AND id=$1 AND status='bound' AND connection=$2 FOR SHARE",
        )
        .bind(device)
        .bind(socket)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .is_some())
    }
    pub async fn cli_link(&mut self, device: &str, socket: Uuid) -> Result<()> {
        if !self.cli_pin_device(device, socket).await? {
            return Err(CoreError::Busy);
        }
        self.notify_on_commit(crate::postgres::topics::CLI_QUEUE);
        sqlx::query("INSERT INTO app.cli_links(wid,device_id,socket) VALUES(app.current_wid(),$1,$2) ON CONFLICT(wid,device_id) DO UPDATE SET socket=excluded.socket")
 .bind(device).bind(socket).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("DELETE FROM app.cli_turn_wait WHERE wid=app.current_wid() AND split_part(session_key,':',1)=$1 AND socket<>$2").bind(device).bind(socket).execute(self.connection()).await.map_err(db_error)?;
        let lost:Vec<(String,Option<String>)>=sqlx::query_as("UPDATE app.cli_agent_ops SET status='unknown',finished_at=$2
            WHERE wid=app.current_wid() AND device_id=$1 AND status='sent' RETURNING id,session_key")
            .bind(device).bind(now_ms()).fetch_all(self.connection()).await.map_err(db_error)?;
        for (id, key) in lost {
            self.cli_mark_uncertain(&id, None).await?;
            self.cli_unstop_empty(key.as_deref()).await?;
        }
        Ok(())
    }
    /// Hold this device and link stable while accepting work for its socket.
    pub async fn cli_connected(&mut self, device: &str, socket: Uuid) -> Result<()> {
        if !self.cli_pin_device(device, socket).await? {
            return Err(CoreError::Busy);
        }
        sqlx::query("SELECT 1 FROM app.cli_links WHERE wid=app.current_wid() AND device_id=$1 AND socket=$2 FOR SHARE")
 .bind(device).bind(socket).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::Busy)?;
        Ok(())
    }
    pub async fn cli_missing(&mut self, device: &str, missing: &[(String, String)]) -> Result<()> {
        if missing.is_empty() {
            return Ok(());
        }
        // Match successive reports: the first unknown result pauses a claimed
        // entry. The operation retains the most recent diagnostic.
        let mut reports = std::collections::BTreeMap::new();
        for (id, reason) in missing {
            reports
                .entry(id.as_str())
                .or_insert((reason.as_str(), reason.as_str()))
                .1 = reason.as_str();
        }
        let ids = reports.keys().copied().collect::<Vec<_>>();
        let last = reports.values().map(|(_, r)| *r).collect::<Vec<_>>();
        let local = last
            .iter()
            .map(|r| *r == "missing_local_record")
            .collect::<Vec<_>>();
        let changed:Vec<String>=sqlx::query_scalar(
            "UPDATE app.cli_agent_ops o SET error_code=m.reason,missing_socket=l.socket
             FROM unnest($2::text[],$3::text[],$4::boolean[]) AS m(id,reason,local_missing)
             LEFT JOIN app.cli_links l ON m.local_missing AND l.wid=app.current_wid() AND l.device_id=$1
             WHERE o.wid=app.current_wid() AND o.device_id=$1 AND o.id=m.id AND o.status='unknown'
             RETURNING o.id")
             .bind(device).bind(ids).bind(last).bind(local).fetch_all(self.connection()).await.map_err(db_error)?;
        if changed.is_empty() {
            return Ok(());
        }
        let first = changed
            .iter()
            .map(|id| reports[id.as_str()].0)
            .collect::<Vec<_>>();
        let now = now_ms();
        let boards:Vec<String>=sqlx::query_scalar(
            "UPDATE app.cli_agent_outbox q SET status='uncertain',error_code=m.reason,version=version+1,updated_at=$3
             FROM unnest($1::text[],$2::text[]) AS m(id,reason)
             WHERE q.wid=app.current_wid() AND q.op_id=m.id AND q.status='claimed' RETURNING q.workbench_id")
             .bind(&changed).bind(first).bind(now).fetch_all(self.connection()).await.map_err(db_error)?;
        if !boards.is_empty() {
            sqlx::query("UPDATE app.cli_agent_queue_state q SET paused=1,pause_reason='uncertain',updated_at=$2
                WHERE q.wid=app.current_wid() AND q.workbench_id=ANY($1) AND q.paused=0
                AND coalesce(q.pause_reason,'') NOT IN ('stopped','switching','uncertain_retained','uncertain')
                AND EXISTS(SELECT FROM app.cli_agent_outbox o WHERE o.wid=q.wid AND o.workbench_id=q.workbench_id AND o.status='pending')")
                .bind(boards).bind(now).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(())
    }
}
mod environment;
mod handoff;
mod messages;
mod nex;
pub use nex::{NexApproval, NexSession, SESSION_MESSAGE_TOOL};
mod change_recovery;
mod lifecycle;
mod ops;
mod overview;
pub use overview::*;
mod recovery;
mod registration;
pub use registration::{
    DeviceReply, RecordedReply, ResolvedRequest, StoppedAbandoned, TeamReceipts, TeamWake,
};
mod organizer;
mod steering;
mod teams;
mod turns;
pub use ops::*;
pub use organizer::OrganizerTurns;
mod queue;
pub use queue::*;
mod bridge_images;
mod events;
mod media;
pub use media::*;
mod notes;
mod settings;
mod settings_lookup;
pub use settings::scope;
mod tasks;
mod timeline;
pub use tasks::*;
mod pastes;
mod proofs;
pub use pastes::paste_layout;

#[cfg(all(test, feature = "test-support"))]
mod mobile_notify_tests;
#[cfg(all(test, feature = "test-support"))]
mod permission_lookup_tests;
#[cfg(all(test, feature = "test-support"))]
mod postgres_tests;
