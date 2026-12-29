//! Body-bound identity control channel. A missing W is a service error,
//! never an empty set of connected clients.
use super::*;
use core_domain::domains::identity::{
    self, Change, DeviceSnapshot, Devices, IdentityChanges, Pending,
};
use core_wire::{
    domains::identity::{Client, ENVELOPE, SIGNATURE},
    internal::{RouteTarget, Target},
};
use serde_json::{Value, json};

const PATH: &str = "/internal/compose/identity";
pub(super) struct Bridge {
    url: String,
    client: reqwest::Client,
    key: Key,
    target: RouteTarget,
    epoch: u64,
}
impl Bridge {
    pub fn new(endpoint: Endpoint, key: Key, wid: Uuid, epoch: u64) -> Result<Self> {
        let builder = reqwest::Client::builder();
        let (url, builder) = match endpoint {
            Endpoint::Loopback(addr) if addr.ip().is_loopback() => {
                (format!("http://{addr}{PATH}"), builder)
            }
            #[cfg(unix)]
            Endpoint::Unix(path) if path.is_absolute() => {
                (format!("http://localhost{PATH}"), builder.unix_socket(path))
            }
            _ => return Err(CoreError::Invalid),
        };
        Ok(Self {
            url,
            client: builder
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .timeout(Duration::from_secs(4))
                .build()
                .map_err(|_| CoreError::Internal)?,
            key,
            target: RouteTarget {
                wid,
                target: Target::Workspace,
            },
            epoch,
        })
    }
    async fn send(&self, data: Value, call: &Call) -> Result<Value> {
        self.send_to(self.target, data, call).await
    }
    async fn send_to(&self, target: RouteTarget, data: Value, call: &Call) -> Result<Value> {
        call.check()?;
        let body = data.to_string();
        let request = identity::envelope(
            target,
            self.epoch,
            Uuid::new_v4(),
            None,
            format!("POST {PATH}"),
            &format!("{PATH}#{}", identity::hash(&body)),
        )?;
        let (env, sig) = self.key.sign(&request)?.encode();
        let send = async {
            let mut response = self
                .client
                .post(&self.url)
                .header(ENVELOPE, env)
                .header(SIGNATURE, sig)
                .header("content-type", "application/json")
                .body(body)
                .send()
                .await
                .map_err(|_| CoreError::Busy)?;
            if !response.status().is_success() {
                let status = response.status().as_u16();
                eprintln!("WARN: identity bridge rejected request (HTTP {status})");
                return Err(match status {
                    400 => CoreError::InputMismatch,
                    401 => CoreError::Unauthorized,
                    403 => CoreError::Forbidden,
                    503 => CoreError::Legacy {
                        status,
                        message: "D02 服务不可用".into(),
                        code: Some("domain_unavailable"),
                    },
                    _ => CoreError::Busy,
                });
            }
            let mut bytes = vec![];
            while let Some(chunk) = response.chunk().await.map_err(|_| CoreError::Busy)? {
                if bytes.len() + chunk.len() > 65536 {
                    return Err(CoreError::TooLarge);
                }
                bytes.extend_from_slice(&chunk);
            }
            serde_json::from_slice(&bytes).map_err(|_| CoreError::Invalid)
        };
        tokio::select! {
            ()=call.cancel.cancelled()=>Err(CoreError::Busy),
            result=tokio::time::timeout_at(call.deadline,send)=>result.map_err(|_|CoreError::Timeout)?,
        }
    }
}
impl IdentityChanges for Bridge {
    fn deliver<'a>(&'a self, change: &'a Change, call: &'a Call) -> Pending<'a, ()> {
        Box::pin(async move {
            let (wid, event) = change
                .id
                .strip_prefix("account:")
                .and_then(|key| key.split_once(':'))
                .ok_or(CoreError::Invalid)?;
            let wid = Uuid::parse_str(wid).map_err(|_| CoreError::Invalid)?;
            if wid.is_nil()
                || Uuid::parse_str(event).is_err()
                || !matches!(
                    change.kind.as_str(),
                    "login" | "profile" | "rotated" | "revoked"
                )
            {
                return Err(CoreError::Invalid);
            }
            let ack = self.send_to(
                RouteTarget { wid, target: Target::Workspace },
                json!({"type":"change","id":change.id,"kind":change.kind,"reference":change.reference}),
                call
            ).await?;
            if ack["receipt"] != change.id {
                return Err(CoreError::Busy);
            }
            Ok(())
        })
    }
}
impl Devices for Bridge {
    fn login<'a>(
        &'a self,
        instance: Option<&'a str>,
        call: &'a Call,
    ) -> Pending<'a, DeviceSnapshot> {
        Box::pin(async move {
            let data = self
                .send(json!({"type":"login","instance":instance}), call)
                .await?;
            Ok(DeviceSnapshot {
                online: serde_json::from_value(data["online"].clone())
                    .map_err(|_| CoreError::Invalid)?,
                name: serde_json::from_value(data["name"].clone())
                    .map_err(|_| CoreError::Invalid)?,
            })
        })
    }
    fn list<'a>(
        &'a self,
        clients: &'a [Client],
        current: &'a str,
        call: &'a Call,
    ) -> Pending<'a, Value> {
        Box::pin(async move {
            let sessions=clients.iter().map(|c|json!({"id":c.session_id,"name":c.name,"instance":c.client_instance_hash,"seen":c.last_seen_at,"created":c.created_at})).collect::<Vec<_>>();
            let cards = self
                .send(
                    json!({"type":"clients","sessions":sessions,"current":current}),
                    call,
                )
                .await?;
            if cards.is_array() {
                Ok(cards)
            } else {
                Err(CoreError::Busy)
            }
        })
    }
}
// Public control events may belong to another account. Keep them queued
// until the controller is installed, never forward them to the primary W.
pub(super) struct Control;
impl IdentityChanges for Control {
    fn deliver<'a>(&'a self, _: &'a Change, _: &'a Call) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
}

#[cfg(test)]
#[tokio::test]
async fn account_change_signs_the_target_and_requires_its_receipt() {
    use axum::{Json, Router, body::Bytes, http::HeaderMap, routing::post};
    use core_wire::internal::RouteEnvelope;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let account = Uuid::new_v4();
    let key = Key::new(&[6; 32]).unwrap();
    let link = Bridge::new(Endpoint::Loopback(address), key.clone(), Uuid::new_v4(), 3).unwrap();
    let router = Router::new().route(
        PATH,
        post(move |headers: HeaderMap, bytes: Bytes| {
            let key = key.clone();
            async move {
                let proof = identity::Proof::decode(
                    headers[ENVELOPE].to_str().unwrap(),
                    headers[SIGNATURE].to_str().unwrap(),
                )
                .unwrap();
                let env: RouteEnvelope = serde_json::from_slice(proof.signed().raw).unwrap();
                key.verify(
                    proof.signed(),
                    &env,
                    RouteTarget {
                        wid: account,
                        target: Target::Workspace,
                    },
                    3,
                    &format!("{PATH}#{}", identity::hex(&identity::sha(&bytes))),
                )
                .unwrap();
                assert_eq!(env.route, format!("POST {PATH}"));
                assert!(env.session_id.is_none() && env.session_version.is_none());
                let data: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(data["type"], "change");
                assert_eq!(data["reference"], "same:id");
                if data["kind"] == "revoked" {
                    Json(json!({"receipt":data["id"]}))
                } else {
                    Json(json!({"receipt":"wrong"}))
                }
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut change = Change {
        id: format!("account:{account}:{}", Uuid::new_v4()),
        kind: "revoked".into(),
        reference: "same:id".into(),
        facts: None,
        session_version: None,
        instance: None,
    };
    let call = core_store::postgres::fixture::call();
    link.deliver(&change, &call).await.unwrap();
    change.kind = "rotated".into();
    assert_eq!(link.deliver(&change, &call).await, Err(CoreError::Busy));
    change.id = "rotated:same:id".into();
    assert_eq!(link.deliver(&change, &call).await, Err(CoreError::Invalid));
    server.abort();
}
