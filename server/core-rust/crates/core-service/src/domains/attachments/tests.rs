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
    atomic::{AtomicBool, Ordering},
};
use tower::ServiceExt;
use uuid::Uuid;
struct Proof(WorkspaceContext, AtomicBool);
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
    fn retained<'a>(&'a self, _: &'a mut PgWrite, r: &'a Record) -> Pending<'a, bool> {
        Box::pin(async { Ok(r.message.is_some()) })
    }
    fn cli_bytes<'a>(&'a self, _: &'a mut PgWrite) -> Pending<'a, i64> {
        Box::pin(async { Ok(0) })
    }
    fn cli_object<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn snapshot<'a>(
        &'a self,
        _: &'a mut PgRead,
        _: Option<&'a str>,
        _: &'a str,
    ) -> Pending<'a, Option<Snapshot>> {
        Box::pin(async { Ok(None) })
    }
    fn tool<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, Option<Tool>> {
        Box::pin(async { Ok(None) })
    }
}
const SEED: &str = "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
 INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
 INSERT INTO app.bots VALUES(app.current_wid(),'b','fixture','active')";
#[tokio::test]
async fn durable_multipart_and_concurrent_annotations() {
    async fn run(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let upload_id = Uuid::new_v4().to_string();
        let cipher = Cipher::new(&[2; 32]).unwrap();
        let part = |index, digest: &str| Upload {
            file: core_wire::domains::attachments::File {
                id: upload_id.clone(),
                name: "sample.zip".into(),
                mime: "application/zip".into(),
                size: (PART + 1) as i64,
                bot_id: "b".into(),
            },
            ciphertext: cipher.seal("YQ==").unwrap(),
            part: Some(Part {
                index,
                count: 2,
                digest: digest.into(),
            }),
        };
        let mut tx = store.write(&ctx, &f).await.unwrap();
        for _ in 0..2 {
            assert!(matches!(
                tx.save_attachment(part(0, "a"), "s", 0, None)
                    .await
                    .unwrap(),
                ArchiveResult::Next { next_part: 1 }
            ))
        }
        assert!(
            tx.save_attachment(part(0, "different"), "s", 0, None)
                .await
                .is_err()
        );
        assert!(
            tx.save_attachment(part(1, "b"), "other", 0, None)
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
                tx.save_attachment(part(1, "b"), "s", 0, None)
                    .await
                    .unwrap(),
                ArchiveResult::Complete { .. }
            ))
        }
        assert_eq!(tx.attachment_revision("b").await.unwrap(), 1);
        assert!(
            matches!(tx.attachment_blob(&upload_id).await.unwrap(),Blob::Local(v) if v.len()==2)
        );
        tx.commit().await.unwrap();
        let annotate = |body: &'static str| {
            let store = store.clone();
            let ctx = ctx.clone();
            let f = f.clone();
            async move {
                let key = Cipher::new(&[42; 32]).unwrap();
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
}
async fn object(
    State(server): State<Arc<LocalOss>>,
    method: Method,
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
            *slot = Some(body);
            (StatusCode::OK, Bytes::new())
        }
        Method::GET => match slot.clone() {
            Some(b) => (StatusCode::OK, b),
            None => (StatusCode::NOT_FOUND, Bytes::new()),
        },
        Method::DELETE if !server.retry.swap(true, Ordering::SeqCst) => {
            (StatusCode::TOO_MANY_REQUESTS, Bytes::new())
        }
        Method::DELETE => {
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
            key: Cipher::new(&[4; 32]).unwrap(),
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
        tokio::time::sleep(Duration::from_millis(1100)).await;
        drain().await.unwrap();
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
        tx.save_attachment(input, "fixture", 0, Some(&key))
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
        *server.data.lock().unwrap() = Some(payload.into());
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.finish(&attempt, core_store::postgres::Outcome::Unknown)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        objects::sweep(jobs::Run {
            state: app.clone(),
            context: ctx.clone(),
            fence: f.clone(),
            stop: Default::default(),
            phase: jobs::Phase::Recover,
        })
        .await
        .unwrap();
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
    let cipher = Cipher::new(&[3; 32]).unwrap();
    assert!(archive(&input, &cipher).is_ok());
    let mut bad = input;
    bad["data"] = json!("YWJjZA==");
    assert!(archive(&bad, &cipher).is_err());
    assert_eq!(byte_range(Some("bytes=1-2,4-5"), 12), Range::Full);
    assert_eq!(byte_range(Some("bytes=1-"), 12), Range::Part(1, 11));
    assert_eq!(byte_range(Some("bytes=99-"), 12), Range::Invalid);
    assert_eq!(byte_range(Some("bytes=-0"), 12), Range::Invalid);
}
