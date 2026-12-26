use super::*;
use core_store::{
    postgres::fixture::{Database, call, isolated},
    test_support::workspace,
};

const KEY: &str = "d:codex:n";
#[tokio::test]
async fn isolated_reconnect_duplicate_and_cross_workspace() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        assert!(db.other.read(&ctx).await.is_err());
        let cipher = WorkspaceCipher::from_root(&[7; 32], None).unwrap();
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        db.seed(&store,&ctx,&f,&format!("INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
        VALUES(app.current_wid(),'d','ws','owner','test','linux','1','bound','[]',1,1,'{a}')")).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.cli_link("d", a).await.unwrap();
        let directory = json!({"full":true,"seq":1,"upserts":[{"engine":"codex","nativeId":"n","cwd":"/tmp/example","configDir":"","state":"idle","title":"session","lastActivityAt":1000}],"removes":[]});
        tx.cli_directory("d", &directory).await.unwrap();
        let input =
            json!({"delivery":"queue","requestId":"r","clientMessageId":"c","text":"synthetic"});
        let one = tx.cli_submit(KEY, &input, &cipher).await.unwrap();
        assert_eq!(one, tx.cli_submit(KEY, &input, &cipher).await.unwrap());
        let mut other = input.clone();
        other["text"] = json!("different");
        assert_eq!(
            tx.cli_submit(KEY, &other, &cipher).await,
            Err(CoreError::Conflict)
        );
        tx.commit().await.unwrap();
        let claim = || async {
            let mut tx = store.write(&ctx, &f).await.unwrap();
            let claim = tx
                .cli_claim(KEY, a, Some("terminal"), &cipher)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            claim
        };
        let (first, second) = tokio::join!(claim(), claim());
        assert_ne!(first.is_some(), second.is_some());
        let op = first.or(second).unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            &format!(
                "UPDATE app.devices SET connection='{b}' WHERE wid=app.current_wid() AND id='d'"
            ),
        )
        .await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        assert_eq!(tx.cli_connected("d", a).await, Err(CoreError::Busy));
        assert_eq!(tx.cli_connected("d", b).await, Err(CoreError::Busy));
        assert_eq!(tx.cli_link("d", a).await, Err(CoreError::Busy));
        tx.cli_link("d", b).await.unwrap();
        assert_eq!(tx.cli_connected("d", a).await, Err(CoreError::Busy));
        tx.cli_recover(true, &cipher).await.unwrap();
        assert!(tx.cli_claim(KEY, b, None, &cipher).await.unwrap().is_none());
        let reply = json!({"opId":op.id,"ok":true,"result":{"started":true,"turn":1,"delivery":"unconfirmed"}});
        assert!(!tx.cli_reply("another", &reply, &cipher).await.unwrap());
        assert!(tx.cli_reply("d", &reply, &cipher).await.unwrap());
        assert_eq!(
            tx.cli_send_receipt(KEY, "r", "c").await.unwrap()["status"],
            "claimed"
        );
        let mut late = reply;
        late["result"]["delivery"] = json!("confirmed");
        assert!(tx.cli_reply("d", &late, &cipher).await.unwrap());
        let saved = tx.cli_send_receipt(KEY, "r", "c").await.unwrap();
        assert_eq!(saved["status"], "confirmed");
        assert!(tx.cli_reply("d", &late, &cipher).await.unwrap());
        assert_eq!(saved, tx.cli_send_receipt(KEY, "r", "c").await.unwrap());
        assert!(tx.cli_claim(KEY, b, None, &cipher).await.unwrap().is_none());
        let mut history = json!({"items":[{"id":"a","kind":"user","ts":1,"text":"first","seq":1},{"id":"b","kind":"assistant","ts":1,"text":"second","seq":1}],"epoch":2});
        assert!(tx.cli_history(KEY, &history, &cipher).await.unwrap());
        history["epoch"] = json!(1);
        assert!(!tx.cli_history(KEY, &history, &cipher).await.unwrap());
        let page = tx.cli_page(KEY, Some("b"), false, &cipher).await.unwrap();
        assert_eq!(page["items"][0]["id"], "a");
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[test]
fn route_count_and_timeouts() {
    assert_eq!(ROUTES.len(), 51);
    assert_eq!(timeout_ms("send"), 70000);
    assert_eq!(timeout_ms("compact"), 300000);
}

#[tokio::test]
async fn pi_fractional_directory_roundtrips_as_integer_millis() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        let mut v = json!({"type":"cli.sessions","full":true,"seq":1,"upserts":[{
            "engine":"pi","nativeId":"sample","configDir":"","cwd":"/sample","state":"stopped",
            "title":"test","createdAt":1700000000000.75,"lastActivityAt":1700000000002.5
        }],"removes":[]});
        pi_time::frame(&mut v);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.cli_directory("device", &v).await.unwrap();
        tx.commit().await.unwrap();
        let rows = store
            .read(&ctx)
            .await
            .unwrap()
            .cli_list(Some("device:pi:sample"))
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        for field in ["createdAt", "lastActivityAt"] {
            assert!(rows[0][field].is_i64());
            assert_eq!(rows[0][field], v["upserts"][0][field]);
        }
    }
    isolated(scenario).await
}
