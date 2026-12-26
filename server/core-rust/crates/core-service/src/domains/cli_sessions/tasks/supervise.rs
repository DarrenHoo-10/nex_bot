use super::*;
use regex::Regex;
use std::sync::LazyLock;

static BOUNDARY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)push|deploy|部署|发布|上线|merge|合并|发消息|回复|评论|发送|删除|购买|付费|续费|充值|生产|production|publish|release|delete|purchase|payment|\bprod\b").unwrap()
});

fn skip(reason: &str) -> Value {
    json!({"sent":false,"reason":reason})
}
fn recent(items: &[Value], end: i64, now: i64) -> Option<&'static str> {
    for item in items.iter().rev() {
        let at = item["ts"].as_i64()?;
        if item["kind"] == "user" && now.saturating_sub(at) < 120000 {
            return Some("recent_input");
        }
        if at > end.saturating_add(1000)
            && (matches!(item["kind"].as_str(), Some("user" | "assistant" | "tool"))
                || item["kind"] == "turn" && item["phase"] == "started")
        {
            return Some("activity_after_turn");
        }
    }
    None
}
fn assistant(items: &[Value]) -> Option<&str> {
    items
        .iter()
        .rev()
        .find(|i| i["kind"] == "assistant")
        .and_then(|i| i["text"].as_str())
        .filter(|s| !s.trim().is_empty())
}
fn blocked(last: &str, input: &Value, stored: &Value) -> bool {
    let retry = matches!(input["kind"].as_str(), Some("retry" | "usage_limit"));
    if last.trim().is_empty() || stored["reason"] != if retry { "error" } else { "end" } {
        return true;
    }
    if retry
        && [&stored["error"], &input["error"]]
            .iter()
            .any(|v| v.as_str().is_none_or(|s| s.trim().is_empty()))
    {
        return true;
    }
    [
        Some(last),
        stored["waiting"].as_str(),
        stored["error"].as_str(),
        input["error"].as_str(),
    ]
    .into_iter()
    .flatten()
    .any(|s| BOUNDARY.is_match(s))
}
fn wake(kind: &str) -> String {
    let lead = match kind {
        "triage:ci" => "你在等的 CI 现在有结果了吗？",
        "triage:deploy" => "你在等的部署现在完成了吗？",
        "triage:agent" => "你在等的另一个 Agent 现在有结果了吗？",
        "triage:external" => "你在等的事情现在好了吗？",
        _ => return "继续".into(),
    };
    format!("{lead}只回答状态；还没好就简短说明还需要等多久，不要做其他操作。")
}
fn classify(v: &Value, p: &Value, chain: usize, now: i64) -> Value {
    if p["triage"] != true {
        return skip("disabled");
    }
    if v["state"] != "blocked" {
        return skip("triage:none");
    }
    match v["on"].as_str() {
        Some("user") if p["decide"] == true => {
            let Some(questions) = v["questions"]
                .as_array()
                .filter(|a| !a.is_empty() && a.len() <= 4)
            else {
                return skip("triage:none");
            };
            if !questions.iter().all(|q| {
                q["question"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty() && s.encode_utf16().count() <= 500)
            }) || v.to_string().len() > 16000
            {
                return skip("triage:none");
            }
            json!({"reason":"triage:card","summary":"Agent 在等你做决定","questions":questions})
        }
        Some(kind @ ("ci" | "deploy" | "agent" | "external")) if p["wake"] == true => {
            if chain >= 6 {
                if p["decide"] != true {
                    return skip("max_wakeups");
                }
                return json!({"reason":"triage:card","summary":"已多次检查，仍未就绪","questions":[{"question":"已经检查了 6 次。接下来怎么办？","options":[{"label":"继续等待"},{"label":"先停下来，由我处理"}]}]});
            }
            let ms = supervision::wake_delay(v["checkMs"].as_i64().unwrap_or(600000), chain as u32);
            json!({"reason":format!("triage:{kind}"),"reschedule":now+ms,"attempt":chain+1})
        }
        _ => skip("disabled"),
    }
}
fn enabled(p: &Value, action: &Value, observe: bool) -> bool {
    match action["kind"].as_str() {
        Some("retry") => p["transientRetry"] == true,
        Some("usage_limit") => p["usageLimit"] == true,
        Some("wakeup") if observe => {
            p["wakeup"] == true || p["triage"] == true && (p["wake"] == true || p["decide"] == true)
        }
        Some("wakeup")
            if action["reason"]
                .as_str()
                .is_some_and(|s| s.starts_with("triage:")) =>
        {
            p["triage"] == true && p["wake"] == true
        }
        Some("wakeup") => p["wakeup"] == true,
        _ => false,
    }
}

fn answer(questions: &Value, answers: &Value) -> Result<String> {
    let questions = questions
        .as_array()
        .filter(|a| !a.is_empty() && a.len() <= 4)
        .ok_or(CoreError::Invalid)?;
    let mut parts = vec![];
    for q in questions {
        let question = string(q, "question")?;
        let clean = |s: &str| {
            s.split(|c: char| c.is_whitespace() || c.is_control())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let response = clean(string(answers, question)?);
        if response.is_empty() {
            return Err(CoreError::Invalid);
        }
        parts.push(format!(
            "{} → {}",
            clean(question),
            response.chars().take(500).collect::<String>()
        ));
    }
    Ok(format!("关于你上面的问题：{}", parts.join("；")))
}
impl Hub {
    /// A triage card belongs to Core. Only explicit user answers may
    /// generate text. A device question must still use the normal answer op.
    pub async fn answer_triage(
        &self,
        ctx: &WorkspaceContext,
        b: &Value,
        call: &Call,
    ) -> Result<Option<Value>> {
        self.owner(ctx, call).await?;
        let id = string(b, "id")?;
        let mut tx = self.write(ctx, call).await?;
        tx.lock_workflow().await?;
        let Some((key, card)) = tx.cli_triage_card(id, &self.0.cipher).await? else {
            return Ok(None);
        };
        let (device, r) = split(&key)?;
        let text = match string(b, "decision")? {
            "deny" => None,
            "allow" => Some(answer(&card["questions"], &b["answers"])?),
            _ => return Err(CoreError::Invalid),
        };
        tx.cli_answer(b, &self.0.cipher).await?;
        let Some(text) = text else {
            tx.cli_resolve(id, device, "user").await?;
            tx.commit().await?;
            return Ok(Some(json!({"outcome":"dismissed"})));
        };
        tx.commit().await?;
        self.op(
            ctx,
            &format!("triage_answer:{id}"),
            device,
            "send",
            json!({"ref":r,"text":text}),
            call,
        )
        .await?;
        let mut tx = self.write(ctx, call).await?;
        tx.cli_resolve(id, device, "user").await?;
        tx.commit().await?;
        Ok(Some(json!({"outcome":"sent"})))
    }

    fn typing(&self, key: &str) -> Result<bool> {
        Ok(self
            .0
            .drafts
            .lock()
            .map_err(|_| CoreError::Internal)?
            .get(key)
            .is_some_and(|e| *e > now_ms()))
    }
    pub(super) async fn supervise(
        &self,
        ctx: &WorkspaceContext,
        t: &Task,
        call: &Call,
    ) -> Result<Value> {
        let (device, r) = split(&t.key)?;
        let source = format!("supervision:{}", t.source);
        // A durable send reservation is committed before the DCP frame. An
        // absent reservation means no send. An unresolved one is never replayed.
        if t.reconcile {
            let receipt = self
                .0
                .store
                .read(ctx)
                .await?
                .cli_receipt(&source, None, &self.0.cipher)
                .await?;
            return Ok(if receipt.is_some() {
                json!({"sent":true})
            } else {
                skip("not_dispatched")
            });
        }
        let end = t.input["endedAt"].as_i64().ok_or(CoreError::Invalid)?;
        let observe = t.input["observe"] == true;
        let mut tx = self.0.store.read(ctx).await?;
        let Some(action) = tx.cli_action(t).await? else {
            return Ok(skip("cancelled"));
        };
        let due = action["due"].as_i64().ok_or(CoreError::Invalid)?;
        if now_ms().saturating_sub(due) > 600000 {
            return Ok(skip("stale"));
        }
        if self.typing(&t.key)? || tx.cli_paused().await? || !tx.cli_eligible(&t.key, end).await? {
            return Ok(skip("ineligible"));
        }
        let policy = tx.cli_policy(&t.key).await?;
        if !enabled(&policy, &action, observe) {
            return Ok(skip("disabled"));
        }
        let (session, items) = tx.cli_next_context(&t.key, &self.0.cipher).await?;
        let chain = tx.cli_wake_chain(t).await?;
        drop(tx);
        let Some(socket) = self
            .links()?
            .get(device)
            .filter(|l| l.ready)
            .map(|l| l.socket)
        else {
            return Ok(skip("offline"));
        };
        let page = match self
            .op(
                ctx,
                &source,
                device,
                "read",
                json!({"ref":r,"limit":40}),
                call,
            )
            .await
        {
            Ok(page) => page,
            Err(_) => return Ok(skip("read_failed")),
        };
        let live = page["items"].as_array().ok_or(CoreError::Invalid)?;
        if live.iter().any(|v| v["ts"].as_i64().is_none()) {
            return Ok(skip("read_failed"));
        }
        if let Some(why) = recent(live, end, now_ms()) {
            return Ok(skip(why));
        }
        let last = assistant(live).or_else(|| assistant(&items)).unwrap_or("");
        if observe {
            if last.is_empty() {
                return Ok(skip("no_reply"));
            }
            if policy["wakeup"] == true
                && let Some(ms) = supervision::wait_ms(last)
            {
                return Ok(json!({"reschedule":(due-2000+ms).max(now_ms()),"attempt":1}));
            }
            if policy["triage"] != true || policy["decide"] != true && policy["wake"] != true {
                return Ok(skip("disabled"));
            }
            let user = items
                .iter()
                .rev()
                .find(|i| i["kind"] == "user")
                .and_then(|i| i["text"].as_str());
            let tools = items
                .iter()
                .rev()
                .filter(|i| i["kind"] == "tool")
                .filter_map(|i| i["name"].as_str())
                .take(20)
                .collect::<Vec<_>>();
            let judge = Task {
                kind: "triage".into(),
                source: format!("{source}:triage"),
                key: t.key.clone(),
                reconcile: false,
                attempt: t.attempt,
                input: json!({"cwd":session["cwd"],"lastUserText":user,"lastAssistantText":last,"tools":tools}),
            };
            let Ok(verdict) = self.assistance()?.perform(ctx, &judge, call).await else {
                return Ok(skip("triage:none"));
            };
            let mut tx = self.0.store.read(ctx).await?;
            if self.typing(&t.key)?
                || tx.cli_paused().await?
                || !tx.cli_eligible(&t.key, end).await?
                || !self.current(device, socket)
            {
                return Ok(skip("ineligible"));
            }
            return Ok(classify(
                &verdict,
                &tx.cli_policy(&t.key).await?,
                chain,
                now_ms(),
            ));
        }
        let mut tx = self.0.store.read(ctx).await?;
        if tx
            .cli_turn_boundary(&t.key, end)
            .await?
            .is_none_or(|v| blocked(last, &t.input, &v))
        {
            return Ok(skip("boundary"));
        }
        if !self.current(device, socket)
            || tx.cli_paused().await?
            || tx.cli_action(t).await?.is_none()
            || !tx.cli_eligible(&t.key, end).await?
            || !enabled(&tx.cli_policy(&t.key).await?, &action, false)
            || self.typing(&t.key)?
        {
            return Ok(skip("ineligible"));
        }
        drop(tx);
        let text = format!(
            "[来自自动监督，不是用户本人]\n{}",
            wake(action["reason"].as_str().unwrap_or(""))
        );
        self.op(
            ctx,
            &source,
            device,
            "send",
            json!({"ref":r,"text":text}),
            call,
        )
        .await?;
        Ok(json!({"sent":true}))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restored_errors_and_missing_evidence_stop_automatic_continuation() {
        let input = json!({"kind":"retry","error":"overloaded"});
        let stored = json!({"reason":"error","error":"overloaded"});
        assert!(!blocked("waiting", &input, &stored));
        assert!(blocked(
            "waiting",
            &input,
            &json!({"reason":"error","error":"overloaded deploy"})
        ));
        assert!(blocked("waiting", &input, &json!({"reason":"error"})));
        assert!(blocked("", &input, &stored));
        assert!(blocked("waiting", &json!({"kind":"retry"}), &stored));
    }
    #[test]
    fn user_decision_is_never_sent_or_retried() {
        let qs = json!([{"question":"which?"}]);
        assert_eq!(
            answer(&qs, &json!({"which?":"first\n option"})).unwrap(),
            "关于你上面的问题：which? → first option"
        );
        assert!(answer(&qs, &json!({})).is_err());
        let p = json!({"triage":true,"wake":true,"decide":true});
        let card = classify(
            &json!({"state":"blocked","on":"user","questions":[{"question":"continue?"}]}),
            &p,
            0,
            1000,
        );
        assert_eq!(card["reason"], "triage:card");
        assert!(card.get("reschedule").is_none());
        let event = json!({"state":"blocked","on":"ci"});
        assert_eq!(classify(&event, &p, 1, 1000)["reschedule"], 1201000);
        assert_eq!(classify(&event, &p, 6, 1000)["reason"], "triage:card");
        assert_eq!(
            recent(&[json!({"ts":120000,"kind":"user"})], 125000, 130000),
            Some("recent_input")
        );
        assert!(BOUNDARY.is_match("合并并发布"));
    }
}
