//! Stats are owner-scoped TokenDance aggregates. Preserve the distinction
//! between the fixed Beijing reporting day and the user's hourly offset.
use super::*;
use crate::zone::Zone;
use std::sync::LazyLock;
use url::form_urlencoded::Serializer;

pub fn date(ms: i64, days: i64) -> String {
    static REPORTING: LazyLock<Zone> =
        LazyLock::new(|| Zone::parse("Asia/Shanghai").expect("bundled reporting zone"));
    let today = REPORTING
        .local_date(ms)
        .unwrap_or(jiff::civil::date(1970, 1, 1));
    let lookback = days
        .checked_sub(1)
        .and_then(|n| jiff::Span::new().try_days(n).ok());
    lookback
        .and_then(|span| today.checked_sub(span).ok())
        .unwrap_or(today)
        .to_string()
}
fn param<'a>(v: &'a Value, key: &str, n: usize) -> Option<&'a str> {
    v[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.encode_utf16().count() <= n)
}
fn integer(v: &Value, k: &str, min: i64, max: i64) -> Option<i64> {
    let f = v[k].as_str()?.trim().parse::<f64>().ok()?;
    (f.fract() == 0.0 && (min..=max).contains(&(f as i64))).then_some(f as i64)
}
pub struct Query<'a> {
    pub raw: &'a Value,
    pub period: &'a str,
    pub mode: &'a str,
    pub dev: Option<&'a str>,
    pub installation: Option<&'a str>,
    pub now: i64,
}
impl<'a> Query<'a> {
    pub fn new(v: &'a Value, devices: &'a [Value], now: i64) -> Self {
        let dev = param(v, "deviceId", 128);
        let installation = param(v, "installationId", 128).or_else(|| {
            dev.and_then(|d| {
                devices.iter().find(|x| x["id"] == d)?["tokendanceInstallationId"].as_str()
            })
        });
        Self {
            raw: v,
            period: param(v, "range", 24).unwrap_or("30d"),
            mode: param(v, "mode", 32).unwrap_or("by_model"),
            dev,
            installation,
            now,
        }
    }
    pub fn uri(&self, endpoint: &str, overview: bool) -> String {
        let base = format!("/api/internal/nex/{endpoint}");
        if matches!(endpoint, "filter-options" | "devices" | "quotas") {
            return base;
        }
        let mut q = Serializer::new(String::new());
        let v = self.raw;
        let (r, f, t) = (
            param(v, "range", 24),
            param(v, "from", 24),
            param(v, "to", 24),
        );
        if endpoint == "calendar"
            || matches!(r, Some("today" | "90d")) && f.is_none() && t.is_none()
        {
            let days = if endpoint == "calendar" {
                180
            } else if r == Some("today") {
                1
            } else {
                90
            };
            q.append_pair("range", "custom")
                .append_pair("from", &date(self.now, days))
                .append_pair("to", &date(self.now, 1));
        } else {
            for (k, val) in [("range", r), ("from", f), ("to", t)] {
                if let Some(s) = val {
                    q.append_pair(k, s);
                }
            }
        }
        if let Some(s) = param(v, "agent", 64) {
            q.append_pair("agent", s);
        }
        if !(overview && endpoint == "breakdowns/models")
            && let Some(s) = param(v, "model", 160)
        {
            q.append_pair("model", s);
        }
        // The legacy activity endpoint is owner-wide and does not accept installationId.
        if endpoint != "activity"
            && let Some(s) = self.installation
        {
            q.append_pair("installationId", s);
        }
        match endpoint {
            "hourly-distribution" => {
                if let Some(n) = integer(v, "tzOffsetMinutes", -720, 840) {
                    q.append_pair("tzOffsetMinutes", &n.to_string());
                }
            }
            "trends/tokens" => {
                q.append_pair("mode", if overview { "structure" } else { self.mode });
            }
            "activity" => {
                if let Some(c) = param(v, "cursor", 128) {
                    q.append_pair("cursor", c);
                }
                q.append_pair(
                    "limit",
                    &integer(v, "limit", 1, 100).unwrap_or(50).to_string(),
                );
            }
            _ => {}
        }
        let query = q.finish();
        if query.is_empty() {
            base
        } else {
            format!("{base}?{query}")
        }
    }
    pub fn empty(&self, kind: &str, configured: bool, error: Option<&str>) -> Value {
        let mut v = match kind {
            "overview" => {
                json!({"calendar":[],"devices":[],"availableAgents":[],"availableModels":[]})
            }
            "models" => {
                json!({"models":[],"agents":[],"trendMode":self.mode,"seriesKeys":[],"trendPoints":[]})
            }
            "quotas" => json!({"devices":[]}),
            _ => json!({"items":[]}),
        };
        if kind != "quotas" {
            v["period"] = json!(self.period)
        }
        v["configured"] = json!(configured);
        if let Some(e) = error {
            v["error"] = json!(e)
        }
        v
    }
}
pub fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
pub fn either<'a>(a: &'a Value, b: &'a Value) -> &'a Value {
    if a.is_null() { b } else { a }
}
fn decimal(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str()?.trim().parse::<f64>().ok())
        .filter(|x| x.is_finite())
}
pub fn int(v: &Value) -> i64 {
    if v.is_object() {
        int(&v["value"])
    } else {
        decimal(v).unwrap_or(0.) as i64
    }
}
fn metric(v: &Value) -> Value {
    let value = decimal(&v["value"]);
    let mut row = json!({"value":value.or_else(||decimal(&v["p50"])).or_else(||decimal(&v["mean"])),
 "coverage":match v["coverage"].as_str(){Some("complete"|"exact")=>"exact",Some("partial")=>"partial",Some("unsupported")=>"unsupported",_ if value.is_some()=>"exact",_=>"unavailable"}});
    for k in ["mean", "p50", "p99"] {
        if let Some(n) = decimal(&v[k]) {
            row[k] = json!(n)
        }
    }
    if let Some(n) = v.get("knownCount") {
        row["knownCount"] = n.clone()
    }
    if let Some(n) = v.get("totalCount").or(v.get("observedCount")) {
        row["totalCount"] = n.clone()
    }
    row
}
fn costs(out: &mut Value, v: &Value, key: &str) {
    let mut source = list(&v[key]);
    if source.is_empty() && key == "estimatedCosts" && v["estimatedCost"].is_object() {
        source = std::slice::from_ref(&v["estimatedCost"])
    }
    let mut rows = vec![];
    for item in source {
        if item["supported"] == false
            || !item["currency"].is_string()
            || item["amount"].is_null()
            || item["amount"] == ""
        {
            continue;
        }
        let amount = item["amount"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| item["amount"].to_string());
        let partial = item["pricedRequests"].is_number()
            && int(&item["totalRequests"]) > int(&item["pricedRequests"]);
        rows.push(json!({"currency":item["currency"],"amount":amount,"coverage":item["coverage"].as_str().unwrap_or(if partial{"partial"}else{"exact"})}))
    }
    if !rows.is_empty() {
        out[key] = Value::Array(rows)
    }
}
fn counters(out: &mut Value, v: &Value, keys: &[&str]) {
    for k in keys {
        out[*k] = json!(int(&v[*k]))
    }
}
fn tokens(v: &Value) -> Value {
    let mut out = json!({"totalTokens":int(either(&v["tokenTotal"],&v["totalTokens"])),"cacheHitRate":metric(&v["cacheHitRate"]),"outputTps":metric(&v["outputTps"])});
    counters(
        &mut out,
        v,
        &[
            "inputTokens",
            "outputTokens",
            "cacheReadTokens",
            "cacheWriteTokens",
            "reasoningTokens",
        ],
    );
    out
}
fn summary(v: &Value, cal: &Value) -> Value {
    let mut out = tokens(v);
    counters(
        &mut out,
        v,
        &[
            "sessionCount",
            "childSessionCount",
            "modelRequestCount",
            "toolCallCount",
            "skillUseCount",
            "codeAddedLines",
            "codeRemovedLines",
            "generatedCodeLines",
            "codeFileTouchCount",
        ],
    );
    for (a, b) in [
        ("inputContextTokens", "inputTokens"),
        ("inputTokens", "inputContextTokens"),
        ("activeTimeMs", "activeDurationMs"),
    ] {
        out[a] = json!(int(either(&v[a], &v[b])))
    }
    for (a, b) in [
        ("activeDays", "totalActiveDays"),
        ("currentStreakDays", "currentStreak"),
        ("longestStreakDays", "longestStreak"),
    ] {
        out[a] = json!(int(either(&v[a], &cal[b])))
    }
    // Unsupported counters are distinct from observed zeros. Only legacy summaries
    // without generated-line data can use the added-line count as a fallback.
    let count = |key: &str| {
        let field = &v[key];
        (field["supported"] != false)
            .then(|| decimal(field.get("value").unwrap_or(field)))
            .flatten()
    };
    for key in ["messageCount", "userMessageCount"] {
        if let Some(n) = count(key) {
            out[key] = json!(n as i64);
        }
    }
    if count("generatedCodeLines").is_none() {
        out["generatedCodeLines"] = out["codeAddedLines"].clone()
    }
    if count("codeAddedLines").is_none() {
        out["codeAddedLines"] = out["generatedCodeLines"].clone()
    }
    out["tokensPerCodeLine"] = metric(&v["tokensPerCodeLine"]);
    costs(&mut out, v, "estimatedCosts");
    costs(&mut out, v, "estimatedSavings");
    out
}
fn breakdown(v: &Value) -> Value {
    let mut out = tokens(v);
    let key = v["key"].as_str().unwrap_or("unknown");
    out["key"] = json!(key);
    out["name"] = json!(either(&v["name"], &v["label"]).as_str().unwrap_or(key));
    out["requestCount"] = json!(int(&v["requestCount"]));
    out["share"] = json!(
        v["share"]
            .as_f64()
            .unwrap_or_else(|| v["percentage"].as_f64().unwrap_or(0.) / 100.)
    );
    costs(&mut out, v, "estimatedCosts");
    out
}
fn trend(v: &Value) -> Value {
    let mut out = tokens(v);
    out["bucket"] = json!(either(&v["date"], &v["bucket"]).as_str().unwrap_or(""));
    if let Some(s) = v["series"].as_object() {
        out["series"] = Value::Object(s.iter().map(|(k, v)| (k.clone(), json!(int(v)))).collect())
    }
    out
}
fn skill(v: &Value) -> Value {
    let key = either(&v["skillId"], &v["skillKey"]).as_str().unwrap_or("");
    let success = if let Some(n) = v["successRate"].as_f64() {
        json!({"value":if n>1.{n/100.}else{n},"coverage":"exact"})
    } else {
        metric(&v["successRate"])
    };
    let mut out = json!({"name":either(&v["skillPublicName"],&v["name"]).as_str().unwrap_or(key),"skillKey":key,"successRate":success,"useCount":int(&v["useCount"]),"previousDeltaPct":v["previousDeltaPct"].as_f64(),"avgDurationMs":metric(&v["avgDurationMs"])});
    if v["activeDays"].is_number() {
        out["activeDays"] = v["activeDays"].clone()
    }
    out
}
pub fn devices(core: &[Value], filters: &Value, details: &Value) -> Vec<Value> {
    let mut out = vec![];
    let mut seen = std::collections::HashSet::new();
    for d in list(filters).iter().chain(list(details)).chain(core) {
        let Some(id) = d["installationId"]
            .as_str()
            .or(d["tokendanceInstallationId"].as_str())
            .or_else(|| d["collectorError"].as_str().and(d["id"].as_str()))
        else {
            continue;
        };
        if !seen.insert(id) {
            continue;
        }
        let c = core
            .iter()
            .find(|c| {
                c["tokendanceInstallationId"] == id
                    || c["tokendanceInstallationId"].is_null()
                        && c["collectorError"].is_string()
                        && c["id"] == id
            })
            .unwrap_or(&Value::Null);
        let detail = list(details)
            .iter()
            .find(|x| x["installationId"] == id)
            .unwrap_or(&Value::Null);
        let mut row = fields(
            detail,
            &[
                "osVersion",
                "architecture",
                "collectorVersion",
                "installationStatus",
            ],
        );
        row["installationId"] = json!(id);
        row["osType"] = json!(
            detail["osType"]
                .as_str()
                .or(d["osType"].as_str())
                .or(c["platform"].as_str())
                .unwrap_or("unknown")
        );
        for (k, v) in [
            (
                "deviceName",
                either(&c["name"], either(&detail["deviceName"], &d["deviceName"])),
            ),
            ("deviceId", &c["id"]),
            (
                "lastSeenAt",
                either(&detail["lastSeenAt"], &d["lastSeenAt"]),
            ),
            ("online", &c["online"]),
            ("collectorOwner", &c["collectorOwner"]),
            ("collectorError", &c["collectorError"]),
        ] {
            if !v.is_null() {
                row[k] = v.clone()
            }
        }
        out.push(row)
    }
    out
}
pub fn combine(q: &Query<'_>, kind: &str, raw: &Value, core: &[Value]) -> Value {
    let head = &raw[match kind {
        "overview" => "summary",
        "models" => "breakdowns/models",
        _ => kind,
    }];
    let range = &head["range"];
    let period = if kind == "activity" {
        None
    } else {
        head["period"].as_str()
    }
    .or(range["key"].as_str())
    .unwrap_or(q.period);
    let mut out = json!({"configured":true,"period":period});
    if !range["from"].is_null() && !range["to"].is_null() {
        out["range"] = fields(range, &["from", "to"])
    }
    let skills = list(either(&raw["skills"]["skills"], &raw["skills"]["items"]))
        .iter()
        .map(skill);
    if kind == "skills" {
        out["items"] = Value::Array(skills.collect());
        return out;
    }
    if kind == "activity" {
        out["supported"] = json!(true);
        out["nextCursor"] = head["nextCursor"].clone();
        out["items"]=Value::Array(list(either(&head["items"],&head["rows"])).iter().map(|v|{
 let mut row=json!({"date":either(&v["date"],&v["occurredAt"]).as_str().unwrap_or(""),"agentId":v["agentId"].as_str().unwrap_or("unknown"),"totalTokens":int(either(&v["tokenTotal"],&v["totalTokens"])),"generatedCodeLines":int(&v["generatedCodeLines"])});
 for key in ["messageCount","activeDurationMs"]{if !v[key].is_null(){row[key]=json!(int(&v[key]))}}
 for key in ["providerId","modelId"]{if !v[key].is_null(){row[key]=v[key].clone()}}
 row
 }).collect());
        return out;
    }
    let trends = &raw["trends/tokens"];
    out["trendPoints"] = Value::Array(list(&trends["points"]).iter().map(trend).collect());
    for key in ["agents", "models"] {
        out[key] = Value::Array(
            list(&raw[format!("breakdowns/{key}")]["items"])
                .iter()
                .map(breakdown)
                .collect(),
        )
    }
    if kind == "models" {
        out["trendMode"] = json!(trends["mode"].as_str().unwrap_or(q.mode));
        out["seriesKeys"] = json!(list(&trends["seriesKeys"]));
        return out;
    }
    if let Some(d) = q.dev {
        out["deviceId"] = json!(d)
    }
    if let Some(i) = q.installation {
        out["installationId"] = json!(i)
    }
    let cal = &raw["calendar"];
    let filters = &raw["filter-options"];
    let hourly = &raw["hourly-distribution"];
    out["summary"] = summary(&head["metrics"], cal);
    if head["ranking"].is_object() {
        let r = &head["ranking"];
        let mut row = fields(r, &["visibility"]);
        for k in ["rank", "delta", "percentile"] {
            row[k] = if r[k].is_number() {
                r[k].clone()
            } else {
                Value::Null
            }
        }
        out["ranking"] = row
    }
    if head["sync"].is_object() || !head["dataWatermarkAt"].is_null() {
        let s = &head["sync"];
        let status = match s["status"].as_str() {
            Some("warning") => "warning",
            Some("healthy") => "healthy",
            _ if s["lastCommittedAt"].is_string() => "healthy",
            _ => "unknown",
        };
        out["sync"] = json!({"status":status,"lastCommittedAt":s["lastCommittedAt"],"pendingLocalCount":s["pendingLocalCount"],"watermarkAt":head["dataWatermarkAt"]})
    }
    if let Some(g) = trends.get("granularity") {
        out["trendGranularity"] = g.clone()
    }
    out["trendUnavailable"] = json!(trends.is_null());
    out["topSkills"] = Value::Array(skills.take(6).collect());
    out["calendar"]=Value::Array(list(&cal["days"]).iter().map(|d|json!({"date":d["date"],"totalTokens":int(either(&d["tokenTotal"],&d["totalTokens"])),"activeTimeMs":int(&d["activeTimeMs"]),"level":int(&d["level"])})).collect());
    let buckets=list(either(&hourly["hours"],&hourly["buckets"])).iter().map(|b|json!({"hour":b["hour"],"totalTokens":int(either(&b["tokenTotal"],&b["totalTokens"])),"outputTokens":int(&b["outputTokens"]),"requestCount":int(&b["requestCount"]),"outputTps":metric(&b["outputTps"])})).collect::<Vec<_>>();
    out["hourlyDistribution"] = json!({"peakHour":hourly["peakHour"],"buckets":buckets});
    out["devices"] = Value::Array(devices(
        core,
        &filters["devices"],
        &raw["devices"]["devices"],
    ));
    for (k, name) in [("agents", "availableAgents"), ("models", "availableModels")] {
        out[name] = Value::Array(
            list(&filters[k])
                .iter()
                .map(|x| {
                    if x.is_string() {
                        x.clone()
                    } else {
                        x["id"].clone()
                    }
                })
                .collect(),
        )
    }
    out
}
