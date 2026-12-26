use super::*;
pub fn defaults() -> Value {
    json!({"aliases":[],"directThreshold":0.35,"banterThreshold":0.81,"banterEnabled":true,"jevContextCount":5,"botContextCount":8,"shortAckMaxLen":2,"shortAckStopwords":[
  "好的", "收到", "哈哈", "哈哈哈", "哈哈哈哈", "ok", "好", "嗯", "嗯嗯",
  "谢谢", "666", "牛", "是的", "对", "行", "哦", "哦哦",
],"ignoreMentionOthers":true,"ignoreOtherBots":true,"criteria":{"namedTrue": "The sender addresses the assistant by its name or alias, or explicitly directs a question, task, or instruction to the assistant.", "namedFalse": "The sender does not name the assistant, only says generic '你' without naming the assistant, or @mentions someone else.", "followupTrue": "Looking at `recent_messages`, the sender is following up on, responding to, or correcting what the assistant recently said.", "followupFalse": "The sender is talking to other members, starting an unrelated topic, or has no clear link to the assistant's recent message.", "banterTrue": "Group members are joking around, sharing memes, teasing, or riffing playfully, and a short witty remark from the assistant would fit naturally without being intrusive.", "banterFalse": "It is a normal work discussion, serious question, private conversation between two members, factual announcement, or brief acknowledgement."}})
}
pub fn merge(mut base: Value, patch: &Value) -> Value {
    for (k, n, l) in [("aliases", 20, 40), ("shortAckStopwords", 80, 24)] {
        if patch[k].is_array() || patch[k].is_string() {
            base[k] = json!(words(&patch[k], n, l))
        }
    }
    for (k, lo, hi, default) in [
        ("directThreshold", 0.05, 0.99, 0.35),
        ("banterThreshold", 0.05, 1., 0.81),
        ("jevContextCount", 1., 20., 5.),
        ("botContextCount", 1., 30., 8.),
        ("shortAckMaxLen", 0., 10., 2.),
    ] {
        if let Some(v) = patch.get(k) {
            let x = v
                .as_f64()
                .or_else(|| value(v).trim().parse().ok())
                .filter(|n| n.is_finite())
                .unwrap_or(default)
                .clamp(lo, hi);
            base[k] = if hi > 1. {
                json!(x.round() as i64)
            } else {
                json!(x)
            }
        }
    }
    for k in ["banterEnabled", "ignoreMentionOthers", "ignoreOtherBots"] {
        if patch[k].is_boolean() {
            base[k] = patch[k].clone()
        }
    }
    for k in [
        "namedTrue",
        "namedFalse",
        "followupTrue",
        "followupFalse",
        "banterTrue",
        "banterFalse",
    ] {
        let v = value(&patch["criteria"][k]).trim();
        if !v.is_empty() {
            base["criteria"][k] = clip(v, 400).into()
        }
    }
    base
}
pub fn wake(
    scores: &Value,
    config: &Value,
    explicit: Option<&'static str>,
) -> (bool, &'static str) {
    let n = |key: &str| scores[key].as_f64().unwrap_or(0.);
    if n("wantsSilence") >= 0.85 && n("needsAnswer") < 0.35 {
        return (false, "no_reply_requested");
    }
    if let Some(reason) = explicit {
        return (true, reason);
    }
    let recipient = &scores["recipient"];
    let prob = recipient["probability"].as_f64().unwrap_or(0.);
    if recipient["value"] == "others" && prob >= 0.65 {
        return (false, "other_participants");
    }
    let threshold = config["directThreshold"].as_f64().unwrap_or(0.35);
    if n("named").max(n("followup")) >= threshold {
        return (
            true,
            if n("named") >= n("followup") {
                "named"
            } else {
                "followup"
            },
        );
    }
    if recipient["value"] == "assistant" && prob >= threshold.max(0.7) {
        return (true, "addressed");
    }
    if recipient["value"] == "group" && prob >= 0.65 && n("needsAnswer") >= 0.8 {
        return (true, "group_help");
    }
    if config["banterEnabled"] == true
        && n("banter") >= config["banterThreshold"].as_f64().unwrap_or(0.81)
    {
        return (true, "banter");
    }
    (false, "below_threshold")
}
// Keep the legacy predicate, including the surprising "never" and "always" cases.
pub fn responds(trigger: &str, mention: bool, participated: bool, mentions: usize) -> bool {
    mention
        || trigger == "never"
        || (trigger == "topic" && participated)
        || (trigger == "ambient" && mentions == 0)
}

pub fn precheck(
    text: &str,
    names: &[String],
    mentioned: bool,
    others: bool,
    reply: bool,
    skip_ack: bool,
    cfg: &Value,
) -> Option<(bool, &'static str)> {
    if mentioned {
        return Some((true, "mention"));
    }
    if others && !reply && cfg["ignoreMentionOthers"] == true {
        return Some((false, "mention_other"));
    }
    if reply {
        return Some((true, "reply_to_bot"));
    }
    let lower = text.trim().to_lowercase();
    if names.iter().any(|name| {
        let name = name.trim().to_lowercase();
        !name.is_empty()
            && lower.strip_prefix(&name).is_some_and(|suffix| {
                suffix.chars().next().is_none_or(|c| {
                    c.is_whitespace() || ",，.。:：!！?？~～、；;（(「“\"'-".contains(c)
                })
            })
    }) {
        return Some((true, "name_prefix"));
    }
    let clean =
        lower.trim_end_matches(|c: char| c.is_whitespace() || "。！!？?~～.…,，".contains(c));
    if !skip_ack
        && (clean.chars().count() <= cfg["shortAckMaxLen"].as_u64().unwrap_or(2) as usize
            || cfg["shortAckStopwords"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|w| value(w).to_lowercase() == clean))
    {
        return Some((false, "short_ack"));
    }
    None
}
