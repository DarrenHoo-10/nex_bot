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
        let created = tx.vault_mask_epoch().await.unwrap();
        let material = tx
            .vault_resolve(&key, id, version, &["pwd".into()], &audit)
            .await
            .expect("sink");
        assert!(material.field("pwd") == Some("fixture-canary"));
        assert_eq!(tx.vault_mask_epoch().await.unwrap(), created);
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
        let edited = tx.vault_mask_epoch().await.unwrap();
        assert!(edited > created);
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
        let deleted = tx.vault_mask_epoch().await.unwrap();
        assert!(deleted > edited);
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
        assert!(tx.vault_mask_epoch().await.unwrap() > deleted);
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
        let before_purge = tx.vault_mask_epoch().await.unwrap();
        assert!(!tx.vault_purge().await.expect("last page"));
        assert!(tx.vault_item(id, false).await.is_err());
        assert!(tx.vault_mask_epoch().await.unwrap() > before_purge);
        tx.commit().await.expect("done");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn cli_secret_cards_project_into_cli_requests_overview_and_emit_vault_cli_notices() {
    use core_domain::{
        domains::{
            cli_environment::calls::{GroupScope, Live, Request},
            sync_push::now_ms,
        },
        legacy_crypto::WorkspaceCipher,
    };
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        let cipher = WorkspaceCipher::from_root(&[9; 32], None).expect("cipher");
        let vault_key = VaultKey::from_root(&[9; 32], None).expect("vault key");
        let session_key = "dev1:pi:sess1";
        let other_key = "dev1:pi:sess2";
        let socket = Uuid::new_v4();
        let generation = Uuid::new_v4();
        db.seed(
            &store,
            &ctx,
            &f,
            &format!(
                "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                 INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
                     VALUES(app.current_wid(),'dev1','personal','local-owner','Mac','linux','1','bound','[]',1,1,'{socket}');
                 INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,last_activity_at,hidden,first_seen_at,updated_at)
                     VALUES(app.current_wid(),'{session_key}','dev1','pi','sess1','','/tmp','S1','idle',10,0,10,10),
                           (app.current_wid(),'{other_key}','dev1','pi','sess2','','/tmp','S2','idle',10,0,10,10);"
            ),
        )
        .await;

        let mut topics = store.subscribe_topics();
        let live = Live {
            key: session_key.into(),
            socket,
            generation,
            stopped: false,
            live_in: "nexbot".into(),
            via: "rpc".into(),
            started_or_continued: true,
            project: None,
            group: GroupScope::Personal,
        };

        // Issue a CLI fill card via nex_vault_write.
        let fill_frame = json!({
            "type": "cli.secret.call",
            "ref": "pi:sess1",
            "command": "request",
            "callId": "fill-1",
            "args": {
                "scene": "SiliconFlow Embedding & Rerank",
                "form": {
                    "fields": [
                        {"key": "api_key", "label": "API Key", "type": "password", "required": true},
                        {"key": "base_url", "label": "Base URL", "type": "url", "required": false}
                    ]
                }
            }
        });
        let mut fill_req = Request::parse("dev1", &fill_frame).expect("parse");
        fill_req.bind_write_check(std::sync::Arc::new(|| Ok(())));
        let mut tx = store.write(&ctx, &f).await.expect("write");
        let nex::Outcome::Saved(fill_card) = tx
            .nex_vault_write(&vault_key, &live, &fill_req, "fill-1")
            .await
            .expect("fill")
        else {
            panic!("expected saved fill card");
        };
        let fill_rid = fill_card["requestId"].as_str().expect("rid").to_owned();
        // Also create non-CLI and expired cards that must be excluded from CLI requests.
        tx.vault_issue(
            "bot:b1",
            false,
            &json!({"scene":"Bot Only","form":{"fields":[{"key":"k","label":"K","type":"password"}]}}),
        )
        .await
        .expect("bot fill");
        sqlx::query(
            "INSERT INTO app.vault_requests(wid,id,kind,scene,form_json,requester,cli_request_id,status,created_at,expires_at)
             VALUES($1,'expired-cli','fill','Old','{\"fields\":[{\"key\":\"k\",\"label\":\"K\",\"type\":\"password\",\"required\":true}]}'::jsonb,$2,'sec-req-expired','pending',1,2)",
        )
        .bind(db.wid)
        .bind(format!("cli:{session_key}"))
        .execute(tx.connection())
        .await
        .expect("expired");
        // Seed a regular cli_agent_requests card on the same session to verify merge & sort.
        let regular_created = fill_card["expiresAt"].as_i64().unwrap() - 86_400_000 - 10;
        sqlx::query(
            "INSERT INTO app.cli_agent_requests(wid,id,session_key,kind,tool,summary_json,status,created_at,expires_at)
             VALUES($1,'perm-1',$2,'permission','Bash',$3,'pending',$4,$5)",
        )
        .bind(db.wid)
        .bind(session_key)
        .bind(cipher.encrypt_json(&json!({"summary":"run cmd"})).expect("enc"))
        .bind(regular_created)
        .bind(now_ms() + 60_000)
        .execute(tx.connection())
        .await
        .expect("regular");
        tx.commit().await.expect("commit");

        let notice = topics.try_recv().expect("vault.cli notice");
        assert_eq!(notice.topic, crate::postgres::topics::VAULT_CLI);

        let mut read = store.read(&ctx).await.expect("read");
        let all = read.cli_requests(None, &cipher).await.expect("all");
        assert_eq!(all.len(), 2);
        assert_eq!(all[0]["id"], "perm-1");
        let projected = &all[1];
        assert!(
            projected["id"]
                .as_str()
                .is_some_and(|s| s.starts_with("sec-req-"))
        );
        assert_eq!(projected["key"], session_key);
        assert_eq!(projected["kind"], "secret-fill");
        assert_eq!(projected["tool"], "nexbot:secret:fill");
        assert_eq!(projected["summary"], "SiliconFlow Embedding & Rerank");
        assert!(projected["createdAt"].is_i64());
        assert_eq!(projected["expiresAt"], fill_card["expiresAt"]);
        assert_eq!(projected["secret"]["requestId"], fill_rid);
        assert_eq!(projected["secret"]["kind"], "fill");
        assert_eq!(
            projected["secret"]["scene"],
            "SiliconFlow Embedding & Rerank"
        );
        assert_eq!(projected["secret"]["status"], "pending");
        assert_eq!(projected["secret"]["update"], false);
        assert!(projected["secret"].get("itemId").is_none());
        assert_eq!(
            projected["secret"]["form"]["fields"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        // Filtered by key: session_key sees both, other_key sees none.
        assert_eq!(
            read.cli_requests(Some(session_key), &cipher)
                .await
                .expect("for session")
                .len(),
            2
        );
        assert!(
            read.cli_requests(Some(other_key), &cipher)
                .await
                .expect("for other")
                .is_empty()
        );
        // Overview counts session_key as waiting even after regular card is removed.
        drop(read);
        let mut tx = store.write(&ctx, &f).await.expect("drop perm");
        sqlx::query("DELETE FROM app.cli_agent_requests WHERE wid=$1 AND id='perm-1'")
            .bind(db.wid)
            .execute(tx.connection())
            .await
            .expect("delete perm");
        let overview = tx
            .cli_overview(&["dev1".to_owned()], &[])
            .await
            .expect("overview");
        assert_eq!(overview["waiting"], 1);
        // Submit the fill card to create the secret item.
        let submitted = tx
            .vault_decide(
                &vault_key,
                &fill_rid,
                Decision::Submit,
                &json!({"values":{"api_key":"sk-fixture-secret-value"}}),
                "user-sess",
                Some("Mac"),
            )
            .await
            .expect("submit");
        let item_id = submitted["itemId"].as_str().expect("item").to_owned();
        tx.commit().await.expect("submit commit");
        while topics.try_recv().is_ok() {}

        // Issue a CLI reveal card and verify secret-reveal projection + VAULT_CLI notice on Reveal.
        let reveal_frame = json!({
            "type": "cli.secret.call",
            "ref": "pi:sess1",
            "command": "reveal",
            "callId": "rev-1",
            "args": {"itemId": item_id}
        });
        let mut reveal_req = Request::parse("dev1", &reveal_frame).expect("parse reveal");
        reveal_req.bind_write_check(std::sync::Arc::new(|| Ok(())));
        let mut tx = store.write(&ctx, &f).await.expect("reveal write");
        let nex::Outcome::Saved(reveal_card) = tx
            .nex_vault_write(&vault_key, &live, &reveal_req, "rev-1")
            .await
            .expect("reveal issue")
        else {
            panic!("expected reveal card");
        };
        let reveal_rid = reveal_card["requestId"]
            .as_str()
            .expect("reveal rid")
            .to_owned();
        tx.commit().await.expect("reveal commit");
        assert_eq!(
            topics.try_recv().expect("reveal create notice").topic,
            crate::postgres::topics::VAULT_CLI
        );

        let rows = store
            .read(&ctx)
            .await
            .expect("read")
            .cli_requests(Some(session_key), &cipher)
            .await
            .expect("cli requests");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["kind"], "secret-reveal");
        assert_eq!(rows[0]["tool"], "nexbot:secret:reveal");
        assert_eq!(rows[0]["secret"]["requestId"], reveal_rid);
        assert_eq!(rows[0]["secret"]["kind"], "reveal");
        assert_eq!(rows[0]["secret"]["itemId"], item_id);
        assert_eq!(rows[0]["secret"]["update"], false);
        assert_eq!(rows[0]["secret"]["status"], "pending");

        // Deciding reveal must emit VAULT_CLI notice and remove card from cli_requests.
        let mut tx = store.write(&ctx, &f).await.expect("decide reveal");
        let revealed = tx
            .vault_decide(
                &vault_key,
                &reveal_rid,
                Decision::Reveal,
                &Value::Null,
                "user-sess",
                None,
            )
            .await
            .expect("revealed");
        assert_eq!(revealed["values"]["api_key"], "sk-fixture-secret-value");
        tx.commit().await.expect("reveal decide commit");
        assert_eq!(
            topics.try_recv().expect("reveal decide notice").topic,
            crate::postgres::topics::VAULT_CLI
        );
        assert!(
            store
                .read(&ctx)
                .await
                .expect("read")
                .cli_requests(Some(session_key), &cipher)
                .await
                .expect("empty")
                .is_empty()
        );

        // Editing/deleting an item with a pending CLI reveal card expires it and notifies VAULT_CLI.
        let reveal_frame2 = json!({
            "type": "cli.secret.call",
            "ref": "pi:sess1",
            "command": "reveal",
            "callId": "rev-2",
            "args": {"itemId": item_id}
        });
        let mut reveal_req2 = Request::parse("dev1", &reveal_frame2).expect("parse reveal2");
        reveal_req2.bind_write_check(std::sync::Arc::new(|| Ok(())));
        let mut tx = store.write(&ctx, &f).await.expect("reveal2");
        tx.nex_vault_write(&vault_key, &live, &reveal_req2, "rev-2")
            .await
            .expect("reveal2 issue");
        tx.commit().await.expect("reveal2 commit");
        while topics.try_recv().is_ok() {}
        let mut tx = store.write(&ctx, &f).await.expect("patch");
        tx.vault_edit(
            &vault_key,
            &item_id,
            Edit::Patch,
            &json!({"expectedVersion":1,"values":{"api_key":"sk-fixture-updated-value"}}),
            &Audit::app("user:user-sess", None),
        )
        .await
        .expect("patch");
        tx.commit().await.expect("patch commit");
        assert_eq!(
            topics.try_recv().expect("patch expire notice").topic,
            crate::postgres::topics::VAULT_CLI
        );
        assert!(
            store
                .read(&ctx)
                .await
                .expect("read")
                .cli_requests(Some(session_key), &cipher)
                .await
                .expect("empty after patch")
                .is_empty()
        );
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn committed_masks_are_cached_but_a_rolled_back_epoch_is_reusable() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let key = VaultKey::from_root(&[21; 32], None).unwrap();
        let audit = Audit::app("test", None);
        let body = |value: &str| {
            json!({
                "scene":"fixture",
                "form":{"fields":[{"type":"password","key":"pwd","label":"PIN"}]},
                "values":{"pwd":value},
            })
        };
        let mut notices = store.subscribe_topics();
        let mut watch = crate::domains::runtime::RuntimeWatch::new(db.wid);
        let stamp = watch.snapshot().await;
        let mut baseline = store.read(&ctx).await.unwrap();
        let (initial, empty) = baseline.vault_mask_snapshot(&key).await.unwrap();
        assert_eq!(initial, 0);
        assert!(empty.is_empty());
        let mut aborted = store.write(&ctx, &f).await.unwrap();
        aborted
            .vault_create(&key, &body("discarded-value"), "test", &audit)
            .await
            .unwrap();
        let (candidate, pending) = aborted.vault_mask_snapshot(&key).await.unwrap();
        assert!(pending.contains("discarded-value"));
        drop(aborted);
        assert!(notices.try_recv().is_err());

        let mut write = store.write(&ctx, &f).await.unwrap();
        let item = write
            .vault_create(&key, &body("committed-value"), "test", &audit)
            .await
            .unwrap();
        assert_eq!(write.vault_mask_epoch().await.unwrap(), candidate);
        assert!(notices.try_recv().is_err());
        assert!(watch.if_current(stamp, || ()).is_some());
        // No baseline row exists yet. A new receipt cannot install epoch
        // zero over the first secret, even while its insert is in flight.
        let mut first = store.write(&ctx, &f).await.unwrap();
        assert_eq!(first.vault_mask_epoch().await.unwrap(), initial);
        let (validation, committed) = tokio::join!(
            biased;
            first.check_vault_mask_epoch(initial),
            write.commit()
        );
        committed.unwrap();
        assert_eq!(validation, Err(CoreError::Conflict));
        drop(first);
        assert_eq!(notices.try_recv().unwrap().topic, VAULT_MASK_TOPIC);
        assert!(watch.if_current(stamp, || ()).is_none());

        let mut read = store.read(&ctx).await.unwrap();
        let (epoch, current) = read.vault_mask_snapshot(&key).await.unwrap();
        assert_eq!(epoch, candidate);
        assert!(current.contains("committed-value"));
        assert!(!current.contains("discarded-value"));
        assert!(key.cached_masks(Uuid::new_v4(), db.cut).is_none());
        assert!(key.cached_masks(db.wid, Uuid::new_v4()).is_none());
        // A slower reader can finish later without downgrading the cache.
        assert!(
            baseline
                .vault_mask_snapshot(&key)
                .await
                .unwrap()
                .1
                .is_empty()
        );
        assert!(Arc::ptr_eq(
            &current,
            &read.vault_mask_snapshot(&key).await.unwrap().1
        ));
        drop(baseline);
        drop(read);

        // A ciphertext-only rotation changes no vault_items.version.
        let id = item["id"].as_str().unwrap();
        let values = vault::merge(&item["form"], &json!({"pwd":"rotated-value"}), None).unwrap();
        let mut write = store.write(&ctx, &f).await.unwrap();
        sqlx::query("UPDATE app.secrets SET ciphertext=$2 WHERE id='vault:'||$1")
            .bind(id)
            .bind(key.seal(id, &values).unwrap())
            .execute(write.connection())
            .await
            .unwrap();
        write.commit().await.unwrap();
        let (rotated, active) = store
            .read(&ctx)
            .await
            .unwrap()
            .vault_mask_snapshot(&key)
            .await
            .unwrap();
        assert!(rotated > epoch);
        assert!(active.contains("rotated-value"));
        assert!(!active.contains("committed-value"));
        assert!(current.contains("committed-value"));
        let mut stale = store.write(&ctx, &f).await.unwrap();
        assert_eq!(
            stale.check_vault_mask_epoch(epoch).await,
            Err(CoreError::Conflict)
        );
        drop(stale);

        // Two settlements can both validate before either commits. Neither
        // advances the epoch, and checks never survive a transaction.
        let mut a = store.write(&ctx, &f).await.unwrap();
        let mut b = store.write(&ctx, &f).await.unwrap();
        a.check_vault_mask_epoch(rotated).await.unwrap();
        a.check_vault_mask_epoch(rotated).await.unwrap();
        b.check_vault_mask_epoch(rotated).await.unwrap();
        a.commit().await.unwrap();
        b.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        assert_eq!(read.vault_mask_epoch().await.unwrap(), rotated);
        assert!(
            !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT FROM app.vault_mask_checks)")
                .fetch_one(read.connection())
                .await
                .unwrap()
        );
    })
    .await;
}

#[tokio::test]
async fn competing_bot_and_cli_fills_respect_each_scope_and_supersede_once() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        for (first, second, conv) in [("bot:a", "bot:b", Some("shared")), ("cli:q", "cli:q", None)]
        {
            let issue = async |actor: &str, scene: &str| {
                let mut tx = store.write(&ctx, &fence).await?;
                let card = tx
                    .vault_issue(
                        actor,
                        false,
                        &json!({
                            "scene":scene,"conversationId":conv,
                            "form":{"fields":[{"key":"pwd","label":"PIN","type":"password"}]}
                        }),
                    )
                    .await?;
                tx.commit().await?;
                Ok::<_, CoreError>(card["requestId"].as_str().unwrap().to_owned())
            };
            let (a, b) = tokio::join!(issue(first, "one"), issue(second, "two"));
            let original = a.unwrap();
            b.unwrap();
            let (a, b) = tokio::join!(issue(first, "three"), issue(second, "four"));
            assert!(matches!(
                (a, b),
                (Ok(_), Err(CoreError::Vault { status: 429, .. }))
                    | (Err(CoreError::Vault { status: 429, .. }), Ok(_))
            ));
            let (a, b) = tokio::join!(issue(first, "one"), issue(first, "one"));
            a.unwrap();
            b.unwrap();
            let mut tx = store.read(&ctx).await.unwrap();
            assert_eq!(
                tx.vault_request_status(&original).await.unwrap().as_deref(),
                Some("superseded")
            );
            let pending: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.vault_requests WHERE status='pending'
                 AND conversation_id IS NOT DISTINCT FROM $1",
            )
            .bind(conv)
            .fetch_one(tx.connection())
            .await
            .unwrap();
            assert_eq!(pending, 3);
        }
    })
    .await;
}

#[tokio::test]
async fn parallel_creates_succeed_and_only_one_card_uses_the_final_hourly_reveal() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        let key = VaultKey::from_root(&[1; 32], None).unwrap();
        let create = async |scene: &str| {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let item = tx
                .vault_create(
                    &key,
                    &json!({
                        "scene":scene, "values":{"pwd":"fixture"},
                        "form":{"fields":[{"key":"pwd","label":"PIN","type":"password"}]}
                    }),
                    "cli:q",
                    &Audit::app("cli:q", None),
                )
                .await
                .unwrap();
            let card = tx
                .vault_issue("user", true, &json!({"itemId":item["id"]}))
                .await
                .unwrap();
            tx.commit().await.unwrap();
            card["requestId"].as_str().unwrap().to_owned()
        };
        let (a, b) = tokio::join!(create("one"), create("two"));
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.vault_events(wid,id,item_id,actor,action,channel,created_at)
             SELECT app.current_wid(), n::text, 'prior', 'user:s', 'reveal', 'app',
                    floor(extract(epoch FROM clock_timestamp())*1000)::bigint
             FROM generate_series(1,19) AS prior(n)",
        )
        .await;
        let reveal = async |id: &str| {
            let mut tx = store.write(&ctx, &fence).await?;
            tx.vault_decide(&key, id, Decision::Reveal, &Value::Null, "s", None)
                .await?;
            tx.commit().await?;
            Ok::<_, CoreError>(())
        };
        let results = tokio::join!(reveal(&a), reveal(&b));
        let pending = match results {
            (Ok(()), Err(CoreError::Vault { status: 429, .. })) => b,
            (Err(CoreError::Vault { status: 429, .. }), Ok(())) => a,
            other => panic!("expected exactly one reveal, got {other:?}"),
        };
        let mut tx = store.read(&ctx).await.unwrap();
        assert_eq!(
            tx.vault_request_status(&pending).await.unwrap().as_deref(),
            Some("pending")
        );
        let counts: (i64, i64) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE action='create'), count(*) FILTER (WHERE action='reveal')
             FROM app.vault_events",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(counts, (2, 20));
    })
    .await;
}
