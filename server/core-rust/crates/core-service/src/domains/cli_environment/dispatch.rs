use super::*;
use crate::http::jobs;
use core_domain::domains::sync_push::now_ms;
use core_store::domains::cli_environment::{Flow, Receipt};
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
    fn prune(&self, now: i64) {
        if let Ok(mut m) = self.0.lock() {
            m.retain(|_, (t, _)| *t > now);
        }
    }
    pub(super) fn set(&self, key: Key, flow: &Value) -> Result<()> {
        let now = now_ms();
        let until = if accounts::terminal(flow) {
            now + 60_000
        } else {
            flow["expiresAt"]
                .as_i64()
                .unwrap_or(now + 300_000)
                .min(now + 300_000)
        };
        let mut m = self.0.lock().map_err(|_| CoreError::Internal)?;
        if m.get(&key).is_none_or(|(_, v)| {
            !accounts::terminal(v) && v["updatedAt"].as_i64() <= flow["updatedAt"].as_i64()
        }) {
            m.insert(key, (until, flow.clone()));
        }
        Ok(())
    }
}
pub(super) async fn update_flow(
    r: &Request<'_>,
    dev: &str,
    socket: Uuid,
    flow: Value,
) -> Result<Value> {
    let id = text(&flow["flowId"], 128)?;
    let key = Key::new(r.ctx.wid(), dev, socket, id);
    let mut tx = r.state.store()?.write(r.ctx, r.write_fence()?).await?;
    tx.cli_environment_link(dev, socket).await?;
    let changed = tx.cli_update_flow(dev, socket, &flow).await?;
    tx.commit().await?;
    if changed {
        r.svc.flows.set(key, &flow)?;
    }
    let visible = r.flow(dev, id).await?;
    if visible["flow"].is_null() {
        return Err(cli(Code::Conflict, "登录流程已失效"));
    }
    if changed {
        r.svc.executor.publish(
            r.ctx.wid(),
            dev,
            json!({"type":"cli.auth","flow":visible["flow"]}),
        )
    }
    Ok(visible)
}
fn code(err: &CoreError) -> Code {
    match err {
        CoreError::Cli { code, .. } => *code,
        CoreError::Busy => Code::Busy,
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
        tx.lock_workflow().await?;
        let d = op.device;
        let a = &op.args;
        tx.cli_environment_link(d, socket).await?;
        if let Some(id) = a["id"].as_str()
            && matches!(op.name, "account_upsert" | "account_remove")
            && self.svc.sessions.referenced(&mut tx, d, id).await?
        {
            if op.name == "account_remove" {
                return Err(cli(
                    Code::Conflict,
                    "仍有会话或待交接记录绑定到该账号，请先切换或归档后再移除",
                ));
            }
            if a.get("configDir").is_some()
                || a.get("mainDir").is_some()
                || a.get("sharedHome").is_some()
                    && tx
                        .cli_accounts(d)
                        .await?
                        .iter()
                        .any(|x| x["id"] == id && x["sharedHome"] != a["sharedHome"])
            {
                return Err(cli(
                    Code::Conflict,
                    "该账号仍有绑定会话，仅支持修改名称；如需更改目录请新建账号",
                ));
            }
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
        if op.name == "git" {
            self.svc
                .audit
                .record(
                    &mut tx,
                    "cli.git",
                    "cli_session",
                    &format!("{d}:{}", text(&a["ref"], 208)?),
                    json!({"sessionId":self.actor}),
                )
                .await?;
        }
        let attempt = tx.cli_journal(source, self.actor, socket, op).await?;
        tx.commit().await?;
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
        store.validate(self.ctx, fence).await
    }
    async fn wake(&self, dev: &str) -> Result<()> {
        use crate::domains::devices::Gateway;
        use core_domain::domains::devices::Auxiliary;
        use core_store::postgres::Outcome;
        let gateway = self.state.service::<Gateway>()?;
        let store = self.state.store()?;
        let fence = self.write_fence()?;
        if !gateway
            .ports
            .views
            .wakeable(&mut store.read(self.ctx).await?, dev)
            .await?
        {
            return Ok(());
        }
        let mut tx = store.write(self.ctx, fence).await?;
        let key = tx
            .device_intent("device.wake", &self.ctx.request_id().to_string(), dev)
            .await?;
        let attempt = tx.device_claim(&key).await?;
        tx.commit().await?;
        let mut tx = store.write(self.ctx, fence).await?;
        tx.sending(&attempt).await?;
        tx.commit().await?;
        store.validate(self.ctx, fence).await?;
        let deadline = self
            .call
            .deadline
            .min(Instant::now() + Duration::from_secs(60));
        let result = timeout_at(
            deadline,
            gateway.ports.auxiliary.perform(
                self.ctx,
                key.as_str(),
                Auxiliary::Wake {
                    device: dev.into(),
                    wait_ms: 60_000,
                },
                self.call,
            ),
        )
        .await;
        let mut tx = store.write(self.ctx, fence).await?;
        tx.finish(
            &attempt,
            if matches!(result, Ok(Ok(_))) {
                Outcome::Sent("accepted")
            } else {
                Outcome::Unknown
            },
        )
        .await?;
        tx.commit().await?;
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
            // Failure to wake has the same public result as an offline computer.
            let _ = self.wake(dev).await;
        }
        let link = self.link(dev);
        let store = self.state.store()?;
        if name == "auth_cancel" {
            let id = text(&v["flowId"], 128)?;
            let socket = link.as_ref().map(|l| l.socket).unwrap_or_default();
            let mut tx = store.write(self.ctx, self.write_fence()?).await?;
            tx.cli_reserve_flow(
                &Flow {
                    device: dev,
                    socket,
                    actor: self.actor,
                    id,
                },
                name,
                &op.args,
            )
            .await?;
            tx.commit().await?;
            self.svc
                .flows
                .discard(&Key::new(self.ctx.wid(), dev, socket, id));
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
        self.reserve(source, link.socket, &op).await?;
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
            Err(e) => Err(
                if name.starts_with("auth_") || name.starts_with("account_") {
                    cli(code(e), "")
                } else {
                    e.clone()
                },
            ),
        };
        let mut tx = store.write(self.ctx, self.write_fence()?).await?;
        let changed = tx
            .cli_settle(dev, source, result.as_ref().err().map(code))
            .await?;
        if name == "harness_install" && changed {
            let mut info = json!({"sessionId":self.actor,"engine":engine,"ok":result.is_ok()});
            match &result {
                Ok(h) => info["version"] = h["version"].clone(),
                Err(e) => info["code"] = json!(code(e)),
            }
            self.svc
                .audit
                .record(&mut tx, "cli.harness_install_result", "device", dev, info)
                .await?;
        }
        if let Ok(data) = &result
            && data["accounts"].is_array()
        {
            tx.cli_replace_accounts(dev, link.socket, &data["accounts"])
                .await?;
        }
        tx.commit().await?;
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
            return update_flow(self, dev, link.socket, f.clone()).await;
        }
        if data["accounts"].is_array() {
            self.svc.executor.publish(
                self.ctx.wid(),
                dev,
                json!({"type":"cli.accounts","deviceId":dev,"accounts":data["accounts"]}),
            )
        }
        if (name == "harness_install" || name == "harness_status" && refresh)
            && let Ok(raw) = raw
            && raw["capability"].is_object()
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
            data["namedWorktrees"] = replies::aliases(rows, &data["worktrees"])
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

async fn reconcile(run: &jobs::Run, svc: &Services, row: Receipt) -> Result<()> {
    let call = Call {
        deadline: Instant::now() + Duration::from_secs(5),
        cancel: run.stop.clone(),
    };
    let found = timeout_at(
        call.deadline,
        svc.executor
            .receipt(&run.context, &row.device, row.source, &call),
    )
    .await;
    let (status, cap) = match found {
        Ok(Ok(Some(data))) => {
            match replies::result(&row.device, &row.name, row.engine.as_deref(), &data) {
                Ok(_) => (None, data.get("capability").cloned()),
                Err(CoreError::Cli {
                    code: Code::CliMissing,
                    ..
                }) => (Some(Code::CliMissing), None),
                Err(_) => (Some(Code::Unknown), None),
            }
        }
        Ok(Err(CoreError::Cli { code, .. })) => (Some(code), None),
        _ => (Some(Code::Unknown), None),
    };
    let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
    let changed = tx.cli_settle(&row.device, row.source, status).await?;
    tx.commit().await?;
    if changed
        && row.name == "harness_install"
        && let Some(c) = cap
        && let Some(l) = svc.executor.link(run.context.wid(), &row.device)
        && l.socket == row.socket
    {
        svc.executor
            .capability(run.context.wid(), &row.device, l.socket, c)
    }
    Ok(())
}
pub const JOBS: &[jobs::Job] = &[jobs::Job {
    name: "cli_environment.receipts",
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::Due,
    stop: jobs::Stop::Cancel,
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
