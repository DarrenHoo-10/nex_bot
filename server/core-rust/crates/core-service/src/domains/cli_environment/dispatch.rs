use super::*;
mod recovery;
use crate::http::jobs;
use core_domain::domains::sync_push::now_ms;
use core_store::domains::cli_environment::{Flow, Receipt};
pub(super) use recovery::reconcile;
use std::{collections::HashMap, sync::Mutex, time::Duration};
use tokio::time::{Instant, timeout_at};

#[derive(Hash, PartialEq, Eq)]
pub(super) struct Key(Uuid, String, Uuid, String);
impl Key {
    pub(super) fn new(w: Uuid, dev: &str, socket: Uuid, f: &str) -> Self {
        Self(w, dev.into(), socket, f.into())
    }
}
#[derive(Default)]
pub struct Flows(Mutex<HashMap<Key, (i64, Value)>>);
impl Flows {
    fn get(&self, key: &Key) -> Option<Value> {
        self.0
            .lock()
            .ok()?
            .get(key)
            .filter(|(t, _)| *t > now_ms())
            .map(|(_, v)| v.clone())
    }
    fn discard(&self, key: &Key) {
        if let Ok(mut map) = self.0.lock() {
            map.remove(key);
        }
    }
    fn disconnected(&self, wid: Uuid, device: &str, socket: Uuid) -> Result<()> {
        self.0
            .lock()
            .map_err(|_| CoreError::Internal)?
            .retain(|k, _| !(k.0 == wid && k.1 == device && k.2 == socket));
        Ok(())
    }
    fn prune(&self, now: i64) {
        if let Ok(mut m) = self.0.lock() {
            m.retain(|_, (t, _)| *t > now);
        }
    }
    pub(super) fn set(&self, key: Key, flow: &Value) -> Result<()> {
        let now = now_ms();
        let until = flow["expiresAt"]
            .as_i64()
            .filter(|at| *at > now)
            .ok_or(CoreError::Invalid)?;
        let mut m = self.0.lock().map_err(|_| CoreError::Internal)?;
        if m.get(&key).is_none_or(|(_, v)| {
            !accounts::terminal(v) && v["updatedAt"].as_i64() <= flow["updatedAt"].as_i64()
        }) {
            m.insert(key, (until, flow.clone()));
        }
        Ok(())
    }
}
fn code(err: &CoreError) -> Code {
    match err {
        CoreError::Cli { code, .. } => *code,
        CoreError::Invalid => Code::Invalid,
        CoreError::NotFound => Code::NotFound,
        CoreError::Conflict => Code::Conflict,
        _ => Code::Unknown,
    }
}
impl Request<'_> {
    pub(super) async fn flow(&self, dev: &str, id: &str) -> Result<Value> {
        let Some(link) = self.link(dev) else {
            return Ok(json!({"flow":null}));
        };
        let key = Key::new(self.ctx.wid(), dev, link.socket, id);
        let f = Flow {
            device: dev,
            socket: link.socket,
            actor: self.actor,
            id,
        };
        let visible = self
            .state
            .store()?
            .read(self.ctx)
            .await?
            .cli_visible_flow(&f)
            .await?;
        Ok(json!({"flow":if visible{self.svc.flows.get(&key)}else{None}}))
    }
    async fn reserve(&self, source: Uuid, socket: Uuid, op: &Operation<'_>) -> Result<()> {
        let mut tx = self
            .state
            .store()?
            .write(self.ctx, self.write_fence()?)
            .await?;
        let d = op.device;
        let a = &op.args;
        tx.cli_environment_link(d, socket).await?;
        if let Some(id) = a["id"].as_str()
            && matches!(op.name, "account_upsert" | "account_remove")
        {
            let revision = tx.cli_account_revision(d, id).await?;
            let referenced = self.svc.sessions.referenced(&mut tx, d, id).await?;
            if referenced && op.name == "account_remove" {
                return Err(cli(
                    Code::Conflict,
                    "仍有会话或待交接记录绑定到该账号，请先切换或归档后再移除",
                ));
            }
            if referenced
                && (a.get("configDir").is_some()
                    || a.get("mainDir").is_some()
                    || a.get("sharedHome").is_some()
                        && tx
                            .cli_accounts(d)
                            .await?
                            .iter()
                            .any(|x| x["id"] == id && x["sharedHome"] != a["sharedHome"]))
            {
                return Err(cli(
                    Code::Conflict,
                    "该账号仍有绑定会话，仅支持修改名称；如需更改目录请新建账号",
                ));
            }
            tx.cli_validate_account_revision(d, id, revision).await?;
        }
        if let Some(id) = a["flowId"].as_str()
            && op.name != "auth_cancel"
        {
            tx.cli_reserve_flow(
                &Flow {
                    device: d,
                    id,
                    actor: self.actor,
                    socket,
                },
                op.name,
                a,
            )
            .await?;
        }
        let action = match op.name {
            "account_upsert" => Some("cli.account_upsert"),
            "account_remove" => Some("cli.account_remove"),
            "account_set_default" => Some("cli.account_default"),
            "account_shell_import" => Some("cli.account_shell_import"),
            "auth_start" => Some("cli.auth_start"),
            "auth_submit" => Some("cli.auth_submit"),
            "harness_install" => Some("cli.harness_install"),
            "harness_upgrade" => Some("cli.harness_upgrade"),
            _ => None,
        };
        if let Some(action) = action {
            let mut info = fields(a, &["engine", "accountId", "method", "flowId"]);
            info["sessionId"] = json!(self.actor);
            if let Some(id) = a.get("id") {
                info[if op.name == "account_upsert" {
                    "id"
                } else {
                    "accountId"
                }] = id.clone()
            }
            if let Some(ids) = a["ids"].as_array() {
                info["count"] = json!(ids.len())
            }
            self.svc
                .audit
                .record(&mut tx, action, "device", d, info)
                .await?;
        }
        let attempt = tx.cli_journal(source, self.actor, socket, op).await?;
        tx.commit().await?;
        let arm = async {
            self.call.check()?;
            let store = self.state.store()?;
            let fence = self.write_fence()?;
            let mut tx = store.write(self.ctx, fence).await?;
            tx.cli_environment_link(d, socket).await?;
            if op.name != "auth_cancel"
                && let Some(id) = a["flowId"].as_str()
                && !tx
                    .cli_visible_flow(&Flow {
                        device: d,
                        socket,
                        actor: self.actor,
                        id,
                    })
                    .await?
            {
                return Err(cli(Code::Conflict, "登录流程已失效"));
            }
            tx.sending_for(
                &attempt,
                Duration::from_millis(op.deadline_ms as u64 + 5000),
            )
            .await?;
            tx.commit().await?;
            store.validate(self.ctx, fence).await?;
            self.call.check()?;
            if !self
                .link(d)
                .is_some_and(|link| link.socket == socket && !link.syncing)
            {
                return Err(cli(Code::DeviceOffline, ""));
            }
            Ok(())
        }
        .await;
        if let Err(error) = arm {
            let row = Receipt {
                device: d.into(),
                socket,
                actor: self.actor.into(),
                source,
                name: op.name.into(),
                engine: op.args["engine"].as_str().map(str::to_owned),
            };
            recovery::abort(self, &row).await?;
            return Err(error);
        }
        Ok(())
    }
    pub(super) async fn send(&self, route: &str, v: &Value) -> Result<Value> {
        let mut op = Operation::parse(route, v)?;
        let dev = op.device;
        let name = op.name;
        if v.get("deviceId").is_some_and(|x| x != dev) {
            return Err(invalid());
        }
        if self.link(dev).is_none()
            && matches!(
                name,
                "dirs"
                    | "account_upsert"
                    | "account_remove"
                    | "account_set_default"
                    | "account_shell_import"
                    | "auth_start"
                    | "harness_install"
                    | "harness_upgrade"
            )
        {
            // Dirs is a read. Only its offline wake capability needs a fence.
            // Leave time for the actual RPC and its local settlement.
            let store = self.state.store()?;
            let owned;
            let fence = match self.fence {
                Some(f) => f,
                None => {
                    owned = self.ctx.claim(store, self.call).await?;
                    &owned
                }
            };
            let wake = Call {
                deadline: self
                    .call
                    .deadline
                    .min(Instant::now() + Duration::from_secs(45)),
                cancel: self.call.cancel.child_token(),
            };
            let _ = crate::domains::devices::Gateway::wake_for_cli(
                self.state,
                self.ctx,
                fence,
                &self.ctx.request_id().to_string(),
                dev,
                &wake,
            )
            .await;
            self.call.check()?;
        }
        let link = self.link(dev);
        let store = self.state.store()?;
        if name == "auth_cancel" {
            let id = text(&v["flowId"], 128)?;
            let mut tx = store.write(self.ctx, self.write_fence()?).await?;
            let original = tx.cli_cancel_flow(dev, id, self.actor).await?;
            tx.commit().await?;
            let Some((old, active)) = original else {
                return Ok(json!({"ok":true}));
            };
            self.svc
                .flows
                .discard(&Key::new(self.ctx.wid(), dev, old, id));
            if !active
                || link
                    .as_ref()
                    .is_none_or(|l| l.syncing || !l.has("accounts"))
            {
                return Ok(json!({"ok":true}));
            }
        }
        let Some(link) = link else {
            if name == "git" {
                return Ok(json!({"source":"failed","error":Code::DeviceOffline.details().2}));
            }
            return Err(cli(Code::DeviceOffline, ""));
        };
        link.ready()?;
        op.negotiate(&link.features)?;
        let source = self.ctx.request_id();
        let read = op.read_only();
        let sensitive = name.starts_with("auth_")
            || name.starts_with("account_")
            || name.starts_with("harness_");
        if read {
            store
                .read(self.ctx)
                .await?
                .cli_environment_link(dev, link.socket)
                .await?;
        } else if let Err(e) = self.reserve(source, link.socket, &op).await {
            if name == "auth_cancel" && matches!(code(&e), Code::DeviceOffline | Code::Busy) {
                return Ok(json!({"ok":true}));
            }
            return Err(e);
        }
        if name == "git" {
            let fence = self.ctx.claim(store, self.call).await?;
            let mut audit = store.write(self.ctx, &fence).await?;
            self.svc
                .audit
                .record(
                    &mut audit,
                    "cli.git",
                    "cli_session",
                    text(&v["key"], 344)?,
                    json!({"sessionId":self.actor}),
                )
                .await?;
            audit.commit().await?;
        }
        let engine = op.args["engine"].as_str().map(str::to_owned);
        let refresh = op.args["refresh"] == true;
        let deadline = self
            .call
            .deadline
            .min(Instant::now() + Duration::from_millis(op.deadline_ms as u64 + 5000));
        let raw = timeout_at(
            deadline,
            self.svc
                .executor
                .op(self.ctx, source, link.socket, op, self.call),
        )
        .await
        .unwrap_or(Err(CoreError::UnknownEffect));
        let result = match &raw {
            Ok(data) => replies::result(dev, name, engine.as_deref(), data).map_err(|e| {
                if code(&e) == Code::Invalid {
                    cli(Code::Unknown, "")
                } else {
                    e
                }
            }),
            Err(CoreError::Busy) => Err(CoreError::Busy),
            // Device diagnostics may contain short tokens or local paths.
            // Retain only exact, known copy and use the shared CLI messages otherwise.
            Err(CoreError::Cli {
                code: Code::Conflict,
                message,
            }) if name == "account_remove" && message == "目录与已有账号冲突" => {
                Err(cli(Code::Conflict, "目录与已有账号冲突"))
            }
            Err(e) => Err(if sensitive {
                cli(code(e), "")
            } else {
                e.clone()
            }),
        };
        let mut accepted = read;
        if !read {
            let row = Receipt {
                source,
                device: dev.into(),
                socket: link.socket,
                actor: self.actor.into(),
                name: name.into(),
                engine: engine.clone(),
            };
            accepted = recovery::finish(self, &row, &result).await?;
        }
        if name == "auth_cancel" {
            return Ok(json!({"ok":true}));
        }
        if name == "git"
            && let Err(e) = &result
        {
            match code(e) {
                Code::DeviceOffline | Code::Unknown => {
                    return Ok(json!({"source":"failed","error":code(e).details().2}));
                }
                Code::Invalid => {
                    return Ok(
                        json!({"source":"failed","error":"电脑端版本过旧，升级后可查看更改"}),
                    );
                }
                _ => {}
            }
        }
        let mut data = result?;
        if let Some(f) = data.get("flow") {
            check(f["flowId"] == v["flowId"])?;
            let visible = self.flow(dev, text(&f["flowId"], 128)?).await?;
            if visible["flow"].is_null() {
                return Err(cli(Code::Conflict, "登录流程已失效"));
            }
            return Ok(visible);
        }
        if accepted
            && (name == "harness_install" || name == "harness_status" && refresh)
            && let Ok(raw) = raw
            && raw["capability"].is_object()
            && self
                .link(dev)
                .is_some_and(|l| l.socket == link.socket && !l.syncing)
        {
            self.svc.executor.capability(
                self.ctx.wid(),
                dev,
                link.socket,
                raw["capability"].clone(),
            );
        }
        if name == "branches" && data["git"] == true {
            let root = data["worktrees"][0]["path"]
                .as_str()
                .unwrap_or(absolute(&v["cwd"])?)
                .to_string();
            let rows = store
                .read(self.ctx)
                .await?
                .cli_worktrees(Some(dev), Some(&root))
                .await?;
            data["repoRoot"] = json!(root);
            data["namedWorktrees"] =
                replies::aliases(rows, &data["worktrees"], data["worktreesTruncated"] == true)
        }
        if name == "git" {
            let mut tx = store.read(self.ctx).await?;
            let path = match data["worktree"].as_str() {
                Some(p) => Some(p.to_owned()),
                None => {
                    self.svc
                        .sessions
                        .cwd(&mut tx, text(&v["key"], 344)?)
                        .await?
                }
            };
            if let Some(p) = path
                && let Some(alias) = tx.cli_alias(dev, &p).await?
            {
                data["worktreeName"] = alias["name"].clone()
            }
        }
        Ok(data)
    }
}

pub const JOBS: &[jobs::Job] = &[jobs::Job {
    name: "cli_environment.receipts",
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::Due,
    stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
    wake_topics: &["cli_environment.receipts"],
    run: |run| {
        Box::pin(async move {
            let svc = run.state.service::<Services>()?;
            let store = run.state.store()?;
            let now = now_ms();
            svc.flows.prune(now);
            let rows = store.read(&run.context).await?.cli_unresolved(now).await?;
            let full = rows.len() == 32;
            let mut failed = false;
            for row in rows {
                // Per-row transactions keep an unavailable receipt from rolling back its peers.
                if reconcile(&run, &svc, row).await.is_err() {
                    failed = true;
                    eprintln!("WARN: CLI receipt reconciliation failed")
                }
            }
            let mut tx = store.write(&run.context, &run.fence).await?;
            let more = tx.cli_prune(now).await?;
            tx.commit().await?;
            Ok(Some(
                Instant::now()
                    + Duration::from_secs(if failed {
                        1
                    } else if more || full {
                        0
                    } else {
                        10
                    }),
            ))
        })
    },
}];
impl Services {
    /// D25 calls after detaching a specific socket, including replacement
    /// by another socket for the same device. Do not revoke newer flows.
    pub async fn on_disconnect(
        &self,
        state: &AppState,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        device: &str,
        socket: Uuid,
    ) -> Result<()> {
        loop {
            let mut tx = state.store()?.write(ctx, fence).await?;
            let closed = tx.cli_disconnect_flows(device, socket).await?;
            tx.commit().await?;
            self.flows.disconnected(ctx.wid(), device, socket)?;
            let more = closed.len() == 64;
            for flow in closed {
                self.executor
                    .publish(ctx.wid(), device, json!({"type":"cli.auth","flow":flow}));
            }
            if !more {
                return Ok(());
            }
        }
    }
    /// D25 calls on a newly synchronized link. Only parked receipt
    /// lookups for this device are resumed, never their original RPCs.
    pub async fn on_ready(
        &self,
        state: &AppState,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        device: &str,
        socket: Uuid,
    ) -> Result<()> {
        loop {
            if !self
                .executor
                .link(ctx.wid(), device)
                .is_some_and(|l| l.socket == socket && !l.syncing)
            {
                return Err(cli(Code::DeviceOffline, ""));
            }
            let mut tx = state.store()?.write(ctx, fence).await?;
            let more = tx.cli_rearm(device, socket).await?;
            tx.commit().await?;
            if !more {
                return Ok(());
            }
        }
    }
}
