//! D24 adapter. Planning, authorization and journalling share the same
//! workbench lock as the queue pump. Device I/O runs after commit.
use super::*;
use contract::{Change, LaunchAction, Materialization};
use core_domain::domains::cli_environment::{self as env, sessions as contract};
use core_store::postgres::PgRead;

pub struct Environment {
    pub hub: Hub,
    pub audit: Arc<dyn super::super::cli_environment::Audit>,
}

impl contract::Executor for Hub {
    fn link(&self, wid: Uuid, device: &str) -> Option<contract::Link> {
        if self.0.job.wid() != wid {
            return None;
        }
        let links = self.links().ok()?;
        let l = links.get(device)?;
        Some(contract::Link {
            socket: l.socket,
            features: l.cap.features.clone().unwrap_or_default(),
            syncing: !l.installed || !l.ready,
        })
    }
    fn op<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        source: Uuid,
        socket: Uuid,
        op: env::Operation<'a>,
        call: &'a Call,
    ) -> Pending<'a, Value> {
        Box::pin(async move {
            self.op_pinned(
                ctx,
                &format!("environment:{}:{source}", op.device),
                (op.device, Some(socket)),
                op.name,
                op.args,
                call,
            )
            .await
        })
    }
    fn receipt<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        device: &'a str,
        socket: Uuid,
        source: Uuid,
        call: &'a Call,
    ) -> Pending<'a, contract::ReceiptStatus> {
        Box::pin(async move {
            self.check(ctx)?;
            call.check()?;
            let current = || {
                self.link(ctx.wid(), device)
                    .is_some_and(|link| link.socket == socket && !link.syncing)
            };
            if !current() {
                return Ok(contract::ReceiptStatus::Unavailable);
            }
            let result = self
                .0
                .store
                .read(ctx)
                .await?
                .cli_environment_receipt(device, socket, source, &self.0.cipher)
                .await?;
            call.check()?;
            Ok(if current() {
                result
            } else {
                contract::ReceiptStatus::Unavailable
            })
        })
    }
    fn publish(&self, wid: Uuid, device: &str, event: Value) {
        if wid == self.0.job.wid() && event["deviceId"].as_str().is_none_or(|d| d == device) {
            if event["type"] == "cli.accounts"
                && let Some(rows) = event["accounts"].as_array()
            {
                self.update_link_accounts(device, rows);
            }
            self.emit(event);
        }
    }
    fn capability(&self, wid: Uuid, device: &str, socket: Uuid, capability: Value) {
        if wid == self.0.job.wid()
            && let Some(cap) = CliAgentsCapability::parse(&capability)
            && let Ok(mut links) = self.links()
            && let Some(l) = links.get_mut(device).filter(|l| l.socket == socket)
        {
            l.cap = cap;
        }
    }
}
impl contract::Sessions<PgRead, PgWrite> for Environment {
    fn referenced<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        device: &'a str,
        id: &'a str,
    ) -> Pending<'a, bool> {
        Box::pin(tx.cli_account_referenced(device, id, &self.hub.0.cipher))
    }
    fn cwd<'a>(&'a self, tx: &'a mut PgRead, key: &'a str) -> Pending<'a, Option<String>> {
        Box::pin(async move {
            Ok(tx
                .cli_list(Some(key))
                .await?
                .first()
                .and_then(|s| s["cwd"].as_str().map(str::to_owned)))
        })
    }
    fn parent<'a>(&'a self, tx: &'a mut PgWrite, key: &'a str) -> Pending<'a, contract::Parent> {
        Box::pin(tx.cli_parent(key))
    }
    fn branch<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        parent: contract::Parent,
        request: contract::Branch<'a>,
        fingerprint: String,
    ) -> Pending<'a, Value> {
        Box::pin(tx.cli_branch(parent, request, fingerprint))
    }
    fn apply<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        request: contract::SwitchRequest<'a>,
        call: &'a Call,
    ) -> Pending<'a, contract::Switched> {
        Box::pin(self.switch_account(ctx, request, call))
    }
    fn materialize<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        request: contract::TerminalRequest<'a>,
        call: &'a Call,
    ) -> Pending<'a, Value> {
        Box::pin(self.launch_terminal(ctx, request, call))
    }
}

impl Environment {
    async fn switch_account(
        &self,
        ctx: &WorkspaceContext,
        request: contract::SwitchRequest<'_>,
        call: &Call,
    ) -> Result<contract::Switched> {
        let h = &self.hub;
        let (device, _) = split(request.key)?;
        let mut tx = h.write(ctx, call).await?;
        tx.cli_connected(device, request.socket).await?;
        let (board, mut snapshot) = tx
            .cli_switch_snapshot(request.key, &h.0.cipher, false)
            .await?;
        let keys = tx.cli_board_keys(&board).await?;
        snapshot.active_team =
            board["kind"] == "worker" || !h.0.ext.workers(&mut tx, &keys, false).await?.is_empty();
        let link = contract::Executor::link(h, ctx.wid(), device)
            .ok_or(err(CliErrorCode::DeviceOffline))?;
        let accounts = tx.cli_accounts(device).await?;
        let plan = request.plan(&link, snapshot, &accounts)?;
        let id = string(&board, "id")?;
        if plan.change == Change::Noop {
            return Ok(contract::Switched {
                change: plan.change,
                session: tx.cli_view(id).await?,
            });
        }
        let mode = match plan.change {
            Change::Cancel => "cancel",
            Change::Bind => "bind",
            _ => plan.mode(),
        };
        let mut input = json!({"id":id,"key":plan.current,"expectedVersion":plan.version,"mode":mode,
            "accountId":plan.target["id"],"accountName":plan.target["name"]});
        if let Some(a) = &plan.previous {
            input["sourceAccountId"] = a["id"].clone();
            input["sourceAccountName"] = a["name"].clone();
        }
        if let Some(op) = &plan.abandon {
            input["expectedStartOpId"] = json!(op);
        }
        let change = format!(
            "switch:{}:{}:{}",
            id,
            plan.version,
            string(&plan.target, "id")?
        );
        let stop = plan.provisional.as_ref().or_else(|| {
            matches!(plan.change, Change::Native | Change::Handoff).then_some(&plan.current)
        });
        let _producer;
        if let Some(key) = stop {
            _producer = h
                .guard_boards(
                    &mut tx,
                    &change,
                    &[json!({"id":id,"version":plan.version})],
                    std::slice::from_ref(&change),
                )
                .await?;
            tx.commit().await?;
            let preparation = async {
                if plan.change == Change::Handoff {
                    input["handoffContext"] = json!(h.transfer_context(ctx, &board, call).await?);
                }
                let (_, r) = split(key)?;
                let stopped = h
                    .op_pinned(
                        ctx,
                        &change,
                        (device, Some(plan.socket)),
                        "stop_session",
                        json!({"ref":r,"force":plan.force}),
                        call,
                    )
                    .await?;
                if stopped["stopped"] != true {
                    return Err(err(CliErrorCode::Busy));
                }
                Ok(())
            }
            .await;
            if let Err(e) = preparation {
                _producer.finish().await?;
                return Err(e);
            }
            tx = h.write(&h.0.job, &h.call()).await?;
            tx.cli_release_boards(&change).await?;
            input["stoppedKey"] = json!(key);
            tx.cli_connected(device, plan.socket).await?;
            if !h.current(device, plan.socket) {
                return Err(err(CliErrorCode::Busy));
            }
        }
        let session = tx.cli_switch(&input, &h.0.cipher).await?;
        self.audit
            .record(
                &mut tx,
                "cli.switch_account",
                "cli_session",
                request.key,
                json!({"sessionId":request.actor,"accountId":plan.target["id"],"mode":mode}),
            )
            .await?;
        tx.commit().await?;
        h.forget_fresh_auto_context(request.key);
        h.forget_fresh_auto_context(&plan.current);
        h.overview_mark_workbench_dirty();
        h.sync_overview_best_effort(ctx).await;
        h.publish_board().await?;
        Ok(contract::Switched {
            change: plan.change,
            session,
        })
    }

    async fn launch_terminal(
        &self,
        ctx: &WorkspaceContext,
        request: contract::TerminalRequest<'_>,
        call: &Call,
    ) -> Result<Value> {
        let h = &self.hub;
        let (d, _) = split(request.key)?;
        let mut tx = h.write(ctx, call).await?;
        let view = tx
            .cli_terminal_view_for_launch(
                request.key,
                &h.0.cipher,
                request.options["permissions"].as_str(),
            )
            .await?;
        let current = contract::Executor::link(h, ctx.wid(), d);
        let (id, terminal) = view.unzip();
        let permissions = terminal.as_ref().and_then(|v| v.permissions.clone());
        let plan = match request.plan(terminal, current.as_ref())? {
            Materialization::Current(v) => return Ok(v),
            Materialization::Launch(plan) => plan,
        };
        let id = id.ok_or(CoreError::NotFound)?;
        if let LaunchAction::Reuse(key) = &plan.action {
            let mut result = json!({"key":key});
            if let Some(mode) = permissions {
                result["permissions"] = json!(mode);
            }
            return Ok(result);
        }
        tx.cli_connected(d, plan.socket).await?;
        let _producer;
        if let LaunchAction::CheckAndReplace(key) | LaunchAction::Restart(key) = &plan.action {
            let (_, r) = split(key)?;
            let source = format!("switch:terminal:{id}:{}:{}", plan.generation, plan.version);
            _producer = h
                .guard_boards(
                    &mut tx,
                    &source,
                    &[json!({"id":id,"version":plan.version})],
                    std::slice::from_ref(&source),
                )
                .await?;
            tx.commit().await?;
            let stopped = h
                .op_pinned(
                    ctx,
                    &source,
                    (d, Some(plan.socket)),
                    "stop_session",
                    json!({"ref":r,"force":false}),
                    call,
                )
                .await;
            match stopped {
                Ok(v) if v["stopped"] == true => {}
                Err(CoreError::Cli {
                    code: CliErrorCode::NotFound,
                    ..
                }) if matches!(plan.action, LaunchAction::CheckAndReplace(_)) => {}
                other => {
                    // Only a proven stop can release the plan directly. For
                    // every other outcome the receipt decides whether to reap.
                    _producer.finish().await?;
                    return Err(match other {
                        Err(
                            CoreError::UnknownEffect
                            | CoreError::Timeout
                            | CoreError::Cli {
                                code: CliErrorCode::Unknown,
                                ..
                            },
                        ) => CoreError::UnknownEffect,
                        Err(error) => error,
                        Ok(_) => err(CliErrorCode::Busy),
                    });
                }
            }
            tx = h.write(&h.0.job, &h.call()).await?;
            tx.cli_release_boards(&source).await?;
            tx.cli_connected(d, plan.socket).await?;
        }
        let op = tx
            .cli_prepare_terminal(&id, &plan, &h.0.cipher)
            .await?
            .ok_or(err(CliErrorCode::Busy))?;
        {
            let links = h.links()?;
            let l = links
                .get(d)
                .filter(|l| l.socket == plan.socket && l.ready)
                .ok_or(err(CliErrorCode::Busy))?;
            launch::validate(ctx, &l.cap, &op.op, &op.args)?;
        }
        let id = op.id.clone();
        let timeout = op.timeout;
        let notify = h.0.receipts.subscribe();
        h.commit_dispatch(tx, op, plan.socket, call).await?;
        let reply = h
            .wait_op(ctx, (d, plan.socket), &id, timeout, call, notify)
            .await?;
        let mut out = http::select(&reply, &["key", "permissions"]);
        out["applied"] = json!(plan.edited);
        h.overview_mark_workbench_dirty();
        h.sync_overview_best_effort(ctx).await;
        h.publish_board().await?;
        Ok(out)
    }
}
