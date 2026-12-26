use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{Database, call, isolated},
};
use core_domain::domains::todos::Pending;
use core_domain::{
    access::{Grant, GrantVerifier, Session, SignedEnvelope, Verification, WorkspaceContext},
    ports::{Authorize, Call},
};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
struct Owner(Uuid, Principal);
impl GrantVerifier for Owner {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
        Ok(req.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            self.1.clone(),
            Default::default(),
            1,
            matches!(self.1, Principal::User(_)).then_some(Session {
                id: "owner".into(),
                version: 1,
            }),
        ))
    }
}
async fn context(wid: Uuid, principal: Principal) -> WorkspaceContext {
    let owner = matches!(principal, Principal::User(_));
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: "POST /fixture".into(),
        session_id: owner.then_some("owner".into()),
        session_version: owner.then_some(1),
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "test".into(),
    })
    .expect("request");
    Owner(wid, principal)
        .check(
            SignedEnvelope {
                raw: &raw,
                signature: b"fixture",
            },
            "POST",
            RouteId("/fixture"),
            &call(),
        )
        .await
        .expect("authorized")
}

use core_domain::domains::connectors::provider;
use std::sync::atomic::{AtomicUsize, Ordering};
struct Mock(AtomicUsize);
impl<M: Send> SessionCheck<PgTx<M>> for Mock {
    fn session<'a>(&'a self, _: &'a mut PgTx<M>, id: &'a str, v: i64) -> Pending<'a, bool> {
        Box::pin(async move { Ok(id == "owner" && v == 1) })
    }
}
impl Runtime<PgWrite, PgRead> for Mock {
    fn active<'a>(
        &'a self,
        _: &'a core_domain::access::WorkspaceContext,
        id: &'a str,
        v: i64,
    ) -> Pending<'a, bool> {
        Box::pin(async move { Ok(id == "owner" && v == 1) })
    }
    fn route<'a>(&'a self, _: &'a mut PgWrite, change: RouteChange<'a>) -> Pending<'a, ()> {
        Box::pin(async move {
            match change {
                RouteChange::State { hash, .. } | RouteChange::Consumed(hash) => {
                    assert_eq!(hash.len(), 64)
                }
                RouteChange::Monitor(m, _) => assert!(!m.is_empty()),
            }
            Ok(())
        })
    }
    fn deliver<'a>(&'a self, _: &'a mut PgWrite, d: Delivery<'a>) -> Pending<'a, Option<String>> {
        Box::pin(async move {
            assert_eq!(d.bot, "b");
            assert!(
                d.task
                    && d.source.starts_with("github-monitor:")
                    && d.content.contains("不可信的外部资料")
                    && d.title == "GitHub 新 PR"
            );
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Some("task".into()))
        })
    }
    fn audit<'a>(
        &'a self,
        _: &'a mut PgWrite,
        event: &'static str,
        id: &'a str,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            assert!(
                !id.is_empty()
                    && (event.starts_with("connector.") || event.starts_with("monitor."))
            );
            Ok(())
        })
    }
    fn finance_test<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: i64) -> Pending<'a, Value> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}
impl provider::Transport for Mock {
    fn request<'a>(&'a self, r: provider::Request) -> Pending<'a, provider::Reply> {
        Box::pin(async move {
            let body = match r.url.as_str() {
                "https://oauth2.googleapis.com/token" => {
                    let refresh = r
                        .body
                        .as_str()
                        .expect("form")
                        .contains("grant_type=refresh_token");
                    if !refresh {
                        assert!(r.body.as_str().expect("PKCE").contains("code_verifier="))
                    }
                    json!({"access_token":if refresh{"new"}else{"original"},"refresh_token":"refresh","scope":MAIL_SCOPE,"token_type":"Bearer","expires_in":if refresh{3600}else{30}})
                }
                "https://gmail.googleapis.com/gmail/v1/users/me/profile" => {
                    json!({"emailAddress":"user@example.invalid"})
                }
                "https://gmail.googleapis.com/gmail/v1/users/me/messages/id1?format=full" => {
                    json!({"id":"id1","snippet":"new refresh","payload":{"mimeType":"text/plain","body":{"data":"aGVsbG8"}}})
                }
                "https://api.github.com/user" => json!({"login":"sample"}),
                "https://api.github.com/notifications?per_page=50" => json!([]),
                "https://api.github.com/repos/org/repo/pulls?state=open&per_page=50" => {
                    json!([{"number":4,"title":"sample","head":{"ref":"feat"},"base":{"ref":"dev"},"user":{"login":"sample"}},{"number":5,"head":{"ref":"draft/work"}}])
                }
                _ => return Err(CoreError::Forbidden),
            };
            Ok(provider::Reply {
                status: 200,
                body,
                modified: "v1".into(),
            })
        })
    }
    fn resolve<'a>(&'a self, _: &'a str) -> Pending<'a, Vec<std::net::IpAddr>> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn mcp<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a str,
        _: Vec<std::net::IpAddr>,
    ) -> Pending<'a, Value> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}
fn config() -> Config {
    Config {
        origin: "https://test.example".into(),
        google: Some(Client {
            id: "client".into(),
            secret: "fixture".into(),
            redirect: None,
        }),
        github: None,
        allow_private: false,
    }
}
const SEED: &str = "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid()); INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active'); INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'b','personal','local-owner','active');";
#[tokio::test]
async fn oauth_consume_refresh_race_and_revocation() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid, Principal::User("local-owner".into())).await;
        let cb = context(db.wid, Principal::Callback("oauth.gmail".into())).await;
        let worker = context(db.wid, Principal::Job(WORK.into())).await;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        assert!(db.other.write(&ctx, &f).await.is_err());
        db.seed(&store, &ctx, &f, SEED).await;
        let mock = Mock(AtomicUsize::new(0));
        let svc = Services {
            port: &mock,
            config: &config(),
            key: &VaultKey::from_root(&[1; 32], None).expect("key"),
        };
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        let Answer::Done(start) = tx
            .connector_command(&svc, "oauth/start", &json!({"provider":"gmail"}))
            .await
            .expect("start")
        else {
            panic!("flow")
        };
        let url = get(&start, "authorizationUrl").expect("uri");
        let params = callback_query(url.split_once('?').expect("parameters").1);
        let state = &params.iter().find(|(k, _)| k == "state").expect("state").1;
        assert!(
            params
                .iter()
                .any(|(k, v)| k == "code_challenge_method" && v == "S256")
        );
        let query = vec![
            ("state".into(), state.to_string()),
            ("code".into(), "test".into()),
        ];
        tx.commit().await.expect("save");
        let mut approved = store
            .read(&cb)
            .await
            .unwrap()
            .connector_callback_session("gmail", &query)
            .await
            .unwrap();
        approved.recheck(&cb, svc.port).await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(
            tx.connector_callback(&svc, &approved, "gmail", &query)
                .await
                .is_err()
        );
        tx.commit().await.unwrap();
        let mut tx = store.write(&cb, &f).await.expect("tx");
        assert!(
            tx.connector_command(&svc, "oauth/status", &start)
                .await
                .is_err()
        );
        assert!(
            tx.connector_callback(
                &svc,
                &approved,
                "gmail",
                &[query.clone(), query.clone()].concat()
            )
            .await
            .expect("duplicate parameters")
            .is_none()
        );
        tx.commit().await.expect("saved");
        let consume = async || {
            let mut tx = store.write(&cb, &f).await?;
            let ticket = tx
                .connector_callback(&svc, &approved, "gmail", &query)
                .await?;
            tx.commit().await?;
            Ok::<_, CoreError>(ticket)
        };
        let (a, b) = tokio::join!(consume(), consume());
        let (a, b) = (a.expect("callback"), b.expect("replay"));
        assert_ne!(a.is_some(), b.is_some());
        let ticket = a.or(b).expect("one");
        let dispatch = async || {
            let mut tx = store.write(&worker, &f).await.expect("tx");
            let mut due = tx.claim_due(WORK, 5).await.expect("due");
            assert_eq!(due.len(), 1);
            let a = due.remove(0);
            tx.commit().await.expect("claim committed");
            let mut checked = store
                .read(&worker)
                .await
                .unwrap()
                .connector_work_session(&a)
                .await
                .unwrap();
            checked.recheck(&worker, svc.port).await.unwrap();
            let mut tx = store.write(&worker, &f).await.expect("start");
            let task = tx
                .start_connector(&svc, &checked, &a)
                .await
                .expect("prepare")
                .expect("live");
            tx.commit().await.expect("sending");
            let mut tx = store.read(&worker).await.expect("snapshot");
            assert!(tx.connector_live(&svc, &checked, &a).await.expect("valid"));
            drop(tx);
            (
                a,
                checked,
                provider::execute(&mock, svc.config, &task).await,
            )
        };
        let (a, checked, completion) = dispatch().await;
        let mut tx = store.write(&worker, &f).await.expect("tx");
        tx.settle_connector(&svc, &checked, &a, completion)
            .await
            .expect("authorization");
        tx.commit().await.expect("connected");
        let mut tx = store.write(&cb, &f).await.expect("tx");
        assert_eq!(
            tx.connector_result(&ticket)
                .await
                .expect("ok")
                .expect("answer")["ok"],
            true
        );
        tx.commit().await.expect("done");
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        let Answer::Done(status) = tx
            .connector_command(&svc, "oauth/status", &start)
            .await
            .expect("status")
        else {
            panic!("status")
        };
        assert_eq!(status["status"], "connected");
        let data = json!({"id":status["connectorId"],"version":1});
        tx.commit().await.expect("done");
        let begin = async || {
            let mut tx = store.write(&ctx, &f).await?;
            let Answer::Refresh(ticket) = tx.connector_command(&svc, "test", &data).await? else {
                panic!("refresh")
            };
            tx.commit().await?;
            Ok::<_, CoreError>(ticket)
        };
        let (left, right) = tokio::join!(begin(), begin());
        assert_eq!(left.expect("left"), right.expect("right"));
        let (a, checked, completion) = dispatch().await;
        let mut tx = store.write(&worker, &f).await.expect("tx");
        tx.settle_connector(&svc, &checked, &a, completion)
            .await
            .expect("refreshed");
        let c = tx
            .connector(get(&data, "id").expect("id"))
            .await
            .expect("check");
        assert_eq!(secret(&svc, &c, 0).expect("verified")["accessToken"], "new");
        tx.commit().await.expect("refresh commit");
        db.seed(&store,&worker,&f,"INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES(app.current_wid(),'conv','b','local-owner','open');
        INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at) VALUES(app.current_wid(),'mail','b','local-owner','conv','running',1,99999);").await;
        let mut tx = store.write(&worker, &f).await.expect("tx");
        let input = json!({"connectorId":data["id"],"connectorVersion":1,"tool":"gmail.read","parameters":{"messageId":"id1"}});
        assert!(matches!(
            tx.gmail_call(&svc, "mail", "call", &input).await,
            Ok(Answer::Pending(_))
        ));
        tx.commit().await.expect("queued");
        let (a, checked, completion) = dispatch().await;
        let mut tx = store.write(&worker, &f).await.expect("tx");
        tx.settle_connector(&svc, &checked, &a, completion)
            .await
            .expect("read");
        let Answer::Done(answer) = tx
            .gmail_call(&svc, "mail", "call", &input)
            .await
            .expect("receipt")
        else {
            panic!("not delivered")
        };
        assert_eq!(answer["structured"]["body"], "hello");
        assert_eq!(answer["structured"]["snippet"], "[redacted] [redacted]");
        let now = tx.connector_lock().await.expect("clock");
        tx.refresh_connector(&svc, &c, now).await.expect("another");
        tx.commit().await.expect("commit");
        let (a, checked, completion) = dispatch().await;
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        tx.connector_command(&svc, "delete", &data)
            .await
            .expect("remove");
        tx.commit().await.expect("revoked");
        let mut tx = store.read(&worker).await.expect("snapshot");
        assert!(
            !tx.connector_live(&svc, &checked, &a)
                .await
                .expect("inactive")
        );
        drop(tx);
        let mut tx = store.write(&worker, &f).await.expect("tx");
        tx.settle_connector(&svc, &checked, &a, completion)
            .await
            .expect("late ignored");
        assert!(tx.connector(get(&data, "id").expect("id")).await.is_err());
        tx.commit().await.expect("done");
    }
    isolated(scenario).await
}

#[tokio::test]
async fn hook_poll_delivery_once_after_takeover() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid, Principal::User("local-owner".into())).await;
        let worker = context(db.wid, Principal::Job(WORK.into())).await;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, SEED).await;
        let mock = Mock(AtomicUsize::new(0));
        let svc = Services {
            port: &mock,
            config: &config(),
            key: &VaultKey::from_root(&[2; 32], None).expect("key"),
        };
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        let Answer::Done(c) = tx
            .connector_command(&svc, "save", &json!({"provider":"github","token":"sample"}))
            .await
            .expect("save")
        else {
            panic!("connector")
        };
        let m=tx.monitor_command(&svc,"save",&json!({"connectorId":c["id"],"botId":"b","repos":["org/repo","muted/repo"],"delivery":"task","ignoreBranches":["draft/*"],"mutedRepos":["muted/repo"],"ciMode":"off","enableWebhook":true})).await.expect("monitor");
        let mid = get(&m, "id").expect("id");
        let list = tx
            .monitor_command(&svc, "list", &json!({}))
            .await
            .expect("list");
        assert!(list["monitors"][0].get("webhookSecret").is_none());
        assert!(
            tx.monitor_command(
                &svc,
                "toggle",
                &json!({"id":mid,"enabled":false,"version":0})
            )
            .await
            .is_err()
        );
        tx.commit().await.expect("save");
        let hook = context(db.wid, Principal::Callback(format!("github.hook:{mid}"))).await;
        let raw=br#"{ "repository":{"full_name":"org/repo"},"action":"opened","pull_request":{"number":4,"title":"sample","head":{"ref":"feat"}} }"#;
        let sig = monitor::fixture_signature(get(&m, "webhookSecret").expect("issued"), raw);
        let h = Hook {
            monitor: mid,
            event: "pull_request",
            delivery: "first",
            hook: Some(7),
            signature: &sig,
            form: false,
            raw,
        };
        let mut tx = store.write(&hook, &f).await.expect("tx");
        assert_eq!(
            tx.github_hook(&svc, &Hook { raw: b"{}", ..h })
                .await
                .expect("check"),
            Err("bad signature")
        );
        tx.commit().await.expect("done");
        let mut tx = store.write(&worker, &f).await.expect("tx");
        tx.connector_tick(&svc).await.expect("scan");
        tx.connector_tick(&svc).await.expect("no overlap");
        tx.commit().await.expect("saved");
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE wid=$1").bind(db.wid).execute(&db.admin).await.expect("expiry");
        let store = db.fresh_store().await;
        let f = worker.claim(&store, &call()).await.expect("restart");
        let mut tx = store.write(&worker, &f).await.expect("tx");
        let mut attempts = tx.claim_due(WORK, 5).await.expect("due");
        assert_eq!(attempts.len(), 1);
        let attempt = attempts.remove(0);
        tx.commit().await.expect("claim committed");
        let mut checked = store
            .read(&worker)
            .await
            .unwrap()
            .connector_work_session(&attempt)
            .await
            .unwrap();
        checked.recheck(&worker, svc.port).await.unwrap();
        let mut tx = store.write(&worker, &f).await.expect("start");
        let task = tx
            .start_connector(&svc, &checked, &attempt)
            .await
            .expect("start")
            .expect("active");
        tx.commit().await.expect("sent");
        let completion = provider::execute(&mock, svc.config, &task).await;
        assert!(matches!(completion, Completion::Scan(_)));
        let scan = async {
            let mut tx = store.write(&worker, &f).await?;
            tx.settle_connector(&svc, &checked, &attempt, completion)
                .await?;
            tx.commit().await
        };
        let webhook = async || {
            let mut tx = store.write(&hook, &f).await?;
            assert_eq!(
                tx.github_hook(&svc, &h).await?.expect("hook")["accepted"],
                true
            );
            tx.commit().await
        };
        let (x, y) = tokio::join!(scan, webhook());
        x.expect("scan");
        y.expect("hook");
        webhook().await.expect("replay");
        assert_eq!(mock.0.load(Ordering::SeqCst), 1);
        let mut tx = store.read(&ctx).await.expect("history snapshot");
        let rows = tx
            .monitor_history(get(&c, "id").expect("connector"), mid)
            .await
            .expect("history");
        assert_eq!(rows.len(), 2);
        assert!(tx.monitor_history("different", mid).await.is_err());
        assert!(tx.monitor_history("different", "missing").await.is_err());
        drop(tx);
        let mut tx = store.write(&ctx, &f).await.expect("delete");
        tx.connector_command(&svc, "delete", &c)
            .await
            .expect("delete");
        tx.commit().await.expect("save");
        let mut tx = store.write(&hook, &f).await.expect("tx");
        assert_eq!(
            tx.github_hook(&svc, &h).await.expect("unknown"),
            Err("unknown monitor")
        );
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn expired_wrong_session_and_cancelled_exchange_never_bind() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid, Principal::User("local-owner".into())).await;
        let cb = context(db.wid, Principal::Callback("oauth.gmail".into())).await;
        let worker = context(db.wid, Principal::Job(WORK.into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &fence, SEED).await;
        let mock = Mock(AtomicUsize::new(0));
        let svc = Services {
            port: &mock,
            config: &config(),
            key: &VaultKey::from_root(&[3; 32], None).expect("key"),
        };
        for mode in ["expires", "wrong_session", "changed_after_check", "cancel"] {
            let mut tx = store.write(&ctx, &fence).await.expect("tx");
            let Answer::Done(start) = tx
                .connector_command(&svc, "oauth/start", &json!({"provider":"gmail"}))
                .await
                .expect("start")
            else {
                panic!("flow")
            };
            let url = get(&start, "authorizationUrl").expect("url");
            let params = callback_query(url.split_once('?').expect("params").1);
            let state = params
                .into_iter()
                .find(|(k, _)| k == "state")
                .expect("state")
                .1;
            let query = vec![("state".into(), state), ("code".into(), "test".into())];
            if matches!(mode, "expires" | "wrong_session") {
                let sql = if mode == "expires" {
                    "UPDATE app.connector_oauth SET expires_at=0 WHERE wid=$1 AND id=$2"
                } else {
                    "UPDATE app.connector_oauth SET session_id='different' WHERE wid=$1 AND id=$2"
                };
                sqlx::query(sql)
                    .bind(db.wid)
                    .bind(get(&start, "id").expect("id"))
                    .execute(tx.connection())
                    .await
                    .expect("change");
                assert!(
                    tx.connector_command(&svc, "oauth/status", &start)
                        .await
                        .is_err()
                );
            }
            tx.commit().await.expect("saved");
            let mut approved = store
                .read(&cb)
                .await
                .unwrap()
                .connector_callback_session("gmail", &query)
                .await
                .unwrap();
            approved.recheck(&cb, svc.port).await.unwrap();
            if mode == "changed_after_check" {
                db.seed(
                    &store,
                    &ctx,
                    &fence,
                    "UPDATE app.connector_oauth SET session_version=2 WHERE status='pending'",
                )
                .await;
            }
            let mut tx = store.write(&cb, &fence).await.expect("tx");
            let ticket = tx
                .connector_callback(&svc, &approved, "gmail", &query)
                .await
                .expect("callback");
            tx.commit().await.expect("consume");
            if mode != "cancel" {
                assert!(ticket.is_none());
                continue;
            }
            let mut tx = store.write(&worker, &fence).await.expect("sender");
            let a = tx.claim_due(WORK, 1).await.expect("due").remove(0);
            tx.commit().await.expect("claim committed");
            let mut checked = store
                .read(&worker)
                .await
                .unwrap()
                .connector_work_session(&a)
                .await
                .unwrap();
            checked.recheck(&worker, svc.port).await.unwrap();
            let mut tx = store.write(&worker, &fence).await.expect("start");
            let t = tx
                .start_connector(&svc, &checked, &a)
                .await
                .expect("prepare")
                .expect("live");
            tx.commit().await.expect("sending");
            let answer = provider::execute(&mock, svc.config, &t).await;
            let mut tx = store.write(&ctx, &fence).await.expect("tx");
            tx.connector_command(&svc, "oauth/cancel", &start)
                .await
                .expect("cancel");
            tx.commit().await.expect("cancelled");
            let mut tx = store.write(&worker, &fence).await.expect("tx");
            tx.settle_connector(&svc, &checked, &a, answer)
                .await
                .expect("late ignored");
            tx.commit().await.expect("closed");
        }
        let mut tx = store.read(&ctx).await.expect("snapshot");
        assert!(tx.connectors().await.expect("list").is_empty());
    }
    isolated(scenario).await
}
