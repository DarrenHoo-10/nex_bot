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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, body::Bytes, http::HeaderMap};
    use core_store::postgres::fixture::call;
    use core_wire::{domains::identity::Upstream, internal::RouteEnvelope};

    #[tokio::test]
    async fn signed_legacy_commands_are_bound_to_the_recipient_and_body() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let wid = Uuid::new_v4();
        let target = RouteTarget {
            wid,
            target: Target::Legacy,
        };
        let key = Key::new(&[42; 32]).unwrap();
        let accounts = NodeAccounts {
            backend: Backend::new(Endpoint::Loopback(addr), key.clone(), 2).unwrap(),
            legacy: [wid].into(),
            epoch: 8,
        };
        let app=Router::new().fallback(move |h:HeaderMap,uri:axum::http::Uri,data:Bytes|{
            let key=key.clone();
            async move{
                let p=Proof::decode(h[ENVELOPE].to_str().unwrap(),h[SIGNATURE].to_str().unwrap()).unwrap();
                let env:RouteEnvelope=serde_json::from_slice(p.signed().raw).unwrap();
                key.verify(p.signed(),&env,target,8,uri.path()).unwrap();
                assert_eq!(env.route,format!("POST {}",uri.path()));
                assert!(env.nonce.ends_with(&format!("~body~{}.{}",hex(&sha(&data)),hash(uri.path()))));
                let body:Value=serde_json::from_slice(&data).unwrap();
                Json(match uri.path(){
                    "/internal/legacy/accept"=>{
                        assert!(env.session_id.is_none());
                        json!({"token":"synthetic","sessionId":"old","coreId":"public","expiresAt":now()+10000,"protocol":"native-v1","version":1})
                    }
                    "/internal/legacy/delete"=>{
                        assert_eq!(env.session_version,Some(3));
                        json!({"deletionId":body["deletionId"],"inventoryHash":"a".repeat(64),"upstream":{"cookie":"example","csrf":"test","displayName":"fixture","subject":"old","expiresAt":now()+10000}})
                    }
                    "/internal/legacy/revoke"=>{
                        assert_eq!(env.session_id.as_deref(),Some("old"));
                        json!({"ok":true})
                    }
                    _=>panic!("unregistered command")
                })
            }
        });
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let session = Session {
            id: "old".into(),
            version: 3,
        };
        let upstream: Upstream = accounts
            .prepare_delete(Uuid::new_v4(), wid, &session, "placeholder", &call())
            .await
            .unwrap();
        let grant = LegacyGrant {
            id: &Uuid::new_v4().to_string(),
            target: wid,
            upstream: &upstream,
            name: "demo",
            instance: None,
        };
        let login = accounts.accept(grant, &call()).await.unwrap();
        assert_eq!(login.session_id, session.id);
        accounts
            .prepare_revoke(wid, &session, "placeholder", "other", &call())
            .await
            .unwrap();
        assert!(matches!(
            accounts
                .prepare_revoke(Uuid::new_v4(), &session, "placeholder", "other", &call())
                .await,
            Err(CoreError::Forbidden)
        ));
        task.abort();
    }
}
