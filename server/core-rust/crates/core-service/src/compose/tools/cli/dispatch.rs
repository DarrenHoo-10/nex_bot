//! Mutating `cli.*` remote handlers: `cli.start`, `cli.send`, `cli.review`,
//! `cli.approve`, `cli.interrupt`.
//!
//! All device writes go through `ConfirmedCliSender::cli_send_confirmed`
//! (matching codex-30 `a290962db`). Definite pre-send errors roll back via
//! `cli_unsent`; `UnknownEffect` or receipt timeout settles uncertain and
//! returns `Dispatch::Unknown` without retrying or falling back.
use super::args::*;
use super::{CheckedCall, CliServices as Services};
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
    domains::cli_sessions::{Operation as CliOp, Reservation},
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

#[allow(clippy::too_many_arguments)]
async fn send_confirmed_and_wait(
    services: &Services,
    (device, socket): (&str, Uuid),
    op_id: &str,
    frame: Value,
    timeout_ms: i64,
    call: &Call,
    notify: tokio::sync::watch::Receiver<u64>,
    copies: &[(String, core_store::domains::cli_sessions::Image)],
) -> ConfirmedOutcome {
    let team_effect = matches!(frame["op"].as_str(), Some("send" | "steer" | "answer"));
    let publication = match services.hub.image_write(copies) {
        Ok(publication) => publication,
        Err(e) => return ConfirmedOutcome::PreSendFailed(e),
    };
    let send_res = match call.check() {
        Ok(()) => {
            services
                .cli_sender
                .cli_send_confirmed(device, socket, Message::Text(frame.to_string().into()))
                .await
        }
        Err(e) => Err(e),
    };
    if publication.is_some() && matches!(&send_res, Ok(()) | Err(CoreError::UnknownEffect)) {
        // The writer may already have sent the frame. Publish now, before
        // waiting for the remote receipt. Recovery can finish this step.
        if services.hub.admit_bridge(op_id, socket).await.is_err() {
            return ConfirmedOutcome::Unknown;
        }
    }
    drop(publication); // A device can need the image before sending its receipt.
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
            // D23 operations release both claims in bot_registration.
            if !team_effect {
                let release = async {
                    let fence = services.job.claim(&services.store, call).await?;
                    let mut tx = services.store.write(&services.job, &fence).await?;
                    if !tx
                        .cli_rejected_before_write(op_id, socket, &services.cipher)
                        .await?
                    {
                        return Err(CoreError::UnknownEffect);
                    }
                    tx.commit().await
                }
                .await;
                if release.is_err() {
                    return ConfirmedOutcome::Unknown;
                }
                services.hub.notify_receipts();
            }
            ConfirmedOutcome::PreSendFailed(err)
        }
    }
}

pub(super) async fn load_call_info(
    services: &Services,
    op: &Operation,
    call: &Call,
    prior: Option<&CheckedCall>,
) -> Result<CheckedCall> {
    let proof = super::finance_proof(services, op, call).await?;
    let fence = services.job.claim(&services.store, call).await?;
    let mut tx = services.store.write(&services.job, &fence).await?;
    let result = locked_call(services, &mut tx, op, prior, proof.as_ref()).await;
    if matches!(result, Ok(_) | Err(CoreError::Cli { .. })) {
        tx.commit().await?;
    }
    result
}

pub(super) async fn locked_call(
    services: &Services,
    tx: &mut core_store::postgres::PgWrite,
    op: &Operation,
    prior: Option<&CheckedCall>,
    proof: Option<&super::VerifiedFinance>,
) -> Result<CheckedCall> {
    if let Some(p) = proof {
        p.proof.recheck(tx).await?;
    }
    let stored = tx.operation(&op.call_id).await?;
    if stored.task != op.task
        || stored.action != op.action
        || stored.args != op.args
        || stored.hash != op.hash
        || stored.target != op.target
        || stored.version != op.version
    {
        return Err(CoreError::Forbidden);
    }
    let port = services.workspace.bridge();
    let info = tx
        .team_bot_call_info(&port, &op.call_id, proof.map(|p| &p.facts))
        .await?;
    if prior.is_some_and(|old| {
        old.delivery_run != info.delivery_run
            || old.generation != info.generation
            || old.group_id != info.group_id
            || old.finance.as_ref() != proof
            || old.bot_id != info.bot_id
            || old.conversation_id != info.conversation_id
            || old.session_id != info.session_id
            || old.public_topic != info.public_topic
            || old.defaults != info.defaults
    }) {
        return Err(CoreError::Forbidden);
    }
    let input = Value::Object(op.args.clone());
    let target = if matches!(op.action.as_str(), "cli.start" | "cli.list") {
        input["deviceId"]
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or(&op.action)
    } else {
        session_key(input["key"].as_str().ok_or(CoreError::Invalid)?)
            .ok_or(CoreError::Invalid)?
            .0
    };
    if target != op.target {
        return Err(CoreError::Forbidden);
    }
    if let core_store::domains::groups::ToolPermission::ConsentRequired(reason) = tx
        .check_group_tool(&port, &op.task, &op.action, &input)
        .await?
    {
        return Err(invalid(reason));
    }
    Ok(CheckedCall {
        info,
        finance: proof.cloned(),
    })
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

pub(super) async fn mutate(services: &Services, op: &Operation, call: &Call) -> Result<Dispatch> {
    let args = Value::Object(op.args.clone());
    if let Err(e) = validate_cli_tool_args(&op.action, &args) {
        return Ok(error_to_dispatch(&op.call_id, e));
    }
    let info = match load_call_info(services, op, call, None).await {
        Ok(i) => i,
        Err(e) => return Ok(error_to_dispatch(&op.call_id, e)),
    };
    let result = match op.action.as_str() {
        "cli.start" => start(services, op, call, &info, args).await?,
        "cli.send" | "cli.review" => send_or_review(services, op, call, &info, args).await?,
        "cli.approve" => approve(services, op, call, &info, args).await?,
        "cli.interrupt" => interrupt(services, op, call, &info, args).await?,
        _ => return Err(CoreError::Forbidden),
    };
    // The device may have acted. Never disclose the result or dispatch
    // another frame if the original delegation is no longer provable.
    if info.finance.is_some()
        && matches!(&result,Dispatch::Delivered(r) if r.outcome==ToolOutcome::Succeeded)
        && load_call_info(services, op, call, Some(&info))
            .await
            .is_err()
    {
        return Ok(Dispatch::Unknown);
    }
    Ok(result)
}

async fn start(
    services: &Services,
    op: &Operation,
    call: &Call,
    info: &CheckedCall,
    args: Value,
) -> Result<Dispatch> {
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
        // Only D23 worker launches carry the device's team marker.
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
        let proof = match super::finance_proof(services, op, call).await {
            Ok(p) => p,
            Err(e) => return Ok(error_to_dispatch(&op.call_id, e)),
        };
        let fence = services.job.claim(&services.store, call).await?;
        let mut tx = services.store.write(&services.job, &fence).await?;
        if tx.cli_paused().await? {
            return Ok(err_dispatch(
                &op.call_id,
                AUTOMATION_PAUSED_ERROR,
                Some("paused"),
            ));
        }
        if let Err(e) = locked_call(services, &mut tx, op, Some(info), proof.as_ref()).await {
            if matches!(e, CoreError::Cli { .. }) {
                tx.commit().await?;
            }
            return Ok(error_to_dispatch(&op.call_id, e));
        }
        if let Err(e) = tx.team_cli_device(device, link.socket).await {
            return Ok(error_to_dispatch(&op.call_id, e));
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
            if let Err(e) = tx.team_bind_group_start(id, &info.task_id, group).await {
                return Ok(error_to_dispatch(&op.call_id, e));
            }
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
                    &[],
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

struct PreparedDelivery {
    device: String,
    socket: Uuid,
    id: String,
    frame: Value,
    timeout: i64,
}

async fn prepare_delivery(
    services: &Services,
    tx: &mut core_store::postgres::PgWrite,
    action: &Value,
    key: &str,
    work: &core_store::domains::teams::Work,
    copies: &[(String, core_store::domains::cli_sessions::Image)],
    call: &Call,
) -> Result<PreparedDelivery> {
    let send = work.operation["op"] == "bot-send";
    let (device, _) = session_key(key).ok_or(CoreError::Invalid)?;
    let live = services.hub.team_snapshot(&services.job)?;
    let link = services
        .hub
        .live_link(device)?
        .filter(|l| l.ready && l.installed)
        .ok_or(CoreError::Cli {
            code: CliErrorCode::DeviceOffline,
            message: "".into(),
        })?;
    let via = live["sessions"][key]["sendVia"].as_str();
    let c = &services.cipher;
    tx.team_cli_device(device, link.socket).await?;
    let intent = tx.cli_team_intent(action, c).await?;
    tx.team_authorize(&intent, action, &live).await?;
    if tx.cli_paused().await? {
        return Err(CoreError::Cli {
            code: CliErrorCode::Paused,
            message: AUTOMATION_PAUSED_ERROR.into(),
        });
    }
    let (id, op, args, timeout) = if send {
        let mut body = action["body"].clone();
        body["actor"] = action["actor"].clone();
        body["noQueueFallback"] = json!(true);
        let (entry, created) = tx.cli_submit_once(key, &body, c).await?;
        if !created
            || entry["operationId"].is_string()
            || entry["status"] != "pending"
            || entry["version"] != 1
        {
            return Err(CoreError::UnknownEffect);
        }
        let outbox = entry["messageId"].as_str().ok_or(CoreError::Invalid)?;
        let mut claimed = tx
            .cli_claim_for(key, link.socket, via, c, Some(outbox))
            .await?
            .filter(|v| matches!(v.op.as_str(), "send" | "steer"))
            .ok_or(CoreError::Cli {
                code: CliErrorCode::Busy,
                message: "".into(),
            })?;
        if !copies.is_empty() {
            call.check()?;
            let remaining = call
                .deadline
                .saturating_duration_since(Instant::now())
                .as_millis();
            let until = core_domain::domains::sync_push::now_ms()
                .saturating_add(i64::try_from(remaining).map_err(|_| CoreError::Invalid)?);
            tx.cli_stage_bridge(work, &claimed.id, link.socket, copies, until)
                .await?;
        }
        services
            .hub
            .sign_cli_media(tx, device, &mut claimed.args, copies)
            .await?;
        if claimed.args["text"]
            .as_str()
            .is_some_and(|s| s.len() > MAX_SEND_TEXT)
        {
            return Err(CoreError::TooLarge);
        }
        tx.cli_bind_team_effect(action, Some(&claimed.id), Some(outbox), false)
            .await?;
        (claimed.id, claimed.op, claimed.args, claimed.timeout)
    } else {
        let rid = action["requestId"].as_str().ok_or(CoreError::Invalid)?;
        let card = tx.cli_card(rid, c).await?;
        if card["key"] != intent["sessionKey"]
            || card["tool"] != intent["tool"]
            || card["kind"] != "permission"
        {
            return Err(CoreError::Conflict);
        }
        let mut answer =
            json!({"id":rid,"decision":action["decision"],"always":action["always"]==true});
        if let Some(reason) = action["reason"].as_str().filter(|s| !s.is_empty()) {
            answer["message"] = json!(reason);
        }
        let args = Hub::native_answer_args(&card, &answer)?;
        Hub::validate_launch(&services.job, &link.cap, "answer", &args)?;
        let source = format!(
            "team:answer:{}",
            action["id"].as_str().ok_or(CoreError::Invalid)?
        );
        let req = CliOp {
            source: &source,
            device,
            actor: action["actor"].as_str().ok_or(CoreError::Invalid)?,
            op: "answer",
            args: &args,
            socket: link.socket,
            via,
            timeout: 10_000,
        };
        let Reservation::New(id) = tx.cli_reserve(&req, c).await? else {
            return Err(CoreError::UnknownEffect);
        };
        tx.cli_bind_team_effect(action, Some(&id), None, false)
            .await?;
        (id, "answer".into(), args, 10_000)
    };
    let frame = json!({"type":"cli.op","opId":id,"op":op,"args":args,"deadlineMs":timeout});
    Ok(PreparedDelivery {
        device: device.to_owned(),
        socket: link.socket,
        id,
        frame,
        timeout,
    })
}

fn bot_outcome(id: &str, reply: &Value) -> Dispatch {
    if reply["uncertain"] == true
        || matches!(
            reply["status"].as_str(),
            Some("queued" | "unknown" | "uncertain")
        )
    {
        Dispatch::Unknown
    } else if reply["ok"] == true {
        let mut data = reply["data"].clone();
        // Keep the stored receipt intact when replaying an older confirmation.
        if data["reviewed"] == true && data["status"] == "accepted" {
            data["status"] = json!("completed");
        }
        ok_dispatch(id, data)
    } else {
        err_dispatch(
            id,
            reply["error"].as_str().unwrap_or("操作失败"),
            reply["code"].as_str(),
        )
    }
}

async fn deliver_bot_effect(
    services: &Services,
    mut tx: core_store::postgres::PgWrite,
    scope: &BotScope<'_>,
    work: Option<core_store::domains::teams::Work>,
    prompt: Option<(&super::media::Prompt, &CheckedCall, &Operation)>,
    call: &Call,
) -> Result<Dispatch> {
    let id = scope.request;
    let c = &services.cipher;
    let Some(work) = work else {
        // A stale claim can close its request, while another attempt can
        // still be pending. Only the stored receipt distinguishes the two.
        let result = tx.team_bot_outcome(scope).await?;
        tx.commit().await?;
        return Ok(bot_outcome(id, &result));
    };
    let action = team_request(&work.operation);
    if tx.cli_team_bound(&action).await? {
        let proof = tx.cli_team_evidence(&action, c).await?;
        tx.team_settle(c, &work, &proof).await?;
        let result = tx.team_bot_outcome(scope).await?;
        tx.commit().await?;
        return Ok(bot_outcome(id, &result));
    }
    // D23 claim and D25 reservation commit together. Roll back partial D25
    // state before releasing a dispatch or handing an approval to the owner.
    tx.begin_item().await?;
    let prepared = prepare_delivery(
        services,
        &mut tx,
        &action,
        scope.session,
        &work,
        prompt.map_or(&[], |(media, _, _)| media.copies.as_slice()),
        call,
    )
    .await;
    let prepared = match tx.end_item(prepared).await? {
        Ok(delivery) => delivery,
        Err(err) => {
            let result = error_to_dispatch(id, err);
            let reply = match &result {
                Dispatch::Delivered(r) => {
                    json!({"ok":false,"notExecuted":true,"error":r.result["error"],"code":r.result["code"]})
                }
                _ => json!({"ok":false,"uncertain":true,"status":"unknown"}),
            };
            tx.team_settle(c, &work, &reply).await?;
            tx.commit().await?;
            return Ok(result);
        }
    };
    let notify = services.hub.subscribe_receipts();
    let fence = tx.fence().clone();
    tx.commit().await?;
    // Neither ticket registration nor a visibility check dispatches a frame.
    // Treat any failure here as definitive producer evidence of non-delivery.
    let revoked = services.store.revoked();
    let publish = tokio::select! {
        biased;
        _=revoked.cancelled()=>return Err(CoreError::StaleFence),
        _=call.cancel.cancelled()=>Err(CoreError::Busy),
        _=tokio::time::sleep_until(call.deadline)=>Err(CoreError::Timeout),
        result=async {
            if let Some((media,info,op))=prompt {
                if !media.ids.is_empty() || !media.existing.is_empty(){
                  for registered in [false,true] {
                    if registered {
                        let bridge=(!media.copies.is_empty()).then_some((prepared.id.as_str(),prepared.socket));
                        services.hub.register_producer_images(&prepared.frame["args"],call,&fence,bridge).await?;
                        services.store.validate(&services.job,&fence).await?;
                        if let Some((id,socket))=bridge {
                            services.store.read(&services.job).await?.cli_check_registering(id,socket,fence.owner_boot()).await?;
                        }
                    }
                    let proof=super::finance_proof(services,op,call).await?;
                    let mut tx=services.store.write(&services.job,&fence).await?;
                    locked_call(services,&mut tx,op,Some(info),proof.as_ref()).await?;
                    tx.team_cli_device(&prepared.device,prepared.socket).await?;
                    media.check(&mut tx,info,scope.session).await?;
                    if registered {
                        tx.cli_arm_bridge(&prepared.id,prepared.socket,&media.copies).await?;
                        let original=call.clone();
                        tx.check_before_commit(std::sync::Arc::new(move || original.check()));
                    }
                    tx.commit().await?;
                  }
                }
            }
            Ok(())
        }=>result,
    };
    // Losing actual W authority must never become a producer rejection.
    // In particular do not start a follow-up RPC or acquire a new fence.
    if prompt.is_some_and(|(media, _, _)| !media.copies.is_empty() || !media.existing.is_empty()) {
        services.store.validate(&services.job, &fence).await?;
    }
    let outcome = match publish {
        Err(e) => ConfirmedOutcome::PreSendFailed(e),
        Ok(()) => {
            send_confirmed_and_wait(
                services,
                (&prepared.device, prepared.socket),
                &prepared.id,
                prepared.frame,
                prepared.timeout,
                call,
                notify,
                prompt.map_or(&[], |(media, _, _)| media.copies.as_slice()),
            )
            .await
        }
    };
    let unsent = matches!(outcome, ConfirmedOutcome::PreSendFailed(_))
        .then_some((prepared.id.as_str(), prepared.socket));
    let reply = match outcome {
        ConfirmedOutcome::Ok(mut v) => {
            v["ok"] = json!(true);
            v
        }
        ConfirmedOutcome::Rejected { code, message } => {
            let msg = if message.trim().is_empty() || message == cli_error_code_str(code) {
                cli_error_text(code).to_owned()
            } else {
                message
            };
            json!({"ok":false,"status":"failed","error":msg,"code":cli_error_code_str(code)})
        }
        ConfirmedOutcome::PreSendFailed(e) => {
            let p = e.public();
            json!({"ok":false,"notExecuted":true,"error":p.message,"code":p.code})
        }
        ConfirmedOutcome::Unknown => json!({"ok":false,"uncertain":true,"status":"unknown"}),
    };
    let record = work.bot_registration(c, &reply, unsent);
    services
        .store
        .register_result(&services.job, &fence, &record)
        .await?;
    if unsent.is_some() {
        services.hub.notify_receipts();
        if prompt.is_some_and(|(media, _, _)| !media.copies.is_empty()) {
            let _ = services
                .hub
                .retry_image_revocations(Some(&prepared.id))
                .await;
        }
    }
    let mut read = services.store.read(&services.job).await?;
    Ok(bot_outcome(id, &read.team_bot_outcome(scope).await?))
}

pub(super) async fn send_or_review(
    services: &Services,
    op: &Operation,
    call: &Call,
    info: &CheckedCall,
    args: Value,
) -> Result<Dispatch> {
    let key = args["key"].as_str().unwrap_or("");
    let (device, rest) = session_key(key).ok_or(CoreError::Invalid)?;
    let engine = rest.split(':').next().unwrap_or("");
    let is_send = op.action == "cli.send";
    let verdict = args["verdict"].as_str().unwrap_or("");
    if let Some(reply) = &info.replay {
        return Ok(bot_outcome(&op.call_id, reply));
    }
    let needs_delivery = is_send || verdict == "rework";
    let mut team = None;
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
        team = Some(workers);
    }
    let prepared = if needs_delivery {
        let mut prompt = match super::media::prepare(services, info, &args, call).await {
            Ok(p) => p,
            Err(e) => return Ok(error_to_dispatch(&op.call_id, e)),
        };
        if let Some(workers) = team.as_ref() {
            prompt.text.push_str(&super::media::instructions(workers));
        }
        if prompt.text.len() > MAX_SEND_TEXT {
            return Ok(error_to_dispatch(&op.call_id, CoreError::TooLarge));
        }
        Some(prompt)
    } else {
        None
    };
    let live = services.hub.team_snapshot(&services.job)?;
    let live_session = &live["sessions"][key];
    let live_waiting = live_session["state"] == "waiting";
    let turn = live_session["turn"].as_i64().unwrap_or(0);
    let proof = match super::finance_proof(services, op, call).await {
        Ok(p) => p,
        Err(e) => return Ok(error_to_dispatch(&op.call_id, e)),
    };
    let fence = services.job.claim(&services.store, call).await?;
    let mut tx = services.store.write(&services.job, &fence).await?;
    let current = match locked_call(services, &mut tx, op, Some(info), proof.as_ref()).await {
        Ok(i) => i,
        // This transaction has only rechecked the caller and group. Persist a
        // newly requested consent before any D23 claim or D25 reservation.
        Err(e @ CoreError::Cli { .. }) => {
            tx.commit().await?;
            return Ok(error_to_dispatch(&op.call_id, e));
        }
        Err(e) => return Ok(error_to_dispatch(&op.call_id, e)),
    };
    if let Some(reply) = &current.replay {
        return Ok(bot_outcome(&op.call_id, reply));
    }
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
        if let Some(workers) = team.as_ref() {
            if current.public_topic || current.group_id.is_some() {
                return Ok(err_dispatch(&op.call_id, "多 Agent 协作派活仅限私聊", None));
            }
            let settings = match tx.team_bot_assert_team_allowed(Some(key)).await {
                Ok(settings) => settings,
                Err(e) => return Ok(error_to_dispatch(&op.call_id, e)),
            };
            if let Err(e) = check_team_engines(&live, &settings, device, engine, workers) {
                return Ok(error_to_dispatch(&op.call_id, e));
            }
        }
        if let Some(prompt) = prepared.as_ref()
            && let Err(e) = prompt.check(&mut tx, info, key).await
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
    // Preserve the ledger arguments. The store resolves the dispatch from the
    // explicit ID or the callback binding in the same transaction as the send.
    let res = match tx
        .team_bot_tool_body(
            &services.cipher,
            services.bots.0.as_ref(),
            &scope,
            &args,
            prepared.as_ref().map(|p| (p.text.as_str(), p.ids.len())),
        )
        .await
    {
        Ok(v) => v,
        Err(e) => return Ok(error_to_dispatch(&op.call_id, e)),
    };
    if res["ok"] != true && res["data"]["queued"] != true {
        tx.commit().await?;
        return Ok(bot_outcome(&op.call_id, &res));
    }
    let mut audit_detail = if is_send {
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
    if let Some(p) = prepared.as_ref().filter(|p| !p.ids.is_empty()) {
        audit_detail["imageCount"] = json!(p.ids.len());
    }
    tx.audit_run(
        if is_send { "cli.send" } else { "cli.review" },
        "cli_session",
        key,
        audit_detail,
    )
    .await?;
    if !needs_delivery || res["data"]["queued"] != true {
        tx.commit().await?;
        return Ok(bot_outcome(&op.call_id, &res));
    }
    let claimed = {
        tx.team_claim_bot_tool(
            &services.cipher,
            &info.bot_id,
            &info.conversation_id,
            &op.call_id,
            "bot-send",
            paused,
        )
        .await?
    };
    deliver_bot_effect(
        services,
        tx,
        &scope,
        claimed,
        prepared.as_ref().map(|p| (p, info, op)),
        call,
    )
    .await
}

async fn approve(
    services: &Services,
    op: &Operation,
    call: &Call,
    info: &CheckedCall,
    args: Value,
) -> Result<Dispatch> {
    let key = args["key"].as_str().unwrap_or("");
    let verdict = args["verdict"].as_str().unwrap_or("");
    let proof = match super::finance_proof(services, op, call).await {
        Ok(p) => p,
        Err(e) => return Ok(error_to_dispatch(&op.call_id, e)),
    };
    let fence = services.job.claim(&services.store, call).await?;
    let mut tx = services.store.write(&services.job, &fence).await?;
    if let Err(e) = locked_call(services, &mut tx, op, Some(info), proof.as_ref()).await {
        return Ok(error_to_dispatch(&op.call_id, e));
    }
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
    if res["uncertain"] != true || verdict == "escalate" {
        tx.commit().await?;
        return Ok(bot_outcome(&op.call_id, &res));
    }
    let claimed = tx
        .team_claim_bot_tool(
            &services.cipher,
            &info.bot_id,
            &info.conversation_id,
            &op.call_id,
            "approve",
            paused,
        )
        .await?;
    deliver_bot_effect(services, tx, &scope, claimed, None, call).await
}

async fn interrupt(
    services: &Services,
    op: &Operation,
    call: &Call,
    info: &CheckedCall,
    args: Value,
) -> Result<Dispatch> {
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
    let proof = match super::finance_proof(services, op, call).await {
        Ok(p) => p,
        Err(e) => return Ok(error_to_dispatch(&op.call_id, e)),
    };
    let fence = services.job.claim(&services.store, call).await?;
    let mut tx = services.store.write(&services.job, &fence).await?;
    if let Err(e) = locked_call(services, &mut tx, op, Some(info), proof.as_ref()).await {
        return Ok(error_to_dispatch(&op.call_id, e));
    }
    let port = services.workspace.bridge();
    if let Err(e) = tx.team_bot_can_interrupt(&port, &info.task_id, key).await {
        return Ok(error_to_dispatch(&op.call_id, e));
    }
    if let Err(e) = tx.team_cli_device(device, link.socket).await {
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
                &[],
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
