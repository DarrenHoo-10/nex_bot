use super::*;

async fn invoke(
    tx: &mut PgWrite,
    cipher: &WorkspaceCipher,
    session: &str,
    command: &str,
    args: V,
) -> Result<V> {
    let facts = Snapshot {
        key: format!("dev:pi:{session}"),
        device: "dev".into(),
        current_link: true,
        active: true,
        synced: true,
        managed: true,
        ..Default::default()
    };
    let frame = TeamCall {
        kind: "cli.team.call".into(),
        call_id: id(),
        request_id: Some(id()),
        r#ref: Some(format!("pi:{session}")),
        native: false,
        command: command.into(),
        args,
    };
    tx.team_call(&frame, &facts, cipher).await
}

#[tokio::test]
async fn board_is_run_local_and_task_injects_only_a_live_snapshot() {
    async fn scenario(db: Database) -> Result<()> {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await?;
        let cipher = WorkspaceCipher::from_workspace_key(&[3; 32])?;
        db.seed(&store, &ctx, &fence, session_tests::SEED).await;
        let mut tx = store.write(&ctx, &fence).await?;
        exec!(
            tx,
            "UPDATE app.cli_team_tasks SET spec=$1 WHERE id='t'",
            cipher.encrypt("original")?
        );
        exec!(tx, "INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
            VALUES(app.current_wid(),'r2','dev:pi:other','dev','other','/src','{}','active',1,1)");
        let post = json!({"action":"post","clientId":"op","kind":"task","summary":"board-only"});
        let posted = invoke(&mut tx, &cipher, "lead", "board", post.clone()).await?;
        assert_eq!(posted["data"]["entry"]["authorId"], "lead");
        tx.commit().await?;

        let mut tx = store.write(&ctx, &fence).await?;
        // A new transport id for the same operation replays the board result.
        assert_eq!(
            invoke(&mut tx, &cipher, "lead", "board", post).await?,
            posted
        );
        let entry = &posted["data"]["entry"];
        let claim = json!({"action":"claim","entryId":entry["id"],"expectedVersion":entry["version"],
            "actor":"lead","assigneeId":"other","leaseMinutes":10});
        let claimed = invoke(&mut tx, &cipher, "w", "board", claim).await?;
        assert_eq!(claimed["data"]["entry"]["assigneeId"], "w");
        tx.commit().await?;

        let mut tx = store.write(&ctx, &fence).await?;
        let stale =
            json!({"action":"resolve","entryId":entry["id"],"expectedVersion":entry["version"]});
        let conflict = invoke(&mut tx, &cipher, "lead", "board", stale).await?;
        assert_eq!(conflict["ok"], false);
        assert!(s(&conflict, "error").contains("nex board read"));
        let delta = invoke(
            &mut tx,
            &cipher,
            "lead",
            "board",
            json!({"action":"read","afterSeq":posted["data"]["boardSeq"]}),
        )
        .await?;
        assert_eq!(delta["data"]["entries"], json!([claimed["data"]["entry"]]));
        assert!(s(&delta, "text").contains("board-only"));
        let empty = invoke(&mut tx, &cipher, "other", "board", json!({"action":"read"})).await?;
        assert_eq!(empty["data"]["entries"], json!([]));
        let task = invoke(&mut tx, &cipher, "w", "task", json!({})).await?;
        assert!(s(&task, "text").contains("board-only"));
        assert!(s(&task, "text").contains("仅供参考"));
        assert_eq!(task["data"]["spec"], "original");
        assert!(!task["data"].to_string().contains("board-only"));
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(count(*)) FROM app.cli_team_call_receipts"
            ),
            0
        );
        tx.commit().await?;

        let mut tx = store.write(&ctx, &fence).await?;
        let deletion = json!({"action":"delete","entryId":entry["id"],
            "expectedVersion":claimed["data"]["entry"]["version"]});
        assert_eq!(
            invoke(&mut tx, &cipher, "lead", "board", deletion).await?["ok"],
            true
        );
        tx.commit().await?;
        let mut tx = store.write(&ctx, &fence).await?;
        let task = invoke(&mut tx, &cipher, "w", "task", json!({})).await?;
        assert_eq!(task["ok"], true);
        assert!(!s(&task, "text").contains("board-only"));
        Ok(())
    }
    isolated(|db| async move { scenario(db).await.unwrap() }).await
}

#[tokio::test]
async fn board_rejects_foreign_sources_pauses_and_out_of_turn_workers() {
    async fn scenario(db: Database) -> Result<()> {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await?;
        let cipher = WorkspaceCipher::from_workspace_key(&[3; 32])?;
        db.seed(&store, &ctx, &fence, session_tests::SEED).await;
        let mut tx = store.write(&ctx, &fence).await?;
        let decision = json!({"action":"post","kind":"decision","summary":"x","role":"lead","authorId":"lead"});
        assert_eq!(
            invoke(&mut tx, &cipher, "w", "board", decision).await,
            Err(CoreError::Forbidden)
        );
        for args in [
            json!({"action":"read","runId":"r2"}),
            json!({"action":"read","groupId":"g"}),
            json!({"action":"post","kind":"finding","summary":"x","sourceMessageId":"m"}),
            json!({"action":"post","kind":"finding","summary":"x","refs":[{"kind":"message","id":"m"}]}),
        ] {
            assert_eq!(
                invoke(&mut tx, &cipher, "w", "board", args).await?["ok"],
                false
            );
        }
        let read = json!({"action":"read"});
        assert_eq!(
            invoke(&mut tx, &cipher, "unrelated", "board", read.clone()).await?["ok"],
            false
        );
        exec!(
            tx,
            "UPDATE app.cli_team_runs SET status='paused' WHERE id='r'"
        );
        for session in ["lead", "w"] {
            assert_eq!(
                invoke(&mut tx, &cipher, session, "board", read.clone()).await?["ok"],
                false
            );
        }
        exec!(
            tx,
            "UPDATE app.cli_team_runs SET status='active' WHERE id='r'"
        );
        exec!(tx, "INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,cwd,permissions,status,created_at,updated_at)
            VALUES(app.current_wid(),'critic','r','critic','pi','dev','/src','full','active',1,1)");
        exec!(tx, "INSERT INTO app.cli_team_reviews(wid,run_id,implementer,reviewer,phase,max_rounds,updated_at)
            VALUES(app.current_wid(),'r','w','critic','reviewing',2,1)");
        assert_eq!(
            invoke(&mut tx, &cipher, "w", "board", read.clone()).await?["ok"],
            false
        );
        exec!(
            tx,
            "UPDATE app.cli_team_reviews SET phase='fixing' WHERE implementer='w'"
        );
        assert_eq!(
            invoke(&mut tx, &cipher, "w", "board", read.clone()).await?["ok"],
            true
        );
        exec!(
            tx,
            "UPDATE app.cli_team_dispatches SET status='reported' WHERE id='a'"
        );
        assert_eq!(
            invoke(&mut tx, &cipher, "w", "board", read).await?["ok"],
            false
        );
        exec!(
            tx,
            "UPDATE app.cli_team_workers SET status='failed' WHERE id='w'"
        );
        exec!(
            tx,
            "UPDATE app.cli_team_dispatches SET status='failed' WHERE id='a'"
        );
        let post = json!({"action":"post","kind":"finding","summary":"late"});
        assert_eq!(
            invoke(&mut tx, &cipher, "w", "board", post).await?["ok"],
            false
        );
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(status) FROM app.cli_team_workers WHERE id='w'"
            ),
            "failed"
        );
        Ok(())
    }
    isolated(|db| async move { scenario(db).await.unwrap() }).await
}
