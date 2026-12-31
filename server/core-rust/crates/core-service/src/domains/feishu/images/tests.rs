use super::*;
use crate::domains::{
    attachments::{oss, tests::fixture_files},
    todos::tests::{Auth, job_context},
};
use axum::{Router, body::Bytes, http::StatusCode};
use core_store::postgres::fixture::{call, isolated};
use std::sync::Mutex;

fn storage() -> Oss {
    Oss::new(
        "fixture",
        "oss-cn-test.aliyuncs.com",
        "test".into(),
        "example".into(),
        "fixture".into(),
    )
    .unwrap()
}

#[test]
fn sticker_paths_and_readback_are_bound_to_the_workspace_and_plaintext() {
    let oss = storage();
    let wid = Uuid::new_v4();
    let key = key_for(&oss, wid, Uuid::new_v4()).unwrap();
    validate_key(&oss, wid, &key).unwrap();
    assert!(validate_key(&oss, Uuid::new_v4(), &key).is_err());
    assert!(validate_key(&oss, wid, &oss.key("abc").unwrap()).is_err());
    let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
    let wire = cipher.encrypt("iVBORw0KGgo=").unwrap();
    let bytes = STANDARD.decode("iVBORw0KGgo=").unwrap();
    assert_eq!(
        decode(&cipher, &wire, &image_digest(&bytes)).unwrap(),
        bytes
    );
    assert!(decode(&cipher, &wire, &image_digest(b"wrong")).is_err());
    assert!(decode(&cipher, "invalid", &image_digest(&bytes)).is_err());
}

#[derive(Default)]
struct Bucket {
    object: Option<(String, Bytes)>,
    reads: usize,
    deletes: usize,
}

async fn object(
    State(bucket): State<Arc<Mutex<Bucket>>>,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> (StatusCode, Bytes) {
    let mut b = bucket.lock().unwrap();
    if let Some((path, _)) = &b.object {
        assert_eq!(uri.path(), path);
    }
    let status = match method {
        Method::PUT if b.object.is_some() => StatusCode::CONFLICT,
        Method::PUT => {
            // Commit the object, but lose the acknowledgement.
            b.object = Some((uri.path().into(), body));
            StatusCode::BAD_GATEWAY
        }
        Method::GET => {
            b.reads += 1;
            if b.reads == 1 {
                StatusCode::SERVICE_UNAVAILABLE
            } else {
                return (StatusCode::OK, b.object.as_ref().unwrap().1.clone());
            }
        }
        Method::DELETE => {
            b.deletes += 1;
            if b.deletes == 1 {
                StatusCode::SERVICE_UNAVAILABLE
            } else {
                b.object = None;
                StatusCode::NO_CONTENT
            }
        }
        _ => panic!("unexpected object request"),
    };
    (status, Bytes::new())
}

#[tokio::test]
async fn old_image_survives_put_and_get_failures_then_moves_and_is_collected() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = job_context(db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let bytes = STANDARD.decode("iVBORw0KGgo=").unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
            INSERT INTO app.feishu_stickers(wid,id,name,content_hash,created_at,updated_at)
            VALUES(app.current_wid(),'old','legacy','{}',1,1);
            INSERT INTO app.feishu_images(wid,sticker_id,bytes)
            VALUES(app.current_wid(),'old',decode('iVBORw0KGgo=','base64'))",
                image_digest(&bytes)
            ),
        )
        .await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut oss = storage();
        oss::localhost(&mut oss, listener.local_addr().unwrap());
        let bucket = Arc::new(Mutex::new(Bucket::default()));
        let local = Router::new()
            .route("/{*path}", any(object))
            .with_state(bucket.clone());
        let service = tokio::spawn(async move { axum::serve(listener, local).await.unwrap() });
        let mut files = fixture_files(ctx.clone());
        files.objects = Some(oss);
        let state = AppState::new(
            Default::default(),
            http::Config {
                core_id: "fixture".into(),
                now: std::time::SystemTime::now,
            },
            store.clone(),
            Arc::new(Auth(db.wid)),
        )
        .with_service(files);
        let run = || Run {
            state: state.clone(),
            context: ctx.clone(),
            fence: fence.clone(),
            stop: Default::default(),
            phase: jobs::Phase::Tick,
        };
        for _ in 0..2 {
            assert!(transfer_images(run()).await.is_err());
            assert_eq!(read(&state, &ctx, "old").await.unwrap().0, bytes);
            assert!(matches!(
                store
                    .read(&ctx)
                    .await
                    .unwrap()
                    .feishu_image("old")
                    .await
                    .unwrap()
                    .0,
                FeishuImage::Local(_)
            ));
            db.seed(
                &store,
                &ctx,
                &fence,
                "UPDATE app.feishu_images SET transfer_due=0",
            )
            .await;
        }
        transfer_images(run()).await.unwrap();
        assert!(matches!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .feishu_image("old")
                .await
                .unwrap()
                .0,
            FeishuImage::Remote { .. }
        ));
        assert_eq!(read(&state, &ctx, "old").await.unwrap().0, bytes);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.feishu_sticker("delete", &json!({"id":"old"}))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert!(read(&state, &ctx, "old").await.is_err());
        assert!(transfer_images(run()).await.is_err());
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.feishu_image_deletions SET due_at=0",
        )
        .await;
        transfer_images(run()).await.unwrap();
        assert!(bucket.lock().unwrap().object.is_none());
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .next_feishu_image(i64::MAX)
                .await
                .unwrap()
                .is_none()
        );
        service.abort();
    })
    .await;
}

#[test]
fn import_preserves_old_aliases_and_the_first_equal_item() {
    let input = json!({"appId":"app","items":[
        {"name":"one","fileKey":"native","usage":"wave"},
        {"name":"two","imageBase64":"iVBORw0KGgo="},
        {"name":"three","data":"iVBORw0KGgo="}
    ]});
    let prepared = prepare(input, true).unwrap();
    let digest = image_digest(&STANDARD.decode("iVBORw0KGgo=").unwrap());
    let order: Vec<_> = prepared
        .iter()
        .filter(|(_, s)| s.digest() == digest)
        .map(|(i, _)| *i)
        .collect();
    assert_eq!(order, [1, 2]);
    assert_eq!(prepared.len(), 3);
    assert!(prepare(json!({"name":"bad","data":"not_base64"}), false).is_err());
}
