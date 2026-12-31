use super::*;
use core_store::domains::teams::WorkerHistory;
use std::collections::HashSet;

fn batch(body: &Value) -> Result<Vec<(&str, i64)>> {
    let items = body["items"]
        .as_array()
        .filter(|items| (1..=50).contains(&items.len()))
        .ok_or(CoreError::Invalid)?;
    let mut seen = HashSet::new();
    items
        .iter()
        .map(|item| {
            let key = string(item, "key")?;
            split(key)?;
            if !seen.insert(key) {
                return Err(CoreError::Invalid);
            }
            let at = item["lastActivityAt"]
                .as_i64()
                .filter(|at| (1..=9_007_199_254_740_991).contains(at))
                .ok_or(CoreError::Invalid)?;
            Ok((key, at))
        })
        .collect()
}

// The device may have completed a previous archive/restore after its HTTP
// waiter was gone. Once the durable guard and unresolved op have cleared,
// the current synchronized directory is authoritative in both directions.
fn snapshot_archived(item: &Value, live: &Value) -> Option<bool> {
    let eligible = live["key"] == item["key"]
        && live["engine"] == item["engine"]
        && live["lastActivityAt"] == item["lastActivityAt"]
        && live["state"] == "stopped"
        && live["online"] == true
        && live["hidden"] != true
        && live["workerSpace"].is_null()
        && matches!(live["writerUnknown"], Value::Null | Value::Bool(false))
        && live["waitingFor"].is_null()
        && live["liveIn"].is_null()
        && live["sendVia"].is_null()
        && live["terminal"].is_null()
        && live["sideOf"].is_null();
    if !eligible {
        return None;
    }
    match live.get("archived") {
        None => Some(false),
        Some(value) => value.as_bool(),
    }
}

impl Hub {
    fn worker_history_archived(&self, row: &WorkerHistory) -> Result<Option<bool>> {
        let key = string(&row.item, "key")?;
        let Some((device, _)) = session_key(key) else {
            return Ok(None);
        };
        if self.typing(key)?
            || self
                .0
                .streams
                .lock()
                .map_err(|_| CoreError::Internal)?
                .watchers
                .contains_key(key)
        {
            return Ok(None);
        }
        Ok(self
            .links()?
            .get(device)
            .filter(|link| {
                link.socket == row.socket
                    && link.installed
                    && link.ready
                    && link.cap.has("sessionManage")
                    && link.cap.has("workerHistoryV1")
            })
            .and_then(|link| link.sessions.get(key))
            .and_then(|live| snapshot_archived(&row.item, live)))
    }

    pub(super) async fn worker_history(
        &self,
        ctx: &WorkspaceContext,
        body: &Value,
        call: &Call,
    ) -> Result<Value> {
        let archive = match string(body, "action")? {
            "preview" => {
                let rows = self
                    .0
                    .store
                    .read(ctx)
                    .await?
                    .team_worker_history(None)
                    .await?;
                let mut items = Vec::new();
                for mut row in rows {
                    if let Some(archived) = self.worker_history_archived(&row)? {
                        row.item["archived"] = json!(archived);
                        items.push(row.item);
                    }
                }
                return Ok(json!({"items": items}));
            }
            "archive" => true,
            "restore" => false,
            _ => return Err(CoreError::Invalid),
        };
        // Validate the whole request before the first operation. Qualify each
        // key independently just before dispatch, never from the preview.
        let items = batch(body)?;
        // The client waits 120s even though the server's Long timeout is
        // longer. Stop admitting new work early enough for one last receipt
        // and leave room to return every unattempted key for a safe retry.
        let start = Instant::now();
        let respond_by = call.deadline.min(start + Duration::from_secs(110));
        let budget = respond_by
            .saturating_duration_since(start)
            .saturating_sub(Duration::from_secs(1));
        let settle_by = start + budget;
        let reserve = Duration::from_secs(30).min(budget / 3);
        let dispatch = Call {
            deadline: settle_by - reserve,
            cancel: call.cancel.clone(),
        };
        let mut succeeded = Vec::new();
        let mut failed = Vec::new();
        for (key, at) in items {
            if dispatch.check().is_ok()
                && matches!(
                    tokio::time::timeout_at(
                        settle_by,
                        self.change_worker(ctx, key, at, archive, &dispatch),
                    )
                    .await,
                    Ok(Ok(()))
                )
            {
                succeeded.push(key);
            } else {
                failed.push(key);
            }
        }
        if !succeeded.is_empty() {
            // A notification failure must not hide already committed results.
            let _ = tokio::time::timeout_at(respond_by, async {
                self.sync_overview_best_effort(ctx).await;
                self.publish_board().await
            })
            .await;
        }
        Ok(json!({"succeeded": succeeded, "failed": failed}))
    }

    async fn change_worker(
        &self,
        ctx: &WorkspaceContext,
        key: &str,
        at: i64,
        archive: bool,
        call: &Call,
    ) -> Result<()> {
        call.check()?;
        let (device, reference) = split(key)?;
        let mut tx = self.write(ctx, call).await?;
        let row = tx.team_lock_worker_history(key).await?;
        if row.item["lastActivityAt"] != at || self.worker_history_archived(&row)? != Some(!archive)
        {
            return Err(CoreError::Conflict);
        }

        // A normal lifecycle plan expands lead keys, children and segments.
        // Pin just this one verified native key and reserve its archive op
        // in the same transaction as the board guard and eligibility check.
        let plan = [json!({"id":row.board,"version":row.version})];
        let socket = row.socket;
        let guard = format!("board:{}", Uuid::new_v4());
        let source = format!("lifecycle:{guard}");
        let producer = Uuid::new_v4();
        tx.cli_own_boards(&guard, &plan, producer, std::slice::from_ref(&source))
            .await?;
        let args = json!({"ref":reference,"archived":archive,"workerHistoryAt":at});
        let timeout = timeout_ms("archive");
        let req = Operation {
            source: &source,
            actor: ctx.session().map_or("core", |s| s.id.as_str()),
            device,
            socket,
            op: "archive",
            args: &args,
            timeout,
            via: None,
        };
        let Reservation::New(id) = tx.cli_reserve(&req, &self.0.cipher).await? else {
            return Err(CoreError::Conflict);
        };
        // Transfer ownership to the unresolved receipt before committing.
        // cli_reply updates this board and releases its guard atomically,
        // even when the HTTP waiter times out or the device reconnects.
        tx.cli_end_producer(Some(producer), self.0.boot_ms).await?;
        let hub = self.clone();
        tx.check_before_commit(Arc::new(move || {
            if hub.worker_history_archived(&row)? == Some(!archive) {
                Ok(())
            } else {
                Err(CoreError::Conflict)
            }
        }));
        let notify = self.0.receipts.subscribe();
        let op = Dispatch {
            device: device.into(),
            id: id.clone(),
            op: "archive".into(),
            args,
            timeout,
        };
        self.commit_dispatch(tx, op, socket, call).await?;
        self.wait_op(ctx, (device, socket), &id, timeout, &self.call(), notify)
            .await?;
        if archive {
            self.forget_fresh_auto_context(key);
        }
        self.overview_mark_workbench_dirty();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_the_whole_batch_before_dispatch() {
        let mut items = (0..50)
            .map(|i| json!({"key":format!("dev:pi:{i}"),"lastActivityAt":1}))
            .collect::<Vec<_>>();
        assert_eq!(batch(&json!({"items":items})).unwrap().len(), 50);
        items.push(json!({"key":"dev:pi:extra","lastActivityAt":1}));
        assert!(batch(&json!({"items":items})).is_err());
        for invalid in [
            json!([]),
            json!([{"key":"board","lastActivityAt":1}]),
            json!([{"key":"dev:pi:a"}]),
            json!([{"key":"dev:pi:a","lastActivityAt":1.5}]),
            json!([items[0], items[0]]),
        ] {
            assert!(batch(&json!({"items":invalid})).is_err());
        }
    }

    #[test]
    fn only_unoccupied_matching_snapshots_are_candidates() {
        let item = json!({"key":"d:pi:test","engine":"pi","lastActivityAt":1,"archived":false});
        let mut live = item.clone();
        live["state"] = json!("stopped");
        live["online"] = json!(true);
        assert_eq!(snapshot_archived(&item, &live), Some(false));
        live["archived"] = json!(true);
        assert_eq!(snapshot_archived(&item, &live), Some(true));
        live.as_object_mut().unwrap().remove("archived");
        assert_eq!(snapshot_archived(&item, &live), Some(false));
        for (field, value) in [
            ("workerSpace", json!(true)),
            ("online", json!(false)),
            ("state", json!("running")),
            ("state", json!("waiting")),
            ("state", json!("idle")),
            ("writerUnknown", json!(true)),
            ("liveIn", json!("desktop")),
            ("sendVia", json!("rpc")),
            ("waitingFor", json!("permission")),
            ("lastActivityAt", json!(2)),
            ("archived", json!("unknown")),
        ] {
            let mut changed = live.clone();
            changed[field] = value;
            assert_eq!(snapshot_archived(&item, &changed), None, "{field}");
        }
    }
}
