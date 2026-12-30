//! One renderer for planning and for exact, in-transaction verification.
use serde_json::{Value, json};

/// Only these envelopes carry no individual message body on the wire.
pub fn terminal_inbox_pointer(op: &Value, session: &Value) -> bool {
    op["mode"] != "steer"
        && op["type"] != "task"
        && session["sendVia"] == "terminal"
        && !(matches!(session["engine"].as_str(), Some("agy" | "pi"))
            && session["liveIn"] == "background")
        && !(op["type"] == "notice"
            && op["text"]
                .as_str()
                .is_some_and(|text| text.starts_with("[NexAgent] Your turn ended")))
}

pub fn delivery(op: &Value, session: &Value) -> String {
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
    if terminal_inbox_pointer(op, session) {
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
pub fn request(op: &Value) -> Value {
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
            action["force"] = (op["force"] == true).into();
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
