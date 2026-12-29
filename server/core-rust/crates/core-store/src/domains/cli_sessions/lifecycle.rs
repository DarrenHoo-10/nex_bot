//! Logical sessions can own more than one native session. Plans contain only
//! identifiers and versions, never decrypted account or conversation data.
use super::*;

impl<M> PgTx<M> {
    pub async fn cli_resolve_board(&mut self, key: &str) -> Result<Option<Value>> {
        sqlx::query_scalar("SELECT to_jsonb(w) FROM app.cli_agent_workbench w
    WHERE w.wid=app.current_wid() AND w.deleted_at IS NULL AND (w.session_key=$1 OR w.id=$1 OR w.id=(
      SELECT workbench_id FROM app.cli_agent_workbench_segments WHERE wid=w.wid AND session_key=$1))
    ORDER BY (w.id=$1) DESC,(w.session_key=$1) DESC NULLS LAST,w.updated_at DESC,w.legacy_seq DESC LIMIT 1")
    .bind(key).fetch_optional(self.connection()).await.map_err(db_error)
    }
    pub async fn cli_segments(&mut self, id: &str) -> Result<Vec<Value>> {
        sqlx::query_scalar("SELECT jsonb_build_object('seq',seq,'sessionKey',session_key,'accountId',account_id,'accountName',account_name,'transition',transition,'createdAt',created_at) FROM app.cli_agent_workbench_segments WHERE wid=app.current_wid() AND workbench_id=$1 ORDER BY seq")
    .bind(id).fetch_all(self.connection()).await.map_err(db_error)
    }
    pub async fn cli_transitions(&mut self, id: &str) -> Result<Vec<Value>> {
        sqlx::query_scalar("SELECT jsonb_build_object('id',id,'afterSessionKey',after_session_key,'afterTurnId',after_turn_id,'accountId',account_id,'accountName',account_name,'transition',transition,'pending',pending=1,'createdAt',created_at) FROM app.cli_agent_workbench_events WHERE wid=app.current_wid() AND workbench_id=$1 ORDER BY created_at,id")
    .bind(id).fetch_all(self.connection()).await.map_err(db_error)
    }
    pub async fn cli_account_referenced(
        &mut self,
        device: &str,
        id: &str,
        c: &WorkspaceCipher,
    ) -> Result<bool> {
        let used:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND device_id=$1 AND account_id=$2 AND state<>'stopped')
    OR EXISTS(SELECT FROM app.cli_agent_workbench WHERE wid=app.current_wid() AND device_id=$1 AND deleted_at IS NULL AND active_account_id=$2)")
    .bind(device).bind(id).fetch_one(self.connection()).await.map_err(db_error)?;
        if used {
            return Ok(true);
        }
        let pending:Vec<String>=sqlx::query_scalar("SELECT pending_handoff_json FROM app.cli_agent_workbench WHERE wid=app.current_wid() AND device_id=$1 AND deleted_at IS NULL AND pending_handoff_json IS NOT NULL")
    .bind(device).fetch_all(self.connection()).await.map_err(db_error)?;
        for raw in pending {
            let b: Value = c.decrypt_json(&raw)?;
            if b["targetAccountId"] == id || b["sourceAccountId"] == id {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
impl PgWrite {
    pub(super) async fn cli_lock_board(&mut self, id: &str) -> Result<Value> {
        sqlx::query_scalar("SELECT to_jsonb(w) FROM app.cli_agent_workbench w WHERE wid=app.current_wid() AND id=$1 AND deleted_at IS NULL FOR UPDATE")
    .bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)
    }
    pub async fn cli_board_keys(&mut self, board: &Value) -> Result<Vec<String>> {
        let mut keys = vec![];
        let active = board["session_key"].as_str();
        for seg in self.cli_segments(field(board, "id")?).await? {
            let key = field(&seg, "sessionKey")?;
            if Some(key) != active {
                keys.push(key.to_owned())
            }
        }
        if let Some(k) = active {
            keys.push(k.to_owned())
        }
        Ok(keys)
    }
    pub async fn cli_lifecycle_plan(
        &mut self,
        root: &str,
        expected: Option<i64>,
        workers: &[String],
        delete: bool,
    ) -> Result<Vec<Value>> {
        let id = if let Some(b) = self.cli_resolve_board(root).await? {
            field(&b, "id")?.to_owned()
        } else {
            self.cli_board_id(root).await?
        };
        let lead = self.cli_lock_board(&id).await?;
        if expected.is_some_and(|v| lead["version"] != v) {
            return Err(CoreError::Conflict);
        }
        let mut children:Vec<String>=sqlx::query_scalar("SELECT id FROM app.cli_agent_workbench WHERE wid=app.current_wid() AND parent_id=$1 AND kind='worker' AND deleted_at IS NULL ORDER BY id")
    .bind(&id).fetch_all(self.connection()).await.map_err(db_error)?;
        for key in workers {
            let worker = if let Some(b) = self.cli_resolve_board(key).await? {
                field(&b, "id")?.to_owned()
            } else {
                self.cli_board_id(key).await?
            };
            if worker == id {
                return Err(CoreError::Conflict);
            }
            if !children.contains(&worker) {
                children.push(worker)
            }
        }
        children.push(id.clone());
        let mut seen = std::collections::HashSet::new();
        let mut plan = vec![];
        for child in children {
            let b = self.cli_lock_board(&child).await?;
            if child != id
                && (matches!(b["kind"].as_str(), Some("fork" | "side"))
                    || b["parent_id"].is_string() && b["parent_id"] != id)
            {
                return Err(CoreError::Conflict);
            }
            let mut keys = self.cli_board_keys(&b).await?;
            if delete && keys.len() > 1 {
                let old = keys.len() - 1;
                keys[..old].reverse()
            }
            for k in &keys {
                if session_key(k).is_none() || !seen.insert(k.clone()) {
                    return Err(CoreError::Conflict);
                }
            }
            if delete && sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=ANY($1) AND state IN ('running','waiting'))
        OR EXISTS(SELECT FROM app.cli_agent_outbox WHERE wid=app.current_wid() AND workbench_id=$2 AND status='claimed')")
        .bind(&keys).bind(&child).fetch_one(self.connection()).await.map_err(db_error)?{return Err(device_busy())}
            plan.push(json!({"id":child,"key":b["session_key"],"version":b["version"],"keys":keys,"worker":child!=id}));
        }
        Ok(plan)
    }
    pub async fn cli_finish_lifecycle(&mut self, plan: &[Value], action: &str) -> Result<Value> {
        let delete = action == "sessions/delete";
        if !delete && !matches!(action, "sessions/archive" | "sessions/restore") {
            return Err(CoreError::Invalid);
        }
        let now = now_ms();
        let mut removed = vec![];
        for entry in plan {
            let id = field(entry, "id")?;
            let before = self.cli_lock_board(id).await?;
            let mut keys = self.cli_board_keys(&before).await?;
            if delete && keys.len() > 1 {
                let old = keys.len() - 1;
                keys[..old].reverse()
            }
            if before["version"] != entry["version"] || json!(keys) != entry["keys"] {
                return Err(CoreError::Conflict);
            }
            sqlx::query("UPDATE app.cli_agent_workbench SET archived=coalesce($2,archived),deleted_at=$3,updated_at=$4,version=version+1 WHERE wid=app.current_wid() AND id=$1")
        .bind(id).bind(if delete{None}else{Some(i64::from(action=="sessions/archive"))}).bind(delete.then_some(now)).bind(now).execute(self.connection()).await.map_err(db_error)?;
            if delete {
                sqlx::query("UPDATE app.cli_agent_workbench SET parent_id=$2,kind=CASE WHEN $2 IS NULL AND kind='side' THEN 'main' ELSE kind END,version=version+1,updated_at=$3 WHERE wid=app.current_wid() AND parent_id=$1 AND deleted_at IS NULL")
            .bind(id).bind(before["parent_id"].as_str()).bind(now).execute(self.connection()).await.map_err(db_error)?;
                sqlx::query("UPDATE app.cli_agent_outbox SET status='withdrawn',version=version+1,updated_at=$2 WHERE wid=app.current_wid() AND workbench_id=$1 AND status='pending'")
            .bind(id).bind(now).execute(self.connection()).await.map_err(db_error)?;
                let keys: Vec<String> = serde_json::from_value(entry["keys"].clone())
                    .map_err(|_| CoreError::Invalid)?;
                for sql in [
                    "DELETE FROM app.cli_agent_requests WHERE wid=app.current_wid() AND session_key=ANY($1)",
                    "DELETE FROM app.cli_agent_pastes WHERE wid=app.current_wid() AND session_key=ANY($1)",
                    "DELETE FROM app.cli_session_attention WHERE wid=app.current_wid() AND session_key=ANY($1)",
                    "DELETE FROM app.cli_turn_wait WHERE wid=app.current_wid() AND session_key=ANY($1)",
                    "DELETE FROM app.cli_turn_end WHERE wid=app.current_wid() AND session_key=ANY($1)",
                    "DELETE FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=ANY($1)",
                ] {
                    sqlx::query(sql)
                        .bind(&keys)
                        .execute(self.connection())
                        .await
                        .map_err(db_error)?;
                }
                removed.extend(keys);
            }
        }
        let root = plan.last().ok_or(CoreError::Invalid)?;
        let view = self.cli_view(field(root, "id")?).await?;
        Ok(if delete {
            json!({"session":view,"deleted":true,"deletedKeys":removed})
        } else {
            json!({"session":view})
        })
    }
}
impl PgWrite {
    pub async fn cli_hold_boards(&mut self, source: &str, plan: &[Value]) -> Result<()> {
        for step in plan {
            let id = field(step, "id")?;
            let version = counter(&step["version"])?;
            let b = self.cli_lock_board(id).await?;
            if b["version"] != version {
                return Err(CoreError::Conflict);
            }
            let n=sqlx::query("INSERT INTO app.cli_board_changes AS old(wid,workbench_id,source,version)
                VALUES(app.current_wid(),$1,$2,$3) ON CONFLICT(wid,workbench_id) DO UPDATE SET version=excluded.version
                WHERE old.source=excluded.source AND old.version=excluded.version AND old.producer IS NULL")
                .bind(id).bind(source).bind(version).execute(self.connection()).await.map_err(db_error)?;
            if n.rows_affected() != 1 {
                return Err(device_busy());
            }
        }
        Ok(())
    }
    pub async fn cli_own_boards(
        &mut self,
        source: &str,
        plan: &[Value],
        producer: Uuid,
        sources: &[String],
    ) -> Result<()> {
        self.cli_hold_boards(source, plan).await?;
        let n = sqlx::query(
            "UPDATE app.cli_board_changes SET producer=$2,claimed_at=$3,sources=$4
            WHERE wid=app.current_wid() AND source=$1 AND producer IS NULL",
        )
        .bind(source)
        .bind(producer)
        .bind(now_ms())
        .bind(sources)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        if n.rows_affected() != plan.len() as u64 {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    /// A live owner still has work to commit after an acknowledgement.
    /// When the owner is gone only an unresolved operation can keep a guard.
    pub async fn cli_end_producer(&mut self, producer: Option<Uuid>, boot: i64) -> Result<()> {
        sqlx::query(
            "UPDATE app.cli_board_changes SET producer=NULL
            WHERE wid=app.current_wid() AND producer IS NOT NULL
            AND (producer=$1 OR ($1 IS NULL AND claimed_at<$2))",
        )
        .bind(producer)
        .bind(boot)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.cli_reap_settled_changes().await
    }
    pub(super) async fn cli_reap_settled_changes(&mut self) -> Result<()> {
        // Before 0740 switches used the guard's own source. Lifecycle
        // operations used one derived source per native session.
        sqlx::query("UPDATE app.cli_board_changes b SET sources=ARRAY(
            SELECT r.source_key FROM app.cli_op_receipts r
            JOIN app.cli_agent_ops o ON (o.wid,o.id)=(r.wid,r.op_id)
            JOIN app.cli_agent_workbench w ON (w.wid,w.id)=(b.wid,b.workbench_id)
            WHERE r.wid=b.wid AND (r.reply IS NULL OR o.status IN ('sent','unknown'))
            AND (r.source_key=b.source OR (r.source_key LIKE 'lifecycle:%' AND
                (o.session_key=w.session_key OR EXISTS(SELECT FROM app.cli_agent_workbench_segments g
                WHERE g.wid=w.wid AND g.workbench_id=w.id AND g.session_key=o.session_key)))))
            WHERE b.wid=app.current_wid() AND b.producer IS NULL AND b.sources IS NULL")
            .execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("DELETE FROM app.cli_board_changes b WHERE b.wid=app.current_wid()
            AND b.producer IS NULL AND b.sources IS NOT NULL
            AND NOT EXISTS (SELECT FROM app.cli_op_receipts r JOIN app.cli_agent_ops o ON (o.wid,o.id)=(r.wid,r.op_id)
              WHERE r.wid=b.wid AND r.source_key=ANY(b.sources) AND (r.reply IS NULL OR o.status IN ('sent','unknown')))")
            .execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    /// Lock until the reservation commits. Producer cleanup observes either
    /// its receipt or the rolled back transaction, never an intermediate state.
    pub(super) async fn cli_pin_change(&mut self, source: &str) -> Result<()> {
        sqlx::query(
            "SELECT workbench_id FROM app.cli_board_changes WHERE wid=app.current_wid()
            AND producer IS NOT NULL AND $1=ANY(sources) FOR SHARE",
        )
        .bind(source)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or(device_busy())?;
        Ok(())
    }
    pub async fn cli_release_boards(&mut self, source: &str) -> Result<()> {
        sqlx::query("DELETE FROM app.cli_board_changes WHERE wid=app.current_wid() AND source=$1")
            .bind(source)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    pub(super) async fn cli_changing(&mut self, id: &str) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_board_changes WHERE wid=app.current_wid() AND workbench_id=$1)")
        .bind(id).fetch_one(self.connection()).await.map_err(db_error)
    }
}
impl<M> PgTx<M> {
    pub async fn cli_visible_upserts(
        &mut self,
        device: &str,
        frame: &Value,
    ) -> Result<std::collections::HashMap<String, Value>> {
        let keys = list(frame, "upserts", 1000)?
            .iter()
            .map(|item| {
                Ok(format!(
                    "{device}:{}:{}",
                    field(item, "engine")?,
                    field(item, "nativeId")?
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        let accepted:Vec<(String,Value)>=sqlx::query_as("WITH perms AS (
            SELECT DISTINCT ON (session_key) session_key,
                CASE args_json::jsonb->>'permissions' WHEN 'auto' THEN 'ask' ELSE args_json::jsonb->>'permissions' END AS permissions
            FROM app.cli_agent_ops
            WHERE wid=app.current_wid() AND status='succeeded' AND session_key=ANY($2)
              AND op IN ('start','continue')
              AND args_json::jsonb->>'permissions' IN ('auto','ask','full','readonly','edits','plan')
            ORDER BY session_key, coalesce(finished_at, created_at) DESC, legacy_seq DESC
        ),
        efforts AS (
            SELECT DISTINCT ON (session_key) session_key,
                CASE op WHEN 'send' THEN args_json::jsonb->'claudeSettings'->>'effort' ELSE args_json::jsonb->>'effort' END AS effort
            FROM app.cli_agent_ops
            WHERE wid=app.current_wid() AND status='succeeded' AND session_key=ANY($2)
              AND (
                (op IN ('start','continue') AND NULLIF(args_json::jsonb->>'effort', '') IS NOT NULL)
                OR (op='send' AND NULLIF(args_json::jsonb->'claudeSettings'->>'effort', '') IS NOT NULL)
              )
            ORDER BY session_key, coalesce(finished_at, created_at) DESC, legacy_seq DESC
        )
        SELECT s.key,jsonb_strip_nulls(jsonb_build_object('hidden',s.hidden=1,'sortOrder',s.sort_order,'createdAt',coalesce(s.created_at,s.first_seen_at),'accountId',s.account_id,
            'permissions',p.permissions,'effort',e.effort,
            'turn',coalesce((SELECT turn FROM app.cli_turn_end t WHERE (t.wid,t.session_key)=(s.wid,s.key)),0)))
            FROM app.cli_agent_sessions s
            LEFT JOIN perms p ON p.session_key=s.key
            LEFT JOIN efforts e ON e.session_key=s.key
            WHERE s.wid=app.current_wid() AND s.device_id=$1 AND s.key=ANY($2)")
        .bind(device).bind(keys).fetch_all(self.connection()).await.map_err(db_error)?;
        Ok(accepted.into_iter().collect())
    }
}
