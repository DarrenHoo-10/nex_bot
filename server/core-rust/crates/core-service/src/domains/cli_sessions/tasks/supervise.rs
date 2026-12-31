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
            let Some(questions) = triage::questions(v) else {
                return skip("triage:none");
            };
            json!({"reason":"triage:card","summary":"Agent 在等你做决定","questions":questions})
        }
        Some(kind @ ("ci" | "deploy" | "agent" | "external")) if p["wake"] == true => {
            let Some(delay) = triage::delay(v) else {
                return skip("triage:none");
            };
            if chain >= 6 {
                if p["decide"] != true {
                    return skip("max_wakeups");
                }
                return json!({"reason":"triage:card","summary":"已多次检查，仍未就绪","questions":[{"question":"已经检查了 6 次。接下来怎么办？","options":[{"label":"继续等待"},{"label":"先停下来，由我处理"}]}]});
            }
            let ms = supervision::wake_delay(delay, chain as u32);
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
    pub(in super::super) async fn answer_triage(
        &self,
        ctx: &WorkspaceContext,
        b: &Value,
        call: &Call,
    ) -> Result<Option<Value>> {
        // The authenticated HTTP change handler is the only public entry.
        self.check(ctx)?;
        call.check()?;
        let id = string(b, "id")?;
        let mut tx = self.write(ctx, call).await?;
        let Some((key, card)) = tx.cli_triage_card(id, &self.0.cipher).await? else {
            return Ok(None);
        };
        let (device, r) = split(&key)?;
        let text = match string(b, "decision")? {
            "deny" => None,
            "allow" => Some(answer(&card["questions"], &b["answers"])?),
            _ => return Err(CoreError::Invalid),
        };
        let op = if let Some(text) = text {
            let args = json!({"ref":r,"text":text});
            // Bind the private choice to the reservation, never to the wire payload.
            let mut reservation = args.clone();
            reservation["_triageDecision"] = b.clone();
            let socket = self
                .links()?
                .get(device)
                .filter(|l| l.installed && l.ready)
                .ok_or(err(CliErrorCode::DeviceOffline))?
                .socket;
            let source = format!("triage_answer:{id}");
            let timeout = timeout_ms("send");
            let req = Operation {
                device,
                op: "send",
                actor: ctx.session().map_or("core", |s| s.id.as_str()),
                source: &source,
                args: &reservation,
                socket,
                timeout,
                via: None,
            };
            let Reservation::New(op) = tx.cli_reserve(&req, &self.0.cipher).await? else {
                return Err(CoreError::Conflict);
            };
            Some((
                socket,
                Dispatch {
                    device: device.into(),
                    id: op,
                    op: "send".into(),
                    args,
                    timeout,
                },
            ))
        } else {
            tx.cli_reserve_triage_decision(id, &key, b, &self.0.cipher)
                .await?;
            None
        };
        let outcome = if let Some((socket, op)) = op {
            let notify = self.0.receipts.subscribe();
            let op_id = op.id.clone();
            let timeout = op.timeout;
            let hub = self.clone();
            let resolved_key = key.clone();
            let resolved_id = id.to_owned();
            let dispatch_call = call.clone();
            tokio::spawn(async move {
                let res = hub.commit_dispatch(tx, op, socket, &dispatch_call).await;
                match &res {
                    Ok(()) => {
                        hub.emit(json!({"type":"request.resolved","key":resolved_key,"id":resolved_id,"by":"nexbot"}));
                        hub.overview_remove_cli_request(&resolved_key, &resolved_id)
                            .await;
                        hub.publish_overview_ws_on_change();
                    }
                    Err(CoreError::UnknownEffect) => {
                        hub.overview_mark_requests_dirty();
                        hub.sync_overview_best_effort(&hub.0.job).await;
                        hub.publish_overview_ws_on_change();
                    }
                    Err(_) => {}
                }
                res
            })
            .await
            .map_err(|_| CoreError::UnknownEffect)??;
            self.wait_op(ctx, (device, socket), &op_id, timeout, call, notify)
                .await?;
            "sent"
        } else {
            tx.commit().await?;
            self.emit(json!({"type":"request.resolved","key":key,"id":id,"by":"nexbot"}));
            self.overview_remove_cli_request(&key, id).await;
            "dismissed"
        };
        self.publish_summary().await?;
        Ok(Some(json!({"outcome":outcome})))
    }

    pub(in crate::domains::cli_sessions) fn typing(&self, key: &str) -> Result<bool> {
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
        fence: &WriteFence,
        t: &Task,
        call: &Call,
    ) -> Result<Value> {
        let (device, r) = split(&t.key)?;
        let source = format!("supervision:{}", t.source);
        // A durable send reservation is committed before the DCP frame. An
        // absent reservation means no send. An unresolved one is never replayed.
        if t.reconcile && t.input["observe"] != true {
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
        let (_, items) = tx.cli_next_context(&t.key, &self.0.cipher).await?;
        let chain = tx.cli_wake_chain(t).await?;
        drop(tx);
        let Some(socket) = self
            .links()?
            .get(device)
            .filter(|l| l.installed && l.ready)
            .map(|l| l.socket)
        else {
            return Ok(skip("offline"));
        };
        let page = match self
            .op_pinned(
                ctx,
                &source,
                (device, Some(socket)),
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
            if !t.reconcile
                && policy["wakeup"] == true
                && let Some(ms) = supervision::wait_ms(last)
            {
                return Ok(json!({"reschedule":(due-2000+ms).max(now_ms()),"attempt":1}));
            }
            if policy["triage"] != true || policy["decide"] != true && policy["wake"] != true {
                return Ok(skip("disabled"));
            }
            let Some(input) = triage::content(&items, last) else {
                return Ok(skip("triage:none"));
            };
            let reserve = input
                .to_string()
                .chars()
                .map(|c| if c.is_ascii() { 2 } else { 9 * c.len_utf16() })
                .sum::<usize>()
                .div_ceil(6) as i64
                + 600;
            let port = self.assistance()?;
            let judge = Task {
                kind: "triage".into(),
                source: format!("{source}:triage"),
                key: t.key.clone(),
                reconcile: t.reconcile,
                attempt: t.attempt,
                input,
            };
            if !t.reconcile {
                let mut book = self.write(ctx, call).await?;
                if book.cli_book(&judge, "cli-triage", reserve).await? != Booking::Reserved {
                    return Ok(skip("triage:limited"));
                }
                book.commit().await?;
            }
            let mut limit = call.clone();
            limit.deadline = limit.deadline.min(Instant::now() + Duration::from_secs(45));
            let pending = if t.reconcile {
                port.receipt(ctx, "triage", &judge.source, &limit)
            } else {
                port.perform(ctx, &judge, &limit)
            };
            let result = tokio::time::timeout_at(limit.deadline, pending)
                .await
                .unwrap_or(Err(CoreError::UnknownEffect));
            if matches!(
                result,
                Err(CoreError::UnknownEffect | CoreError::Timeout | CoreError::Busy)
            ) {
                return Err(CoreError::UnknownEffect);
            }
            if t.reconcile && matches!(result, Err(CoreError::NotFound)) {
                return Ok(skip("triage:none"));
            }
            self.register_cli_result(ctx, fence, Completion::Triage(&judge, &result))
                .await?;
            let Ok(mut verdict) = result else {
                return Ok(skip("triage:none"));
            };
            if let Some(obj) = verdict.as_object_mut() {
                obj.remove("usage");
            }
            if verdict["on"] == "user" {
                let Ok(fresh) = self
                    .op_pinned(
                        ctx,
                        &source,
                        (device, Some(socket)),
                        "read",
                        json!({"ref":r,"limit":40}),
                        call,
                    )
                    .await
                else {
                    return Ok(skip("read_failed"));
                };
                let Some(items) = fresh["items"].as_array() else {
                    return Ok(skip("read_failed"));
                };
                if items.iter().any(|i| i["ts"].as_i64().is_none())
                    || recent(items, end, now_ms()).is_some()
                    || assistant(items) != Some(last)
                {
                    return Ok(skip("activity_after_turn"));
                }
            }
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
        self.op_pinned(
            ctx,
            &source,
            (device, Some(socket)),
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
            &json!({"state":"blocked","on":"user","questions":[{"question":"continue?","options":["yes","no"]}]}),
            &p,
            0,
            1000,
        );
        assert_eq!(card["reason"], "triage:card");
        assert!(card.get("reschedule").is_none());
        let event = json!({"state":"blocked","on":"ci","what":"tests"});
        assert_eq!(classify(&event, &p, 1, 1000)["reschedule"], 1201000);
        assert_eq!(classify(&event, &p, 6, 1000)["reason"], "triage:card");
        assert_eq!(
            recent(&[json!({"ts":120000,"kind":"user"})], 125000, 130000),
            Some("recent_input")
        );
        assert!(BOUNDARY.is_match("合并并发布"));
    }
}
