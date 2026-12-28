//! W to G only. Neither the service identity nor the URL is caller input.
use super::*;
use core_domain::domains::{sync_push, wecom};
use core_wire::domains::{
    identity::{COLLECTOR_OWNER, CollectorOwner},
    sync_push::Binding,
};
use serde_json::{Value, json};
use tokio::time::{Duration, Instant};

pub(super) const REGISTRY: &str = "/internal/wecom/registry";
pub(super) enum Endpoint<'a> {
    Directory(Option<&'a Session>),
    Bind,
    Current,
    Registry,
    CollectorOwner,
    Stock(&'static str),
    Delegated,
}

impl WorkspaceAuth {
    pub(super) async fn signed_json(
        &self,
        endpoint: Endpoint<'_>,
        body: &impl serde::Serialize,
        call: &Call,
    ) -> Result<Value> {
        call.check()?;
        let (role, path, session) = match endpoint {
            Endpoint::Directory(session) => ("directory", DIRECTORY, session),
            Endpoint::Bind => ("push", "/internal/push/bind", None),
            Endpoint::Current => ("push", "/internal/push/check", None),
            Endpoint::Delegated => ("stock", channel::ACTIVE, None),
            Endpoint::Stock(path) if channel::edge_path(path) && path != REGISTRY => {
                ("stock", path, None)
            }
            Endpoint::Stock(_) => return Err(CoreError::Forbidden),
            Endpoint::Registry => ("wecom", REGISTRY, None),
            Endpoint::CollectorOwner => ("collector", COLLECTOR_OWNER, None),
        };
        let data = serde_json::to_vec(body).map_err(|_| CoreError::Invalid)?;
        let mut env = envelope(
            RouteTarget {
                target: Target::Workspace,
                wid: self.wid,
            },
            self.epoch,
            Uuid::new_v4(),
            session,
            format!("POST {path}"),
            path,
        )?;
        let (salt, digest) = env.nonce.split_once('.').ok_or(CoreError::Busy)?;
        env.nonce = format!("{salt}~{role}~{}.{digest}", hex(&sha(&data)));
        let (raw, sig) = self.outgoing.sign(&env)?.encode();
        let mut req = Request::post(path)
            .header("host", "localhost")
            .header("content-type", "application/json")
            .header(ENVELOPE, raw)
            .header(SIGNATURE, sig)
            .body(Body::from(data))
            .map_err(|_| CoreError::Busy)?;
        if matches!(endpoint, Endpoint::Delegated) {
            req.extensions_mut().insert(DelegationReply);
        }
        tokio::select! {
            biased;
            _ = call.cancel.cancelled() => Err(CoreError::Busy),
            result = tokio::time::timeout_at(call.deadline, self.send(req)) => result.map_err(|_| CoreError::Busy)?,
        }
    }

    pub async fn collector_owner(&self, call: &Call) -> Result<Option<CollectorOwner>> {
        let mut answer = self
            .signed_json(Endpoint::CollectorOwner, &json!({"target":self.wid}), call)
            .await?;
        let value = answer.get_mut("owner").ok_or(CoreError::Busy)?.take();
        serde_json::from_value(value).map_err(|_| CoreError::Busy)
    }

    async fn binding(&self, b: &Binding, endpoint: Endpoint<'_>, call: &Call) -> Result<bool> {
        if b.target != self.wid {
            return Err(CoreError::Forbidden);
        }
        self.signed_json(endpoint, b, call).await?["current"]
            .as_bool()
            .ok_or(CoreError::Busy)
    }

    async fn registry(&self, wid: Uuid, body: Value) -> Result<Value> {
        if wid != self.wid {
            return Err(CoreError::Forbidden);
        }
        let call = Call {
            deadline: Instant::now() + Duration::from_secs(5),
            cancel: Default::default(),
        };
        self.signed_json(Endpoint::Registry, &body, &call).await
    }
}

impl sync_push::Directory for WorkspaceAuth {
    fn bind<'a>(&'a self, b: &'a Binding, call: &'a Call) -> sync_push::Pending<'a, ()> {
        Box::pin(async move {
            if !self.binding(b, Endpoint::Bind, call).await? {
                return Err(CoreError::Conflict);
            }
            Ok(())
        })
    }
    fn current<'a>(&'a self, b: &'a Binding, call: &'a Call) -> sync_push::Pending<'a, bool> {
        Box::pin(self.binding(b, Endpoint::Current, call))
    }
}

impl wecom::Registry for WorkspaceAuth {
    fn verified<'a>(
        &'a self,
        wid: Uuid,
        after: &'a str,
    ) -> wecom::Reply<'a, Vec<(String, String)>> {
        Box::pin(async move {
            let mut result = self
                .registry(wid, json!({"action":"verified", "after":after}))
                .await?;
            let rows: Vec<(String, String)> =
                serde_json::from_value(result["items"].take()).map_err(|_| CoreError::Busy)?;
            if rows.len() > 64
                || rows
                    .iter()
                    .any(|(bot, id)| bot.as_str() <= after || id.is_empty())
                || rows.windows(2).any(|w| w[0].0 >= w[1].0)
            {
                return Err(CoreError::Busy);
            }
            Ok(rows)
        })
    }
    fn update<'a>(
        &'a self,
        wid: Uuid,
        action: &'static str,
        bot: &'a str,
        connector: &'a str,
    ) -> wecom::Reply<'a, ()> {
        Box::pin(async move {
            if !matches!(
                action,
                "held" | "dial" | "available" | "claim" | "verify" | "cancel" | "release"
            ) {
                return Err(CoreError::Invalid);
            }
            let answer = self
                .registry(
                    wid,
                    json!({"action":action, "botId":bot, "connectorId":connector}),
                )
                .await?;
            if answer["ok"] != true {
                return Err(CoreError::Busy);
            }
            Ok(())
        })
    }
}

pub(super) async fn registry_error(response: hyper::Response<hyper::body::Incoming>) -> CoreError {
    let status = response.status().as_u16();
    let parse_json = async {
        to_bytes(Body::new(response.into_body()), 4096)
            .await
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
    };
    match status {
        403 => CoreError::Forbidden,
        409 => CoreError::Conflict,
        400 => match parse_json.await {
            Some(v) if v["error"] == wecom::DUPLICATE => wecom::invalid(wecom::DUPLICATE),
            Some(v) if v["code"] == wecom::EXPIRED_CODE && v["error"] == wecom::EXPIRED => {
                wecom::expired()
            }
            _ => CoreError::Busy,
        },
        404 => match parse_json.await {
            Some(v) if v["code"] == wecom::MISSING_CODE => CoreError::NotFound,
            _ => CoreError::Busy,
        },
        _ => CoreError::Busy,
    }
}
