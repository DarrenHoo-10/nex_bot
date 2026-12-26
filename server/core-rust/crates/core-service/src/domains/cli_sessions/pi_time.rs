//! Pi's filesystem mtime and native transcript timestamps follow different
//! rounding rules in pi-native.ts. Normalize before persistence and browser delivery.
use super::*;

fn millis(row: &mut Value, key: &str, filesystem: bool) {
    let Some(v) = row.get_mut(key) else { return };
    if !v.is_f64() {
        return;
    }
    if let Some(n) = v
        .as_f64()
        .filter(|n| (0.0..=9_007_199_254_740_991.0).contains(n))
    {
        *v = Value::from(if filesystem { n.round() } else { n.floor() } as i64);
    }
}

fn turn(row: &mut Value) {
    millis(row, "startedAt", false);
    millis(row, "endedAt", false);
    if let Some(events) = row.get_mut("events").and_then(Value::as_array_mut) {
        for event in events {
            millis(event, "ts", false);
        }
    }
}

fn items(page: &mut Value) {
    if let Some(items) = page.get_mut("items").and_then(Value::as_array_mut) {
        for item in items {
            millis(item, "ts", false);
            if let Some(info) = item.get_mut("turnInfo") {
                turn(info);
            }
        }
    }
}

pub(super) fn frame(frame: &mut Value) {
    if frame["type"] == "cli.sessions" {
        if let Some(upserts) = frame.get_mut("upserts").and_then(Value::as_array_mut) {
            for row in upserts.iter_mut().filter(|row| row["engine"] == "pi") {
                millis(row, "lastActivityAt", true);
                millis(row, "createdAt", false);
            }
        }
        return;
    }
    if !is_pi(&frame["ref"]) {
        return;
    }
    match frame["type"].as_str() {
        Some("cli.items") => items(frame),
        Some("cli.turn") => millis(frame, "endedAt", false),
        Some("cli.turns") => {
            millis(frame, "deviceNow", false);
            if let Some(turns) = frame.get_mut("turns").and_then(Value::as_array_mut) {
                for t in turns {
                    turn(t);
                }
            }
        }
        _ => {}
    }
}

pub(super) fn is_pi(reference: &Value) -> bool {
    matches!(reference.as_str().and_then(session_ref), Some(("pi", _)))
}

pub(super) fn result(op: &str, result: &mut Value) {
    match op {
        "read" => items(result),
        "file" => millis(result, "mtime", true),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi_directory_rounds_mtime_without_changing_sequence_or_other_engines() {
        let mut v = json!({"type":"cli.sessions","seq":2.5,"upserts":[
            {"engine":"pi","lastActivityAt":1700000000000.5,"createdAt":1699999999999.875},
            {"engine":"pi","lastActivityAt":100.125},
            {"engine":"codex","lastActivityAt":12.75}
        ]});
        frame(&mut v);
        assert_eq!(
            v["upserts"][0]["lastActivityAt"].as_i64(),
            Some(1700000000001)
        );
        assert_eq!(v["upserts"][0]["createdAt"].as_i64(), Some(1699999999999));
        assert_eq!(v["upserts"][1]["lastActivityAt"].as_i64(), Some(100));
        assert!(v["upserts"][1].get("createdAt").is_none());
        assert_eq!(v["upserts"][2]["lastActivityAt"], 12.75);
        assert_eq!(v["seq"], 2.5);
        let again = v.clone();
        frame(&mut v);
        assert_eq!(v, again);
    }

    #[test]
    fn transcript_and_read_share_integer_timestamps() {
        let mut push = json!({"type":"cli.items","ref":"pi:sample","items":[
            {"ts":55.99,"seq":3.1,"turnInfo":{"startedAt":54.95,"endedAt":56.0},"input":{"ts":5.5}}
        ]});
        let mut read = json!({"items":push["items"]});
        frame(&mut push);
        result("read", &mut read);
        assert_eq!(push["items"], read["items"]);
        assert_eq!(
            read["items"][0],
            json!({"ts":55,"seq":3.1,"turnInfo":{"startedAt":54,"endedAt":56},"input":{"ts":5.5}})
        );
        let mut file = json!({"mtime":1000.75});
        result("file", &mut file);
        assert_eq!(file["mtime"], 1001);
    }

    #[test]
    fn turn_events_keep_null_end_and_invalid_values_do_not_become_valid() {
        let mut v = json!({"type":"cli.turns","ref":"pi:n","deviceNow":3000.5,"turns":[
            {"startedAt":2500.9,"endedAt":null,"events":[{"ts":2501.1}]},
            {"startedAt":-0.1,"endedAt":9007199254740992.0}
        ]});
        frame(&mut v);
        assert_eq!(v["deviceNow"], 3000);
        assert_eq!(
            v["turns"][0],
            json!({"startedAt":2500,"endedAt":null,"events":[{"ts":2501}]})
        );
        assert_eq!(v["turns"][1]["startedAt"], -0.1);
        assert!(v["turns"][1]["endedAt"].as_i64().is_none());
    }
}
