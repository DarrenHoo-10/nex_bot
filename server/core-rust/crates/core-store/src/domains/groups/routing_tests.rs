use super::{review_tests::setup, *};

#[test]
fn routing_context_bounds_long_pastes_without_losing_the_question() {
    let message = format!("登录改造{}现在进度如何？", "📋".repeat(3000));
    let brief = routing::routing_message(&message);
    assert_eq!(brief.chars().count(), 1200);
    assert!(brief.starts_with("登录改造"));
    assert!(brief.ends_with("现在进度如何？"));
}

#[tokio::test]
async fn ordinary_messages_and_mentions_do_not_create_work_without_a_tracking_decision() {
    isolated(|db| async move {
        let (store,ctx,fence) = setup(&db).await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[3; 32], None).unwrap();
        let svc = Services{port:&p,key:&key};
        let mut tx = store.write(&ctx,&fence).await.unwrap();
        let question = json!({"groupId":"one","clientId":"q","content":"这个是什么意思？",
            "needsTracking":true,"matchedWork":"root","work_suggestions":["root"]});
        let plain = tx.group_command(&svc,"send",&question).await.unwrap();
        assert!(plain.get("workId").is_none());
        let menu = tx.group_command(&svc,"board/list",&json!({"groupId":"one"})).await.unwrap();
        assert_eq!(menu["works"],json!([]));
        let hello = json!({"groupId":"one","clientId":"hi","content":"大家好","mentions":["b","c"]});
        assert!(tx.group_command(&svc,"send",&hello).await.unwrap().get("workId").is_none());
        tx.commit().await.unwrap();
        let req = json!({"groupId":"one","clientId":"new","content":"你们分别调研，分阶段推进","mentions":["b","c"]});
        let plan = store.read(&ctx).await.unwrap().prepare_group_work(&key,&req).await.unwrap().unwrap();
        let mut tx = store.write(&ctx,&fence).await.unwrap();
        let assigned = tx.group_command_planned(&svc,"send",&req,Some((&plan,&WorkDecision::Create))).await.unwrap();
        assert_eq!(assigned["workId"],assigned["rootId"]);
        assert!(assigned["workId"].is_string());
        let retry = tx.group_command(&svc,"send",&req).await.unwrap();
        assert_eq!(retry, assigned);
        let quoted = json!({"groupId":"one","clientId":"reply","quoteId":assigned["id"],"content":"现在哪里卡住了？"});
        let follow = tx.group_command(&svc,"send",&quoted).await.unwrap();
        assert_ne!(follow["rootId"],assigned["rootId"]);
        assert_eq!(follow["workId"],assigned["workId"]);
        tx.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        assert!(read.prepare_group_work(&key,&req).await.unwrap().is_none());
        assert!(read.prepare_group_work(&key,&quoted).await.unwrap().is_none());
        let page = read.group_query(&p,None,"board/list",&json!({"groupId":"one"})).await.unwrap();
        assert_eq!(page["works"].as_array().unwrap().len(),1);
        assert_eq!(page["works"][0]["id"],assigned["workId"]);
    }).await;
}

#[tokio::test]
async fn a_verified_match_shares_its_board_but_not_authority_or_handoff_budget() {
    isolated(|db| async move {
        let (store, ctx, fence) = setup(&db).await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[3; 32], None).unwrap();
        let svc = Services {
            port: &p,
            key: &key,
        };
        let start = json!({"groupId":"one","clientId":"a","content":"分阶段开发登录功能"});
        let query = store
            .read(&ctx)
            .await
            .unwrap()
            .prepare_group_work(&key, &start)
            .await
            .unwrap()
            .unwrap();
        assert!(query.candidates.is_empty());
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let initial = tx
            .group_command_planned(&svc, "send", &start, Some((&query, &WorkDecision::Create)))
            .await
            .unwrap();
        let id = initial["workId"].as_str().unwrap().to_owned();
        tx.group_command(
            &svc,
            "board/write",
            &json!({"groupId":"one","clientId":"task","scope":"work",
            "workId":id,"action":"post","kind":"task","summary":"preserved contract"}),
        )
        .await
        .unwrap();
        sqlx::query("UPDATE app.group_roots SET used=20, stopped=1 WHERE wid=$1 AND id=$2")
            .bind(db.wid)
            .bind(&id)
            .execute(tx.connection())
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let next = json!({"groupId":"one","clientId":"b","content":"登录页也支持验证码"});
        let query = store
            .read(&ctx)
            .await
            .unwrap()
            .prepare_group_work(&key, &next)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(query.candidates[0].id, id);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let decision = WorkDecision::Attach(id.clone());
        let mut invalidated = query.clone();
        invalidated.privacy_epoch += 1;
        let room = tx.room(&p, "one").await.unwrap();
        assert_eq!(
            tx.resolve_work(
                &room,
                &next,
                &Value::Null,
                Some((&invalidated, &decision)),
                routing::now_ms()
            )
            .await
            .unwrap(),
            WorkDecision::None
        );
        let follow = tx
            .group_command_planned(&svc, "send", &next, Some((&query, &decision)))
            .await
            .unwrap();
        assert_eq!(follow["workId"], id);
        assert_ne!(follow["rootId"], id);
        let root = follow["rootId"].as_str().unwrap();
        let state: (i64, i64) =
            sqlx::query_as("SELECT used,stopped FROM app.group_roots WHERE wid=$1 AND id=$2")
                .bind(db.wid)
                .bind(root)
                .fetch_one(tx.connection())
                .await
                .unwrap();
        assert_eq!(state, (0, 0));
        let msg: Value = sqlx::query_scalar(
            "SELECT to_jsonb(m) FROM app.group_messages m WHERE wid=$1 AND id=$2",
        )
        .bind(db.wid)
        .bind(follow["id"].as_str())
        .fetch_one(tx.connection())
        .await
        .unwrap();
        let room = tx.room(&p, "one").await.unwrap();
        let body = tx
            .group_material(
                &key,
                &room,
                &msg,
                room.member("b").unwrap(),
                "reply",
                (0, None),
            )
            .await
            .unwrap();
        assert!(body.contains("preserved contract"));
        let stale = json!({"groupId":"one","clientId":"stale","content":"another question"});
        let stale = tx
            .group_command_planned(&svc, "send", &stale, Some((&query, &decision)))
            .await
            .unwrap();
        assert!(stale.get("workId").is_none());
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let request =
            json!({"groupId":"two","clientId":"invalid","workId":id,"content":"cross group"});
        assert!(tx.group_command(&svc, "send", &request).await.is_err());
    })
    .await;
}

#[tokio::test]
async fn ambiguous_turn_only_hints_to_lead_and_requires_explicit_selection() {
    isolated(|db| async move {
        let (store, ctx, fence) = setup(&db).await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[3; 32], None).unwrap();
        let svc = Services {
            port: &p,
            key: &key,
        };
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.create_work("one", "root", "登录服务端", "接口", routing::now_ms())
            .await
            .unwrap();
        tx.group_command(
            &svc,
            "board/write",
            &json!({"groupId":"one","clientId":"private","scope":"work","workId":"root",
            "action":"post","kind":"finding","summary":"not in shortlist"}),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let input = json!({"groupId":"one","clientId":"q","content":"登录进展如何？"});
        let query = store
            .read(&ctx)
            .await
            .unwrap()
            .prepare_group_work(&key, &input)
            .await
            .unwrap()
            .unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let hint = WorkDecision::Ambiguous(vec!["root".into(), "invented".into()]);
        let sent = tx
            .group_command_planned(&svc, "send", &input, Some((&query, &hint)))
            .await
            .unwrap();
        assert!(sent.get("workId").is_none());
        let msg: Value = sqlx::query_scalar(
            "SELECT to_jsonb(m) FROM app.group_messages m WHERE wid=$1 AND id=$2",
        )
        .bind(db.wid)
        .bind(sent["id"].as_str())
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(msg["work_suggestions"], json!(["root"]));
        let joined = num(&msg, "seq").unwrap() - 1;
        let ids = vec!["root".to_owned()];
        assert!(
            tx.work_labels("one", &ids, joined)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            tx.visible_candidates("one", "登录", routing::now_ms(), joined)
                .await
                .unwrap()
                .is_empty()
        );
        let room = tx.room(&p, "one").await.unwrap();
        for bot in ["b", "c", "d"] {
            let body = tx
                .group_material(
                    &key,
                    &room,
                    &msg,
                    room.member(bot).unwrap(),
                    "reply",
                    (0, None),
                )
                .await
                .unwrap();
            assert_eq!(body.contains("登录服务端"), bot == "b");
            assert!(!body.contains("not in shortlist"));
        }
        tx.commit().await.unwrap();
    })
    .await;
}
