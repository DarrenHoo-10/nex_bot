//! Parse the frame, validate all keys and fold duplicates before opening
//! the directory transaction. No visible state is derived from this input
//! until we pin the device generation and its current link.
use super::*;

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

pub struct PreparedDirectory {
    device: String,
    full: bool,
    removes: Vec<String>,
    rows: Vec<DirectoryUpsert>,
}

impl PreparedDirectory {
    pub fn parse(device: &str, v: &Value) -> Result<Self> {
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
        Ok(Self {
            device: device.to_owned(),
            full,
            removes,
            rows,
        })
    }
}

impl PgWrite {
    /// Live ingress. Full frames also reconcile team approvals in this
    /// transaction. The caller publishes the new sequence only after commit.
    pub async fn apply_directory_frame(
        &mut self,
        frame: PreparedDirectory,
        socket: Uuid,
        workspace: &str,
        owner: &str,
    ) -> Result<Vec<String>> {
        // Full replacements and explicit removals prune sessions and reconcile
        // orphans, so they serialize against concurrent `cli_connected` writers
        // on this link (`FOR NO KEY UPDATE`). Pure incremental upserts only
        // need `FOR SHARE` to block socket replacement without starving
        // concurrent approvals, history, or turn writes on the same socket.
        let exclusive = frame.full || !frame.removes.is_empty();
        self.pin_directory_link(&frame.device, socket, exclusive)
            .await?;
        self.apply_directory(frame, workspace, owner).await
    }

    async fn pin_directory_link(
        &mut self,
        device: &str,
        socket: Uuid,
        exclusive: bool,
    ) -> Result<()> {
        if !self.cli_pin_device(device, socket).await? {
            return Err(CoreError::Busy);
        }
        let sql = if exclusive {
            "SELECT 1 FROM app.cli_links
            WHERE wid=app.current_wid() AND device_id=$1 AND socket=$2 FOR NO KEY UPDATE"
        } else {
            "SELECT 1 FROM app.cli_links
            WHERE wid=app.current_wid() AND device_id=$1 AND socket=$2 FOR SHARE"
        };
        sqlx::query(sql)
            .bind(device)
            .bind(socket)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            .ok_or(CoreError::Busy)?;
        Ok(())
    }

    /// Offline initialization and fixtures have no live link to pin.
    pub async fn cli_directory(&mut self, device: &str, v: &Value) -> Result<Vec<String>> {
        let frame = PreparedDirectory::parse(device, v)?;
        self.apply_directory(frame, "", "").await
    }
    async fn apply_directory(
        &mut self,
        frame: PreparedDirectory,
        workspace: &str,
        owner: &str,
    ) -> Result<Vec<String>> {
        let PreparedDirectory {
            device,
            full,
            removes,
            rows,
        } = frame;
        let device = device.as_str();
        let now = now_ms();
        // Detect state transitions BEFORE upserting so we write `phase='working'`
        // and consume old unread results ONLY on genuine non-running -> running
        // edges, never on repeated running heartbeats.
        let mut prev_states: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        if !rows.is_empty() {
            let incoming_keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
            let existing: Vec<(String, String)> = sqlx::query_as(
                "SELECT key, state FROM app.cli_agent_sessions
                 WHERE wid = app.current_wid() AND key = ANY($1)",
            )
            .bind(&incoming_keys)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            for (k, st) in existing {
                prev_states.insert(k, st);
            }
        }
        let mut entered_running: Vec<String> = Vec::new();
        let mut activity_state_changed = false;
        for r in &rows {
            let prev = prev_states.get(&r.key).map(String::as_str);
            if r.state == "running" && prev != Some("running") {
                entered_running.push(r.key.clone());
                activity_state_changed = true;
            } else if r.state == "waiting" && prev != Some("waiting") {
                activity_state_changed = true;
            } else if matches!(prev, Some("running" | "waiting"))
                && !matches!(r.state.as_str(), "running" | "waiting")
            {
                activity_state_changed = true;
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
),
incoming AS (
  SELECT app.current_wid() AS wid, u.key, $1::text AS device_id, u.engine, u.native_id,
         u.config_dir, u.cwd, u.title, u.git_branch, u.state, u.waiting_for, u.live_in,
         u.terminal, u.model, u.cli_version, u.last_activity_at, $2::bigint AS ts,
         u.account_id, u.created_at, u.repo_root, u.derived
  FROM UNNEST($3::text[],$4::text[],$5::text[],$6::text[],$7::text[],$8::text[],$9::text[],$10::text[],$11::text[],$12::text[],$13::text[],$14::text[],$15::text[],$16::bigint[],$17::text[],$18::bigint[],$19::text[],$20::boolean[])
    AS u(key,engine,native_id,config_dir,cwd,title,git_branch,state,waiting_for,live_in,terminal,model,cli_version,last_activity_at,account_id,created_at,repo_root,derived)
  WHERE NOT EXISTS(SELECT 1 FROM deleted_keys dk WHERE dk.key=u.key)
),
upserted AS (
  INSERT INTO app.cli_agent_sessions AS old
   (wid,key,device_id,engine,native_id,config_dir,cwd,title,git_branch,state,waiting_for,live_in,terminal,model,cli_version,last_activity_at,first_seen_at,updated_at,account_id,created_at,repo_root,derived)
   SELECT wid,key,device_id,engine,native_id,config_dir,cwd,title,git_branch,state,waiting_for,live_in,terminal,model,cli_version,last_activity_at,ts,ts,account_id,created_at,repo_root,derived
   FROM incoming
   ON CONFLICT(wid,key) DO UPDATE SET
     derived=old.derived OR excluded.derived,
     config_dir=excluded.config_dir,
     cwd=excluded.cwd,
     repo_root=coalesce(excluded.repo_root,CASE WHEN old.cwd=excluded.cwd THEN old.repo_root END),
     title=excluded.title,
     git_branch=excluded.git_branch,
     state=excluded.state,
     waiting_for=excluded.waiting_for,
     live_in=excluded.live_in,
     terminal=excluded.terminal,
     model=excluded.model,
     cli_version=excluded.cli_version,
     last_activity_at=excluded.last_activity_at,
     updated_at=excluded.updated_at,
     created_at=coalesce(excluded.created_at,old.created_at),
     account_id=coalesce(excluded.account_id,old.account_id)
   WHERE (
     old.derived,old.config_dir,old.cwd,old.repo_root,old.title,old.git_branch,
     old.state,old.waiting_for,old.live_in,old.terminal,old.model,old.cli_version,
     old.last_activity_at,old.created_at,old.account_id
   ) IS DISTINCT FROM (
     old.derived OR excluded.derived,excluded.config_dir,excluded.cwd,
     coalesce(excluded.repo_root,CASE WHEN old.cwd=excluded.cwd THEN old.repo_root END),
     excluded.title,excluded.git_branch,excluded.state,excluded.waiting_for,
     excluded.live_in,excluded.terminal,excluded.model,excluded.cli_version,
     excluded.last_activity_at,coalesce(excluded.created_at,old.created_at),
     coalesce(excluded.account_id,old.account_id)
   )
   RETURNING key
)
SELECT key FROM incoming WHERE (SELECT count(*) FROM upserted) >= 0",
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
        if !keys.is_empty() {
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
        }
        sqlx::query("UPDATE app.cli_agent_spans a SET ended_at=$2 FROM app.cli_agent_sessions s WHERE a.wid=app.current_wid() AND s.wid=a.wid AND s.key=a.session_key AND s.device_id=$1 AND a.ended_at IS NULL AND a.state<>s.state")
 .bind(device).bind(now).execute(self.connection()).await.map_err(db_error)?;
        if !keys.is_empty() {
            sqlx::query("INSERT INTO app.cli_agent_spans(wid,session_key,state,started_at) SELECT wid,key,state,$2 FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=ANY($1) AND state IN ('running','waiting') AND NOT EXISTS(SELECT FROM app.cli_agent_spans WHERE wid=app.current_wid() AND session_key=key AND ended_at IS NULL) ON CONFLICT DO NOTHING")
     .bind(&keys).bind(now).execute(self.connection()).await.map_err(db_error)?;
            if !entered_running.is_empty() {
                let accepted_set: std::collections::HashSet<&str> =
                    keys.iter().map(String::as_str).collect();
                let resumed: Vec<String> = entered_running
                    .into_iter()
                    .filter(|k| accepted_set.contains(k.as_str()))
                    .collect();
                if !resumed.is_empty() {
                    let (resolved_ws, resolved_owner) = if workspace.is_empty() || owner.is_empty()
                    {
                        let dev_owner: Option<(String, String)> = sqlx::query_as(
                            "SELECT workspace_id, owner_user_id FROM app.devices
                             WHERE wid = app.current_wid() AND id = $1",
                        )
                        .bind(device)
                        .fetch_optional(self.connection())
                        .await
                        .map_err(db_error)?;
                        let (d_ws, d_owner) = dev_owner.unwrap_or_default();
                        (
                            if workspace.is_empty() {
                                d_ws
                            } else {
                                workspace.to_owned()
                            },
                            if owner.is_empty() {
                                d_owner
                            } else {
                                owner.to_owned()
                            },
                        )
                    } else {
                        (workspace.to_owned(), owner.to_owned())
                    };
                    sqlx::query(
                        "INSERT INTO app.cli_session_attention
                           (wid, session_key, workspace_id, owner_user_id, phase, phase_since, turn_by_bot, seen_at)
                         SELECT app.current_wid(), k, $3, $4, 'working', $2, 0, 0
                         FROM unnest($1::text[]) AS k
                         ON CONFLICT(wid, session_key) DO UPDATE SET
                           workspace_id = CASE
                             WHEN app.cli_session_attention.workspace_id = '' THEN EXCLUDED.workspace_id
                             ELSE app.cli_session_attention.workspace_id
                           END,
                           owner_user_id = CASE
                             WHEN app.cli_session_attention.owner_user_id = '' THEN EXCLUDED.owner_user_id
                             ELSE app.cli_session_attention.owner_user_id
                           END,
                           phase = 'working',
                           phase_since = $2,
                           seen_at = GREATEST(
                             app.cli_session_attention.seen_at,
                             COALESCE(app.cli_session_attention.turn_ended_at, 0)
                           )",
                    )
                    .bind(&resumed)
                    .bind(now)
                    .bind(&resolved_ws)
                    .bind(&resolved_owner)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                    sqlx::query(
                        "DELETE FROM app.cli_mobile_pending
                         WHERE wid = app.current_wid() AND session_key = ANY($1)",
                    )
                    .bind(&resumed)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                }
            }
        }
        if activity_state_changed {
            self.notify_push_activity();
        }
        if !full && removes.is_empty() {
            return Ok(vec![]);
        }
        let deleted: Vec<String> = sqlx::query_scalar("DELETE FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND device_id=$1 AND (($2 AND NOT key=ANY($3)) OR key=ANY($4)) RETURNING key")
 .bind(device).bind(full).bind(keys).bind(removes).fetch_all(self.connection()).await.map_err(db_error)?;
        if !deleted.is_empty() {
            sqlx::query(
                "DELETE FROM app.cli_session_attention
                 WHERE wid = app.current_wid() AND session_key = ANY($1)",
            )
            .bind(&deleted)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            self.notify_push_activity();
        }
        Ok(deleted)
    }
}
