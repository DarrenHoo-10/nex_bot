//! Identity projections always use the bound primary. Missing W is a
//! service error, never an empty set of connected clients.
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
        call.check()?;
        let body = data.to_string();
        let request = identity::envelope(
            self.target,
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
    fn list<'a>(&'a self, _: &'a [Client], _: &'a str, _: &'a Call) -> Pending<'a, Value> {
        Box::pin(async { Err(identity::error(503, "D04 devices / D22 wake 服务不可用")) })
    }
}
impl IdentityChanges for Bridge {
    fn deliver<'a>(&'a self, change: &'a Change, call: &'a Call) -> Pending<'a, ()> {
        Box::pin(async move {
            let body = json!({
                "type": "change",
                "id": change.id,
                "kind": change.kind,
                "reference": change.reference,
            });
            let data = self.send(body, call).await?;
            if data["receipt"] != change.id {
                return Err(CoreError::Conflict);
            }
            Ok(())
        })
    }
}
