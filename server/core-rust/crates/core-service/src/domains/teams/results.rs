use super::*;
use core_domain::domains::teams::shots::prompt_hash;

/// A reply to a different human message must never become the dispatch result.
pub(crate) fn dispatch_reply<'a>(page: &'a Value, plan: &Value) -> Option<&'a str> {
    if page["view"] != "conversation" {
        return None;
    }
    let items = page["items"].as_array()?;
    let prompt = |row: &Value| {
        row["kind"] == "user"
            && row["queued"] != true
            && !row["text"]
                .as_str()
                .is_some_and(|s| s.trim_start().starts_with("<!-- nexagent-team:"))
    };
    let index = items.iter().rposition(|row| {
        prompt(row)
            && plan["hash"].as_str().is_none_or(|hash| {
                row["text"]
                    .as_str()
                    .is_some_and(|text| prompt_hash(text) == hash)
            })
    })?;
    let segment = &items[index + 1..];
    let end = segment.iter().position(prompt).unwrap_or(segment.len());
    let Some(answer) = segment[..end].iter().rev().find(|row| {
        row["kind"] == "assistant" && row["text"].as_str().is_some_and(|t| !t.trim().is_empty())
    }) else {
        // Errors and interrupts can end before the first token. Require the
        // latest matching prompt and a terminal event for this exact turn.
        return (end == segment.len()
            && plan["hash"].is_string()
            && matches!(plan["reason"].as_str(), Some("error" | "interrupted"))
            && !segment.iter().any(|row| {
                row["turnInfo"]["state"] == "running"
                    || row["turnInfo"]["endedAt"]
                        .as_i64()
                        .is_some_and(|at| Some(at) != plan["end"].as_i64())
            }))
        .then_some("");
    };
    if answer["turnInfo"]["state"] == "running"
        || answer["turnInfo"]["endedAt"]
            .as_i64()
            .is_some_and(|at| Some(at) != plan["end"].as_i64())
    {
        return None;
    }
    answer["text"].as_str()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_textless_failure_requires_the_latest_matching_dispatch() {
        let mut plan = json!({"hash":prompt_hash("expected"),"end":9,"reason":"end"});
        let mut page = json!({"view":"conversation","items":[{"kind":"user","text":"expected"}]});
        assert_eq!(dispatch_reply(&page, &plan), None);
        for reason in ["error", "interrupted"] {
            plan["reason"] = json!(reason);
            assert_eq!(dispatch_reply(&page, &plan), Some(""));
        }
        page["items"][0]["text"] = json!("unrelated");
        assert_eq!(dispatch_reply(&page, &plan), None);
        page["items"][0]["text"] = json!("expected");
        page["items"]
            .as_array_mut()
            .unwrap()
            .push(json!({"kind":"user","text":"newer prompt"}));
        assert_eq!(dispatch_reply(&page, &plan), None);
    }

    #[test]
    fn evidence_is_bound_to_dispatch_prompt_and_device_end() {
        let plan = json!({"hash":prompt_hash("expected"),"end":9});
        let mut page = json!({"view":"conversation","items":[{"kind":"user","text":"expected"},
            {"kind":"assistant","text":"verified","turnInfo":{"endedAt":9}},{"kind":"user","text":"other"},{"kind":"assistant","text":"private"}]});
        assert_eq!(dispatch_reply(&page, &plan), Some("verified"));
        page["items"][1]["turnInfo"]["endedAt"] = json!(10);
        assert_eq!(dispatch_reply(&page, &plan), None);
        page["items"][0]["text"] = json!("different");
        assert_eq!(dispatch_reply(&page, &plan), None);
    }
}
