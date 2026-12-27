use super::*;
fn request(op: Op, object: &str, data: Value) -> Request {
    Request {
        op,
        object: object.into(),
        sub: String::new(),
        data,
    }
}
#[tokio::test]
async fn acl_is_checked_before_cli_paging_and_memory_updates() {
    async fn scenario(db: Database) {
        let key = VaultKey::from_root(&[9; 32], None).expect("key");
        let (grant, svc, store) = seed(&db, "muse", &key).await;
        let auth = sha(get(&grant, "token").expect("token"));
        let ctx = context(db.wid, Principal::ExternalBot("b".into())).await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.group_cli_sessions VALUES(app.current_wid(),'lead','team')",
        )
        .await;
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        tx.lock_workflow().await.expect("writer holds lock");
        let mut read = store.read(&ctx).await.expect("snapshot");
        let page = read
            .external_query(&EXTENDED, Some(&auth), &req(Op::Sessions, json!({})))
            .await
            .expect("read without writer");
        assert_eq!(json_response(page)["total"], 44);
        assert!(
            read.external_query(
                &EXTENDED,
                Some(&auth),
                &request(Op::Session, "team-worker", json!({}))
            )
            .await
            .is_err()
        );
        assert!(
            read.external_query(&EXTENDED, Some(&auth), &req(Op::Rotate, json!({})))
                .await
                .is_err()
        );
        drop(read);
        let list = json_response(
            tx.external_api(&svc, &auth, &req(Op::Sessions, json!({})))
                .await
                .expect("list"),
        );
        assert_eq!(list["total"], 44);
        assert_eq!(list["sessions"][39]["key"], "session39");
        for object in ["lead", "team-worker", "ops-worker"] {
            for op in [Op::Session, Op::SendCli, Op::Interrupt] {
                assert!(
                    tx.external_api(&svc, &auth, &request(op, object, json!({})))
                        .await
                        .is_err()
                );
            }
        }
        for op in [Op::Memory, Op::EditMemory] {
            for id in ["missing", "private", "absent"] {
                let Err(err) = tx
                    .external_api(&svc, &auth, &request(op, id, json!({})))
                    .await
                else {
                    panic!("missing ACL")
                };
                assert_eq!(err.public().status, 403);
                assert_eq!(
                    err.public().message,
                    if op == Op::Memory {
                        "受限记忆不支持外部读取"
                    } else {
                        "受限记忆不支持外部修改"
                    }
                );
            }
            let answer = tx
                .external_api(
                    &svc,
                    &auth,
                    &request(
                        op,
                        "memory:m1",
                        json!({"sourceRef":"owner","actor":"owner"}),
                    ),
                )
                .await
                .expect("access");
            assert_eq!(json_response(answer)["id"], "m1");
        }
        tx.commit().await.expect("done");
    }
    isolated(scenario).await;
}
#[test]
fn secret_aliases_and_rest_limits() {
    for op in [Op::Rename, Op::DeleteSecret, Op::RequestSecret] {
        for (mut v, expected) in [
            (json!({"version":1}), 1),
            (json!({"version":1,"expectedVersion":2}), 2),
        ] {
            super::super::api::normalize(op, &mut v).expect("valid");
            assert_eq!(v["expectedVersion"], expected);
        }
        for mut v in [
            json!({"version":0}),
            json!({"version":1.2}),
            json!({"version":"1"}),
            json!({"version":null}),
        ] {
            assert!(super::super::api::normalize(op, &mut v).is_err());
        }
    }
    let mut v = json!({});
    super::super::api::normalize(Op::DeleteSecret, &mut v).expect("optional");
    assert!(v.get("expectedVersion").is_none());
    for (op, default, upper) in [
        (Op::Recall, 10, 30),
        (Op::Memories, 30, 100),
        (Op::Search, 10, 20),
    ] {
        for (mut v, limit) in [
            (json!({}), default),
            (json!({"limit":"5"}), 5),
            (json!({"limit":"500"}), upper),
            (json!({"limit":"0"}), 1),
        ] {
            super::super::api::normalize(op, &mut v).expect("page");
            assert_eq!(v["limit"], limit);
        }
    }
}
#[tokio::test]
async fn imported_member_without_cursor_can_read_and_delete_is_idempotent() {
    async fn scenario(db: Database) {
        let key = VaultKey::from_root(&[9; 32], None).expect("key");
        let (grant, svc, store) = seed(&db, "muse", &key).await;
        let auth = sha(get(&grant, "token").expect("token"));
        let signal = sha(get(&grant, "signalKey").expect("signal"));
        let ctx = context(db.wid, Principal::ExternalBot("b".into())).await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store,&ctx,&f,"INSERT INTO app.native_groups(wid,id,name,rules,version,archived,read_seq,updated_at) VALUES(app.current_wid(),'g','G','{}',1,0,0,0);
            INSERT INTO app.group_roots VALUES(app.current_wid(),'root',0,0,'s',0);
            INSERT INTO app.group_messages(wid,id,group_id,root_id,author,content,mentions,route,note,created_at,return_pending)
            VALUES(app.current_wid(),'m','g','root','owner','legacy','[]','quiet','',1,0);
            INSERT INTO app.group_members(wid,group_id,bot_id,position,manager) VALUES(app.current_wid(),'g','b',1,0);
            DELETE FROM app.external_bot_group_cursors WHERE wid=app.current_wid()").await;
        let mut ro = store.read(&ctx).await.expect("read");
        assert_eq!(ro.external_joined("g", "b").await.expect("pre v128"), 0);
        assert!(ro.external_joined("g", "outsider").await.is_err());
        assert_eq!(
            ro.external_signal_read(&EXTENDED, &signal)
                .await
                .expect("unread")["wake"],
            true
        );
        drop(ro);
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        let r = request(Op::ReadChat, "group:g", json!({}));
        let page = json_response(tx.external_api(&svc, &auth, &r).await.expect("page"));
        assert_eq!(page["messages"][0]["text"], "legacy");
        let (last, joined): (i64, i64) = sqlx::query_as(
            "SELECT read_seq,joined_seq FROM app.external_bot_group_cursors WHERE wid=$1",
        )
        .bind(db.wid)
        .fetch_one(tx.connection())
        .await
        .expect("upsert");
        assert!(last > 0);
        assert_eq!(joined, 0);
        tx.external_membership("g", "b", None)
            .await
            .expect("before cascade");
        sqlx::query("DELETE FROM app.native_groups WHERE wid=$1 AND id='g'")
            .bind(db.wid)
            .execute(tx.connection())
            .await
            .expect("delete");
        tx.external_membership("g", "b", None)
            .await
            .expect("after cascade");
        tx.commit().await.expect("commit");
    }
    isolated(scenario).await;
}
#[tokio::test]
async fn typed_dm_binds_files_only_for_sender_and_scopes_the_device_and_removal_hooks() {
    async fn scenario(db: Database) {
        let key = VaultKey::from_root(&[9; 32], None).expect("key");
        let (grant, svc, store) = seed(&db, "muse", &key).await;
        let auth = sha(get(&grant, "token").expect("token"));
        let ctx = context(db.wid, Principal::ExternalBot("b".into())).await;
        let owner = context(db.wid, Principal::User("local-owner".into())).await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        let dm = json_response(
            tx.external_api(&svc, &auth, &request(Op::ReadChat, "dm", json!({})))
                .await
                .expect("read"),
        );
        assert_eq!(
            dm["messages"][0]["attachments"][0]["downloadPath"],
            "/api/ext/v1/attachments/file"
        );
        for text in ["text", "text\n\n[a_b_](/api/attachments/file)"] {
            let r = request(Op::SendChat, "dm", json!({"text":text,"fileIds":["file"]}));
            assert_eq!(
                json_response(tx.external_api(&svc, &auth, &r).await.expect("publish"))["seq"],
                2
            );
        }
        let mut bad = request(Op::SendChat, "dm", json!({"fileIds":["wrong"]}));
        assert!(tx.external_api(&svc, &auth, &bad).await.is_err());
        bad.data["opKey"] = json!("duplicate");
        assert_eq!(
            json_response(tx.external_api(&svc, &auth, &bad).await.expect("replay"))["duplicate"],
            true
        );
        assert!(tx.external_forget_device("device").await.is_err());
        assert!(tx.remove_external(&EXTENDED, "b").await.is_err());
        tx.commit().await.expect("delivered");
        db.seed(&store,&ctx,&f,"UPDATE app.external_bots SET linked_device_id='device',wake_status='active',wake_url='https://test.example' WHERE wid=app.current_wid();
          INSERT INTO app.external_holds VALUES(app.current_wid(),'device','b','{}')").await;
        let mut ro = store.read(&owner).await.expect("read");
        assert_eq!(
            ro.external_wakeable_devices().await.expect("devices"),
            ["device"]
        );
        assert!(
            ro.external_device_wake_info("device")
                .await
                .expect("device")
                .expect("linked")
                .wakeable
        );
        drop(ro);
        let mut tx = store.write(&owner, &f).await.expect("owner");
        tx.external_forget_device("device").await.expect("unlink");
        assert!(
            tx.external_device_wake_info("device")
                .await
                .expect("removed")
                .is_none()
        );
        assert!(
            !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM app.external_holds WHERE wid=$1)"
            )
            .bind(db.wid)
            .fetch_one(tx.connection())
            .await
            .expect("cleared")
        );
        assert!(tx.remove_external(&EXTENDED, "b").await.expect("remove"));
        assert!(!tx.remove_external(&EXTENDED, "b").await.expect("again"));
        tx.commit().await.expect("done");
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        assert!(
            tx.external_api(&svc, &auth, &req(Op::Me, json!({})))
                .await
                .is_err()
        );
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn hold_expiry_manual_retry_sleep_and_device_errors() {
    async fn scenario(db: Database) {
        let key = VaultKey::from_root(&[9; 32], None).expect("key");
        let (grant, svc, store) = seed(&db, "grok", &key).await;
        let auth = sha(get(&grant, "token").expect("token"));
        let ctx = context(db.wid, Principal::ExternalBot("b".into())).await;
        let owner = context(db.wid, Principal::User("local-owner".into())).await;
        let device = context(db.wid, Principal::Device("device".into())).await;
        let job = context(db.wid, Principal::Job(WAKE.into())).await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        let mut tx = store.write(&device, &f).await.expect("status");
        let Err(e) = tx
            .external_hold_status(&EXTENDED, "device", &json!({"seq":1.5}))
            .await
        else {
            panic!("invalid seq")
        };
        assert_eq!(e.public().message, "租约序号无效");
        drop(tx);
        let mut tx = store.write(&ctx, &f).await.expect("link");
        tx.external_api(
            &svc,
            &auth,
            &req(Op::Link, json!({"machineId":"Test-Device"})),
        )
        .await
        .expect("link");
        let r = request(Op::DeviceWake, "device", json!({}));
        for (status, detail) in [
            ("none", "该设备未配置远程唤醒"),
            ("failed", "唤醒已失效，请重新绑定"),
        ] {
            sqlx::query("UPDATE app.external_bots SET wake_status=$2,wake_error=$3 WHERE wid=$1")
                .bind(db.wid)
                .bind(status)
                .bind((status == "failed").then_some(detail))
                .execute(tx.connection())
                .await
                .expect("status");
            let v = json_response(tx.external_api(&svc, &auth, &r).await.expect("wake"));
            assert_eq!(v, json!({"online":true,"ok":false,"detail":detail}));
        }
        sqlx::query("UPDATE app.external_bots SET wake_status='active',wake_url='https://test.example',wake_error=NULL WHERE wid=$1").bind(db.wid).execute(tx.connection()).await.expect("active");
        tx.commit().await.expect("setup");
        let mut tx = store.write(&owner, &f).await.expect("owner");
        let args = json!({"deviceId":"device"});
        let Response::Pending(ticket) = tx
            .external_owner(&svc, Op::Wake, &args)
            .await
            .expect("wake")
        else {
            panic!("pending")
        };
        tx.commit().await.expect("queue");
        // A CLI wake may join a live D22 lease only after D04 has
        // committed its own send intent for exactly that device.
        let mut tx = store.write(&job, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let effect = tx
            .device_intent("device.wake", "cli-start", "device")
            .await
            .unwrap();
        assert!(matches!(
            tx.bound_device_hold(&svc, effect.as_str(), "device").await,
            Err(CoreError::StaleFence)
        ));
        let attempt = tx.device_claim(&effect).await.unwrap();
        tx.sending(&attempt).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&job, &f).await.unwrap();
        assert!(matches!(
            tx.bound_device_hold(&svc, effect.as_str(), "busy-device")
                .await,
            Err(CoreError::StaleFence)
        ));
        let Response::Pending(joined) = tx
            .bound_device_hold(&svc, effect.as_str(), "device")
            .await
            .unwrap()
        else {
            panic!("expected the existing hold")
        };
        assert_eq!(joined, ticket);
        assert!(tx.bound_hold_result(&joined).await.unwrap().is_none());
        tx.commit().await.unwrap();
        let mut tx = store.write(&job, &f).await.expect("dispatch");
        tx.lock_workflow().await.expect("lock");
        let a = tx.claim_due(WAKE, 1).await.expect("claim").remove(0);
        let d = tx
            .external_dispatch(&svc, &a)
            .await
            .expect("dispatch")
            .expect("live");
        assert!(tx.sending_external(&svc, &a, &d).await.expect("send"));
        tx.finish_external(&a, &d, None).await.expect("uncertain");
        assert_eq!(
            tx.effect_state(&a.key).await.expect("outbox"),
            Some(crate::events::EffectState::Unknown)
        );
        assert_eq!(
            tx.bound_hold_result(&joined).await.unwrap().unwrap()["unknown"],
            true
        );
        tx.finish(&attempt, Outcome::Unknown).await.unwrap();
        tx.commit().await.expect("timeout");
        let mut tx = store.write(&owner, &f).await.expect("owner");
        assert!(matches!(
            tx.wake_result(&ticket, None).await,
            Err(CoreError::UnknownEffect)
        ));
        let Response::Pending(fresh) = tx
            .external_owner(&svc, Op::Wake, &args)
            .await
            .expect("user retry")
        else {
            panic!("retry")
        };
        assert_ne!(fresh, ticket);
        tx.external_owner(&svc, Op::Sleep, &args)
            .await
            .expect("cancel");
        tx.commit().await.expect("save");
        let mut tx = store.write(&job, &f).await.expect("dispatch");
        tx.lock_workflow().await.expect("lock");
        let a = tx.claim_due(WAKE, 1).await.expect("claim").remove(0);
        assert!(
            tx.external_dispatch(&svc, &a)
                .await
                .expect("cancelled")
                .is_none()
        );
        tx.commit().await.expect("cancelled");
        let mut tx = store.write(&owner, &f).await.expect("owner");
        assert_eq!(
            tx.wake_result(&fresh, None)
                .await
                .expect("result")
                .expect("ready"),
            json!({"ok":false,"detail":"唤醒已取消","online":false})
        );
        assert!(
            tx.external_wait_state("device", None)
                .await
                .expect("cancellation")
                .1
        );
        drop(tx);
        db.seed(&store,&owner,&f,"UPDATE app.external_wakes SET created_at=1 WHERE wid=app.current_wid();
            UPDATE app.external_holds SET state=jsonb_build_object('unknown',true,'last',1,'unknownUntil',660001,'release',false,'renewing',true) WHERE wid=app.current_wid()").await;
        let mut tx = store.write(&job, &f).await.expect("job");
        tx.renew_external(&svc).await.expect("expiry");
        assert!(
            tx.claim_due(WAKE, 2)
                .await
                .expect("no blind retry")
                .is_empty()
        );
        tx.commit().await.expect("checked");
        let mut tx = store.write(&owner, &f).await.expect("owner");
        assert!(matches!(
            tx.external_owner(&svc, Op::Wake, &args)
                .await
                .expect("wake after expiry"),
            Response::Pending(_)
        ));
        tx.commit().await.expect("done");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn rebind_requires_live_bot_on_issue_and_consume() {
    async fn scenario(db: Database) {
        let key = VaultKey::from_root(&[9; 32], None).expect("key");
        let (_, svc, store) = seed(&db, "muse", &key).await;
        let owner = context(db.wid, Principal::User("local-owner".into())).await;
        let pair = context(db.wid, Principal::Callback("external.pair".into())).await;
        let f = owner.claim(&store, &call()).await.expect("claim");
        let mut tx = store.write(&owner, &f).await.expect("tx");
        let data = json!({"botId":"b","platform":"muse"});
        let code = json_response(
            tx.external_owner(&svc, Op::PairStart, &data)
                .await
                .expect("create"),
        );
        sqlx::query("UPDATE app.bots SET status='archived' WHERE wid=$1 AND id='b'")
            .bind(db.wid)
            .execute(tx.connection())
            .await
            .expect("archived");
        assert!(tx.external_owner(&svc, Op::PairStart, &data).await.is_err());
        tx.commit().await.expect("commit");
        let mut tx = store.write(&pair, &f).await.expect("tx");
        assert!(tx.external_pair(&svc, &code).await.is_err());
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn active_device_can_renew_only_after_uncertain_hold_authority_expires() {
    async fn scenario(db: Database) {
        let key = VaultKey::from_root(&[9; 32], None).expect("key");
        let (_, svc, store) = seed(&db, "grok", &key).await;
        let job = context(db.wid, Principal::Job(SWEEP.into())).await;
        let f = job.claim(&store, &call()).await.expect("claim");
        db.seed(&store,&job,&f,"INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version) VALUES(app.current_wid(),'busy-device','personal','local-owner','test','linux','1','bound','{}',1,1);
          UPDATE app.external_bots SET linked_device_id='busy-device',wake_status='active',wake_url='https://test.example' WHERE wid=app.current_wid();
          INSERT INTO app.external_holds SELECT app.current_wid(),'busy-device','b',jsonb_build_object('last',1,'unknown',true,'renewing',true,'unknownUntil',floor(extract(epoch FROM clock_timestamp())*1000)+600000)").await;
        let mut tx = store.write(&job, &f).await.expect("tick");
        tx.renew_external(&svc).await.expect("protected");
        assert!(tx.claim_due(WAKE, 1).await.expect("blocked").is_empty());
        sqlx::query("UPDATE app.external_holds SET state=state||jsonb_build_object('unknownUntil',1) WHERE wid=$1").bind(db.wid).execute(tx.connection()).await.expect("expired");
        tx.renew_external(&svc).await.expect("can renew");
        tx.renew_external(&svc)
            .await
            .expect("pending prevents duplicates");
        assert_eq!(tx.claim_due(WAKE, 2).await.expect("one new lease").len(), 1);
        tx.commit().await.expect("commit");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn device_sequence_cannot_authorize_an_unissued_or_foreign_hold() {
    async fn scenario(db: Database) {
        let key = VaultKey::from_root(&[9; 32], None).expect("key");
        let (_, _, store) = seed(&db, "grok", &key).await;
        let device = context(db.wid, Principal::Device("device".into())).await;
        let f = device.claim(&store, &call()).await.expect("claim");
        db.seed(&store,&device,&f,"UPDATE app.external_bots SET linked_device_id='device' WHERE wid=app.current_wid();
            INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'other','local-owner','active');
            INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at)
                VALUES(app.current_wid(),'other','grok',repeat('e',64),1,1);").await;
        let mut tx = store.write(&device, &f).await.expect("write");
        let now = tx.ext_lock().await.expect("lock");
        let forged = id();
        for (bot, origin) in [("b", "busy-device"), ("other", "device"), ("b", "device")] {
            let lease = id();
            let state =
                json!({"last":now,"issued":{"leaseId":lease,"leaseSeq":now,"startedAt":now}});
            sqlx::query("INSERT INTO app.external_holds(wid,device_id,bot_id,state) VALUES($1,$2,$3,$4) ON CONFLICT(wid,device_id) DO UPDATE SET bot_id=$3,state=$4")
                .bind(db.wid).bind(origin).bind(bot).bind(&state).execute(tx.connection()).await.expect("issuance");
            let wrong = if bot == "b" && origin == "device" {
                &forged
            } else {
                &lease
            };
            for seq in [0, 1, now, now + 59000] {
                let r = tx
                    .external_hold_status(&EXTENDED, "device", &json!({"lease":wrong,"seq":seq}))
                    .await
                    .expect("status");
                assert_eq!(r["superseded"], true);
                assert_eq!(r["release"], true);
                assert!(r["latestLeaseId"].is_null());
            }
            let saved: Value = sqlx::query_scalar(
                "SELECT state FROM app.external_holds WHERE wid=$1 AND device_id=$2 AND bot_id=$3",
            )
            .bind(db.wid)
            .bind(origin)
            .bind(bot)
            .fetch_one(tx.connection())
            .await
            .expect("unchanged");
            assert_eq!(saved, state);
        }
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn late_hold_receipts_settle_issued_leases_after_pending_expires() {
    async fn scenario(db: Database) {
        let key = VaultKey::from_root(&[9; 32], None).expect("key");
        let (_, svc, store) = seed(&db, "grok", &key).await;
        let owner = context(db.wid, Principal::User("local-owner".into())).await;
        let worker = context(db.wid, Principal::Job(WAKE.into())).await;
        let f = owner.claim(&store, &call()).await.expect("claim");
        db.seed(&store,&owner,&f,"UPDATE app.external_bots SET linked_device_id='device',wake_status='active',wake_url='https://test.example' WHERE wid=app.current_wid()").await;
        for (elapsed, status) in [(26000i64, 500), (60000, 204)] {
            let mut tx = store.write(&owner, &f).await.expect("issue");
            let Response::Pending(ticket) = tx
                .external_owner(&svc, Op::Wake, &json!({"deviceId":"device"}))
                .await
                .expect("hold")
            else {
                panic!("ticket")
            };
            tx.commit().await.expect("queued");
            let mut tx = store.write(&worker, &f).await.expect("dispatch");
            tx.lock_workflow().await.expect("lock");
            let a = tx.claim_due(WAKE, 1).await.expect("claim").remove(0);
            let job = tx
                .external_dispatch(&svc, &a)
                .await
                .expect("dispatch")
                .expect("live");
            assert!(tx.sending_external(&svc, &a, &job).await.expect("send"));
            tx.commit().await.expect("sent");
            let mut tx = store.write(&worker, &f).await.expect("age");
            tx.lock_workflow().await.expect("lock");
            sqlx::query("UPDATE app.external_holds SET state=jsonb_set(jsonb_set(state,'{pending,startedAt}',to_jsonb((state#>>'{pending,startedAt}')::bigint-$2::bigint)),
                 '{issued,startedAt}',to_jsonb((state#>>'{issued,startedAt}')::bigint-$2::bigint)) WHERE wid=$1 AND device_id='device'")
                .bind(db.wid).bind(elapsed).execute(tx.connection()).await.expect("elapsed");
            tx.commit().await.expect("aged");
            store
                .register_result(&worker, &f, &ExternalResult::Wake(&a, &job, Some(status)))
                .await
                .expect("receipt");
            let state:Value=sqlx::query_scalar("SELECT state FROM app.external_holds WHERE wid=$1 AND device_id='device' AND state->>'receipt'=$2")
                .bind(db.wid).bind(ticket).fetch_one(&db.admin).await.expect("state");
            assert!(state["pending"].is_null());
            assert_eq!(state["issued"].is_null(), status == 500);
            assert_eq!(state["unknown"], false);
            assert_eq!(state["renewing"], false);
            let mut tx = store.read(&owner).await.expect("wake receipt");
            let ack = tx
                .wake_result(state["receipt"].as_str().expect("ticket"), None)
                .await
                .expect("settled")
                .expect("recorded");
            assert_eq!(ack["ok"], status == 204);
        }
        // The machine is still starting and has not reported its lease. Sleep
        // must reach that lease as well, or the first report would renew it.
        let held = "SELECT state FROM app.external_holds WHERE wid=$1 AND device_id='device'";
        let state: Value = sqlx::query_scalar(held)
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .expect("starting");
        let mut tx = store.write(&owner, &f).await.expect("sleep");
        tx.external_owner(&svc, Op::Sleep, &json!({"deviceId":"device"}))
            .await
            .expect("released");
        tx.commit().await.expect("sleeping");
        let device = context(db.wid, Principal::Device("device".into())).await;
        let mut tx = store.write(&device, &f).await.expect("report");
        let lease = json!({"lease":state["issued"]["leaseId"]});
        let reply = tx
            .external_hold_status(&EXTENDED, "device", &lease)
            .await
            .expect("status");
        assert_eq!(reply["release"], true);
        tx.commit().await.expect("reported");
        let state: Value = sqlx::query_scalar(held)
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .expect("asleep");
        assert!(state["current"].is_null());
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn sleep_before_device_report_settles_unknown_wake_without_promoting_lease() {
    async fn scenario(db: Database) {
        let key = VaultKey::from_root(&[9; 32], None).expect("key");
        let (_, svc, store) = seed(&db, "grok", &key).await;
        let owner = context(db.wid, Principal::User("local-owner".into())).await;
        let worker = context(db.wid, Principal::Job(WAKE.into())).await;
        let device = context(db.wid, Principal::Device("device".into())).await;
        let f = owner.claim(&store, &call()).await.expect("claim");
        db.seed(&store,&owner,&f,"UPDATE app.external_bots SET linked_device_id='device',wake_status='active',wake_url='https://test.example' WHERE wid=app.current_wid()").await;
        let args = json!({"deviceId":"device"});
        for late in [false, true] {
            let mut tx = store.write(&owner, &f).await.expect("owner");
            let Response::Pending(ticket) = tx
                .external_owner(&svc, Op::Wake, &args)
                .await
                .expect("wake")
            else {
                panic!("missing ticket")
            };
            tx.commit().await.expect("queued");
            let mut tx = store.write(&worker, &f).await.expect("dispatch");
            tx.lock_workflow().await.expect("lock");
            let a = tx.claim_due(WAKE, 1).await.expect("claim").remove(0);
            let wake = tx
                .external_dispatch(&svc, &a)
                .await
                .expect("dispatch")
                .expect("live");
            assert!(tx.sending_external(&svc, &a, &wake).await.expect("sending"));
            tx.finish_external(&a, &wake, None).await.expect("unknown");
            tx.commit().await.expect("sent");
            if late {
                db.seed(&store,&owner,&f,"UPDATE app.external_holds SET state=jsonb_set(state,'{pending,startedAt}','1') WHERE wid=app.current_wid()").await;
            }
            let mut tx = store.write(&owner, &f).await.expect("sleep");
            assert_eq!(
                tx.wake_result(&ticket, None).await,
                Err(CoreError::UnknownEffect)
            );
            tx.external_owner(&svc, Op::Sleep, &args)
                .await
                .expect("request release");
            tx.commit().await.expect("sleeping");
            let held = "SELECT state FROM app.external_holds WHERE wid=$1 AND device_id='device'";
            let before: Value = sqlx::query_scalar(held)
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .expect("issued");
            assert_eq!(before["pending"].is_null(), late);
            assert_eq!(before["unknown"], true);
            let mut tx = store.write(&device, &f).await.expect("device");
            let reply = tx
                .external_hold_status(
                    &EXTENDED,
                    "device",
                    &json!({"lease":before["issued"]["leaseId"]}),
                )
                .await
                .expect("reported");
            assert_eq!(reply["release"], true);
            assert_eq!(reply["superseded"], false);
            tx.commit().await.expect("acknowledged");
            let after: Value = sqlx::query_scalar(held)
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .expect("released");
            assert!(
                ["unknownUntil", "current", "pending", "issued"]
                    .iter()
                    .all(|k| after[*k].is_null())
            );
            assert_eq!(after["release"], true);
            assert_eq!(after["unknown"], false);
            assert_eq!(after["renewing"], false);
            let mut read = store.read(&owner).await.expect("read");
            let result = read
                .wake_result(&ticket, None)
                .await
                .expect("settled")
                .expect("wake");
            assert_eq!(result["acknowledged"], true);
            assert_eq!(result["ok"], true);
        }
    }
    isolated(scenario).await;
}
