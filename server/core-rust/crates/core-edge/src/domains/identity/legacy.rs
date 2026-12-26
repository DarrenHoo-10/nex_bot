//! G to the restricted N listener. The envelope binds the original JSON
//! bytes so a grant cannot be substituted between authenticated requests.
use super::*;
use axum::body::{Body, to_bytes};
use core_domain::access::Session;
use core_wire::domains::identity::{ENVELOPE, SIGNATURE};
use core_wire::internal::{RouteTarget, Target};
use std::collections::HashSet;
pub struct NodeAccounts {
    backend: Backend,
    legacy: HashSet<Uuid>,
    epoch: u64,
}
impl Network {
    pub fn accounts(&self) -> NodeAccounts {
        NodeAccounts {
            backend: self.node.clone(),
            legacy: self.legacy.clone(),
            epoch: self.epoch,
        }
    }
}
impl NodeAccounts {
    async fn command<T: serde::de::DeserializeOwned>(
        &self,
        path: &'static str,
        wid: Uuid,
        session: Option<&Session>,
        payload: Value,
        call: &Call,
    ) -> Result<T> {
        call.check()?;
        if !self.legacy.contains(&wid) {
            return Err(CoreError::Forbidden);
        }
        let target = RouteTarget {
            wid,
            target: Target::Legacy,
        };
        let mut env = envelope(
            target,
            self.epoch,
            Uuid::new_v4(),
            session,
            format!("POST {path}"),
            path,
        )?;
        let data = serde_json::to_vec(&payload).map_err(|_| CoreError::Invalid)?;
        let (salt, bound) = env.nonce.split_once('.').ok_or(CoreError::Internal)?;
        env.nonce = format!("{salt}~body~{}.{bound}", hex(&sha(&data)));
        let (env, signature) = self.backend.key.sign(&env)?.encode();
        let req = Request::post(path)
            .header("host", "localhost")
            .header("content-type", "application/json")
            .header(ENVELOPE, env)
            .header(SIGNATURE, signature)
            .body(Body::from(data))
            .map_err(|_| CoreError::Internal)?;
        let work = async {
            let r = self.backend.send(req).await?;
            if !r.status().is_success() {
                return Err(match r.status().as_u16() {
                    401 => expired(),
                    403 => CoreError::Forbidden,
                    404 => error(404, "客户端会话不存在"),
                    409 => error(409, "登录事务已使用，请重新登录"),
                    410 => error(410, "该账号正在注销，请稍后重试"),
                    _ => CoreError::Busy,
                });
            }
            let data = to_bytes(r.into_body(), 64_000)
                .await
                .map_err(|_| CoreError::Busy)?;
            serde_json::from_slice(&data).map_err(|_| CoreError::Busy)
        };
        tokio::select! {
            _=call.cancel.cancelled()=>Err(CoreError::UnknownEffect),
            r=tokio::time::timeout_at(call.deadline,work)=>r.map_err(|_|CoreError::UnknownEffect)?,
        }
    }
}
impl LegacyAccounts for NodeAccounts {
    fn accept<'a>(&'a self, grant: LegacyGrant<'a>, call: &'a Call) -> Pending<'a, Login> {
        Box::pin(async move {
            let payload = json!({"grantId":grant.id,"upstream":grant.upstream,"name":grant.name,"instanceHash":grant.instance});
            self.command("/internal/legacy/accept", grant.target, None, payload, call)
                .await
        })
    }
    fn prepare_revoke<'a>(
        &'a self,
        wid: Uuid,
        session: &'a Session,
        token: &'a str,
        client: &'a str,
        call: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            let response: Value = self
                .command(
                    "/internal/legacy/revoke",
                    wid,
                    Some(session),
                    json!({"token":token,"client":client}),
                    call,
                )
                .await?;
            if response["ok"] != true {
                return Err(CoreError::Forbidden);
            }
            Ok(())
        })
    }
    fn prepare_delete<'a>(
        &'a self,
        id: Uuid,
        wid: Uuid,
        session: &'a Session,
        token: &'a str,
        call: &'a Call,
    ) -> Pending<'a, Upstream> {
        Box::pin(async move {
            let response: Value = self
                .command(
                    "/internal/legacy/delete",
                    wid,
                    Some(session),
                    json!({"token":token,"deletionId":id}),
                    call,
                )
                .await?;
            if response["deletionId"] != id.to_string()
                || !response["inventoryHash"]
                    .as_str()
                    .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return Err(CoreError::Forbidden);
            }
            serde_json::from_value(response["upstream"].clone()).map_err(|_| CoreError::Forbidden)
        })
    }
}
