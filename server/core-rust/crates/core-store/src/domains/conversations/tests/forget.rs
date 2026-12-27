use super::*;

#[tokio::test]
async fn pending_forget_denies_body_and_stale_publication_but_keeps_receipts() {
    isolated(|db| async move {
        let (store, c, f) = setup(&db).await;
        let sent = send(&store, &c, &f, submission("frozen", "PRIVATE", None))
            .await
            .unwrap();
        let task = sent.task_id.as_deref().unwrap();
        let conv = &sent.conversation_id;
        let reply = |source| Publication {
            bot: "b",
            role: "assistant",
            kind: "message",
            content: "PRIVATE",
            task: Some(task),
            conversation: Some(conv),
            source,
            sender: None,
        };
        let mut tx = store.write(&c, &f).await.unwrap();
        let id = tx.publish_chat_at(reply("reply"), 0).await.unwrap();
        tx.commit().await.unwrap();
        db.seed(
            &store,
            &c,
            &f,
            &format!("UPDATE app.tasks SET run_generation=1 WHERE id='{task}'"),
        )
        .await;
        let mut tx = store.write(&c, &f).await.unwrap();
        assert!(matches!(
            tx.publish_chat_at(reply("late"), 0).await,
            Err(CoreError::StaleFence)
        ));
        assert!(matches!(
            tx.publish_chat(reply("implicit")).await,
            Err(CoreError::StaleFence)
        ));
        tx.publish_chat_at(reply("current"), 1).await.unwrap();
        tx.commit().await.unwrap();
        let sel = Selection {
            bot_id: Some("b".into()),
            message_ids: vec![id.clone()],
            ..Default::default()
        };
        let mut rd = store.read(&c).await.unwrap();
        assert!(
            rd.export_messages(sel.clone(), &Local).await.unwrap()["text"]
                .as_str()
                .unwrap()
                .contains("PRIVATE")
        );
        drop(rd);
        db.seed(
            &store,
            &c,
            &f,
            &format!(
                r#"UPDATE app.tasks SET status='succeeded',ended_at=created_at+1 WHERE id='{task}';
            INSERT INTO app.memory_forget_rules(wid,id,selector_hash,plan_json,status,created_at)
            VALUES(app.current_wid(),'rule','hash','{{"tasks":["{task}"]}}','pending',1)"#
            ),
        )
        .await;
        let again = send(&store, &c, &f, submission("frozen", "PRIVATE", None))
            .await
            .unwrap();
        assert_eq!(again.message_id, sent.message_id);
        let mut tx = store.write(&c, &f).await.unwrap();
        assert_eq!(tx.publish_chat_at(reply("reply"), 0).await.unwrap(), id);
        assert!(matches!(
            tx.publish_chat_at(reply("too-late"), 1).await,
            Err(CoreError::StaleFence)
        ));
        tx.commit().await.unwrap();
        let new = send(&store, &c, &f, submission("later", "PUBLIC", None))
            .await
            .unwrap();
        assert_eq!(new.conversation_id, *conv);
        let mut rd = store.read(&c).await.unwrap();
        let page = rd
            .chat_messages(
                History {
                    bot: "b".into(),
                    ..Default::default()
                },
                &Local,
            )
            .await
            .unwrap();
        assert!(page.to_string().contains("PUBLIC"));
        assert!(!page.to_string().contains("PRIVATE"));
        assert_eq!(
            rd.search_history("b", &format!("message:{id}"), &Local)
                .await
                .unwrap(),
            json!([])
        );
        assert_eq!(
            rd.search_chat("PRIVATE", None, &Local).await.unwrap()["results"],
            json!([])
        );
        assert!(rd.export_messages(sel, &Local).await.is_err());
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM app.message WHERE content='PRIVATE'"
            )
            .fetch_one(&db.admin)
            .await
            .unwrap(),
            3
        );
    })
    .await;
}

/// Exercise the shared lookup predicates against the same 10,000 messages,
/// transcripts and tasks as the page regression, without disabling seqscan.
pub(super) async fn check_pending_plans(
    db: &Database,
    store: &PgStore,
    c: &WorkspaceContext,
    f: &WriteFence,
) {
    for start in (1..=10000).step_by(250) {
        if start % 1000 == 1 {
            store.renew(c, f).await.unwrap();
        }
        db.seed(
            store,
            c,
            f,
            &format!(
                "INSERT INTO app.memory_pending_targets
            SELECT app.current_wid(),(ARRAY['tasks','messages','conversations','bots'])[1+i%4],
                'unrelated-'||i,'independent' FROM generate_series({start},{}) i",
                start + 249
            ),
        )
        .await;
    }
    // A real origin forces the task lookup, even on an empty result page.
    db.seed(store,c,f,"INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,next_due_at,version,created_at,task_kind)
        VALUES(app.current_wid(),'r','b','plan','test','interval',300000,'UTC',1,300001,1,1,'monitor');
        INSERT INTO app.routine_origins VALUES(app.current_wid(),'r','tt2');
        UPDATE app.transcript SET task_id='tt5000',source_key='legacy:5000' WHERE id='tr5000'").await;
    for table in ["memory_pending_targets", "tasks", "message", "transcript"] {
        sqlx::query(&format!("ANALYZE app.{table}"))
            .execute(&db.admin)
            .await
            .unwrap();
    }
    let checks = [
        (
            "D07 history/search",
            "SELECT content FROM app.chat_visible WHERE id='m4000'",
        ),
        (
            "D07 export/forward, D08 topic, WeCom message",
            "SELECT id FROM app.chat_pending_messages WHERE id='m4000'",
        ),
        (
            "D07 titles, D08 summaries, D12 job",
            "SELECT id FROM app.chat_pending_conversations WHERE id='unrelated-5000'",
        ),
        (
            "D08 model, D11 attempts, D12 report, WeCom task",
            "SELECT task_id FROM app.chat_blocked_tasks WHERE task_id='tt5010'",
        ),
        (
            "D08 transcript",
            "SELECT content FROM app.chat_visible_transcript WHERE id='tr5000'",
        ),
        (
            "D08 handover",
            "SELECT target_id FROM app.memory_pending_targets WHERE wid=app.current_wid() AND kind='bots' AND target_id='b'",
        ),
        (
            "D11 origin",
            "SELECT routine_id FROM app.chat_hidden_routines WHERE routine_id='r'",
        ),
        (
            "D12 split",
            "SELECT task_id FROM app.chat_blocked_tasks WHERE task_id IN ('tt3','tt4')",
        ),
    ];
    for (name, q) in checks {
        let mut rd = store.read(c).await.unwrap();
        let plan: Value = sqlx::query_scalar(&format!("EXPLAIN (ANALYZE, FORMAT JSON) {q}"))
            .fetch_one(rd.connection())
            .await
            .unwrap();
        let root = &plan[0]["Plan"];
        let mut indexes = vec![];
        collect_indexes(root, &mut indexes);
        eprintln!(
            "pending plan {name} indexes={indexes:?} ms={}",
            plan[0]["Execution Time"]
        );
        assert!(
            indexes.contains(&"memory_pending_targets_pkey"),
            "{name} missing target lookup"
        );
        let mut nodes = vec![root];
        let mut probed = false;
        while let Some(n) = nodes.pop() {
            probed |= n["Index Name"] == "memory_pending_targets_pkey"
                && n["Actual Loops"].as_u64().unwrap_or(0) > 0;
            if matches!(
                n["Relation Name"].as_str(),
                Some("memory_pending_targets" | "tasks" | "message" | "transcript")
            ) {
                assert_ne!(
                    n["Node Type"], "Seq Scan",
                    "{name} sequential scan of {}",
                    n["Relation Name"]
                );
            }
            nodes.extend(n["Plans"].as_array().into_iter().flatten());
        }
        assert!(probed, "{name} did not execute the target lookup");
    }
    store.renew(c, f).await.unwrap();
}
