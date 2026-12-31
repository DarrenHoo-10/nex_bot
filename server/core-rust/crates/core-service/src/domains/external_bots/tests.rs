use super::*;
use core_domain::domains::external_bots::Response as Output;
use core_domain::domains::todos::Pending;
use core_domain::{
    access::{Grant, GrantVerifier, Session, SignedEnvelope, Verification, WorkspaceContext},
    ports::{Authorize, Call},
};
use core_store::postgres::fixture::{Database, call, isolated};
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

use crate::http::{Config, RequestAuth};
use axum::{
    body::{Body, to_bytes},
    http::{Request as Http, request::Parts},
};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
struct Fake {
    connected: bool,
    library: Option<Arc<crate::domains::library::LibrarySources>>,
}
impl Fake {
    fn new(connected: bool) -> Self {
        Self {
            connected,
            library: None,
        }
    }
}
impl RequestAuth for Owner {
    fn authorize<'a>(
        &'a self,
        _: RouteId,
        _: &'a Parts,
        _: &'a Call,
    ) -> futures_util::future::BoxFuture<'a, Result<WorkspaceContext>> {
        Box::pin(async move { Ok(context(self.0, self.1.clone()).await) })
    }
}
mod organizer_flow;
impl<T: Send> MailReader<T> for Fake {
    fn unread<'a>(&'a self, _: &'a mut T, _: &'a str, after: i64) -> Pending<'a, Unread> {
        assert_eq!(after, 0);
        Box::pin(async { Ok(Unread { count: 0, seq: 0 }) })
    }
}
impl Mail<PgWrite> for Fake {
    fn read<'a>(
        &'a self,
        _: &'a mut PgWrite,
        bot: &'a str,
        _: i64,
        _: i64,
    ) -> Pending<'a, Vec<DmMessage>> {
        Box::pin(async move {
            Ok(vec![DmMessage {
                bot_id: bot.into(),
                topic: None,
                seq: 1,
                role: DmRole::User,
                id: "msg".into(),
                content: "hello".into(),
                created_at: 42,
                source_key: None,
                sender_bot_id: None,
                files: vec![DmFile {
                    id: "file".into(),
                    name: "file".into(),
                    mime: "text/plain".into(),
                    size: 10,
                }],
            }])
        })
    }
    fn visible<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
    ) -> Pending<'a, Option<String>> {
        Box::pin(async { Ok(Some("visible".into())) })
    }
    fn intervening<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: i64) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn published<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        source: &'a str,
    ) -> Pending<'a, Option<Published>> {
        Box::pin(async move {
            Ok(source.ends_with(":duplicate").then(|| Published {
                message_id: "prev".into(),
                conversation_id: "dm".into(),
                seq: 1,
                duplicate: true,
            }))
        })
    }
    fn attachment_name<'a>(
        &'a self,
        _: &'a mut PgWrite,
        bot: &'a str,
        session: &'a str,
        id: &'a str,
    ) -> Pending<'a, Option<String>> {
        Box::pin(async move {
            assert_eq!(bot, "b");
            assert_eq!(session, "ext-bot:b");
            Ok((id == "file").then(|| "a[b]".into()))
        })
    }
    fn publish<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        m: Publish<'a>,
    ) -> Pending<'a, Published> {
        Box::pin(async move {
            assert_eq!(m.session, Some("ext-bot:b"));
            assert_eq!(m.content, "text\n\n[a_b_](/api/attachments/file)");
            Ok(Published {
                message_id: "m".into(),
                conversation_id: "dm".into(),
                seq: 2,
                duplicate: false,
            })
        })
    }
    fn return_mail<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: ReturnMail<'a>,
    ) -> Pending<'a, bool> {
        Box::pin(async { Ok(true) })
    }
    fn start_mail<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
        _: &'a str,
    ) -> Pending<'a, Started> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}
impl<T: Send> ExternalReader<T> for Fake {
    fn device<'a>(&'a self, _: &'a mut T, id: &'a str) -> Pending<'a, Option<Device>> {
        Box::pin(async move {
            Ok((id == "offline").then_some(Device {
                online: false,
                calls: 0,
                running: 0,
                sessions: 0,
            }))
        })
    }
    fn group_workers<'a>(&'a self, _: &'a mut T, roots: &'a [String]) -> Pending<'a, Vec<String>> {
        Box::pin(async move {
            Ok(if roots.iter().any(|r| r == "lead") {
                vec!["team-worker".into(), "ops-worker".into()]
            } else {
                vec![]
            })
        })
    }
    fn resource<'a>(&'a self, _: &'a mut T, r: Resource<'a>) -> Pending<'a, Output> {
        Box::pin(async move {
            match r.operation {
                // The service resolves the ticket through the real store and
                // rechecks the grant after reading local bytes or OSS.
                Op::Download | Op::ReadFile => Ok(Output::Pending(r.object.to_owned())),
                Op::Recall | Op::Search | Op::Rename | Op::DeleteSecret | Op::RequestSecret => {
                    Ok(Output::Json(r.input.clone()))
                }
                Op::Memory | Op::EditMemory => Ok(Output::Json(
                    json!({"scope":"workspace","sensitivity":"normal","id":r.object}),
                )),
                _ => Err(CoreError::Forbidden),
            }
        })
    }
    fn result<'a>(&'a self, _: &'a mut T, _: &'a Bot, _: &'a str) -> Pending<'a, Output> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}
impl Runtime<PgWrite> for Fake {
    fn organizer(&self, domain: organizer::Domain) -> Option<&dyn organizer::Sources<PgWrite>> {
        if let Some(library) = &self.library {
            return (domain == organizer::Domain::Library).then_some(library.as_ref());
        }
        self.connected.then_some(self)
    }
    fn directory<'a>(&'a self, _: &'a mut PgWrite, _: Directory<'a>) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn lifecycle<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: Lifecycle<'a>,
    ) -> Pending<'a, Option<Created>> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn machine<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
    ) -> Pending<'a, Option<(String, String)>> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}
impl net::Transport for Fake {
    fn fetch<'a>(&'a self, r: net::Fetch<'a>) -> Pending<'a, net::Received> {
        Box::pin(async move {
            assert!(matches!(r.method, "GET" | "HEAD"));
            if r.url.path() == "/text" {
                assert_eq!(r.method, "GET");
            }
            assert!(r.body.is_none());
            if r.url.path() == "/connect-timeout" {
                return Err(CoreError::Timeout);
            }
            r.transmission.mark_sent();
            if r.url.path() == "/timeout" {
                return Err(CoreError::UnknownEffect);
            }
            if r.url.path() == "/downgrade" {
                return Ok(net::Received {
                    status: 302,
                    location: Some("http://fixture.example/".into()),
                    content_type: String::new(),
                    text: String::new(),
                    truncated: false,
                });
            }
            Ok(net::Received {
                status: 200,
                location: None,
                content_type: "text/plain".into(),
                text: "ok".into(),
                truncated: false,
            })
        })
    }
    fn resolve<'a>(&'a self, host: &'a str) -> Pending<'a, Vec<std::net::IpAddr>> {
        Box::pin(async move {
            if host == "private.example" {
                return Ok(vec!["10.0.0.1".parse().expect("ip")]);
            }
            assert_eq!(host, "fixture.example");
            Ok(vec!["1.1.1.1".parse().expect("ip")])
        })
    }
    fn post<'a>(&'a self, r: net::Post<'a>) -> Pending<'a, u16> {
        Box::pin(async move {
            assert_eq!(r.addresses.len(), 1);
            r.transmission.mark_sent();
            let t = r
                .signature
                .strip_prefix("t=")
                .expect("time")
                .split(',')
                .next()
                .expect("timestamp")
                .parse()
                .expect("seconds");
            assert_eq!(r.signature, net::signature(b"fixture", t, r.raw));
            Ok(204)
        })
    }
}
#[test]
fn board_query_keeps_omitted_and_zero_cursors_distinct() {
    let mut full = json!({});
    board_query(&mut full).unwrap();
    assert_eq!(full, json!({}));
    let mut delta = json!({"scope":"work","workId":"r","afterSeq":"0","includeClosed":"false"});
    board_query(&mut delta).unwrap();
    assert_eq!(
        delta,
        json!({"scope":"work","workId":"r","afterSeq":0,"includeClosed":false})
    );
    for mut query in [
        json!({"afterSeq":"-1"}),
        json!({"afterSeq":"1.5"}),
        json!({"afterSeq":"18446744073709551616"}),
        json!({"includeClosed":"unknown"}),
    ] {
        assert!(board_query(&mut query).is_err());
    }
}

#[tokio::test]
async fn protected_routes_long_poll_revocation_and_mcp() {
    async fn scenario(db: Database) {
        assert_eq!(ROUTES.len(), 48);
        let store = db.store().await;
        let actor = Principal::ExternalBot("b".into());
        let ctx = context(db.wid, actor.clone()).await;
        let f = ctx.claim(&store, &call()).await.expect("fence");
        db.seed(&store,&ctx,&f,&format!("INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'b','personal','local-owner','active');
 INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,signal_key_hash,created_at,updated_at) VALUES(app.current_wid(),'b','muse','{}','{}',1,1);",sha("nbext_fixture"),sha("nbsig_test"))).await;
        let state = AppState::new(
            CancellationToken::new(),
            Config {
                core_id: "fixture".into(),
                now: SystemTime::now,
            },
            store.clone(),
            Arc::new(Owner(db.wid, actor)),
        )
        .with_service(VaultKey::from_root(&[9; 32], None).expect("key"))
        .with_service(External {
            port: Box::new(Fake::new(true)),
            reader: Box::new(Fake::new(true)),
            transport: Box::new(Fake::new(true)),
            origin: "https://test.example".into(),
            groups: None,
            signals: Signals::default(),
        });
        let key = state.service::<VaultKey>().expect("key");
        let encrypted = key.encrypt("fixture").expect("synthetic");
        db.seed(&store,&ctx,&f,&format!("UPDATE app.external_bots SET wake_status='active',wake_url='https://fixture.example/notify',wake_secret_enc='{encrypted}' WHERE wid=app.current_wid()")).await;
        let owner = context(db.wid, Principal::User("local-owner".into())).await;
        let ext = state.service::<External>().expect("port");
        let mut tx = store.write(&owner, &f).await.expect("tx");
        let Output::Pending(ticket) = tx
            .external_owner(&ext.services(&key), Op::Wake, &json!({"botId":"b"}))
            .await
            .expect("queue")
        else {
            panic!("outbox")
        };
        tx.commit().await.expect("queued");
        let mut tx = store.write(&ctx, &f).await.expect("fetch");
        let Output::Pending(fetch_ticket) = tx
            .external_api(
                &ext.services(&key),
                &sha("nbext_fixture"),
                &Request {
                    op: Op::Fetch,
                    object: String::new(),
                    sub: String::new(),
                    data: json!({"url":"https://fixture.example/text"}),
                },
            )
            .await
            .expect("fetch")
        else {
            panic!("ticket")
        };
        tx.commit().await.expect("fetch saved");
        let stop = CancellationToken::new();
        stop.cancel();
        (JOBS[2].run)(jobs::Run {
            state: state.clone(),
            context: context(db.wid, Principal::Job(WAKE.into())).await,
            fence: f.clone(),
            stop,
            phase: jobs::Phase::Tick,
        })
        .await
        .expect("stopping");
        let ready: bool = sqlx::query_scalar(
            "SELECT state='ready' AND attempts=0 FROM app.outbox WHERE wid=$1 AND payload_ref=$2",
        )
        .bind(db.wid)
        .bind(&fetch_ticket)
        .fetch_one(&db.admin)
        .await
        .expect("not claimed");
        assert!(ready);
        let run = jobs::Run {
            state: state.clone(),
            context: context(db.wid, Principal::Job(WAKE.into())).await,
            fence: f.clone(),
            stop: CancellationToken::new(),
            phase: jobs::Phase::Tick,
        };
        (JOBS
            .iter()
            .find(|job| job.name == WAKE)
            .expect("wake worker")
            .run)(run)
        .await
        .expect("mock webhook");
        let mut tx = store.write(&ctx, &f).await.expect("read");
        let response = tx
            .external_fetch_result(&ext.services(&key), &fetch_ticket, &sha("nbext_fixture"))
            .await
            .expect("response")
            .expect("ready");
        assert_eq!(response["text"], "ok");
        tx.commit().await.expect("end");
        let mut tx = store.write(&owner, &f).await.expect("tx");
        assert_eq!(
            tx.wake_result(&ticket, None)
                .await
                .expect("result")
                .expect("delivery")["ok"],
            true
        );
        tx.commit().await.expect("done");
        let app = crate::router(state.clone());
        let http = async |method: &str, route: &str, header: &str, value: &str, body: &str| {
            let r = app
                .clone()
                .oneshot(
                    Http::builder()
                        .method(method)
                        .uri(route)
                        .header(header, value)
                        .body(Body::from(body.to_string()))
                        .expect("request"),
                )
                .await
                .expect("response");
            let status = r.status().as_u16();
            let bytes = to_bytes(r.into_body(), 65536).await.expect("body");
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
            )
        };
        let rpc = async |body: &str| {
            http(
                "POST",
                "/api/ext/v1/mcp",
                "authorization",
                "Bearer nbext_fixture",
                body,
            )
            .await
        };
        let (s, v) = rpc(r#"{"method":"tools/list","id":12}"#).await;
        assert_eq!(s, 200);
        assert_eq!(v["result"]["tools"].as_array().expect("catalog").len(), 42);
        for (method, path, body) in [
            (
                "GET",
                "/api/ext/v1/groups/other/board?afterSeq=0&includeClosed=true",
                "",
            ),
            (
                "POST",
                "/api/ext/v1/groups/other/board",
                r#"{"groupId":"g","botId":"owner","clientId":"c","action":"post"}"#,
            ),
            (
                "POST",
                "/api/ext/v1/groups/other/work",
                r#"{"groupId":"g","botId":"owner","action":"search"}"#,
            ),
        ] {
            assert_eq!(
                http(method, path, "authorization", "Bearer nbsig_test", body)
                    .await
                    .0,
                401
            );
            assert_eq!(
                http(method, path, "authorization", "Bearer nbext_fixture", body)
                    .await
                    .0,
                403
            );
        }
        assert_eq!(
            rpc(r#"{"method":"notifications/initialized"}"#).await.0,
            202
        );
        assert_eq!(
            http(
                "GET",
                "/api/ext/v1/me",
                "authorization",
                "Bearer nbsig_test",
                ""
            )
            .await
            .0,
            401
        );
        for path in [
            "/api/ext/v1/memory/recall?q=x&limit=5",
            "/api/ext/v1/kb/search?q=x&limit=5",
        ] {
            let (s, v) = http("GET", path, "authorization", "Bearer nbext_fixture", "").await;
            assert_eq!(s, 200);
            assert_eq!(v["limit"], 5);
        }
        for (path, body, expected) in [
            ("/api/ext/v1/secrets/sec_a", r#"{"version":3}"#, 3),
            ("/api/ext/v1/secrets/sec_a?version=5", "", 5),
        ] {
            let (s, v) = http(
                "DELETE",
                path,
                "authorization",
                "Bearer nbext_fixture",
                body,
            )
            .await;
            assert_eq!(s, 200);
            assert_eq!(v["expectedVersion"], expected);
        }
        let (_,v)=rpc(r#"{"method":"tools/call","id":1,"params":{"name":"nex_secret_delete","arguments":{"secretId":"sec_x","version":4}}}"#).await;
        let payload: Value =
            serde_json::from_str(v["result"]["content"][0]["text"].as_str().expect("text"))
                .expect("JSON");
        assert_eq!(payload["expectedVersion"], 4);
        let (_, v) = http(
            "PATCH",
            "/api/ext/v1/memory/memory:m1",
            "authorization",
            "Bearer nbext_fixture",
            "{}",
        )
        .await;
        assert_eq!(v["id"], "m1");
        let (status,offline)=rpc(r#"{"id":4,"method":"tools/call","params":{"name":"nex_device_wake","arguments":{"deviceId":"offline"}}}"#).await;
        assert_eq!(status, 200);
        let response: Value = serde_json::from_str(
            offline["result"]["content"][0]["text"]
                .as_str()
                .expect("MCP text"),
        )
        .expect("wake result");
        assert_eq!(response["status"], "offline");
        assert_eq!(response["detail"], "该设备未配置远程唤醒");
        let poll = http(
            "GET",
            "/api/ext/v1/signal?wait=20",
            "x-nexbot-signal-key",
            "nbsig_test",
            "",
        );
        let revoke = async {
            let signals = state.service::<External>().expect("signals");
            loop {
                if !signals.signals.0.lock().expect("slots").is_empty() {
                    break;
                }
                sleep(Duration::from_millis(10)).await
            }
            db.seed(
                &store,
                &ctx,
                &f,
                "UPDATE app.external_bots SET signal_key_hash=NULL WHERE wid=app.current_wid()",
            )
            .await;
        };
        let ((status, _), ()) =
            timeout(Duration::from_secs(3), async { tokio::join!(poll, revoke) })
                .await
                .expect("prompt revocation");
        assert_eq!(status, 401);
    }
    isolated(scenario).await;
}

#[cfg(feature = "site")]
#[tokio::test]
async fn imported_lead_and_owner_share_work_across_distinct_deliveries() {
    use crate::domains::groups::Groups;
    async fn scenario(db: Database) {
        let store = db.store().await;
        let (ctx, workspace) =
            crate::compose::tools::fixture_workspace(store.clone(), db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, &format!("
            INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
            INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status)
                VALUES(app.current_wid(),'b','personal','local-owner','active');
            INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at)
                VALUES(app.current_wid(),'b','muse','{}',1,1);
            INSERT INTO app.native_groups VALUES(app.current_wid(),'g','group','{{}}',1,0,0,0,'b',1);
            INSERT INTO app.group_members(wid,group_id,bot_id,position,manager)
                VALUES(app.current_wid(),'g','b',1,1);
            INSERT INTO app.group_roots SELECT app.current_wid(),'r'||n,0,0,'owner',0 FROM generate_series(1,3) n;
            INSERT INTO app.group_messages(wid,id,group_id,root_id,author,content,mentions,route,note,created_at,return_pending)
                SELECT app.current_wid(),'m'||n,'g','r'||n,'owner','topic','[]','direct','',1,0 FROM generate_series(1,3) n;
            INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,detail,task_id,external_unread,attempt)
                SELECT app.current_wid(),'d'||n,'g','r'||n,'m'||n,'b','reply','running','',
                       'ext:'||floor(extract(epoch FROM clock_timestamp())*1000)::bigint||':'||n,1,1
                FROM generate_series(1,3) n;",sha("nbext_fixture"))).await;
        let groups = Arc::new(Groups(
            Box::new(workspace.bridge()),
            Box::new(workspace.bridge()),
        ));
        let app = |actor| {
            crate::router(
                AppState::new(
                    CancellationToken::new(),
                    Config {
                        core_id: "fixture".into(),
                        now: SystemTime::now,
                    },
                    store.clone(),
                    Arc::new(Owner(db.wid, actor)),
                )
                .with_service(VaultKey::from_root(&[9; 32], None).unwrap())
                .with_service_arc(groups.clone())
                .with_service(External {
                    port: Box::new(Fake::new(true)),
                    reader: Box::new(Fake::new(true)),
                    transport: Box::new(Fake::new(true)),
                    origin: "https://test.example".into(),
                    groups: Some(groups.clone()),
                    signals: Signals::default(),
                }),
            )
        };
        let bot = app(Principal::ExternalBot("b".into()));
        let owner = app(Principal::User("local-owner".into()));
        let request = async |path: &str, body: Value, expected: u16| {
            let mut req = Http::builder()
                .uri(path)
                .header("content-type", "application/json");
            let router = if path.starts_with("/api/ext/") {
                req = req.header("authorization", "Bearer nbext_fixture");
                &bot
            } else {
                &owner
            };
            let req = if body.is_null() {
                req.method("GET").body(Body::empty())
            } else {
                req.method("POST").body(Body::from(body.to_string()))
            };
            let reply = router.clone().oneshot(req.unwrap()).await.unwrap();
            assert_eq!(reply.status().as_u16(), expected, "{path}");
            serde_json::from_slice::<Value>(&to_bytes(reply.into_body(), 65536).await.unwrap())
                .unwrap()
        };
        let path = "/api/ext/v1/groups/g/work";
        request(path, json!({"action":"create"}), 409).await;
        request(path, json!({"action":"delete","deliveryId":"d1"}), 400).await;
        let created = request(
            path,
            json!({"action":"create","deliveryId":"d1","title":"Topic","goal":"First"}),
            200,
        )
        .await;
        let id = created["workId"].as_str().unwrap();
        let found = request(path, json!({"action":"search","deliveryId":"d2"}), 200).await;
        assert_eq!(found["works"][0]["id"], id);
        assert!(found["currentWorkId"].is_null());
        request(
            path,
            json!({"action":"update","deliveryId":"d2","workId":id,"status":"completed"}),
            403,
        )
        .await;
        let rpc = request("/api/ext/v1/mcp", json!({"method":"tools/call","id":1,"params":{
            "name":"nex_group_work_attach","arguments":{"groupId":"g","deliveryId":"d2","workId":id}
        }}), 200).await;
        let attached: Value =
            serde_json::from_str(rpc["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(attached, created);
        request(
            path,
            json!({"action":"update","deliveryId":"d2","workId":id,"status":"idle"}),
            400,
        )
        .await;
        request(
            path,
            json!({"action":"update","deliveryId":"d2","workId":id,"status":"waiting"}),
            200,
        )
        .await;
        let inbox = request("/api/ext/v1/chats/group:g/messages", Value::Null, 200).await;
        let messages = inbox["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3);
        for message in messages {
            if message["deliveryId"] == "d3" {
                assert!(message.get("workId").is_none());
            } else {
                assert_eq!(message["workId"], id);
            }
        }
        let board = request("/api/groups/board/list", json!({"groupId":"g"}), 200).await;
        assert_eq!(board["works"].as_array().unwrap().len(), 1);
        let work = &board["works"][0];
        assert!(work["updatedAt"].is_i64());
        assert_eq!(
            work,
            &json!({"id":id,"title":"Topic","goal":"First","status":"waiting","updatedAt":work["updatedAt"]})
        );
        let sent = request(
            "/api/groups/send",
            json!({"groupId":"g","clientId":"next","content":"continue","workId":id}),
            200,
        )
        .await;
        assert_eq!(sent["workId"], id);
        assert!(sent["rootId"].is_string());
        assert_ne!(sent["rootId"], id);
        let changed = request("/api/groups/work", json!({"groupId":"g","clientId":"finish","action":"update","status":"completed","workId":id}), 200).await;
        assert_eq!(changed, json!({"ok":true,"workId":id}));
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn stop_releases_unsent_work_and_drains_only_started_transports() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Stopping {
        stop: CancellationToken,
        calls: Arc<AtomicUsize>,
        cancel_in_dns: bool,
        fail_dns: bool,
        redirect: bool,
        missing_location: bool,
        revoke: Option<Box<dyn Fn() -> Pending<'static, ()> + Send + Sync>>,
    }
    impl net::Transport for Stopping {
        fn resolve<'a>(&'a self, _: &'a str) -> Pending<'a, Vec<std::net::IpAddr>> {
            Box::pin(async move {
                assert!(!self.stop.is_cancelled());
                if let Some(revoke) = &self.revoke {
                    if self.calls.load(Ordering::SeqCst) == usize::from(self.redirect) {
                        revoke().await?;
                    }
                } else if self.redirect && self.calls.load(Ordering::SeqCst) > 0 {
                    // The intermediate 302 must never complete the fetch
                    // when shutdown prevents the next DNS lookup.
                    self.stop.cancel();
                    return std::future::pending().await;
                }
                if self.cancel_in_dns {
                    self.stop.cancel();
                    if self.fail_dns {
                        return Err(CoreError::Timeout);
                    }
                }
                Ok(vec!["1.1.1.1".parse().unwrap()])
            })
        }
        fn post<'a>(&'a self, r: net::Post<'a>) -> Pending<'a, u16> {
            Box::pin(async move {
                assert!(!self.stop.is_cancelled());
                r.transmission.mark_sent();
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.stop.cancel();
                tokio::task::yield_now().await;
                Ok(204)
            })
        }
        fn fetch<'a>(&'a self, r: net::Fetch<'a>) -> Pending<'a, net::Received> {
            Box::pin(async move {
                assert!(!self.stop.is_cancelled());
                r.transmission.mark_sent();
                self.calls.fetch_add(1, Ordering::SeqCst);
                if self.missing_location
                    && let Some(revoke) = &self.revoke
                {
                    // No next DNS lookup can discover the lost grant.
                    // Revoke while the first response is arriving.
                    revoke().await?;
                } else if !self.redirect || self.missing_location {
                    self.stop.cancel();
                }
                tokio::task::yield_now().await;
                Ok(net::Received {
                    status: if self.redirect { 302 } else { 200 },
                    location: (self.redirect && !self.missing_location).then(|| "/next".into()),
                    content_type: "text/plain".into(),
                    text: "done".into(),
                    truncated: false,
                })
            })
        }
    }
    for (fetch, redirect, revoke, missing_location) in [
        (false, false, false, false),
        (true, false, false, false),
        (true, true, false, false),
        (true, true, false, true),
        (true, false, true, false),
        (true, true, true, false),
        (true, true, true, true),
    ] {
        isolated(move |db| async move {
            let db = Arc::new(db);
            let store = db.store().await;
            let actor = Principal::ExternalBot("b".into());
            let ctx = context(db.wid, actor.clone()).await;
            let fence = ctx.claim(&store,&call()).await.unwrap();
            let key = VaultKey::from_root(&[9;32],None).unwrap();
            let encrypted = key.encrypt("fixture").unwrap();
            let token=sha("nbext_fixture");
            db.seed(&store,&ctx,&fence,&format!(
                "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                 INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','local-owner','active');
                 INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at,wake_status,wake_url,wake_secret_enc)
                 VALUES(app.current_wid(),'b','muse','{token}',1,1,'active','https://fixture.example/notify','{encrypted}')"
            )).await;
            let calls=Arc::new(AtomicUsize::new(0));
            let worker=JOBS.iter().find(|j|j.name==WAKE).unwrap().run;
            // A DNS failure can arrive in the same poll as cancellation.
            for (stage, fail_dns) in [(0, false), (1, false), (1, true), (2, false)] {
                let stop = CancellationToken::new();
                let state=AppState::new(CancellationToken::new(),Config{core_id:"fixture".into(),now:SystemTime::now},store.clone(),Arc::new(Owner(db.wid,actor.clone())))
                    .with_service(VaultKey::from_root(&[9;32],None).unwrap())
                    .with_service(External{reader:Box::new(Fake::new(true)),port:Box::new(Fake::new(true)),transport:Box::new(Stopping{stop:stop.clone(),calls:calls.clone(),cancel_in_dns:stage==1,fail_dns,redirect,missing_location,revoke: if revoke && stage==2 {
                        let args=(db.clone(),store.clone(),ctx.clone(),fence.clone());
                        Some(Box::new(move || {
                            let (db,store,ctx,fence)=args.clone();
                            Box::pin(async move {
                                db.seed(&store,&ctx,&fence,"UPDATE app.external_bots SET wake_url=NULL").await;
                                Ok(())
                            })
                        }))
                    }else{None}}),origin:"https://test.example".into(),groups:None,signals:Signals::default()});
                if stage==0 {
                    let ext=state.service::<External>().unwrap();
                    let owner=context(db.wid,Principal::User("local-owner".into())).await;
                    let mut tx=store.write(if fetch {&ctx} else {&owner},&fence).await.unwrap();
                    let output=if fetch {
                        tx.external_api(&ext.services(&key),&token,&Request {op:Op::Fetch,object:String::new(),sub:String::new(),data:json!({"url":"https://fixture.example/text"})}).await.unwrap()
                    } else {
                        tx.external_owner(&ext.services(&key),Op::Wake,&json!({"botId":"b"})).await.unwrap()
                    };
                    assert!(matches!(output,Output::Pending(_)));
                    tx.commit().await.unwrap();
                    stop.cancel();
                }
                worker(jobs::Run{state,context:context(db.wid,Principal::Job(WAKE.into())).await,fence:fence.clone(),stop:stop.clone(),phase:jobs::Phase::Tick}).await.unwrap();
                assert_eq!(stop.is_cancelled(),!revoke || stage<2);
                let row:(String,i32,bool)=sqlx::query_as(
                    "SELECT o.state,o.attempts,x.result IS NOT NULL FROM app.outbox o JOIN app.external_wakes x ON x.wid=o.wid AND x.id=o.payload_ref WHERE o.kind=$1"
                ).bind(WAKE).fetch_one(&db.admin).await.unwrap();
                assert_eq!(calls.load(Ordering::SeqCst),usize::from(stage==2 && (!revoke || redirect)));
                assert_eq!(row,if stage==2{(if redirect || revoke {"failed"}else{"sent"}.into(),1,true)}else{("ready".into(),0,false)});
                if fetch && stage==2 {
                    let result:Value=sqlx::query_scalar("SELECT result FROM app.external_wakes WHERE kind='fetch'")
                        .fetch_one(&db.admin).await.unwrap();
                    if revoke && !redirect {
                        assert_eq!(result["error"]["status"],403);
                        assert!(result.get("unknown").is_none());
                        continue;
                    }
                    if redirect {
                        assert_eq!(result["error"]["status"],502);
                        assert!(result["error"]["message"].as_str().unwrap().contains("未完成"));
                        assert!(result.get("response").is_none() && result.get("unknown").is_none());
                        continue;
                    }
                    let body:Value=serde_json::from_str(&key.decrypt(result["response"].as_str().unwrap()).unwrap()).unwrap();
                    assert_eq!(body["status"],200);
                    assert_eq!(body["url"],"https://fixture.example/text");
                    assert_eq!(body["text"],"done");
                }
            }
        }).await;
    }
}

#[tokio::test]
async fn policy_failure_is_terminal_bad_envelopes_are_isolated_and_literals_bypass_dns() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let owner = context(db.wid, Principal::User("local-owner".into())).await;
        let actor = Principal::ExternalBot("b".into());
        let f = owner.claim(&store, &call()).await.expect("fence");
        let state = AppState::new(
            CancellationToken::new(),
            Config {
                core_id: "test".into(),
                now: SystemTime::now,
            },
            store.clone(),
            Arc::new(Owner(db.wid, actor.clone())),
        )
        .with_service(VaultKey::from_root(&[9; 32], None).expect("key"))
        .with_service(External {
            port: Box::new(Fake::new(true)),
            reader: Box::new(Fake::new(true)),
            transport: Box::new(Fake::new(true)),
            origin: "https://test.example".into(),
            groups: None,
            signals: Signals::default(),
        });
        let key = state.service::<VaultKey>().expect("key");
        let ext = state.service::<External>().expect("port");
        let svc = ext.services(&key);
        let auth = sha("nbext_fixture");
        db.seed(&store,&owner,&f,&format!("INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
          INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
          INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','local-owner','active');
          INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at,wake_status,wake_url,wake_secret_enc)
          VALUES(app.current_wid(),'b','muse','{auth}',1,1,'active','https://[2606:4700:4700::1111]/notify','{}')",key.encrypt("fixture").expect("enc"))).await;
        let job = context(db.wid, Principal::Job(WAKE.into())).await;
        let run = async || {
            (JOBS[2].run)(jobs::Run {
                state: state.clone(),
                context: job.clone(),
                fence: f.clone(),
                stop: CancellationToken::new(),
                phase: jobs::Phase::Tick,
            })
            .await
            .expect("worker");
        };
        let mut owner_tx = store.write(&owner, &f).await.expect("write");
        let Output::Pending(bad) = owner_tx
            .external_owner(&svc, Op::Wake, &json!({"botId":"b"}))
            .await
            .expect("ticket")
        else {
            panic!("bad ticket")
        };
        owner_tx.commit().await.expect("commit");
        db.seed(&store,&owner,&f,&format!("UPDATE app.external_wakes SET envelope='invalid' WHERE wid=app.current_wid() AND id='{bad}'")).await;
        let mut tx = store.write(&owner, &f).await.expect("write");
        let Output::Pending(good) = tx
            .external_owner(&svc, Op::Wake, &json!({"botId":"b"}))
            .await
            .expect("ticket")
        else {
            panic!("ticket")
        };
        tx.commit().await.expect("commit");
        run().await;
        let mut tx = store.write(&owner, &f).await.expect("read");
        for (receipt, ok) in [(&bad, false), (&good, true)] {
            assert_eq!(
                tx.wake_result(receipt, None)
                    .await
                    .expect("lookup")
                    .expect("settled")["ok"],
                ok
            );
        }
        drop(tx);
        for (url, method, reason) in [
            (
                "https://private.example/",
                "GET",
                "不允许访问本机或私有网络地址",
            ),
            (
                "https://fixture.example/downgrade",
                "GET",
                "不允许从 HTTPS 降级重定向到 HTTP",
            ),
            ("https://[2606:4700:4700::1111]/test", "HEAD", ""),
            ("https://fixture.example/connect-timeout", "GET", "请求超时"),
            ("https://fixture.example/timeout", "GET", "unknown"),
        ] {
            let ctx = context(db.wid, actor.clone()).await;
            let mut tx = store.write(&ctx, &f).await.expect("write");
            let req = Request {
                op: Op::Fetch,
                object: String::new(),
                sub: String::new(),
                data: json!({"url":url,"method":method,"body":"must not be sent"}),
            };
            let Output::Pending(ticket) = tx.external_api(&svc, &auth, &req).await.expect("queue")
            else {
                panic!("pending")
            };
            tx.commit().await.expect("commit");
            run().await;
            let mut tx = store.write(&ctx, &f).await.expect("read");
            let result = tx.external_fetch_result(&svc, &ticket, &auth).await;
            match reason {
                "" => assert_eq!(result.expect("received").expect("response")["text"], ""),
                "unknown" => assert_eq!(result, Err(CoreError::UnknownEffect)),
                message => assert_eq!(result.expect_err("refusal").public().message, message),
            }
            drop(tx);
            let unknown: bool = sqlx::query_scalar(
                "SELECT state='unknown' FROM app.outbox
                WHERE wid=$1 AND payload_ref=$2 AND kind='external.wake'",
            )
            .bind(db.wid)
            .bind(&ticket)
            .fetch_one(&db.admin)
            .await
            .expect("outbox");
            assert_eq!(unknown, reason == "unknown");
        }
        // Start a real online wait, then release it after the first check.
        let waiting = Run {
            state: &state,
            ctx: &owner,
            call: &call(),
            external: &ext,
            svc: ext.services(&key),
        };
        let r = Request {
            op: Op::Wake,
            object: String::new(),
            sub: String::new(),
            data: json!({"deviceId":"offline","waitOnlineMs":15000.0}),
        };
        let sent = || Output::Json(json!({"ok":true,"detail":"已发送"}));
        let cancel = async {
            sleep(Duration::from_millis(100)).await;
            db.seed(&store,&owner,&f,"INSERT INTO app.external_holds VALUES(app.current_wid(),'offline','b',jsonb_build_object('release',true))").await;
        };
        let (answer, ()) = timeout(Duration::from_secs(2), async {
            tokio::join!(waiting.complete(&r, None, sent()), cancel)
        })
        .await
        .expect("cancel before deadline");
        let Output::Json(v) = answer.expect("cancel") else {
            panic!("cancelled")
        };
        assert_eq!(v, json!({"ok":false,"detail":"唤醒已取消","online":false}));
        db.seed(
            &store,
            &owner,
            &f,
            "DELETE FROM app.external_holds WHERE wid=app.current_wid()",
        )
        .await;
        state.shutdown.cancel();
        assert!(matches!(
            timeout(Duration::from_secs(1), waiting.complete(&r, None, sent())).await,
            Ok(Err(CoreError::StaleFence))
        ));
    }
    isolated(scenario).await;
}

#[test]
fn external_readable_mime_rejects_binary_containers_and_media() {
    for allowed in [
        "image/png",
        "image/jpeg",
        "image/webp",
        "image/gif",
        "text/plain",
        "text/markdown; charset=utf-8",
        "application/json",
        "application/octet-stream",
    ] {
        assert!(external_readable_mime(allowed), "{allowed}");
    }
    for denied in [
        "video/mp4",
        "video/webm",
        "audio/mpeg",
        "application/pdf",
        "application/zip",
        "application/vnd.rar",
        "application/x-7z-compressed",
        "application/x-tar",
        "application/gzip",
        "application/x-bzip2",
        "application/x-xz",
    ] {
        assert!(!external_readable_mime(denied), "{denied}");
    }
}

#[tokio::test]
async fn external_bot_reads_and_downloads_remote_oss_attachments_with_recheck_and_bounds() {
    use axum::{body::Bytes, extract::State, http::StatusCode, http::Uri};
    use base64::{Engine, engine::general_purpose::STANDARD};
    use core_domain::{legacy_crypto::WorkspaceCipher, legacy_digest::hash};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Barrier;

    #[derive(Default)]
    struct StubOss {
        objects: Mutex<HashMap<String, Bytes>>,
        gets: AtomicUsize,
        gate: Mutex<Option<(String, Arc<Barrier>, Arc<Barrier>)>>,
    }

    async fn stub_oss(
        State(srv): State<Arc<StubOss>>,
        method: Method,
        uri: Uri,
        body: Bytes,
    ) -> (StatusCode, Bytes) {
        let key = uri.path().trim_start_matches('/').to_owned();
        match method {
            Method::PUT => {
                srv.objects.lock().expect("objects").insert(key, body);
                (StatusCode::OK, Bytes::new())
            }
            Method::GET => {
                srv.gets.fetch_add(1, Ordering::SeqCst);
                let hold = {
                    let mut slot = srv.gate.lock().expect("gate");
                    if slot.as_ref().is_some_and(|(target, _, _)| target == &key) {
                        slot.take()
                    } else {
                        None
                    }
                };
                if let Some((_, entered, release)) = hold {
                    entered.wait().await;
                    release.wait().await;
                }
                match srv.objects.lock().expect("objects").get(&key).cloned() {
                    Some(data) => (StatusCode::OK, data),
                    None => (StatusCode::NOT_FOUND, Bytes::new()),
                }
            }
            _ => (StatusCode::METHOD_NOT_ALLOWED, Bytes::new()),
        }
    }

    async fn scenario(db: Database) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let stub = Arc::new(StubOss::default());
        let mut oss = crate::domains::attachments::oss::Oss::new(
            "workspace",
            "oss-cn-test.aliyuncs.com",
            "test".into(),
            "example".into(),
            "fixture".into(),
        )
        .expect("oss");
        crate::domains::attachments::oss::localhost(&mut oss, listener.local_addr().expect("addr"));
        let server = tokio::spawn({
            let router = axum::Router::new()
                .route("/{*path}", axum::routing::any(stub_oss))
                .with_state(stub.clone());
            async move { axum::serve(listener, router).await.expect("serve") }
        });

        let store = db.store().await;
        let owner = context(db.wid, Principal::User("local-owner".into())).await;
        let actor = Principal::ExternalBot("ext1".into());
        let fence = owner.claim(&store, &call()).await.expect("fence");
        let cipher = WorkspaceCipher::from_root(&[7; 32], None).expect("cipher");
        let mut files = crate::domains::attachments::tests::fixture_files(owner.clone());
        let oss_ref = crate::domains::attachments::oss::Oss::new(
            "workspace",
            "oss-cn-test.aliyuncs.com",
            "test".into(),
            "example".into(),
            "fixture".into(),
        )
        .expect("oss_ref");
        files.objects = Some(oss);

        let state = AppState::new(
            CancellationToken::new(),
            Config {
                core_id: "test".into(),
                now: SystemTime::now,
            },
            store.clone(),
            Arc::new(Owner(db.wid, actor)),
        )
        .with_service(VaultKey::from_root(&[9; 32], None).expect("vault"))
        .with_service(files)
        .with_service(External {
            port: Box::new(Fake::new(true)),
            reader: Box::new(Fake::new(true)),
            transport: Box::new(Fake::new(true)),
            origin: "https://test.example".into(),
            groups: None,
            signals: Signals::default(),
        });

        let auth = sha("nbext_fixture");
        let id_local = "11111111-1111-4111-8111-111111111111";
        let id_remote = "22222222-2222-4222-8222-222222222222";
        let id_png = "33333333-3333-4333-8333-333333333333";
        let id_zip = "44444444-4444-4444-8444-444444444444";
        let id_mem_ws = "55555555-5555-4555-8555-555555555555";
        let id_mem_l3 = "66666666-6666-4666-8666-666666666666";
        let id_forgotten = "77777777-7777-4777-8777-777777777777";
        let id_other = "88888888-8888-4888-8888-888888888888";
        let id_foreign = "99999999-9999-4999-8999-999999999999";

        let txt_bytes = b"hello remote oss attachment";
        let png_bytes = b"\x89PNG\r\n\x1a\npng-payload";
        let zip_bytes = b"PK\x03\x04zip-payload";

        let seal = |bytes: &[u8]| {
            let ct = cipher.encrypt(&STANDARD.encode(bytes)).expect("encrypt");
            let digest = hash(&ct);
            (ct, digest)
        };
        let (ct_local, _) = seal(txt_bytes);
        let (ct_remote, dig_remote) = seal(txt_bytes);
        let (ct_png, dig_png) = seal(png_bytes);
        let (ct_zip, dig_zip) = seal(zip_bytes);
        let (ct_ws, dig_ws) = seal(b"shared memory text");
        let (ct_l3, dig_l3) = seal(b"private l3 secret");
        let (ct_for, dig_for) = seal(b"forgotten secret");
        let (ct_other, dig_other) = seal(b"other bot secret");
        let (ct_foreign, dig_foreign) = seal(b"foreign workspace object");

        for (id, ct) in [
            (id_remote, &ct_remote),
            (id_png, &ct_png),
            (id_zip, &ct_zip),
            (id_mem_ws, &ct_ws),
            (id_mem_l3, &ct_l3),
            (id_forgotten, &ct_for),
            (id_other, &ct_other),
        ] {
            let key = oss_ref.key(id).expect("key");
            stub.objects
                .lock()
                .expect("put")
                .insert(key, Bytes::from(ct.clone().into_bytes()));
        }
        let foreign_key = format!("nexbot/attachments/v1/{}/{id_foreign}.enc", "f".repeat(64));
        stub.objects
            .lock()
            .expect("put")
            .insert(foreign_key.clone(), Bytes::from(ct_foreign.into_bytes()));

        db.seed(
            &store,
            &owner,
            &fence,
            &format!(
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                 INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES
                    (app.current_wid(),'ext1','personal','local-owner','active'),
                    (app.current_wid(),'other','personal','local-owner','active');
                 INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at) VALUES
                    (app.current_wid(),'ext1','muse','{auth}',1,1);
                 INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq) VALUES
                    (app.current_wid(),'ext1','local-owner',3),
                    (app.current_wid(),'other','local-owner',2);
                 INSERT INTO app.conversations(wid,id,workspace_id,owner_user_id,bot_id,title,status,created_at) VALUES
                    (app.current_wid(),'c1','personal','local-owner','ext1','dm','open',1);
                 INSERT INTO app.tasks(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,status,created_at,deadline_at,ended_at) VALUES
                    (app.current_wid(),'t-ok','personal','local-owner','ext1','c1','succeeded',1,100,2),
                    (app.current_wid(),'t-for','personal','local-owner','ext1','c1','succeeded',1,100,2);
                 INSERT INTO app.memory_forgotten_tasks(wid,task_id) VALUES(app.current_wid(),'t-for');
                 INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,task_id,created_ms) VALUES
                    (app.current_wid(),'m-ok','ext1','local-owner',1,'user','message','k1',
                     '[a](/api/attachments/{id_local}) [b](/api/attachments/{id_remote}) [c](/api/attachments/{id_png}) [d](/api/attachments/{id_zip}) [f](/api/attachments/{id_foreign})','t-ok',1),
                    (app.current_wid(),'m-for','ext1','local-owner',2,'user','message','k2','[x](/api/attachments/{id_forgotten})','t-for',2),
                    (app.current_wid(),'m-other','other','local-owner',1,'user','message','k3','[o](/api/attachments/{id_other})',NULL,3);
                 INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,bot_id,title,storage_key,content_hash,source_json,status,created_at,updated_at,access_level) VALUES
                    (app.current_wid(),'doc-ws','personal','local-owner','workspace',NULL,'共享','memory/doc-ws',repeat('a',64),'{{}}','active',1,1,'L1'),
                    (app.current_wid(),'doc-l3','personal','local-owner','workspace',NULL,'私密','memory/doc-l3',repeat('b',64),'{{}}','active',1,1,'L3');
                 INSERT INTO app.memory_content(wid,document_id,content) VALUES
                    (app.current_wid(),'doc-ws','共享附件 /api/attachments/{id_mem_ws}'),
                    (app.current_wid(),'doc-l3','私密附件 /api/attachments/{id_mem_l3}');
                 INSERT INTO app.chat_attachments(wid,id,bot_id,session_id,name,mime,size,created_at,message_id) VALUES
                    (app.current_wid(),'{id_local}','ext1','s1','note.txt','application/octet-stream',{},1,'m-ok'),
                    (app.current_wid(),'{id_remote}','ext1','s1','note.txt','application/octet-stream',{},1,'m-ok'),
                    (app.current_wid(),'{id_png}','ext1','s1','pic.png','image/png',{},1,'m-ok'),
                    (app.current_wid(),'{id_zip}','ext1','s1','pkg.zip','application/zip',{},1,'m-ok'),
                    (app.current_wid(),'{id_mem_ws}','ext1','memory:doc-ws','ws.txt','text/plain',18,1,NULL),
                    (app.current_wid(),'{id_mem_l3}','ext1','memory:doc-l3','l3.txt','text/plain',17,1,NULL),
                    (app.current_wid(),'{id_forgotten}','ext1','s1','for.txt','text/plain',16,1,'m-for'),
                    (app.current_wid(),'{id_other}','other','s1','other.txt','text/plain',16,1,'m-other'),
                    (app.current_wid(),'{id_foreign}','ext1','s1','foreign.txt','text/plain',24,1,'m-ok');
                 INSERT INTO app.attachment_bytes(wid,id,ciphertext) VALUES
                    (app.current_wid(),'{id_local}','{ct_local}');
                 INSERT INTO app.attachment_objects(wid,attachment_id,object_key,ciphertext_hash) VALUES
                    (app.current_wid(),'{id_remote}','{}','{dig_remote}'),
                    (app.current_wid(),'{id_png}','{}','{dig_png}'),
                    (app.current_wid(),'{id_zip}','{}','{dig_zip}'),
                    (app.current_wid(),'{id_mem_ws}','{}','{dig_ws}'),
                    (app.current_wid(),'{id_mem_l3}','{}','{dig_l3}'),
                    (app.current_wid(),'{id_forgotten}','{}','{dig_for}'),
                    (app.current_wid(),'{id_other}','{}','{dig_other}'),
                    (app.current_wid(),'{id_foreign}','{foreign_key}','{dig_foreign}');",
                txt_bytes.len(),
                txt_bytes.len(),
                png_bytes.len(),
                zip_bytes.len(),
                oss_ref.key(id_remote).unwrap(),
                oss_ref.key(id_png).unwrap(),
                oss_ref.key(id_zip).unwrap(),
                oss_ref.key(id_mem_ws).unwrap(),
                oss_ref.key(id_mem_l3).unwrap(),
                oss_ref.key(id_forgotten).unwrap(),
                oss_ref.key(id_other).unwrap(),
            ),
        )
        .await;

        let app = crate::router(state.clone());
        let call_http = |method: &'static str, route: String, body: String| {
            let app = app.clone();
            async move {
                let res = app
                    .oneshot(
                        Http::builder()
                            .method(method)
                            .uri(route)
                            .header("authorization", "Bearer nbext_fixture")
                            .body(Body::from(body))
                            .expect("req"),
                    )
                    .await
                    .expect("res");
                let status = res.status().as_u16();
                let headers = res.headers().clone();
                let bytes = to_bytes(res.into_body(), 65536).await.expect("body");
                (status, headers, bytes)
            }
        };

        // Local and remote OSS downloads and reads return identical semantics.
        let (st_l, hdr_l, bytes_l) = call_http(
            "GET",
            format!("/api/ext/v1/attachments/{id_local}"),
            String::new(),
        )
        .await;
        let (st_r, hdr_r, bytes_r) = call_http(
            "GET",
            format!("/api/ext/v1/attachments/{id_remote}"),
            String::new(),
        )
        .await;
        assert_eq!((st_l, st_r), (200, 200));
        assert_eq!(bytes_l.as_ref(), txt_bytes);
        assert_eq!(bytes_r.as_ref(), txt_bytes);
        assert_eq!(hdr_l[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(hdr_r[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(hdr_r[header::CACHE_CONTROL], "no-store");

        let (st_rl, _, json_l) = call_http(
            "GET",
            format!("/api/ext/v1/attachments/{id_local}/read"),
            String::new(),
        )
        .await;
        let (st_rr, _, json_r) = call_http(
            "GET",
            format!("/api/ext/v1/attachments/{id_remote}/read"),
            String::new(),
        )
        .await;
        assert_eq!((st_rl, st_rr), (200, 200));
        // Equal contents, distinct attachment identities. Check the full
        // response for each backend, including the ID used in its request.
        for (id, body) in [(id_local, json_l), (id_remote, json_r)] {
            let file: Value = serde_json::from_slice(&body).expect("text attachment");
            assert_eq!(
                file,
                json!({
                    "id": id,
                    "name": "note.txt",
                    "mime": "application/octet-stream",
                    "size": txt_bytes.len(),
                    "isImage": false,
                    "text": ext::material("note.txt", "hello remote oss attachment"),
                })
            );
        }

        // Remote OSS PNG read via HTTP and MCP nex_attachment_read.
        let (st_png, _, png_json) = call_http(
            "GET",
            format!("/api/ext/v1/attachments/{id_png}/read"),
            String::new(),
        )
        .await;
        assert_eq!(st_png, 200);
        let png_val: Value = serde_json::from_slice(&png_json).expect("png json");
        assert_eq!(png_val["isImage"], true);
        assert_eq!(png_val["dataBase64"], STANDARD.encode(png_bytes));

        let (st_mcp, _, mcp_body) = call_http(
            "POST",
            "/api/ext/v1/mcp".into(),
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {"name": "nex_attachment_read", "arguments": {"attachmentId": id_png}}
            })
            .to_string(),
        )
        .await;
        assert_eq!(st_mcp, 200);
        let mcp_val: Value = serde_json::from_slice(&mcp_body).expect("mcp json");
        assert_eq!(mcp_val["result"]["content"][1]["type"], "image");
        assert_eq!(
            mcp_val["result"]["content"][1]["data"],
            STANDARD.encode(png_bytes)
        );

        // D27 workspace L1 memory is readable; L3 private, forgotten task, and other bot are denied.
        let (st_ws, _, bytes_ws) = call_http(
            "GET",
            format!("/api/ext/v1/attachments/{id_mem_ws}"),
            String::new(),
        )
        .await;
        assert_eq!(st_ws, 200);
        assert_eq!(bytes_ws.as_ref(), b"shared memory text");

        let gets_before = stub.gets.load(Ordering::SeqCst);
        for denied_id in [id_mem_l3, id_forgotten, id_other, id_foreign] {
            let (st, _, err_body) = call_http(
                "GET",
                format!("/api/ext/v1/attachments/{denied_id}"),
                String::new(),
            )
            .await;
            assert_eq!(st, 400, "{denied_id}");
            let text = String::from_utf8_lossy(&err_body);
            assert!(!text.contains("aliyuncs.com") && !text.contains("OSSAccessKeyId"));
        }
        // Denied sources and foreign workspace keys must never touch OSS.
        assert_eq!(stub.gets.load(Ordering::SeqCst), gets_before);

        // Archive /read is rejected before any OSS fetch, while download succeeds.
        let (st_zip_read, _, _) = call_http(
            "GET",
            format!("/api/ext/v1/attachments/{id_zip}/read"),
            String::new(),
        )
        .await;
        assert_eq!(st_zip_read, 400);
        assert_eq!(stub.gets.load(Ordering::SeqCst), gets_before);
        let (st_zip_dl, _, bytes_zip) = call_http(
            "GET",
            format!("/api/ext/v1/attachments/{id_zip}"),
            String::new(),
        )
        .await;
        assert_eq!(st_zip_dl, 200);
        assert_eq!(bytes_zip.as_ref(), zip_bytes);

        // Token revoked while remote OSS GET is in flight must be rejected before returning bytes.
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        *stub.gate.lock().expect("gate") = Some((
            oss_ref.key(id_remote).unwrap(),
            entered.clone(),
            release.clone(),
        ));
        let inflight = call_http(
            "GET",
            format!("/api/ext/v1/attachments/{id_remote}"),
            String::new(),
        );
        let revoke = async {
            entered.wait().await;
            db.seed(
                &store,
                &owner,
                &fence,
                "UPDATE app.external_bots SET token_hash=repeat('0',64) WHERE wid=app.current_wid() AND bot_id='ext1'",
            )
            .await;
            release.wait().await;
        };
        let ((st_revoked, _, body_revoked), ()) = timeout(Duration::from_secs(3), async {
            tokio::join!(inflight, revoke)
        })
        .await
        .expect("revocation completes");
        assert_eq!(st_revoked, 401);
        assert!(!String::from_utf8_lossy(&body_revoked).contains("hello remote oss"));

        server.abort();
    }
    isolated(scenario).await;
}
