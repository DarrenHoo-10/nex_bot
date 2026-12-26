use super::*;
use time::{Duration as Span, OffsetDateTime};

const DAY: i64 = 86400000;
fn day(t: i64) -> i64 {
    (t + 28800000).div_euclid(DAY) * DAY - 28800000
}
fn date(t: i64) -> Result<String> {
    Ok(
        (OffsetDateTime::from_unix_timestamp(t / 1000)
            .map_err(|_| CoreError::CLI_INVALID_RANGE)?
            + Span::hours(8))
        .date()
        .to_string(),
    )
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
        let now = now_ms();
        let hours = to - from <= 93600000;
        let mut days = vec![];
        if !hours {
            let mut t = day(from);
            while t < to {
                days.push((date(t)?, t));
                t += DAY
            }
        }
        let model = self.settings(ctx, "summary-settings", call).await?;
        let summary_model = if model["available"] == true {
            model["selection"]["model"].clone()
        } else {
            Value::Null
        };
        let sessions = self
            .sessions(ctx, None)
            .await?
            .into_iter()
            .filter_map(|s| Some((s["key"].as_str()?.to_owned(), s)))
            .collect::<HashMap<_, _>>();
        let mut tx = self.0.store.read(ctx).await?;
        let rows = tx.cli_window(from, to, now, hours).await?;
        let mut output = vec![];
        for group in rows.chunk_by(|a, b| a["session_key"] == b["session_key"]) {
            let key = string(&group[0], "session_key")?;
            let Some(session) = sessions.get(key) else {
                continue;
            };
            let mut base = json!({"key":key,"state":session["state"],"title":session["title"].as_str().filter(|s|!s.is_empty()).unwrap_or(string(session,"nativeId")?)});
            if !summary_model.is_null() {
                let summary = tx.cli_summary(key, &self.0.cipher).await?;
                if let Some(s) = summary.get("summary") {
                    base["summary"] = s.clone()
                }
            }
            let mut ledger = vec![];
            let mut spans = vec![];
            for row in group {
                let turn = row["kind"] == "turn";
                let wait = row["kind"] == "waiting";
                let start = n(row, "started_at");
                let live = !turn || session["online"] == true && session["state"] == "running";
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
                        let digest: Value = self.0.cipher.decrypt_json(string(row, "body")?)?;
                        for k in ["plan", "prompt", "reply", "events"] {
                            v[k] = digest[k].clone()
                        }
                        for ev in v["events"].as_array_mut().into_iter().flatten() {
                            ev["ts"] = json!(n(ev, "ts") + start - n(&digest, "startedAt"))
                        }
                    }
                    ledger.push(v)
                } else {
                    if let Some(req) = row["request"].as_str() {
                        v["prompt"] = self.0.cipher.decrypt_json::<Value>(req)?["summary"].clone()
                    }
                    spans.push(v)
                }
            }
            let has = !ledger.is_empty();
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
                for (date, start) in &days {
                    let end = *start + DAY;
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
}
#[cfg(test)]
mod tests {
    use super::*;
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
        assert_eq!(day(0), -28800000);
        assert_eq!(date(57600000).unwrap(), "1970-01-02")
    }
}
