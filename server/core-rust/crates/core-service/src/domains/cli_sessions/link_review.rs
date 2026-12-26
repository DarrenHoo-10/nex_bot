use super::*;

const KEY: &str = "d:pi:test";

async fn reserve_change(h: &Hub, socket: Uuid, op: &str, source: &str) -> (String, Uuid, String) {
    let mut tx = h.write(&h.0.job, &call()).await.unwrap();
    let board = tx.cli_board_id(KEY).await.unwrap();
    let owner = Uuid::new_v4();
    tx.cli_own_boards(
        source,
        &[json!({"id":board,"version":1})],
        owner,
        &[source.to_string()],
    )
    .await
    .unwrap();
    let action = Operation {
        source,
        device: "d",
        actor: "owner",
        op,
        args: &json!({"ref":"pi:test","archived":true}),
        socket,
        via: None,
        timeout: 30000,
    };
    let Reservation::New(id) = tx.cli_reserve(&action, &h.0.cipher).await.unwrap() else {
        panic!()
    };
    tx.commit().await.unwrap();
    (board, owner, id)
}

async fn reconnect_missing(
    db: &Database,
    h: &Hub,
    old: Uuid,
    op: &str,
    state: Option<&str>,
    first_directory: bool,
) -> (String, String) {
    let source = if op == "stop_session" {
        "switch:lost"
    } else {
        "lifecycle:lost"
    };
    let (board, owner, id) = reserve_change(h, old, op, source).await;
    let mut tx = h.write(&h.0.job, &call()).await.unwrap();
    tx.cli_reply(
        "d",
        &json!({"opId":id,"ok":false,"error":{"code":"unknown"}}),
        &h.0.cipher,
    )
    .await
    .unwrap();
    tx.cli_end_producer(Some(owner), 0).await.unwrap();
    tx.commit().await.unwrap();
    let new = Uuid::new_v4();
    let f = h.0.job.claim(&h.0.store, &call()).await.unwrap();
    db.seed(
        &h.0.store,
        &h.0.job,
        &f,
        &format!(
            "UPDATE app.devices SET connection='{new}' WHERE wid=app.current_wid() AND id='d'"
        ),
    )
    .await;
    let mut tx = h.write(&h.0.job, &call()).await.unwrap();
    tx.cli_link("d", new).await.unwrap();
    tx.commit().await.unwrap();
    let round_id = Uuid::new_v4();
    let mut round = {
        let mut links = h.links().unwrap();
        let l = links.get_mut("d").unwrap();
        l.socket = new;
        l.round = Some(round_id);
        l.ready = false;
        Round::new(Some(round_id), &l.cap)
    };
    let page = round.page(vec![(1, id.clone())]);
    let mut frames = IncomingFrames::new(round);
    let mut missing = json!({"type":"cli.reconcile.page.done","syncRoundId":round_id,"batchId":page["batchId"],"missingOps":[{"opId":id,"reason":"missing_local_record","status":"unknown"}]});
    let items=state.map(|s|json!({"engine":"pi","nativeId":"test","cwd":"/tmp","configDir":"","state":s,"title":"test","lastActivityAt":2})).into_iter().collect::<Vec<_>>();
    let mut full = json!({"type":"cli.sessions","seq":2,"full":true,"removes":[],"upserts":items});
    let (first, last) = if first_directory {
        (&mut full, &mut missing)
    } else {
        (&mut missing, &mut full)
    };
    h.receive_frame("d", new, &mut frames, first).await.unwrap();
    assert_eq!(rename_after_change(h).await, Err(err(CliErrorCode::Busy)));
    h.receive_frame("d", new, &mut frames, last).await.unwrap();
    (board, id)
}

#[tokio::test]
async fn missing_change_and_complete_directory_settle_only_proven_effects() {
    async fn run(db: Database, op: &str, state: Option<&str>, first_directory: bool) {
        let (h, socket) = linked(&db).await;
        let (_, id) = reconnect_missing(&db, &h, socket, op, state, first_directory).await;
        let mut read = h.0.store.read(&h.0.job).await.unwrap();
        let status = read.cli_op_status(&id).await.unwrap();
        let failed = state == Some("running");
        assert_eq!(
            status.as_deref(),
            Some(if failed { "failed" } else { "succeeded" }),
            "{op} {state:?}"
        );
        if failed {
            assert!(matches!(
                read.cli_receipt_by_op(&id, &h.0.cipher).await,
                Err(CoreError::Cli {
                    code: CliErrorCode::Busy,
                    ..
                })
            ));
        } else {
            assert!(
                read.cli_receipt_by_op(&id, &h.0.cipher)
                    .await
                    .unwrap()
                    .is_some()
            );
        }
        drop(read);
        rename_after_change(&h).await.unwrap();
    }
    for (op, state, first) in [
        ("stop_session", Some("stopped"), false),
        ("archive", Some("stopped"), true),
        ("delete", None, false),
        ("stop_session", Some("running"), true),
    ] {
        isolated(move |db| run(db, op, state, first)).await;
    }
}

#[tokio::test]
async fn abandoned_pre_owner_guard_reaps_after_restart() {
    isolated(|db| async move {
        let (h, _) = linked(&db).await;
        let mut tx = h.write(&h.0.job, &call()).await.unwrap();
        let id = tx.cli_board_id(KEY).await.unwrap();
        tx.cli_hold_boards("switch:legacy", &[json!({"id":id,"version":1})])
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = h.write(&h.0.job, &call()).await.unwrap();
        tx.cli_end_producer(None, now_ms() + 1).await.unwrap();
        tx.cli_recover(true, &h.0.cipher).await.unwrap();
        tx.commit().await.unwrap();
        rename_after_change(&h).await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn ambiguous_directory_exposes_only_the_blocking_change_to_the_owner() {
    isolated(|db| async move {
        let (h, socket) = linked(&db).await;
        let (_, id) = reconnect_missing(&db, &h, socket, "stop_session", Some("idle"), false).await;
        let mut read = h.0.store.read(&h.0.job).await.unwrap();
        assert_eq!(
            read.cli_op_status(&id).await.unwrap().as_deref(),
            Some("unknown")
        );
        assert_eq!(
            read.cli_queue(KEY, &h.0.cipher).await.unwrap()["unresolvedChanges"][0]["opId"],
            id
        );
        assert_eq!(rename_after_change(&h).await, Err(err(CliErrorCode::Busy)));
        drop(read);
        let input=json!({"key":KEY,"closeUnknownOpId":id,"confirm":true});
        let mut job=h.write(&h.0.job,&call()).await.unwrap();
        assert_eq!(job.cli_edit("queue/resume",&input,&h.0.cipher).await,Err(CoreError::Forbidden));
        drop(job);
        let (owner,_)=core_store::test_support::workspace(db.wid,1);
        let f=owner.claim(&h.0.store,&call()).await.unwrap();
        let mut tx=h.0.store.write(&owner,&f).await.unwrap();
        let mut wrong=input.clone();
        wrong["closeUnknownOpId"]=json!("other");
        assert_eq!(tx.cli_edit("queue/resume",&wrong,&h.0.cipher).await,Err(CoreError::Conflict));
        wrong["closeUnknownOpId"]=json!(id);
        wrong["confirm"]=json!(false);
        assert_eq!(tx.cli_edit("queue/resume",&wrong,&h.0.cipher).await,Err(CoreError::Invalid));
        assert_eq!(tx.cli_edit("queue/resume",&input,&h.0.cipher).await.unwrap()["closed"],id);
        tx.commit().await.unwrap();
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.cli_change_closures WHERE wid=$1 AND op_id=$2 AND actor='fixture'").bind(db.wid).bind(&id).fetch_one(&db.admin).await.unwrap();
        assert_eq!(count,1);
        rename_after_change(&h).await.unwrap();
    })
    .await;
}
