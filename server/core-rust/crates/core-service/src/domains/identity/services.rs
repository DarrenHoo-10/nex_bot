//! W to G only. Neither the service identity nor the URL is caller input.
use super::*;
use core_domain::domains::sync_push;
use core_wire::domains::{
    identity::{COLLECTOR_OWNER, CollectorOwner},
    sync_push::Binding,
};
use serde_json::{Value, json};

pub(super) enum Endpoint<'a> {
    Directory(Option<&'a Session>),
    Bind,
    Current,
    CollectorOwner,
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
        let req = Request::post(path)
            .header("host", "localhost")
            .header("content-type", "application/json")
            .header(ENVELOPE, raw)
            .header(SIGNATURE, sig)
            .body(Body::from(data))
            .map_err(|_| CoreError::Busy)?;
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
