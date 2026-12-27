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
    let Some(index) = items.iter().rposition(|row| {
        prompt(row)
            && plan["hash"].as_str().is_none_or(|hash| {
                row["text"]
                    .as_str()
                    .is_some_and(|text| prompt_hash(text) == hash)
            })
    }) else {
        return (plan["reason"] == "error" && items.is_empty()).then_some("");
    };
    let segment = &items[index + 1..];
    let end = segment.iter().position(prompt).unwrap_or(segment.len());
    let historical = plan["observedTurn"] != plan["turn"]
        || plan["observedEnd"]
            .as_i64()
            .is_some_and(|at| Some(at) != plan["end"].as_i64());
    let answer = segment[..end].iter().rev().find(|row| {
        if row["kind"] != "assistant" || !row["text"].as_str().is_some_and(|t| !t.trim().is_empty())
        {
            return false;
        }
        // A later turn may have appended messages to the same segment.
        // Only accept a historical reply with a matching device timestamp.
        let at = row["turnInfo"]["endedAt"].as_i64();
        if historical {
            at.is_some() && at == plan["end"].as_i64()
        } else {
            true
        }
    });
    let Some(answer) = answer else {
        return (plan["reason"] == "error").then_some("");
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
