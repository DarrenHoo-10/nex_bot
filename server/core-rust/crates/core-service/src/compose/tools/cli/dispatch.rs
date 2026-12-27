//! Mutating `cli.*` remote handlers: `cli.start`, `cli.send`, `cli.review`,
//! `cli.approve`, `cli.interrupt`.
//!
//! All device writes go through `ConfirmedCliSender::cli_send_confirmed`
//! (matching codex-30 `a290962db`). Definite pre-send errors roll back via
//! `cli_unsent`; `UnknownEffect` or receipt timeout settles uncertain and
//! returns `Dispatch::Unknown` without retrying or falling back.
use super::super::Services;
use super::args::*;
use crate::domains::cli_sessions::Hub;
use axum::extract::ws::Message;
use core_domain::{
    CoreError, Result,
    domains::{
        cli_sessions::{ENGINES, session_key},
        runtime::{Dispatch, Operation},
        teams::{BotScope, action::request as team_request},
    },
    ports::Call,
};
use core_store::{
    Store, WriteTx,
    domains::{
        cli_sessions::{Operation as CliOp, Reservation},
        teams::BotCallInfo,
    },
};
use core_wire::{
    public::CliErrorCode,
    runner::v1::{ToolOutcome, ToolResult},
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

pub(super) fn ok_dispatch(call_id: &str, result: Value) -> Dispatch {
    Dispatch::Delivered(ToolResult {
        call_id: call_id.to_owned(),
        outcome: ToolOutcome::Succeeded,
        result,
        media: vec![],
    })
}

fn err_dispatch(call_id: &str, message: impl Into<String>, code: Option<&str>) -> Dispatch {
    let mut result = json!({"error": message.into()});
    if let Some(c) = code {
        result["code"] = json!(c);
    }
    Dispatch::Delivered(ToolResult {
        call_id: call_id.to_owned(),
        outcome: ToolOutcome::Failed,
        result,
        media: vec![],
    })
}

pub(super) fn error_to_dispatch(call_id: &str, err: CoreError) -> Dispatch {
    match err {
        CoreError::UnknownEffect => Dispatch::Unknown,
        CoreError::Cli {
            code: CliErrorCode::Unknown,
            ..
        } => Dispatch::Unknown,
        CoreError::Cli { code, message } => {
            let text = if !message.trim().is_empty() && message.as_ref() != cli_error_code_str(code)
            {
                message.into_owned()
            } else {
                cli_error_text(code).to_owned()
            };
            err_dispatch(call_id, text, Some(cli_error_code_str(code)))
        }
        other => {
            let public = other.public();
            err_dispatch(call_id, public.message, public.code)
        }
    }
}

enum ConfirmedOutcome {
    Ok(Value),
    Rejected { code: CliErrorCode, message: String },
    PreSendFailed(CoreError),
    Unknown,
}

async fn wait_op_receipt(
    services: &Services,
    device: &str,
    socket: Uuid,
    op_id: &str,
    timeout_ms: i64,
    call: &Call,
    mut notify: tokio::sync::watch::Receiver<u64>,
) -> Result<Value> {
    let until = call
        .deadline
        .min(Instant::now() + Duration::from_millis(timeout_ms.max(1000) as u64));
    let mut backoff = Duration::from_millis(20);
    loop {
        if !services.hub.link_current(device, socket) {
            return Err(CoreError::UnknownEffect);
        }
        let lookup = async {
            let mut read = services.store.read(&services.job).await?;
            match read.cli_receipt_by_op(op_id, &services.cipher).await {
                Err(CoreError::UnknownEffect)
                    if read.cli_op_status(op_id).await?.as_deref() == Some("sent") =>
                {
                    Ok(None)
                }
                result => result,
            }
        };
        let result = tokio::select! {
            _ = call.cancel.cancelled() => return Err(CoreError::UnknownEffect),
            _ = tokio::time::sleep_until(until) => return Err(CoreError::UnknownEffect),
            result = lookup => result,
        };
        let retry = match result {
            Ok(Some(v)) => return Ok(v),
            Ok(None) => {
                backoff = Duration::from_millis(20);
                false
            }
            Err(CoreError::Busy | CoreError::Timeout | CoreError::Internal) => {
                backoff = (backoff * 2).min(Duration::from_millis(500));
                true
            }
            Err(e) => return Err(e),
        };
        tokio::select! {
            _ = call.cancel.cancelled() => return Err(CoreError::UnknownEffect),
            _ = tokio::time::sleep_until(until) => return Err(CoreError::UnknownEffect),
            _ = tokio::time::sleep(backoff), if retry => {},
            _ = notify.changed(), if !retry => {},
        }
    }
}

async fn send_confirmed_and_wait(
    services: &Services,
    (device, socket): (&str, Uuid),
    op_id: &str,
    frame: Value,
    timeout_ms: i64,
    call: &Call,
    notify: tokio::sync::watch::Receiver<u64>,
) -> ConfirmedOutcome {
    let send_res = services
        .cli_sender
        .cli_send_confirmed(device, socket, Message::Text(frame.to_string().into()))
        .await;
    match send_res {
        Ok(()) => {
            match wait_op_receipt(services, device, socket, op_id, timeout_ms, call, notify).await {
                Ok(v) => ConfirmedOutcome::Ok(v),
                Err(CoreError::Cli { code, message }) if code != CliErrorCode::Unknown => {
                    ConfirmedOutcome::Rejected {
                        code,
                        message: message.into_owned(),
                    }
                }
                Err(_) => ConfirmedOutcome::Unknown,
            }
        }
        Err(CoreError::UnknownEffect) => {
            // Writer started; never call cli_unsent and never retry/fallback.
            ConfirmedOutcome::Unknown
        }
        Err(err) => {
            // Definite pre-send rejection: release the D25 reservation cleanly.
            if let Ok(fence) = services.job.claim(&services.store, call).await
                && let Ok(mut tx) = services.store.write(&services.job, &fence).await
                && tx.cli_unsent(op_id, socket, &services.cipher).await.is_ok()
            {
                let _ = tx.commit().await;
                services.hub.notify_receipts();
            }
            ConfirmedOutcome::PreSendFailed(err)
        }
    }
}

async fn load_call_info(services: &Services, op: &Operation, call: &Call) -> Result<BotCallInfo> {
    let fence = services.job.claim(&services.store, call).await?;
    let mut tx = services.store.write(&services.job, &fence).await?;
    let port = services.workspace.bridge();
    let info = tx.team_bot_call_info(&port, &op.call_id).await?;
    tx.commit().await?;
    Ok(info)
}

fn check_team_engines(
    live: &Value,
    team_settings: &Value,
    device: &str,
    lead_engine: &str,
    workers: &[TeamRole],
) -> Result<()> {
    if team_settings["dispatchMode"] == "off" {
        return Err(invalid("协作派活已关闭，无法安排把关和工人"));
    }
    let enabled: Vec<&str> = team_settings["enabledEngines"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let installed: Vec<&str> = live["devices"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|d| d["id"] == device)
        .and_then(|d| d["engines"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut members: Vec<(&str, &str)> = vec![(BOT_TEAM_LEAD_ROLE, lead_engine)];
    for w in workers {
        members.push((w.role.as_str(), w.engine.as_str()));
    }
    for (role, engine) in members {
        if !enabled.contains(&engine) {
            return Err(invalid(format!(
                "角色「{role}」无法使用 {engine}：协作设置中未启用该引擎"
            )));
        }
        if !installed.is_empty() && !installed.contains(&engine) {
            return Err(invalid(format!(
                "角色「{role}」无法使用 {engine}：目标设备未安装该引擎"
            )));
        }
    }
    Ok(())
}

pub(super) async fn start(services: &Services, op: &Operation, call: &Call) -> Result<Dispatch> {
    let args = Value::Object(op.args.clone());
    if let Err(e) = validate_cli_tool_args("cli.start", &args) {
        return Ok(error_to_dispatch(&op.call_id, e));
    }
    let info = match load_call_info(services, op, call).await {
        Ok(i) => i,
        Err(e) => return Ok(error_to_dispatch(&op.call_id, e)),
    };
    if info.finance_session {
        return Ok(err_dispatch(
            &op.call_id,
            "此账号没有使用 Agent 会话的权限",
            None,
        ));
    }
    if args["team"] == true && (info.group_id.is_some() || info.public_topic) {
        return Ok(err_dispatch(&op.call_id, "多 Agent 协作派活仅限私聊", None));
    }
    let cwd = normalize_cwd(args["cwd"].as_str().unwrap_or(""));
    let lead_role = if args["team"] == true && args["engine"].is_null() {
        resolve_dispatch_config(&info.defaults, &info.bot_id)
            .team
            .into_iter()
            .find(|m| m.role == BOT_TEAM_LEAD_ROLE)
    } else {
        None
    };
    let explicit = ExplicitTarget {
        device_id: args["deviceId"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        engine: args["engine"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| lead_role.as_ref().map(|m| m.engine.clone())),
        model: args["model"]
            .as_str()
            .map(|s| s.trim().to_owned())
            .or_else(|| {
                lead_role
                    .as_ref()
                    .filter(|m| !m.model.is_empty())
                    .map(|m| m.model.clone())
            }),
        effort: args["effort"]
            .as_str()
            .map(|s| s.trim().to_owned())
            .or_else(|| {
                lead_role
                    .as_ref()
                    .filter(|m| !m.effort.is_empty())
                    .map(|m| m.effort.clone())
            }),
    };
    let candidates = resolve_dispatch_candidates(&info.defaults, &info.bot_id, explicit);
    let mut reasons: Vec<String> = Vec::new();
    for cand in &candidates {
        let Some(engine) = cand.engine.as_deref() else {
            reasons.push(format!(
                "未配置默认 Harness，请显式指定 engine（{}）",
                ENGINES.join(" / ")
            ));
            continue;
        };
        let Some(device) = cand.device_id.as_deref() else {
            reasons.push("未配置默认设备，请显式指定 deviceId".into());
            continue;
        };
        if !cand.effort.is_empty()
            && !core_domain::domains::teams::valid_effort(engine, &cand.effort)
        {
            reasons.push(format!("{engine} 不支持思考强度：{}", cand.effort));
            continue;
        }
        let live = services.hub.team_snapshot(&services.job)?;
        let link = match services.hub.live_link(device)? {
            Some(l) if l.ready && l.installed => l,
            Some(_) => {
                reasons.push("目标设备正在同步状态，请稍后重试".into());
                continue;
            }
            None => {
                reasons.push(format!("{device} 当前离线"));
                continue;
            }
        };
        if !link.cap.engines.iter().any(|e| e == engine) {
            let list = if link.cap.engines.is_empty() {
                "无".into()
            } else {
                link.cap.engines.join(" / ")
            };
            reasons.push(format!("{device} 未安装 {engine}（已支持：{list}）"));
            continue;
        }
        if !link.cap.has("permissions") {
            reasons.push("电脑端版本过旧，升级后可用".into());
            continue;
        }
        if args["team"] == true {
            if !link.cap.has("team") {
                reasons.push("电脑端版本过旧，升级后可用".into());
                continue;
            }
            if let Err(e) = check_team_engines(&live, &info.team_settings, device, engine, &[]) {
                return Ok(error_to_dispatch(&op.call_id, e));
            }
        }
        let mut launch_args = json!({
            "engine": engine,
            "cwd": cwd,
            "permissions": DISPATCH_PERMISSIONS,
        });
        if !cand.model.is_empty() {
            launch_args["model"] = json!(cand.model);
        }
        if !cand.effort.is_empty() {
            launch_args["effort"] = json!(cand.effort);
        }
        if args["team"] == true {
            launch_args["team"] = json!(true);
        }
        let mut branch_used: Option<String> = None;
        if args["worktree"] == true {
            let base_branch = args["baseBranch"].as_str();
            if base_branch.is_some() && !link.cap.has("gitBranch") {
                reasons.push("电脑端版本过旧，升级后可用".into());
                continue;
            }
            let req_src = if cand.is_fallback {
                format!("{}-fb", op.call_id)
            } else {
                op.call_id.clone()
            };
            let request_id = cli_worktree_request_id(&req_src);
            let branch = args["branch"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    let label = info
                        .job_title
                        .as_deref()
                        .unwrap_or(info.task_objective.as_str());
                    default_worktree_branch(label, &request_id)
                });
            let mut wt = json!({"branch": branch, "requestId": request_id});
            if let Some(base) = base_branch {
                wt["baseBranch"] = json!(base);
            }
            launch_args["worktree"] = wt;
            branch_used = Some(branch);
        }
        if let Err(e) = Hub::validate_launch(&services.job, &link.cap, "start", &launch_args) {
            reasons.push(e.public().message);
            continue;
        }
        let primary = format!("bot:start:{}", op.call_id);
        let fallback = format!("{primary}:fb");
        let (source_key, other) = if cand.is_fallback {
            (&fallback, &primary)
        } else {
            (&primary, &fallback)
        };
        let actor = format!("bot:{}", info.bot_id);
        let timeout_ms: i64 = 30_000;
        let fence = services.job.claim(&services.store, call).await?;
        let mut tx = services.store.write(&services.job, &fence).await?;
        tx.lock_workflow().await?;
        if tx.cli_paused().await? {
            return Ok(err_dispatch(
                &op.call_id,
                AUTOMATION_PAUSED_ERROR,
                Some("paused"),
            ));
        }
        if info.group_id.is_some() {
            let port = services.workspace.bridge();
            match tx
                .check_group_tool(&port, &info.task_id, "cli.start", &args)
                .await
            {
                Ok(core_store::domains::groups::ToolPermission::Allowed) => {}
                Ok(core_store::domains::groups::ToolPermission::ConsentRequired(reason)) => {
                    tx.commit().await?;
                    return Ok(err_dispatch(&op.call_id, reason, None));
                }
                Err(e) => return Ok(error_to_dispatch(&op.call_id, e)),
            }
        }
        if args["team"] == true
            && let Err(e) = tx.team_bot_assert_team_allowed(None).await
        {
            return Ok(error_to_dispatch(&op.call_id, e));
        }
        // The same call can re-enter with a different live device set.
        // Check both attempts under the reservation lock before issuing either.
        match tx.cli_receipt(other, None, &services.cipher).await {
            Ok(None) => {}
            Err(CoreError::Cli { code, .. }) if code != CliErrorCode::Unknown => {}
            Ok(Some(_)) if !cand.is_fallback && candidates.len() > 1 => {
                reasons.push("已使用备选设备".into());
                continue;
            }
            _ => return Ok(Dispatch::Unknown),
        }
        let req = CliOp {
            source: source_key,
            device,
            actor: &actor,
            op: "start",
            args: &launch_args,
            socket: link.socket,
            via: None,
            timeout: timeout_ms,
        };
        let reservation = match tx.cli_reserve(&req, &services.cipher).await {
            Ok(r) => r,
            Err(e) => {
                if !cand.is_fallback
                    && candidates.len() > 1
                    && !matches!(
                        e,
                        CoreError::UnknownEffect
                            | CoreError::Cli {
                                code: CliErrorCode::Unknown,
                                ..
                            }
                    )
                {
                    reasons.push(e.public().message);
                    continue;
                }
                return Ok(error_to_dispatch(&op.call_id, e));
            }
        };
        if let (Some(group), Reservation::New(id)) = (&info.group_id, &reservation) {
            tx.team_bind_group_start(id, &info.task_id, group).await?;
        }
        let mut audit_detail = json!({
            "botId": info.bot_id,
            "toolCallId": op.call_id,
            "engine": engine,
            "cwd": cwd,
            "permissions": DISPATCH_PERMISSIONS,
        });
        if let Some(ref b) = branch_used {
            audit_detail["worktree"] = json!(b);
        }
        if cand.is_fallback
            && let Some(first) = reasons.first()
        {
            audit_detail["usedFallback"] = json!(true);
            audit_detail["fallbackReason"] = json!(first);
        }
        tx.audit_run("cli.start", "device", device, audit_detail)
            .await?;
        let notify = services.hub.subscribe_receipts();
        tx.commit().await?;
        let started_val = match reservation {
            Reservation::Replay(v) => v,
            Reservation::New(op_id) => {
                let frame = json!({
                    "type": "cli.op",
                    "opId": op_id,
                    "op": "start",
                    "args": launch_args,
                    "deadlineMs": timeout_ms,
                });
                match send_confirmed_and_wait(
                    services,
                    (device, link.socket),
                    &op_id,
                    frame,
                    timeout_ms,
                    call,
                    notify,
                )
                .await
                {
                    ConfirmedOutcome::Ok(v) => v,
                    // Never try fallback when primary outcome is unknown!
                    ConfirmedOutcome::Unknown => return Ok(Dispatch::Unknown),
                    ConfirmedOutcome::Rejected { code, message } => {
                        let msg =
                            if !message.trim().is_empty() && message != cli_error_code_str(code) {
                                message
                            } else {
                                cli_error_text(code).to_owned()
                            };
                        if !cand.is_fallback && candidates.len() > 1 {
                            reasons.push(msg);
                            continue;
                        }
                        if cand.is_fallback && !reasons.is_empty() {
                            return Ok(err_dispatch(
                                &op.call_id,
                                format!("首选失败（{}），备选也失败（{msg}）", reasons[0]),
                                Some(cli_error_code_str(code)),
                            ));
                        }
                        return Ok(err_dispatch(
                            &op.call_id,
                            msg,
                            Some(cli_error_code_str(code)),
                        ));
                    }
                    ConfirmedOutcome::PreSendFailed(err) => {
                        let msg = err.public().message;
                        if !cand.is_fallback && candidates.len() > 1 {
                            reasons.push(msg);
                            continue;
                        }
                        if cand.is_fallback && !reasons.is_empty() {
                            return Ok(err_dispatch(
                                &op.call_id,
                                format!("首选失败（{}），备选也失败（{msg}）", reasons[0]),
                                err.public().code,
                            ));
                        }
                        return Ok(error_to_dispatch(&op.call_id, err));
                    }
                }
            }
        };
        let key = started_val["key"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| started_val["ref"].as_str().map(|r| format!("{device}:{r}")))
            .ok_or(CoreError::UnknownEffect)?;
        let fence = services.job.claim(&services.store, call).await?;
        let mut tx = services.store.write(&services.job, &fence).await?;
        tx.team_bot_started(&op.call_id, &key).await?;
        tx.commit().await?;
        let mut out = json!({
            "started": true,
            "key": key,
            "deviceId": device,
            "engine": engine,
        });
        if let Some(real_cwd) = started_val["cwd"].as_str().filter(|s| !s.is_empty()) {
            out["cwd"] = json!(real_cwd);
        }
        if let Some(branch) = branch_used {
            out["branch"] = json!(branch);
        }
        if cand.is_fallback
            && let Some(first) = reasons.first()
        {
            out["usedFallback"] = json!(true);
            out["fallbackReason"] = json!(first);
        }
        return Ok(ok_dispatch(&op.call_id, out));
    }
    let message = if reasons.len() > 1 {
        format!("首选失败（{}），备选也失败（{}）", reasons[0], reasons[1])
    } else {
        reasons
            .into_iter()
            .next()
            .unwrap_or_else(|| "无法启动 NexAgent 会话".into())
    };
    Ok(err_dispatch(&op.call_id, message, None))
}

async fn deliver_bot_effect(
    services: &Services,
    work: core_store::domains::teams::Work,
    base_output: Value,
    call: &Call,
) -> Result<Dispatch> {
    let call_id = work.operation["toolCallId"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let kind = work.operation["op"].as_str().unwrap_or_default().to_owned();
    let action = team_request(&work.operation);
    let session_key_str = work.operation["sessionKey"]
        .as_str()
        .ok_or(CoreError::Invalid)?;
    let (device, _) = session_key(session_key_str).ok_or(CoreError::Invalid)?;
    let live = services.hub.team_snapshot(&services.job)?;
    let link = match services.hub.live_link(device)? {
        Some(l) if l.ready && l.installed => l,
        _ => {
            let reply = json!({"ok":false,"notExecuted":true,"code":"device_offline","error":cli_error_text(CliErrorCode::DeviceOffline)});
            let fence = services.job.claim(&services.store, call).await?;
            let record = work.registration(&services.cipher, &reply);
            services
                .store
                .register_result(&services.job, &fence, &record)
                .await?;
            return Ok(err_dispatch(
                &call_id,
                cli_error_text(CliErrorCode::DeviceOffline),
                Some("device_offline"),
            ));
        }
    };
    let via = live["sessions"][session_key_str]["sendVia"]
        .as_str()
        .map(str::to_owned);
    let fence = services.job.claim(&services.store, call).await?;
    let mut tx = services.store.write(&services.job, &fence).await?;
    tx.lock_workflow().await?;
    let intent = match tx.cli_team_intent(&action, &services.cipher).await {
        Ok(i) => i,
        Err(e) => {
            drop(tx);
            let reply = json!({"ok":false,"notExecuted":true,"error":e.public().message});
            let record = work.registration(&services.cipher, &reply);
            services
                .store
                .register_result(&services.job, &fence, &record)
                .await?;
            return Ok(error_to_dispatch(&call_id, e));
        }
    };
    if let Err(e) = tx.team_authorize(&intent, &action, &live).await {
        drop(tx);
        let reply = json!({"ok":false,"notExecuted":true,"error":e.public().message});
        let record = work.registration(&services.cipher, &reply);
        services
            .store
            .register_result(&services.job, &fence, &record)
            .await?;
        return Ok(error_to_dispatch(&call_id, e));
    }
    if tx.cli_team_bound(&action).await? {
        let proof = tx.cli_team_evidence(&action, &services.cipher).await?;
        tx.commit().await?;
        let record = work.registration(&services.cipher, &proof);
        services
            .store
            .register_result(&services.job, &fence, &record)
            .await?;
        return Ok(if proof["ok"] == true {
            ok_dispatch(&call_id, base_output)
        } else if proof["uncertain"] == true || proof["status"] == "unknown" {
            Dispatch::Unknown
        } else {
            err_dispatch(
                &call_id,
                proof["error"].as_str().unwrap_or("发送失败"),
                proof["code"].as_str(),
            )
        });
    }
    if kind == "bot-send" && tx.cli_paused().await? {
        drop(tx);
        let reply =
            json!({"ok":false,"notExecuted":true,"code":"paused","error":AUTOMATION_PAUSED_ERROR});
        let record = work.registration(&services.cipher, &reply);
        services
            .store
            .register_result(&services.job, &fence, &record)
            .await?;
        return Ok(err_dispatch(
            &call_id,
            AUTOMATION_PAUSED_ERROR,
            Some("paused"),
        ));
    }
    if let Err(e) = tx.cli_connected(device, link.socket).await {
        drop(tx);
        let reply = json!({"ok":false,"notExecuted":true,"code":"device_offline","error":e.public().message});
        let record = work.registration(&services.cipher, &reply);
        services
            .store
            .register_result(&services.job, &fence, &record)
            .await?;
        return Ok(error_to_dispatch(&call_id, e));
    }
    let (op_id, op_name, op_args, timeout_ms) = if kind == "bot-send" {
        let mut body = action["body"].clone();
        body["actor"] = action["actor"].clone();
        body["noQueueFallback"] = json!(true);
        let (entry, created) = tx
            .cli_submit_once(session_key_str, &body, &services.cipher)
            .await?;
        let outbox = entry["messageId"].as_str().ok_or(CoreError::Invalid)?;
        if !created
            || entry["operationId"].is_string()
            || entry["status"] != "pending"
            || entry["version"] != 1
        {
            tx.commit().await?;
            let reply = json!({"ok":false,"status":"unknown","uncertain":true});
            let record = work.registration(&services.cipher, &reply);
            services
                .store
                .register_result(&services.job, &fence, &record)
                .await?;
            return Ok(Dispatch::Unknown);
        }
        let claimed = match tx
            .cli_claim_for(
                session_key_str,
                link.socket,
                via.as_deref(),
                &services.cipher,
                Some(outbox),
            )
            .await?
        {
            Some(c) if matches!(c.op.as_str(), "send" | "steer") => c,
            _ => {
                drop(tx);
                let reply = json!({"ok":false,"notExecuted":true,"code":"busy","error":cli_error_text(CliErrorCode::Busy)});
                let record = work.registration(&services.cipher, &reply);
                services
                    .store
                    .register_result(&services.job, &fence, &record)
                    .await?;
                return Ok(err_dispatch(
                    &call_id,
                    cli_error_text(CliErrorCode::Busy),
                    Some("busy"),
                ));
            }
        };
        tx.cli_bind_team_effect(&action, Some(&claimed.id), Some(outbox), false)
            .await?;
        (claimed.id, claimed.op, claimed.args, claimed.timeout)
    } else {
        let req_id = action["requestId"].as_str().ok_or(CoreError::Invalid)?;
        let card = match tx.cli_card(req_id, &services.cipher).await {
            Ok(c) => c,
            Err(e) => {
                drop(tx);
                let reply = json!({"ok":false,"notExecuted":true,"error":e.public().message});
                let record = work.registration(&services.cipher, &reply);
                services
                    .store
                    .register_result(&services.job, &fence, &record)
                    .await?;
                return Ok(error_to_dispatch(&call_id, e));
            }
        };
        if card["key"] != intent["sessionKey"]
            || card["tool"] != intent["tool"]
            || card["kind"] != "permission"
        {
            drop(tx);
            let reply = json!({"ok":false,"notExecuted":true,"error":"审批请求已变化"});
            let record = work.registration(&services.cipher, &reply);
            services
                .store
                .register_result(&services.job, &fence, &record)
                .await?;
            return Ok(err_dispatch(&call_id, "审批请求已变化", Some("conflict")));
        }
        let mut answer = json!({
            "id": req_id,
            "decision": action["decision"],
            "always": action["always"] == true,
        });
        if let Some(reason) = action["reason"].as_str().filter(|s| !s.is_empty()) {
            answer["message"] = json!(reason);
        }
        let native_args = Hub::native_answer_args(&card, &answer)?;
        Hub::validate_launch(&services.job, &link.cap, "answer", &native_args)?;
        let timeout_ms: i64 = 10_000;
        let source = format!("team:answer:{}", action["id"].as_str().unwrap_or_default());
        let req = CliOp {
            source: &source,
            device,
            actor: action["actor"].as_str().unwrap_or("team"),
            op: "answer",
            args: &native_args,
            socket: link.socket,
            via: via.as_deref(),
            timeout: timeout_ms,
        };
        let Reservation::New(op_id) = tx.cli_reserve(&req, &services.cipher).await? else {
            tx.commit().await?;
            let reply = json!({"ok":false,"status":"unknown","uncertain":true});
            let record = work.registration(&services.cipher, &reply);
            services
                .store
                .register_result(&services.job, &fence, &record)
                .await?;
            return Ok(Dispatch::Unknown);
        };
        tx.cli_bind_team_effect(&action, Some(&op_id), None, false)
            .await?;
        (op_id, "answer".into(), native_args, timeout_ms)
    };
    let notify = services.hub.subscribe_receipts();
    tx.commit().await?;
    let frame = json!({
        "type": "cli.op",
        "opId": op_id,
        "op": op_name,
        "args": op_args,
        "deadlineMs": timeout_ms,
    });
    let outcome = send_confirmed_and_wait(
        services,
        (device, link.socket),
        &op_id,
        frame,
        timeout_ms,
        call,
        notify,
    )
    .await;
    let fence = services.job.claim(&services.store, call).await?;
    match outcome {
        ConfirmedOutcome::Ok(v) => {
            let mut reply = v;
            reply["ok"] = json!(true);
            let record = work.registration(&services.cipher, &reply);
            services
                .store
                .register_result(&services.job, &fence, &record)
                .await?;
            let mut out = base_output;
            if kind == "approve" {
                out = json!({
                    "approved": work.operation["decision"] == "allow",
                    "key": session_key_str,
                    "requestId": work.operation["requestId"],
                    "verdict": work.operation["decision"],
                });
                if !work.operation["dispatchId"].is_null() {
                    out["dispatchId"] = work.operation["dispatchId"].clone();
                }
            } else if let Some(obj) = out.as_object_mut() {
                obj.remove("queued");
            }
            Ok(ok_dispatch(&call_id, out))
        }
        ConfirmedOutcome::Rejected { code, message } => {
            let msg = if !message.trim().is_empty() && message != cli_error_code_str(code) {
                message
            } else {
                cli_error_text(code).to_owned()
            };
            let reply = json!({
                "ok": false,
                "status": "failed",
                "code": cli_error_code_str(code),
                "error": msg,
            });
            let record = work.registration(&services.cipher, &reply);
            services
                .store
                .register_result(&services.job, &fence, &record)
                .await?;
            Ok(err_dispatch(&call_id, msg, Some(cli_error_code_str(code))))
        }
        ConfirmedOutcome::PreSendFailed(err) => {
            let public = err.public();
            let reply = json!({
                "ok": false,
                "notExecuted": true,
                "code": public.code,
                "error": public.message,
            });
            let record = work.registration(&services.cipher, &reply);
            services
                .store
                .register_result(&services.job, &fence, &record)
                .await?;
            Ok(err_dispatch(&call_id, public.message, public.code))
        }
        ConfirmedOutcome::Unknown => {
            let reply = json!({"ok": false, "status": "unknown", "uncertain": true});
            let record = work.registration(&services.cipher, &reply);
            services
                .store
                .register_result(&services.job, &fence, &record)
                .await?;
            Ok(Dispatch::Unknown)
        }
    }
}

pub(super) async fn send_or_review(
    services: &Services,
    op: &Operation,
    call: &Call,
) -> Result<Dispatch> {
    let action = op.action.as_str();
    let args = Value::Object(op.args.clone());
    if let Err(e) = validate_cli_tool_args(action, &args) {
        return Ok(error_to_dispatch(&op.call_id, e));
    }
    let info = match load_call_info(services, op, call).await {
        Ok(i) => i,
        Err(e) => return Ok(error_to_dispatch(&op.call_id, e)),
    };
    if info.finance_session {
        return Ok(err_dispatch(
            &op.call_id,
            "此账号没有使用 Agent 会话的权限",
            None,
        ));
    }
    let key = args["key"].as_str().unwrap_or("");
    let (device, rest) = session_key(key).ok_or(CoreError::Invalid)?;
    let engine = rest.split(':').next().unwrap_or("");
    let is_send = action == "cli.send";
    let verdict = args["verdict"].as_str().unwrap_or("");
    let needs_delivery = is_send || verdict == "rework";
    if is_send && args.get("team").is_some_and(|v| !v.is_null()) {
        if info.group_id.is_some() || info.public_topic {
            return Ok(err_dispatch(&op.call_id, "多 Agent 协作派活仅限私聊", None));
        }
        let roster = if args["team"] == true {
            resolve_dispatch_config(&info.defaults, &info.bot_id).team
        } else {
            match validate_dispatch_team(&args["team"]) {
                Ok(r) => r,
                Err(e) => return Ok(error_to_dispatch(&op.call_id, e)),
            }
        };
        let workers: Vec<TeamRole> = roster
            .into_iter()
            .filter(|m| m.role != BOT_TEAM_LEAD_ROLE)
            .collect();
        let live = services.hub.team_snapshot(&services.job)?;
        if let Err(e) = check_team_engines(&live, &info.team_settings, device, engine, &workers) {
            return Ok(error_to_dispatch(&op.call_id, e));
        }
    }
    let live = services.hub.team_snapshot(&services.job)?;
    let live_session = &live["sessions"][key];
    let live_waiting = live_session["state"] == "waiting";
    let turn = live_session["turn"].as_i64().unwrap_or(0);
    let fence = services.job.claim(&services.store, call).await?;
    let mut tx = services.store.write(&services.job, &fence).await?;
    tx.lock_workflow().await?;
    let paused = tx.cli_paused().await?;
    if needs_delivery {
        if paused {
            return Ok(err_dispatch(
                &op.call_id,
                AUTOMATION_PAUSED_ERROR,
                Some("paused"),
            ));
        }
        if let Err(e) = tx.team_bot_assert_not_waiting(key, live_waiting).await {
            return Ok(error_to_dispatch(&op.call_id, e));
        }
        if is_send
            && args.get("team").is_some_and(|v| !v.is_null())
            && let Err(e) = tx.team_bot_assert_team_allowed(Some(key)).await
        {
            return Ok(error_to_dispatch(&op.call_id, e));
        }
    }
    let base_ended_at = tx.team_bot_turn_ended_at(key).await?;
    let scope = BotScope {
        bot: &info.bot_id,
        session: key,
        conversation: &info.conversation_id,
        request: &op.call_id,
        turn,
        base_turn: (turn > 0).then_some(turn),
        base_ended_at,
        git_base: None,
    };
    let res = match tx
        .team_bot_tool(&services.cipher, services.bots.0.as_ref(), &scope, &args)
        .await
    {
        Ok(v) => v,
        Err(e) => return Ok(error_to_dispatch(&op.call_id, e)),
    };
    if res["ok"] != true {
        // E.g. ConsentRequired wait committed by check_group_tool or uncertain cache.
        tx.commit().await?;
        if res["uncertain"] == true || res["status"] == "unknown" {
            return Ok(Dispatch::Unknown);
        }
        return Ok(err_dispatch(
            &op.call_id,
            res["error"].as_str().unwrap_or("操作失败"),
            None,
        ));
    }
    let audit_detail = if is_send {
        let mut d = json!({
            "botId": info.bot_id,
            "toolCallId": op.call_id,
            "length": args["text"].as_str().map(str::len).unwrap_or(0),
        });
        if args["title"].as_str().is_some_and(|s| !s.trim().is_empty()) {
            d["dispatch"] = json!(true);
        }
        d
    } else {
        let mut d = json!({
            "botId": info.bot_id,
            "toolCallId": op.call_id,
            "verdict": verdict,
        });
        if let Some(t) = args["text"].as_str() {
            d["length"] = json!(t.len());
        }
        d
    };
    tx.audit_run(
        if is_send { "cli.send" } else { "cli.review" },
        "cli_session",
        key,
        audit_detail,
    )
    .await?;
    let claimed = if needs_delivery {
        tx.team_claim_bot_tool(
            &services.cipher,
            &info.bot_id,
            &info.conversation_id,
            &op.call_id,
            "bot-send",
            paused,
        )
        .await?
    } else {
        None
    };
    tx.commit().await?;
    let output = res["data"].clone();
    match claimed {
        Some(work) => deliver_bot_effect(services, work, output, call).await,
        None => Ok(ok_dispatch(&op.call_id, output)),
    }
}

pub(super) async fn approve(services: &Services, op: &Operation, call: &Call) -> Result<Dispatch> {
    let args = Value::Object(op.args.clone());
    if let Err(e) = validate_cli_tool_args("cli.approve", &args) {
        return Ok(error_to_dispatch(&op.call_id, e));
    }
    let info = match load_call_info(services, op, call).await {
        Ok(i) => i,
        Err(e) => return Ok(error_to_dispatch(&op.call_id, e)),
    };
    if info.finance_session {
        return Ok(err_dispatch(
            &op.call_id,
            "此账号没有使用 Agent 会话的权限",
            None,
        ));
    }
    let key = args["key"].as_str().unwrap_or("");
    let verdict = args["verdict"].as_str().unwrap_or("");
    let fence = services.job.claim(&services.store, call).await?;
    let mut tx = services.store.write(&services.job, &fence).await?;
    tx.lock_workflow().await?;
    let paused = tx.cli_paused().await?;
    if verdict != "escalate" && paused {
        return Ok(err_dispatch(
            &op.call_id,
            AUTOMATION_PAUSED_ERROR,
            Some("paused"),
        ));
    }
    let scope = BotScope {
        bot: &info.bot_id,
        session: key,
        conversation: &info.conversation_id,
        request: &op.call_id,
        turn: 0,
        base_turn: None,
        base_ended_at: None,
        git_base: None,
    };
    let res = match tx
        .team_bot_tool(&services.cipher, services.bots.0.as_ref(), &scope, &args)
        .await
    {
        Ok(v) => v,
        Err(e) => return Ok(error_to_dispatch(&op.call_id, e)),
    };
    let claimed = if verdict != "escalate" {
        tx.team_claim_bot_tool(
            &services.cipher,
            &info.bot_id,
            &info.conversation_id,
            &op.call_id,
            "approve",
            paused,
        )
        .await?
    } else {
        None
    };
    tx.commit().await?;
    if let Some(work) = claimed {
        return deliver_bot_effect(services, work, res["data"].clone(), call).await;
    }
    if res["ok"] == true {
        return Ok(ok_dispatch(&op.call_id, res["data"].clone()));
    }
    if res["uncertain"] == true || res["status"] == "unknown" {
        return Ok(Dispatch::Unknown);
    }
    Ok(err_dispatch(
        &op.call_id,
        res["error"].as_str().unwrap_or("审批失败"),
        None,
    ))
}

pub(super) async fn interrupt(
    services: &Services,
    op: &Operation,
    call: &Call,
) -> Result<Dispatch> {
    let args = Value::Object(op.args.clone());
    if let Err(e) = validate_cli_tool_args("cli.interrupt", &args) {
        return Ok(error_to_dispatch(&op.call_id, e));
    }
    let info = match load_call_info(services, op, call).await {
        Ok(i) => i,
        Err(e) => return Ok(error_to_dispatch(&op.call_id, e)),
    };
    if info.finance_session {
        return Ok(err_dispatch(
            &op.call_id,
            "此账号没有使用 Agent 会话的权限",
            None,
        ));
    }
    let key = args["key"].as_str().unwrap_or("");
    let (device, rest) = session_key(key).ok_or(CoreError::Invalid)?;
    let link = match services.hub.live_link(device)? {
        Some(l) if l.installed => l,
        _ => {
            return Ok(err_dispatch(
                &op.call_id,
                cli_error_text(CliErrorCode::DeviceOffline),
                Some("device_offline"),
            ));
        }
    };
    let fence = services.job.claim(&services.store, call).await?;
    let mut tx = services.store.write(&services.job, &fence).await?;
    tx.lock_workflow().await?;
    let port = services.workspace.bridge();
    if let Err(e) = tx.team_bot_can_interrupt(&port, &info.task_id, key).await {
        return Ok(error_to_dispatch(&op.call_id, e));
    }
    let source = format!("bot:interrupt:{}", op.call_id);
    let actor = format!("bot:{}", info.bot_id);
    let op_args = json!({"ref": rest});
    let timeout_ms: i64 = 10_000;
    let req = CliOp {
        source: &source,
        device,
        actor: &actor,
        op: "interrupt",
        args: &op_args,
        socket: link.socket,
        via: None,
        timeout: timeout_ms,
    };
    let reservation = match tx.cli_reserve(&req, &services.cipher).await {
        Ok(r) => r,
        Err(e) => return Ok(error_to_dispatch(&op.call_id, e)),
    };
    tx.audit_run(
        "cli.interrupt",
        "cli_session",
        key,
        json!({"botId": info.bot_id, "toolCallId": op.call_id}),
    )
    .await?;
    let notify = services.hub.subscribe_receipts();
    tx.commit().await?;
    match reservation {
        Reservation::Replay(_) => Ok(ok_dispatch(
            &op.call_id,
            json!({"interrupted": true, "key": key}),
        )),
        Reservation::New(op_id) => {
            let frame = json!({
                "type": "cli.op",
                "opId": op_id,
                "op": "interrupt",
                "args": op_args,
                "deadlineMs": timeout_ms,
            });
            match send_confirmed_and_wait(
                services,
                (device, link.socket),
                &op_id,
                frame,
                timeout_ms,
                call,
                notify,
            )
            .await
            {
                ConfirmedOutcome::Ok(_) => Ok(ok_dispatch(
                    &op.call_id,
                    json!({"interrupted": true, "key": key}),
                )),
                ConfirmedOutcome::Unknown => Ok(Dispatch::Unknown),
                ConfirmedOutcome::Rejected { code, message } => {
                    let msg = if !message.trim().is_empty() && message != cli_error_code_str(code) {
                        message
                    } else {
                        cli_error_text(code).to_owned()
                    };
                    Ok(err_dispatch(
                        &op.call_id,
                        msg,
                        Some(cli_error_code_str(code)),
                    ))
                }
                ConfirmedOutcome::PreSendFailed(err) => Ok(error_to_dispatch(&op.call_id, err)),
            }
        }
    }
}
