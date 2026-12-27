use super::*;
use core_domain::domains::approvals::sensitive;
use std::collections::HashSet;

fn clean(raw: &str, n: usize, tail: bool) -> String {
    let s = media::private_links(raw.trim());
    if sensitive(&s) || s.contains("-----BEGIN ") || s.contains("-----END ") {
        return String::new();
    }
    let mut size = 0;
    let keep = |c: &char| {
        size += c.len_utf16();
        size <= n
    };
    if tail {
        s.chars()
            .rev()
            .take_while(keep)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    } else {
        s.chars().take_while(keep).collect()
    }
}

pub(super) fn content(items: &[Value], last: &str) -> Option<Value> {
    let last = clean(last, 3000, true);
    if last.encode_utf16().count() < 12 {
        return None;
    }
    let user = items
        .iter()
        .rev()
        .find(|i| i["kind"] == "user")
        .and_then(|i| i["text"].as_str())
        .unwrap_or("");
    let mut seen = HashSet::new();
    let tools = items
        .iter()
        .rev()
        .filter(|i| i["kind"] == "tool")
        .filter_map(|i| i["name"].as_str())
        .map(|s| clean(s, 128, false))
        .filter(|s| !s.is_empty() && seen.insert(s.clone()))
        .take(8)
        .collect::<Vec<_>>();
    Some(
        json!({"lastUserText":clean(user,600,false),"lastAssistantText":last,"tools":tools,
        "purpose":"cli-triage","timeoutMs":45000,"maxOutput":600,"reserved":true}),
    )
}

fn only(v: &Value, names: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|m| m.keys().all(|k| names.contains(&k.as_str())))
}
fn line(v: &Value, n: usize) -> Option<String> {
    let s = v
        .as_str()?
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!s.is_empty() && s.encode_utf16().count() <= n).then_some(s)
}
pub(super) fn questions(v: &Value) -> Option<Vec<Value>> {
    if !only(v, &["state", "on", "questions"]) {
        return None;
    }
    let mut result = vec![];
    let mut seen = HashSet::new();
    for q in v["questions"].as_array()?.iter() {
        if !only(q, &["question", "options"]) || result.len() >= 3 {
            return None;
        }
        let text = line(&q["question"], 300)?;
        if !seen.insert(text.clone()) {
            return None;
        }
        let mut labels = vec![];
        for option in q["options"].as_array()? {
            let label = if only(option, &["label"]) {
                line(&option["label"], 60)?
            } else {
                line(option, 60)?
            };
            if labels.contains(&label) || labels.len() >= 4 {
                return None;
            }
            labels.push(label)
        }
        if labels.len() < 2 {
            return None;
        }
        result.push(json!({"question":text,"options":labels.iter().map(|label|json!({"label":label})).collect::<Vec<_>>() }));
    }
    (!result.is_empty()).then_some(result)
}

pub(super) fn delay(v: &Value) -> Option<i64> {
    if !only(v, &["state", "on", "what", "checkMinutes", "checkMs"])
        || v.get("checkMs").is_some() && v.get("checkMinutes").is_some()
    {
        return None;
    }
    line(&v["what"], 80)?;
    let ms = if let Some(m) = v.get("checkMinutes") {
        (m.as_f64()? * 60000.0).round() as i64
    } else if let Some(n) = v.get("checkMs") {
        n.as_i64()?
    } else {
        600000
    };
    Some(ms.clamp(120000, 14400000))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn input_is_redacted_before_clipping_and_schema_rejects_extra_fields() {
        assert!(content(&[], "short").is_none());
        assert!(content(&[], "-----BEGIN PRIVATE KEY-----\nabc").is_none());
        let mut items = vec![json!({"kind":"user","text":"-----BEGIN PRIVATE KEY-----"})];
        for n in 0..15 {
            items.push(json!({"kind":"tool","name":format!("tool{n}")}))
        }
        let input = content(&items, &"x".repeat(4000)).unwrap();
        assert_eq!(input["lastUserText"], "");
        assert_eq!(input["lastAssistantText"].as_str().unwrap().len(), 3000);
        assert_eq!(input["tools"].as_array().unwrap().len(), 8);
        assert!(questions(&json!({"questions":[{"question":"x","options":["y","y"]}]})).is_none());
        assert!(questions(&json!({"questions":[{"question":"x","options":["y",{"label":"z","args":"ignored"}]}]})).is_none());
        assert!(delay(&json!({"on":"ci","what":" "})).is_none());
        assert!(delay(&json!({"what":"CI","checkMinutes":"bad"})).is_none());
        assert_eq!(delay(&json!({"what":"CI","checkMinutes":1})), Some(120000));
    }
}
