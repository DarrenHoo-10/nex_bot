//! Trusted, signed links between G and the selected backend.
pub mod transport;
use crate::{
    CoreError, Result,
    domains::identity::{Key, Proof, envelope},
    legacy_digest::{canonical, hash},
};
use core_wire::{
    domains::shared_feishu::*,
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget},
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use uuid::Uuid;

fn bound(path: &str, body: &str) -> String {
    format!("{path}#{}", hash(body))
}
pub fn sign<T: Serialize>(
    key: &Key,
    target: RouteTarget,
    epoch: u64,
    path: &str,
    data: &T,
) -> Result<Packet> {
    let body = serde_json::to_string(data).map_err(|_| CoreError::Invalid)?;
    let env = envelope(
        target,
        epoch,
        Uuid::new_v4(),
        None,
        format!("POST {path}"),
        &bound(path, &body),
    )?;
    let (envelope, signature) = key.sign(&env)?.encode();
    Ok(Packet {
        envelope,
        signature,
        body,
    })
}
pub fn verify<T: DeserializeOwned>(
    key: &Key,
    target: RouteTarget,
    epoch: u64,
    path: &str,
    packet: &Packet,
) -> Result<(RouteEnvelope, T)> {
    let proof = Proof::decode(&packet.envelope, &packet.signature)?;
    let e: RouteEnvelope =
        serde_json::from_slice(proof.signed().raw).map_err(|_| CoreError::Unauthorized)?;
    key.verify(
        proof.signed(),
        &e,
        target,
        epoch,
        &bound(path, &packet.body),
    )?;
    if e.version != ROUTE_VERSION
        || e.route != format!("POST {path}")
        || e.session_id.is_some()
        || e.session_version.is_some()
    {
        return Err(CoreError::Unauthorized);
    }
    Ok((
        e,
        serde_json::from_str(&packet.body).map_err(|_| CoreError::Invalid)?,
    ))
}
pub fn source(scope: &Scope, kind: &str, id: &str) -> String {
    hash(&json!([scope.app_id, scope.tenant_key, scope.chat_id, kind, id]).to_string())
}
pub fn digest(d: &Delivery) -> String {
    hash(&canonical(&json!([
        d.destination,
        d.scope,
        d.kind,
        d.message_id,
        d.event
    ])))
}
pub fn send_digest(s: &SendPart) -> String {
    hash(&canonical(&json!(s)))
}
pub fn code() -> Result<String> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    Ok(format!(
        "NEX-{}",
        URL_SAFE_NO_PAD.encode(crate::domains::identity::random::<18>()?)
    ))
}

pub struct Incoming {
    pub app: String,
    pub tenant: String,
    pub chat: String,
    pub id: String,
    pub actor: String,
    pub group: bool,
    pub kind: &'static str,
    pub event: Value,
    pub code_hash: Option<String>,
}
pub fn field(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 512 && !s.contains('\0'))
        .ok_or(CoreError::Invalid)
}
impl Incoming {
    /// Only called by the authenticated provider adapter. Reject an ambiguous
    /// card action instead of deduplicating based on the clicked button's text.
    pub fn parse(app: &str, raw: &Value, card: bool) -> Result<Self> {
        let h = &raw["header"];
        let e = raw.get("event").unwrap_or(raw);
        let expected = if card {
            "card.action.trigger"
        } else {
            "im.message.receive_v1"
        };
        if h.get("app_id").is_some_and(|v| v != app)
            || h.get("event_type").is_some_and(|v| v != expected)
        {
            return Err(CoreError::Forbidden);
        }
        let m = &e["message"];
        let (tenant, actor, chat, id, group, kind) = if card {
            let op = &e["operator"];
            let id = h
                .get("event_id")
                .or(e.get("event_id"))
                .or(e.get("token"))
                .ok_or(CoreError::Invalid)?;
            (
                field(&op["tenant_key"])?,
                field(&op["open_id"])?,
                field(&e["context"]["open_chat_id"])?,
                format!("card:{}", field(id)?),
                false,
                "card",
            )
        } else {
            let s = &e["sender"];
            if s["sender_type"] != "user"
                || !matches!(m["chat_type"].as_str(), Some("group" | "p2p"))
            {
                return Err(CoreError::Forbidden);
            }
            (
                field(&s["tenant_key"])?,
                field(&s["sender_id"]["open_id"])?,
                field(&m["chat_id"])?,
                field(&m["message_id"])?.to_owned(),
                m["chat_type"] == "group",
                "message",
            )
        };
        if h.get("tenant_key").is_some_and(|v| v != tenant) {
            return Err(CoreError::Forbidden);
        }
        let mut code_hash = None;
        if !group
            && !card
            && let Some(s) = m["content"].as_str()
            && let Ok(body) = serde_json::from_str::<Value>(s)
            && let Some(code) = body["text"]
                .as_str()
                .map(str::trim)
                .filter(|s| s.starts_with("NEX-"))
        {
            code_hash = Some(hash(code))
        }
        Ok(Self {
            app: app.into(),
            tenant: tenant.into(),
            chat: chat.into(),
            actor: actor.into(),
            id,
            group,
            kind,
            event: e.clone(),
            code_hash,
        })
    }
}

// Configured by the composition root. A key cannot be used in both directions.
pub struct Link {
    pub target: RouteTarget,
    pub epoch: u64,
    pub outbound: Key,
    pub inbound: Key,
    client: reqwest::Client,
    base: String,
}
impl Link {
    pub fn new(
        target: RouteTarget,
        epoch: u64,
        outbound: Key,
        inbound: Key,
        address: &str,
    ) -> Result<Self> {
        if outbound.same_as(&inbound) || target.wid.is_nil() || epoch == 0 {
            return Err(CoreError::Invalid);
        }
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut http = reqwest::Client::builder()
            .no_proxy()
            .retry(reqwest::retry::never())
            .timeout(std::time::Duration::from_secs(35))
            .redirect(reqwest::redirect::Policy::none());
        let base = if let Ok(a) = address.parse::<std::net::SocketAddr>()
            && a.ip().is_loopback()
        {
            format!("http://{a}")
        } else {
            #[cfg(unix)]
            {
                if !std::path::Path::new(address).is_absolute() {
                    return Err(CoreError::Invalid);
                }
                http = http.unix_socket(std::path::PathBuf::from(address));
                "http://localhost".into()
            }
            #[cfg(not(unix))]
            {
                return Err(CoreError::Invalid);
            }
        };
        Ok(Self {
            target,
            epoch,
            inbound,
            outbound,
            base,
            client: http.build().map_err(|_| CoreError::Internal)?,
        })
    }
    /// The G request itself has a side effect. A proxy error or damaged
    /// response cannot prove absence, even when G is currently unreachable.
    pub async fn dispatch(&self, cmd: &Command) -> Outcome {
        if !matches!(cmd, Command::Send(_) | Command::Upload { .. }) {
            return transport::before_send(&CoreError::Invalid);
        }
        let packet = match sign(&self.outbound, self.target, self.epoch, COMMAND, cmd) {
            Ok(p) => p,
            Err(e) => return transport::before_send(&e),
        };
        match self
            .client
            .post(format!("{}{COMMAND}", self.base))
            .json(&packet)
            .send()
            .await
        {
            Err(e) => transport::send_outcome(Err(transport::dispatch_error(e))),
            Ok(r) if r.status().as_u16() == 200 => {
                r.json().await.unwrap_or_else(|_| transport::unknown())
            }
            Ok(_) => transport::unknown(),
        }
    }
    /// Typed bidirectional private proof. A stale or cross-generation reply
    /// cannot be used as permission for another channel or another request.
    pub async fn channel_ready(&self, q: &ChannelReady) -> Result<String> {
        if self.target.target != core_wire::internal::Target::Workspace
            || q.generation.is_nil()
            || q.challenge.is_nil()
        {
            return Err(CoreError::Forbidden);
        }
        let packet = sign(&self.outbound, self.target, self.epoch, CHANNEL_READY, q)?;
        let mut response = self
            .client
            .post(format!("{}{CHANNEL_READY}", self.base))
            .json(&packet)
            .send()
            .await
            .map_err(|_| CoreError::Busy)?;
        match response.status().as_u16() {
            200 => (),
            401 | 403 => return Err(CoreError::Forbidden),
            _ => return Err(CoreError::Busy),
        }
        let mut raw = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| CoreError::Busy)? {
            if raw.len() + chunk.len() > 8192 {
                return Err(CoreError::TooLarge);
            }
            raw.extend_from_slice(&chunk);
        }
        if raw.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
            return Err(CoreError::Forbidden);
        }
        let reply: Packet = serde_json::from_slice(&raw).map_err(|_| CoreError::Forbidden)?;
        let (_, proof) = verify::<ChannelStatus>(
            &self.inbound,
            self.target,
            self.epoch,
            CHANNEL_READY,
            &reply,
        )?;
        if !reply.body.trim_start().starts_with('{')
            || !proof.ready
            || proof.app != q.app
            || proof.version != q.version
            || proof.generation != q.generation
            || proof.challenge != q.challenge
        {
            return Err(CoreError::Forbidden);
        }
        proof
            .binding
            .filter(|b| b.len() == 64 && b.bytes().all(|x| x.is_ascii_hexdigit()))
            .ok_or(CoreError::Forbidden)
    }
    pub async fn post<T: Serialize, R: DeserializeOwned>(&self, path: &str, body: &T) -> Result<R> {
        let packet = sign(&self.outbound, self.target, self.epoch, path, body)?;
        let response = self
            .client
            .post(format!("{}{path}", self.base))
            .json(&packet)
            .send()
            .await
            .map_err(|_| CoreError::Busy)?;
        match response.status().as_u16() {
            200 => response.json().await.map_err(|_| CoreError::Invalid),
            401 | 403 => Err(CoreError::Forbidden),
            404 => Err(CoreError::NotFound),
            409 => Err(CoreError::Conflict),
            _ => Err(CoreError::Busy),
        }
    }
}
pub fn matches_delivery(s: &SendPart, id: &str, m: &Value) -> bool {
    if !id.starts_with("om_")
        || id.len() <= 3
        || transport::identifier(id).is_err()
        || m["message_id"] != id
        || m["chat_id"] != s.scope.chat_id
        || m["msg_type"] != s.msg_type
        || m["deleted"] == true
        || m["sender"]["sender_type"] != "app"
        || m["sender"]["id_type"] != "app_id"
        || m["sender"]["id"] != s.scope.app_id
    {
        return false;
    }
    if s.operation == "send"
        && let Some(root) = &s.target_id
        && m["root_id"] != *root
        && m["parent_id"] != *root
    {
        return false;
    }
    let post = s.msg_type == "post";
    let b = &m["body"];
    let content = if post && !b["content_v2"].is_null() {
        &b["content_v2"]
    } else {
        &b["content"]
    };
    let (Ok(expected), Ok(actual)) = (
        serde_json::from_str::<Value>(&s.content),
        serde_json::from_str::<Value>(content.as_str().unwrap_or_default()),
    ) else {
        return false;
    };
    let actual = canonical(&actual);
    if actual == canonical(&expected) {
        return true;
    }
    if post
        && expected.as_object().is_some_and(|o| o.len() == 1)
        && let Some(mut zh) = expected["zh_cn"].as_object().cloned()
    {
        if actual == canonical(&expected["zh_cn"]) {
            return true;
        }
        zh.entry("title").or_insert(json!(""));
        return actual == canonical(&Value::Object(zh));
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_wire::internal::Target;
    #[test]
    fn signed_body_epoch_and_direction() {
        let k = Key::new(&[7; 32]).unwrap();
        let t = RouteTarget {
            wid: Uuid::new_v4(),
            target: Target::Legacy,
        };
        let mut p = sign(&k, t, 1, RECEIVE, &json!({"x":1})).unwrap();
        assert!(verify::<Value>(&k, t, 1, RECEIVE, &p).is_ok());
        assert!(verify::<Value>(&k, t, 2, RECEIVE, &p).is_err());
        assert!(verify::<Value>(&k, t, 1, COMMAND, &p).is_err());
        p.body.push(' ');
        assert!(verify::<Value>(&k, t, 1, RECEIVE, &p).is_err());
    }
}
