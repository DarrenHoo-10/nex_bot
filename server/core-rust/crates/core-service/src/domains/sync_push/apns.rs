use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as URL};
use core_wire::domains::sync_push::Channel;
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair},
};
use std::sync::Mutex;
use zeroize::Zeroizing;

pub struct Apns {
    pub topic: String,
    key: EcdsaKeyPair,
    kid: String,
    team: String,
    cache: Mutex<Option<(i64, Zeroizing<String>)>>,
    client: reqwest::Client,
}
impl Apns {
    pub fn from_environment() -> Option<Self> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }
    pub(crate) fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let get = |key| {
            lookup(key)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        };
        let topic = get("NEXBOT_APNS_TOPIC");
        let key_file = get("NEXBOT_APNS_KEY_FILE");
        let kid = get("NEXBOT_APNS_KEY_ID");
        let team = get("NEXBOT_APNS_TEAM_ID");
        if topic.is_none() && key_file.is_none() && kid.is_none() && team.is_none() {
            return None;
        }
        let (Some(topic), Some(key_file), Some(kid), Some(team)) = (topic, key_file, kid, team)
        else {
            eprintln!("D03 APNs disabled: incomplete configuration");
            return None;
        };
        if !topic
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
            || !kid.bytes().all(|b| b.is_ascii_alphanumeric())
            || !team.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            eprintln!("D03 APNs disabled: invalid topic or identifier");
            return None;
        }
        let Ok(pem) = std::fs::read_to_string(key_file).map(Zeroizing::new) else {
            eprintln!("D03 APNs disabled: unable to read signing key");
            return None;
        };
        Self::from_pem(topic, kid, team, &pem)
    }
    pub(crate) fn from_pem(topic: String, kid: String, team: String, pem: &str) -> Option<Self> {
        let body = Zeroizing::new(
            pem.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty() && !line.starts_with("---"))
                .collect::<String>(),
        );
        let Ok(der) = base64::engine::general_purpose::STANDARD
            .decode(body.as_bytes())
            .map(Zeroizing::new)
        else {
            eprintln!("D03 APNs disabled: invalid signing key encoding");
            return None;
        };
        let Ok(key) =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &der, &SystemRandom::new())
        else {
            eprintln!("D03 APNs disabled: unsupported signing key");
            return None;
        };
        let Ok(client) = core_domain::outbound::client_builder()
            .https_only(true)
            .http2_prior_knowledge()
            .timeout(Duration::from_secs(10))
            .build()
        else {
            eprintln!("D03 APNs disabled: HTTP/2 client unavailable");
            return None;
        };
        Some(Self {
            topic,
            key,
            kid,
            team,
            cache: Mutex::default(),
            client,
        })
    }
    fn jwt(&self, now: i64) -> core_domain::Result<Zeroizing<String>> {
        let mut cache = self.cache.lock().map_err(|_| CoreError::Internal)?;
        if let Some((at, jwt)) = &*cache
            && (0..3000).contains(&(now - *at))
        {
            return Ok(jwt.clone());
        }
        let input = format!(
            "{}.{}",
            URL.encode(json!({"alg":"ES256","kid":self.kid}).to_string()),
            URL.encode(json!({"iss":self.team,"iat":now}).to_string())
        );
        let sig = self
            .key
            .sign(&SystemRandom::new(), input.as_bytes())
            .map_err(|_| CoreError::Internal)?;
        let token = Zeroizing::new(format!("{input}.{}", URL.encode(sig.as_ref())));
        *cache = Some((now, token.clone()));
        Ok(token)
    }
    pub(crate) fn build_request(
        &self,
        d: &Delivery,
        token: &str,
        jwt: &str,
    ) -> core_domain::Result<ApnsRequest> {
        if d.payload.body.len() > 4096 {
            return Err(CoreError::TooLarge);
        }
        let host = if d.sandbox {
            "api.sandbox.push.apple.com"
        } else {
            "api.push.apple.com"
        };
        let (apns_topic, apns_push_type) = match d.payload.push_type {
            ApnsPushType::LiveActivity => (
                format!("{}.push-type.liveactivity", self.topic),
                "liveactivity",
            ),
            ApnsPushType::Background => (self.topic.clone(), "background"),
            ApnsPushType::Alert => (self.topic.clone(), "alert"),
        };
        Ok(ApnsRequest {
            url: format!("https://{host}/3/device/{token}"),
            authorization: format!("Bearer {jwt}"),
            apns_topic,
            apns_push_type,
            apns_priority: d.payload.priority,
            apns_collapse_id: d.payload.collapse_id.clone(),
            apns_expiration: d.reference.expires_ms / 1000,
            body: d.payload.body.clone(),
        })
    }

    pub async fn send(&self, d: Delivery) -> core_domain::Result<ProviderResult> {
        let live = d.reference.channel == Channel::Activity;
        if !live && d.reference.channel != Channel::Apns {
            return Err(CoreError::Invalid);
        }
        let Some(token) = d.token.as_ref() else {
            return Ok(ProviderResult::NotExecuted);
        };
        if !(32..=512).contains(&token.len()) || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(ProviderResult::NotExecuted);
        }
        let now = now_ms() / 1000;
        let Ok(jwt) = self.jwt(now) else {
            return Ok(ProviderResult::NotExecuted);
        };
        let built = self.build_request(&d, token.as_str(), jwt.as_str())?;
        let mut req = self
            .client
            .post(&built.url)
            .header("authorization", &built.authorization)
            .header("apns-topic", &built.apns_topic)
            .header("apns-push-type", built.apns_push_type)
            .header("apns-priority", built.apns_priority.to_string())
            .header("apns-expiration", built.apns_expiration)
            .header("content-type", "application/json");
        if let Some(collapse_id) = built.apns_collapse_id.as_deref()
            && !collapse_id.is_empty()
        {
            req = req.header("apns-collapse-id", collapse_id);
        }
        let response = req.body(built.body).send().await;
        let mut response = match response {
            Ok(response) => response,
            Err(e) if e.is_builder() || e.is_connect() => return Ok(ProviderResult::NotExecuted),
            Err(_) => return Ok(ProviderResult::Unknown),
        };
        let code = response.status().as_u16();
        if code == 200 {
            return Ok(ProviderResult::Accepted);
        }
        let mut buf = vec![];
        while let Ok(Some(chunk)) = response.chunk().await {
            if buf.len() + chunk.len() > 4096 {
                break;
            }
            buf.extend_from_slice(&chunk)
        }
        let reason = serde_json::from_slice::<Value>(&buf).ok();
        Ok(
            if code == 410
                || matches!(
                    reason.as_ref().and_then(|v| v["reason"].as_str()),
                    Some("BadDeviceToken" | "Unregistered")
                )
            {
                ProviderResult::Gone
            } else {
                ProviderResult::Rejected(code)
            },
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ApnsRequest {
    pub url: String,
    pub authorization: String,
    pub apns_topic: String,
    pub apns_push_type: &'static str,
    pub apns_priority: u8,
    pub apns_collapse_id: Option<String>,
    pub apns_expiration: i64,
    pub body: String,
}

pub fn withdraw_payload(items: &[(String, String)], at: i64) -> Option<Payload> {
    let (selected, body) = fit_withdraw_batch(items, at);
    if selected.is_empty() || body.is_empty() {
        return None;
    }
    Some(Payload {
        collapse_id: None,
        body,
        push_type: ApnsPushType::Background,
        priority: 5,
    })
}

pub fn activity(state: Value, at: i64, end: bool, digest: &str) -> core_domain::Result<Payload> {
    activity_with_priority(state, at, end, digest, 5)
}

fn fit_activity_aps(aps: &mut Value) -> core_domain::Result<String> {
    let orig_previews: Vec<Option<String>> = aps["content-state"]["items"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| item["preview"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    for limit in [usize::MAX, 80, 40, 0] {
        if limit != usize::MAX
            && let Some(items) = aps["content-state"]["items"].as_array_mut()
        {
            for (idx, item) in items.iter_mut().enumerate() {
                for (key, n) in [
                    ("title", if limit == 0 { 24 } else { 40 }),
                    ("preview", limit),
                ] {
                    if let Some(s) = item[key].as_str() {
                        item[key] = json!(s.chars().take(n).collect::<String>())
                    }
                }
                if item["preview"].as_str() != orig_previews.get(idx).and_then(|o| o.as_deref())
                    && let Some(req) = item.get_mut("request").and_then(Value::as_object_mut)
                    && req.get("quick") == Some(&json!(true))
                {
                    req.insert("quick".into(), json!(false));
                }
            }
        }
        let body = json!({"aps": &aps}).to_string();
        if body.len() <= 4000 {
            return Ok(body);
        }
    }
    aps["content-state"]["items"] = json!([]);
    let body = json!({"aps": &aps}).to_string();
    if body.len() > 4000 {
        return Err(CoreError::TooLarge);
    }
    Ok(body)
}

pub fn activity_with_priority(
    state: Value,
    at: i64,
    end: bool,
    digest: &str,
    priority: u8,
) -> core_domain::Result<Payload> {
    let mut aps = json!({"timestamp":at,"event":if end{"end"}else{"update"},"content-state":state});
    if end {
        aps["dismissal-date"] = json!(at - 1)
    } else {
        aps["stale-date"] = json!(at + 1800)
    }
    let body = fit_activity_aps(&mut aps)?;
    Ok(Payload {
        collapse_id: Some(hash(&format!("activity:{digest}"))),
        body,
        push_type: ApnsPushType::LiveActivity,
        priority,
    })
}

pub fn activity_start_status(phase: &str, request_kind: Option<&str>) -> &'static str {
    if let Some(label) = status_label(Some(phase), request_kind) {
        return label;
    }
    match phase {
        "working" => "正在处理",
        _ => "任务进行中",
    }
}

pub fn activity_start(
    state: Value,
    at: i64,
    session: &str,
    title: &str,
    body_text: &str,
    digest: &str,
) -> core_domain::Result<Payload> {
    let scope = hash(session);
    let mut aps = json!({
        "timestamp": at,
        "event": "start",
        "stale-date": at + 1800,
        "content-state": state,
        "attributes-type": "NexActivityAttributes",
        "attributes": { "scope": scope },
        "alert": {
            "title": push_line(title, "NexBot"),
            "body": push_line(body_text, "正在处理"),
        }
    });
    let body = fit_activity_aps(&mut aps)?;
    Ok(Payload {
        collapse_id: Some(hash(&format!("activity-start:{digest}"))),
        body,
        push_type: ApnsPushType::LiveActivity,
        priority: 10,
    })
}

/// The publishing domain supplies already vault-masked strings and stable
/// event identifiers. Neither raw text nor a token goes into the outbox.
pub enum Target<'a> {
    Cli {
        session: &'a str,
        completed: bool,
    },
    Bot {
        id: &'a str,
        approval: bool,
        urgent: bool,
        reminder: bool,
        report: bool,
    },
}

#[derive(Clone, Copy)]
pub struct AlertRequest<'a> {
    pub id: &'a str,
    pub kind: &'a str,
    pub quick: bool,
    pub command: bool,
    pub hash: Option<&'a str>,
}

pub struct Alert<'a> {
    pub title: &'a str,
    pub subtitle: Option<&'a str>,
    pub body: &'a str,
    pub look: Option<&'a str>,
    pub stage: Option<&'a str>,
    pub request: Option<AlertRequest<'a>>,
    pub quiet: bool,
    pub target: Target<'a>,
}

pub fn status_label(stage: Option<&str>, request_kind: Option<&str>) -> Option<&'static str> {
    if let Some(kind) = request_kind {
        match kind {
            "permission" => return Some("等你批准"),
            "question" => return Some("等你回答"),
            "secret" | "secret-fill" | "secret-reveal" => return Some("等你填密钥"),
            _ => {}
        }
    }
    match stage? {
        "needs_you" => Some("等你批准"),
        "decide" => Some("等你定"),
        "asked" => Some("等你回答"),
        "error" => Some("出错了"),
        "done" => Some("有结果了"),
        _ => None,
    }
}

pub fn format_subtitle(
    stage: Option<&str>,
    request_kind: Option<&str>,
    device_subtitle: Option<&str>,
) -> Option<String> {
    let status = status_label(stage, request_kind);
    let device = device_subtitle
        .map(|v| push_line(v, ""))
        .filter(|s| !s.is_empty());
    match (status, device) {
        (Some(st), Some(dev)) => Some(format!("{st} · {dev}")),
        (Some(st), None) => Some(st.to_owned()),
        (None, Some(dev)) => Some(dev),
        (None, None) => None,
    }
}

#[derive(Default)]
pub struct Sounds(Mutex<std::collections::HashMap<String, i64>>);
impl Sounds {
    pub fn payload(
        &self,
        alert: Alert<'_>,
        session: &str,
        event: &str,
        now: i64,
    ) -> core_domain::Result<Payload> {
        let is_bot_ordinary_reply = matches!(
            alert.target,
            Target::Bot {
                approval: false,
                reminder: false,
                report: false,
                ..
            }
        ) && alert.stage.is_none()
            && alert.request.is_none();
        let (thread, mut out, completion, passive, collapse) = match alert.target {
            Target::Cli { session, completed } => (
                hash(&format!("cli:{session}")),
                json!({"cliSessionKey":session,"look":"green"}),
                completed,
                false,
                true,
            ),
            Target::Bot {
                id,
                approval,
                urgent,
                reminder,
                report,
            } => (
                hash(&format!("bot:{id}")),
                json!({"botID":id,"kind":if approval{"approval"}else{"reply"}}),
                !approval && !urgent && !reminder,
                reminder,
                !approval && !report,
            ),
        };
        let rendered_body = push_line(alert.body, "有新消息");
        let body_altered = rendered_body != alert.body;
        let request_kind = alert.request.map(|r| r.kind);
        let effective_quick = alert.request.is_some_and(|r| r.quick && !body_altered);
        let can_quick_approve = alert.stage == Some("needs_you")
            && alert
                .request
                .is_some_and(|r| !r.id.is_empty() && r.kind == "permission")
            && effective_quick;
        let category = if can_quick_approve {
            "nexbot.approval"
        } else if alert.request.is_none()
            && (matches!(alert.stage, Some("asked" | "done")) || is_bot_ordinary_reply)
        {
            "nexbot.reply"
        } else {
            "nexbot.message"
        };
        let is_permission = request_kind == Some("permission");
        let passive = passive || alert.quiet;
        let interruption_level = if passive {
            "passive"
        } else if is_permission {
            "time-sensitive"
        } else {
            "active"
        };

        let mut message = json!({
            "title": push_line(alert.title, "NexBot"),
            "body": rendered_body
        });
        if let Some(sub) = format_subtitle(alert.stage, request_kind, alert.subtitle) {
            message["subtitle"] = json!(sub);
        }
        let mut aps = json!({
            "alert": message,
            "thread-id": thread,
            "mutable-content": 1,
            "category": category,
            "interruption-level": interruption_level,
        });
        if !completion && !passive {
            let mut last = self.0.lock().map_err(|_| CoreError::Internal)?;
            last.retain(|_, t| now.saturating_sub(*t) < 30000);
            if let std::collections::hash_map::Entry::Vacant(e) =
                last.entry(format!("{session}:{thread}"))
            {
                e.insert(now);
                aps["sound"] = json!("default")
            }
        }
        out["aps"] = aps;
        out["pushSession"] = json!(session);
        out["sentAt"] = json!(now);
        if let Some(stage) = alert.stage.filter(|s| !s.is_empty()) {
            out["stage"] = json!(stage);
        }
        if let Some(req) = alert.request {
            let mut req_json = json!({
                "id": req.id,
                "kind": req.kind,
                "quick": effective_quick,
                "command": req.command,
            });
            if let Some(h) = req.hash.filter(|s| !s.is_empty()) {
                req_json["hash"] = json!(h);
            }
            out["request"] = req_json;
        }
        if let Some(look) = alert.look.filter(|s| !s.is_empty()) {
            out["look"] = json!(look)
        }
        let mut body = out.to_string();
        if body.len() > 4096 {
            out["aps"]["alert"]["body"] = json!("有新消息");
            if let Some(req_obj) = out.get_mut("request").and_then(Value::as_object_mut)
                && req_obj.get("quick") == Some(&json!(true))
            {
                req_obj.insert("quick".into(), json!(false));
            }
            if out["aps"]["category"] == "nexbot.approval" {
                out["aps"]["category"] = json!("nexbot.message");
            }
            body = out.to_string();
            if body.len() > 4096 {
                return Err(CoreError::TooLarge);
            }
        }
        Ok(Payload {
            collapse_id: Some(if collapse { thread } else { hash(event) }),
            body,
            push_type: ApnsPushType::Alert,
            priority: if passive { 5 } else { 10 },
        })
    }
}

fn push_line(value: &str, fallback: &str) -> String {
    use regress::Regex;
    use std::sync::LazyLock;
    // Match push.ts pushLine and shared/secrets.ts looksSecret (non-u JS).
    static FENCE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(```|~~~)[\s\S]*?(?:\1|$)").expect("fences"));
    static WS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("whitespace"));
    static SECRET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::with_flags(r"-----BEGIN .*PRIVATE KEY-----|\bsk-[\w-]{16,}|(?:密码|密钥|password|api[_ -]?key)\s*[:=：]\s*\S{6,}","i").expect("secret-like text")
    });
    fn replace(s: &str, r: &Regex) -> String {
        let mut out = String::new();
        let mut at = 0;
        for m in r.find_iter(s) {
            out.push_str(&s[at..m.range.start]);
            out.push(' ');
            at = m.range.end;
        }
        out.push_str(&s[at..]);
        out
    }
    let text = replace(&replace(value, &FENCE), &WS);
    let line = text.trim_matches(' ');
    if line.is_empty()
        || SECRET
            .find_from_ucs2(&line.encode_utf16().collect::<Vec<_>>(), 0)
            .next()
            .is_some()
    {
        return fallback.to_owned();
    }
    if line.chars().count() > 140 {
        format!("{}…", line.chars().take(139).collect::<String>())
    } else {
        line.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_pem() -> String {
        let doc =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
                .expect("generate ephemeral p256 key");
        let b64 = base64::engine::general_purpose::STANDARD.encode(doc.as_ref());
        format!("-----BEGIN PRIVATE KEY-----\r\n  {b64}  \r\n-----END PRIVATE KEY-----\r\n")
    }

    #[test]
    fn apns_config_fails_closed_when_missing_partial_or_invalid() {
        assert!(Apns::from_lookup(|_| None).is_none());
        assert!(
            Apns::from_lookup(|k| match k {
                "NEXBOT_APNS_TOPIC" => Some("cn.nexorai.nexbot.ios".into()),
                _ => None,
            })
            .is_none()
        );
        assert!(
            Apns::from_lookup(|k| match k {
                "NEXBOT_APNS_TOPIC" => Some("bad topic!".into()),
                "NEXBOT_APNS_KEY_ID" => Some("KEY1234567".into()),
                "NEXBOT_APNS_TEAM_ID" => Some("TEAM123456".into()),
                "NEXBOT_APNS_KEY_FILE" => Some("/nonexistent.p8".into()),
                _ => None,
            })
            .is_none()
        );
        assert!(
            Apns::from_pem(
                "cn.nexorai.nexbot.ios".into(),
                "KEY1234567".into(),
                "TEAM123456".into(),
                "not-a-valid-pem",
            )
            .is_none()
        );
    }

    #[test]
    fn apns_from_pem_parses_whitespace_and_caches_es256_jwt() {
        let apns = Apns::from_pem(
            "cn.nexorai.nexbot.ios".into(),
            "KEY1234567".into(),
            "TEAM123456".into(),
            &test_pem(),
        )
        .expect("valid ephemeral p256 pem");
        let first = apns.jwt(1_700_000_000).unwrap();
        assert_eq!(first.split('.').count(), 3);
        let cached = apns.jwt(1_700_002_999).unwrap();
        assert_eq!(first.as_str(), cached.as_str());
        let rotated = apns.jwt(1_700_003_000).unwrap();
        assert_ne!(first.as_str(), rotated.as_str());
    }

    fn test_apns() -> Apns {
        Apns::from_pem(
            "cn.nexorai.nexbot.ios".into(),
            "KEY1234567".into(),
            "TEAM123456".into(),
            &test_pem(),
        )
        .expect("test apns")
    }

    #[test]
    fn apns_alert_and_activity_snapshots_pin_headers_and_body_under_4kb() {
        use core_wire::domains::sync_push::PushRef;
        use uuid::Uuid;

        let apns = test_apns();
        let token = "ab".repeat(32);
        let version = Uuid::nil();
        let exp_ms = 1_700_003_600_000_i64;
        let now_ms = 1_700_000_000_000_i64;

        let build = |channel: Channel, event: &str, payload: Payload| {
            let d = Delivery {
                reference: PushRef {
                    channel,
                    version,
                    digest: hash(&token),
                    event: event.into(),
                    expires_ms: exp_ms,
                },
                payload,
                token: Some(Zeroizing::new(token.clone())),
                sandbox: true,
            };
            let req = apns.build_request(&d, &token, "jwt-fixture").unwrap();
            assert!(
                req.body.len() <= 4096,
                "APNs payload exceeds 4KB for {event}: {} bytes",
                req.body.len()
            );
            req
        };

        // 1. CLI quick permission command -> nexbot.approval + time-sensitive + subtitle 「等你批准 · 开发机」
        let sounds = Sounds::default();
        let p = sounds
            .payload(
                Alert {
                    title: "修复登录页",
                    subtitle: Some("开发机"),
                    body: "cargo test --lib",
                    look: None,
                    stage: Some("needs_you"),
                    request: Some(AlertRequest {
                        id: "card-1",
                        kind: "permission",
                        quick: true,
                        command: true,
                        hash: None,
                    }),
                    quiet: false,
                    target: Target::Cli {
                        session: "dev1:pi:s1",
                        completed: false,
                    },
                },
                "sess-1",
                "card:card-1",
                now_ms,
            )
            .unwrap();
        let req = build(Channel::Apns, "card:card-1", p);
        assert_eq!(req.apns_push_type, "alert");
        assert_eq!(req.apns_topic, "cn.nexorai.nexbot.ios");
        assert_eq!(req.apns_priority, 10);
        assert_eq!(req.apns_expiration, 1_700_003_600);
        let body: Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(body["sentAt"], now_ms);
        assert_eq!(body["stage"], "needs_you");
        assert_eq!(
            body["request"],
            json!({"id": "card-1", "kind": "permission", "quick": true, "command": true})
        );
        assert_eq!(body["aps"]["category"], "nexbot.approval");
        assert_eq!(body["aps"]["interruption-level"], "time-sensitive");
        assert_eq!(body["aps"]["sound"], "default");
        assert_eq!(body["aps"]["alert"]["subtitle"], "等你批准 · 开发机");
        assert_eq!(body["aps"]["alert"]["body"], "cargo test --lib");

        // 2. Non-quick Bot approval with hash -> nexbot.message + time-sensitive + subtitle 「等你批准」
        let sounds = Sounds::default();
        let p = sounds
            .payload(
                Alert {
                    title: "运维助手",
                    subtitle: None,
                    body: "需要执行终端命令，允许吗？",
                    look: Some("iris"),
                    stage: Some("needs_you"),
                    request: Some(AlertRequest {
                        id: "apr-1",
                        kind: "permission",
                        quick: false,
                        command: false,
                        hash: Some("deadbeef"),
                    }),
                    quiet: false,
                    target: Target::Bot {
                        id: "b1",
                        approval: true,
                        urgent: false,
                        reminder: false,
                        report: false,
                    },
                },
                "sess-1",
                "approval:apr-1",
                now_ms,
            )
            .unwrap();
        let req = build(Channel::Apns, "approval:apr-1", p);
        assert_eq!(req.apns_push_type, "alert");
        assert_eq!(req.apns_topic, "cn.nexorai.nexbot.ios");
        assert_eq!(req.apns_priority, 10);
        let body: Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(body["sentAt"], now_ms);
        assert_eq!(body["stage"], "needs_you");
        assert_eq!(
            body["request"],
            json!({"id": "apr-1", "kind": "permission", "quick": false, "command": false, "hash": "deadbeef"})
        );
        assert_eq!(body["aps"]["category"], "nexbot.message");
        assert_eq!(body["aps"]["interruption-level"], "time-sensitive");
        assert_eq!(body["aps"]["alert"]["subtitle"], "等你批准");

        // 3. Quiet-hours permission approval -> passive + no sound + priority 5
        let sounds = Sounds::default();
        let p = sounds
            .payload(
                Alert {
                    title: "修复登录页",
                    subtitle: Some("开发机"),
                    body: "npm test",
                    look: None,
                    stage: Some("needs_you"),
                    request: Some(AlertRequest {
                        id: "card-2",
                        kind: "permission",
                        quick: true,
                        command: true,
                        hash: None,
                    }),
                    quiet: true,
                    target: Target::Cli {
                        session: "dev1:pi:s1",
                        completed: false,
                    },
                },
                "sess-1",
                "card:card-2",
                now_ms,
            )
            .unwrap();
        let req = build(Channel::Apns, "card:card-2", p);
        assert_eq!(req.apns_priority, 5);
        let body: Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(body["aps"]["interruption-level"], "passive");
        assert!(body["aps"].get("sound").is_none());

        // 4. Bot ordinary reply -> no stage, no request, no subtitle, nexbot.reply
        let sounds = Sounds::default();
        let p = sounds
            .payload(
                Alert {
                    title: "小助手",
                    subtitle: None,
                    body: "你好，这是普通回复",
                    look: Some("blue"),
                    stage: None,
                    request: None,
                    quiet: false,
                    target: Target::Bot {
                        id: "b1",
                        approval: false,
                        urgent: false,
                        reminder: false,
                        report: false,
                    },
                },
                "sess-1",
                "reply:m1",
                now_ms,
            )
            .unwrap();
        let req = build(Channel::Apns, "reply:m1", p);
        let body: Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(body["sentAt"], now_ms);
        assert!(body.get("stage").is_none());
        assert!(body.get("request").is_none());
        assert!(body["aps"]["alert"].get("subtitle").is_none());
        assert_eq!(body["aps"]["category"], "nexbot.reply");
        assert_eq!(body["aps"]["interruption-level"], "active");
        assert!(body["aps"].get("sound").is_none());

        // 5. Bot report (done) -> stage=done, subtitle=「有结果了」, nexbot.reply
        let p = sounds
            .payload(
                Alert {
                    title: "小助手 · 每日简报",
                    subtitle: None,
                    body: "今天有 3 项进展",
                    look: Some("blue"),
                    stage: Some("done"),
                    request: None,
                    quiet: false,
                    target: Target::Bot {
                        id: "b1",
                        approval: false,
                        urgent: false,
                        reminder: false,
                        report: true,
                    },
                },
                "sess-1",
                "reply:m2",
                now_ms,
            )
            .unwrap();
        let req = build(Channel::Apns, "reply:m2", p);
        let body: Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(body["sentAt"], now_ms);
        assert_eq!(body["stage"], "done");
        assert!(body.get("request").is_none());
        assert_eq!(body["aps"]["alert"]["subtitle"], "有结果了");
        assert_eq!(body["aps"]["category"], "nexbot.reply");

        // 6. CLI question / secret / decide / asked / error subtitles & categories
        for (stage, req_opt, expect_sub, expect_cat) in [
            (
                "needs_you",
                Some(AlertRequest {
                    id: "q1",
                    kind: "question",
                    quick: false,
                    command: false,
                    hash: None,
                }),
                "等你回答 · 开发机",
                "nexbot.message",
            ),
            (
                "needs_you",
                Some(AlertRequest {
                    id: "s1",
                    kind: "secret",
                    quick: false,
                    command: false,
                    hash: None,
                }),
                "等你填密钥 · 开发机",
                "nexbot.message",
            ),
            ("decide", None, "等你定 · 开发机", "nexbot.message"),
            ("asked", None, "等你回答 · 开发机", "nexbot.reply"),
            ("error", None, "出错了 · 开发机", "nexbot.message"),
            ("done", None, "有结果了 · 开发机", "nexbot.reply"),
        ] {
            let p = sounds
                .payload(
                    Alert {
                        title: "任务",
                        subtitle: Some("开发机"),
                        body: "详情",
                        look: None,
                        stage: Some(stage),
                        request: req_opt,
                        quiet: false,
                        target: Target::Cli {
                            session: "dev1:pi:s1",
                            completed: stage == "done",
                        },
                    },
                    "sess-1",
                    &format!("ev:{stage}"),
                    now_ms,
                )
                .unwrap();
            let req = build(Channel::Apns, &format!("ev:{stage}"), p);
            let body: Value = serde_json::from_str(&req.body).unwrap();
            assert_eq!(body["stage"], stage);
            assert_eq!(body["aps"]["alert"]["subtitle"], expect_sub);
            assert_eq!(body["aps"]["category"], expect_cat);
        }

        // 7. Live Activity update (priority 10 vs 5) and end snapshots
        let act_state = json!({
            "working": 0, "unread": 0, "waiting": 1, "phase": "needs_you", "key": "dev1:pi:s1",
            "source": "agent",
            "items": [{
                "key": "dev1:pi:s1", "phase": "needs_you", "title": "修复登录页",
                "preview": "npm test", "since": now_ms, "source": "agent",
                "request": {"id": "card-1", "kind": "permission", "quick": true, "command": true}
            }]
        });
        let p_urgent = activity_with_priority(act_state.clone(), 1_700_000_000, false, "dig", 10).unwrap();
        let req_urgent = build(Channel::Activity, "live:urgent:1", p_urgent);
        assert_eq!(req_urgent.apns_push_type, "liveactivity");
        assert_eq!(req_urgent.apns_topic, "cn.nexorai.nexbot.ios.push-type.liveactivity");
        assert_eq!(req_urgent.apns_priority, 10);
        assert_eq!(req_urgent.apns_expiration, 1_700_003_600);
        let body: Value = serde_json::from_str(&req_urgent.body).unwrap();
        assert_eq!(body["aps"]["event"], "update");
        assert_eq!(body["aps"]["stale-date"], 1_700_001_800);
        assert_eq!(body["aps"]["content-state"]["items"][0]["request"]["quick"], true);

        let p_end = activity_with_priority(json!({"working":0,"unread":0,"waiting":0,"phase":"idle","key":"","items":[]}), 1_700_000_000, true, "dig", 5).unwrap();
        let req_end = build(Channel::Activity, "live:end:2", p_end);
        assert_eq!(req_end.apns_push_type, "liveactivity");
        assert_eq!(req_end.apns_priority, 5);
        let end_body: Value = serde_json::from_str(&req_end.body).unwrap();
        assert_eq!(end_body["aps"]["event"], "end");
        assert_eq!(end_body["aps"]["dismissal-date"], 1_699_999_999);

        // 7b. Live Activity remote push-to-start snapshot -> liveactivity, priority 10, NexActivityAttributes + SHA-256 scope + alert
        let p_start = activity_start(
            act_state.clone(),
            1_700_000_000,
            "sess-login-42",
            "修复登录页",
            activity_start_status("needs_you", Some("permission")),
            "start-dig",
        )
        .unwrap();
        let req_start = build(Channel::Activity, "live:start:1", p_start);
        assert_eq!(req_start.apns_push_type, "liveactivity");
        assert_eq!(req_start.apns_topic, "cn.nexorai.nexbot.ios.push-type.liveactivity");
        assert_eq!(req_start.apns_priority, 10);
        assert_eq!(req_start.apns_expiration, 1_700_003_600);
        assert!(req_start.body.len() <= 4096);
        let start_body: Value = serde_json::from_str(&req_start.body).unwrap();
        assert_eq!(start_body["aps"]["event"], "start");
        assert_eq!(start_body["aps"]["attributes-type"], "NexActivityAttributes");
        assert_eq!(start_body["aps"]["attributes"]["scope"], hash("sess-login-42"));
        assert_eq!(start_body["aps"]["alert"]["title"], "修复登录页");
        assert_eq!(start_body["aps"]["alert"]["body"], "等你批准");
        assert_eq!(start_body["aps"]["content-state"], act_state);
        assert_eq!(start_body["aps"]["stale-date"], 1_700_001_800);

        // 8. Silent withdraw background push snapshot -> background, priority 5, <=4KB
        let p_withdraw = withdraw_payload(
            &[
                ("request".into(), "card-1".into()),
                ("session".into(), "dev1:pi:s1".into()),
                ("bot".into(), "b1".into()),
            ],
            now_ms,
        )
        .expect("non-empty withdraw payload");
        let req_withdraw = build(Channel::Apns, "withdraw:batch-1", p_withdraw);
        assert_eq!(req_withdraw.apns_push_type, "background");
        assert_eq!(req_withdraw.apns_topic, "cn.nexorai.nexbot.ios");
        assert_eq!(req_withdraw.apns_priority, 5);
        assert_eq!(req_withdraw.apns_expiration, 1_700_003_600);
        assert!(req_withdraw.apns_collapse_id.is_none());
        assert!(req_withdraw.body.len() <= 4096);
        let w_body: Value = serde_json::from_str(&req_withdraw.body).unwrap();
        assert_eq!(
            w_body,
            json!({
                "aps": {"content-available": 1},
                "withdraw": {
                    "at": now_ms,
                    "requests": ["card-1"],
                    "sessions": ["dev1:pi:s1"],
                    "bots": ["b1"],
                }
            })
        );
    }

    #[test]
    fn final_assembly_downgrades_quick_when_body_or_preview_is_altered() {
        let now = 1_700_000_000_000_i64;

        // 1. Live Activity over 4000 bytes truncates preview (to 80/40/0) -> request.quick MUST become false.
        let make_state = |pad_len: usize| {
            json!({
                "working": 0, "unread": 0, "waiting": 1, "phase": "needs_you", "key": "dev1:pi:s1",
                "extra": "x".repeat(pad_len),
                "items": [{
                    "key": "dev1:pi:s1", "phase": "needs_you", "title": "修复登录页",
                    "preview": "cargo test --lib --package core-domain --exact",
                    "since": now, "source": "agent",
                    "request": {"id": "card-1", "kind": "permission", "quick": true, "command": true}
                }]
            })
        };
        let p_upd = activity_with_priority(make_state(3600), now / 1000, false, "dig", 10).unwrap();
        let upd_json: Value = serde_json::from_str(&p_upd.body).unwrap();
        assert_ne!(
            upd_json["aps"]["content-state"]["items"][0]["preview"],
            "cargo test --lib --package core-domain --exact"
        );
        assert_eq!(
            upd_json["aps"]["content-state"]["items"][0]["request"]["quick"],
            false,
            "truncated Live Activity preview must downgrade request.quick to false"
        );

        let p_start = activity_start(
            make_state(3420),
            now / 1000,
            "sess-1",
            "修复登录页",
            "等你批准",
            "start-dig",
        )
        .unwrap();
        let start_json: Value = serde_json::from_str(&p_start.body).unwrap();
        assert_ne!(
            start_json["aps"]["content-state"]["items"][0]["preview"],
            "cargo test --lib --package core-domain --exact"
        );
        assert_eq!(
            start_json["aps"]["content-state"]["items"][0]["request"]["quick"],
            false,
            "truncated Live Activity start preview must downgrade request.quick to false"
        );

        // 2. Alert push_line alters body (collapses double space) -> quick=false & category=nexbot.message.
        let sounds = Sounds::default();
        let p_ws = sounds
            .payload(
                Alert {
                    title: "修复登录页",
                    subtitle: Some("开发机"),
                    body: "echo   hello",
                    look: None,
                    stage: Some("needs_you"),
                    request: Some(AlertRequest {
                        id: "card-ws",
                        kind: "permission",
                        quick: true,
                        command: true,
                        hash: None,
                    }),
                    quiet: false,
                    target: Target::Cli {
                        session: "dev1:pi:s1",
                        completed: false,
                    },
                },
                "sess-1",
                "card:card-ws",
                now,
            )
            .unwrap();
        let ws_json: Value = serde_json::from_str(&p_ws.body).unwrap();
        assert_eq!(ws_json["aps"]["alert"]["body"], "echo hello");
        assert_eq!(ws_json["request"]["quick"], false);
        assert_eq!(ws_json["aps"]["category"], "nexbot.message");

        // 3. Alert exceeds 4096 bytes and falls back to "有新消息" -> quick=false & category=nexbot.message.
        let cmd_55 = "cargo test --lib --package core-domain --test-threads 4";
        let base_p = sounds
            .payload(
                Alert {
                    title: "修复登录页",
                    subtitle: Some("开发机"),
                    body: cmd_55,
                    look: None,
                    stage: Some("needs_you"),
                    request: Some(AlertRequest {
                        id: "card-4k",
                        kind: "permission",
                        quick: true,
                        command: true,
                        hash: None,
                    }),
                    quiet: false,
                    target: Target::Cli {
                        session: "dev1:pi:",
                        completed: false,
                    },
                },
                "sess-1",
                "card:card-4k",
                now,
            )
            .unwrap();
        // Pad cliSessionKey so initial payload is 4110 bytes (>4096) while replacing the
        // 55-byte body with "有新消息" (12 bytes) brings it safely under 4096 bytes.
        let pad = (4110_usize).saturating_sub(base_p.body.len());
        let huge_session = format!("dev1:pi:{}", "s".repeat(pad));
        let p_4k = sounds
            .payload(
                Alert {
                    title: "修复登录页",
                    subtitle: Some("开发机"),
                    body: cmd_55,
                    look: None,
                    stage: Some("needs_you"),
                    request: Some(AlertRequest {
                        id: "card-4k",
                        kind: "permission",
                        quick: true,
                        command: true,
                        hash: None,
                    }),
                    quiet: false,
                    target: Target::Cli {
                        session: &huge_session,
                        completed: false,
                    },
                },
                "sess-1",
                "card:card-4k",
                now,
            )
            .unwrap();
        let j4k: Value = serde_json::from_str(&p_4k.body).unwrap();
        assert_eq!(j4k["aps"]["alert"]["body"], "有新消息");
        assert_eq!(j4k["request"]["quick"], false);
        assert_eq!(j4k["aps"]["category"], "nexbot.message");
    }
}
