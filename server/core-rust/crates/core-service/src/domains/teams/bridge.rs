//! Translate domain intents to the D25 SessionPort arguments. The adapter
//! supplies the current job grant and performs only the requested operation.
use super::*;
use core_domain::CoreError;
use core_wire::public::CliErrorCode;

fn delivery(op: &Value, session: &Value) -> String {
    let text = op["text"].as_str().unwrap_or_default();
    let via = session["sendVia"].as_str().unwrap_or_default();
    let task = op["type"] == "task";
    let meta = &op["card"];
    let direct = matches!(via, "acp" | "rpc" | "host" | "inbox" | "daemon")
        || matches!(session["engine"].as_str(), Some("agy" | "pi"))
            && session["liveIn"] == "background";
    if task && !direct || op["type"] == "notice" && text.starts_with("[NexAgent] Your turn ended") {
        return text.to_owned();
    }
    let pointer = if task {
        text.to_owned()
    } else {
        "[NexAgent] You have 1 new team message. Run `nex inbox` to read it.".into()
    };
    if !direct && via == "terminal" && op["mode"] != "steer" {
        return pointer;
    }
    let mut card = if meta.is_object() {
        meta.clone()
    } else {
        op["payload"].clone()
    };
    if !card.is_object() {
        return text.to_owned();
    }
    let mut content = op["body"].as_str().unwrap_or(text).to_owned();
    if task {
        let cwd = op["payload"]["cwd"].as_str().unwrap_or_default();
        content = format!(
            "[来自协作 Team，不是用户本人]\n任务：{}\n目录：{cwd}\n{content}\n\n请先运行 `nex task` 获取最新指派、协作规则和汇报方式。",
            card["taskTitle"].as_str().unwrap_or_default()
        )
    } else {
        let label = card["actorLabel"].as_str().unwrap_or("NexAgent");
        let kind = op["type"].as_str().unwrap_or("message");
        let title = card["subtitle"].as_str().unwrap_or_default();
        let mid = op["mailId"].as_str().unwrap_or_default();
        content = format!("[NexAgent team] From {label} · {kind} · {title} (id={mid})\n{content}");
        if kind == "question" {
            content.push_str(&format!(
                "\n\n答复方式：`nex reply {mid} --text \"<你的答复>\"`"
            ))
        }
        if kind == "report"
            && let Some(found) = card["findings"].as_array().filter(|x| !x.is_empty())
        {
            content.push_str("\n\n审查问题：");
            for f in found {
                content.push_str(&format!(
                    "\n  - [{}] {}{} {}",
                    f["severity"].as_str().unwrap_or("medium"),
                    f["file"].as_str().unwrap_or_default(),
                    f["line"]
                        .as_i64()
                        .map(|n| format!(":{n}"))
                        .unwrap_or_default(),
                    f["issue"].as_str().unwrap_or_default()
                ))
            }
        }
    }
    let envelope = |meta: &Value, body: &str| {
        format!(
            "<!-- nexagent-team:{} -->\n{body}",
            meta.to_string().replace("-->", "--\\u003e")
        )
    };
    let max = if matches!(via, "acp" | "rpc" | "host") {
        64000
    } else {
        8192
    };
    let full = envelope(&card, &content);
    if full.len() <= max {
        return full;
    }
    if let Some(o) = card.as_object_mut() {
        o.remove("files");
        o.remove("findings");
    }
    let short = envelope(&card, &pointer);
    if short.len() <= max {
        return short;
    }
    if card["steerId"].is_string() {
        return envelope(
            &json!({"steerId":card["steerId"],"kind":card["kind"]}),
            &pointer,
        );
    }
    pointer
}
fn request(op: &Value) -> Value {
    let mut action = json!({"op":op["op"],"id":op["id"]});
    match op["op"].as_str().unwrap_or_default() {
        "wake" | "wake-start" => {
            action["op"] = "wake".into();
            action["deviceId"] = op["deviceId"].clone();
            action["timeoutMs"] = 60000.into();
            if op["op"] == "wake-start" {
                action["id"] = format!("wake:{}", op["id"].as_str().unwrap_or_default()).into()
            }
        }
        "start" => {
            action["deviceId"] = op["deviceId"].clone();
            action["args"] = op["args"].clone()
        }
        "bot-send" | "send" => {
            action["op"] = "send".into();
            action["key"] = op["sessionKey"].clone();
            let body = op["text"].as_str().unwrap_or_default();
            action["body"] = json!({"text":body,"delivery":if op["mode"]=="steer"{"steer"}else{"send"},"requestId":op["id"],"clientMessageId":op["id"]});
            action["outboxId"] = op["outboxId"].clone();
            if op["op"] == "send" {
                action["actor"] = format!(
                    "team:{}:{}",
                    op["runId"].as_str().unwrap_or_default(),
                    if op["workerId"].is_null() {
                        "lead"
                    } else {
                        "worker"
                    }
                )
                .into();
                action["mailId"] = op["mailId"].clone();
                action["boundRequest"] = op["boundRequest"].clone()
            } else {
                for key in ["actor", "toolCallId", "dispatchId", "sentAt"] {
                    action[key] = op[key].clone()
                }
            }
        }
        "stop" => {
            action["key"] = op["sessionKey"].clone();
            action["force"] = false.into();
            action["withdrawTeamOutbox"] = op["withdrawTeamOutbox"].clone()
        }
        _ => {
            action = op.clone();
            if let Some(o) = action.as_object_mut() {
                o.remove("receipt");
            }
        }
    }
    action
}
fn deferred(code: &str, wait_online: bool) -> Value {
    json!({"ok":false,"code":code,"notExecuted":true,"retryable":true,"waitOnline":wait_online})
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
) -> Result<Value> {
    let sessions = state.service::<Teams>()?;
    let action = request(op);
    if !lookup && op["op"] == "start" {
        let snapshot = match sessions.0.snapshot(ctx) {
            Ok(snapshot) => snapshot,
            Err(_) => {
                return Ok(
                    json!({"ok":false,"notExecuted":true,"error":"读取设备状态失败，操作尚未发出"}),
                );
            }
        };
        let device = snapshot.devices.iter().find(|d| d["id"] == op["deviceId"]);
        if device.is_none_or(|d| d["online"] != true || d["syncing"] == true)
            || snapshot.automation_paused
            || !snapshot.synced
        {
            return Ok(
                json!({"ok":false,"notExecuted":true,"error":"目标设备正在同步状态，请稍后重试"}),
            );
        }
        if let Some(d) = device {
            let args = &op["args"];
            if !d["engines"]
                .as_array()
                .is_some_and(|list| list.contains(&args["engine"]))
            {
                return Ok(
                    json!({"ok":false,"notExecuted":true,"error":"目标电脑没有可派工的协作 Agent。"}),
                );
            }
            if !args["accountId"].is_null()
                && (d["accountApi"] != true
                    || !d["accounts"].as_array().is_some_and(|list| {
                        list.iter().any(|a| {
                            a["engine"] == args["engine"]
                                && a["id"] == args["accountId"]
                                && (a["isDefault"] == true || a["team"] == true)
                        })
                    }))
            {
                return Ok(
                    json!({"ok":false,"notExecuted":true,"error":"所选账号已移除或不再允许协作使用"}),
                );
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
    Ok(response(op, result))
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
