use crate::postgres::{PgTx, PgWrite, db_error};
use core_domain::{
    CoreError, Result,
    domains::{cli_sessions::*, sync_push::now_ms},
    legacy_crypto::WorkspaceCipher,
};
use serde_json::{Value, json};
mod approval;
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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CliSessionSettings {
    pub permissions: Option<String>,
    pub effort: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CliSessionMeta {
    pub engine: String,
    pub state: String,
    pub live_in: Option<String>,
    pub config_dir: String,
    pub permissions: Option<String>,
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
    pub async fn cli_session_settings(&mut self, key: &str) -> Result<CliSessionSettings> {
        let permissions: Option<String> = sqlx::query_scalar(
            "SELECT CASE args_json::jsonb->>'permissions'
                WHEN 'auto' THEN 'ask'
                ELSE args_json::jsonb->>'permissions'
             END
             FROM app.cli_agent_ops
             WHERE wid=app.current_wid() AND session_key=$1 AND status='succeeded'
               AND op IN ('start','continue')
               AND args_json::jsonb->>'permissions' IN ('auto','ask','full','readonly','edits','plan')
             ORDER BY coalesce(finished_at, created_at) DESC, legacy_seq DESC
             LIMIT 1",
        )
        .bind(key)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let effort: Option<String> = sqlx::query_scalar(
            "SELECT CASE op
                WHEN 'send' THEN args_json::jsonb->'claudeSettings'->>'effort'
                ELSE args_json::jsonb->>'effort'
             END
             FROM app.cli_agent_ops
             WHERE wid=app.current_wid() AND session_key=$1 AND status='succeeded'
               AND (
                 (op IN ('start','continue') AND NULLIF(args_json::jsonb->>'effort', '') IS NOT NULL)
                 OR (op='send' AND NULLIF(args_json::jsonb->'claudeSettings'->>'effort', '') IS NOT NULL)
               )
             ORDER BY coalesce(finished_at, created_at) DESC, legacy_seq DESC
             LIMIT 1",
        )
        .bind(key)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        Ok(CliSessionSettings {
            permissions,
            effort,
        })
    }

    pub async fn cli_session_meta(&mut self, key: &str) -> Result<Option<CliSessionMeta>> {
        let row: Option<(String, String, Option<String>, String)> = sqlx::query_as(
            "SELECT engine, state, live_in, config_dir
             FROM app.cli_agent_sessions
             WHERE wid=app.current_wid() AND key=$1",
        )
        .bind(key)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some((engine, state, live_in, config_dir)) = row else {
            return Ok(None);
        };
        let settings = self.cli_session_settings(key).await?;
        Ok(Some(CliSessionMeta {
            engine,
            state,
            live_in,
            config_dir,
            permissions: settings.permissions,
            effort: settings.effort,
        }))
    }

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
    pub async fn cli_list(&mut self, key: Option<&str>) -> Result<Vec<Value>> {
        sqlx::query_scalar("WITH perms AS (
 SELECT DISTINCT ON (session_key) session_key,
  CASE args_json::jsonb->>'permissions' WHEN 'auto' THEN 'ask' ELSE args_json::jsonb->>'permissions' END AS permissions
 FROM app.cli_agent_ops
 WHERE wid=app.current_wid() AND status='succeeded' AND session_key IS NOT NULL
  AND ($1::text IS NULL OR session_key=$1)
  AND op IN ('start','continue')
  AND args_json::jsonb->>'permissions' IN ('auto','ask','full','readonly','edits','plan')
 ORDER BY session_key, coalesce(finished_at, created_at) DESC, legacy_seq DESC
),
efforts AS (
 SELECT DISTINCT ON (session_key) session_key,
  CASE op WHEN 'send' THEN args_json::jsonb->'claudeSettings'->>'effort' ELSE args_json::jsonb->>'effort' END AS effort
 FROM app.cli_agent_ops
 WHERE wid=app.current_wid() AND status='succeeded' AND session_key IS NOT NULL
  AND ($1::text IS NULL OR session_key=$1)
  AND (
   (op IN ('start','continue') AND NULLIF(args_json::jsonb->>'effort', '') IS NOT NULL)
   OR (op='send' AND NULLIF(args_json::jsonb->'claudeSettings'->>'effort', '') IS NOT NULL)
  )
 ORDER BY session_key, coalesce(finished_at, created_at) DESC, legacy_seq DESC
)
SELECT jsonb_strip_nulls(jsonb_build_object(
 'key',s.key,'deviceId',s.device_id,'engine',s.engine,'nativeId',s.native_id,'configDir',s.config_dir,'cwd',s.cwd,'title',s.title,'gitBranch',s.git_branch,'state',s.state,'waitingFor',s.waiting_for,'liveIn',s.live_in,'terminal',s.terminal,'model',s.model,'cliVersion',s.cli_version,'lastActivityAt',s.last_activity_at,'hidden',s.hidden=1,'createdAt',coalesce(s.created_at,s.first_seen_at),'sortOrder',s.sort_order,'accountId',s.account_id,'repoRoot',s.repo_root,'permissions',p.permissions,'effort',e.effort))
 FROM app.cli_agent_sessions s
 LEFT JOIN perms p ON p.session_key=s.key
 LEFT JOIN efforts e ON e.session_key=s.key
 WHERE s.wid=app.current_wid() AND ($1::text IS NULL OR s.key=$1)
 ORDER BY s.last_activity_at DESC,s.key LIMIT 5000")
 .bind(key).fetch_all(self.connection()).await.map_err(db_error)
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
mod nex;
pub use nex::{NexApproval, NexSession};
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
pub use settings::scope;
mod tasks;
mod timeline;
pub use tasks::*;
mod pastes;
mod proofs;
pub use pastes::paste_layout;

#[cfg(all(test, feature = "test-support"))]
mod postgres_tests;
