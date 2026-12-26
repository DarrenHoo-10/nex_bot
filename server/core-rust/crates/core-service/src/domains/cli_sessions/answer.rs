use super::*;

const DISCUSS: &str = "用户想先讨论，暂不执行，请等待用户的下一条消息。";
const SKIP: &str = "用户跳过了本次提问，请按你的最佳判断继续。";

pub(super) fn native_answer(card: &Value, b: &Value) -> Result<(Value, Option<&'static str>)> {
    let id = string(b, "id")?;
    let decision = string(b, "decision")?;
    let question = card["kind"] == "question";
    if id.encode_utf16().count() > 128
        || b.get("always").is_some_and(|v| !v.is_boolean())
        || b.get("message")
            .is_some_and(|v| v.as_str().is_none_or(|s| s.encode_utf16().count() > 2000))
        || b.get("answers").is_some_and(|v| {
            v.as_object().is_none_or(|obj| {
                obj.len() > 8
                    || obj.iter().any(|(k, v)| {
                        k == "__proto__"
                            || k.encode_utf16().count() > 1000
                            || v.as_str().is_none_or(|s| s.encode_utf16().count() > 4096)
                    })
            })
        })
    {
        return Err(CoreError::Invalid);
    }
    let guidance = match decision {
        "discuss" if question || card["kind"] == "permission" => Some(DISCUSS),
        "skip" if question => Some(SKIP),
        "allow" | "deny" => None,
        _ => return Err(CoreError::Invalid),
    };
    let mut args = json!({"id":id,"decision":if decision=="allow"{"allow"}else{"deny"}});
    if let Some(text) = guidance {
        if b["always"] == true || b.get("message").is_some() || b.get("answers").is_some() {
            return Err(CoreError::Invalid);
        }
        args["message"] = json!(text);
    } else if let Some(msg) = b["message"].as_str().filter(|m| !m.is_empty()) {
        args["message"] = json!(msg);
    }
    if b["always"] == true && decision == "allow" && !question && card["always"] == true {
        args["always"] = json!(true);
    }
    if question && decision == "allow" {
        let questions = card["questions"].as_array().map_or(&[][..], Vec::as_slice);
        let answers = b["answers"].as_object();
        if questions.is_empty() && answers.is_none_or(|a| a.is_empty()) {
            return Err(CoreError::Invalid);
        }
        for q in questions {
            let name = string(q, "question")?;
            if q["optional"] != true && !b["answers"][name].is_string() {
                return Err(CoreError::Invalid);
            }
        }
        args["answers"] = answers.map_or_else(|| json!({}), |a| Value::Object(a.clone()));
    }
    Ok((args, guidance))
}

impl Hub {
    pub(super) async fn answer_device(
        &self,
        ctx: &WorkspaceContext,
        b: &Value,
        call: &Call,
    ) -> Result<Value> {
        let id = string(b, "id")?;
        let card = self
            .0
            .store
            .read(ctx)
            .await?
            .cli_card(id, &self.0.cipher)
            .await?;
        let key = string(&card, "key")?;
        let (device, r) = split(key)?;
        let (args, guidance) = native_answer(&card, b)?;
        let answer = self
            .op(ctx, &format!("answer:{id}"), device, "answer", args, call)
            .await?;
        if let Some(text) = guidance
            && (r.starts_with("codex:")
                || r.starts_with("agy:")
                || card["tool"] == "TerminalPrompt"
                || answer["outcome"] == "denied_without_reason")
        {
            // The card is already closed. A retried HTTP response must find
            // the same follow-up even if the native turn has since changed.
            let request = format!("guidance:{}", core_domain::legacy_digest::hash(id));
            let input = json!({"requestId":request,"clientMessageId":request,"delivery":"queue","text":text});
            self.submit(ctx, key, &input, call).await?;
        }
        Ok(http::select(&answer, &["outcome"]))
    }

    pub(super) fn overview_devices(&self) -> Result<(Vec<String>, Vec<String>)> {
        let mut online = Vec::new();
        let mut archived = Vec::new();
        for (device, link) in self.links()?.iter().filter(|(_, l)| l.ready) {
            online.push(device.clone());
            archived.extend(
                link.sessions
                    .iter()
                    .filter(|(_, s)| s["archived"] == true)
                    .map(|(k, _)| k.clone()),
            );
        }
        Ok((online, archived))
    }
    pub(super) fn summary_frame(mut overview: Value) -> Value {
        if let Some(o) = overview.as_object_mut() {
            o.remove("needsYou");
        }
        overview["type"] = json!("summary");
        overview
    }
    pub(super) async fn publish_summary(&self) -> Result<()> {
        let (online, archived) = self.overview_devices()?;
        let value = self
            .0
            .store
            .read(&self.0.job)
            .await?
            .cli_overview(&online, &archived)
            .await?;
        self.emit(Self::summary_frame(value));
        Ok(())
    }
}

#[test]
fn legacy_card_decisions_and_required_questions() {
    let wire: Value =
        serde_json::from_str(include_str!("../../../../../fixtures/D25/legacy-wire.json")).unwrap();
    let card = json!({"kind":"question","questions":[{"question":"required"},{"question":"extra","optional":true}]});
    for sample in wire["answers"].as_array().unwrap() {
        let (args, _) =
            native_answer(&card, &json!({"id":"q","decision":sample["decision"]})).unwrap();
        assert_eq!(args, sample["expected"]["args"]);
    }
    let mut b = json!({"id":"q","decision":"allow","always":true,"answers":{"extra":"a"}});
    assert!(native_answer(&card, &b).is_err());
    b["answers"]["required"] = json!("b");
    assert!(native_answer(&card, &b).unwrap().0.get("always").is_none());
    b["message"] = json!("x".repeat(2001));
    assert!(native_answer(&card, &b).is_err());
    assert!(
        native_answer(
            &json!({"kind":"permission"}),
            &json!({"id":"q","decision":"skip"})
        )
        .is_err()
    );
}
