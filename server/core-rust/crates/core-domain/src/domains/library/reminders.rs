use super::{
    content::normalize,
    shelf::{Shelf, number},
    wiki::*,
    *,
};
use crate::zone::Zone;
use crate::{legacy_crypto::WorkspaceCipher, legacy_digest::hash};
use indexmap::IndexMap;
use jiff::ToSpan;
use serde_json::json;
use std::collections::HashSet;
const DAY: i64 = 86400000;
const KINDS: [&str; 5] = ["review", "todo", "chapter", "connection", "audit"];
#[derive(Clone)]
pub struct Reminders {
    pub version: i64,
    pub state: Value,
    zone: Zone,
}
#[derive(Default)]
pub struct Inputs {
    /// D10 supplies eligible owner todos (including overdue); D27 supplies
    /// authorized resident titles, pinned sources and the live bot permission.
    pub todos: Vec<Value>,
    pub topics: Vec<String>,
    pub can_read: bool,
    pub pinned: Vec<Value>,
    pub findings: Vec<Value>,
    pub disputed: HashSet<String>,
    pub unread_digest: bool,
}
pub trait Reader<T>: Send + Sync {
    fn inputs<'a>(&'a self, tx: &'a mut T, state: &'a Value, at: i64) -> Reply<'a, Inputs>;
}
pub trait Publisher<T>: Reader<T> {
    /// Idempotent by day, stores counts only under memory.library.review.
    fn review<'a>(
        &'a self,
        tx: &'a mut T,
        day: &'a str,
        stale: usize,
        conflicts: usize,
    ) -> Reply<'a, ()>;
    /// D07 publish under source_key in this transaction, with dispatch via outbox.
    fn publish<'a>(
        &'a self,
        tx: &'a mut T,
        bot: &'a str,
        source: &'a str,
        content: &'a str,
        at: i64,
    ) -> Reply<'a, bool>;
}
fn reminder_zone(name: &str) -> Result<Zone> {
    Zone::parse(name).map_err(|_| error(400, "提醒时区无效"))
}
pub(super) fn norm(t: &str) -> String {
    normalize(t)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
fn keywords(v: &Value, policy: &dyn Policy) -> Result<String> {
    let raw = v
        .as_str()
        .filter(|s| units(s) <= 2048)
        .ok_or_else(|| error(400, "提醒关键词格式无效"))?;
    let mut terms = IndexMap::new();
    for word in raw
        .split([',', '，', '、', ';', '；', '\r', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let key = norm(word);
        if !(2..=40).contains(&key.chars().count())
            || !key.chars().any(char::is_alphanumeric)
            || policy.looks_secret(&key)
        {
            return Err(error(
                400,
                "每个关键词需包含文字或数字，长度为 2 到 40 个字符，请勿填写密钥",
            ));
        }
        terms.insert(key, word);
    }
    if terms.len() > 12 {
        return Err(error(400, "每组最多填写 12 个关键词"));
    }
    Ok(terms.into_values().collect::<Vec<_>>().join("，"))
}
pub(super) fn mentions(text: &str, term: &str) -> bool {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
    !term.is_empty()
        && text.match_indices(term).any(|(i, _)| {
            !(word(term.chars().next()) && word(text[..i].chars().next_back())
                || word(term.chars().next_back()) && word(text[i + term.len()..].chars().next()))
        })
}
impl Reminders {
    pub fn load(version: i64, mut state: Value, cipher: &WorkspaceCipher) -> Result<Self> {
        let mut opts = json!({"discover":false,"audit":false,"enabled":false,"botId":"","hour":10,"days":7,"timeZone":"Asia/Shanghai","focus":"","muted":"","useTopics":true});
        if let Some(map) = state["options"].as_object() {
            opts.as_object_mut().unwrap().extend(map.clone())
        }
        if let Some(raw) = state["encryptedInterests"]
            .as_str()
            .filter(|s| !s.is_empty())
        {
            let private: Value = cipher.decrypt_json(raw)?;
            for k in ["focus", "muted", "mutedKinds"] {
                if let Some(v) = private.get(k) {
                    opts[k] = v.clone()
                }
            }
        }
        state["options"] = opts;
        if state["marks"].is_null() {
            state["marks"] = json!({})
        }
        let zone = reminder_zone(string(&state["options"]["timeZone"]))?;
        Ok(Self {
            version,
            state,
            zone,
        })
    }
    pub fn encode(&self, cipher: &WorkspaceCipher) -> Result<String> {
        let mut state = self.state.clone();
        let mut interest = json!({});
        for k in ["focus", "muted", "mutedKinds"] {
            if let Some(v) = state["options"].as_object_mut().unwrap().shift_remove(k) {
                interest[k] = v
            }
        }
        state["encryptedInterests"] = json!(cipher.encrypt_json(&interest)?);
        Ok(state.to_string())
    }
    pub fn candidates(&self, s: &Shelf, input: &Inputs, at: i64) -> Vec<Value> {
        let o = &self.state["options"];
        if o["enabled"] != true {
            return vec![];
        }
        let mut candidates = vec![];
        for row in &input.todos {
            let days = (at - number(&row["updated_at"])) / DAY;
            if days < number(&o["days"]) {
                continue;
            }
            let review = row["status"] == "review";
            let reason = if review {
                format!("等待验收已有 {days} 天")
            } else {
                format!("待办已有 {days} 天未更新")
            };
            candidates.push(json!({"key":hash(&json!(["todo",row["id"],row["version"]]).to_string()),"kind":if review{"review"}else{"todo"},"reason":reason,"title":row["title"],"priority":row["priority"],"overdue":row["overdue"],"updatedAt":row["updated_at"]}))
        }
        for c in &s.saved_changes {
            if input.disputed.contains(string(&c["id"])) {
                continue;
            }
            candidates.push(json!({"key":hash(&json!(["chapter",c["id"],c["revision"]]).to_string()),"kind":"chapter","reason":"收藏章节有未读更新","title":c["title"],"updatedAt":c["updatedAt"]}))
        }
        for c in &mut candidates {
            let title = norm(string(&c["title"]));
            let muted = string(&o["muted"])
                .split('，')
                .any(|t| !t.is_empty() && title.contains(&norm(t)));
            let matched = if string(&o["focus"])
                .split('，')
                .any(|t| mentions(&title, &norm(t)))
            {
                "重点关键词"
            } else if o["useTopics"] == true
                && input.topics.iter().any(|t| mentions(&title, &norm(t)))
            {
                "常驻主题"
            } else {
                ""
            };
            let important = c["priority"] == "高";
            let low = c["priority"] == "低";
            let overdue = c["overdue"] == true;
            let high = !muted
                && (important || !matched.is_empty() && (c["kind"] != "todo" || overdue) && !low);
            let why = if muted {
                "已静音".into()
            } else {
                [
                    if important {
                        "高优先级"
                    } else if low {
                        "低优先级"
                    } else {
                        ""
                    },
                    matched,
                    if overdue { "已逾期" } else { "" },
                ]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · ")
            };
            if !why.is_empty() {
                c["reason"] = json!(format!("{} · {why}", string(&c["reason"])))
            }
            c["muted"] = json!(muted);
            c["high"] = json!(high);
            c["rank"] = json!(if muted {
                0
            } else {
                100 * i64::from(high)
                    + 20 * i64::from(important)
                    + 10 * i64::from(!matched.is_empty())
                    + 4 * i64::from(overdue)
                    + 2 * i64::from(c["kind"] == "review")
            });
        }
        candidates.extend(
            input
                .findings
                .iter()
                .filter(|v| {
                    if v["kind"] == "connection" {
                        o["discover"] == true
                    } else {
                        o["audit"] == true
                    }
                })
                .cloned(),
        );
        candidates.retain(|v| !array(&o["mutedKinds"]).contains(&v["kind"]));
        candidates.sort_by_key(|v| {
            (
                std::cmp::Reverse(number(&v["rank"])),
                number(&v["updatedAt"]),
                string(&v["key"]).to_owned(),
            )
        });
        candidates
    }
    pub fn view(&self, bots: &[Value], candidates: &[Value], at: i64) -> Result<Value> {
        let mut view = self.state["options"].clone();
        let day = self.zone.local_date(at)?.to_string();
        let mut items = vec![];
        for c in candidates {
            let mark = &self.state["marks"][string(&c["key"])];
            let sent = number(&mark["sent"]);
            if sent == 0
                && !mark.is_null()
                && !mark["later"].as_str().is_some_and(|s| s <= day.as_str())
            {
                continue;
            }
            let requested =
                c["muted"] != true && (mark["later"].is_string() || mark["requested"] == true);
            let mut item = json!({"key":c["key"],"kind":c["kind"],"title":c["title"],"reason":format!("{}{}",string(&c["reason"]),if requested{" · 已预约"}else{""}),"high":c["high"]==true||requested,"muted":c["muted"]==true,"notified":sent!=0});
            if let Some(i) = c.get("insight") {
                item["insight"] = i.clone()
            }
            items.push((
                if sent == 0 {
                    1
                } else if sent == number(&self.state["lastAt"]) {
                    0
                } else {
                    2
                },
                std::cmp::Reverse(sent),
                item,
            ));
        }
        items.sort_by_key(|v| (v.0, v.1));
        let reserved = items
            .iter()
            .enumerate()
            .filter(|(_, v)| v.0 == 1 && v.2["kind"] == "audit")
            .take(3)
            .map(|(i, _)| i)
            .collect::<HashSet<_>>();
        let mut remaining = 20 - reserved.len();
        view["items"] = items
            .into_iter()
            .enumerate()
            .filter_map(|(i, (_, _, v))| {
                if !reserved.contains(&i) {
                    if remaining == 0 {
                        return None;
                    }
                    remaining -= 1
                }
                Some(v)
            })
            .collect();
        view["bots"] = json!(bots);
        view["version"] = json!(self.version);
        if view["botId"] == ""
            && let Some(b) = bots.first()
        {
            view["botId"] = b["id"].clone()
        }
        Ok(view)
    }
    pub fn update(
        &mut self,
        body: &Value,
        view: &Value,
        policy: &dyn Policy,
        at: i64,
    ) -> Result<()> {
        if body["version"] != self.version {
            return Err(error(409, "提醒已变化，请刷新后重试"));
        }
        if let Some(action) = body.get("action") {
            let k = body["key"]
                .as_str()
                .ok_or_else(|| error(400, "提醒操作无效"))?;
            if !matches!(
                string(action),
                "later" | "dismiss" | "reviewed" | "mute-kind"
            ) {
                return Err(error(400, "提醒操作无效"));
            }
            let item = array(&view["items"])
                .iter()
                .find(|i| i["key"] == k)
                .ok_or_else(|| error(409, "这条提醒已变化，请刷新"))?;
            let issue = matches!(string(&item["insight"]["kind"]), "conflict" | "stale");
            if action == "later" && (issue || item["muted"] == true)
                || action == "reviewed" && !issue
            {
                return Err(error(409, "这条提醒已变化，请刷新"));
            }
            if action == "mute-kind" {
                let mut kinds = array(&view["mutedKinds"]).to_vec();
                kinds.push(item["kind"].clone());
                self.state["options"]["mutedKinds"] = json!(kinds)
            } else {
                self.state["marks"][k] = match string(action) {
                    "later" => {
                        // Three calendar days may span 71 or 73 hours.
                        let later = self
                            .zone
                            .local_date(at)?
                            .checked_add(3.days())
                            .map_err(|_| CoreError::Invalid)?;
                        json!({"later":later.to_string()})
                    }
                    "reviewed" => json!({"reviewed":at}),
                    _ => json!({"dismissed":true}),
                }
            }
        } else {
            let mut opts = self.state["options"].clone();
            if !body["enabled"].is_boolean()
                || !body["botId"].as_str().is_some_and(|v| units(v) <= 100)
                || !matches!(body["hour"].as_i64(), Some(8..=20))
                || !matches!(body["days"].as_i64(), Some(3 | 7 | 14))
                || !body["timeZone"]
                    .as_str()
                    .is_some_and(|v| (1..=100).contains(&units(v)))
            {
                return Err(error(400, "提醒设置无效"));
            }
            let zone = if body["timeZone"] == opts["timeZone"] {
                self.zone.clone()
            } else {
                reminder_zone(string(&body["timeZone"]))?
            };
            if body["enabled"] == true
                && !array(&view["bots"])
                    .iter()
                    .any(|b| b["id"] == body["botId"])
            {
                return Err(error(409, "请重新选择提醒助手"));
            }
            for k in [
                "enabled",
                "botId",
                "hour",
                "days",
                "timeZone",
                "useTopics",
                "discover",
                "audit",
                "focus",
                "muted",
                "mutedKinds",
            ] {
                if let Some(v) = body.get(k) {
                    opts[k] = v.clone()
                }
            }
            for k in ["focus", "muted"] {
                opts[k] = json!(keywords(&opts[k], policy)?)
            }
            if !opts["useTopics"].is_boolean() {
                return Err(error(400, "常驻主题选项无效"));
            }
            if !opts["discover"].is_boolean() || !opts["audit"].is_boolean() {
                return Err(error(400, "知识复核或发现选项无效"));
            }
            if let Some(v) = opts.get("mutedKinds") {
                let mut seen = HashSet::new();
                if !v.is_array()
                    || array(v)
                        .iter()
                        .any(|k| !KINDS.contains(&string(k)) || !seen.insert(string(k)))
                {
                    return Err(error(400, "提醒类别无效"));
                }
            }
            self.zone = zone;
            self.state["options"] = opts
        }
        Ok(())
    }
    pub fn review_day(&self, at: i64) -> Result<Option<String>> {
        let opts = &self.state["options"];
        if opts["enabled"] != true
            || opts["audit"] != true
            || array(&opts["mutedKinds"]).contains(&json!("audit"))
        {
            return Ok(None);
        }
        let clock = self.zone.wall(at)?;
        let day = clock.date().to_string();
        Ok((opts["hour"] == clock.hour() && self.state["reviewedDay"] != day).then_some(day))
    }
    pub fn can_notify(
        &self,
        bot: &str,
        source: &str,
        candidates: &[Value],
        at: i64,
    ) -> Result<bool> {
        let opts = &self.state["options"];
        let last = number(&self.state["lastAt"]);
        if opts["enabled"] != true || opts["botId"] != bot || last == 0 {
            return Ok(false);
        }
        let clock = self.zone.wall(at)?;
        let day = clock.date().to_string();
        if opts["hour"] != clock.hour()
            || self.state["lastDay"] != day
            || source != format!("knowledge-reminder:{day}")
        {
            return Ok(false);
        }
        Ok(candidates.iter().any(|c| {
            let mark = &self.state["marks"][string(&c["key"])];
            c["muted"] != true
                && mark["sent"] == last
                && (c["high"] == true || mark["requested"] == true)
        }))
    }
    /// Keep the configured local hour across daylight-saving changes. A
    /// 20-hour cooldown may end partway through the eligible hour.
    pub fn next_check_ms(&self, at: i64) -> Result<i64> {
        let opts = &self.state["options"];
        if opts["enabled"] != true {
            return Ok(900_000);
        }
        let hour = opts["hour"]
            .as_i64()
            .filter(|h| (0..24).contains(h))
            .ok_or_else(|| error(400, "提醒时间无效"))?;
        let next = self.zone.next(&format!("{hour:02}:00"), at)?;
        let mut delay = next.saturating_sub(at).clamp(1, 900_000);
        let eligible = number(&self.state["lastAt"]).saturating_add(72_000_000);
        if eligible > at && self.due(eligible)? {
            delay = delay.min(eligible.saturating_sub(at));
        }
        Ok(delay)
    }

    pub fn due(&self, at: i64) -> Result<bool> {
        Ok(self.due_day(at)?.is_some())
    }
    fn due_day(&self, at: i64) -> Result<Option<String>> {
        let o = &self.state["options"];
        if o["enabled"] != true {
            return Ok(None);
        }
        let clock = self.zone.wall(at)?;
        let day = clock.date().to_string();
        Ok((o["hour"] == clock.hour()
            && self.state["lastDay"] != day
            && at.saturating_sub(number(&self.state["lastAt"])) >= 72000000)
            .then_some(day))
    }
    pub fn digest(
        &mut self,
        candidates: &[Value],
        unread: bool,
        at: i64,
    ) -> Result<Option<(String, String)>> {
        let Some(day) = self.due_day(at)? else {
            return Ok(None);
        };
        let o = &self.state["options"];
        let elapsed = at.saturating_sub(number(&self.state["lastAt"]));
        let quiet = elapsed < 3 * DAY || unread && elapsed < 7 * DAY;
        let mut pending = vec![];
        let mut auto = vec![];
        let mut discovery = false;
        for c in candidates {
            if c["kind"] == "audit" || c["muted"] == true {
                continue;
            }
            let mark = &self.state["marks"][string(&c["key"])];
            if mark["later"].as_str().is_some_and(|s| s <= day.as_str()) {
                pending.push(c)
            } else if mark.is_null() && !quiet && c["high"] == true {
                if c["kind"] == "connection" {
                    if discovery {
                        continue;
                    }
                    discovery = true
                }
                auto.push(c)
            }
        }
        pending.extend(auto);
        pending.truncate(2);
        if pending.is_empty() {
            return Ok(None);
        }
        let mut lines = vec![];
        for k in KINDS {
            let n = pending.iter().filter(|c| c["kind"] == k).count();
            if n == 0 {
                continue;
            }
            lines.push(match k {
                "review" => format!("{n} 项结果等你验收"),
                "todo" => format!("{n} 项待办至少 {} 天没有更新", o["days"]),
                "chapter" => format!("{n} 个收藏章节有未读更新"),
                _ => format!("{n} 份新资料与你关注的内容相关"),
            })
        }
        for c in pending {
            let k = string(&c["key"]);
            self.state["marks"][k] =
                json!({"sent":at,"requested":!self.state["marks"][k].is_null()})
        }
        self.state["lastAt"] = json!(at);
        self.state["lastDay"] = json!(day);
        Ok(Some((
            format!("knowledge-reminder:{day}"),
            format!(
                "{}。有空时可以看看，暂时不处理的也可以推迟 3 天。",
                lines.join("，")
            ),
        )))
    }
}
