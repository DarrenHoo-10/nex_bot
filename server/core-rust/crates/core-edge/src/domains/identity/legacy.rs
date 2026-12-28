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
    enrolled: Arc<std::sync::RwLock<HashSet<Uuid>>>,
    epoch: u64,
}
impl Network {
    pub fn accounts(&self) -> NodeAccounts {
        NodeAccounts {
            backend: self.node.clone(),
            legacy: self.legacy.clone(),
            enrolled: self.enrolled.clone(),
            epoch: self.epoch,
        }
    }
}
impl NodeAccounts {
    async fn raw_command(
        &self,
        path: &'static str,
        wid: Uuid,
        session: Option<&Session>,
        payload: Value,
        call: &Call,
    ) -> Result<(core_wire::internal::RouteEnvelope, Vec<u8>)> {
        call.check()?;
        if !self.legacy.contains(&wid) && !self.enrolled.read().is_ok_and(|s| s.contains(&wid)) {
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
        let request_id = env.request_id;
        let (encoded_env, signature) = self.backend.key.sign(&env)?.encode();
        let req = Request::post(path)
            .header("host", "localhost")
            .header("content-type", "application/json")
            .header(ENVELOPE, encoded_env)
            .header(SIGNATURE, signature)
            .body(Body::from(data))
            .map_err(|_| CoreError::Internal)?;
        let work = async {
            let r = self.backend.send(req).await?;
            if r.status().as_u16() == 422
                && matches!(
                    path,
                    "/internal/legacy/logout" | "/internal/legacy/quarantine"
                )
            {
                let data = to_bytes(r.into_body(), 4096)
                    .await
                    .map_err(|_| CoreError::Busy)?;
                let reply: Value = serde_json::from_slice(&data).map_err(|_| CoreError::Busy)?;
                if reply["rejected"] != request_id.to_string() {
                    return Err(CoreError::Busy);
                }
                let reason: Rejection =
                    serde_json::from_value(reply["reason"].clone()).map_err(|_| CoreError::Busy)?;
                return Err(reason.error());
            }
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
            Ok(data.to_vec())
        };
        let bytes = tokio::select! {
            _=call.cancel.cancelled()=>Err(CoreError::UnknownEffect),
            r=tokio::time::timeout_at(call.deadline,work)=>r.map_err(|_|CoreError::UnknownEffect)?,
        }?;
        Ok((env, bytes))
    }

    async fn command<T: serde::de::DeserializeOwned>(
        &self,
        path: &'static str,
        wid: Uuid,
        session: Option<&Session>,
        payload: Value,
        call: &Call,
    ) -> Result<T> {
        let (_, data) = self.raw_command(path, wid, session, payload, call).await?;
        serde_json::from_slice(&data).map_err(|_| CoreError::Busy)
    }
}
impl NodeAccounts {
    async fn ack(
        &self,
        path: &'static str,
        wid: Uuid,
        session: Option<&Session>,
        data: Value,
        call: &Call,
    ) -> Result<()> {
        let answer: Value = self.command(path, wid, session, data, call).await?;
        if answer["ok"] != true {
            return Err(CoreError::Busy);
        }
        Ok(())
    }
}
impl LegacyAccounts for NodeAccounts {
    fn prepare_refresh<'a>(
        &'a self,
        wid: Uuid,
        s: &'a Session,
        t: &'a str,
        c: &'a Call,
    ) -> Pending<'a, Login> {
        Box::pin(async move {
            self.command(
                "/internal/legacy/refresh",
                wid,
                Some(s),
                json!({"token":t}),
                c,
            )
            .await
        })
    }
    fn confirm_refresh<'a>(
        &'a self,
        wid: Uuid,
        s: &'a Session,
        next: &'a str,
        c: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            self.ack(
                "/internal/legacy/confirm",
                wid,
                Some(s),
                json!({"replacement":next}),
                c,
            )
            .await
            .map_err(|_| CoreError::Busy)
        })
    }
    fn logout<'a>(&'a self, wid: Uuid, s: &'a Session, c: &'a Call) -> Pending<'a, ()> {
        Box::pin(self.ack("/internal/legacy/logout", wid, Some(s), json!({}), c))
    }
    fn quarantine<'a>(
        &'a self,
        wid: Uuid,
        deletion: Uuid,
        hold: bool,
        c: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            if !hold {
                return self
                    .ack(
                        "/internal/legacy/quarantine",
                        wid,
                        None,
                        json!({"deletionId":deletion,"hold":false}),
                        c,
                    )
                    .await;
            }
            let (env, bytes) = self
                .raw_command(
                    "/internal/legacy/quarantine",
                    wid,
                    None,
                    json!({"deletionId":deletion,"hold":true}),
                    c,
                )
                .await?;
            let body = core_domain::domains::wecom::verify_legacy_reply(
                &self.backend.key,
                &env,
                &bytes,
                now(),
            )?;
            core_domain::domains::wecom::QuarantineStopProof::parse_strict(&body, wid, deletion)?;
            Ok(())
        })
    }
    fn enroll<'a>(
        &'a self,
        wid: Uuid,
        subject: &'a str,
        material: &'a str,
        c: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(self.ack(
            "/internal/legacy/enroll",
            wid,
            None,
            json!({"subject":subject,"material":material}),
            c,
        ))
    }
    fn accept<'a>(&'a self, grant: LegacyGrant<'a>, call: &'a Call) -> Pending<'a, Login> {
        Box::pin(async move {
            let mut payload = json!({"grantId":grant.id,"upstream":grant.upstream,"name":grant.name,"instanceHash":grant.instance});
            if let Some(suggestion) = grant.new_account {
                payload["options"] = json!({"isNewAccount":true,"suggestedNickname":suggestion});
            }
            self.command("/internal/legacy/accept", grant.target, None, payload, call)
                .await
        })
    }
    fn cancel_grant<'a>(&'a self, wid: Uuid, grant: Uuid, call: &'a Call) -> Pending<'a, ()> {
        Box::pin(async move {
            let answer: Value = self
                .command(
                    "/internal/legacy/accept",
                    wid,
                    None,
                    json!({"grantId":grant,"cancel":true}),
                    call,
                )
                .await?;
            if answer["grantId"] != grant.to_string()
                || !matches!(answer["status"].as_str(), Some("revoked" | "absent"))
            {
                return Err(CoreError::Busy);
            }
            Ok(())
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
    async fn only_an_item_refusal_bound_to_the_node_request_counts() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let wid = Uuid::new_v4();
        let accounts = NodeAccounts {
            backend: Backend::new(
                Endpoint::Loopback(listener.local_addr().unwrap()),
                Key::new(&[42; 32]).unwrap(),
                2,
            )
            .unwrap(),
            legacy: [wid].into(),
            enrolled: Default::default(),
            epoch: 8,
        };
        let app = Router::new().fallback(|h: HeaderMap| async move {
            let proof = Proof::decode(
                h[ENVELOPE].to_str().unwrap(),
                h[SIGNATURE].to_str().unwrap(),
            )
            .unwrap();
            let env: RouteEnvelope = serde_json::from_slice(proof.signed().raw).unwrap();
            let id = env.session_id.unwrap();
            let status = axum::http::StatusCode::from_u16(id.parse().unwrap_or(422)).unwrap();
            let rejected = if id == "stale" {
                Uuid::new_v4()
            } else {
                env.request_id
            };
            (
                status,
                Json(json!({"rejected":rejected,"reason":"invalid"})),
            )
        });
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        for id in ["401", "403", "404", "409", "429", "503", "stale", "422"] {
            let error = accounts
                .logout(
                    wid,
                    &Session {
                        id: id.into(),
                        version: 1,
                    },
                    &call(),
                )
                .await
                .unwrap_err();
            assert_eq!(
                Rejection::from_error(&error),
                (id == "422").then_some(Rejection::Invalid)
            );
        }
        task.abort();
    }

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
            enrolled: Default::default(),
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
                        assert_eq!(body["options"],json!({"isNewAccount":true,"suggestedNickname":"Demo"}));
                        json!({"token":"synthetic","sessionId":"old","coreId":"public","expiresAt":now()+10000,"protocol":"native-v1","version":1})
                    }
                    "/internal/legacy/delete"=>{
                        assert_eq!(env.session_version,Some(3));
                        json!({"deletionId":body["deletionId"],"inventoryHash":"a".repeat(64),"upstream":{"cookie":"example","csrf":"test","displayName":"fixture","subject":"old","expiresAt":now()+10000}})
                    }
                    "/internal/legacy/refresh"=>{
                        assert_eq!(body["token"],"placeholder");
                        assert!(!h.contains_key("accept-encoding"));
                        json!({"token":"renewed","sessionId":"old","coreId":"public","expiresAt":now()+10000,"protocol":"native-v1","version":1})
                    }
                    "/internal/legacy/confirm"=>{
                        assert_eq!(env.session_version,Some(3));
                        assert_eq!(body["replacement"],hash("renewed"));
                        json!({"ok":true})
                    }
                    "/internal/legacy/enroll"=>{
                        assert!(env.session_id.is_none());
                        json!({"ok":true})
                    }
                    "/internal/legacy/quarantine"=>{
                        assert!(env.session_id.is_none());
                        if body["hold"]==true {
                            let proof_body=json!({
                                "ok":true,
                                "wid":env.wid.to_string(),
                                "deletionId":body["deletionId"],
                                "held":true,
                                "isolated":true,
                                "wecomStopped":true,
                            }).to_string();
                            let proof=core_domain::domains::wecom::sign_legacy_reply(&key,&env,&proof_body);
                            json!({"proof":proof,"body":proof_body})
                        } else {
                            json!({"ok":true})
                        }
                    }
                    "/internal/legacy/logout"|"/internal/legacy/revoke"=>{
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
            new_account: Some("Demo"),
            name: "demo",
            instance: None,
        };
        accounts
            .enroll(wid, "example", &"1".repeat(64), &call())
            .await
            .unwrap();
        let login = accounts.accept(grant, &call()).await.unwrap();
        for _ in 0..2 {
            let renewed = accounts
                .prepare_refresh(wid, &session, "placeholder", &call())
                .await
                .unwrap();
            accounts
                .confirm_refresh(wid, &session, &hash(&renewed.token), &call())
                .await
                .unwrap();
        }
        accounts.logout(wid, &session, &call()).await.unwrap();
        let deletion = Uuid::new_v4();
        for hold in [true, false] {
            accounts
                .quarantine(wid, deletion, hold, &call())
                .await
                .unwrap();
        }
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

    #[tokio::test]
    async fn quarantine_hold_requires_signed_wecom_stop_proof_and_preserves_422_mismatch() {
        use axum::http::StatusCode;
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let wid = Uuid::new_v4();
        let key = Key::new(&[42; 32]).unwrap();
        let accounts = NodeAccounts {
            backend: Backend::new(Endpoint::Loopback(addr), key.clone(), 2).unwrap(),
            legacy: [wid].into(),
            enrolled: Default::default(),
            epoch: 8,
        };
        let mode = Arc::new(AtomicUsize::new(0));
        let mode_srv = mode.clone();
        let key_srv = key.clone();
        let app = Router::new().route(
            "/internal/legacy/quarantine",
            post(move |h: HeaderMap, Json(req_body): Json<Value>| {
                let mode = mode_srv.clone();
                let key = key_srv.clone();
                async move {
                    let p = Proof::decode(
                        h[ENVELOPE].to_str().unwrap(),
                        h[SIGNATURE].to_str().unwrap(),
                    )
                    .unwrap();
                    let env: RouteEnvelope = serde_json::from_slice(p.signed().raw).unwrap();
                    let del = req_body["deletionId"].as_str().unwrap().to_owned();
                    let sign = |body: String| {
                        let proof =
                            core_domain::domains::wecom::sign_legacy_reply(&key, &env, &body);
                        (StatusCode::OK, Json(json!({"proof": proof, "body": body})))
                    };
                    match mode.load(SeqCst) {
                        // 0: bare {ok:true} (must be rejected on hold=true, accepted on hold=false)
                        0 => (StatusCode::OK, Json(json!({"ok": true}))),
                        // 1: wrong domain (`legacy-cli-reply`)
                        1 => {
                            let body = json!({
                                "ok": true, "wid": env.wid.to_string(), "deletionId": del,
                                "held": true, "isolated": true, "wecomStopped": true
                            })
                            .to_string();
                            let derived =
                                key.routing_digest("legacy-cli-reply", &env.wid.to_string());
                            let rk =
                                ring::hmac::Key::new(ring::hmac::HMAC_SHA256, derived.as_bytes());
                            let msg = format!(
                                "{}\n{}\n{}\n{}\n{}",
                                env.cut_epoch, env.request_id, env.nonce, env.deadline, body
                            );
                            let bad_proof = base64::Engine::encode(
                                &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                                ring::hmac::sign(&rk, msg.as_bytes()).as_ref(),
                            );
                            (
                                StatusCode::OK,
                                Json(json!({"proof": bad_proof, "body": body})),
                            )
                        }
                        // 2: wecomStopped=false
                        2 => sign(
                            json!({
                                "ok": true, "wid": env.wid.to_string(), "deletionId": del,
                                "held": true, "isolated": true, "wecomStopped": false
                            })
                            .to_string(),
                        ),
                        // 3: mismatched wid
                        3 => sign(
                            json!({
                                "ok": true, "wid": Uuid::new_v4().to_string(), "deletionId": del,
                                "held": true, "isolated": true, "wecomStopped": true
                            })
                            .to_string(),
                        ),
                        // 4: mismatched deletionId
                        4 => sign(
                            json!({
                                "ok": true, "wid": env.wid.to_string(), "deletionId": Uuid::new_v4().to_string(),
                                "held": true, "isolated": true, "wecomStopped": true
                            })
                            .to_string(),
                        ),
                        // 5: extra field inside body
                        5 => sign(
                            json!({
                                "ok": true, "wid": env.wid.to_string(), "deletionId": del,
                                "held": true, "isolated": true, "wecomStopped": true, "extra": 1
                            })
                            .to_string(),
                        ),
                        // 6: 422 mismatch (already released / old.held == 0)
                        6 => (
                            StatusCode::UNPROCESSABLE_ENTITY,
                            Json(json!({"rejected": env.request_id, "reason": "mismatch"})),
                        ),
                        // 7: valid signed stop-proof
                        _ => sign(
                            json!({
                                "ok": true, "wid": env.wid.to_string(), "deletionId": del,
                                "held": true, "isolated": true, "wecomStopped": true
                            })
                            .to_string(),
                        ),
                    }
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let deletion = Uuid::new_v4();

        // hold=false still accepts bare {ok:true}.
        mode.store(0, SeqCst);
        accounts.quarantine(wid, deletion, false, &call()).await.unwrap();

        // hold=true rejects bare {ok:true}, wrong domain, false flag, mismatched ids, extra field.
        for bad_mode in 0..=5 {
            mode.store(bad_mode, SeqCst);
            assert_eq!(
                accounts.quarantine(wid, deletion, true, &call()).await,
                Err(CoreError::Busy),
                "mode={bad_mode}"
            );
        }

        // 422 mismatch keeps original Rejection::Mismatch (not success, not a new enum).
        mode.store(6, SeqCst);
        let err = accounts
            .quarantine(wid, deletion, true, &call())
            .await
            .unwrap_err();
        assert_eq!(Rejection::from_error(&err), Some(Rejection::Mismatch));

        // Valid signed stop-proof succeeds.
        mode.store(7, SeqCst);
        accounts.quarantine(wid, deletion, true, &call()).await.unwrap();

        task.abort();
    }
}
