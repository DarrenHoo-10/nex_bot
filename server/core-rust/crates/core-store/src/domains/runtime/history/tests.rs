use super::*;
use crate::{
    Store,
    postgres::fixture::{call, isolated},
    test_support::workspace,
};

fn delta() -> Snapshot {
    let event = |seq, event_id: &str, parent: &str, event| SessionEvent {
        conversation_id: "c".into(),
        event_id: event_id.into(),
        parent_id: Some(parent.into()),
        schema_version: 1,
        seq,
        created_ms: seq as i64,
        source_ref: None,
        event,
    };
    let tool = |key: &str| {
        Content::ToolRequest(ToolCall {
            call_id: key.into(),
            provider_id: format!("provider-{key}"),
            name: "broker".into(),
            arguments: Default::default(),
        })
    };
    Snapshot {
        schema_version: 1,
        anchor: None,
        applied_input_ids: vec![],
        consumed_input_ids: vec![],
        progress_length: 0,
        events: vec![
            event(
                1,
                "a",
                "root",
                Event::Assistant {
                    content: vec![Content::Text {
                        text: "synthetic".into(),
                    }],
                },
            ),
            event(
                2,
                "b",
                "a",
                Event::Assistant {
                    content: vec![tool("one"), tool("two")],
                },
            ),
        ],
        checkpoint: SessionCheckpoint {
            schema_version: 1,
            conversation_id: "c".into(),
            through: 2,
            branch_id: "main".into(),
            branch_head: "b".into(),
            privacy_epoch: 0,
            summary_id: None,
            model: "mock".into(),
            pending_call_ids: vec!["one".into(), "two".into()],
            pending_input_ids: vec![],
        },
    }
}

#[tokio::test]
async fn checkpoint_checks_before_contention_and_rolls_back_late_fence_failures() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let run = Run {
            id: "run".into(), generation: 1, task: Some("t".into()), bot: "b".into(),
            conversation: "c".into(), runtime: "r".into(), deadline: now()+60000, through: 0,
        };
        db.seed(&store, &ctx, &fence, &format!(r#"
            INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
            INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status)
                VALUES(app.current_wid(),'b','personal','fixture','active');
            INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id)
                VALUES(app.current_wid(),'c','b','fixture','open','personal');
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,run_generation,created_at,deadline_at,workspace_id)
                VALUES(app.current_wid(),'t','b','fixture','c','running',1,1,{},'personal');
            INSERT INTO app.session_event(wid,conversation_id,seq,event_id,schema_version,kind,payload,created_ms)
                VALUES(app.current_wid(),'c',0,'root',1,'session_start','{{"model":"mock"}}',0);
            INSERT INTO app.session_branch VALUES(app.current_wid(),'c','main','root','root');
            INSERT INTO app.session_checkpoint(wid,conversation_id,through,branch_head,model,pending_input_ids)
                VALUES(app.current_wid(),'c',0,'root','mock','{{}}');
            INSERT INTO app.run_lease(wid,conversation_id,run_id,generation,task_id,runtime_id,owner_epoch,checkpoint_id,through,deadline_ms,created_ms)
                VALUES(app.current_wid(),'c','run',1,'t','r',{},'run',0,{},1);
        "#,run.deadline,fence.epoch(),run.deadline)).await;
        let open = async || store.write(&ctx, &fence).await.unwrap();
        let mut tool = open().await;
        tool.advance_execution("t", 1).await.unwrap();
        // Neither a broken parent chain nor a revoked epoch may wait on a
        // concurrently dispatching tool's task row.
        let mut invalid = delta();
        invalid.events[1].parent_id = Some("root".into());
        assert_eq!(open().await.persist_checkpoint(&run,"bad",&invalid,"d",0,"run").await,Err(CoreError::Conflict));
        let mut revoked = delta();
        revoked.checkpoint.privacy_epoch = 1;
        assert_eq!(open().await.persist_checkpoint(&run,"old",&revoked,"d",0,"run").await,Err(CoreError::StaleFence));
        tool.commit().await.unwrap();

        // A missing pending id is discovered after the batched inserts.
        // Reusing the event ids proves that no partial append escaped.
        let mut unknown = delta();
        unknown.checkpoint.pending_call_ids.push("missing".into());
        assert_eq!(open().await.persist_checkpoint(&run,"bad",&unknown,"d",0,"run").await,Err(CoreError::Invalid));
        let mut tx = open().await;
        assert_eq!(tx.persist_checkpoint(&run,"good",&delta(),"d",0,"run").await, Ok(2));
        tx.commit().await.unwrap();
        let ok: bool = sqlx::query_scalar(
            "SELECT (SELECT count(*)=2 FROM app.chat_provenance WHERE task_id='t')
                AND (SELECT count(*)=2 FROM app.runtime_proposal WHERE event_id='b')
                AND (SELECT count(*)=2 FROM app.pending_tool WHERE through=2)
                AND (SELECT parent_id='a' AND payload->'content'->0->>'type'='tool_request' FROM app.session_event WHERE seq=2)
                AND (SELECT through=2 AND checkpoint_id='good' FROM app.run_lease)
                AND (SELECT count(*)=1 FROM app.runtime_receipt)"
        ).fetch_one(&db.admin).await.unwrap();
        assert!(ok);

        let mut next = delta();
        next.events.clear();
        next.progress_length = 1;
        let mut tx = open().await;
        assert_eq!(tx.persist_checkpoint(&run,"metadata",&next,"d",2,"good").await, Ok(2));
        tx.commit().await.unwrap();

        // Same through, different predecessor. A stale writer must roll
        // back its metadata change even though every seq still matches.
        next.progress_length = 2;
        assert_eq!(open().await.persist_checkpoint(&run,"stale",&next,"d",2,"good").await,Err(CoreError::StaleFence));

        // Simulate stop after the initial live read but before publication.
        db.seed(&store,&ctx,&fence,
            "UPDATE app.tasks SET status='cancelling',run_generation=2,version=version+1 WHERE id='t'").await;
        assert_eq!(open().await.persist_checkpoint(&run,"late",&next,"d",2,"metadata").await,Err(CoreError::StaleFence));
        let stopped: bool = sqlx::query_scalar(
            "SELECT checkpoint_id='metadata' AND NOT EXISTS(SELECT FROM app.runtime_receipt WHERE request_id IN ('stale','late'))
                AND (SELECT progress_length=1 FROM app.session_checkpoint WHERE through=2) FROM app.run_lease"
        ).fetch_one(&db.admin).await.unwrap();
        assert!(stopped);
    }).await;
}
