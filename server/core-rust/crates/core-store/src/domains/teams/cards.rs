use super::*;
pub(super) fn meta(mail: &V, p: &V, target: &str, lead_engine: &str, id: &str) -> V {
    let lead = mail["recipient"] == "lead";
    let mut card = json!({});
    if p["steerActivityAt"].is_number() {
        card["steerId"] = id.into()
    }
    let kind = p["cardKind"]
        .as_str()
        .unwrap_or_else(|| match s(mail, "type") {
            "message" => "followup",
            "notice" => "nudge",
            k => k,
        });
    let name = s(p, "workerName");
    let actor = p["actorLabel"].as_str().unwrap_or(if lead {
        if name.is_empty() { "NexAgent" } else { name }
    } else {
        "主会话"
    });
    let mut heading = if lead {
        actor.into()
    } else {
        format!("主会话 → {name}")
    };
    if let Some(role) = p["role"].as_str().filter(|r| !r.is_empty()) {
        heading.push_str(" · ");
        heading.push_str(role)
    }
    card["kind"] = kind.into();
    card["heading"] = heading.into();
    card["subtitle"] = mail["subject"].clone();
    card["actorLabel"] = actor.into();
    if !lead {
        card["assignee"] = name.into();
        card["targetLabel"] = name.into();
        card["targetSessionKey"] = target.into();
        card["actorEngine"] = lead_engine.into();
        card["targetEngine"] = target.split(':').nth(1).into()
    }
    for field in [
        "actorEngine",
        "targetEngine",
        "role",
        "sourceSessionKey",
        "targetSessionKey",
        "workerName",
        "taskTitle",
        "goal",
        "brief",
        "outcome",
        "blocker",
        "needsHelp",
        "files",
        "findings",
        "findingCounts",
    ] {
        if let Some(v) = p
            .get(field)
            .filter(|v| !v.is_null() && **v != "" && v.as_array().is_none_or(|l| !l.is_empty()))
        {
            card[field] = v.clone()
        }
    }
    if matches!(kind, "task" | "followup") {
        let (goal, brief) = summary::task(
            s(p, "taskTitle"),
            s(mail, "body"),
            s(p, "goal"),
            s(p, "brief"),
        );
        if !goal.is_empty() {
            card["goal"] = goal.into()
        }
        if !brief.is_empty() {
            card["brief"] = brief.into()
        }
    }
    if kind == "escalation" {
        let (blocker, help) =
            summary::blockers(s(mail, "body"), s(p, "blocker"), s(p, "needsHelp"));
        if !blocker.is_empty() {
            card["blocker"] = blocker.into()
        }
        if !help.is_empty() {
            card["needsHelp"] = help.into()
        }
    }
    compact(card)
}
pub(super) fn stats(w: &V, session: &V, now: i64) -> V {
    let mut stats = json!({});
    if let Some(start) = w["started"].as_i64() {
        let end = w["settled"].as_i64().unwrap_or_else(|| {
            if matches!(s(w, "dispatch"), "starting" | "running" | "unknown") {
                now
            } else {
                w["last"].as_i64().unwrap_or(start)
            }
        });
        stats["elapsedMs"] = end.saturating_sub(start).max(0).into()
    }
    if session["context"]["totalTokens"].is_number() {
        stats["tokens"] = session["context"]["totalTokens"].clone()
    }
    let changes = if session["git"]["changes"].is_object() {
        session["git"]["changes"].clone()
    } else {
        parse(w, "git_changes_json")
    };
    if changes.is_object() {
        stats["changes"] = changes
    }
    if session["git"]["unavailable"] == true {
        stats["gitUnavailable"] = true.into()
    }
    stats
}
fn wait_card(key: &str, title: &str, req: &V) -> V {
    let tool = s(req, "tool").trim();
    let summary = s(req, "summary").trim();
    let mut card = compact(
        json!({"id":format!("request:{}",s(req,"id")),"sessionKey":key,"sessionTitle":title,"requestId":req["id"],"requestKind":req["kind"],"tool":(!tool.is_empty()).then_some(tool),"kind":"request","since":req["createdAt"]}),
    );
    let text = match s(req, "kind") {
        "question" => {
            let q = &req["questions"][0];
            let question = s(q, "question");
            if !question.is_empty() {
                card["question"] = question.into()
            }
            let options: Vec<_> = q["options"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|o| s(o, "label"))
                .filter(|s| !s.is_empty())
                .collect();
            if !options.is_empty() {
                card["options"] = json!(options);
                if req["questions"].as_array().is_some_and(|v| v.len() == 1)
                    && q["multiSelect"] != true
                {
                    card["singleChoice"] = true.into()
                }
            }
            [question, summary, "等待你的回复"]
                .into_iter()
                .find(|v| !v.is_empty())
                .unwrap_or_default()
                .to_owned()
        }
        "permission" if !tool.is_empty() && !tool.starts_with("nexbot:") => {
            if summary.is_empty() {
                tool.into()
            } else {
                format!("{tool}：{summary}")
            }
        }
        _ if !summary.is_empty() => summary.into(),
        "permission" if !tool.is_empty() => tool.into(),
        "permission" => "等待审批".into(),
        "secret-reveal" => "密钥查看请求".into(),
        _ => "密钥填写请求".into(),
    };
    card["text"] = summary::clip(&text, 1000).into();
    card
}
pub(super) fn waiting(facts: &Snapshot, dispatches: &[V]) -> Vec<V> {
    let mut out = vec![];
    let mut ids = std::collections::HashSet::new();
    for (key, v) in &facts.sessions {
        if v["online"] != true
            || v["hidden"] == true
            || v["archived"] == true
            || v["state"] == "stopped"
        {
            continue;
        }
        let title = [
            s(v, "workbenchTitle"),
            s(v, "workerTitle"),
            s(v, "title"),
            key,
        ]
        .into_iter()
        .find(|t| !t.is_empty())
        .unwrap_or_default();
        let mut pending = false;
        for req in std::iter::once(&v["pendingRequest"])
            .chain(v["requests"].as_array().into_iter().flatten())
        {
            if req["id"].is_null()
                || req["heldByLead"] == true
                || req["hidden"] == true
                || !ids.insert(s(req, "id").to_owned())
            {
                continue;
            }
            pending = true;
            out.push(wait_card(key, title, req))
        }
        let attention = &v["attention"];
        let since = attention.get("since").unwrap_or(&v["lastActivityAt"]);
        if let Some(d) = dispatches
            .iter()
            .find(|d| d["sessionKey"] == key.as_str() && d["status"] == "needs_user")
        {
            let text = [s(d, "question"), s(d, "title"), "待你决定"]
                .into_iter()
                .find(|t| !t.is_empty())
                .unwrap_or_default();
            out.push(compact(json!({"id":format!("decide:{}",s(d,"id")),"sessionKey":key,"sessionTitle":title,"kind":"decide","text":summary::clip(text,1000),"since":since,"dispatchId":d["id"],"questionId":d["questionId"],"options":d["options"]})));
        } else if attention["phase"] == "error" {
            out.push(json!({"id":format!("error:{key}"),"sessionKey":key,"sessionTitle":title,"kind":"error","text":summary::clip(attention["publicError"].as_str().unwrap_or("上一轮执行出错"),1000),"since":since}));
        } else if !pending && attention["phase"] == "needs_you" {
            out.push(json!({"id":format!("waiting:{key}"),"sessionKey":key,"sessionTitle":title,"kind":"request","text":"等待你处理","since":since}));
        }
    }
    out.sort_by(|a, b| {
        b["since"]
            .as_i64()
            .cmp(&a["since"].as_i64())
            .then(s(a, "id").cmp(s(b, "id")))
    });
    out.truncate(30);
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn choice_and_unseen_failure_do_not_duplicate_private_requests() {
        let mut facts = Snapshot::default();
        facts.sessions.insert("d:pi:1".into(),json!({"online":true,"requests":[{"id":"h","heldByLead":true},{"id":"visible","kind":"question","questions":[{"question":"which","options":[{"label":"ok"}]}],"createdAt":40}]}));
        facts.sessions.insert(
            "d:pi:2".into(),
            json!({"online":true,"attention":{"phase":"error","since":10}}),
        );
        let items = waiting(&facts, &[]);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["singleChoice"], true);
        assert_eq!(items[1]["kind"], "error");
    }
}
