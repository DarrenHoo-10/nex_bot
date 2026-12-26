use super::*;
use crate::{CoreError, Result};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

#[derive(Default, Clone)]
pub struct Round {
    pub id: Option<Uuid>,
    pub cursor: Option<(i64, String)>,
    pub directory: bool,
    pub reconciled: bool,
    pub done: bool,
    pub seq: Option<i64>,
    batch: Option<Uuid>,
    more: bool,
    ids: Vec<String>,
    replied: HashMap<String, bool>,
    retried: bool,
    ledger: bool,
}

pub enum Advance {
    Next,
    Complete,
    Retry(Value),
}
pub struct Page {
    pub missing: Vec<(String, String)>,
    pub advance: Advance,
}

impl Round {
    pub fn new(id: Option<Uuid>, cap: &CliAgentsCapability) -> Self {
        Self {
            id,
            ledger: cap.turn_ledger.is_some(),
            ..Self::default()
        }
    }
    pub fn page(&mut self, mut rows: Vec<(i64, String)>) -> Value {
        self.more = rows.len() > 50;
        rows.truncate(50);
        self.cursor = rows.last().cloned();
        self.ids = rows.into_iter().map(|(_, id)| id).collect();
        self.retried = false;
        self.frame()
    }
    fn frame(&mut self) -> Value {
        self.replied.clear();
        let mut v = json!({"type":"cli.resync"});
        if let Some(id) = self.id {
            self.batch = Some(Uuid::new_v4());
            v["syncRoundId"] = json!(id);
            v["batchId"] = json!(self.batch);
            v["hasMore"] = json!(self.more);
        }
        if !self.ids.is_empty() {
            v["reconcileOps"] = json!(self.ids)
        }
        if std::mem::take(&mut self.ledger) {
            v["turnLedger"] = json!(1)
        }
        v
    }
    pub fn reply(&mut self, id: &str, valid: bool) {
        if self.ids.iter().any(|x| x == id) {
            *self.replied.entry(id.into()).or_default() |= valid;
        }
    }
    pub fn finish_page(&mut self, v: &Value) -> Option<Page> {
        if self.batch.is_none()
            || v["syncRoundId"] != json!(self.id)
            || v["batchId"] != json!(self.batch)
        {
            return None;
        }
        let mut missing = vec![];
        let mut reported = HashSet::new();
        if let Some(list) = v.get("missingOps") {
            for m in list.as_array()? {
                let id = m["opId"].as_str()?;
                let reason = m["reason"].as_str()?;
                if !self.ids.iter().any(|s| s == id)
                    || m["status"] != "unknown"
                    || !matches!(
                        reason,
                        "missing_local_record" | "interrupted_local_record" | "in_flight"
                    )
                {
                    return None;
                }
                reported.insert(id);
                missing.push((id.to_string(), reason.to_owned()));
            }
        }
        let mut bad = vec![];
        for id in &self.ids {
            if !reported.contains(id.as_str()) && !*self.replied.get(id)? {
                bad.push(id.clone());
            }
        }
        if !bad.is_empty() && !self.retried {
            self.retried = true;
            self.ids = bad;
            return Some(Page {
                missing,
                advance: Advance::Retry(self.frame()),
            });
        }
        missing.extend(bad.into_iter().map(|id| (id, "invalid_result".into())));
        self.batch = None;
        self.reconciled = !self.more;
        Some(Page {
            missing,
            advance: if self.more {
                Advance::Next
            } else {
                Advance::Complete
            },
        })
    }
    pub fn finish(&mut self, v: &Value) -> bool {
        if self.id.is_some()
            && !self.done
            && self.directory
            && self.reconciled
            && v["syncRoundId"] == json!(self.id)
        {
            self.done = true;
            true
        } else {
            false
        }
    }
}

/// Assemble conversation snapshots away from the durable page. Discard the
/// whole partial update when a socket is replaced or a newer epoch wins.
#[derive(Default)]
pub struct Fragments {
    bytes: usize,
    pending: Option<Value>,
}
impl Fragments {
    pub fn push(&mut self, mut v: Value) -> Result<Option<Value>> {
        if v["view"] != "conversation" {
            return Ok(Some(v));
        }
        if v["reset"] == true {
            *self = Self::default()
        }
        if self.pending.is_none() && v["continues"] != true {
            return Ok(Some(v));
        }
        self.bytes += v["items"].to_string().len();
        if self.bytes > 16 * 1024 * 1024 {
            return Err(CoreError::Invalid);
        }
        let more = v["continues"] == true;
        if let Some(p) = self.pending.as_mut() {
            if p["epoch"] != v["epoch"] {
                return Err(CoreError::Invalid);
            }
            p["items"]
                .as_array_mut()
                .ok_or(CoreError::Invalid)?
                .append(v["items"].as_array_mut().ok_or(CoreError::Invalid)?);
        } else {
            v["reset"] = json!(true);
            self.pending = Some(v)
        }
        if more {
            return Ok(None);
        }
        self.bytes = 0;
        let mut all = self.pending.take().ok_or(CoreError::Invalid)?;
        all["continues"] = json!(false);
        Ok(Some(all))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn require_all_receipts_before_sync() {
        let mut r = Round {
            id: Some(Uuid::new_v4()),
            ledger: true,
            ..Round::default()
        };
        let mut frame = r.page((0..51).map(|i| (9, i.to_string())).collect());
        assert_eq!(frame["turnLedger"], 1);
        assert_eq!(frame["hasMore"], true);
        assert_eq!(r.cursor, Some((9, "49".into())));
        for i in 0..49 {
            r.reply(&i.to_string(), i != 3)
        }
        assert!(r.finish_page(&frame).is_none());
        frame["missingOps"] = json!([{"opId":"50","status":"unknown","reason":"in_flight"}]);
        assert!(r.finish_page(&frame).is_none());
        frame["missingOps"][0]["opId"] = json!("49");
        let Advance::Retry(retry) = r.finish_page(&frame).unwrap().advance else {
            panic!()
        };
        assert!(retry.get("turnLedger").is_none());
        assert_eq!(retry["reconcileOps"], json!(["3"]));
        assert!(r.finish_page(&frame).is_none());
        r.reply("3", true);
        assert!(matches!(
            r.finish_page(&retry).unwrap().advance,
            Advance::Next
        ));
        let last = r.page(vec![]);
        r.finish_page(&last).unwrap();
        assert!(!r.finish(&last));
        r.directory = true;
        assert!(r.finish(&last));
        assert!(!r.finish(&last));
    }
    #[test]
    fn atomic_fragments() {
        let mut f = Fragments::default();
        let mut frame = json!({"view":"conversation","epoch":1,"items":[1],"continues":true});
        assert!(f.push(frame.clone()).unwrap().is_none());
        frame["continues"] = json!(false);
        assert_eq!(f.push(frame).unwrap().unwrap()["items"], json!([1, 1]));
    }
}
