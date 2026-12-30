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

struct DirectoryUpsert {
    key: String,
    engine: String,
    native_id: String,
    config_dir: String,
    cwd: String,
    title: String,
    git_branch: Option<String>,
    state: String,
    waiting_for: Option<String>,
    live_in: Option<String>,
    terminal: Option<String>,
    model: Option<String>,
    cli_version: Option<String>,
    last_activity_at: i64,
    account_id: Option<String>,
    created_at: Option<i64>,
    repo_root: Option<String>,
    derived: bool,
}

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
        self.lock_workflow().await?;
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
    /// Pin the device and link only. Queue and operation writers must
    /// acquire the workflow lock before taking these shared row locks.
    pub async fn cli_connected(&mut self, device: &str, socket: Uuid) -> Result<()> {
        if !self.cli_pin_device(device, socket).await? {
            return Err(CoreError::Busy);
        }
        sqlx::query("SELECT 1 FROM app.cli_links WHERE wid=app.current_wid() AND device_id=$1 AND socket=$2 FOR SHARE")
 .bind(device).bind(socket).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::Busy)?;
        Ok(())
    }
    pub async fn cli_missing(&mut self, device: &str, missing: &[(String, String)]) -> Result<()> {
        for (id, reason) in missing {
            // missing_local_record is a negative lookup, not proof that no
            // side effect occurred. Keep the anti-replay record for late replies.
            let updated=sqlx::query("UPDATE app.cli_agent_ops SET error_code=$3,
                missing_socket=CASE WHEN $3='missing_local_record' THEN
                    (SELECT socket FROM app.cli_links WHERE wid=app.current_wid() AND device_id=$1) END
                WHERE wid=app.current_wid() AND device_id=$1 AND id=$2 AND status='unknown'")
                .bind(device).bind(id).bind(reason).execute(self.connection()).await.map_err(db_error)?;
            if updated.rows_affected() == 1 {
                self.cli_mark_uncertain(id, Some(reason)).await?;
            }
        }
        Ok(())
    }
    pub async fn cli_directory(&mut self, device: &str, v: &Value) -> Result<Vec<String>> {
        self.lock_workflow().await?;
        let now = now_ms();
        let full = v["full"].as_bool().ok_or(CoreError::Invalid)?;
        let mut removes = vec![];
        for r in list(v, "removes", 1000)? {
            let r = r
                .as_str()
                .filter(|s| session_ref(s).is_some())
                .ok_or(CoreError::Invalid)?;
            removes.push(format!("{device}:{r}"))
        }
        let upserts = list(v, "upserts", 1000)?;
        let mut rows: Vec<DirectoryUpsert> = Vec::with_capacity(upserts.len());
        let mut by_key: std::collections::HashMap<String, usize> =
            std::collections::HashMap::with_capacity(upserts.len());
        for s in upserts {
            let engine = field(s, "engine")?;
            let id = field(s, "nativeId")?;
            let key = format!("{device}:{engine}:{id}");
            let state = field(s, "state")?;
            if session_key(&key).is_none()
                || (!s["liveIn"].is_null()
                    && !matches!(
                        s["liveIn"].as_str(),
                        Some("nexbot" | "terminal" | "desktop" | "background")
                    ))
                || !matches!(state, "running" | "waiting" | "idle" | "stopped")
            {
                return Err(CoreError::Invalid);
            }
            for (k, n) in [("title", 300), ("cwd", 4096), ("configDir", 4096)] {
                if field(s, k)?.encode_utf16().count() > n {
                    return Err(CoreError::Invalid);
                }
            }
            let ts = counter(&s["lastActivityAt"])?;
            let created = s
                .get("createdAt")
                .filter(|v| !v.is_null())
                .map(counter)
                .transpose()?;
            let row = DirectoryUpsert {
                key,
                engine: engine.to_owned(),
                native_id: id.to_owned(),
                config_dir: field(s, "configDir")?.to_owned(),
                cwd: field(s, "cwd")?.to_owned(),
                title: field(s, "title")?.to_owned(),
                git_branch: json_text(s, "gitBranch"),
                state: state.to_owned(),
                waiting_for: json_text(s, "waitingFor"),
                live_in: json_text(s, "liveIn"),
                terminal: json_text(s, "terminal"),
                model: json_text(s, "model"),
                cli_version: json_text(s, "cliVersion"),
                last_activity_at: ts,
                account_id: json_text(s, "accountId"),
                created_at: created,
                repo_root: json_text(s, "repoRoot").filter(|r| !r.is_empty()),
                derived: s.get("forkOf").is_some_and(|v| !v.is_null())
                    || s.get("sideOf").is_some_and(|v| !v.is_null()),
            };
            if let Some(&idx) = by_key.get(&row.key) {
                let existing = &mut rows[idx];
                existing.derived |= row.derived;
                existing.config_dir = row.config_dir;
                let same_cwd = existing.cwd == row.cwd;
                existing.cwd = row.cwd;
                existing.repo_root = row
                    .repo_root
                    .or_else(|| same_cwd.then(|| existing.repo_root.take()).flatten());
                existing.title = row.title;
                existing.git_branch = row.git_branch;
                existing.state = row.state;
                existing.waiting_for = row.waiting_for;
                existing.live_in = row.live_in;
                existing.terminal = row.terminal;
                existing.model = row.model;
                existing.cli_version = row.cli_version;
                existing.last_activity_at = row.last_activity_at;
                existing.created_at = row.created_at.or(existing.created_at);
                existing.account_id = row.account_id.or_else(|| existing.account_id.take());
            } else {
                by_key.insert(row.key.clone(), rows.len());
                rows.push(row);
            }
        }
        let keys: Vec<String> = if rows.is_empty() {
            vec![]
        } else {
            let n = rows.len();
            let mut u_key = Vec::with_capacity(n);
            let mut u_engine = Vec::with_capacity(n);
            let mut u_native_id = Vec::with_capacity(n);
            let mut u_config_dir = Vec::with_capacity(n);
            let mut u_cwd = Vec::with_capacity(n);
            let mut u_title = Vec::with_capacity(n);
            let mut u_git_branch = Vec::with_capacity(n);
            let mut u_state = Vec::with_capacity(n);
            let mut u_waiting_for = Vec::with_capacity(n);
            let mut u_live_in = Vec::with_capacity(n);
            let mut u_terminal = Vec::with_capacity(n);
            let mut u_model = Vec::with_capacity(n);
            let mut u_cli_version = Vec::with_capacity(n);
            let mut u_last_activity_at = Vec::with_capacity(n);
            let mut u_account_id = Vec::with_capacity(n);
            let mut u_created_at = Vec::with_capacity(n);
            let mut u_repo_root = Vec::with_capacity(n);
            let mut u_derived = Vec::with_capacity(n);
            for r in rows {
                u_key.push(r.key);
                u_engine.push(r.engine);
                u_native_id.push(r.native_id);
                u_config_dir.push(r.config_dir);
                u_cwd.push(r.cwd);
                u_title.push(r.title);
                u_git_branch.push(r.git_branch);
                u_state.push(r.state);
                u_waiting_for.push(r.waiting_for);
                u_live_in.push(r.live_in);
                u_terminal.push(r.terminal);
                u_model.push(r.model);
                u_cli_version.push(r.cli_version);
                u_last_activity_at.push(r.last_activity_at);
                u_account_id.push(r.account_id);
                u_created_at.push(r.created_at);
                u_repo_root.push(r.repo_root);
                u_derived.push(r.derived);
            }
            sqlx::query_scalar(
                "WITH deleted_keys AS (
  SELECT w.session_key AS key
  FROM app.cli_agent_workbench w
  WHERE w.wid=app.current_wid() AND w.deleted_at IS NOT NULL AND w.session_key IS NOT NULL
  UNION
  SELECT seg.session_key AS key
  FROM app.cli_agent_workbench w
  JOIN app.cli_agent_workbench_segments seg ON seg.wid=w.wid AND seg.workbench_id=w.id
  WHERE w.wid=app.current_wid() AND w.deleted_at IS NOT NULL
)
INSERT INTO app.cli_agent_sessions AS old
 (wid,key,device_id,engine,native_id,config_dir,cwd,title,git_branch,state,waiting_for,live_in,terminal,model,cli_version,last_activity_at,first_seen_at,updated_at,account_id,created_at,repo_root,derived)
 SELECT app.current_wid(),u.key,$1,u.engine,u.native_id,u.config_dir,u.cwd,u.title,u.git_branch,u.state,u.waiting_for,u.live_in,u.terminal,u.model,u.cli_version,u.last_activity_at,$2,$2,u.account_id,u.created_at,u.repo_root,u.derived
 FROM UNNEST($3::text[],$4::text[],$5::text[],$6::text[],$7::text[],$8::text[],$9::text[],$10::text[],$11::text[],$12::text[],$13::text[],$14::text[],$15::text[],$16::bigint[],$17::text[],$18::bigint[],$19::text[],$20::boolean[])
   AS u(key,engine,native_id,config_dir,cwd,title,git_branch,state,waiting_for,live_in,terminal,model,cli_version,last_activity_at,account_id,created_at,repo_root,derived)
 WHERE NOT EXISTS(SELECT 1 FROM deleted_keys dk WHERE dk.key=u.key)
 ON CONFLICT(wid,key) DO UPDATE SET derived=old.derived OR excluded.derived,config_dir=excluded.config_dir,cwd=excluded.cwd,repo_root=coalesce(excluded.repo_root,CASE WHEN old.cwd=excluded.cwd THEN old.repo_root END),title=excluded.title,git_branch=excluded.git_branch,state=excluded.state,waiting_for=excluded.waiting_for,live_in=excluded.live_in,terminal=excluded.terminal,model=excluded.model,cli_version=excluded.cli_version,last_activity_at=excluded.last_activity_at,updated_at=excluded.updated_at,created_at=coalesce(excluded.created_at,old.created_at),account_id=coalesce(excluded.account_id,old.account_id)
 RETURNING key",
            )
            .bind(device)
            .bind(now)
            .bind(u_key)
            .bind(u_engine)
            .bind(u_native_id)
            .bind(u_config_dir)
            .bind(u_cwd)
            .bind(u_title)
            .bind(u_git_branch)
            .bind(u_state)
            .bind(u_waiting_for)
            .bind(u_live_in)
            .bind(u_terminal)
            .bind(u_model)
            .bind(u_cli_version)
            .bind(u_last_activity_at)
            .bind(u_account_id)
            .bind(u_created_at)
            .bind(u_repo_root)
            .bind(u_derived)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?
        };
        // An idle heartbeat immediately after started=true can precede the
        // running delta. Only an observed active -> idle edge ends that wait.
        sqlx::query(
            "DELETE FROM app.cli_turn_wait t USING app.cli_agent_sessions s
        WHERE t.wid=app.current_wid() AND t.wid=s.wid AND t.session_key=s.key
          AND s.key=ANY($1) AND s.state='idle'
          AND EXISTS(SELECT FROM app.cli_agent_spans a WHERE a.wid=s.wid AND a.session_key=s.key
                     AND a.ended_at IS NULL AND a.state IN ('running','waiting'))",
        )
        .bind(&keys)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        sqlx::query("UPDATE app.cli_agent_spans a SET ended_at=$2 FROM app.cli_agent_sessions s WHERE a.wid=app.current_wid() AND s.wid=a.wid AND s.key=a.session_key AND s.device_id=$1 AND a.ended_at IS NULL AND a.state<>s.state")
 .bind(device).bind(now).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("INSERT INTO app.cli_agent_spans(wid,session_key,state,started_at) SELECT wid,key,state,$2 FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=ANY($1) AND state IN ('running','waiting') AND NOT EXISTS(SELECT FROM app.cli_agent_spans WHERE wid=app.current_wid() AND session_key=key AND ended_at IS NULL) ON CONFLICT DO NOTHING")
 .bind(&keys).bind(now).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query_scalar("DELETE FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND device_id=$1 AND (($2 AND NOT key=ANY($3)) OR key=ANY($4)) RETURNING key")
 .bind(device).bind(full).bind(keys).bind(removes).fetch_all(self.connection()).await.map_err(db_error)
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
