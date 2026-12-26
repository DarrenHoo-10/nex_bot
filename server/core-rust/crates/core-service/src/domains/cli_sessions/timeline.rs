use super::*;
const DAY: i64 = 86400000;
fn calendar(from: i64, to: i64) -> Result<Vec<(String, i64, i64)>> {
    let mut date = REPORTING_ZONE.local_date(from)?;
    let mut start = REPORTING_ZONE.at(date, "00:00")?;
    let mut days = Vec::new();
    while start < to {
        let tomorrow = date.tomorrow().map_err(|_| CoreError::CLI_INVALID_RANGE)?;
        let end = REPORTING_ZONE.at(tomorrow, "00:00")?;
        days.push((date.to_string(), start, end));
        date = tomorrow;
        start = end;
    }
    Ok(days)
}
fn n(v: &Value, k: &str) -> i64 {
    v[k].as_i64().unwrap_or(0)
}
/// Ledger intervals replace the overlapping portion of a coarse running span.
/// Wait intervals keep priority over both sources.
fn merge(mut ledger: Vec<Value>, spans: Vec<Value>) -> Vec<Value> {
    let mut intervals = ledger
        .iter()
        .map(|v| (n(v, "s"), n(v, "e")))
        .collect::<Vec<_>>();
    intervals.sort_unstable();
    let mut covered: Vec<(i64, i64)> = vec![];
    for (start, end) in intervals {
        if let Some(t) = covered.last_mut()
            && t.1 >= start
        {
            t.1 = t.1.max(end)
        } else {
            covered.push((start, end))
        }
    }
    for mut span in spans {
        if span["kind"] == "wait" {
            ledger.push(span);
            continue;
        }
        let mut start = n(&span, "s");
        let end = n(&span, "e");
        for &(a, b) in &covered[covered.partition_point(|p| p.1 <= start)..] {
            if a >= end {
                break;
            }
            if a > start {
                let mut piece = span.clone();
                piece["s"] = json!(start);
                piece["e"] = json!(a);
                piece["outcome"] = json!("end");
                piece["id"] = json!(format!("{}@{start}", span["id"].as_str().unwrap_or("")));
                ledger.push(piece)
            }
            start = start.max(b)
        }
        if start < end {
            span["s"] = json!(start);
            ledger.push(span)
        }
    }
    ledger.sort_by_key(|v| (n(v, "s"), -n(v, "e")));
    ledger
}
fn lane(t: &[Value]) -> Vec<Value> {
    let mut boundaries = t
        .iter()
        .flat_map(|s| [n(s, "s"), n(s, "e")])
        .collect::<Vec<_>>();
    boundaries.sort_unstable();
    boundaries.dedup();
    let (mut waits, mut runs) = (Vec::<usize>::new(), Vec::<usize>::new());
    let mut i = 0;
    let mut prev = None;
    let mut out: Vec<Value> = vec![];
    for pair in boundaries.windows(2) {
        let (s, e) = (pair[0], pair[1]);
        while i < t.len() && n(&t[i], "s") <= s {
            if t[i]["kind"] == "wait" {
                waits.push(i)
            } else {
                runs.push(i)
            }
            i += 1
        }
        for stack in [&mut waits, &mut runs] {
            while stack.last().is_some_and(|&j| n(&t[j], "e") <= s) {
                stack.pop();
            }
        }
        let current = waits.last().or_else(|| runs.last()).copied();
        if let Some(j) = current {
            if current != prev {
                let mut piece = t[j].clone();
                if n(&piece, "s") != s {
                    piece["id"] = json!(format!("{}@{s}", t[j]["id"].as_str().unwrap_or("")))
                }
                piece["s"] = json!(s);
                out.push(piece)
            }
            if let Some(piece) = out.last_mut() {
                piece["e"] = json!(e);
                piece["outcome"] = if t[j]["outcome"] == "open" && e < n(&t[j], "e") {
                    json!("end")
                } else {
                    t[j]["outcome"].clone()
                }
            }
        }
        prev = current;
    }
    out
}
impl Hub {
    pub(super) async fn timeline(
        &self,
        ctx: &WorkspaceContext,
        q: &Value,
        call: &Call,
    ) -> Result<Value> {
        let (from, to) = window(q)?;
        let now = now_ms();
        let hours = to - from <= 93600000;
        let model = self.settings(ctx, "summary-settings", call).await?;
        let summary_model = if model["available"] == true {
            model["selection"]["model"].clone()
        } else {
            Value::Null
        };
        let mut tx = self.0.store.read(ctx).await?;
        let rows = tx.cli_window(from, to, now, hours).await?;
        let keys = rows
            .chunk_by(|a, b| a["session_key"] == b["session_key"])
            .map(|group| string(&group[0], "session_key"))
            .collect::<Result<Vec<_>>>()?;
        let metadata = tx
            .cli_timeline_sessions(&keys, hours, !summary_model.is_null())
            .await?;
        drop(tx);
        let mut sessions = HashMap::new();
        {
            let links = self.links()?;
            for mut session in metadata {
                session["online"] = json!(links.contains_key(string(&session, "deviceId")?));
                sessions.insert(string(&session, "key")?.to_owned(), session);
            }
        }
        render(
            (from, to),
            now,
            &summary_model,
            &sessions,
            &rows,
            &self.0.cipher,
        )
    }
}
fn window(q: &Value) -> Result<(i64, i64)> {
    let get = |k: &str| {
        q[k].as_str()
            .filter(|s| s.len() <= 15 && s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse::<i64>().ok())
            .ok_or(CoreError::CLI_INVALID_RANGE)
    };
    let (from, to) = (get("from")?, get("to")?);
    if !(1..=7 * DAY + 3600000).contains(&(to - from)) {
        return Err(CoreError::CLI_INVALID_RANGE);
    }

    Ok((from, to))
}
fn render(
    (from, to): (i64, i64),
    now: i64,
    summary_model: &Value,
    sessions: &HashMap<String, Value>,
    rows: &[Value],
    cipher: &WorkspaceCipher,
) -> Result<Value> {
    let hours = to - from <= 93600000;
    let days = if hours { vec![] } else { calendar(from, to)? };

    let mut output = vec![];
    for group in rows.chunk_by(|a, b| a["session_key"] == b["session_key"]) {
        let key = string(&group[0], "session_key")?;
        let Some(session) = sessions.get(key) else {
            continue;
        };
        let mut base = json!({"key":key,"state":session["state"],"title":session["title"].as_str().filter(|s|!s.is_empty()).unwrap_or(string(session,"nativeId")?)});

        if !summary_model.is_null()
            && let Some(saved) = session.get("saved")
            && let Some(data) = saved["data"].as_str()
            && let Ok(mut summary) = cipher.decrypt_json::<Value>(data)
            && (summary["title"].is_string()
                || summary["goal"].is_string()
                    && summary["done"].is_array()
                    && summary["now"].is_string()
                    && summary["next"].is_string())
        {
            summary["generatedAt"] = saved["generatedAt"].clone();
            base["summary"] = summary;
        }
        let mut ledger = vec![];
        let mut spans = vec![];
        for row in group {
            let turn = row["kind"] == "turn";
            let wait = row["kind"] == "waiting";
            let start = n(row, "started_at");
            let live = row["ended_at"].is_null()
                && (!turn || session["online"] == true && session["state"] == "running");
            let end = row["ended_at"].as_i64().unwrap_or_else(|| {
                if live {
                    now
                } else {
                    (start + 1).max(now.min(n(session, "lastActivityAt")))
                }
            });
            let s = start.max(from);
            let e = end.min(to);
            if s >= e {
                continue;
            }
            let mut v = json!({"id":row["id"],"s":s,"e":e,"kind":if wait{"wait"}else{"run"},"outcome":if !live&&row["outcome"]=="open"{json!("end")}else{row["outcome"].clone()}});
            if turn {
                if hours {
                    let digest: Value = cipher.decrypt_json(string(row, "body")?)?;
                    for k in ["plan", "prompt", "reply", "events"] {
                        if let Some(value) = digest.get(k) {
                            v[k] = value.clone()
                        }
                    }
                    for ev in v["events"].as_array_mut().into_iter().flatten() {
                        ev["ts"] = json!(n(ev, "ts") + start - n(&digest, "startedAt"))
                    }
                }
                ledger.push(v)
            } else {
                if hours
                    && wait
                    && session["hasLedger"] == true
                    && let Some(req) = row["request"].as_str()
                {
                    v["prompt"] = cipher.decrypt_json::<Value>(req)?["summary"].clone()
                }
                spans.push(v)
            }
        }
        let has = !ledger.is_empty() || session["hasLedger"] == true;
        let segments = merge(ledger, spans);
        if segments.is_empty() {
            continue;
        }
        if hours {
            base["online"] = session["online"].clone();
            base["hasLedger"] = json!(has);
            if let Some(w) = session.get("waitingFor") {
                base["waitingFor"] = w.clone()
            }
            base["turns"] = json!(lane(&segments))
        } else {
            let mut stats = vec![];
            for (date, start, end) in &days {
                let end = *end;
                let mut prev = *start;
                let mut count = 0;
                let mut active = 0;
                for t in &segments {
                    let s = n(t, "s");
                    let e = n(t, "e");
                    if e <= *start || s >= end {
                        continue;
                    }
                    count += 1;
                    active += (e.min(end) - prev.max(s)).max(0);
                    prev = prev.max(e.min(end))
                }
                if count > 0 {
                    stats.push(json!({"date":date,"activeMs":active,"turns":count}))
                }
            }
            base["days"] = json!(stats)
        }
        output.push(base)
    }
    let mut v = json!({"level":if hours{"hours"}else{"days"},"now":now,"sessions":output,"summaryModel":summary_model});
    if !hours {
        v["days"] = json!(days.iter().map(|d| &d.0).collect::<Vec<_>>())
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]

    fn legacy_full_timeline() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../../fixtures/D25/cli-timeline.json"
        ))
        .unwrap();
        let cipher = WorkspaceCipher::from_root(&[7; 32], None).unwrap();
        for range in fixture["ranges"].as_array().unwrap() {
            assert_eq!(
                window(range)
                    .ok()
                    .map(|(from, to)| json!({"from":from,"to":to}))
                    .unwrap_or(Value::Null),
                range["expected"]
            );
        }
        for case in fixture["result"].as_array().unwrap() {
            let mut rows = case["rows"].as_array().unwrap().clone();
            for row in &mut rows {
                row["session_key"] = case["session"]["key"].clone();
                for k in ["body", "request"] {
                    if let Some(text) = row[k].as_str() {
                        row[k] = json!(cipher.encrypt(text).unwrap());
                    }
                }
            }
            let mut session = case["session"].clone();
            session["hasLedger"] = case["hasLedger"].clone();
            session["saved"] = json!({"data":cipher.encrypt_json(&case["summary"]["summary"]).unwrap(),"generatedAt":case["summary"]["summary"]["generatedAt"]});
            let sessions = HashMap::from([(session["key"].as_str().unwrap().to_owned(), session)]);
            let actual = render(
                (n(case, "from"), n(case, "to")),
                n(case, "now"),
                &case["model"],
                &sessions,
                &rows,
                &cipher,
            )
            .unwrap();
            assert_eq!(actual, case["expected"]);
            let mut damaged = sessions;
            for session in damaged.values_mut() {
                session["saved"]["data"] = json!("invalid");
            }
            let degraded = render(
                (n(case, "from"), n(case, "to")),
                n(case, "now"),
                &case["model"],
                &damaged,
                &rows,
                &cipher,
            )
            .unwrap();
            assert!(
                degraded["sessions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|s| s.get("summary").is_none())
            );
        }
    }
    #[test]
    fn resumes_after_wait() {
        let v = merge(
            vec![json!({"s":1,"e":10,"id":"x","kind":"run","outcome":"open"})],
            vec![json!({"s":2,"e":5,"kind":"wait","id":"w"})],
        );
        let l = lane(&v);
        assert_eq!(l.len(), 3);
        assert_eq!(l[2]["id"], "x@5");
        assert_eq!(l[0]["outcome"], "end");
        assert_eq!(l[2]["outcome"], "open")
    }
    #[test]
    fn shanghai_midnight() {
        assert_eq!(
            calendar(0, 57600001).unwrap(),
            vec![
                ("1970-01-01".to_string(), -28800000, 57600000),
                ("1970-01-02".to_string(), 57600000, 144000000)
            ]
        );
        assert_eq!(calendar(57600000, 57600001).unwrap()[0].0, "1970-01-02");
        let days = calendar(646845000000, 646845000001).unwrap();
        assert_eq!(days[0].0, "1990-07-02");
        assert_eq!(days[0].1, 646844400000);
        for (date, hours) in [("1990-04-15", 23), ("1990-09-16", 25)] {
            let t = REPORTING_ZONE.at(date.parse().unwrap(), "00:00").unwrap();
            let span = &calendar(t, t + 1).unwrap()[0];
            assert_eq!(span.2 - span.1, hours * 3600000);
        }
    }
}
