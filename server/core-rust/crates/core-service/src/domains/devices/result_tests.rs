use super::*;
use core_domain::domains::vault::VaultKey;
use core_store::{
    domains::{
        devices::{DeviceReceipt, PreparedDeviceResult},
        vault::Audit,
    },
    postgres::PgStore,
};

pub(super) fn vault_key() -> VaultKey {
    VaultKey::from_root(&[71; 32], None).unwrap()
}

pub(super) async fn add_mask(
    store: &PgStore,
    ctx: &WorkspaceContext,
    f: &WriteFence,
    value: &str,
) -> String {
    let mut tx = store.write(ctx, f).await.unwrap();
    let item = tx.vault_create(&vault_key(), &json!({"scene":"test", "form":{"fields":[{"label":"test","type":"password","key":"field"}]},
        "values":{"field":value}}), "test", &Audit::app("test", None)).await.unwrap();
    tx.commit().await.unwrap();
    item["id"].as_str().unwrap().to_owned()
}

pub(super) async fn prepared(
    store: &PgStore,
    ctx: &WorkspaceContext,
    value: Value,
) -> PreparedDeviceResult {
    let masks = store
        .read(ctx)
        .await
        .unwrap()
        .device_masks(&vault_key())
        .await
        .unwrap();
    tokio::task::spawn_blocking(move || masks.prepare(&value))
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn large_device_receipt_stays_well_inside_the_write_limit() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store, &ctx, &f, CALL_PARENTS).await;
        let (fixture, link) = pending_call(&db, &store, &ctx, &f, &"a".repeat(64), "large").await;
        let secret = "A".repeat(1023) + "B";
        add_mask(&store, &ctx, &f, &secret).await;
        let size = 35 * 1024 * 1024;
        let payload = "A".repeat(size) + &secret;
        let wire = hash(&format!("\"{payload}\""));
        let proof = ReceiptProof {
            id: "large",
            device: &link.device,
            digest: &hash("{}"),
            wire_hash: &wire,
            failed: false,
        };
        let start = std::time::Instant::now();
        let result = prepared(&store, &ctx, Value::String(payload)).await;
        let prep = start.elapsed();
        let receipt = DeviceReceipt {
            link: &link,
            proof: &proof,
            result: &result,
            runtime: &fixture,
        };
        let start = std::time::Instant::now();
        let status = store.register_result(&ctx, &f, &receipt).await.unwrap();
        let elapsed = start.elapsed();
        eprintln!(
            "D04 35 MiB with 1024-byte mask, preparation {prep:?}, registration including commit {elapsed:?}"
        );
        assert_eq!(status, ReceiptStatus::Settled);
        let (len,redacted):(i32,bool)=sqlx::query_as("SELECT octet_length(result_json),right(result_json,6)='[已隐藏]\"' FROM app.device_calls WHERE id='large'")
          .fetch_one(&db.admin).await.unwrap();
        assert_eq!(len as usize, size + "\"[已隐藏]\"".len());
        assert!(redacted);
        // Masking used to run in here and took up to 13 s. Storing the body
        // depends on the disk: 0.16 s on one machine, 0.32 s on another.
        assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
    }
    isolated(run).await;
}

#[tokio::test]
async fn rotated_masks_reject_old_preparation_without_settling() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store, &ctx, &f, CALL_PARENTS).await;
        let (fixture, link) = pending_call(&db, &store, &ctx, &f, &"a".repeat(64), "rotated").await;
        let data = json!({"text":"private-value"});
        let proof = ReceiptProof {
            id: "rotated",
            device: &link.device,
            digest: &hash("{}"),
            wire_hash: &hash(&data.to_string()),
            failed: false,
        };
        let stale = prepared(&store, &ctx, data.clone()).await;
        let id = add_mask(&store, &ctx, &f, "prior-value").await;
        let receipt = DeviceReceipt {
            link: &link,
            proof: &proof,
            result: &stale,
            runtime: &fixture,
        };
        assert!(matches!(
            store.register_result(&ctx, &f, &receipt).await,
            Err(CoreError::Vault {
                code: Some("device_masks_changed"),
                ..
            })
        ));
        assert_eq!(fixture.count.load(Ordering::SeqCst), 0);
        let app = device_app(&store, &ctx, &link.device);
        // Hold a real vault edit uncommitted. Once registration is waiting
        // for its workflow lock, preparation must have read the older key.
        let mut edit = store.write(&ctx, &f).await.unwrap();
        edit.vault_edit(
            &vault_key(),
            &id,
            core_store::domains::vault::Edit::Patch,
            &json!({"expectedVersion":1,"values":{"field":"private-value"}}),
            &Audit::app("test", None),
        )
        .await
        .unwrap();
        let rotate = async {
            timeout(Duration::from_secs(1), async {
                loop {
                    if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM pg_locks
                        WHERE locktype='advisory' AND NOT granted AND database=(SELECT oid FROM pg_database WHERE datname=current_database()))")
                        .fetch_one(&db.admin).await.unwrap() {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            }).await.expect("receipt did not contend on the workflow lock");
            edit.commit().await.unwrap();
        };
        let (outcome, ()) = tokio::join!(
            dcp::register_device_result(&app, &ctx, &f, &link, &proof, data, &fixture),
            rotate
        );
        assert_eq!(outcome.unwrap(), ReceiptStatus::Settled);
        let stored: String =
            sqlx::query_scalar("SELECT result_json FROM app.device_calls WHERE id='rotated'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(stored, r#"{"text":"[已隐藏]"}"#);
        assert_eq!(fixture.count.load(Ordering::SeqCst), 1);
    }
    isolated(run).await;
}
