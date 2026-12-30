use super::*;
#[test]
fn object_records_and_tickets() {
    let tickets = oss::ImageTickets::new(&[3; 32]).unwrap();
    let now = now_ms();
    let ticket = tickets.issue("a", now);
    assert!(tickets.valid("a", &ticket, now));
    assert!(!tickets.valid("a", &ticket, now + 3600000));
    assert!(
        !oss::ImageTickets::new(&[4; 32])
            .unwrap()
            .valid("a", &ticket, now)
    );
    let key = [2; 32];
    let bytes = vec![42; 4097];
    let mut data = oss::cli_records(&bytes, &key, bytes.len(), true).unwrap();
    assert_eq!(data.len(), 4153);
    assert_eq!(
        oss::cli_records(&data[..4124], &key, 4096, false).unwrap(),
        bytes[..4096]
    );
    assert_eq!(
        oss::cli_records(&data, &key, bytes.len(), false).unwrap(),
        bytes
    );
    data[4140] ^= 1;
    assert!(oss::cli_records(&data, &key, bytes.len(), false).is_err());
    let a = storage("a");
    let b = storage("b");
    let path = a.key("abcd").unwrap();
    assert!(a.signed_get(&path).unwrap().contains("Signature="));
    assert!(b.signed_get(&path).is_err());
    assert!(a.form(&path, 55, now_ms() + 10000).unwrap()["policy"].is_string());
    assert!(a.key("../x").is_err());
    let legacy = a.key("legacy_file").unwrap();
    a.validate(&legacy).unwrap();
    assert!(!legacy.contains("legacy_file"));
    assert!(
        a.validate(&path.replace("abcd.enc", "legacy_file.enc"))
            .is_err()
    );
}
fn storage(core: &str) -> oss::Oss {
    oss::Oss::new(
        core,
        "oss-cn-test.aliyuncs.com",
        "test".into(),
        "example".into(),
        "fixture".into(),
    )
    .unwrap()
}

use axum::{
    body::{Bytes, to_bytes},
    http::{Request, StatusCode},
};
use core_domain::domains::sync_push::Pending;
use core_store::{
    ReadTx,
    events::EffectState,
    postgres::fixture::{call, isolated},
    test_support::workspace,
};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tower::ServiceExt;
use uuid::Uuid;
struct Proof(WorkspaceContext, AtomicBool);

pub(crate) fn fixture_files(ctx: WorkspaceContext) -> Files {
    let proof = Arc::new(Proof(ctx, AtomicBool::new(true)));
    Files {
        key: WorkspaceCipher::from_root(&[7; 32], None).unwrap(),
        objects: None,
        root: None,
        auth: proof.clone(),
        references: proof,
    }
}
impl crate::http::RequestAuth for Proof {
    fn authorize<'a>(
        &'a self,
        _: core_wire::public::RouteId,
        _: &'a axum::http::request::Parts,
        _: &'a Call,
    ) -> Pending<'a, WorkspaceContext> {
        Box::pin(async { Ok(self.0.clone()) })
    }
}
impl Authorization for Proof {
    fn recheck<'a>(&'a self, ctx: &'a WorkspaceContext, _: &'a Call) -> Pending<'a, ()> {
        Box::pin(async move {
            if ctx.wid() == self.0.wid() {
                Ok(())
            } else {
                Err(CoreError::Forbidden)
            }
        })
    }
}
impl References<PgRead, PgWrite> for Proof {
    fn visible<'a>(
        &'a self,
        _: &'a mut PgRead,
        r: &'a Record,
        b: Option<&'a str>,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            Ok(self.1.load(Ordering::SeqCst)
                && r.message.is_some()
                && b.is_none_or(|v| v == r.file.bot_id))
        })
    }
    fn sweep_retained<'a>(&'a self, _: &'a mut PgRead, row: &'a Record) -> Pending<'a, bool> {
        Box::pin(async { Ok(row.message.is_some()) })
    }
    fn retained<'a>(&'a self, _: &'a mut PgWrite, r: &'a Record) -> Pending<'a, bool> {
        Box::pin(async { Ok(r.message.is_some()) })
    }
    fn cli_object<'a>(&'a self, tx: &'a mut PgWrite, key: &'a str) -> Pending<'a, bool> {
        Box::pin(tx.cli_object(key))
    }
    fn snapshot<'a>(
        &'a self,
        _: &'a mut PgRead,
        _: Option<&'a str>,
        name: &'a str,
    ) -> Pending<'a, Option<Snapshot>> {
        Box::pin(async move {
            Ok((name == "snapshot.txt").then(|| Snapshot {
                origin: "device:read".into(),
                content: "old".into(),
                size: 3,
                updated: 123,
                truncated: false,
            }))
        })
    }
    fn tool<'a>(&'a self, _: &'a mut PgRead, id: &'a str) -> Pending<'a, Option<Tool>> {
        Box::pin(async move {
            Ok((id == "existing").then(|| Tool {
                title: "read".into(),
                status: "succeeded".into(),
                arguments: "{}".into(),
                created: 1,
                result: Some("ok".into()),
            }))
        })
    }
}
const SEED: &str = "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
 INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
 INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'b','personal','fixture','active')";
const MESSAGES: &str = "INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq)
    VALUES(app.current_wid(),'b','fixture',3);
 INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms)
    VALUES(app.current_wid(),'m','b','fixture',1,'user','message','first','fixture',1),
          (app.current_wid(),'message','b','fixture',2,'user','message','second','fixture',2)";
#[tokio::test]
async fn durable_multipart_and_concurrent_annotations() {
    async fn run(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let upload_id = Uuid::new_v4().to_string();
        let cipher = WorkspaceCipher::from_workspace_key(&[2; 32]).unwrap();
        let part = |index, digest: &str| Upload {
            file: core_wire::domains::attachments::File {
                id: upload_id.clone(),
                name: "sample.zip".into(),
                mime: "application/zip".into(),
                size: (PART + 1) as i64,
                bot_id: "b".into(),
            },
            ciphertext: cipher.encrypt("YQ==").unwrap(),
            part: Some(Part {
                index,
                count: 2,
                digest: digest.into(),
            }),
        };
        let mut tx = store.write(&ctx, &f).await.unwrap();
        for _ in 0..2 {
            assert!(matches!(
                tx.save_attachment(part(0, "a"), "s", None).await.unwrap(),
                ArchiveResult::Next { next_part: 1 }
            ))
        }
        assert!(
            tx.save_attachment(part(0, "different"), "s", None)
                .await
                .is_err()
        );
        assert!(
            tx.save_attachment(part(1, "b"), "other", None)
                .await
                .is_err()
        );
        tx.commit().await.unwrap();
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE boot IS NOT NULL").execute(&db.admin).await.unwrap();
        let store = db.fresh_store().await;
        let f = ctx.claim(&store, &call()).await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        for _ in 0..2 {
            assert!(matches!(
                tx.save_attachment(part(1, "b"), "s", None).await.unwrap(),
                ArchiveResult::Complete { .. }
            ))
        }
        assert!(
            matches!(tx.attachment_blob(&upload_id).await.unwrap(),Blob::Local(v) if v.len()==2)
        );
        tx.commit().await.unwrap();
        let annotate = |body: &'static str| {
            let store = store.clone();
            let ctx = ctx.clone();
            let f = f.clone();
            async move {
                let key = WorkspaceCipher::from_workspace_key(&[42; 32]).unwrap();
                let mut tx = store.write(&ctx, &f).await.unwrap();
                let note = Annotation {
                    id: "n".into(),
                    body: body.into(),
                    start: 1,
                    end: 2,
                };
                let result = tx
                    .change_annotation("b", "rev", None, note, false, &key)
                    .await;
                if result.is_ok() {
                    tx.commit().await.unwrap();
                }
                result
            }
        };
        let (a, b) = tokio::join!(annotate("one"), annotate("two"));
        assert_ne!(a.is_ok(), b.is_ok());
        assert!(db.other.read(&ctx).await.is_err());
    }
    isolated(run).await
}
#[derive(Default)]
struct LocalOss {
    data: Mutex<Option<Bytes>>,
    retry: AtomicBool,
    lose_put: AtomicBool,
    lose_delete: AtomicBool,
    limited: AtomicUsize,
    puts: Mutex<Vec<(String, String)>>,
    deletes: AtomicUsize,
}
async fn object(
    State(server): State<Arc<LocalOss>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, Bytes) {
    assert!(
        headers["authorization"]
            .to_str()
            .unwrap()
            .starts_with("OSS example:")
    );
    let mut slot = server.data.lock().unwrap();
    match method {
        Method::PUT => {
            assert_eq!(headers["x-oss-forbid-overwrite"], "true");
            assert_eq!(headers["x-oss-object-acl"], "private");
            assert!(headers.contains_key("content-md5"));
            server.puts.lock().unwrap().push((
                uri.path().to_owned(),
                hash(std::str::from_utf8(&body).unwrap()),
            ));
            if server.lose_put.swap(false, Ordering::SeqCst) {
                return (StatusCode::BAD_GATEWAY, Bytes::new());
            }
            if server
                .limited
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_sub(1))
                .is_ok()
            {
                return (StatusCode::TOO_MANY_REQUESTS, Bytes::new());
            }
            if slot.is_some() {
                return (StatusCode::CONFLICT, Bytes::new());
            }
            *slot = Some(body);
            (StatusCode::OK, Bytes::new())
        }
        Method::GET => match slot.clone() {
            Some(b) => (StatusCode::OK, b),
            None => (StatusCode::NOT_FOUND, Bytes::new()),
        },
        Method::DELETE if server.lose_delete.swap(false, Ordering::SeqCst) => {
            (StatusCode::SERVICE_UNAVAILABLE, Bytes::new())
        }
        Method::DELETE if !server.retry.swap(true, Ordering::SeqCst) => {
            (StatusCode::TOO_MANY_REQUESTS, Bytes::new())
        }
        Method::DELETE => {
            server.deletes.fetch_add(1, Ordering::SeqCst);
            *slot = None;
            (StatusCode::NO_CONTENT, Bytes::new())
        }
        _ => panic!("unexpected method"),
    }
}
#[tokio::test]
async fn isolated_oss_range_withdraw_and_retry() {
    async fn run(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store, &ctx, &f, MESSAGES).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = Arc::new(LocalOss::default());
        let mut oss = storage("workspace");
        oss::localhost(&mut oss, listener.local_addr().unwrap());
        let local = axum::Router::new()
            .route("/{*path}", axum::routing::any(object))
            .with_state(server.clone());
        let service = tokio::spawn(async move { axum::serve(listener, local).await.unwrap() });
        let proof = Arc::new(Proof(ctx.clone(), AtomicBool::new(true)));
        let app = AppState::new(
            Default::default(),
            crate::http::Config {
                core_id: "public".into(),
                now: std::time::SystemTime::now,
            },
            store.clone(),
            proof.clone(),
        )
        .with_service(Files {
            key: WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap(),
            objects: Some(oss),
            root: None,
            auth: proof.clone(),
            references: proof.clone(),
        });
        let router = crate::http::router(&[ROUTES], app.clone());
        let request=Request::post("/api/attachments").body(Body::from(json!({"name":"sample.mp4","botId":"b","data":STANDARD.encode(b"\0\0\0\x0cftypisom")}).to_string())).unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let value: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(status, 200, "{value}");
        let id = value["id"].as_str().unwrap();
        let url = format!("/api/attachments/{id}?preview=1");
        let get = || {
            Request::get(&url)
                .header("range", "bytes=-4")
                .body(Body::empty())
                .unwrap()
        };
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.bind_attachments(&[id.into()], "b", "fixture", "m")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let response = router.clone().oneshot(get()).await.unwrap();
        assert_eq!(response.status(), 206);
        assert_eq!(response.headers()["content-range"], "bytes 8-11/12");
        assert_eq!(
            to_bytes(response.into_body(), 64).await.unwrap().as_ref(),
            b"isom"
        );
        let head = router
            .clone()
            .oneshot(Request::head(&url).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(head.status(), 200);
        assert_eq!(head.headers()["content-length"], "12");
        assert!(to_bytes(head.into_body(), 100).await.unwrap().is_empty());
        let cached = router
            .clone()
            .oneshot(
                Request::get(&url)
                    .header("if-none-match", format!("\"{id}\""))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cached.status(), 304);
        db.seed(
            &store,
            &ctx,
            &f,
            "UPDATE app.chat_attachments SET mime='Video/X-M4V; codecs=avc1'",
        )
        .await;
        assert_eq!(router.clone().oneshot(get()).await.unwrap().status(), 206);
        proof.1.store(false, Ordering::SeqCst);
        assert_eq!(router.clone().oneshot(get()).await.unwrap().status(), 400);
        let files = app.service::<Files>().unwrap();
        let key = files.objects.as_ref().unwrap().key(id).unwrap();
        objects::sweep(jobs::Run {
            state: app.clone(),
            context: ctx.clone(),
            fence: f.clone(),
            stop: Default::default(),
            phase: jobs::Phase::Recover,
        })
        .await
        .unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.withdraw_attachment(id).await.unwrap();
        tx.commit().await.unwrap();
        let drain = || {
            objects::drain(jobs::Run {
                state: app.clone(),
                context: ctx.clone(),
                fence: f.clone(),
                stop: Default::default(),
                phase: jobs::Phase::Tick,
            })
        };
        drain().await.unwrap();
        let effect = object_effect(DELETE, &key).unwrap();
        assert!(matches!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .effect_state(&effect)
                .await
                .unwrap(),
            Some(EffectState::Ready)
        ));
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(
            tx.claim_object_at(&effect, now_ms() + 55000)
                .await
                .unwrap()
                .is_none()
        );
        let retry = tx
            .claim_object_at(&effect, now_ms() + 65000)
            .await
            .unwrap()
            .unwrap();
        tx.commit().await.unwrap();
        objects::execute(
            &app,
            &ctx,
            &f,
            &files,
            files.objects.as_ref().unwrap(),
            retry,
            &app.shutdown,
        )
        .await
        .unwrap();
        assert!(matches!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .effect_state(&effect)
                .await
                .unwrap(),
            Some(EffectState::Sent)
        ));
        assert!(server.data.lock().unwrap().is_none());
        // The remote has the bytes but the process lost the PUT response. Only
        // a matching authenticated body may reconcile the attempt.
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let input = upload(
            &json!({"botId":"b","name":"retry.txt","data":"YQ=="}),
            &files.key,
        )
        .unwrap();
        let recovered = input.file.id.clone();
        let key = files.objects.as_ref().unwrap().key(&recovered).unwrap();
        let payload = input.ciphertext.clone();
        tx.save_attachment(input, "fixture", Some(&key))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let effect = object_effect(PUT, &key).unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let attempt = tx.claim_object(&effect).await.unwrap().unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.sending(&attempt).await.unwrap();
        tx.commit().await.unwrap();
        let digest = hash(&payload);
        *server.data.lock().unwrap() = Some(payload.into());
        for _ in 0..2 {
            store
                .register_result(&ctx, &f, &ObjectResult(&attempt, Applied::Unknown))
                .await
                .unwrap();
        }
        assert_eq!(
            store
                .register_result(&ctx, &f, &ObjectResult(&attempt, Applied::Retry))
                .await,
            Err(CoreError::InputMismatch)
        );
        objects::sweep(jobs::Run {
            state: app.clone(),
            context: ctx.clone(),
            fence: f.clone(),
            stop: Default::default(),
            phase: jobs::Phase::Recover,
        })
        .await
        .unwrap();
        let probe = ObjectProbe {
            attempt: &attempt,
            remote: Some(&digest),
            verified: Some(&recovered),
            references: files.references.as_ref(),
        };
        store.register_result(&ctx, &f, &probe).await.unwrap();
        assert_eq!(
            store
                .register_result(
                    &ctx,
                    &f,
                    &ObjectProbe {
                        remote: None,
                        ..probe
                    }
                )
                .await,
            Err(CoreError::InputMismatch)
        );
        let mut read = store.read(&ctx).await.unwrap();
        assert!(matches!(
            read.effect_state(&effect).await.unwrap(),
            Some(EffectState::Sent)
        ));
        assert!(matches!(
            read.attachment_blob(&recovered).await.unwrap(),
            Blob::Remote { .. }
        ));
        service.abort()
    }
    isolated(run).await
}
#[test]
fn validation_and_range() {
    let input = json!({"name":"sample.zip","size":4,"part":0,"botId":"b","uploadId":Uuid::new_v4(),"data":"UEsDBA=="});
    let cipher = WorkspaceCipher::from_workspace_key(&[3; 32]).unwrap();
    assert!(archive(&input, &cipher).is_ok());
    let mut bad = input;
    bad["data"] = json!("YWJjZA==");
    assert!(archive(&bad, &cipher).is_err());
    assert_eq!(byte_range(Some("bytes=1-2,4-5"), 12), Range::Full);
    assert_eq!(byte_range(Some("bytes=1-"), 12), Range::Part(1, 11));
    assert_eq!(byte_range(Some("bytes=99-"), 12), Range::Invalid);
    assert_eq!(byte_range(Some("bytes=-0"), 12), Range::Invalid);
}

#[tokio::test]
async fn lost_multipart_and_delete_replies_recover_without_reencrypting() {
    async fn run(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = Arc::new(LocalOss::default());
        let mut oss = storage("workspace");
        oss::localhost(&mut oss, listener.local_addr().unwrap());
        let local = axum::Router::new()
            .route("/{*path}", axum::routing::any(object))
            .with_state(server.clone());
        let service = tokio::spawn(async move { axum::serve(listener, local).await.unwrap() });
        let proof = Arc::new(Proof(ctx.clone(), AtomicBool::new(true)));
        let app = AppState::new(
            Default::default(),
            crate::http::Config {
                core_id: "public".into(),
                now: std::time::SystemTime::now,
            },
            store.clone(),
            proof.clone(),
        )
        .with_service(Files {
            key: WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap(),
            objects: Some(oss),
            root: None,
            auth: proof.clone(),
            references: proof,
        });
        let files = app.service::<Files>().unwrap();
        let oss = files.objects.as_ref().unwrap();
        let id = Uuid::new_v4().to_string();
        let key = oss.key(&id).unwrap();
        let put = object_effect(PUT, &key).unwrap();
        let delete = object_effect(DELETE, &key).unwrap();
        let run = || jobs::Run {
            state: app.clone(),
            context: ctx.clone(),
            fence: f.clone(),
            stop: Default::default(),
            phase: jobs::Phase::Tick,
        };
        let mut tx = store.write(&ctx, &f).await.unwrap();
        for index in 0..2 {
            let input = Upload {
                file: core_wire::domains::attachments::File {
                    id: id.clone(),
                    name: "fixture.zip".into(),
                    mime: "application/zip".into(),
                    size: (PART + 1) as i64,
                    bot_id: "b".into(),
                },
                ciphertext: files
                    .key
                    .encrypt(if index == 0 { "YWJj" } else { "ZA==" })
                    .unwrap(),
                part: Some(Part {
                    index,
                    count: 2,
                    digest: format!("part{index}"),
                }),
            };
            tx.save_attachment(input, "fixture", Some(&key))
                .await
                .unwrap();
        }
        let cursor = tx.commit().await.unwrap().cursor;
        server.lose_put.store(true, Ordering::SeqCst);
        let stopped = run();
        stopped.stop.cancel();
        objects::drain(stopped).await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let pending = tx.claim_object(&put).await.unwrap().unwrap();
        tx.commit().await.unwrap();
        let stop = tokio_util::sync::CancellationToken::new();
        stop.cancel();
        objects::execute(&app, &ctx, &f, &files, oss, pending, &stop)
            .await
            .unwrap();
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .effect_state(&put)
                .await
                .unwrap(),
            Some(EffectState::Ready)
        );
        assert!(server.puts.lock().unwrap().is_empty());
        objects::drain(run()).await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        assert_eq!(
            read.effect_state(&put).await.unwrap(),
            Some(EffectState::Unknown)
        );
        let frozen = read.wire_bytes(&id).await.unwrap();
        assert_eq!(*files.key.decrypt(&frozen).unwrap(), "YWJjZA==");
        drop(read);
        // Same plaintext, different authenticated envelope is not proof.
        *server.data.lock().unwrap() = Some(files.key.encrypt("YWJjZA==").unwrap().into());
        objects::sweep(run()).await.unwrap();
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .effect_state(&put)
                .await
                .unwrap(),
            Some(EffectState::Unknown)
        );
        *server.data.lock().unwrap() = None;
        db.seed(
            &store,
            &ctx,
            &f,
            "UPDATE app.attachment_probe SET next_check=0",
        )
        .await;
        objects::sweep(run()).await.unwrap();
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .effect_state(&put)
                .await
                .unwrap(),
            Some(EffectState::Ready)
        );
        server.limited.store(7, Ordering::SeqCst);
        for minutes in [1, 2, 4, 8, 16, 32, 60, 60] {
            // Advance only the eligibility clock. Every transition still uses the
            // real lease, guard, attempt id and DB backoff trigger.
            let mut tx = store.write(&ctx, &f).await.unwrap();
            assert!(
                tx.claim_object_at(&put, now_ms() + minutes * 60000 - 10000)
                    .await
                    .unwrap()
                    .is_none()
            );
            let a = tx
                .claim_object_at(&put, now_ms() + minutes * 60000 + 10000)
                .await
                .unwrap()
                .unwrap();
            tx.commit().await.unwrap();
            if server.limited.load(Ordering::SeqCst) == 0 {
                // The initial request arrives late. The retry sees 409.
                *server.data.lock().unwrap() = Some(frozen.clone().into());
            }
            objects::execute(&app, &ctx, &f, &files, oss, a, &app.shutdown)
                .await
                .unwrap();
        }
        let puts = server.puts.lock().unwrap().clone();
        assert_eq!(puts.len(), 9);
        assert!(puts.iter().all(|p| p == &puts[0] && p.1 == hash(&frozen)));
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert_eq!(
            tx.effect_state(&put).await.unwrap(),
            Some(EffectState::Sent)
        );
        assert!(
            matches!(tx.attachment_blob(&id).await.unwrap(),Blob::Remote{digest,..} if digest==hash(&frozen))
        );
        assert!(tx.commit().await.unwrap().cursor == cursor);
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.withdraw_attachment(&id).await.unwrap();
        tx.commit().await.unwrap();
        server.lose_delete.store(true, Ordering::SeqCst);
        server.retry.store(true, Ordering::SeqCst);
        objects::drain(run()).await.unwrap();
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .effect_state(&delete)
                .await
                .unwrap(),
            Some(EffectState::Unknown)
        );
        objects::sweep(run()).await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let a = tx
            .claim_object_at(&delete, now_ms() + 65000)
            .await
            .unwrap()
            .unwrap();
        tx.commit().await.unwrap();
        server.lose_delete.store(true, Ordering::SeqCst);
        objects::execute(&app, &ctx, &f, &files, oss, a, &app.shutdown)
            .await
            .unwrap();
        // A restored reference cancels an ambiguous deletion.
        db.seed(&store,&ctx,&f,&format!("INSERT INTO app.chat_attachments(wid,id,name,mime,size,session_id,bot_id,created_at) VALUES(app.current_wid(),'{id}','restored.zip','application/zip',4,'fixture','b',floor(extract(epoch FROM clock_timestamp())*1000)::bigint);
        INSERT INTO app.attachment_objects VALUES(app.current_wid(),'{id}','{key}','{}')",hash(&frozen))).await;
        objects::sweep(run()).await.unwrap();
        objects::drain(run()).await.unwrap();
        assert_eq!(server.deletes.load(Ordering::SeqCst), 0);
        assert!(server.data.lock().unwrap().is_some());
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert_eq!(
            tx.effect_state(&delete).await.unwrap(),
            Some(EffectState::Failed)
        );
        tx.withdraw_attachment(&id).await.unwrap();
        tx.commit().await.unwrap();
        objects::drain(run()).await.unwrap();
        assert_eq!(server.deletes.load(Ordering::SeqCst), 1);
        assert!(server.data.lock().unwrap().is_none());
        service.abort();
    }
    isolated(run).await
}

#[tokio::test]
async fn blocked_uploads_do_not_starve_probes_or_deletions() {
    async fn run(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.pending_attachment_deletions(wid,object_key,created_at) SELECT app.current_wid(),i::text,i FROM generate_series(1,65) i").await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        for i in 1..=64 {
            let key = i.to_string();
            tx.enqueue(core_store::events::Effect {
                wid: db.wid,
                key: object_effect(PUT, &key).unwrap(),
                kind: PUT.into(),
                payload_ref: key,
                due_ms: i,
            })
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let batch = tx.claim_due(PUT, 64).await.unwrap();
        assert_eq!(batch.len(), 64);
        for attempt in &batch {
            tx.sending(attempt).await.unwrap();
        }
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        for attempt in &batch {
            tx.finish(attempt, core_store::postgres::Outcome::Unknown)
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.queue_deletions(now_ms()).await.unwrap();
        let deletions = tx.claim_due(DELETE, 64).await.unwrap();
        assert_eq!(deletions.len(), 1);
        assert_eq!(deletions[0].payload_ref, "65");
        tx.commit().await.unwrap();
        let at = now_ms();
        let mut seen = std::collections::HashSet::new();
        for _ in 0..4 {
            let page = store
                .read(&ctx)
                .await
                .unwrap()
                .unknown_objects(at)
                .await
                .unwrap();
            let competing = store
                .read(&ctx)
                .await
                .unwrap()
                .unknown_objects(at)
                .await
                .unwrap();
            let mut tx = store.write(&ctx, &f).await.unwrap();
            let probes = tx.reserve_object_probes(page).await.unwrap();
            assert_eq!(probes.len(), 16);
            for a in probes {
                assert!(seen.insert(a.payload_ref))
            }
            tx.commit().await.unwrap();
            let mut tx = store.write(&ctx, &f).await.unwrap();
            assert!(
                tx.reserve_object_probes(competing)
                    .await
                    .unwrap()
                    .is_empty()
            );
            tx.commit().await.unwrap();
        }
        assert_eq!(seen.len(), 64);
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .unknown_objects(at + 59999)
                .await
                .unwrap()
                .is_empty()
        );
        let page = store
            .read(&ctx)
            .await
            .unwrap()
            .unknown_objects(at + 60000)
            .await
            .unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert_eq!(tx.reserve_object_probes(page).await.unwrap().len(), 16);
        tx.commit().await.unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            "UPDATE app.attachment_probe SET checks=8,next_check=9223372036854775807",
        )
        .await;
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .unknown_objects(now_ms())
                .await
                .unwrap()
                .is_empty()
        );
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let key = object_effect(PUT, "12").unwrap();
        tx.resume_object_probe(&key).await.unwrap();
        tx.commit().await.unwrap();
        let page = store
            .read(&ctx)
            .await
            .unwrap()
            .unknown_objects(now_ms())
            .await
            .unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let resumed = tx.reserve_object_probes(page).await.unwrap();
        assert_eq!(resumed.len(), 1);
        assert_eq!(resumed[0].payload_ref, "12");
        assert_eq!(
            tx.effect_state(&key).await.unwrap(),
            Some(EffectState::Unknown)
        );
    }
    isolated(run).await
}
#[tokio::test]
async fn parallel_uploads_ignore_legacy_workspace_usage() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.chat_attachments(wid,id,name,mime,size)
             VALUES(app.current_wid(),'old','legacy','application/octet-stream',209715200)",
        )
        .await;
        let save = || async {
            let mut tx = store.write(&ctx, &f).await.unwrap();
            let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
            let input =
                upload(&json!({"botId":"b","name":"a.txt","data":"YQ=="}), &cipher).unwrap();
            let result = tx.save_attachment(input, "fixture", None).await;
            if result.is_ok() {
                tx.commit().await.unwrap();
            }
            result.map(|_| ())
        };
        let (a, b) = tokio::join!(save(), save());
        a.unwrap();
        b.unwrap();
    })
    .await
}

#[tokio::test]
async fn preview_archive_and_annotation_routes() {
    async fn run(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store, &ctx, &f, MESSAGES).await;
        let root = std::env::temp_dir().join(format!("core_test_{}", Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("note.txt"), "a🦀b").unwrap();
        for path in ["large.txt", "large.mp4"] {
            std::fs::File::create(root.join(path))
                .unwrap()
                .set_len(RAW as u64 + 9)
                .unwrap();
        }
        let proof = Arc::new(Proof(ctx.clone(), AtomicBool::new(true)));
        let app = AppState::new(
            Default::default(),
            crate::http::Config {
                core_id: "public".into(),
                now: std::time::SystemTime::now,
            },
            store.clone(),
            proof.clone(),
        )
        .with_service(Files {
            key: WorkspaceCipher::from_workspace_key(&[5; 32]).unwrap(),
            objects: None,
            root: Some(root.clone()),
            auth: proof.clone(),
            references: proof,
        });
        let router = crate::http::router(&[ROUTES], app);
        let json_request = |uri: &str, body: Option<Value>, status: u16| {
            let router = router.clone();
            let req = if let Some(body) = body {
                Request::post(uri)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap()
            } else {
                Request::get(uri).body(Body::empty()).unwrap()
            };
            async move {
                let response = router.oneshot(req).await.unwrap();
                assert_eq!(response.status(), status);
                serde_json::from_slice::<Value>(
                    &to_bytes(response.into_body(), 16384).await.unwrap(),
                )
                .unwrap()
            }
        };
        let file = "/api/preview?botId=b&path=./note.txt";
        let view = json_request(file, None, 200).await;
        assert_eq!(view["content"], "a🦀b");
        let mut note = json!({"path":"note.txt","id":"n","botId":"b","revision":view["revision"],"start":1,"end":3,"body":"ok"});
        let change = "/api/preview/annotations";
        let delete = "/api/preview/annotations/delete";
        assert_eq!(
            json_request(change, Some(note.clone()), 200).await["annotations"][0]["end"],
            3
        );
        assert_eq!(
            json_request(file, None, 200).await["annotations"][0]["body"],
            "ok"
        );
        assert_eq!(
            json_request(delete, Some(note.clone()), 200).await["annotations"],
            json!([])
        );
        note["revision"] = json!("stale");
        json_request(change, Some(note), 409).await;
        let snapshot = json_request("/api/preview?botId=b&path=snapshot.txt", None, 200).await;
        assert_eq!(snapshot["content"], "old");
        assert_eq!(snapshot["canDownload"], false);
        json_request("/api/preview/raw?botId=b&path=snapshot.txt", None, 404).await;
        json_request("/api/preview/raw?botId=b&path=large.txt", None, 413).await;
        let range = Request::get("/api/preview/raw?botId=b&path=large.mp4")
            .header("range", "bytes=-4")
            .body(Body::empty())
            .unwrap();
        let response = router.clone().oneshot(range).await.unwrap();
        assert_eq!(response.status(), 206);
        assert_eq!(to_bytes(response.into_body(), 4).await.unwrap().len(), 4);
        assert_eq!(
            json_request("/api/preview?callId=existing", None, 200).await["content"],
            "ok"
        );
        json_request("/api/preview?callId=forgotten", None, 400).await;
        let archive = "/api/attachments/archive";
        let mut data = json!({"name":"a.zip","botId":"b","part":0,"uploadId":Uuid::new_v4(),"size":MAX_ARCHIVE+1,"data":"YQ=="});
        json_request(archive, Some(data.clone()), 400).await;
        data["size"] = json!(4);
        data["data"] = json!("YWJjZA==");
        json_request(archive, Some(data.clone()), 400).await;
        data["size"] = json!(PART + 1);
        data["part"] = json!(1);
        data["data"] = json!("YQ==");
        json_request(archive, Some(data.clone()), 400).await;
        let cancel = json!({"botId":"b","uploadId":data["uploadId"],"cancel":true});
        assert_eq!(
            json_request(archive, Some(cancel), 200).await["cancelled"],
            true
        );
        data["size"] = json!(4);
        data["part"] = json!(0);
        data["data"] = json!("UEsDBA==");
        assert_eq!(
            json_request(archive, Some(data.clone()), 200).await["attachment"]["id"],
            data["uploadId"]
        );
        let mut png = std::io::Cursor::new(vec![]);
        image::RgbaImage::from_pixel(4, 3, image::Rgba([12, 34, 56, 78]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let input =
            json!({"botId":"b","name":"small.png","data":STANDARD.encode(png.into_inner())});
        let image = json_request("/api/attachments", Some(input), 200).await;
        let id = image["id"].as_str().unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.bind_attachments(&[id.into()], "b", "fixture", "message")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let req = Request::get(format!("/api/attachments/{id}?preview=1&compact=1"))
            .body(Body::empty())
            .unwrap();
        let response = router.clone().oneshot(req).await.unwrap();
        assert_eq!(response.headers()["content-type"], "image/webp");
        let bytes = to_bytes(response.into_body(), 512 * 1024).await.unwrap();
        assert_eq!(
            image::load_from_memory(&bytes).unwrap().to_rgba8()[(0, 0)][3],
            78
        );
        for file in ["note.txt", "large.txt", "large.mp4"] {
            std::fs::remove_file(root.join(file)).unwrap()
        }
        std::fs::remove_dir(root).unwrap();
    }
    isolated(run).await
}

#[tokio::test]
async fn sweep_isolates_bad_rows_and_bounds_deletion_scan() {
    async fn run(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store, &ctx, &f, MESSAGES).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.chat_attachments(wid,id,bot_id,session_id,name,mime,size,created_at,message_id)
          VALUES(app.current_wid(),'bad/key','b','fixture','bad','text/plain',1,1,'m'),
                (app.current_wid(),'abcd','b','fixture','ok','text/plain',1,2,'m');
          INSERT INTO app.attachment_bytes SELECT wid,id,'fixture' FROM app.chat_attachments").await;
        let proof = Arc::new(Proof(ctx.clone(), AtomicBool::new(true)));
        let oss = storage("workspace");
        let key = oss.key("abcd").unwrap();
        let app = AppState::new(
            Default::default(),
            crate::http::Config {
                core_id: "public".into(),
                now: std::time::SystemTime::now,
            },
            store.clone(),
            proof.clone(),
        )
        .with_service(Files {
            key: WorkspaceCipher::from_workspace_key(&[6; 32]).unwrap(),
            objects: Some(oss),
            root: None,
            auth: proof.clone(),
            references: proof,
        });
        objects::sweep(jobs::Run {
            state: app,
            context: ctx.clone(),
            fence: f.clone(),
            stop: Default::default(),
            phase: jobs::Phase::Tick,
        })
        .await
        .unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        assert_eq!(
            read.object_pending(&key).await.unwrap().as_deref(),
            Some("abcd")
        );
        assert!(
            read.message_attachments("b", &["m".into()], true)
                .await
                .unwrap()
                .is_empty()
        );
        drop(read);
        for i in 0..10 {
            db.seed(&store,&ctx,&f,&format!("INSERT INTO app.pending_attachment_deletions(wid,object_key,created_at,next_retry_at)
                SELECT app.current_wid(),id::text,id,id FROM generate_series({}::int,{}::int) id",1000*i+1,1000*i+1000)).await;
        }
        sqlx::query("ANALYZE app.pending_attachment_deletions")
            .execute(&db.admin)
            .await
            .unwrap();
        let plan=sqlx::query_scalar::<_,String>("EXPLAIN (ANALYZE, COSTS OFF) SELECT object_key FROM app.pending_attachment_deletions
            WHERE wid=$1 AND next_retry_at<=$2 ORDER BY next_retry_at,created_at,object_key LIMIT 64")
            .bind(db.wid).bind(now_ms()).fetch_all(&db.admin).await.unwrap().join("\n");
        assert!(plan.contains("attachment_delete_due"));
        eprintln!(
            "D14 10k deletion scan used attachment_delete_due, {}",
            plan.lines().last().unwrap_or_default()
        );
    }
    isolated(run).await
}

#[tokio::test]
async fn lifecycle_cleanup_tracks_private_objects_and_never_duplicates_legacy_deletes() {
    use core_store::postgres::{Decision, Outcome};
    async fn run(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        let links = Proof(ctx.clone(), AtomicBool::new(true));
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store,&ctx,&f,"
           INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq) VALUES(app.current_wid(),'b','fixture',2);
           INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms)
             VALUES(app.current_wid(),'retained','b','fixture',1,'user','message','retained','fixture',1);
           INSERT INTO app.chat_attachments(wid,id,name,mime,size,bot_id,session_id,created_at,message_id)
            VALUES(app.current_wid(),'private','first','text/plain',4,'b','s',1,NULL),
                  (app.current_wid(),'shared','second','text/plain',4,'b','s',1,'retained');
           INSERT INTO app.attachment_objects VALUES(app.current_wid(),'private','key1',repeat('a',64)),
               (app.current_wid(),'shared','key2',repeat('b',64));
           INSERT INTO app.bot_lifecycle_operations(wid,id,preview_id,bot_id,created_at,phase)
             VALUES(app.current_wid(),'op','preview','b',1,'attachments'),
                   (app.current_wid(),'legacy','previous','b',2,'done');
           INSERT INTO app.bot_lifecycle_objects(wid,operation_id,object_key,enqueue_at)
             VALUES(app.current_wid(),'op','key1',1);
           UPDATE app.bots SET status='deleted' WHERE id='b';").await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(
            tx.clean_attachment_page("op", "wrong", "", 1, &links)
                .await
                .is_err()
        );
        assert_eq!(
            tx.attachment_progress("op", "b").await.unwrap(),
            AttachmentProgress::Pending
        );
        let cursor = tx
            .clean_attachment_page("op", "b", "", 1, &links)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cursor, "file:private");
        assert!(tx.attachment("private").await.unwrap().is_none());
        tx.clean_attachment_page("op", "b", &cursor, 1, &links)
            .await
            .unwrap();
        assert!(
            tx.clean_attachment_page("op", "b", "", 2, &links)
                .await
                .unwrap()
                .is_none()
        );
        assert!(tx.attachment("shared").await.unwrap().is_some());
        for _ in 0..2 {
            assert_eq!(
                tx.handoff_attachment_object("op", "b", "key1", &links)
                    .await
                    .unwrap(),
                ObjectDisposition::Managed
            );
        }
        assert_eq!(
            tx.handoff_attachment_object("op", "b", "key2", &links)
                .await
                .unwrap(),
            ObjectDisposition::Shared
        );
        assert_eq!(
            tx.handoff_attachment_object("op", "b", "other", &links)
                .await
                .unwrap(),
            ObjectDisposition::Unmanaged
        );
        tx.queue_deletions(now_ms()).await.unwrap();
        tx.queue_deletions(now_ms()).await.unwrap();
        let mut batch = tx.claim_due(DELETE, 4).await.unwrap();
        assert_eq!(batch.len(), 1);
        let a = batch.pop().unwrap();
        tx.sending(&a).await.unwrap();
        assert!(tx.reserve_attachment_delete(&a).await.unwrap());
        tx.finish(&a, Outcome::Unknown).await.unwrap();
        tx.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        assert_eq!(
            read.attachment_progress("op", "b").await.unwrap(),
            AttachmentProgress::NeedsRetry
        );
        assert!(read.attachment_progress("op", "wrong").await.is_err());
        drop(read);
        let (other, _) = workspace(
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE legacy_key='two'")
                .fetch_one(&db.admin)
                .await
                .unwrap(),
            1,
        );
        other.claim(&db.other, &call()).await.unwrap();
        assert!(
            db.other
                .read(&other)
                .await
                .unwrap()
                .attachment_progress("op", "b")
                .await
                .is_err()
        );
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(tx.stage_object("new", "key1", 1).await.is_err());
        assert!(tx.confirm_object("new", "key1", "hash").await.is_err());
        assert!(tx.attach_avatar_object("new", "key1").await.is_err());
        tx.release_attachment_delete(&a).await.unwrap();
        tx.deleted_object("key1").await.unwrap();
        tx.reconcile(
            &a.key,
            a.attempt_id,
            "attachments",
            "404",
            Decision::ConfirmedSent("oss-absent"),
        )
        .await
        .unwrap();
        assert_eq!(
            tx.handoff_attachment_object("legacy", "b", "key1", &links)
                .await
                .unwrap(),
            ObjectDisposition::Managed
        );
        assert_eq!(
            tx.attachment_progress("op", "b").await.unwrap(),
            AttachmentProgress::Complete
        );
        assert_eq!(
            tx.handoff_attachment_object("op", "b", "key1", &links)
                .await
                .unwrap(),
            ObjectDisposition::Managed
        );
        tx.commit().await.unwrap();
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .attachment_progress("op", "b")
                .await
                .unwrap(),
            AttachmentProgress::Complete
        );
    }
    isolated(run).await
}

#[tokio::test]
async fn read_blob_supports_local_and_remote_objects_with_integrity_and_size_checks() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = Arc::new(LocalOss::default());
    let mut oss = storage("workspace");
    oss::localhost(&mut oss, listener.local_addr().unwrap());
    let local = axum::Router::new()
        .route("/{*path}", axum::routing::any(object))
        .with_state(server.clone());
    let task = tokio::spawn(async move { axum::serve(listener, local).await.unwrap() });

    let (ctx, _) = workspace(Uuid::new_v4(), 1);
    let proof = Arc::new(Proof(ctx, AtomicBool::new(true)));
    let cipher = WorkspaceCipher::from_workspace_key(&[9; 32]).unwrap();
    let payload = b"synthetic-avatar-or-sticker-bytes";
    let b64 = STANDARD.encode(payload);
    let ciphertext = cipher.encrypt(&b64).unwrap();
    let digest = hash(&ciphertext);
    let id = "11111111-1111-1111-1111-111111111111";
    let key = oss.key(id).unwrap();
    assert_eq!(
        oss.put(&key, ciphertext.as_bytes().to_vec()).await.unwrap(),
        200
    );

    let files = Files {
        key: WorkspaceCipher::from_workspace_key(&[9; 32]).unwrap(),
        objects: Some(oss),
        root: None,
        auth: proof.clone(),
        references: proof.clone(),
    };

    // Local blob read & base64 round-trip.
    assert_eq!(
        files
            .read_blob(
                id,
                Blob::Local(vec![ciphertext.clone()]),
                1024,
                Some(payload.len() as i64)
            )
            .await
            .unwrap(),
        payload
    );
    assert_eq!(
        files
            .read_blob_base64(
                id,
                Blob::Remote {
                    key: key.clone(),
                    digest: digest.clone(),
                },
                1024,
                Some(payload.len() as i64),
            )
            .await
            .unwrap(),
        b64
    );

    // Enforces size limit, digest integrity, and object-key binding.
    assert!(matches!(
        files
            .read_blob(
                id,
                Blob::Remote {
                    key: key.clone(),
                    digest: digest.clone(),
                },
                8,
                None,
            )
            .await,
        Err(CoreError::TooLarge)
    ));
    assert!(
        files
            .read_object(id, &key, "0".repeat(64).as_str())
            .await
            .is_err()
    );
    assert!(
        files
            .read_object("22222222-2222-2222-2222-222222222222", &key, &digest)
            .await
            .is_err()
    );

    // Without OSS configured, remote reads fail closed with named 503.
    let no_oss = Files {
        key: WorkspaceCipher::from_workspace_key(&[9; 32]).unwrap(),
        objects: None,
        root: None,
        auth: proof.clone(),
        references: proof,
    };
    assert!(matches!(
        no_oss.read_object(id, &key, &digest).await,
        Err(CoreError::Legacy {
            status: 503,
            code: Some("domain_unavailable"),
            ..
        })
    ));

    task.abort();
}

#[tokio::test]
async fn read_blob_enforces_size_limits_before_download_and_decryption() {
    #[derive(Default)]
    struct HugeOss {
        requests: AtomicUsize,
        bytes_sent: AtomicUsize,
        send_content_length: AtomicBool,
    }
    let server_state = Arc::new(HugeOss::default());
    let st = server_state.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let local = axum::Router::new().route(
        "/{*path}",
        axum::routing::get(move || {
            let state = st.clone();
            async move {
                state.requests.fetch_add(1, Ordering::SeqCst);
                let with_len = state.send_content_length.load(Ordering::SeqCst);
                let stream_state = state.clone();
                let stream = futures_util::stream::unfold(0usize, move |idx| {
                    let stream_state = stream_state.clone();
                    async move {
                        if idx >= 1600 {
                            return None;
                        }
                        let chunk = Bytes::from(vec![b'A'; 65_536]);
                        stream_state
                            .bytes_sent
                            .fetch_add(chunk.len(), Ordering::SeqCst);
                        if idx >= 2 {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        } else if idx > 0 {
                            tokio::task::yield_now().await;
                        }
                        Some((Ok::<Bytes, std::io::Error>(chunk), idx + 1))
                    }
                });
                let mut builder = axum::http::Response::builder().status(StatusCode::OK);
                if with_len {
                    builder = builder.header("content-length", (1600usize * 65_536).to_string());
                }
                builder.body(Body::from_stream(stream)).unwrap()
            }
        }),
    );
    let task = tokio::spawn(async move { axum::serve(listener, local).await.unwrap() });

    let mut oss = storage("workspace");
    oss::localhost(&mut oss, addr);
    let id = "33333333-3333-3333-3333-333333333333";
    let key = oss.key(id).unwrap();
    let digest = "0".repeat(64);
    let (ctx, _) = workspace(Uuid::new_v4(), 1);
    let proof = Arc::new(Proof(ctx, AtomicBool::new(true)));
    let files = Files {
        key: WorkspaceCipher::from_workspace_key(&[11; 32]).unwrap(),
        objects: Some(oss),
        root: None,
        auth: proof.clone(),
        references: proof,
    };

    // 1. Oversized or negative expected_size is rejected before any OSS request.
    assert_eq!(
        files
            .read_blob(
                id,
                Blob::Remote {
                    key: key.clone(),
                    digest: digest.clone(),
                },
                64,
                Some(65),
            )
            .await,
        Err(CoreError::TooLarge)
    );
    assert_eq!(
        files
            .read_blob(
                id,
                Blob::Remote {
                    key: key.clone(),
                    digest: digest.clone(),
                },
                64,
                Some(-1),
            )
            .await,
        Err(CoreError::TooLarge)
    );
    assert_eq!(server_state.requests.load(Ordering::SeqCst), 0);

    // 2. Oversized Content-Length header is rejected before reading the 100 MiB body.
    server_state
        .send_content_length
        .store(true, Ordering::SeqCst);
    assert_eq!(
        files
            .read_blob(
                id,
                Blob::Remote {
                    key: key.clone(),
                    digest: digest.clone(),
                },
                64,
                None,
            )
            .await,
        Err(CoreError::TooLarge)
    );
    assert_eq!(server_state.requests.load(Ordering::SeqCst), 1);
    assert!(
        server_state.bytes_sent.load(Ordering::SeqCst) < 1024 * 1024,
        "Content-Length limit failed to abort before downloading full object"
    );

    // 3. Oversized chunked stream (no Content-Length) aborts mid-stream.
    server_state
        .send_content_length
        .store(false, Ordering::SeqCst);
    server_state.bytes_sent.store(0, Ordering::SeqCst);
    assert_eq!(
        files
            .read_blob(id, Blob::Remote { key, digest }, 64, None)
            .await,
        Err(CoreError::TooLarge)
    );
    assert!(
        server_state.bytes_sent.load(Ordering::SeqCst) < 2 * 1024 * 1024,
        "streaming limit failed to abort mid-transfer"
    );

    // 4. Local oversized single-chunk and multi-chunk blobs are rejected BEFORE decrypt()
    // (non-decryptable payloads would otherwise yield CoreError::Internal).
    assert_eq!(
        files
            .read_blob(id, Blob::Local(vec!["A".repeat(100_000)]), 64, None)
            .await,
        Err(CoreError::TooLarge)
    );
    assert_eq!(
        files
            .read_blob(id, Blob::Local(vec!["A".repeat(60); 20]), 64, None)
            .await,
        Err(CoreError::TooLarge)
    );

    task.abort();
}

#[path = "batch_tests.rs"]
mod batch_tests;
#[path = "delete_tests.rs"]
mod delete_tests;
#[path = "lifecycle_tests.rs"]
mod lifecycle_tests;
#[path = "media_tests.rs"]
mod media_tests;
