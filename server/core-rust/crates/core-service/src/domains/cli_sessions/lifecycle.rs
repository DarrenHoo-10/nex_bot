use super::*;
use core_domain::legacy_digest::hash;

/// Covers cancellation between the guard commit and queue admission. Use a
/// token per producer, since a later client can resume the same durable plan.
pub(super) struct Producer(Hub, Option<Uuid>);
impl Producer {
    pub(super) async fn finish(mut self) -> Result<()> {
        if let Some(token) = self.1 {
            self.0.finish_producer(token).await?;
            self.1 = None;
        }
        Ok(())
    }
}
impl Drop for Producer {
    fn drop(&mut self) {
        let Some(token) = self.1 else { return };
        let h = self.0.clone();
        tokio::spawn(async move {
            let _ = h.finish_producer(token).await;
        });
    }
}

impl Hub {
    async fn finish_producer(&self, token: Uuid) -> Result<()> {
        retry_busy!(async {
            let mut tx = self.write(&self.0.job, &self.call()).await?;
            tx.cli_end_producer(Some(token), self.0.boot_ms).await?;
            tx.commit().await.map(|_| ())
        })
    }
    pub(super) async fn guard_boards(
        &self,
        tx: &mut PgWrite,
        source: &str,
        plan: &[Value],
        ops: &[String],
    ) -> Result<Producer> {
        let token = Uuid::new_v4();
        tx.cli_own_boards(source, plan, token, ops).await?;
        Ok(Producer(self.clone(), Some(token)))
    }
    pub(super) async fn lifecycle(
        &self,
        ctx: &WorkspaceContext,
        _source: &str,
        path: &str,
        b: &Value,
        call: &Call,
    ) -> Result<Value> {
        let delete = path == "sessions/delete";
        let key = string(b, "key")?;
        let mut tx = self.write(ctx, call).await?;
        let keys = if let Some(board) = tx.cli_resolve_board(key).await? {
            tx.cli_board_keys(&board).await?
        } else {
            vec![key.to_owned()]
        };
        let workers = self.0.ext.workers(&mut tx, &keys, delete).await?;
        let plan = tx
            .cli_lifecycle_plan(key, b["expectedVersion"].as_i64(), &workers, delete)
            .await?;
        let mut calls = Vec::new();
        {
            let links = self.links()?;
            for board in &plan {
                for k in board["keys"].as_array().ok_or(CoreError::Invalid)? {
                    let key = k.as_str().ok_or(CoreError::Invalid)?;
                    let (d, r) = split(key)?;
                    let link = links.get(d).ok_or(err(CliErrorCode::DeviceOffline))?;
                    if !link.ready {
                        return Err(err(CliErrorCode::Busy));
                    }
                    if !link.cap.has("sessionManage") {
                        return Err(err(CliErrorCode::CliMissing));
                    }
                    if delete
                        && link.sessions.get(key).is_some_and(|s| {
                            matches!(s["state"].as_str(), Some("running" | "waiting"))
                        })
                    {
                        return Err(err(CliErrorCode::Busy));
                    }
                    calls.push((
                        key.to_owned(),
                        link.socket,
                        board["worker"] == true,
                        board["key"] != key,
                        if delete {
                            json!({"ref":r})
                        } else {
                            json!({"ref":r,"archived":path=="sessions/archive"})
                        },
                    ));
                }
            }
        }
        if !delete {
            calls.sort_by_key(|v| v.2)
        }
        let guard = format!("board:{}", hash(&json!([path, plan]).to_string()));
        let operation =
            |key: &str| format!("lifecycle:{}", hash(&json!([guard, path, key]).to_string()));
        let sources = calls.iter().map(|(k, ..)| operation(k)).collect::<Vec<_>>();
        let producer = self.guard_boards(&mut tx, &guard, &plan, &sources).await?;
        tx.commit().await?;
        for (key, socket, worker, older, args) in calls {
            let (d, _) = split(&key)?;
            if !self.current(d, socket) {
                producer.finish().await?;
                return Err(err(CliErrorCode::Busy));
            }
            let op = if delete { "delete" } else { "archive" };
            let id = operation(&key);
            match self
                .op_pinned(ctx, &id, (d, Some(socket)), op, args, call)
                .await
            {
                Ok(_) => {}
                Err(CoreError::Cli {
                    code: CliErrorCode::NotFound,
                    ..
                }) if older || delete || worker => {}
                Err(e) => {
                    producer.finish().await?;
                    return Err(e);
                }
            }
        }
        let mut tx = self.write(ctx, call).await?;
        let check = self.0.ext.workers(&mut tx, &keys, delete).await?;
        if check != workers {
            drop(tx);
            producer.finish().await?;
            return Err(CoreError::Conflict);
        }
        tx.cli_release_boards(&guard).await?;
        let result = tx.cli_finish_lifecycle(&plan, path).await?;
        self.0.ext.lifecycle(&mut tx, path, &result).await?;
        tx.commit().await?;
        if delete {
            let deleted_keys: Vec<String> = result["deletedKeys"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            {
                let mut links = self.links()?;
                for k in &deleted_keys {
                    if let Some(l) = links.get_mut(split(k)?.0) {
                        l.sessions.remove(k);
                        l.generations.remove(k);
                        l.review_generations.remove(k);
                        l.turns.remove(k);
                        l.meta.team_bindings.remove(k);
                    }
                }
            }
            for k in &deleted_keys {
                self.forget_fresh_auto_context(k);
            }
            self.emit(json!({"type":"list.delta","upserts":[],"removes":result["deletedKeys"]}));
            self.overview_on_deleted_keys(&deleted_keys);
        } else {
            if path == "sessions/archive" {
                for board in &plan {
                    for k in board["keys"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                    {
                        self.forget_fresh_auto_context(k);
                    }
                }
            }
            self.overview_mark_workbench_dirty();
        }
        self.sync_overview_best_effort(ctx).await;
        self.publish_board().await?;
        Ok(result)
    }
    pub(super) async fn publish_board(&self) -> Result<()> {
        let sessions = self.0.store.read(&self.0.job).await?.cli_board().await?;
        self.emit(json!({"type":"workbench","sessions":sessions}));
        Ok(())
    }
    pub(super) async fn cleanup_abandoned(&self, devices: &[String]) -> Result<()> {
        let job = &self.0.job;
        let mut tx = self.write(job, &self.call()).await?;
        let items = tx.cli_abandoned(devices).await?;
        tx.commit().await?;
        for (op, key) in items {
            let (d, r) = split(&key)?;
            let ack = self
                .op(
                    job,
                    &format!("abandoned:{op}"),
                    d,
                    "stop_session",
                    json!({"ref":r,"force":false}),
                    &self.call(),
                )
                .await;
            if matches!(&ack,Ok(v) if v["stopped"]==true)
                || matches!(
                    ack,
                    Err(CoreError::Cli {
                        code: CliErrorCode::NotFound,
                        ..
                    })
                )
            {
                let fence = job.claim(&self.0.store, &self.call()).await?;
                self.0
                    .store
                    .register_result(job, &fence, &StoppedAbandoned { op: &op, key: &key })
                    .await?;
            }
        }
        Ok(())
    }
}
