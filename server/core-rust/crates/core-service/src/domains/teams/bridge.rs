//! Translate domain intents to the D25 SessionPort arguments. The adapter
//! supplies the current job grant and performs only the requested operation.
use super::*;
use core_domain::{CoreError, domains::cli_sessions::team_resume};
use core_wire::public::CliErrorCode;

use core_domain::domains::teams::action::{delivery, request};
fn deferred(code: &str, wait_online: bool) -> Value {
    json!({"ok":false,"code":code,"notExecuted":true,"retryable":true,"waitOnline":wait_online})
}
fn start_denied(op: &Value, message: &str) -> Value {
    let mut v = json!({"ok":false,"error":message});
    // For resumes this flag authorizes an automatic replacement. A local
    // snapshot cannot establish the disposition of a native writer.
    if op["args"]["team"].get("resume").is_none() {
        v["notExecuted"] = true.into();
    }
    v
}
fn account_allowed(device: &Value, args: &Value) -> bool {
    args["accountId"].is_null()
        || (device["accountApi"] == true
            && device["accounts"].as_array().is_some_and(|list| {
                list.iter().any(|a| {
                    a["engine"] == args["engine"]
                        && a["id"] == args["accountId"]
                        && (a["isDefault"] == true || a["team"] == true)
                        && a.get("status").is_none_or(|s| s == "ok")
                })
            }))
}
fn resume_idle(snapshot: &Snapshot, op: &Value) -> bool {
    let args = &op["args"];
    let Ok(Some(resume)) = team_resume(args) else {
        return false;
    };
    let Some(device) = op["deviceId"].as_str() else {
        return false;
    };
    let key = format!("{device}:{}", resume.reference);
    snapshot.synced
        && !snapshot.automation_paused
        && snapshot.devices.iter().any(|d| {
            d["id"] == device
                && d["online"] == true
                && d["syncing"] == false
                && d["teamResumeV1"] == true
                && d["team"] == true
                && account_allowed(d, args)
        })
        && snapshot.sessions.get(&key).is_some_and(|s| {
            s["accountId"] == args["accountId"]
                && s["teamBindingId"] != resume.binding_id
                && s["online"] == true
                && s["synced"] == true
                && s["hidden"] != true
                && s["archived"] != true
                && s["busy"] != true
                && s["writerUnknown"] != true
                && matches!(s["state"].as_str(), Some("idle" | "stopped"))
        })
}
fn response(op: &Value, outcome: Result<Value>) -> Value {
    let unknown = || json!({"ok":false,"status":"unknown","uncertain":true});
    let mail = op["op"] == "send" && op["mode"] != "steer";
    let mut v = match outcome {
        Ok(v) if v.is_object() => v,
        Err(CoreError::Cli {
            code: CliErrorCode::Busy,
            message,
        }) if message.starts_with("handoff_start_unknown:") => return unknown(),
        Err(CoreError::Busy) if mail => return deferred("busy", false),
        Err(CoreError::Cli {
            code: code @ (CliErrorCode::DeviceOffline | CliErrorCode::Busy | CliErrorCode::Paused),
            ..
        }) if mail => {
            return deferred(code.details().1, code == CliErrorCode::DeviceOffline);
        }
        Err(CoreError::Cli {
            code: CliErrorCode::Unknown | CliErrorCode::DeviceOffline | CliErrorCode::HcUnavailable,
            ..
        }) => return unknown(),
        Err(err @ CoreError::Cli { .. }) => {
            return json!({"ok":false,"code":err.public().code,"error":err.public().message});
        }
        _ => return unknown(),
    };
    if op["op"] == "start" && op["args"]["team"].get("resume").is_some() && v["notExecuted"] == true
    {
        let explicit = if v["rejectedBeforeDispatch"] == true {
            v["code"] == "forbidden"
        } else {
            matches!(
                v["code"].as_str(),
                Some("conflict" | "not_found" | "invalid")
            )
        };
        if !explicit
            || v["online"] != true
            || v["sourceKey"] != op["id"]
            || v["deviceId"] != op["deviceId"]
            || v["status"] != "failed"
            || v["ok"] != false
            || v["uncertain"] == true
        {
            return unknown();
        }
    }
    if mail
        && v["ok"] == false
        && matches!(v["code"].as_str(), Some("busy" | "syncing" | "paused"))
        && v["status"].is_null()
        && v["outboxId"].is_null()
        && v["uncertain"] != true
        && v["notExecuted"] != false
    {
        v["notExecuted"] = true.into();
    }
    if v["notExecuted"] == true
        && matches!(
            v["code"].as_str(),
            Some("device_offline" | "syncing" | "busy" | "paused")
        )
    {
        v["retryable"] = true.into();
        if mail && v["code"] == "device_offline" {
            v["waitOnline"] = true.into();
        }
    }
    // The lookup adapter returns the original operation's sourceKey. A
    // transport error is never proof that the device rejected the operation.
    if v["notExecuted"] != true
        && matches!(
            v["code"].as_str(),
            Some("device_offline" | "timeout" | "rate_limited" | "internal" | "hc_unavailable")
        )
    {
        v["ok"] = false.into();
        v["uncertain"] = true.into();
        return v;
    }
    if v["notExecuted"] == true
        || matches!(
            v["status"].as_str(),
            Some("withdrawn" | "failed" | "cancelled" | "undelivered")
        )
    {
        v["ok"] = false.into();
        return v;
    }
    if v["uncertain"] == true || v["ok"] == false || v["status"] == "unknown" {
        return v;
    }
    match op["op"].as_str().unwrap_or_default() {
        "start" => {
            let device = op["deviceId"].as_str().unwrap_or_default();
            match team_resume(&op["args"]) {
                Ok(Some(resume)) if resume.matches_result(device, &v) => {}
                Ok(None) if v.get("teamBindingId").is_none() => {}
                _ => return unknown(),
            }
            let key = v["sessionKey"]
                .as_str()
                .or(v["key"].as_str())
                .map(str::to_owned)
                .or_else(|| v["ref"].as_str().map(|r| format!("{device}:{r}")));
            let Some(key) = key else { return unknown() };
            if !key.starts_with(&format!("{device}:")) {
                return unknown();
            }
            v["sessionKey"] = key.into();
        }
        "send" | "bot-send" => {
            if matches!(v["status"].as_str(), Some("pending" | "claimed" | "queued"))
                || v["queued"] == true
            {
                v["status"] = "queued".into()
            } else if v["ok"] != true
                && v.get("turn").is_none()
                && !matches!(
                    v["status"].as_str(),
                    Some("sent" | "confirmed" | "delivered")
                )
            {
                return unknown();
            }
        }
        "wake" | "wake-start"
            if v["device"]["id"] != op["deviceId"] || v["device"]["online"] != true =>
        {
            return json!({"ok":false,"error":format!("唤醒 {} 后尚未就绪，请稍后重试",op["name"])});
        }
        _ => {}
    }
    v["ok"] = true.into();
    v
}
pub(super) async fn invoke(
    state: &AppState,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    op: &Value,
    lookup: bool,
    socket: Option<uuid::Uuid>,
) -> Result<Value> {
    let sessions = state.service::<Teams>()?;
    let action = request(op);
    if !lookup && op["op"] == "start" {
        let snapshot = match sessions.0.snapshot(ctx) {
            Ok(snapshot) => snapshot,
            Err(_) => {
                return Ok(start_denied(op, "读取设备状态失败，操作尚未发出"));
            }
        };
        let device = snapshot.devices.iter().find(|d| d["id"] == op["deviceId"]);
        if device.is_none_or(|d| d["online"] != true || d["syncing"] == true)
            || snapshot.automation_paused
            || !snapshot.synced
        {
            return Ok(start_denied(op, "目标设备正在同步状态，请稍后重试"));
        }
        if let Some(d) = device {
            let args = &op["args"];
            match team_resume(args) {
                Ok(None) => {}
                Ok(Some(_)) if d["team"] == true && d["teamResumeV1"] == true => {}
                _ => {
                    return Ok(start_denied(op, "目标设备不支持本次会话恢复，操作尚未发出"));
                }
            }
            if !d["engines"]
                .as_array()
                .is_some_and(|list| list.contains(&args["engine"]))
            {
                return Ok(start_denied(op, "目标电脑没有可派工的协作 Agent。"));
            }
            if !account_allowed(d, args) {
                return Ok(start_denied(op, "所选账号已移除或不再允许协作使用"));
            }
        }
    }
    let mut action = action;
    if !lookup && op["op"] == "send" {
        let snapshot = match sessions.0.snapshot(ctx) {
            Ok(snapshot) => snapshot,
            Err(_) if op["mode"] != "steer" => return Ok(deferred("snapshot_unavailable", false)),
            Err(_) => {
                return Ok(
                    json!({"ok":false,"notExecuted":true,"error":"读取设备状态失败，操作尚未发出"}),
                );
            }
        };
        let key = op["sessionKey"].as_str().unwrap_or_default();
        if op["mode"] != "steer" {
            let device = key.split_once(':').map(|p| p.0).unwrap_or_default();
            if !snapshot.synced
                || snapshot
                    .devices
                    .iter()
                    .find(|d| d["id"] == device)
                    .is_none_or(|d| d["online"] != true || d["syncing"] == true)
            {
                return Ok(deferred("device_offline", true));
            }
            if snapshot.automation_paused
                || snapshot.sessions.get(key).is_some_and(|s| {
                    s["busy"] == true || s["syncing"] == true || s["online"] == false
                })
            {
                return Ok(deferred("busy", false));
            }
        }
        action["body"]["text"] =
            delivery(op, snapshot.sessions.get(key).unwrap_or(&Value::Null)).into();
    }
    if lookup
        && matches!(op["op"].as_str(), Some("send" | "bot-send"))
        && let Some(fields) = action.as_object_mut()
    {
        fields.remove("body");
    }
    let future = if lookup {
        sessions.0.reconcile(ctx, &action)
    } else if let Some(socket) = socket {
        sessions.0.perform_device(ctx, fence, socket, &action)
    } else {
        sessions.0.perform(ctx, fence, &action)
    };
    let timeout = if lookup {
        5
    } else if action["op"] == "wake" {
        65
    } else {
        90
    };
    let result = await_device(state, Duration::from_secs(timeout), future).await;
    // A failed receipt query says nothing about the original submission.
    if lookup && result.is_err() {
        return Ok(json!({"ok":false,"status":"unknown","uncertain":true}));
    }
    let reply = response(op, result);
    // Device refusals need a fresh idle check. A locally recorded denial
    // predates the device operation and survives loss of source eligibility.
    if op["op"] == "start"
        && op["args"]["team"].get("resume").is_some()
        && reply["notExecuted"] == true
        && reply["rejectedBeforeDispatch"] != true
        && !sessions
            .0
            .snapshot(ctx)
            .is_ok_and(|snapshot| resume_idle(&snapshot, op))
    {
        return Ok(json!({"ok":false,"status":"unknown","uncertain":true}));
    }
    Ok(reply)
}

// A normal device call can take 90 seconds. On shutdown leave the final
// five seconds of the shared drain for register_result, plus scheduling slack.
// A dropped call is ambiguous and will only be reconciled by receipt.
async fn await_device(
    state: &AppState,
    limit: Duration,
    call: impl Future<Output = Result<Value>>,
) -> Result<Value> {
    let cutoff = async {
        state.shutdown.cancelled().await;
        tokio::time::sleep(crate::http::DRAIN_TIMEOUT.saturating_sub(Duration::from_secs(6))).await;
    };
    tokio::select! {
        biased;
        result=tokio::time::timeout(limit,call)=>result.unwrap_or(Err(CoreError::Timeout)),
        ()=cutoff=>Err(CoreError::Timeout),
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn shutdown_allows_a_late_reply_and_reserves_time_to_record_an_unknown() {
        use tokio::time::{Instant, sleep};
        let state = AppState::locked(tokio_util::sync::CancellationToken::new());
        state.shutdown.cancel();
        let limit = Duration::from_secs(90);
        let reply = await_device(&state, limit, async {
            sleep(Duration::from_secs(2)).await;
            Ok(json!({"ok":true}))
        })
        .await
        .unwrap();
        assert_eq!(reply["ok"], true);
        let start = Instant::now();
        let stalled = await_device(&state, limit, std::future::pending()).await;
        assert_eq!(response(&json!({"op":"send"}), stalled)["uncertain"], true);
        assert!(start.elapsed() + Duration::from_secs(5) < crate::http::DRAIN_TIMEOUT);
    }
    #[test]
    fn only_definite_unsent_mail_can_retry() {
        let mail = json!({"op":"send","id":"team-mail:m"});
        for code in [
            CliErrorCode::DeviceOffline,
            CliErrorCode::Busy,
            CliErrorCode::Paused,
        ] {
            let v = response(
                &mail,
                Err(CoreError::Cli {
                    code,
                    message: "".into(),
                }),
            );
            assert_eq!(v["notExecuted"], true);
            assert_eq!(v["retryable"], true);
            assert_eq!(v["code"], code.details().1);
            assert_eq!(v["waitOnline"], code == CliErrorCode::DeviceOffline);
        }
        assert_eq!(
            response(&mail, Err(CoreError::Busy)),
            deferred("busy", false)
        );
        assert_eq!(
            response(&mail, Err(CoreError::UnknownEffect))["uncertain"],
            true
        );
        for op in [
            json!({"op":"send","mode":"steer"}),
            json!({"op":"bot-send"}),
        ] {
            assert_eq!(response(&op, Err(CoreError::Busy))["uncertain"], true);
        }
        assert_eq!(
            response(
                &mail,
                Ok(json!({"ok":false,"code":"device_offline","notExecuted":true}))
            )["waitOnline"],
            true
        );
        assert_eq!(response(&mail, Err(CoreError::Timeout))["uncertain"], true);
        assert_eq!(
            response(&mail, Ok(json!({"ok":false,"code":"device_offline"})))["uncertain"],
            true
        );
        assert_eq!(
            response(&mail, Ok(json!({"ok":false,"code":"busy"})))["retryable"],
            true
        );
        assert_eq!(
            response(
                &mail,
                Err(CoreError::Cli {
                    code: CliErrorCode::Busy,
                    message: "handoff_start_unknown:7".into()
                })
            )["uncertain"],
            true
        );
    }
    #[test]
    fn bot_send_retains_the_authorizing_call_and_round() {
        let action = request(
            &json!({"op":"bot-send","id":"op","actor":"bot:b","sessionKey":"dev:pi:lead","toolCallId":"t","sentAt":3,"dispatchId":"d","text":"go"}),
        );
        assert_eq!(action["actor"], "bot:b");
        assert_eq!(action["dispatchId"], "d");
        assert_eq!(action["toolCallId"], "t");
        assert_eq!(action["sentAt"], 3);
    }
    #[test]
    fn transport_failure_cannot_confirm_a_negative_receipt() {
        let op = json!({"op":"stop","id":"orig"});
        for code in ["device_offline", "timeout", "rate_limited", "internal"] {
            let v = response(&op, Ok(json!({"ok":false,"code":code})));
            assert_eq!(v["uncertain"], true);
            assert_ne!(v["code"], "forbidden");
        }
        let v = response(
            &op,
            Ok(json!({"ok":false,"code":"device_offline","notExecuted":true})),
        );
        assert!(v["uncertain"].is_null());
        assert_eq!(v["notExecuted"], true)
    }
    #[test]
    fn translate_started_and_unknown() {
        let op = json!({"op":"start","deviceId":"node","id":"old","args":{"engine":"pi"}});
        assert_eq!(
            response(&op, Ok(json!({"ref":"pi:w"})))["sessionKey"],
            "node:pi:w"
        );
        assert_eq!(
            response(&op, Ok(json!({"key":"other:pi:w"})))["uncertain"],
            true
        );
        assert_eq!(response(&op, Err(CoreError::Timeout))["uncertain"], true);
        assert_eq!(request(&op)["args"]["engine"], "pi");
    }
    #[test]
    fn resume_fallback_needs_an_online_refusal_and_the_same_idle_account() {
        let op = json!({"op":"start","id":"attempt","deviceId":"node","args":{
            "engine":"codex","accountId":"original","team":{"runId":"new","resume":{
                "ref":"codex:worker","bindingId":"binding","sourceRunId":"old","checkpointAt":77}}}});
        let refusal = json!({"ok":false,"status":"failed","deviceId":"node","sourceKey":"attempt",
            "code":"conflict","notExecuted":true,"online":true});
        assert_eq!(response(&op, Ok(refusal.clone()))["notExecuted"], true);
        let mut denied = refusal.clone();
        denied["code"] = json!("forbidden");
        assert_eq!(response(&op, Ok(denied.clone()))["uncertain"], true);
        denied["rejectedBeforeDispatch"] = json!(true);
        assert_eq!(response(&op, Ok(denied.clone())), denied);
        assert_eq!(response(&op, Err(CoreError::Forbidden))["uncertain"], true);
        for (k, bad) in [
            ("code", json!("busy")),
            ("code", json!("timeout")),
            ("code", json!("unknown")),
            ("sourceKey", json!("other")),
            ("online", json!(false)),
            ("uncertain", json!(true)),
        ] {
            let mut v = refusal.clone();
            v[k] = bad;
            assert_eq!(response(&op, Ok(v))["uncertain"], true);
        }
        assert!(start_denied(&op, "busy").get("notExecuted").is_none());
        assert_eq!(response(&op, Err(CoreError::Timeout))["uncertain"], true);

        let mut snapshot = Snapshot {
            synced: true,
            devices: vec![
                json!({"id":"node","online":true,"syncing":false,"team":true,
                "teamResumeV1":true,"accountApi":true,"accounts":[
                {"id":"original","engine":"codex","team":true,"status":"ok"}]}),
            ],
            ..Default::default()
        };
        let key = "node:codex:worker";
        snapshot.sessions.insert(
            key.into(),
            json!({"online":true,"synced":true,
            "accountId":"original","state":"idle"}),
        );
        assert!(resume_idle(&snapshot, &op));
        for (k, bad) in [
            ("accountId", json!("other")),
            ("writerUnknown", json!(true)),
            ("teamBindingId", json!("binding")),
            ("state", json!("running")),
        ] {
            let mut changed = snapshot.clone();
            changed.sessions.get_mut(key).unwrap()[k] = bad;
            assert!(!resume_idle(&changed, &op));
        }
        snapshot.devices[0]["accounts"] = json!([]);
        assert!(!resume_idle(&snapshot, &op));
    }
    #[test]
    fn resumed_start_requires_the_devices_original_reference_and_new_binding() {
        let op = json!({"op":"start","id":"attempt","deviceId":"node",
            "args":{"engine":"codex","team":{"runId":"new","resume":{
                "ref":"codex:worker","bindingId":"new-proof","sourceRunId":"old","checkpointAt":77}}}});
        assert_eq!(request(&op)["args"], op["args"]);
        let result = json!({"ref":"codex:worker","teamBindingId":"new-proof"});
        let accepted = response(&op, Ok(result.clone()));
        assert_eq!(accepted["ok"], true);
        assert_eq!(accepted["sessionKey"], "node:codex:worker");
        assert_eq!(accepted["teamBindingId"], "new-proof");
        for (field, value) in [
            ("ref", "codex:other"),
            ("key", "other:codex:worker"),
            ("sessionKey", "node:codex:other"),
            ("teamBindingId", "stale-proof"),
        ] {
            let mut bad = result.clone();
            bad[field] = json!(value);
            assert_eq!(response(&op, Ok(bad))["uncertain"], true);
        }
        let missing = response(&op, Ok(json!({"ref":"codex:worker"})));
        assert_eq!(missing["uncertain"], true);
        assert_ne!(missing["notExecuted"], true);
    }
    #[test]
    fn steer_keeps_its_key_and_never_falls_back() {
        let op = json!({"op":"send","sessionKey":"d:pi:1","id":"team-steer:x","mode":"steer","text":"hello","receipt":{"caller":"private"}});
        let action = request(&op);
        assert!(action.get("receipt").is_none());
        assert_eq!(action["body"]["requestId"], "team-steer:x");
        assert_eq!(action["body"]["delivery"], "steer");
        assert_eq!(
            response(&op, Ok(json!({"queued":true})))["status"],
            "queued"
        );
    }
}
