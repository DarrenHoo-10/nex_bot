use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{call, isolated},
    test_support::workspace,
};
use vault::{Delivery, Wake};

struct Inbox;
impl Wake<PgWrite> for Inbox {
    fn route<'a>(
        &'a self,
        _tx: &'a mut PgWrite,
        row: &'a Value,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<Delivery>> + Send + 'a>> {
        Box::pin(async move {
            assert!(!row.to_string().contains("fixture-canary"));
            assert!(
                row["source_key"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("secret-submit:"))
            );
            Ok(Delivery::Accepted)
        })
    }
}
#[tokio::test]
async fn fill_once_reopen_revoke_and_expire() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        assert!(vault::owner(&ctx, false).is_err());
        let f = ctx.claim(&store, &call()).await.expect("claim");
        assert!(db.other.write(&ctx, &f).await.is_err());
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let key = VaultKey::from_root(&[1; 32], None).expect("key");
        let mut tx = store.write(&ctx, &f).await.expect("write");
        let payload = json!({"scene":"site","form":{"fields":[{"key":"pwd","label":"PIN","type":"password"}]}});
        let r = tx
            .vault_issue("bot:b", false, &payload)
            .await
            .expect("issue");
        let rid = r["requestId"].as_str().expect("id");
        tx.commit().await.expect("saved");
        let submit = || async {
            let mut tx = store.write(&ctx, &f).await?;
            let r = tx
                .vault_decide(
                    &key,
                    rid,
                    Decision::Submit,
                    &json!({"values":{"pwd":"fixture-canary"}}),
                    "s",
                    None,
                )
                .await?;
            tx.commit().await?;
            Ok::<_, CoreError>(r)
        };
        let (a, b) = tokio::join!(submit(), submit());
        assert_ne!(a.is_ok(), b.is_ok());
        let result = a.or(b).expect("one winner");
        let id = result["itemId"].as_str().expect("item");
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE wid=$1").bind(db.wid).execute(&db.admin).await.expect("timeout");
        let restarted = db.fresh_store().await;
        let f = ctx.claim(&restarted, &call()).await.expect("take over");
        let mut tx = restarted.write(&ctx, &f).await.expect("resume");
        assert!(
            !tx.vault_detail(id)
                .await
                .expect("metadata")
                .to_string()
                .contains("fixture-canary")
        );
        assert_eq!(tx.vault_drain(&Inbox).await.expect("wake"), 60000);
        let audit = Audit {
            actor: "bot:b",
            call: Some("c"),
            sink: Some("exec"),
            channel: "app",
        };
        let (_, _, version) = tx.vault_describe_ref(id, "pwd").await.expect("metadata");
        let material = tx
            .vault_resolve(&key, id, version, &["pwd".into()], &audit)
            .await
            .expect("sink");
        assert!(material.field("pwd") == Some("fixture-canary"));
        assert_eq!(
            tx.vault_redact(&key, "fixture-canary")
                .await
                .expect("redact"),
            "[已隐藏]"
        );
        let issue = json!({"itemId":id});
        let t = tx.vault_issue("user", true, &issue).await.expect("ticket");
        let token = t["requestId"].as_str().expect("id");
        let v = tx
            .vault_decide(&key, token, Decision::Reveal, &Value::Null, "s", None)
            .await
            .expect("reveal");
        assert!(v["values"]["pwd"] == "fixture-canary");
        assert!(
            tx.vault_decide(&key, token, Decision::Reveal, &Value::Null, "s", None)
                .await
                .is_err()
        );
        let ticket = tx.vault_issue("user", true, &issue).await.expect("ticket");
        tx.vault_edit(
            &key,
            id,
            Edit::Patch,
            &json!({"expectedVersion":1,"values":{"pwd":"other"}}),
            &Audit::app("user:s", None),
        )
        .await
        .expect("replace");
        assert!(
            tx.vault_resolve(&key, id, version, &["pwd".into()], &audit)
                .await
                .is_err()
        );
        assert!(
            tx.vault_decide(
                &key,
                ticket["requestId"].as_str().expect("id"),
                Decision::Reveal,
                &Value::Null,
                "s",
                None
            )
            .await
            .is_err()
        );
        tx.vault_edit(
            &key,
            id,
            Edit::Delete,
            &json!({}),
            &Audit::app("user:s", None),
        )
        .await
        .expect("delete");
        assert!(
            !tx.vault_masks(&key)
                .await
                .expect("inactive")
                .contains("other")
        );
        assert!(tx.vault_issue("user", true, &issue).await.is_err());
        tx.vault_edit(
            &key,
            id,
            Edit::Restore,
            &json!({"expectedVersion":3}),
            &Audit::app("user:s", None),
        )
        .await
        .expect("restore");
        assert!(
            tx.vault_masks(&key)
                .await
                .expect("active")
                .contains("other")
        );
        let request = tx
            .vault_issue("cli:q", false, &issue)
            .await
            .expect("update form");
        let request_id = request["requestId"].as_str().expect("request");
        let dismissed = tx
            .vault_decide(&key, request_id, Decision::Dismiss, &Value::Null, "s", None)
            .await
            .expect("dismiss");
        assert_eq!(dismissed["ok"], true);
        assert!(
            tx.vault_decide(&key, request_id, Decision::Submit, &json!({}), "s", None)
                .await
                .is_err()
        );
        sqlx::query("INSERT INTO app.vault_requests(wid,id,kind,status,requester,item_id,created_at,expires_at)
        VALUES($1,'stale','reveal','pending','user',$2,1,2)").bind(db.wid).bind(id).execute(tx.connection()).await.expect("stale");
        assert!(
            tx.vault_decide(&key, "stale", Decision::Reveal, &Value::Null, "s", None)
                .await
                .is_err()
        );
        tx.vault_purge().await.expect("maintenance");
        assert_eq!(
            tx.vault_card(CardLookup::Id("stale"))
                .await
                .expect("lookup")
                .expect("card")["status"],
            "expired"
        );
        tx.commit().await.expect("done");
        let mut tx = restarted.write(&ctx, &f).await.expect("history");
        sqlx::query("UPDATE app.vault_items SET deleted_at=1 WHERE wid=$1 AND id=$2")
            .bind(db.wid)
            .bind(id)
            .execute(tx.connection())
            .await
            .expect("removed");
        sqlx::query("INSERT INTO app.vault_requests(wid,id,kind,status,requester,item_id,created_at,expires_at)
            SELECT $1,'page'||n,'reveal','expired','user',$2,1,2 FROM generate_series(1,150)n")
            .bind(db.wid).bind(id).execute(tx.connection()).await.expect("many");
        tx.commit().await.expect("seed");
        let mut tx = restarted.write(&ctx, &f).await.expect("page");
        assert!(tx.vault_purge().await.expect("more"));
        assert!(tx.vault_item(id, false).await.is_ok());
        tx.commit().await.expect("page");
        let mut tx = restarted.write(&ctx, &f).await.expect("last");
        assert!(!tx.vault_purge().await.expect("last page"));
        assert!(tx.vault_item(id, false).await.is_err());
        tx.commit().await.expect("done");
    }
    isolated(scenario).await;
}
