use super::*;
use crate::ReadTx;
use core_domain::access::Principal;

impl<M> PgTx<M> {
    pub(super) async fn cli_unresolved_changes(&mut self, board: &str) -> Result<Vec<Value>> {
        sqlx::query_scalar(
            "SELECT jsonb_build_object('opId',o.id,'op',o.op,'key',o.session_key)
             FROM app.cli_board_changes b JOIN app.cli_op_receipts r
               ON r.wid=b.wid AND r.source_key=ANY(b.sources)
             JOIN app.cli_agent_ops o ON o.wid=r.wid AND o.id=r.op_id
             WHERE b.wid=app.current_wid() AND b.workbench_id=$1 AND b.producer IS NULL
               AND o.op IN ('stop_session','archive','delete') AND o.status='unknown'
               AND r.reply IS NULL AND o.error_code IS DISTINCT FROM 'in_flight'
             ORDER BY o.created_at,o.id",
        )
        .bind(board)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)
    }
}

impl PgWrite {
    /// cli_reply holds the op lock and has ruled out a replay. The original
    /// single-key reservation is the only authority to edit the board. A
    /// stale success cannot be reassigned to the current owner of the key.
    pub(super) async fn cli_settle_worker_history(
        &mut self,
        op_id: &str,
        device: &str,
        key: Option<&str>,
        args: &Value,
        result: &Value,
    ) -> Result<bool> {
        let (Some(key), Some(archived), Some(reference)) =
            (key, args["archived"].as_bool(), args["ref"].as_str())
        else {
            return Ok(false);
        };
        if session_key(key) != Some((device, reference))
            || !args["workerHistoryAt"].as_i64().is_some_and(|at| at > 0)
            || result
                .get("archived")
                .is_some_and(|value| value != &args["archived"])
        {
            return Ok(false);
        }
        let changed = sqlx::query(
            "WITH pinned AS (
                SELECT g.wid,g.workbench_id,g.version
                FROM app.cli_op_receipts r JOIN app.cli_board_changes g
                  ON g.wid=r.wid AND r.source_key='lifecycle:'||g.source AND g.sources=ARRAY[r.source_key]
                WHERE r.wid=app.current_wid() AND r.op_id=$1 AND r.reply IS NULL
                  AND g.source LIKE 'board:%'
                  AND NOT EXISTS (SELECT FROM app.cli_board_changes other
                      WHERE other.wid=g.wid AND other.workbench_id<>g.workbench_id
                        AND (other.source=g.source OR r.source_key=ANY(other.sources)))
                FOR UPDATE OF g
             )
             UPDATE app.cli_agent_workbench b
             SET archived=$3,version=b.version+1,updated_at=$4
             FROM pinned p WHERE (b.wid,b.id,b.version)=(p.wid,p.workbench_id,p.version)
               AND b.session_key=$2 AND b.kind='worker' AND b.deleted_at IS NULL
               AND b.device_id=split_part($2,':',1) AND b.engine=split_part($2,':',2)
               AND b.pending_handoff_json IS NULL
               AND NOT EXISTS (SELECT FROM app.cli_agent_workbench_segments g
                   WHERE (g.wid,g.workbench_id)=(b.wid,b.id) AND g.session_key<>$2)",
        )
        .bind(op_id)
        .bind(key)
        .bind(i64::from(archived))
        .bind(now_ms())
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(changed.rows_affected() == 1)
    }

    /// The caller has applied a complete directory on this socket. The
    /// missing page and directory may arrive in either order. Never infer
    /// the outcome of sends, starts or operations from the current socket.
    pub async fn cli_reconcile_changes(
        &mut self,
        device: &str,
        socket: Uuid,
        directory: &std::collections::HashMap<String, (String, bool)>,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        self.cli_connected(device, socket).await?;
        let rows: Vec<(String, String, String, Option<bool>, Option<bool>)> = sqlx::query_as(
            "SELECT o.id,o.op,o.session_key,(o.args_json::jsonb->>'archived')::boolean,
               CASE WHEN o.op='archive' AND o.args_json::jsonb ? 'workerHistoryAt' THEN EXISTS (
                 SELECT FROM app.cli_agent_sessions s
                 JOIN app.cli_agent_workbench b ON (b.wid,b.session_key)=(s.wid,s.key)
                 JOIN app.cli_board_changes g ON (g.wid,g.workbench_id,g.version)=(b.wid,b.id,b.version)
                 WHERE (s.wid,s.device_id,s.key)=(o.wid,o.device_id,o.session_key)
                   AND s.last_activity_at::text=o.args_json::jsonb->>'workerHistoryAt'
                   AND s.state='stopped' AND b.kind='worker' AND b.deleted_at IS NULL
                   AND g.sources=ARRAY[r.source_key]
               ) END
             FROM app.cli_agent_ops o JOIN app.cli_op_receipts r
               ON r.wid=o.wid AND r.op_id=o.id
             WHERE o.wid=app.current_wid() AND o.device_id=$1 AND o.status='unknown'
               AND o.session_key IS NOT NULL AND o.missing_socket=$2 AND r.socket<>$2
               AND o.error_code='missing_local_record' AND r.reply IS NULL
               AND o.op IN ('stop_session','archive','delete')
               AND (r.source_key LIKE 'lifecycle:%' OR r.source_key LIKE 'switch:%')
             FOR UPDATE OF o",
        )
        .bind(device)
        .bind(socket)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        for (id, op, key, requested_archive, worker_matches) in rows {
            let session = directory.get(&key);
            let state = session.map(|(state, _)| state.as_str());
            let reply = match (op.as_str(), state) {
                ("stop_session", None | Some("stopped")) => {
                    json!({"opId":id,"ok":true,"result":{"stopped":true}})
                }
                ("delete", None) => json!({"opId":id,"ok":true,"result":{}}),
                // A worker never treats absence as proof. With the original
                // single-key guard and checkpoint, the new socket's full
                // directory can settle either direction without redispatch.
                ("archive", _) if worker_matches.is_some() => {
                    let (Some(true), Some(("stopped", archived)), Some(want)) = (
                        worker_matches,
                        session.map(|(s, a)| (s.as_str(), *a)),
                        requested_archive,
                    ) else {
                        continue;
                    };
                    if archived == want {
                        json!({"opId":id,"ok":true,"result":{"archived":archived}})
                    } else {
                        json!({"opId":id,"ok":false,"error":{"code":"busy"}})
                    }
                }
                ("archive", _) if requested_archive == Some(true) => {
                    // A stopped process may still be in the unarchived directory.
                    if session.is_none_or(|(_, archived)| *archived) {
                        json!({"opId":id,"ok":true,"result":{"archived":true}})
                    } else {
                        json!({"opId":id,"ok":false,"error":{"code":"busy"}})
                    }
                }
                (_, Some("running" | "waiting")) if requested_archive != Some(false) => {
                    json!({"opId":id,"ok":false,"error":{"code":"busy"}})
                }
                _ => continue,
            };
            self.cli_reply(device, &reply, c).await?;
        }
        Ok(())
    }

    /// Explicit owner acknowledgement only. Keep the ambiguous result in
    /// the original op's receipt and audit the close in this transaction.
    pub(super) async fn cli_close_unknown_change(
        &mut self,
        input: &Value,
        c: &WorkspaceCipher,
    ) -> Result<Value> {
        let Principal::User(actor) = self.context().principal() else {
            return Err(CoreError::Forbidden);
        };
        if self.context().session().is_none() {
            return Err(CoreError::Forbidden);
        }
        let actor = actor.clone();
        let request = self.context().request_id();
        let key = field(input, "key")?;
        let op = field(input, "closeUnknownOpId")?;
        if input["confirm"] != true || op.is_empty() {
            return Err(CoreError::Invalid);
        }
        let board = self
            .cli_resolve_board(key)
            .await?
            .ok_or(CoreError::NotFound)?;
        let board = field(&board, "id")?;
        if !self
            .cli_unresolved_changes(board)
            .await?
            .iter()
            .any(|v| v["opId"] == op)
        {
            return Err(CoreError::Conflict);
        }
        let changed=sqlx::query(
            "INSERT INTO app.cli_change_closures(wid,op_id,workbench_id,actor,request_id,previous_code,closed_at)
             SELECT wid,id,$2,$3,$4,error_code,$5 FROM app.cli_agent_ops
             WHERE wid=app.current_wid() AND id=$1 AND status='unknown' FOR UPDATE")
            .bind(op).bind(board).bind(actor).bind(request).bind(now_ms())
            .execute(self.connection()).await.map_err(db_error)?;
        if changed.rows_affected() != 1 {
            return Err(CoreError::Conflict);
        }
        let reply = json!({"opId":op,"ok":false,"error":{"code":"unknown"}});
        let changed = sqlx::query(
            "UPDATE app.cli_op_receipts SET reply=$2,source_key='closed-change:'||op_id
            WHERE wid=app.current_wid() AND op_id=$1 AND reply IS NULL",
        )
        .bind(op)
        .bind(c.encrypt_json(&reply)?)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        if changed.rows_affected() != 1 {
            return Err(CoreError::Conflict);
        }
        sqlx::query("UPDATE app.cli_agent_ops SET status='failed',error_code='closed_unknown',finished_at=$2
            WHERE wid=app.current_wid() AND id=$1")
            .bind(op).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        self.cli_reap_settled_changes().await?;
        self.cli_unstop_empty(Some(key)).await?;
        Ok(json!({"ok":true,"closed":op,"outcome":"unknown"}))
    }
}
