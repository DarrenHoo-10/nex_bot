use super::*;
use core_domain::legacy_digest::hash;

impl Hub {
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
        tx.lock_workflow().await?;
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
                        return Err(CoreError::Busy);
                    }
                    if !link.cap.has("sessionManage") {
                        return Err(err(CliErrorCode::CliMissing));
                    }
                    if delete
                        && link.sessions.get(key).is_some_and(|s| {
                            matches!(s["state"].as_str(), Some("running" | "waiting"))
                        })
                    {
                        return Err(CoreError::Busy);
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
        tx.cli_hold_boards(&guard, &plan).await?;
        tx.commit().await?;
        for (key, socket, worker, older, args) in calls {
            let (d, _) = split(&key)?;
            if !self.current(d, socket) {
                return Err(CoreError::UnknownEffect);
            }
            let op = if delete { "delete" } else { "archive" };
            let id = format!("lifecycle:{}", hash(&json!([guard, path, key]).to_string()));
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
                    if !matches!(
                        e,
                        CoreError::UnknownEffect
                            | CoreError::Timeout
                            | CoreError::Cli {
                                code: CliErrorCode::Unknown,
                                ..
                            }
                    ) {
                        let mut tx = self.write(ctx, call).await?;
                        tx.cli_release_boards(&guard).await?;
                        tx.commit().await?;
                    }
                    return Err(e);
                }
            }
        }
        let mut tx = self.write(ctx, call).await?;
        tx.lock_workflow().await?;
        let check = self.0.ext.workers(&mut tx, &keys, delete).await?;
        if check != workers {
            return Err(CoreError::Conflict);
        }
        tx.cli_release_boards(&guard).await?;
        let result = tx.cli_finish_lifecycle(&plan, path).await?;
        self.0.ext.lifecycle(&mut tx, path, &result).await?;
        tx.commit().await?;
        if delete {
            let mut links = self.links()?;
            for k in result["deletedKeys"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if let Some(l) = links.get_mut(split(k)?.0) {
                    l.sessions.remove(k);
                }
            }
            self.emit(json!({"type":"list.delta","upserts":[],"removes":result["deletedKeys"]}));
        }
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
                let mut tx = self.write(job, &self.call()).await?;
                tx.cli_stopped_abandoned(&op, &key).await?;
                tx.commit().await?;
            }
        }
        Ok(())
    }
}
