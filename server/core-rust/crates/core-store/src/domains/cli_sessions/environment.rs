use super::*;
use core_domain::domains::cli_environment::sessions::{
    Branch, Handoff, Parent, PendingLaunch, Snapshot, StartState, Terminal,
};
use core_domain::legacy_digest::hash;

impl PgWrite {
    pub async fn cli_parent(&mut self, key: &str) -> Result<Parent> {
        let id = self.cli_board_id(key).await?;
        let board = self.cli_lock_board(&id).await?;
        if self.cli_changing(&id).await? {
            return Err(device_busy());
        }
        let depth = if let Some(ancestor) = board["parent_id"].as_str() {
            let grand:Option<String>=sqlx::query_scalar("SELECT parent_id FROM app.cli_agent_workbench WHERE wid=app.current_wid() AND id=$1 AND deleted_at IS NULL")
                .bind(ancestor).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
            if grand.is_some() { 2 } else { 1 }
        } else {
            0
        };
        Ok(Parent {
            id,
            device: field(&board, "device_id")?.to_owned(),
            depth,
        })
    }

    pub async fn cli_branch(
        &mut self,
        parent: Parent,
        request: Branch<'_>,
        fingerprint: String,
    ) -> Result<Value> {
        if request.fingerprint(&parent)? != fingerprint {
            return Err(CoreError::Conflict);
        }
        let digest = hash(&fingerprint);
        let existing:Option<(String,Option<String>)>=sqlx::query_as("SELECT fingerprint,outbox_id FROM app.cli_agent_send_requests WHERE wid=app.current_wid() AND request_id=$1")
            .bind(request.request).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some((fp, id)) = existing {
            if fp != fingerprint && fp != digest {
                return Err(CoreError::Conflict);
            }
            let view = self.cli_view(&id.ok_or(CoreError::NotFound)?).await?;
            if view["parentId"] != parent.id || view["deleted"] == true {
                return Err(CoreError::NotFound);
            }
            return Ok(view);
        }
        let id = Uuid::new_v4().to_string();
        let now = now_ms();
        let n=sqlx::query("INSERT INTO app.cli_agent_workbench(wid,id,device_id,engine,cwd,parent_id,kind,title,created_at,updated_at)
            SELECT wid,$2,device_id,engine,cwd,id,$3,$4,$5,$5 FROM app.cli_agent_workbench
            WHERE wid=app.current_wid() AND id=$1 AND deleted_at IS NULL")
            .bind(&parent.id).bind(&id).bind(if request.side{"side"}else{"fork"}).bind(&request.title).bind(now).execute(self.connection()).await.map_err(db_error)?;
        if n.rows_affected() != 1 {
            return Err(CoreError::NotFound);
        }
        sqlx::query("INSERT INTO app.cli_agent_send_requests(wid,request_id,fingerprint,outbox_id,created_at) VALUES(app.current_wid(),$1,$2,$3,$4)")
          .bind(request.request).bind(digest).bind(&id).bind(now).execute(self.connection()).await.map_err(db_error)?;
        self.cli_view(&id).await
    }

    pub async fn cli_bind_child(&mut self, id: &str, key: &str) -> Result<()> {
        let (d, r) = session_key(key).ok_or(CoreError::Invalid)?;
        let b = self.cli_lock_board(id).await?;
        if b["session_key"] == key {
            return Ok(());
        }
        if !b["session_key"].is_null()
            || b["device_id"] != d
            || b["engine"] != r.split(':').next().ok_or(CoreError::Invalid)?
            || self.cli_changing(id).await?
            || self.cli_resolve_board(key).await?.is_some()
        {
            return Err(CoreError::Conflict);
        }
        self.cli_point_board(id, key, b["active_account_id"].as_str(), None)
            .await
    }

    pub async fn cli_switch_snapshot(
        &mut self,
        key: &str,
        c: &WorkspaceCipher,
        active_team: bool,
    ) -> Result<(Value, Snapshot)> {
        let id = self.cli_board_id(key).await?;
        let board = self.cli_lock_board(&id).await?;
        let current = field(&board, "session_key")?;
        let live:Option<(String,Option<String>,Option<String>)>=sqlx::query_as("SELECT state,live_in,account_id FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=$1 FOR SHARE")
            .bind(current).fetch_optional(self.connection()).await.map_err(db_error)?;
        let mut busy = live
            .as_ref()
            .is_some_and(|(s, _, _)| matches!(s.as_str(), "running" | "waiting"));
        busy |= self.cli_pending_card(current).await?;
        let explicit = board["active_account_id"].as_str().map(str::to_owned);
        let mut account = explicit
            .clone()
            .or_else(|| live.as_ref().and_then(|(_, _, a)| a.clone()));
        let mut handoff = None;
        if board["pending_handoff_json"].is_string() {
            let p = handoff::pending(&board, c)?;
            let id_of = |k: &str| p[k].as_str().map(str::to_owned);
            let started_key = id_of("startedKey");
            let start_id = id_of("startOpId");
            let status = if let Some(id) = start_id.as_deref() {
                self.cli_op_status(id).await?
            } else {
                None
            };
            let first:Option<(String,bool)>=sqlx::query_as("SELECT status,op_id IS NOT NULL FROM app.cli_agent_outbox WHERE wid=app.current_wid() AND workbench_id=$1 AND id=$2 FOR SHARE")
                .bind(&id).bind(p["firstEntryId"].as_str()).fetch_optional(self.connection()).await.map_err(db_error)?;
            account = id_of("sourceAccountId");
            handoff = Some(Handoff {
                target: field(&p, "targetAccountId")?.into(),
                start_id,
                start_in_flight: p["resumeOpId"].is_string() || status.as_deref() == Some("sent"),
                unknown_finished: status.as_deref() == Some("unknown"),
                started_busy: started_key.is_some() && busy,
                started_syncing: started_key.is_some() && live.is_none(),
                started_key,
                first_claimed_or_uncertain: first
                    .as_ref()
                    .is_some_and(|(s, _)| matches!(s.as_str(), "claimed" | "uncertain")),
                first_op_bound: first.is_some_and(|(_, op)| op),
                waiting_entry: id_of("waitingEntryId"),
                first_entry: id_of("firstEntryId"),
            });
        }
        let snap = Snapshot {
            key: current.to_owned(),
            version: counter(&board["version"])?,
            external: live.as_ref().is_some_and(|(state, location, _)| {
                state != "stopped" && matches!(location.as_deref(), Some("terminal" | "desktop"))
            }),
            busy,
            active_team,
            account,
            explicit,
            handoff,
        };
        Ok((board, snap))
    }

    pub async fn cli_terminal_view(
        &mut self,
        key: &str,
        c: &WorkspaceCipher,
    ) -> Result<Option<(String, Terminal)>> {
        self.cli_terminal_view_for_launch(key, c, None).await
    }

    pub async fn cli_terminal_view_for_launch(
        &mut self,
        key: &str,
        c: &WorkspaceCipher,
        explicit_permission: Option<&str>,
    ) -> Result<Option<(String, Terminal)>> {
        let Some(board) = self.cli_resolve_board(key).await? else {
            return Ok(None);
        };
        let id = field(&board, "id")?.to_owned();
        let b = self.cli_lock_board(&id).await?;
        if self.cli_changing(&id).await? {
            return Err(device_busy());
        }
        let current = field(&b, "session_key")?.to_owned();
        let history = self.cli_session_permission(&current).await?;
        let permissions = match &history {
            CliSessionPermission::Recorded(mode) | CliSessionPermission::Recovered(mode) => {
                Some(mode.clone())
            }
            _ => None,
        };
        let pending = if b["pending_handoff_json"].is_string() {
            let mut p = handoff::pending(&b, c)?;
            // Resolve before terminal_plan can default to full or stop the
            // old writer. Explicit options are validated by D24 and applied
            // by terminal_plan, never reported as the current mode.
            if explicit_permission.is_none() {
                handoff::recover_permission(&mut p, &history, &current)?;
            }
            let state = if let Some(op) = p["resumeOpId"].as_str().or_else(|| {
                p["startOpId"]
                    .as_str()
                    .filter(|_| !p["startedKey"].is_string())
            }) {
                match self.cli_op_status(op).await?.as_deref() {
                    Some("sent") => StartState::Starting,
                    _ => StartState::Unknown,
                }
            } else if let Some(k) = p["startedKey"].as_str() {
                if k != current {
                    return Err(CoreError::Conflict);
                }
                let row:Option<(String,Option<String>)>=sqlx::query_as("SELECT state,live_in FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=$1 FOR SHARE")
                    .bind(k).fetch_optional(self.connection()).await.map_err(db_error)?;
                if let Some((state, loc)) = row {
                    StartState::Ready {
                        key: k.into(),
                        stopped: state == "stopped",
                        managed: loc.as_deref() == Some("nexbot"),
                        // A recovered restriction is a launch constraint, not
                        // evidence of the permissions of the running writer.
                        permissions: if matches!(history, CliSessionPermission::Recorded(_)) {
                            permissions.clone()
                        } else {
                            None
                        },
                    }
                } else {
                    StartState::Missing {
                        key: k.into(),
                        syncing: p["startedAt"]
                            .as_i64()
                            .is_some_and(|at| now_ms() < at.saturating_add(5000)),
                        first_in_flight: p["firstSendOpId"].is_string(),
                    }
                }
            } else {
                StartState::New
            };
            Some(PendingLaunch {
                generation: field(&p, "handoffGen")?.into(),
                version: counter(&b["version"])?,
                dirty: p["launchDirty"] == true,
                saved: p,
                state,
            })
        } else {
            None
        };
        Ok(Some((
            id,
            Terminal {
                current,
                permissions,
                pending,
            },
        )))
    }
}

impl PgWrite {
    pub async fn cli_prepare_terminal(
        &mut self,
        id: &str,
        plan: &core_domain::domains::cli_environment::sessions::TerminalPlan,
        c: &WorkspaceCipher,
    ) -> Result<Option<Dispatch>> {
        use core_domain::domains::cli_environment::sessions::LaunchAction;
        let board = self.cli_lock_board(id).await?;
        let mut p = handoff::pending(&board, c)?;
        if board["version"] != plan.version
            || p["handoffGen"] != plan.generation
            || self.cli_changing(id).await?
            || p["firstSendOpId"].is_string()
        {
            return Err(device_busy());
        }
        match &plan.action {
            LaunchAction::Start if !p["startedKey"].is_string() => (),
            LaunchAction::Continue(key) if p["startedKey"] == *key => {
                p["launchDirty"] = json!(true);
            }
            LaunchAction::Restart(key) if p["startedKey"] == *key => {
                p["launchDirty"] = json!(true);
            }
            LaunchAction::CheckAndReplace(key) if p["startedKey"] == *key => {
                let fallback = field(&p, "sourceSessionKey")?.to_owned();
                if fallback == *key {
                    return Err(CoreError::Conflict);
                }
                sqlx::query("DELETE FROM app.cli_agent_workbench_segments WHERE wid=app.current_wid() AND workbench_id=$1 AND session_key=$2 AND transition='handoff'")
                    .bind(id).bind(key).execute(self.connection()).await.map_err(db_error)?;
                for k in [
                    "startedKey",
                    "startOpId",
                    "firstEntryId",
                    "firstSendOpId",
                    "waitingEntryId",
                ] {
                    p.as_object_mut().ok_or(CoreError::Conflict)?.remove(k);
                }
                self.cli_point_board(
                    id,
                    &fallback,
                    p["targetAccountId"].as_str(),
                    Some(c.encrypt_json(&p)?),
                )
                .await?;
            }
            _ => return Err(CoreError::Conflict),
        }
        for k in ["model", "effort", "permissions"] {
            if let Some(v) = plan.launch.get(k) {
                p[k] = v.clone()
            } else {
                p.as_object_mut().ok_or(CoreError::Conflict)?.remove(k);
            }
        }
        if plan.edited {
            p["launchVersion"] = json!(p["launchVersion"].as_i64().unwrap_or_default() + 1);
        }
        // This versioned plan already resolved permissions before stopping.
        p["permissionSelected"] = json!(true);
        self.cli_save_pending(id, &p, c).await?;
        let board = self.cli_lock_board(id).await?;
        self.cli_launch_handoff(&board, plan.socket, c, None).await
    }
}
