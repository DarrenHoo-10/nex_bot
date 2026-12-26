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
        let get = |key| {
            std::env::var(key)
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        };
        let topic = get("NEXBOT_APNS_TOPIC")?;
        if !topic
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
        {
            return None;
        }
        let pem = Zeroizing::new(std::fs::read_to_string(get("NEXBOT_APNS_KEY_FILE")?).ok()?);
        let body = Zeroizing::new(
            pem.lines()
                .filter(|line| !line.starts_with("---"))
                .collect::<String>(),
        );
        let der = Zeroizing::new(
            base64::engine::general_purpose::STANDARD
                .decode(body.as_bytes())
                .ok()?,
        );
        let key =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &der, &SystemRandom::new())
                .ok()?;
        Some(Self {
            topic,
            key,
            kid: get("NEXBOT_APNS_KEY_ID")?,
            team: get("NEXBOT_APNS_TEAM_ID")?,
            cache: Mutex::default(),
            client: reqwest::Client::builder()
                .https_only(true)
                .http2_prior_knowledge()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .timeout(Duration::from_secs(10))
                .build()
                .ok()?,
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
    pub async fn send(&self, d: Delivery) -> core_domain::Result<ProviderResult> {
        let live = d.reference.channel == Channel::Activity;
        if !live && d.reference.channel != Channel::Apns {
            return Err(CoreError::Invalid);
        }
        let token = d.token.ok_or(CoreError::Invalid)?;
        if !(32..=512).contains(&token.len()) || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(CoreError::Invalid);
        }
        let host = if d.sandbox {
            "api.sandbox.push.apple.com"
        } else {
            "api.push.apple.com"
        };
        let now = now_ms() / 1000;
        let response = self
            .client
            .post(format!("https://{host}/3/device/{}", token.as_str()))
            .bearer_auth(self.jwt(now)?.as_str())
            .header(
                "apns-topic",
                if live {
                    format!("{}.push-type.liveactivity", self.topic)
                } else {
                    self.topic.clone()
                },
            )
            .header(
                "apns-push-type",
                if live { "liveactivity" } else { "alert" },
            )
            .header("apns-priority", if live { "5" } else { "10" })
            .header("apns-collapse-id", d.payload.collapse_id)
            .header("apns-expiration", d.reference.expires_ms / 1000)
            .header("content-type", "application/json")
            .body(d.payload.body)
            .send()
            .await;
        let Ok(mut response) = response else {
            return Ok(ProviderResult::Unknown);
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
pub fn activity(state: Value, at: i64, end: bool, digest: &str) -> core_domain::Result<Payload> {
    let mut aps = json!({"timestamp":at,"event":if end{"end"}else{"update"},"content-state":state});
    if end {
        aps["dismissal-date"] = json!(at - 1)
    } else {
        aps["stale-date"] = json!(at + 1800)
    }
    for limit in [usize::MAX, 80, 40, 0] {
        if limit != usize::MAX
            && let Some(items) = aps["content-state"]["items"].as_array_mut()
        {
            for item in items {
                for (key, n) in [
                    ("title", if limit == 0 { 24 } else { 40 }),
                    ("preview", limit),
                ] {
                    if let Some(s) = item[key].as_str() {
                        item[key] = json!(s.chars().take(n).collect::<String>())
                    }
                }
            }
        }
        let body = json!({"aps":aps}).to_string();
        if body.len() <= 4000 {
            return Ok(Payload {
                collapse_id: crypto::hash(format!("activity:{digest}")),
                body,
            });
        }
    }
    aps["content-state"]["items"] = json!([]);
    let body = json!({"aps":aps}).to_string();
    if body.len() > 4000 {
        return Err(CoreError::TooLarge);
    }
    Ok(Payload {
        collapse_id: crypto::hash(format!("activity:{digest}")),
        body,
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
pub struct Alert<'a> {
    pub title: &'a str,
    pub subtitle: Option<&'a str>,
    pub body: &'a str,
    pub look: Option<&'a str>,
    pub target: Target<'a>,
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
        let (thread, mut out, completion, passive, collapse) = match alert.target {
            Target::Cli { session, completed } => (
                crypto::hash(format!("cli:{session}")),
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
                crypto::hash(format!("bot:{id}")),
                json!({"botID":id,"kind":if approval{"approval"}else{"reply"}}),
                !approval && !urgent && !reminder,
                reminder,
                !approval && !report,
            ),
        };
        let line = |s: &str, fallback: &str| {
            let text = s.split_whitespace().collect::<Vec<_>>().join(" ");
            if text.is_empty() || text.contains("```") || text.contains("~~~") {
                fallback.to_owned()
            } else if text.chars().count() > 140 {
                format!("{}…", text.chars().take(139).collect::<String>())
            } else {
                text
            }
        };
        let mut message =
            json!({"title":line(alert.title,"NexBot"),"body":line(alert.body,"有新消息")});
        if let Some(sub) = alert.subtitle.filter(|v| !v.is_empty()) {
            message["subtitle"] = json!(line(sub, ""))
        }
        let mut aps = json!({"alert":message,"thread-id":thread,"mutable-content":1,"category":"nexbot.message","interruption-level":if passive{"passive"}else{"active"}});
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
        if let Some(look) = alert.look {
            out["look"] = json!(look)
        }
        Ok(Payload {
            collapse_id: if collapse {
                thread
            } else {
                crypto::hash(event)
            },
            body: out.to_string(),
        })
    }
}
