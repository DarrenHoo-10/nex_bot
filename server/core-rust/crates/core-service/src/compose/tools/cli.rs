//! Assistant broker handlers for `cli.*`:
//! - `cli.status`: transactional `CliLocal` handlers using D23/D13 scope + live `Hub` snapshot.
//! - `cli.list` and `cli.read`: scoped sessions and transcript pages with ownership checks.
//! - `cli.start`, `cli.send`, `cli.review`, `cli.approve`, `cli.interrupt`:
//!   `CliRemote` handlers wired to D23/D25 and `ConfirmedCliSender::cli_send_confirmed`.
use super::CliServices as Services;
use super::*;
use core_store::{
    Store, WriteTx,
    domains::teams::{BotCallInfo, BotFinance, BotListScope},
};

#[derive(Clone, PartialEq, Eq)]
struct VerifiedFinance {
    facts: BotFinance,
    proof: Arc<domains::finance::VerifiedDelegation>,
}

struct CheckedCall {
    info: BotCallInfo,
    finance: Option<VerifiedFinance>,
}

impl std::ops::Deref for CheckedCall {
    type Target = BotCallInfo;
    fn deref(&self) -> &Self::Target {
        &self.info
    }
}

async fn finance_proof(
    services: &Services,
    op: &Operation,
    call: &Call,
) -> Result<Option<VerifiedFinance>> {
    call.check()?;
    let proof = services
        .store
        .read(&services.job)
        .await?
        .bot_finance(&op.task)
        .await?;
    if let Some(facts) = proof {
        let api = services
            .finance
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .ok_or(CoreError::Forbidden)?;
        if api.stock.instance != facts.instance {
            return Err(CoreError::Forbidden);
        }
        let fence = services.job.claim(&services.store, call).await?;
        let proof = api
            .verify_task_delegation(
                &services.store,
                &services.job,
                &fence,
                &op.task,
                &facts.session,
                call,
            )
            .await
            .map_err(|e| match e {
                CoreError::Unauthorized
                | CoreError::Identity {
                    status: 401 | 403, ..
                }
                | CoreError::Legacy {
                    status: 401 | 403, ..
                } => CoreError::Forbidden,
                other => other,
            })?;
        let (stamp, version) = facts.binding_version();
        if !proof.matches(&facts.session, &facts.instance, stamp, version) {
            return Err(CoreError::Forbidden);
        }
        call.check()?;
        return Ok(Some(VerifiedFinance {
            facts,
            proof: Arc::new(proof),
        }));
    }
    Ok(None)
}
use core_domain::domains::{sync_push::now_ms, teams::Snapshot};

mod args;
mod dispatch;
mod media;
mod read;
mod status;
#[cfg(test)]
mod tests;

pub(super) const ENTRIES: &[Entry] = &[
    cli_local("cli.status", Task, Direct, handle_status),
    cli_remote("cli.list", Task, Direct, handle_list),
    cli_remote("cli.read", Task, Direct, read::handle),
    cli_remote("cli.start", Task, ToolGate::Standard, handle_mutation),
    cli_remote("cli.send", Task, ToolGate::Standard, handle_mutation),
    cli_remote("cli.review", Task, Direct, handle_mutation),
    cli_remote("cli.approve", Task, Direct, handle_mutation),
    cli_remote("cli.interrupt", Task, ToolGate::Standard, handle_mutation),
];

fn handle_status<'a>(
    services: &'a Services,
    w: &'a Workspace,
    tx: &'a mut PgWrite,
    c: ToolContext<'a>,
) -> Pending<'a, Value> {
    Box::pin(async move {
        let v = Value::Object(c.operation.args.clone());
        args::validate_cli_tool_args("cli.status", &v)?;
        let live = services.hub.team_snapshot(&services.job)?;
        let facts = Snapshot {
            synced: true,
            devices: live["devices"].as_array().cloned().unwrap_or_default(),
            sessions: serde_json::from_value(live["sessions"].clone()).unwrap_or_default(),
            ..Default::default()
        };
        let items = tx
            .team_bot_status(&services.cipher, &w.bridge(), &facts, &c.operation.task, &v)
            .await?;
        let detail = v["dispatchId"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
            || v["key"].as_str().is_some_and(|s| !s.trim().is_empty());
        Ok(status::format_status(items, &live, detail, now_ms()))
    })
}

fn handle_list<'a>(
    services: &'a Services,
    op: &'a Operation,
    call: &'a Call,
) -> Pending<'a, Dispatch> {
    Box::pin(async move {
        Ok(match list(services, op, call).await {
            Ok(v) => dispatch::ok_dispatch(&op.call_id, v),
            Err(e) => dispatch::error_to_dispatch(&op.call_id, e),
        })
    })
}

async fn list(services: &Services, op: &Operation, call: &Call) -> Result<Value> {
    let v = Value::Object(op.args.clone());
    args::validate_cli_tool_args("cli.list", &v)?;
    let only = v["deviceId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let (info, scope, mut stored) = list_snapshot(services, op, call, only, None).await?;
    let scope = if info.finance.is_some() {
        // The first transaction is closed before asking G again. Re-read W under
        // the original caller and run. Never publish a stale or newly widened list.
        let (_, current, mut fresh) = list_snapshot(services, op, call, only, Some(&info)).await?;
        let allowed: std::collections::HashSet<_> = stored
            .iter()
            .filter(|s| list_visible(s, &scope, only))
            .filter_map(|s| s["key"].as_str())
            .collect();
        fresh.retain(|s| s["key"].as_str().is_some_and(|key| allowed.contains(key)));
        stored = fresh;
        current
    } else {
        scope
    };
    let live = services.hub.team_snapshot(&services.job)?;
    Ok(format_list(&info, &scope, only, stored, &live))
}

async fn list_snapshot(
    services: &Services,
    op: &Operation,
    call: &Call,
    only: Option<&str>,
    prior: Option<&CheckedCall>,
) -> Result<(CheckedCall, BotListScope, Vec<Value>)> {
    let proof = finance_proof(services, op, call).await?;
    let fence = services.job.claim(&services.store, call).await?;
    let mut tx = services.store.write(&services.job, &fence).await?;
    tx.lock_workflow().await?;
    let info = dispatch::locked_call(services, &mut tx, op, prior, proof.as_ref()).await?;
    let scope = tx
        .team_bot_list_scope(
            &services.workspace.bridge(),
            &op.task,
            &info.session_id,
            only,
            proof.as_ref().map(|p| &p.facts),
        )
        .await?;
    let stored = tx.cli_list(None).await?;
    tx.commit().await?;
    Ok((info, scope, stored))
}

fn list_visible(s: &Value, scope: &BotListScope, only: Option<&str>) -> bool {
    s["hidden"] != true
        && s["archived"] != true
        && only.is_none_or(|d| s["deviceId"] == d)
        && s["key"]
            .as_str()
            .is_some_and(|k| scope.scoped_keys.contains(k) == scope.group_id.is_some())
}

fn format_list(
    info: &BotCallInfo,
    scope: &BotListScope,
    only: Option<&str>,
    mut stored: Vec<Value>,
    live: &Value,
) -> Value {
    let live_sessions = live["sessions"].as_object();
    let live_devices = live["devices"].as_array();
    for s in &mut stored {
        if s["hidden"] == true || s["archived"] == true {
            continue;
        }
        let dev = s["deviceId"].as_str().unwrap_or("");
        let online =
            live_devices.is_some_and(|ds| ds.iter().any(|d| d["id"] == dev && d["online"] == true));
        s["online"] = json!(online);
        if let Some(key) = s["key"].as_str()
            && let Some(ls) = live_sessions.and_then(|m| m.get(key))
        {
            for field in [
                "state",
                "waitingFor",
                "liveIn",
                "title",
                "cwd",
                "lastActivityAt",
                "hidden",
                "archived",
            ] {
                if let Some(val) = ls.get(field)
                    && !val.is_null()
                {
                    s[field] = val.clone();
                }
            }
        }
    }
    let in_group = scope.group_id.is_some();
    let visible: Vec<&Value> = stored
        .iter()
        .filter(|s| list_visible(s, scope, only))
        .collect();
    let total = visible.len();
    let sessions: Vec<Value> = visible
        .into_iter()
        .take(args::LIST_MAX)
        .map(|s| {
            let key = s["key"].as_str().unwrap_or("");
            let mut entry = json!({
                "key": key,
                "deviceId": s["deviceId"],
                "engine": s["engine"],
                "title": args::cut_chars(s["title"].as_str().unwrap_or(""), 120),
                "cwd": s["cwd"],
                "state": s["state"],
                "online": s["online"] == true,
                "lastActivityAt": s["lastActivityAt"],
            });
            if !in_group && let Some(wait) = s["waitingFor"].as_str().filter(|w| !w.is_empty()) {
                entry["waitingFor"] = json!(args::cut_chars(wait, 200));
            }
            if let Some(live_in) = s["liveIn"].as_str().filter(|l| !l.is_empty()) {
                entry["liveIn"] = json!(live_in);
            }
            if let Some(dispatch) = scope.open_dispatches.get(key) {
                let mut d = dispatch.clone();
                d["title"] = json!(args::cut_chars(d["title"].as_str().unwrap_or(""), 120));
                entry["dispatch"] = d;
            }
            entry
        })
        .collect();
    let devices: Vec<Value> = scope
        .devices
        .iter()
        .map(|dev| {
            let live_dev = live_devices
                .and_then(|ds| ds.iter().find(|d| d["id"] == dev.id && d["online"] == true));
            let online = live_dev.is_some();
            let status = if online {
                "online"
            } else if dev.wakeable {
                "sleeping"
            } else {
                "offline"
            };
            let engines = live_dev
                .and_then(|d| d.get("engines"))
                .cloned()
                .unwrap_or_else(|| json!([]));
            let mut row = json!({
                "id": dev.id,
                "name": dev.name,
                "online": online,
                "status": status,
                "engines": engines,
            });
            if dev.wakeable {
                row["wakeable"] = json!(true);
            }
            row
        })
        .collect();
    let active_defaults = args::resolve_dispatch_config(&scope.defaults, &info.bot_id);
    let mut out = json!({
        "devices": devices,
        "sessions": sessions,
        "total": total,
    });
    if !active_defaults.is_empty() {
        out["defaults"] = active_defaults.to_json();
    }
    out
}

fn handle_mutation<'a>(
    services: &'a Services,
    op: &'a Operation,
    call: &'a Call,
) -> Pending<'a, Dispatch> {
    Box::pin(dispatch::mutate(services, op, call))
}
