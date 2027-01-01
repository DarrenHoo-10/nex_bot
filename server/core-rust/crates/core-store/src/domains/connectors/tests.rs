use super::*;
use crate::domains::routines::WorkflowBatch;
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
impl crate::domains::identity::ConnectorSessionCheck for Mock {
    fn active<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        id: &'a str,
        version: i64,
    ) -> Pending<'a, bool> {
        Runtime::active(self, ctx, id, version)
    }
}

async fn verify_work(
    store: &crate::postgres::PgStore,
    ctx: &WorkspaceContext,
    svc: &Services<'_>,
    attempt: &Attempt,
) -> SessionVerification {
    let mut checked = store
        .read(ctx)
        .await
        .expect("read")
        .connector_work_session(attempt)
        .await
        .expect("session");
    checked
        .recheck(ctx, svc.port)
        .await
        .expect("outside transaction");
    checked
}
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
        Box::pin(async move {
            tokio::task::yield_now().await;
            Ok(id == "owner" && v == 1)
        })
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
        _: provider::McpCredentials<'a>,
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
            store
                .read(&cb)
                .await
                .expect("cb")
                .connector_status(&svc, &start)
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
            let checked = verify_work(&store, &worker, &svc, &a).await;
            let mut tx = store.write(&worker, &f).await.expect("start");
            let task = tx
                .start_connector(&svc, &checked, &a)
                .await
                .expect("prepare")
                .expect("live");
            tx.commit().await.expect("sending");
            let mut read = store.read(&worker).await.expect("snapshot");
            assert!(
                read.connector_live(&svc, &checked, &a)
                    .await
                    .expect("valid")
            );
            drop(read);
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
        let status = store
            .read(&ctx)
            .await
            .expect("read")
            .connector_status(&svc, &start)
            .await
            .expect("status");
        assert_eq!(status["status"], "connected");
        let data = json!({"id":status["connectorId"],"version":1});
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
        for restart in [false, true] {
            let (a, checked, _) = dispatch().await;
            let mut tx = store.write(&worker, &f).await.expect("worker");
            if restart {
                tx.finish(&a, Outcome::Unknown)
                    .await
                    .expect("restart recovery");
                tx.commit().await.expect("lost");
                store
                    .connector_tick(&worker, &f, &svc, &Default::default())
                    .await
                    .expect("recover");
                tx = store.write(&worker, &f).await.expect("inspect");
            } else {
                tx.settle_connector(&svc, &checked, &a, Completion::Unknown)
                    .await
                    .expect("timeout");
            }
            let current = tx
                .connector(get(&data, "id").expect("id"))
                .await
                .expect("retained");
            assert_eq!(
                secret(&svc, &current, 0).expect("credential")["accessToken"],
                "original"
            );
            assert_eq!(current["version"], 1);
            tx.commit().await.expect("commit");
            begin().await.expect("new user-triggered refresh");
        }
        let (a, checked, completion) = dispatch().await;
        let mut a = a;
        let record = ConnectorResult {
            verified: &checked,
            svc: &svc,
            attempt: &a,
            reply: &completion,
        };
        store
            .register_result(&worker, &f, &record)
            .await
            .expect("refreshed");
        store
            .register_result(&worker, &f, &record)
            .await
            .expect("lost COMMIT response");
        assert_eq!(
            store
                .register_result(
                    &worker,
                    &f,
                    &ConnectorResult {
                        reply: &Completion::Denied,
                        ..record
                    }
                )
                .await,
            Err(CoreError::Conflict)
        );
        a.attempt_id = Uuid::new_v4();
        assert_eq!(
            store
                .register_result(
                    &worker,
                    &f,
                    &ConnectorResult {
                        verified: &checked,
                        svc: &svc,
                        attempt: &a,
                        reply: &completion
                    }
                )
                .await,
            Err(CoreError::StaleFence)
        );
        let mut tx = store.write(&worker, &f).await.expect("tx");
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
        let (a, checked, _) = dispatch().await;
        let mut tx = store.write(&worker, &f).await.expect("tx");
        tx.settle_connector(&svc, &checked, &a, Completion::Denied)
            .await
            .expect("401");
        assert!(matches!(
            tx.gmail_call(&svc, "mail", "call", &input).await,
            Ok(Answer::Refresh(_))
        ));
        tx.commit().await.expect("refresh queued");
        let (a, checked, completion) = dispatch().await;
        let mut tx = store.write(&worker, &f).await.expect("tx");
        tx.settle_connector(&svc, &checked, &a, completion)
            .await
            .expect("new token");
        assert!(matches!(
            tx.gmail_call(&svc, "mail", "call", &input).await,
            Ok(Answer::Pending(_))
        ));
        tx.commit().await.expect("retry queued");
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
        let now = tx.connector_now().await.expect("clock");
        let current = tx
            .connector(get(&data, "id").expect("id"))
            .await
            .expect("latest");
        tx.refresh_connector(&svc, &current, now)
            .await
            .expect("another");
        tx.commit().await.expect("commit");
        let (a, checked, completion) = dispatch().await;
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        tx.connector_command(&svc, "delete", &data)
            .await
            .expect("remove");
        tx.commit().await.expect("revoked");
        let mut read = store.read(&worker).await.expect("snapshot");
        assert!(
            !read
                .connector_live(&svc, &checked, &a)
                .await
                .expect("inactive")
        );
        drop(read);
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
        let list = store
            .read(&ctx)
            .await
            .expect("read")
            .connector_monitors(&svc)
            .await
            .expect("list");
        assert!(list["monitors"][0].get("webhookSecret").is_none());
        assert_eq!(list["monitors"][0]["webhookConfigured"], true);
        let hook = context(db.wid, Principal::Callback(format!("github.hook:{mid}"))).await;
        let raw=br#"{ "repository":{"full_name":"Org/Repo"},"action":"opened","pull_request":{"number":4,"title":"sample","head":{"ref":"feat"}} }"#;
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
            HookAnswer::Reply(Err("bad signature"))
        );
        tx.commit().await.expect("done");
        // A first signed review request for a fresh PAT must be checked against /user.
        let review=br#"{"repository":{"full_name":"org/repo"},"action":"review_requested","requested_reviewer":{"login":"other"},"pull_request":{"number":4}}"#;
        let signature = monitor::fixture_signature(get(&m, "webhookSecret").expect("key"), review);
        let unknown_login = Hook {
            raw: review,
            signature: &signature,
            delivery: "review",
            ..h
        };
        let mut tx = store.write(&hook, &f).await.expect("identify");
        let HookAnswer::Identify(ticket) = tx
            .github_hook(&svc, &unknown_login)
            .await
            .expect("identify")
        else {
            panic!("missing PAT lookup")
        };
        tx.commit().await.expect("queued");
        let mut tx = store.write(&worker, &f).await.expect("claim");
        let identify = tx.claim_due(WORK, 1).await.expect("due").remove(0);
        tx.commit().await.expect("claim");
        let checked = verify_work(&store, &worker, &svc, &identify).await;
        // An enabled connector is insufficient if the original monitor
        // disappeared or stopped accepting webhooks after the claim.
        let off = "UPDATE app.personal_connector_monitors SET enabled=0";
        let removed = "DELETE FROM app.personal_connector_monitors";
        for change in [off, removed] {
            let mut tx = store.write(&worker, &f).await.expect("start");
            sqlx::query(change)
                .execute(tx.connection())
                .await
                .expect("monitor");
            let started = tx.start_connector(&svc, &checked, &identify).await;
            assert!(started.expect("start").is_none());
            // Roll back the change and the attempt together.
        }
        let mut tx = store.write(&worker, &f).await.expect("start");
        let task = tx
            .start_connector(&svc, &checked, &identify)
            .await
            .expect("start")
            .expect("task");
        tx.commit().await.expect("sending");
        // The read immediately before sending must see a committed change.
        db.seed(&store, &ctx, &f, off).await;
        let live = async || {
            store
                .read(&worker)
                .await
                .expect("snapshot")
                .connector_live(&svc, &checked, &identify)
                .await
                .expect("preflight")
        };
        assert!(!live().await);
        db.seed(
            &store,
            &ctx,
            &f,
            "UPDATE app.personal_connector_monitors SET enabled=1",
        )
        .await;
        assert!(live().await);
        let result = provider::execute(&mock, svc.config, &task).await;
        for change in [off, removed] {
            let mut tx = store.write(&worker, &f).await.expect("finish");
            sqlx::query(change)
                .execute(tx.connection())
                .await
                .expect("monitor");
            tx.settle_connector(&svc, &checked, &identify, result.clone())
                .await
                .expect("settle");
            let saved: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM app.personal_connector_monitors WHERE state_json::jsonb ? 'accountLogin')",
            )
            .fetch_one(tx.connection())
            .await
            .expect("state");
            assert!(!saved);
            let answer: Value =
                sqlx::query_scalar("SELECT result FROM app.connector_work WHERE wid=$1 AND id=$2")
                    .bind(db.wid)
                    .bind(&ticket)
                    .fetch_one(tx.connection())
                    .await
                    .expect("result");
            assert_eq!(answer, json!({"error":CHANGED}));
        }
        let mut tx = store.write(&worker, &f).await.expect("finish");
        tx.settle_connector(&svc, &checked, &identify, result)
            .await
            .expect("settle");
        tx.commit().await.expect("finish");
        assert_eq!(
            store
                .read(&hook)
                .await
                .expect("read")
                .connector_result(&ticket)
                .await
                .expect("ok"),
            Some(json!({"ok":true}))
        );
        let mut tx = store.write(&hook, &f).await.expect("review");
        assert_eq!(
            tx.github_hook(&svc, &unknown_login)
                .await
                .expect("verified"),
            HookAnswer::Reply(Ok(monitor::accepted("event not mapped")))
        );
        tx.commit().await.expect("done");
        let stop = tokio_util::sync::CancellationToken::new();
        store
            .connector_tick(&worker, &f, &svc, &stop)
            .await
            .expect("scan");
        store
            .connector_tick(&worker, &f, &svc, &stop)
            .await
            .expect("no overlap");
        let mut tx = store.read(&worker).await.expect("read");
        let ran: Option<i64> = sqlx::query_scalar(
            "SELECT last_run_at FROM app.personal_connector_monitors WHERE wid=$1 AND id=$2",
        )
        .bind(db.wid)
        .bind(mid)
        .fetch_one(tx.connection())
        .await
        .expect("not advanced");
        assert!(ran.is_none());
        drop(tx);
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE wid=$1").bind(db.wid).execute(&db.admin).await.expect("expiry");
        let store = db.fresh_store().await;
        let f = worker.claim(&store, &call()).await.expect("restart");
        let mut tx = store.write(&worker, &f).await.expect("tx");
        let mut attempts = tx.claim_due(WORK, 5).await.expect("due");
        assert_eq!(attempts.len(), 1);
        let attempt = attempts.remove(0);
        tx.commit().await.expect("claim committed");
        let checked = verify_work(&store, &worker, &svc, &attempt).await;
        let mut tx = store.write(&worker, &f).await.expect("start");
        let task = tx
            .start_connector(&svc, &checked, &attempt)
            .await
            .expect("start")
            .expect("active");
        tx.commit().await.expect("sent");
        let completion = provider::execute(&mock, svc.config, &task).await;
        assert!(matches!(completion, Completion::Scan(_)));
        let record = ConnectorResult {
            verified: &checked,
            svc: &svc,
            attempt: &attempt,
            reply: &completion,
        };
        store
            .register_result(&worker, &f, &record)
            .await
            .expect("register");
        store
            .register_result(&worker, &f, &record)
            .await
            .expect("lost commit acknowledgement");
        assert_eq!(mock.0.load(Ordering::SeqCst), 0);
        let scan = async {
            store.connector_tick(&worker, &f, &svc, &stop).await?;
            store.connector_tick(&worker, &f, &svc, &stop).await
        };
        let webhook = async || {
            let mut tx = store.write(&hook, &f).await?;
            assert_eq!(
                tx.github_hook(&svc, &h).await?,
                HookAnswer::Reply(Ok(monitor::accepted("")))
            );
            tx.commit().await
        };
        let (x, y) = tokio::join!(scan, webhook());
        x.expect("scan");
        y.expect("hook");
        webhook().await.expect("replay");
        // Ordinary PR opened buffers in the 5-second auto-event window and deduplicates hook/poll;
        // once the window matures, a single task is delivered.
        assert_eq!(mock.0.load(Ordering::SeqCst), 0);
        // The new lease owns even simulated timer updates after takeover.
        let mut clock = store.write(&worker, &f).await.expect("timer transaction");
        let matured = sqlx::query("UPDATE app.auto_event_batches SET due_at=0 WHERE wid=$1 AND status='pending'")
            .bind(db.wid)
            .execute(clock.connection())
            .await
            .expect("mature window");
        assert_eq!(matured.rows_affected(), 1);
        clock.commit().await.expect("publish timer");
        store
            .connector_tick(&worker, &f, &svc, &stop)
            .await
            .expect("flush matured auto-event batch");
        assert_eq!(mock.0.load(Ordering::SeqCst), 1);
        let mut tx = store.read(&ctx).await.expect("history snapshot");
        let rows = tx
            .monitor_history(get(&c, "id").expect("connector"), mid)
            .await
            .expect("history");
        assert_eq!(rows.len(), 3);
        // Both fingerprints must survive a switch back to the legacy sender.
        for repo in ["org/repo", "Org/Repo"] {
            let fingerprint = sha(&format!("pr_opened|{repo}|4"));
            assert!(sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.personal_connector_deliveries WHERE wid=$1 AND monitor_id=$2 AND fingerprint=$3)")
                .bind(db.wid).bind(mid).bind(fingerprint).fetch_one(tx.connection()).await.expect("legacy row"));
        }
        assert!(tx.monitor_history("different", mid).await.is_err());
        assert!(tx.monitor_history("different", "missing").await.is_err());
        drop(tx);
        // No delivery id: Node hashes the UTF-8 replacement characters, not "".
        for tail in *b"ab" {
            let mut raw = br#"{"repository":{"full_name":"org/repo"},"data":""#.to_vec();
            raw.extend([0xff, tail, b'"', b'}']);
            let sig = monitor::fixture_signature(get(&m, "webhookSecret").expect("key"), &raw);
            let mut tx = store.write(&hook, &f).await.expect("ping");
            let ping = Hook {
                delivery: "",
                event: "ping",
                signature: &sig,
                raw: &raw,
                ..h
            };
            assert_eq!(
                tx.github_hook(&svc, &ping).await.expect("ping"),
                HookAnswer::Reply(Ok(monitor::accepted("")))
            );
            let fingerprint = format!("webhook:{}", sha(&String::from_utf8_lossy(&raw)));
            assert!(sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.personal_connector_deliveries WHERE wid=$1 AND monitor_id=$2 AND fingerprint=$3)")
                .bind(db.wid).bind(mid).bind(fingerprint).fetch_one(tx.connection()).await.expect("hashed lossy UTF8"));
            tx.commit().await.expect("receipt");
        }

        let mut tx = store.write(&ctx, &f).await.expect("delete");
        tx.connector_command(&svc, "delete", &c)
            .await
            .expect("delete");
        tx.commit().await.expect("save");
        let mut tx = store.write(&hook, &f).await.expect("tx");
        assert_eq!(
            tx.github_hook(&svc, &h).await.expect("unknown"),
            HookAnswer::Reply(Err("unknown monitor"))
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
            }
            tx.commit().await.expect("saved");
            if matches!(mode, "expires" | "wrong_session") {
                assert!(
                    store
                        .read(&ctx)
                        .await
                        .expect("read")
                        .connector_status(&svc, &start)
                        .await
                        .is_err()
                );
            }
            let mut approved = store
                .read(&cb)
                .await
                .expect("snapshot")
                .connector_callback_session("gmail", &query)
                .await
                .expect("projection");
            approved.recheck(&cb, svc.port).await.expect("callback");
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
            let checked = verify_work(&store, &worker, &svc, &a).await;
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

#[test]
fn canonical_request_hash_survives_key_order() {
    assert_eq!(
        work::request_hash(&json!({"a":1,"b":{"k":3,"l":2}})),
        work::request_hash(&json!({"b":{"l":2,"k":3},"a":1}))
    );
}
#[tokio::test]
async fn read_only_checks_while_locked_and_damaged_credential_removal() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid, Principal::User("local-owner".into())).await;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.personal_connectors(wid,id,provider,name,url,transport,credential,created_at,error) VALUES
            (app.current_wid(),'gh','github','GitHub','https://api.github.com','http','damaged',1,'GitHub 授权已失效，请重新连接'),
            (app.current_wid(),'mail','gmail','Gmail','https://gmail.googleapis.com/','http','damaged',2,'bad SDK secret'),
            (app.current_wid(),'custom','mcp','Custom','https://service.example/','http',NULL,3,NULL)").await;
        let mock = Mock(AtomicUsize::new(0));
        let svc = Services {
            port: &mock,
            config: &config(),
            key: &VaultKey::from_root(&[2; 32], None).expect("key"),
        };
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        let mut read = store.read(&ctx).await.expect("snapshot");
        for id in ["gh", "mail", "custom"] {
            assert_eq!(
                read.connector_needs_dns(&json!({"id":id,"url":""}))
                    .await
                    .expect("preflight"),
                id == "custom"
            );
        }
        let connectors = read.connectors().await.expect("connectors");
        assert_eq!(connectors[0]["error"], "GitHub 授权已失效，请重新连接");
        assert_eq!(connectors[1]["error"], "连接失败，请稍后重试");
        assert!(read.connector_monitors(&svc).await.is_ok());
        let Answer::Done(v) = tx
            .connector_command(&svc, "delete", &json!({"id":"gh","version":1}))
            .await
            .expect("delete")
        else {
            panic!("revoke damaged credential")
        };
        assert!(v["warning"].is_string());
        assert!(tx.connector("gh").await.is_err());
    }
    isolated(scenario).await
}

#[tokio::test]
async fn cleanup_plan_is_bounded_and_preserves_unknown() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid, Principal::Job(TICK.into())).await;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.personal_connectors(wid,id,provider,name,url,transport,created_at) VALUES
            (app.current_wid(),'g','github','GitHub','https://api.github.com','http',1);
            INSERT INTO app.personal_connector_monitors(wid,id,connector_id,bot_id,name,created_at)
            VALUES(app.current_wid(),'m','g','b','Test',1);
            INSERT INTO app.connector_work(wid,id,operation,provider,target,request_hash,created_at,result)
            VALUES(app.current_wid(),'lost','refresh','gmail','connector','hash',0,'{\"unknown\":true}')").await;
        for start in (1..=10000).step_by(500) {
            db.seed(&store,&ctx,&f,&format!("INSERT INTO app.connector_work(wid,id,operation,provider,target,request_hash,created_at,result)
                SELECT app.current_wid(),i::text,'scan','github','m','hash',i,'{{}}'::jsonb FROM generate_series({start},{end}) AS i;
                INSERT INTO app.connector_matches(wid,monitor_id,identity,fingerprint,via_hook,seen_at)
                SELECT app.current_wid(),'m',i::text,i::text,false,i FROM generate_series({start},{end}) AS i;
                INSERT INTO app.personal_connector_deliveries(wid,monitor_id,fingerprint,kind,summary,delivered_at)
                SELECT app.current_wid(),'m',i::text,'mention','summary',i FROM generate_series({start},{end}) AS i;",end=start+499)).await;
            store.renew(&ctx, &f).await.expect("keep fixture lease");
        }
        for table in [
            "connector_work",
            "connector_matches",
            "personal_connector_deliveries",
        ] {
            sqlx::query(&format!("ANALYZE app.{table}"))
                .execute(&db.admin)
                .await
                .expect("stats");
        }
        for ((sql, _), index) in monitors::CLEANUP.into_iter().zip([
            "connector_delivery_age",
            "connector_match_age",
            "connector_finished",
        ]) {
            let mut tx = store.write(&ctx, &f).await.expect("tx");
            let plan: Vec<String> = sqlx::query_scalar(&format!("EXPLAIN (COSTS OFF) {sql}"))
                .bind(db.wid)
                .bind(10001_i64)
                .fetch_all(tx.connection())
                .await
                .expect("plan");
            let plan = plan.join("\n");
            println!("{plan}");
            assert!(plan.contains(index) && plan.contains("Limit"), "{plan}");
            let rows = sqlx::query(sql)
                .bind(db.wid)
                .bind(10001_i64)
                .execute(tx.connection())
                .await
                .expect("delete");
            assert_eq!(rows.rows_affected(), 500);
            tx.commit().await.expect("commit");
        }
        let mut read = store.read(&ctx).await.expect("snapshot");
        let unknown:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.connector_work WHERE wid=$1 AND id='lost' AND result->>'unknown'='true')")
            .bind(db.wid).fetch_one(read.connection()).await.expect("unknown");
        assert!(unknown);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn corrupt_device_poll_isolated_and_busy_before_send_is_retryable() {
    async fn scenario(db: Database) {
        let worker = context(db.wid, Principal::Job(WORK.into())).await;
        let store = db.store().await;
        let f = worker.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &worker, &f, SEED).await;
        let mock = Mock(AtomicUsize::new(0));
        let svc = Services {
            port: &mock,
            config: &config(),
            key: &VaultKey::from_root(&[3; 32], None).expect("key"),
        };
        let device = svc
            .key
            .encrypt_json(&json!({"deviceCode":"fixture"}))
            .expect("device");
        let mut tx = store.write(&worker, &f).await.expect("tx");
        sqlx::query("INSERT INTO app.connector_oauth(wid,id,session_id,session_version,provider,redirect,expires_at,status,device,poll_after,interval_ms)
            VALUES($1,'bad','owner',1,'github','',9999999999999,'pending','corrupt',0,5000),
            ($1,'good','owner',1,'github','',9999999999999,'pending',$2,1,5000)")
            .bind(db.wid).bind(&device).execute(tx.connection()).await.expect("seed");
        tx.commit().await.expect("seed");
        store
            .connector_tick(&worker, &f, &svc, &Default::default())
            .await
            .expect("one bad item");
        let mut tx = store.write(&worker, &f).await.expect("inspect");
        let states: Vec<String> =
            sqlx::query_scalar("SELECT status FROM app.connector_oauth WHERE wid=$1 ORDER BY id")
                .bind(db.wid)
                .fetch_all(tx.connection())
                .await
                .expect("states");
        assert_eq!(states, ["error", "exchanging"]);
        let a = tx.claim_due(WORK, 1).await.expect("claim").remove(0);
        tx.commit().await.expect("commit");
        let checked = verify_work(&store, &worker, &svc, &a).await;
        let mut tx = store.write(&worker, &f).await.expect("start");
        assert!(
            tx.start_connector(&svc, &checked, &a)
                .await
                .expect("start")
                .is_some()
        );
        tx.commit().await.expect("sending");
        let mut tx = store.write(&worker, &f).await.expect("tx");
        tx.settle_connector(&svc, &checked, &a, Completion::Busy)
            .await
            .expect("safe retry");
        assert!(matches!(
            tx.effect_state(&a.key).await,
            Ok(Some(crate::events::EffectState::Ready))
        ));
        let pending:bool=sqlx::query_scalar("SELECT result IS NULL AND material IS NOT NULL FROM app.connector_work WHERE wid=$1 AND id=$2")
            .bind(db.wid).bind(&a.payload_ref).fetch_one(tx.connection()).await.expect("pending");
        assert!(pending);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn github_rotating_refresh_unknown_requests_reconnect_without_clearing_credentials() {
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
            key: &VaultKey::from_root(&[8; 32], None).expect("key"),
        };
        let mut tx = store.write(&ctx, &f).await.expect("create");
        let Answer::Done(item)=tx.connector_command(&svc,"save",&json!({"provider":"github","token":json!({"accessToken":"old","refreshToken":"rotating","expiresAt":0}).to_string()})).await.expect("save") else{panic!("save")};
        let id = get(&item, "id").expect("id");
        let stamp_before = stamp(&tx.connector(id).await.expect("before"));
        tx.commit().await.expect("commit");
        for mode in ["session_changed", "expired", "direct", "restart"] {
            let mut tx = store.write(&ctx, &f).await.expect("queue");
            let Answer::Refresh(ticket) = tx
                .connector_command(&svc, "test", &item)
                .await
                .expect("test")
            else {
                panic!("refresh")
            };
            let a = tx.claim_due(WORK, 1).await.expect("claim").remove(0);
            tx.commit().await.expect("claim");
            let checked = verify_work(&store, &worker, &svc, &a).await;
            let mut tx = store.write(&worker, &f).await.expect("sender");
            assert!(
                tx.start_connector(&svc, &checked, &a)
                    .await
                    .expect("send")
                    .is_some()
            );
            tx.commit().await.expect("sent");
            let mut tx = store.write(&worker, &f).await.expect("settle");
            // A sending attempt can never go through the preflight deferral.
            assert!(matches!(
                tx.defer_unsent_connector(&a).await,
                Err(CoreError::StaleFence)
            ));
            if mode == "restart" {
                tx.finish(&a, Outcome::Unknown).await.expect("lost");
                tx.commit().await.expect("lost");
                store
                    .connector_tick(&worker, &f, &svc, &Default::default())
                    .await
                    .expect("recover");
                tx = store.write(&worker, &f).await.expect("inspect");
            } else {
                if matches!(mode, "session_changed" | "expired") {
                    let changed = sqlx::query(
                        "UPDATE app.connector_work SET
                            session_version=CASE WHEN $3 THEN 2 ELSE session_version END,
                            created_at=CASE WHEN $3 THEN created_at ELSE created_at-121000 END
                         WHERE wid=$1 AND id=$2 AND session_id='owner' AND session_version=1",
                    )
                    .bind(db.wid)
                    .bind(&ticket)
                    .bind(mode == "session_changed")
                    .execute(tx.connection())
                    .await
                    .expect("invalidate");
                    assert_eq!(changed.rows_affected(), 1);
                }
                tx.settle_connector(&svc, &checked, &a, Completion::Unknown)
                    .await
                    .expect("unknown");
            }
            let receipt: (String, Value, bool) = sqlx::query_as(
                "SELECT o.state::text, w.result, w.material IS NULL FROM app.outbox o
                 JOIN app.connector_work w ON w.wid=o.wid AND w.id=o.payload_ref
                 WHERE o.wid=$1 AND w.id=$2 AND o.kind=$3",
            )
            .bind(db.wid)
            .bind(&ticket)
            .bind(WORK)
            .fetch_one(tx.connection())
            .await
            .expect("receipt");
            assert_eq!(
                receipt,
                ("unknown".into(), json!({"unknown":true}), true),
                "{mode}"
            );
            let current = tx.connector(id).await.expect("retained");
            assert_eq!(current["error"], GH_REFRESH_UNKNOWN);
            assert_eq!(stamp(&current), stamp_before);
            tx.commit().await.expect("commit");
            let mut read = store.read(&ctx).await.expect("read");
            assert_eq!(
                read.connector_result(&ticket).await,
                Err(invalid(GH_REFRESH_UNKNOWN))
            );
        }
        let mut tx = store.write(&ctx, &f).await.expect("retry");
        let Answer::Refresh(ticket) = tx
            .connector_command(&svc, "test", &item)
            .await
            .expect("explicit retry")
        else {
            panic!("missing refresh")
        };
        let a = tx.claim_due(WORK, 1).await.expect("claim").remove(0);
        tx.commit().await.expect("commit");
        let checked = verify_work(&store, &worker, &svc, &a).await;
        let mut tx = store.write(&worker, &f).await.expect("send");
        tx.start_connector(&svc, &checked, &a)
            .await
            .expect("dispatch")
            .expect("live");
        tx.commit().await.expect("sent");
        store
            .register_result(
                &worker,
                &f,
                &ConnectorResult {
                    verified: &checked,
                    svc: &svc,
                    attempt: &a,
                    reply: &Completion::Denied,
                },
            )
            .await
            .expect("rejected");
        let mut read = store.read(&ctx).await.expect("read");
        assert_eq!(read.connector_result(&ticket).await, Err(invalid(GH_AUTH)));
        let list = read.connectors().await.expect("list");
        assert_eq!(list[0]["error"], GH_AUTH);
        assert_eq!(list[0]["hasToken"], false);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn locked_oauth_expiry_does_not_hold_other_sessions() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid, Principal::Job(TICK.into())).await;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.connector_oauth(wid,id,session_id,session_version,provider,state_hash,redirect,expires_at,status)
            SELECT app.current_wid(),n::text,'owner',1,'github',repeat(n::text,64),'local',1,'cancelled' FROM generate_series(1,2)n").await;
        let mock = Mock(AtomicUsize::new(0));
        let svc = Services {
            port: &mock,
            config: &config(),
            key: &VaultKey::from_root(&[3; 32], None).expect("key"),
        };
        let stop = tokio_util::sync::CancellationToken::new();
        let mut holder = db.admin.begin().await.expect("holder");
        sqlx::query("SELECT FROM app.connector_oauth WHERE wid=$1 AND id='1' FOR UPDATE")
            .bind(db.wid)
            .fetch_one(&mut *holder)
            .await
            .expect("locked");
        let (batch, delay) = store
            .connector_tick(&ctx, &f, &svc, &stop)
            .await
            .expect("expiry");
        assert_eq!(delay, 1);
        assert!(matches!(batch, WorkflowBatch::Deferred(_)));
        let ids: Vec<String> =
            sqlx::query_scalar("SELECT id FROM app.connector_oauth WHERE wid=$1")
                .bind(db.wid)
                .fetch_all(&db.admin)
                .await
                .expect("rows");
        assert_eq!(ids, ["1"]);
        holder.rollback().await.expect("unlock");
        let (batch, _) = store
            .connector_tick(&ctx, &f, &svc, &stop)
            .await
            .expect("retry");
        assert_eq!(batch, WorkflowBatch::Complete);
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.connector_oauth WHERE wid=$1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .expect("expired");
        assert_eq!(count, 0);
    }
    isolated(scenario).await;
}

impl crate::domains::identity::ConnectorEvents for Mock {
    fn deliver<'a>(&'a self, tx: &'a mut PgWrite, d: Delivery<'a>) -> Pending<'a, Option<String>> {
        Runtime::deliver(self, tx, d)
    }
    fn audit<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        event: &'static str,
        id: &'a str,
    ) -> Pending<'a, ()> {
        Runtime::audit(self, tx, event, id)
    }
    fn finance_test<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        id: &'a str,
        version: i64,
    ) -> Pending<'a, Value> {
        Runtime::finance_test(self, tx, id, version)
    }
}

#[tokio::test]
async fn identity_link_checks_both_transactions_and_locks_only_while_writing() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid, Principal::User("local-owner".into())).await;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active');
            INSERT INTO app.user_sessions VALUES(app.current_wid(),'owner','personal','local-owner','native-v1',9007199254740991,NULL,1)").await;
        let link = crate::domains::identity::ConnectorLinks {
            events: Mock(AtomicUsize::new(0)),
            auth: std::sync::Arc::new(Mock(AtomicUsize::new(0))),
        };
        let port: &Port = &link;
        let mut read = store.read(&ctx).await.expect("read");
        assert!(port.session(&mut read, "owner", 1).await.expect("valid"));
        assert!(
            !port
                .session(&mut read, "owner", 2)
                .await
                .expect("wrong version")
        );
        let mut write = store.write(&ctx, &f).await.expect("write");
        assert!(port.session(&mut write, "owner", 1).await.expect("valid"));
        let mut revoke = store.write(&ctx, &f).await.expect("revoke");
        let update = "UPDATE app.user_sessions SET revoked_at=1 WHERE wid=$1 AND id='owner'";
        assert_eq!(
            sqlx::query(update)
                .bind(db.wid)
                .execute(revoke.connection())
                .await
                .map_err(db_error)
                .err(),
            Some(CoreError::Busy)
        );
        drop(revoke);
        write.commit().await.expect("unlock");

        // Rotate the very same session while the old read snapshot is open.
        let mut rotate = store.write(&ctx, &f).await.expect("rotate");
        let next = core_domain::domains::identity::Facts {
            session: "owner".into(),
            version: 2,
            expires: 9007199254740991,
            revoked: None,
            name: None,
            machine: None,
            internal: false,
        };
        assert!(
            rotate
                .project_session(&next)
                .await
                .expect("project next version")
        );
        rotate.commit().await.expect("rotated");
        drop(read);

        let mut read = store.read(&ctx).await.expect("rotated snapshot");
        let mut write = store.write(&ctx, &f).await.expect("rotated write");
        for (version, expected) in [(1, false), (2, true)] {
            assert_eq!(
                port.session(&mut read, "owner", version).await,
                Ok(expected)
            );
            assert_eq!(
                port.session(&mut write, "owner", version).await,
                Ok(expected)
            );
        }
        write.commit().await.expect("unlock");
        let mut revoke = store.write(&ctx, &f).await.expect("revoke");
        sqlx::query(update)
            .bind(db.wid)
            .execute(revoke.connection())
            .await
            .expect("snapshot does not lock");
        revoke.commit().await.expect("revoked");
        drop(read);
        let mut read = store.read(&ctx).await.expect("new snapshot");
        assert!(!port.session(&mut read, "owner", 2).await.expect("revoked"));
        let mut write = store.write(&ctx, &f).await.expect("new write");
        assert!(!port.session(&mut write, "owner", 2).await.expect("revoked"));
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn two_github_scans_share_one_refresh_on_expiry_and_on_first_unauthorized() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid, Principal::Job(WORK.into())).await;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, SEED).await;
        let mock = Mock(AtomicUsize::new(0));
        let svc = Services {
            port: &mock,
            config: &config(),
            key: &VaultKey::from_root(&[2; 32], None).expect("key"),
        };
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.personal_connectors(wid,id,provider,name,url,transport,created_at)
             VALUES(app.current_wid(),'g','github','GitHub','https://api.github.com','http',1);
            INSERT INTO app.personal_connector_monitors(wid,id,connector_id,bot_id,name,created_at)
             SELECT app.current_wid(),'m'||i,'g','b','Test',1 FROM generate_series(1,2)i",
        )
        .await;
        let tick = async || {
            store
                .connector_tick(&ctx, &f, &svc, &Default::default())
                .await
                .expect("schedule");
            let mut tx = store.write(&ctx, &f).await.expect("tick");
            let due = tx.claim_due(WORK, 8).await.expect("due");
            tx.commit().await.expect("claim");
            due
        };
        let start = async |a: &Attempt| {
            let checked = verify_work(&store, &ctx, &svc, a).await;
            let mut tx = store.write(&ctx, &f).await.expect("send");
            let task = tx
                .start_connector(&svc, &checked, a)
                .await
                .expect("dispatch")
                .expect("live");
            tx.commit().await.expect("sent");
            task
        };
        for expired in [true, false] {
            let mut tx = store.write(&ctx, &f).await.expect("setup");
            let now = tx.connector_now().await.expect("lock");
            let credential=svc.key.encrypt_json(&json!({"accessToken":"old","refreshToken":"rotation","expiresAt":if expired{now-1}else{now+28800000}})).expect("key");
            sqlx::query("UPDATE app.personal_connectors SET credential=$2 WHERE wid=$1")
                .bind(db.wid)
                .bind(credential)
                .execute(tx.connection())
                .await
                .expect("credential");
            sqlx::query("UPDATE app.personal_connector_monitors SET last_run_at=NULL WHERE wid=$1")
                .bind(db.wid)
                .execute(tx.connection())
                .await
                .expect("due");
            tx.commit().await.expect("ready");
            if !expired {
                let attempts = tick().await;
                assert_eq!(attempts.len(), 2);
                for a in &attempts {
                    assert_eq!(start(a).await.operation, "scan");
                }
                let deny = async |a: &Attempt| {
                    store
                        .register_result(
                            &ctx,
                            &f,
                            &ConnectorResult {
                                verified: &verify_work(&store, &ctx, &svc, a).await,
                                svc: &svc,
                                attempt: a,
                                reply: &Completion::Denied,
                            },
                        )
                        .await
                };
                let (a, b) = tokio::join!(deny(&attempts[0]), deny(&attempts[1]));
                a.expect("first 401");
                b.expect("second 401");
            }
            let refresh = tick().await;
            assert_eq!(refresh.len(), 1);
            assert_eq!(start(&refresh[0]).await.operation, "refresh");
            assert!(tick().await.is_empty());
            let new = Completion::Value(
                json!({"credential":{"accessToken":"rotated","refreshToken":"rotation2","expiresAt":now+28800000}}),
            );
            store
                .register_result(
                    &ctx,
                    &f,
                    &ConnectorResult {
                        verified: &verify_work(&store, &ctx, &svc, &refresh[0]).await,
                        svc: &svc,
                        attempt: &refresh[0],
                        reply: &new,
                    },
                )
                .await
                .expect("refresh");
            let scans = tick().await;
            assert_eq!(scans.len(), 2);
            for a in &scans {
                let t = start(a).await;
                assert_eq!(t.operation, "scan");
                assert_eq!(t.args["credential"]["accessToken"], "rotated");
                assert_eq!(t.args["refreshed"], true);
            }
            for a in &scans {
                let answer = if expired {
                    Completion::Scan(monitor::Scan {
                        events: vec![],
                        state: json!({}),
                        clear: vec![],
                        login: "fixture".into(),
                    })
                } else {
                    Completion::Denied
                };
                store
                    .register_result(
                        &ctx,
                        &f,
                        &ConnectorResult {
                            verified: &verify_work(&store, &ctx, &svc, a).await,
                            svc: &svc,
                            attempt: a,
                            reply: &answer,
                        },
                    )
                    .await
                    .expect("after refresh");
            }
            assert!(tick().await.is_empty());
            let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.personal_connector_monitors WHERE wid=$1 AND last_run_at IS NOT NULL")
              .bind(db.wid).fetch_one(&db.admin).await.expect("admission");
            if expired {
                assert_eq!(count, 2);
            } else {
                let cleared:bool=sqlx::query_scalar("SELECT credential IS NULL AND error=$2 FROM app.personal_connectors WHERE wid=$1 AND id='g'")
                    .bind(db.wid).bind(GH_AUTH).fetch_one(&db.admin).await.expect("denied");
                assert!(cleared);
            }
        }
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn single_locked_unknown_result_requests_a_short_retry() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid, Principal::Job(TICK.into())).await;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store, &ctx, &f, "INSERT INTO app.connector_work(wid,id,operation,provider,target,request_hash,created_at)
            VALUES(app.current_wid(),'lost','test','github','g','fixture',1);
            INSERT INTO app.outbox(wid,effect_key,kind,payload_ref,state,due_at,claim_epoch,attempt_id,attempts)
            VALUES(app.current_wid(),'lost','connectors.work','lost','unknown',clock_timestamp(),1,gen_random_uuid(),1)").await;
        let mock = Mock(AtomicUsize::new(0));
        let svc = Services {
            port: &mock,
            config: &config(),
            key: &VaultKey::from_root(&[2; 32], None).expect("key"),
        };
        let mut block = db.admin.begin().await.expect("hold");
        sqlx::query("SELECT FROM app.connector_work WHERE wid=$1 AND id='lost' FOR UPDATE")
            .bind(db.wid)
            .fetch_one(&mut *block)
            .await
            .expect("locked");
        let stop = tokio_util::sync::CancellationToken::new();
        let (batch, _) = store
            .connector_tick(&ctx, &f, &svc, &stop)
            .await
            .expect("blocked");
        assert_eq!(
            batch,
            WorkflowBatch::Deferred(std::time::Duration::from_millis(250))
        );
        block.rollback().await.expect("unlock");
        let (batch, _) = store
            .connector_tick(&ctx, &f, &svc, &stop)
            .await
            .expect("retry");
        assert_eq!(batch, WorkflowBatch::Complete);
        let state: Value =
            sqlx::query_scalar("SELECT result FROM app.connector_work WHERE wid=$1 AND id='lost'")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .expect("result");
        assert_eq!(state, json!({"unknown":true}));
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn locked_unknown_work_does_not_starve_later_scans() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid, Principal::Job(TICK.into())).await;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.connector_oauth(wid,id,session_id,session_version,provider,redirect,expires_at,status)
            SELECT app.current_wid(),n::text,'owner',1,'github','local',1,'cancelled' FROM generate_series(1,3)n;
            INSERT INTO app.connector_work(wid,id,operation,provider,target,request_hash,created_at)
              VALUES(app.current_wid(),'lost','test','github','g','fixture',1);
            INSERT INTO app.outbox(wid,effect_key,kind,payload_ref,state,due_at,claim_epoch,attempt_id,attempts)
              VALUES(app.current_wid(),'lost','connectors.work','lost','unknown',clock_timestamp(),1,gen_random_uuid(),1);
            INSERT INTO app.personal_connectors(wid,id,provider,name,url,transport,created_at)
              VALUES(app.current_wid(),'g','github','GitHub','https://api.github.com','http',1);
            INSERT INTO app.personal_connector_monitors(wid,id,connector_id,bot_id,name,created_at)
              VALUES(app.current_wid(),'m','g','b','fixture',1)").await;
        let mock = Mock(AtomicUsize::new(0));
        let svc = Services {
            port: &mock,
            config: &config(),
            key: &VaultKey::from_root(&[2; 32], None).expect("key"),
        };
        let mut tx = store.write(&ctx, &f).await.expect("fixture");
        sqlx::query("UPDATE app.personal_connectors SET credential=$2 WHERE wid=$1")
            .bind(db.wid)
            .bind(
                svc.key
                    .encrypt_json(&json!({"accessToken":"fixture"}))
                    .expect("key"),
            )
            .execute(tx.connection())
            .await
            .expect("set");
        tx.commit().await.expect("configured");
        let stop = tokio_util::sync::CancellationToken::new();
        let mut block = db.admin.begin().await.expect("hold");
        for sql in [
            "SELECT FROM app.connector_oauth WHERE wid=$1 FOR UPDATE",
            "SELECT FROM app.connector_work WHERE wid=$1 FOR UPDATE",
        ] {
            sqlx::query(sql)
                .bind(db.wid)
                .fetch_all(&mut *block)
                .await
                .expect("locked");
        }
        let device = svc
            .key
            .encrypt_json(&json!({"deviceCode":"fixture"}))
            .expect("device");
        for (index, delay) in [250, 500, 1000, 2000].into_iter().enumerate() {
            // Keep the same three expiry rows and the lost result locked.
            // Each pass must still reach later steps, including the very
            // first pass that consumes the entire three-error budget.
            db.seed(&store,&ctx,&f,&format!("INSERT INTO app.personal_connector_monitors(wid,id,connector_id,bot_id,name,created_at)
                  VALUES(app.current_wid(),'m{index}','g','b','fixture',1);
                INSERT INTO app.personal_connector_deliveries(wid,monitor_id,fingerprint,kind,summary,delivered_at)
                  VALUES(app.current_wid(),'m','old{index}','mention','fixture',1);
                INSERT INTO app.connector_matches(wid,monitor_id,identity,fingerprint,via_hook,seen_at)
                  VALUES(app.current_wid(),'m','old{index}','old{index}',false,1);
                INSERT INTO app.connector_work(wid,id,operation,provider,target,request_hash,created_at,result)
                  VALUES(app.current_wid(),'old{index}','test','github','g','fixture',1,'{{}}');
                INSERT INTO app.connector_work(wid,id,operation,provider,target,request_hash,created_at,result)
                  VALUES(app.current_wid(),'abandoned{index}','exchange','github','missing{index}','fixture',1,jsonb_build_object('unknown',true));
                INSERT INTO app.connector_work(wid,id,operation,provider,target,request_hash,created_at,pending_scan)
                  VALUES(app.current_wid(),'stale{index}','scan','github','missing{index}','fixture',1,'stale');
                INSERT INTO app.connector_oauth(wid,id,session_id,session_version,provider,redirect,expires_at,status,device,poll_after,interval_ms)
                  VALUES(app.current_wid(),'poll{index}','owner',1,'github','local',9007199254740991,'pending','{device}',1,5000);
                INSERT INTO app.connector_oauth(wid,id,session_id,session_version,provider,redirect,expires_at,status)
                  VALUES(app.current_wid(),'auth{index}','owner',1,'github','local',9007199254740991,'exchanging');
                INSERT INTO app.connector_work(wid,id,operation,provider,target,request_hash,created_at)
                  VALUES(app.current_wid(),'exchange{index}','exchange','github','auth{index}','fixture',2);
                INSERT INTO app.outbox(wid,effect_key,kind,payload_ref,state,due_at,claim_epoch,attempt_id,attempts)
                  VALUES(app.current_wid(),'exchange{index}','connectors.work','exchange{index}','unknown',clock_timestamp(),1,gen_random_uuid(),1);")).await;
            let (batch, _) = store
                .connector_tick(&ctx, &f, &svc, &stop)
                .await
                .expect("tick");
            assert_eq!(
                batch,
                WorkflowBatch::Deferred(std::time::Duration::from_millis(delay))
            );
            let progress:bool=sqlx::query_scalar("SELECT
                EXISTS(SELECT FROM app.connector_work WHERE wid=$1 AND operation='scan' AND target=$2)
                AND EXISTS(SELECT FROM app.connector_oauth WHERE wid=$1 AND id=$3 AND status='error')
                AND NOT EXISTS(SELECT FROM app.personal_connector_deliveries WHERE wid=$1)
                AND NOT EXISTS(SELECT FROM app.connector_matches WHERE wid=$1)
                AND EXISTS(SELECT FROM app.connector_work WHERE wid=$1 AND operation='device_poll' AND target=$4)
                AND NOT EXISTS(SELECT FROM app.connector_work WHERE wid=$1 AND (id LIKE 'old%' OR id LIKE 'abandoned%' OR id LIKE 'stale%'))
                AND (SELECT count(*) FROM app.connector_oauth WHERE wid=$1 AND status='cancelled')=3")
                .bind(db.wid).bind(format!("m{index}")).bind(format!("auth{index}")).bind(format!("poll{index}")).fetch_one(&db.admin).await.expect("progress");
            assert!(progress, "later steps stalled on tick {index}");
            let first: i64 = sqlx::query_scalar("SELECT position::bigint FROM app.workflow_page WHERE wid=$1 AND lane='connectors.rotation'")
                .bind(db.wid).fetch_one(&db.admin).await.expect("rotation");
            assert_eq!(first, index as i64);
        }
        block.rollback().await.expect("release");
        let (batch, _) = store
            .connector_tick(&ctx, &f, &svc, &stop)
            .await
            .expect("settle");
        assert_eq!(batch, WorkflowBatch::Complete);
        let state: Value =
            sqlx::query_scalar("SELECT result FROM app.connector_work WHERE wid=$1 AND id='lost'")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .expect("result");
        assert_eq!(state, json!({"unknown":true}));
        let pending: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.connector_oauth WHERE wid=$1 AND status='cancelled')
            OR EXISTS(SELECT FROM app.workflow_page WHERE wid=$1 AND lane LIKE '%connectors.%' AND lane <> 'connectors.rotation')",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .expect("caught up");
        assert!(!pending);
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn maintenance_lanes_rotate_across_restarts_and_wrap() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid, Principal::Job(TICK.into())).await;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, SEED).await;
        let mock = Mock(AtomicUsize::new(0));
        let svc = Services {
            port: &mock,
            config: &config(),
            key: &VaultKey::from_root(&[2; 32], None).expect("key"),
        };
        let stop = tokio_util::sync::CancellationToken::new();
        let head = "SELECT cursor_value FROM app.sync_head WHERE wid=$1";
        let before: i64 = sqlx::query_scalar(head)
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .expect("before");
        let mut store = store;
        let mut f = f;
        for expected in (0..8i64).cycle().take(17) {
            if expected == 4 {
                sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE wid=$1")
                    .bind(db.wid).execute(&db.admin).await.expect("expire old writer");
                store = db.fresh_store().await;
                f = ctx.claim(&store, &call()).await.expect("takeover");
            }
            let (batch, _) = store
                .connector_tick(&ctx, &f, &svc, &stop)
                .await
                .expect("tick");
            assert_eq!(batch, WorkflowBatch::Complete);
            let start:i64=sqlx::query_scalar("SELECT position::bigint FROM app.workflow_page WHERE wid=$1 AND lane='connectors.rotation'")
              .bind(db.wid).fetch_one(&db.admin).await.expect("start");
            assert_eq!(start, expected);
        }
        let cursor: i64 = sqlx::query_scalar(head)
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .expect("sync head");
        assert_eq!(cursor, before);
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn failing_expiry_cannot_rollback_rotation_or_starve_any_cleanup() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid, Principal::Job(TICK.into())).await;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store, &ctx, &f, "
            INSERT INTO app.personal_connectors(wid,id,provider,name,url,transport,created_at)
              VALUES(app.current_wid(),'g','github','GitHub','https://api.github.com','http',1);
            INSERT INTO app.personal_connector_monitors(wid,id,connector_id,bot_id,name,enabled,created_at)
              VALUES(app.current_wid(),'m','g','b','fixture',0,1);
            INSERT INTO app.personal_connector_deliveries(wid,monitor_id,fingerprint,kind,summary,delivered_at)
              VALUES(app.current_wid(),'m','old','mention','fixture',1);
            INSERT INTO app.connector_matches(wid,monitor_id,identity,fingerprint,via_hook,seen_at)
              VALUES(app.current_wid(),'m','old','old',false,1);
            INSERT INTO app.connector_work(wid,id,operation,provider,target,request_hash,created_at,result)
              VALUES(app.current_wid(),'old','test','github','g','fixture',1,'{}');").await;
        let svc = Services {
            port: &Mock(AtomicUsize::new(0)),
            config: &config(),
            key: &VaultKey::from_root(&[2; 32], None).expect("key"),
        };
        // Block the page query itself, outside the per-item savepoints.
        let mut block = db.admin.begin().await.expect("hold");
        sqlx::query("LOCK TABLE app.connector_oauth IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *block)
            .await
            .expect("lock expiry");
        for expected in 0..8i64 {
            let result = store
                .connector_tick(&ctx, &f, &svc, &Default::default())
                .await;
            assert!(
                matches!(result, Err(CoreError::Busy | CoreError::Timeout)),
                "{result:?}"
            );
            let (position, deliveries, matches, work): (i64, bool, bool, bool) = sqlx::query_as(
                "SELECT position::bigint,
                    EXISTS(SELECT FROM app.personal_connector_deliveries WHERE wid=$1),
                    EXISTS(SELECT FROM app.connector_matches WHERE wid=$1),
                    EXISTS(SELECT FROM app.connector_work WHERE wid=$1 AND id='old')
                 FROM app.workflow_page WHERE wid=$1 AND lane='connectors.rotation'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .expect("committed rotation");
            assert_eq!(position, expected);
            assert_eq!(
                (deliveries, matches, work),
                (expected < 5, expected < 6, expected < 7)
            );
        }
        block.rollback().await.expect("release");
        store
            .connector_tick(&ctx, &f, &svc, &Default::default())
            .await
            .expect("resume");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn github_auto_event_aggregation_merges_same_pr_isolates_others_and_handles_overflow_and_disable() {
    use core_domain::domains::auto_events::{AggregationPolicy, AutoEvent};
    use std::sync::Mutex;

    struct CaptureDeliver {
        deliveries: Mutex<Vec<(String, String, String)>>,
        next_task: AtomicUsize,
    }
    impl CaptureDeliver {
        fn new() -> Self {
            Self {
                deliveries: Mutex::new(Vec::new()),
                next_task: AtomicUsize::new(1),
            }
        }
    }
    impl<M: Send> SessionCheck<PgTx<M>> for CaptureDeliver {
        fn session<'a>(&'a self, _: &'a mut PgTx<M>, id: &'a str, v: i64) -> Pending<'a, bool> {
            Box::pin(async move { Ok(id == "owner" && v == 1) })
        }
    }
    impl Runtime<PgWrite, PgRead> for CaptureDeliver {
        fn active<'a>(
            &'a self,
            _: &'a core_domain::access::WorkspaceContext,
            id: &'a str,
            v: i64,
        ) -> Pending<'a, bool> {
            Box::pin(async move { Ok(id == "owner" && v == 1) })
        }
        fn route<'a>(&'a self, _: &'a mut PgWrite, _: RouteChange<'a>) -> Pending<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn deliver<'a>(&'a self, _: &'a mut PgWrite, d: Delivery<'a>) -> Pending<'a, Option<String>> {
            let n = self.next_task.fetch_add(1, Ordering::SeqCst);
            let task_id = format!("task-{n}");
            self.deliveries.lock().unwrap().push((
                d.source.to_owned(),
                d.title.to_owned(),
                d.content.to_owned(),
            ));
            Box::pin(async move { Ok(Some(task_id)) })
        }
        fn audit<'a>(&'a self, _: &'a mut PgWrite, _: &'static str, _: &'a str) -> Pending<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn finance_test<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: i64) -> Pending<'a, Value> {
            Box::pin(async { Err(CoreError::Forbidden) })
        }
    }

    async fn scenario(db: Database) {
        let user = context(db.wid, Principal::User("local-owner".into())).await;
        let worker = context(db.wid, Principal::Job(WORK.into())).await;
        let store = db.store().await;
        let f = user.claim(&store, &call()).await.expect("fence");
        db.seed(&store, &user, &f, SEED).await;
        let capture = CaptureDeliver::new();
        let cfg = config();
        let key = VaultKey::from_root(&[2; 32], None).expect("key");
        let svc = Services {
            config: &cfg,
            key: &key,
            port: &capture,
        };
        let stop = tokio_util::sync::CancellationToken::new();

        // Create GitHub connector + enabled task-delivery monitor.
        let mut tx = store.write(&user, &f).await.expect("tx");
        let Answer::Done(c) = tx
            .connector_command(
                &svc,
                "save",
                &json!({"provider":"github","name":"gh","token":"ghp_fixture_token_1234567890"}),
            )
            .await
            .expect("connector")
        else {
            panic!("connector")
        };
        let m = tx
            .monitor_command(
                &svc,
                "save",
                &json!({
                    "connectorId": c["id"],
                    "botId": "b",
                    "name": "repo-watch",
                    "repos": ["org/repo"],
                    "delivery": "task",
                    "ciMode": "all",
                    "enableWebhook": true
                }),
            )
            .await
            .expect("monitor");
        tx.commit().await.expect("commit setup");
        let mid = m["id"].as_str().expect("mid");
        let secret = m["webhookSecret"].as_str().expect("secret");
        let hook = context(db.wid, Principal::Callback(format!("github.hook:{mid}"))).await;

        let send_hook = |event: &'static str, delivery: &'static str, raw: &'static [u8]| {
            let store = store.clone();
            let hook = hook.clone();
            let f = f.clone();
            let svc = &svc;
            async move {
                let sig = monitor::fixture_signature(secret, raw);
                let h = Hook {
                    monitor: mid,
                    event,
                    delivery,
                    hook: Some(1),
                    signature: &sig,
                    form: false,
                    raw,
                };

                let mut tx = store.write(&hook, &f).await.expect("hook tx");
                assert_eq!(
                    tx.github_hook(svc, &h).await.expect("hook"),
                    HookAnswer::Reply(Ok(monitor::accepted("")))
                );
                tx.commit().await.expect("hook commit");
            }
        };

        // 1) PR #42 opened buffers in the 5s window (no task created yet).
        send_hook(
            "pull_request",
            "del-pr42-open",
            br#"{"action":"opened","repository":{"full_name":"org/repo"},"pull_request":{"number":42,"title":"Add feature","html_url":"https://github.com/org/repo/pull/42","user":{"login":"alice"},"head":{"ref":"feat"},"base":{"ref":"dev"}}}"#,
        )
        .await;
        assert_eq!(capture.deliveries.lock().unwrap().len(), 0);

        // 2) PR #43 opened goes into a separate pending batch (cross-PR isolation).
        send_hook(
            "pull_request",
            "del-pr43-open",
            br#"{"action":"opened","repository":{"full_name":"org/repo"},"pull_request":{"number":43,"title":"Other PR","html_url":"https://github.com/org/repo/pull/43","user":{"login":"bob"},"head":{"ref":"other"},"base":{"ref":"dev"}}}"#,
        )
        .await;
        assert_eq!(capture.deliveries.lock().unwrap().len(), 0);

        // 3) PR #42 closed arrives within the window -> immediately merges & flushes PR #42 ONLY!
        send_hook(
            "pull_request",
            "del-pr42-close",
            br#"{"action":"closed","repository":{"full_name":"org/repo"},"pull_request":{"number":42,"title":"Add feature","merged":false,"html_url":"https://github.com/org/repo/pull/42","user":{"login":"alice"},"head":{"ref":"feat"},"base":{"ref":"dev"}}}"#,
        )
        .await;
        {
            let delivered = capture.deliveries.lock().unwrap();
            assert_eq!(delivered.len(), 1, "only PR #42 should flush immediately");
            assert!(delivered[0].0.starts_with(&format!("github-monitor:{mid}:batch:")));
            assert!(delivered[0].2.contains("#42"));
            assert!(delivered[0].2.contains("2 条"));
            assert!(!delivered[0].2.contains("#43"));
        }
        // Both PR #42 delivery records must be linked to the single merged task_id ("task-1").
        let linked: Vec<(Option<String>,)> = sqlx::query_as(
            "SELECT task_id FROM app.personal_connector_deliveries
             WHERE wid=$1 AND monitor_id=$2 AND kind IN ('pr_opened','pr_closed') AND summary LIKE '%#42%'
             ORDER BY legacy_seq",
        )
        .bind(db.wid)
        .bind(mid)
        .fetch_all(&db.admin)
        .await
        .expect("linked deliveries");
        assert_eq!(linked.len(), 2);
        assert!(linked.iter().all(|(t,)| t.as_deref() == Some("task-1")));

        // 4) Urgent CI failure passes through immediately without waiting in a window.
        send_hook(
            "check_suite",
            "del-ci-fail",
            br#"{"action":"completed","repository":{"full_name":"org/repo"},"check_suite":{"id":9001,"conclusion":"failure","head_branch":"dev"}}"#,
        )
        .await;
        assert_eq!(capture.deliveries.lock().unwrap().len(), 2);

        // 5) Insert an active app.tasks row for task-1 so PR #42 stays genuinely running.
        //    Enqueueing 3 more events for the same key with max_batch=2 must NOT touch running task-1,
        //    keeps max 1 running + 1 pending, and rolls overflow losslessly after task-1 finishes.
        db.seed_queries(&store, &worker, &f, [sqlx::query(
            "INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id,next_input_seq)
             VALUES($1,'c-agg','b','local-owner','open','personal',1)",
        )
            .bind(db.wid)]).await;
        db.seed_queries(&store, &worker, &f, [sqlx::query(
            "INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,workspace_id)
             VALUES($1,'task-1','b','local-owner','c-agg','running',100,999999999,'personal')",
        )
            .bind(db.wid)]).await;

        let pr42_key = format!("gh:b:{mid}:org/repo:pr:42");
        let overflow_policy = AggregationPolicy::KeyedWindow {
            window_ms: 5_000,
            max_wait_ms: 10_000,
            max_batch: 2,
        };
        let mut tx = store.write(&user, &f).await.expect("overflow tx");
        let now = tx.connector_now().await.expect("now");
        for idx in 1..=3 {
            let ev = AutoEvent {
                domain: "github_monitor".into(),
                policy: overflow_policy,
                agg_key: pr42_key.clone(),
                bot_id: "b".into(),
                monitor_id: Some(mid.into()),
                monitor_version: Some(1),
                connector_version: None,
                event_id: format!("ev-ov-{idx}"),
                event_kind: "pr_opened".into(),
                title: format!("Event {idx}"),
                summary: format!("Summary {idx}"),
                body: format!("Body {idx}"),
                source_key: format!("src-ov-{idx}"),
                occurred_at: now + idx,
                flush_now: false,
            };
            let out = tx.enqueue_auto_event(&ev, now).await.expect("enqueue");
            assert!(matches!(out, EnqueueOutcome::Buffered { .. }));
        }
        tx.commit().await.expect("commit overflow");

        // While task-1 is still running, connector_tick must NOT dispatch the queued PR #42 batch.
        db.seed_queries(&store, &worker, &f, [sqlx::query(
            "UPDATE app.auto_event_batches SET due_at=0 WHERE wid=$1 AND status='pending' AND agg_key=$2",
        )
            .bind(db.wid)
            .bind(&pr42_key)]).await;
        store
            .connector_tick(&worker, &f, &svc, &stop)
            .await
            .expect("tick while running");
        assert_eq!(capture.deliveries.lock().unwrap().len(), 2);

        // Settle task-1 -> body is scrubbed immediately on terminal completion, and next tick dispatches
        // first 2 items while rolling the 3rd item losslessly into a new pending batch!
        db.seed_queries(&store, &worker, &f, [sqlx::query(
            "UPDATE app.tasks SET status='succeeded', ended_at=200 WHERE wid=$1 AND id='task-1'",
        )
            .bind(db.wid)]).await;
        let mut tx = store.write(&worker, &f).await.expect("settle tx");
        tx.settle_auto_event_batch("task-1").await.expect("settle");
        tx.commit().await.expect("commit settle");
        let scrubbed_bodies: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.auto_event_items i
             JOIN app.auto_event_batches b ON (b.wid, b.id) = (i.wid, i.batch_id)
             WHERE b.wid=$1 AND b.task_id='task-1' AND i.body<>''",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .expect("scrubbed");
        assert_eq!(scrubbed_bodies, 0, "completed batch bodies must be scrubbed immediately");

        // 5b) Monitor repo/filter edit bumps monitor_version and cancels stale pending batches.
        let mut tx = store.write(&user, &f).await.expect("save edit tx");
        let cur_ver: i64 = sqlx::query_scalar(
            "SELECT version FROM app.personal_connector_monitors WHERE wid=$1 AND id=$2",
        )
        .bind(db.wid)
        .bind(mid)
        .fetch_one(tx.connection())
        .await
        .expect("cur ver");
        let edited = tx
            .monitor_command(
                &svc,
                "save",
                &json!({
                    "id": mid,
                    "version": cur_ver,
                    "connectorId": c["id"],
                    "botId": "b",
                    "name": "repo-watch",
                    "repos": ["org/other-repo"],
                    "delivery": "task",
                    "ciMode": "all"
                }),
            )
            .await
            .expect("edit repos");
        tx.commit().await.expect("commit edit");
        assert_eq!(edited["version"].as_i64(), Some(cur_ver + 1));
        let pending_after_edit: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.auto_event_batches WHERE wid=$1 AND monitor_id=$2 AND status='pending'",
        )
        .bind(db.wid)
        .bind(mid)
        .fetch_one(&db.admin)
        .await
        .expect("pending after edit");
        assert_eq!(pending_after_edit, 0, "repo/filter edit must cancel stale pending batches");

        // Re-enqueue 3 items under the new monitor_version so overflow rollover runs cleanly.
        let mut tx = store.write(&user, &f).await.expect("re-enqueue tx");
        let now = tx.connector_now().await.expect("now");
        for idx in 4..=6 {
            let ev = AutoEvent {
                domain: "github_monitor".into(),
                policy: overflow_policy,
                agg_key: pr42_key.clone(),
                bot_id: "b".into(),
                monitor_id: Some(mid.into()),
                monitor_version: Some(cur_ver + 1),
                connector_version: None,
                event_id: format!("ev-ov-{idx}"),
                event_kind: "pr_opened".into(),
                title: format!("Event {idx}"),
                summary: format!("Summary {idx}"),
                body: format!("Body {idx}"),
                source_key: format!("src-ov-{idx}"),
                occurred_at: now + idx,
                flush_now: false,
            };
            let out = tx.enqueue_auto_event(&ev, now).await.expect("enqueue");
            assert!(matches!(out, EnqueueOutcome::Buffered { .. }));
        }
        tx.commit().await.expect("commit re-enqueue");
        db.seed_queries(&store, &worker, &f, [sqlx::query(
            "UPDATE app.auto_event_batches SET due_at=0 WHERE wid=$1 AND status='pending' AND agg_key=$2",
        )
            .bind(db.wid)
            .bind(&pr42_key)]).await;
        store
            .connector_tick(&worker, &f, &svc, &stop)
            .await
            .expect("dispatch cap=2 batch");
        assert_eq!(capture.deliveries.lock().unwrap().len(), 3);
        let overflow_left: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.auto_event_items i
             JOIN app.auto_event_batches b ON (b.wid, b.id) = (i.wid, i.batch_id)
             WHERE b.wid=$1 AND b.agg_key=$2 AND b.status='pending' AND NOT i.superseded",
        )
        .bind(db.wid)
        .bind(&pr42_key)
        .fetch_one(&db.admin)
        .await
        .expect("overflow count");
        assert_eq!(overflow_left, 1, "3rd item must roll over losslessly");

        // 6) Disabling the monitor cancels pending batches (PR #43 and PR #42 overflow) without cancelling running batches.
        let mut tx = store.write(&user, &f).await.expect("disable tx");
        let m_ver: i64 = sqlx::query_scalar(
            "SELECT version FROM app.personal_connector_monitors WHERE wid=$1 AND id=$2",
        )
        .bind(db.wid)
        .bind(mid)
        .fetch_one(tx.connection())
        .await
        .expect("ver");
        tx.monitor_command(
            &svc,
            "toggle",
            &json!({"id": mid, "version": m_ver, "enabled": false}),
        )
        .await
        .expect("disable");
        tx.commit().await.expect("commit disable");
        let pending_after_disable: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.auto_event_batches WHERE wid=$1 AND monitor_id=$2 AND status='pending'",
        )
        .bind(db.wid)
        .bind(mid)
        .fetch_one(&db.admin)
        .await
        .expect("pending after disable");
        assert_eq!(pending_after_disable, 0);

        // CaptureDeliver returned task-3 without creating a task row.
        // Settle that earlier batch before measuring an unrelated retry.
        // Otherwise the recovery pass itself requests one immediate tick.
        store.connector_tick(&worker, &f, &svc, &stop)
            .await.expect("settle prior mock delivery");
        assert_eq!(capture.deliveries.lock().unwrap().len(), 3);

        // 7) LatestOnly supersedes older pending item; duplicate source_key does NOT supersede live item
        //    or mutate item_count; IdempotentDedup drops duplicate source_key.
        let mut tx = store.write(&user, &f).await.expect("policies tx");
        let now = tx.connector_now().await.expect("now");
        for (i, body) in [(1, "old-state"), (2, "new-state")] {
            let ev = AutoEvent {
                domain: "custom_watch".into(),
                policy: AggregationPolicy::LatestOnly {
                    window_ms: 1_000,
                    max_wait_ms: 5_000,
                },
                agg_key: "b:status:1".into(),
                bot_id: "b".into(),
                monitor_id: None,
                monitor_version: None,
                connector_version: None,
                event_id: format!("lo-{i}"),
                event_kind: "status".into(),
                title: format!("Status {i}"),
                summary: format!("Status {i}"),
                body: body.into(),
                source_key: format!("latest-src-{i}"),
                occurred_at: now + i,
                flush_now: false,
            };
            tx.enqueue_auto_event(&ev, now).await.expect("latest only");
        }
        // Re-sending the same source_key MUST return Duplicate without superseding `new-state`.
        let dup_latest = AutoEvent {
            domain: "custom_watch".into(),
            policy: AggregationPolicy::LatestOnly {
                window_ms: 1_000,
                max_wait_ms: 5_000,
            },
            agg_key: "b:status:1".into(),
            bot_id: "b".into(),
            monitor_id: None,
            monitor_version: None,
            connector_version: None,
            event_id: "lo-2".into(),
            event_kind: "status".into(),
            title: "Status 2".into(),
            summary: "Status 2".into(),
            body: "new-state".into(),
            source_key: "latest-src-2".into(),
            occurred_at: now + 3,
            flush_now: false,
        };
        assert_eq!(
            tx.enqueue_auto_event(&dup_latest, now)
                .await
                .expect("dup latest"),
            EnqueueOutcome::Duplicate
        );
        let dedup_ev = AutoEvent {
            domain: "custom_dedup".into(),
            policy: AggregationPolicy::IdempotentDedup,
            agg_key: "b:dedup:1".into(),
            bot_id: "b".into(),
            monitor_id: None,
            monitor_version: None,
            connector_version: None,
            event_id: "dd-1".into(),
            event_kind: "ping".into(),
            title: "Dedup".into(),
            summary: "Dedup".into(),
            body: "once".into(),
            source_key: "dedup-key-1".into(),
            occurred_at: now,
            flush_now: false,
        };
        assert!(matches!(
            tx.enqueue_auto_event(&dedup_ev, now).await.expect("first"),
            EnqueueOutcome::Buffered {
                flush_now: true,
                ..
            }
        ));
        assert_eq!(
            tx.enqueue_auto_event(&dedup_ev, now).await.expect("dup"),
            EnqueueOutcome::Duplicate
        );
        tx.commit().await.expect("commit policies");

        let active_latest: Vec<(String,)> = sqlx::query_as(
            "SELECT i.body FROM app.auto_event_items i
             JOIN app.auto_event_batches b ON (b.wid, b.id) = (i.wid, i.batch_id)
             WHERE b.wid=$1 AND b.agg_key='b:status:1' AND NOT i.superseded",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .expect("latest active");
        assert_eq!(active_latest, vec![("new-state".to_string(),)]);

        // 8) Busy delivery applies bounded retry_not_before backoff across flush_now & next_auto_event_delay
        //    (preventing 1ms spin loops) and ages out old terminal batches cleanly.
        struct BusyDeliver;
        impl<M: Send> SessionCheck<PgTx<M>> for BusyDeliver {
            fn session<'a>(&'a self, _: &'a mut PgTx<M>, id: &'a str, v: i64) -> Pending<'a, bool> {
                Box::pin(async move { Ok(id == "owner" && v == 1) })
            }
        }
        impl Runtime<PgWrite, PgRead> for BusyDeliver {
            fn active<'a>(
                &'a self,
                _: &'a core_domain::access::WorkspaceContext,
                id: &'a str,
                v: i64,
            ) -> Pending<'a, bool> {
                Box::pin(async move { Ok(id == "owner" && v == 1) })
            }
            fn route<'a>(&'a self, _: &'a mut PgWrite, _: RouteChange<'a>) -> Pending<'a, ()> {
                Box::pin(async { Ok(()) })
            }
            fn deliver<'a>(
                &'a self,
                _: &'a mut PgWrite,
                _: Delivery<'a>,
            ) -> Pending<'a, Option<String>> {
                Box::pin(async { Err(CoreError::Busy) })
            }
            fn audit<'a>(&'a self, _: &'a mut PgWrite, _: &'static str, _: &'a str) -> Pending<'a, ()> {
                Box::pin(async { Ok(()) })
            }
            fn finance_test<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: i64) -> Pending<'a, Value> {
                Box::pin(async { Err(CoreError::Forbidden) })
            }
        }
        let busy_svc = Services {
            config: &cfg,
            key: &key,
            port: &BusyDeliver,
        };
        // Isolate `b:dedup:1` so `next_connector_tick` measures its `retry_not_before` deterministically.
        db.seed_queries(&store, &worker, &f, [sqlx::query(
            "UPDATE app.auto_event_batches SET status='cancelled' WHERE wid=$1 AND agg_key='b:status:1'",
        )
            .bind(db.wid)]).await;
        // Set dedup batch as due with flush_now=true, hit Busy -> must set retry_count=1 and retry_not_before > now.
        db.seed_queries(&store, &worker, &f, [sqlx::query(
            "UPDATE app.auto_event_batches SET max_wait_at=0, due_at=0 WHERE wid=$1 AND agg_key='b:dedup:1'",
        )
            .bind(db.wid)]).await;
        let (_, delay_after_busy) = store
            .connector_tick(&worker, &f, &busy_svc, &stop)
            .await
            .expect("busy tick");
        let (retries, not_before): (i32, Option<i64>) = sqlx::query_as(
            "SELECT retry_count, retry_not_before FROM app.auto_event_batches WHERE wid=$1 AND agg_key='b:dedup:1'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .expect("retry state");
        assert_eq!(retries, 1);
        assert!(not_before.is_some());
        assert!(
            delay_after_busy >= 500,
            "next_connector_tick must honor retry_not_before instead of 1ms spin (got {delay_after_busy})"
        );
    }
    isolated(scenario).await;
}
