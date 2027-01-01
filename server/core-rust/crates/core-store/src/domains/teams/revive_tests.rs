//! Parity with worker-revive.test.ts plus delayed acknowledgements and page boundaries.
use super::*;
const KEY: &str = "dev:pi:w";
const LEAD: &str = "dev:pi:lead";
fn facts(key: &str, state: &str) -> Snapshot {
    let generation = Uuid::new_v4();
    Snapshot {
        generation: Some(generation),
        key: key.into(),
        device: "dev".into(),
        current_link: true,
        active: true,
        managed: true,
        synced: true,
        cwd: "/src".into(),
        devices: vec![json!({"id":"dev","online":true,"syncing":false,"generation":generation})],
        sessions: [(
            KEY.to_owned(),
            json!({"state":state,"online":true,"synced":true,"turn":2,"generation":generation}),
        )]
        .into(),
        ..Default::default()
    }
}
fn command(key: &str, cmd: &str, args: V) -> TeamCall {
    TeamCall {
        kind: "cli.team.call".into(),
        call_id: id(),
        request_id: Some(id()),
        r#ref: Some(key[4..].into()),
        native: false,
        command: cmd.into(),
        args,
    }
}
async fn gate(tx: &mut PgWrite, role: &str, phase: &str, pending: Option<&str>) -> Result<()> {
    let (implementer, reviewer) = if role == "impl" {
        ("w", "review")
    } else {
        ("review", "w")
    };
    exec!(tx,"INSERT INTO app.cli_team_reviews(wid,run_id,implementer,reviewer,phase,max_rounds,pending_phase,updated_at)
         VALUES(app.current_wid(),'r',$1,$2,$3,2,$4,1)",implementer,reviewer,phase,pending);
    Ok(())
}
async fn status(tx: &mut PgWrite) -> Result<V> {
    Ok(one!(tx,"SELECT jsonb_build_object('worker',w.status,'task',t.status,
       'dispatch',(SELECT jsonb_agg(status ORDER BY legacy_seq) FROM app.cli_team_dispatches WHERE wid=w.wid AND worker_id=w.id),
       'settled',(SELECT settled_at FROM app.cli_team_dispatches WHERE wid=w.wid AND id='a'),
       'read',(SELECT read_at IS NOT NULL FROM app.cli_team_mail WHERE wid=w.wid AND id='q'),
       'answers',(SELECT count(*) FROM app.cli_team_mail WHERE wid=w.wid AND type='answer'))
       FROM app.cli_team_workers w JOIN app.cli_team_tasks t ON (w.wid,w.id)=(t.wid,t.worker_id)
       WHERE w.wid=app.current_wid() AND w.id='w'"))
}
const FAILED:&str="
 UPDATE app.cli_team_workers SET status='failed',updated_at=10 WHERE wid=app.current_wid() AND id='w';
 UPDATE app.cli_team_tasks SET status='failed' WHERE wid=app.current_wid() AND id='t';
 UPDATE app.cli_team_dispatches SET status='failed',settled_at=10 WHERE wid=app.current_wid() AND id='a';
 INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,cwd,permissions,status,created_at,updated_at)
 VALUES(app.current_wid(),'review','r','second','pi','dev','','full','active',1,1);";

macro_rules! case {
    ($name:ident, |$tx:ident,$c:ident| $body:block) => {
        #[tokio::test]
        async fn $name(){
            async fn run(db:Database)->Result<()>{
                let ctx=context(db.wid).await;
                let store=db.store().await;
                let fence=ctx.claim(&store,&call()).await?;
                db.seed(&store,&ctx,&fence,&format!("{}{FAILED}",session_tests::SEED)).await;
                let mut tx=store.write(&ctx,&fence).await?;
                let $tx=&mut tx;
                let $c=&WorkspaceCipher::from_workspace_key(&[3;32]).unwrap();
                $body
                tx.commit().await?;
                Ok(())
            }
            isolated(|db|async move{run(db).await.unwrap()}).await;
        }
    }
}
async fn sweep(tx: &mut PgWrite, facts: &Snapshot, now: i64) -> Result<bool> {
    let r = tx.team_run(LEAD).await?;
    if r.is_null() {
        return Ok(false);
    }
    tx.team_revive_page(facts, &r, now).await
}
case!(sweep_restores_worker_task_and_newest_dispatch, |tx, _c| {
    assert!(sweep(tx, &facts(LEAD, "running"), 5010).await?);
    let st = status(tx).await?;
    assert_eq!(st["worker"], "active");
    assert_eq!(st["task"], "running");
    assert_eq!(st["dispatch"], json!(["running"]));
    assert!(st["settled"].is_null());
});
case!(sweep_waits_five_seconds, |tx, _c| {
    assert!(!sweep(tx, &facts(LEAD, "running"), 5009).await?);
    assert!(sweep(tx, &facts(LEAD, "waiting"), 5010).await?);
});
case!(sweep_ignores_idle_despite_device_clock, |tx, _c| {
    let mut f = facts(LEAD, "idle");
    f.sessions.get_mut(KEY).unwrap()["lastActivityAt"] = i64::MAX.into();
    assert!(!sweep(tx, &f, 9000).await?);
});
case!(
    sweep_rejects_offline_unsynced_and_replaced_connections,
    |tx, _c| {
        for (k, v) in [
            ("online", json!(false)),
            ("syncing", json!(true)),
            ("generation", json!(Uuid::new_v4())),
        ] {
            let mut f = facts(LEAD, "running");
            f.devices[0][k] = v;
            assert!(!sweep(tx, &f, 9000).await?);
        }
    }
);
case!(sweep_rejects_hidden_or_archived, |tx, _c| {
    for k in ["hidden", "archived"] {
        let mut f = facts(LEAD, "running");
        f.sessions.get_mut(KEY).unwrap()[k] = true.into();
        assert!(!sweep(tx, &f, 9000).await?);
    }
});
case!(sweep_obeys_review_turn_and_replacement, |tx, _c| {
    let f = facts(LEAD, "running");
    exec!(
        tx,
        "UPDATE app.cli_team_workers SET review_replaced_by='review' WHERE wid=app.current_wid() AND id='w'"
    );
    assert!(!sweep(tx, &f, 9000).await?);
    exec!(
        tx,
        "UPDATE app.cli_team_workers SET review_replaced_by=NULL WHERE wid=app.current_wid() AND id='w'"
    );
    for (role, phase, pending, expected) in [
        ("review", "needs_decision", None, false),
        ("impl", "reviewing", None, false),
        ("review", "reviewing", None, true),
        ("impl", "implementing", None, true),
        ("impl", "fixing", None, true),
        ("impl", "needs_decision", Some("fixing"), true),
        ("impl", "waiting", None, false),
    ] {
        gate(tx, role, phase, pending).await?;
        assert_eq!(sweep(tx, &f, 9000).await?, expected, "{role} {phase}");
        exec!(
            tx,
            "DELETE FROM app.cli_team_reviews WHERE wid=app.current_wid()"
        );
        exec!(
            tx,
            "UPDATE app.cli_team_workers SET status='failed',updated_at=10 WHERE wid=app.current_wid() AND id='w'"
        );
    }
});
case!(terminal_review_ignores_pending_phase, |tx, c| {
    for phase in ["failed", "cancelled", "accepted"] {
        gate(tx, "impl", phase, Some("implementing")).await?;
        assert!(!sweep(tx, &facts(LEAD, "running"), 9000).await?);
        tx.team_call(
            &command(KEY, "note", json!({"text":"x"})),
            &facts(KEY, "idle"),
            c,
        )
        .await?;
        assert_eq!(status(tx).await?["worker"], "failed");
        exec!(
            tx,
            "DELETE FROM app.cli_team_reviews WHERE wid=app.current_wid()"
        );
    }
});
case!(sweep_never_restores_stopped_or_finished, |tx, c| {
    exec!(
        tx,
        "UPDATE app.cli_team_workers SET status='stopped' WHERE wid=app.current_wid() AND id='w'"
    );
    assert!(!sweep(tx, &facts(LEAD, "running"), 9000).await?);
    exec!(
        tx,
        "UPDATE app.cli_team_workers SET status='failed' WHERE wid=app.current_wid() AND id='w'"
    );
    exec!(
        tx,
        "UPDATE app.cli_team_runs SET status='finished' WHERE wid=app.current_wid()"
    );
    tx.team_sweep(c, &facts(LEAD, "running")).await?;
    assert_eq!(status(tx).await?["worker"], "failed");
});
case!(self_note_reopens_failed_assignment, |tx, c| {
    let call = command(KEY, "note", json!({"text":"x"}));
    let f = facts(KEY, "idle");
    assert_eq!(tx.team_call(&call, &f, c).await?["ok"], true);
    let st = status(tx).await?;
    assert_eq!(st["worker"], "active");
    assert_eq!(st["task"], "running");
    assert!(st["settled"].is_null());
    assert_eq!(st["dispatch"], json!(["running"]));
    exec!(
        tx,
        "UPDATE app.cli_team_workers SET status='failed' WHERE wid=app.current_wid() AND id='w'"
    );
    assert_eq!(tx.team_call(&call, &f, c).await?["ok"], true);
    assert_eq!(status(tx).await?["worker"], "failed");
});
case!(self_report_can_finish_recovered_assignment, |tx, c| {
    let result = tx
        .team_call(
            &command(
                KEY,
                "report",
                json!({"taskId":"t","outcome":"succeeded","brief":"done"}),
            ),
            &facts(KEY, "idle"),
            c,
        )
        .await?;
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(status(tx).await?["task"], "succeeded");
});
case!(self_op_respects_stop, |tx, c| {
    exec!(
        tx,
        "UPDATE app.cli_team_workers SET status='stopped' WHERE wid=app.current_wid() AND id='w'"
    );
    assert_eq!(
        tx.team_call(
            &command(KEY, "note", json!({"text":"x"})),
            &facts(KEY, "idle"),
            c
        )
        .await?["ok"],
        true
    );
    assert_eq!(status(tx).await?["worker"], "stopped");
});
case!(self_op_finished_run_stays_historical, |tx, c| {
    exec!(
        tx,
        "UPDATE app.cli_team_runs SET status='finished' WHERE wid=app.current_wid()"
    );
    tx.team_call(
        &command(KEY, "note", json!({"text":"late"})),
        &facts(KEY, "idle"),
        c,
    )
    .await?;
    assert_eq!(status(tx).await?["worker"], "failed");
});
case!(self_op_cannot_override_review, |tx, c| {
    for (role, phase) in [("impl", "failed"), ("review", "needs_decision")] {
        gate(tx, role, phase, None).await?;
        tx.team_call(
            &command(KEY, "note", json!({"text":"x"})),
            &facts(KEY, "idle"),
            c,
        )
        .await?;
        assert_eq!(status(tx).await?["worker"], "failed");
        exec!(
            tx,
            "DELETE FROM app.cli_team_reviews WHERE wid=app.current_wid()"
        );
    }
});
async fn send(tx: &mut PgWrite, c: &WorkspaceCipher, live: &Snapshot, steer: bool) -> Result<V> {
    tx.team_call(
        &command(
            LEAD,
            "send",
            json!({"worker":"worker","text":"go","steer":steer}),
        ),
        live,
        c,
    )
    .await
}
async fn answer(tx: &mut PgWrite, c: &WorkspaceCipher, live: &Snapshot) -> Result<V> {
    exec!(tx,"INSERT INTO app.cli_team_mail(wid,id,run_id,seq,sender,recipient,type,subject,body,status,created_at)
        VALUES(app.current_wid(),'q','r',1,'worker:w','lead','question','question','fixture','pending',1)");
    tx.team_call(
        &command(LEAD, "reply", json!({"mailId":"q","text":"yes"})),
        live,
        c,
    )
    .await
}
fn absent() -> Snapshot {
    let mut f = facts(LEAD, "idle");
    f.sessions.clear();
    f
}
case!(queue_send_reopens_with_fresh_dispatch, |tx, c| {
    let result = send(tx, c, &facts(LEAD, "idle"), false).await?;
    assert_eq!(result["ok"], true, "{result}");
    let st = status(tx).await?;
    assert_eq!(st["worker"], "active");
    assert_eq!(st["task"], "running");
    assert_eq!(st["dispatch"], json!(["failed", "running"]));
});
async fn steer(tx: &mut PgWrite, c: &WorkspaceCipher, reply: V, stop: bool) -> Result<V> {
    let result = send(tx, c, &facts(LEAD, "idle"), true).await?;
    assert_eq!(result["uncertain"], true, "{result}");
    assert_eq!(status(tx).await?["worker"], "failed");
    let job = tx
        .team_claim(c, false, false)
        .await?
        .expect("lead probe must be claimable");
    assert_eq!(job.operation["mode"], "steer");
    if stop {
        exec!(
            tx,
            "UPDATE app.cli_team_workers SET status='stopped' WHERE wid=app.current_wid() AND id='w'"
        );
    }
    tx.team_settle(c, &job, &reply).await?;
    tx.team_settle(c, &job, &reply).await?;
    status(tx).await
}
case!(steer_reopens_on_delivery_once, |tx, c| {
    let st = steer(tx, c, json!({"ok":true,"status":"sent"}), false).await?;
    assert_eq!(st["worker"], "active");
    assert_eq!(st["task"], "running");
    assert_eq!(st["dispatch"], json!(["failed", "running"]));
});
case!(send_rejects_missing_session, |tx, c| {
    let result = send(tx, c, &absent(), false).await?;
    assert!(s(&result, "error").contains("失败且其会话已不在设备上"));
    assert_eq!(status(tx).await?["worker"], "failed");
});
case!(send_rejects_stopped, |tx, c| {
    exec!(
        tx,
        "UPDATE app.cli_team_workers SET status='stopped' WHERE wid=app.current_wid() AND id='w'"
    );
    let result = send(tx, c, &facts(LEAD, "running"), false).await?;
    assert!(s(&result, "error").contains("已停止"));
    assert_eq!(status(tx).await?["worker"], "stopped");
});
case!(reply_reopens_worker_and_marks_read_atomically, |tx, c| {
    let result = answer(tx, c, &facts(LEAD, "idle")).await?;
    assert_eq!(result["ok"], true, "{result}");
    let st = status(tx).await?;
    assert_eq!(st["worker"], "active");
    assert_eq!(st["dispatch"], json!(["running"]));
    assert_eq!(st["read"], true);
    assert_eq!(st["answers"], 1);
});
case!(reply_missing_session_keeps_unread, |tx, c| {
    let result = answer(tx, c, &absent()).await?;
    assert!(s(&result, "error").contains("失败且其会话已不在设备上"));
    let st = status(tx).await?;
    assert_eq!(st["worker"], "failed");
    assert_eq!(st["read"], false);
    assert_eq!(st["answers"], 0);
});
case!(reply_rejects_replaced_reviewer, |tx, c| {
    exec!(
        tx,
        "UPDATE app.cli_team_workers SET review_replaced_by='review' WHERE wid=app.current_wid() AND id='w'"
    );
    assert_eq!(answer(tx, c, &facts(LEAD, "idle")).await?["ok"], false);
    let st = status(tx).await?;
    assert_eq!(st["read"], false);
    assert_eq!(st["answers"], 0);
    assert_eq!(st["worker"], "failed");
});
case!(unconfirmed_steer_revives_but_does_not_duplicate, |tx, c| {
    let st = steer(tx, c, json!({"ok":false,"uncertain":true}), false).await?;
    assert_eq!(st["worker"], "active");
    assert_eq!(st["dispatch"], json!(["failed", "running"]));
});
case!(confirmed_steer_cannot_undo_midflight_stop, |tx, c| {
    let st = steer(tx, c, json!({"ok":true,"status":"confirmed"}), true).await?;
    assert_eq!(st["worker"], "stopped");
    assert_eq!(st["dispatch"], json!(["failed"]));
});
case!(definitely_unsent_steer_keeps_failure, |tx, c| {
    let st = steer(
        tx,
        c,
        json!({"ok":false,"notExecuted":true,"status":"undelivered"}),
        false,
    )
    .await?;
    assert_eq!(st["worker"], "failed");
    assert_eq!(st["dispatch"], json!(["failed"]));
});
case!(
    read_only_revival_checks_authenticated_identity_before_writing,
    |tx, _c| {
        let mut f = facts(KEY, "idle");
        let call = command(KEY, "status", json!({}));
        f.current_link = false;
        assert!(!tx.team_revival_needed(&call, &f).await?);
        f.current_link = true;
        assert!(tx.team_revival_needed(&call, &f).await?);
        tx.team_revive_self(&call, &f).await?;
        assert!(!tx.team_revival_needed(&call, &f).await?);
        assert_eq!(status(tx).await?["worker"], "active");
    }
);
case!(offline_prefix_does_not_starve_an_online_worker, |tx, _c| {
    exec!(tx,"INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,permissions,status,created_at,updated_at)
       SELECT app.current_wid(),'p'||n,'r','extra'||n,'pi','dev','dev:pi:p'||n,'','full','failed',1,1 FROM generate_series(1,18)n");
    let mut f = facts(LEAD, "running");
    let session = f.sessions.remove(KEY).unwrap();
    f.sessions.insert("dev:pi:p18".into(), session);
    assert!(!sweep(tx, &f, 9000).await?);
    assert!(sweep(tx, &f, 9000).await?);
    assert_eq!(tx.team_member("p18").await?["status"], "active");
});

case!(confirmed_steer_reopens_the_assignment, |tx, c| {
    let st = steer(tx, c, json!({"ok":true,"status":"confirmed"}), false).await?;
    assert_eq!(st["worker"], "active");
    assert_eq!(st["dispatch"], json!(["failed", "running"]));
});
case!(
    reply_outside_review_turn_does_not_mark_the_question_read,
    |tx, c| {
        gate(tx, "impl", "reviewing", None).await?;
        assert_eq!(answer(tx, c, &facts(LEAD, "idle")).await?["ok"], false);
        let st = status(tx).await?;
        assert_eq!(st["worker"], "failed");
        assert_eq!(st["read"], false);
        assert_eq!(st["answers"], 0);
    }
);
case!(self_op_only_reopens_the_newest_dispatch, |tx, c| {
    exec!(tx,"INSERT INTO app.cli_team_dispatches(wid,id,task_id,worker_id,status,created_at,updated_at,settled_at)
        VALUES(app.current_wid(),'last','t','w','failed',1,1,10)");
    tx.team_call(
        &command(KEY, "note", json!({"text":"x"})),
        &facts(KEY, "running"),
        c,
    )
    .await?;
    assert_eq!(status(tx).await?["dispatch"], json!(["failed", "running"]));
});

case!(asking_marks_the_open_turn_and_cancels_its_nudge, |tx, c| {
    for turn in [1, 2] {
        let result = tx
            .team_call(
                &command(KEY, "ask", json!({"text":format!("question {turn}")})),
                &facts(KEY, "running"),
                c,
            )
            .await?;
        assert_eq!(result["ok"], true, "{result:?}");
        let event = json!({"turn":turn,"endedAt":turn*100,"reason":"end"});
        assert!(tx.cli_accept_end(KEY, &event).await?);
        tx.team_turn(c, KEY, &event).await?;
        let state = one!(
            tx,
            "SELECT jsonb_build_array(last_action_turn,nudge_due) FROM app.cli_team_dispatches WHERE id='a'"
        );
        assert_eq!(state, json!([turn, null]));
    }
});

case!(revival_cannot_take_a_seat_already_reused, |tx, c| {
    exec!(
        tx,
        r#"UPDATE app.cli_team_runs SET limits_json='{"maxWorkers":1}' WHERE id='r'"#
    );
    assert_eq!(send(tx, c, &facts(LEAD, "idle"), false).await?["ok"], false);
    assert_eq!(status(tx).await?["worker"], "failed");
});

case!(late_steer_ack_never_reopens_a_finished_run, |tx, c| {
    exec!(
        tx,
        "UPDATE app.cli_team_workers SET status='active' WHERE id='w'"
    );
    exec!(
        tx,
        "UPDATE app.cli_team_dispatches SET status='reported' WHERE id='a'"
    );
    exec!(
        tx,
        "UPDATE app.cli_team_tasks SET status='succeeded' WHERE id='t'"
    );
    let result = send(tx, c, &facts(LEAD, "idle"), true).await?;
    assert_eq!(result["uncertain"], true, "{result}");
    let job = tx.team_claim(c, false, false).await?.unwrap();
    assert_eq!(job.operation["follow"], true);
    let done = tx
        .team_call(
            &command(LEAD, "done", json!({"body":"done"})),
            &facts(LEAD, "idle"),
            c,
        )
        .await?;
    assert_eq!(done["ok"], true, "{done}");
    tx.team_settle(c, &job, &json!({"ok":true,"status":"sent"}))
        .await?;
    let st = status(tx).await?;
    assert_eq!(st["task"], "succeeded");
    assert_eq!(st["dispatch"], json!(["reported"]));
});

async fn reported(tx: &mut PgWrite) -> Result<()> {
    exec!(
        tx,
        "UPDATE app.cli_team_workers SET status='active' WHERE id='w'"
    );
    exec!(
        tx,
        "UPDATE app.cli_team_dispatches SET status='reported' WHERE id='a'"
    );
    exec!(
        tx,
        "UPDATE app.cli_team_tasks SET status='succeeded' WHERE id='t'"
    );
    Ok(())
}

case!(
    done_retires_only_settled_workers_and_preserves_delivery,
    |tx, c| {
        let live = facts(LEAD, "running");
        let done = command(LEAD, "done", json!({"body":"delivered"}));
        exec!(
            tx,
            "UPDATE app.cli_team_tasks SET status='running' WHERE id='t'"
        );
        assert_eq!(tx.team_call(&done, &live, c).await?["ok"], false);
        assert!(tx.team_claim(c, false, false).await?.is_none());
        reported(tx).await?;
        assert!(tx.team_claim(c, false, false).await?.is_none());
        let done = command(LEAD, "done", json!({"body":"done"}));
        let result = tx.team_call(&done, &live, c).await?;
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(tx.team_call(&done, &live, c).await?, result);
        let state = status(tx).await?;
        assert_eq!(state["worker"], "stopped");
        assert_eq!(state["task"], "succeeded");
        assert_eq!(state["dispatch"], json!(["reported"]));
        assert!(
            tx.team_claim_background(c, false, false, &live)
                .await?
                .is_none()
        );
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(count(*)) FROM app.cli_team_effects WHERE operation='stop'"
            ),
            1
        );
        // Only advance the team envelope. No real sleep or direct device operation.
        exec!(
            tx,
            "UPDATE app.cli_team_effects SET due_ms=0 WHERE operation='stop'"
        );
        let idle = facts(LEAD, "idle");
        let job = tx
            .team_claim_background(c, false, false, &idle)
            .await?
            .unwrap();
        assert_eq!(job.operation["sessionKey"], KEY);
        assert_eq!(job.operation["retireSession"], json!([1, "account"]));
        assert_eq!(action::request(&job.operation)["force"], false);
        tx.team_settle(c, &job, &json!({"ok":true,"status":"succeeded"}))
            .await?;
        assert!(tx.team_claim(c, false, false).await?.is_none());
        assert_eq!(
            one!(tx, "SELECT to_jsonb(count(*)) FROM app.cli_agent_sessions"),
            1
        );
    }
);

case!(
    offline_retirement_wakes_after_run_ends_and_duplicate_stop_is_safe,
    |tx, c| {
        reported(tx).await?;
        let now = tx.team_time().await?;
        tx.team_cancel(c, "r", now).await?;
        let mut disconnected = facts(LEAD, "idle");
        disconnected.devices.clear();
        disconnected.sessions.clear();
        assert!(
            tx.team_claim_background(c, false, false, &disconnected)
                .await?
                .is_none()
        );
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(retry_device) FROM app.cli_team_effects WHERE operation='stop'"
            ),
            "dev"
        );
        assert!(tx.team_device_ready("dev").await?);
        let job = tx
            .team_claim_background(c, false, false, &facts(LEAD, "idle"))
            .await?
            .unwrap();
        assert_eq!(job.operation["id"], "stop:w");
        let w = tx.team_member("w").await?;
        tx.team_stop_process(c, &w, now).await?;
        tx.team_settle(c, &job, &json!({"ok":true})).await?;
        tx.team_stop_process(c, &w, now).await?;
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(count(*)) FROM app.cli_team_effects WHERE operation='stop'"
            ),
            0
        );
        assert_eq!(status(tx).await?["task"], "succeeded");
    }
);

case!(
    worker_busy_receipt_retries_once_per_source_with_a_bound,
    |tx, c| {
        reported(tx).await?;
        let now = tx.team_time().await?;
        let w = tx.team_member("w").await?;
        tx.team_retire(c, &w, now).await?;
        let job = tx.team_claim(c, false, false).await?.unwrap();
        // Exercise the durable session adapter, including its exact source/key.
        let action = action::request(&job.operation);
        exec!(tx,"INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,error_code,created_by,created_at)
        VALUES(app.current_wid(),'busy-op','dev',$1,'stop_session','{}','failed','busy','team',1)",KEY);
        tx.cli_bind_team_effect(&action, Some("busy-op"), None, false)
            .await?;
        let busy = tx.cli_team_evidence(&action, c).await?;
        assert_eq!(busy["code"], "busy");
        tx.team_settle(c, &job, &busy).await?;
        tx.team_settle(c, &job, &busy).await?;
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(count(*)) FROM app.cli_team_effects WHERE operation='stop'"
            ),
            1
        );
        tx.team_retire(c, &w, now).await?;
        // Unblock only the delayed envelope. Every retry must go through
        // normal claim and settlement with a new, session-bound source.
        for retry in 1..=4 {
            exec!(
                tx,
                "UPDATE app.cli_team_effects SET due_ms=0 WHERE operation='stop'"
            );
            let next = tx
                .team_claim_background(c, false, false, &facts(LEAD, "idle"))
                .await?
                .unwrap();
            assert_eq!(next.operation["id"], format!("stop-retry:{retry}:w"));
            assert_eq!(next.operation["sessionKey"], KEY);
            assert_eq!(next.operation["retireAt"], now);
            assert!(retirement::worker_stop(&next.operation));
            let busy = json!({"ok":false,"code":"busy","status":"failed","sourceKey":next.operation["id"],"key":KEY});
            tx.team_settle(c, &next, &busy).await?;
        }
        // Repeating stop cannot rearm a terminal command after the retry cap.
        tx.team_retire(c, &w, now).await?;
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(count(*)) FROM app.cli_team_effects WHERE operation='stop'"
            ),
            0
        );
    }
);

case!(
    uncertain_stop_is_lookup_only_even_after_duplicate_retire,
    |tx, c| {
        reported(tx).await?;
        let now = tx.team_time().await?;
        let w = tx.team_member("w").await?;
        tx.team_retire(c, &w, now).await?;
        let job = tx.team_claim(c, false, false).await?.unwrap();
        tx.team_settle(c, &job, &json!({"ok":false,"uncertain":true,"code":"busy"}))
            .await?;
        tx.team_retire(c, &w, now).await?;
        assert!(tx.team_claim(c, false, false).await?.is_none());
        let lookup = tx
            .team_claim_background(c, true, false, &facts(LEAD, "running"))
            .await?
            .unwrap();
        assert!(lookup.lookup());
        assert_eq!(lookup.operation["id"], "stop:w");
        tx.team_settle(c,&lookup,&json!({"ok":false,"status":"failed","code":"busy","sourceKey":"stop:w","key":"dev:pi:other"})).await?;
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(count(*)) FROM app.outbox WHERE state='ready' AND kind='cli.team'"
            ),
            0
        );
    }
);

case!(
    explicit_stop_forces_running_failed_worker_retries_after_failure_and_keeps_done_gentle,
    |tx, c| {
        // Worker is already failed (e.g. quota error) while its device process is still running.
        let running = facts(LEAD, "running");
        let stop_cmd = command(LEAD, "stop", json!({"worker": "worker"}));
        let res = tx.team_call(&stop_cmd, &running, c).await?;
        assert_eq!(res["ok"], true, "{res}");

        // Explicit stop on non-released worker MUST NOT wait for idle; claims immediately with force:true!
        let job = tx
            .team_claim_background(c, false, false, &running)
            .await?
            .expect("explicit stop must claim immediately even while running");
        assert_eq!(job.operation["op"], "stop");
        assert_eq!(action::request(&job.operation)["force"], true);

        // Repeating stop while the first attempt is still in-flight must NOT stage a duplicate.
        let dup = command(LEAD, "stop", json!({"worker": "worker"}));
        assert_eq!(tx.team_call(&dup, &running, c).await?["ok"], true);
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(count(*)) FROM app.cli_team_effects WHERE operation='stop'"
            ),
            1
        );

        // First stop fails without device confirmation -> worker must show stop failure reason (not clean stopped).
        tx.team_settle(
            c,
            &job,
            &json!({"ok": false, "status": "failed", "code": "device_offline", "error": "设备离线"}),
        )
        .await?;
        let r = tx.team_run(LEAD).await?;
        let view = tx.team_view(&r, c, &running, false).await?;
        let w_view = view["workers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["name"] == "worker")
            .unwrap();
        assert!(
            w_view["stop"]["text"]
                .as_str()
                .is_some_and(|t| t.contains("停止未确认")),
            "failed stop must surface failure reason in stop_json: {w_view}"
        );

        // Clicking stop again after failure must stage a new force:true attempt and claim immediately.
        let retry_cmd = command(LEAD, "stop", json!({"worker": "worker"}));
        assert_eq!(tx.team_call(&retry_cmd, &running, c).await?["ok"], true);
        let job2 = tx
            .team_claim_background(c, false, false, &running)
            .await?
            .expect("second stop after failure must issue a new force:true stop");
        assert_ne!(job2.operation["id"], job.operation["id"]);
        assert_eq!(action::request(&job2.operation)["force"], true);

        // Once device confirms stopped, the stop-failure reason clears cleanly.
        tx.team_settle(c, &job2, &json!({"ok": true, "status": "succeeded"}))
            .await?;
        let view2 = tx.team_view(&r, c, &running, false).await?;
        let w_view2 = view2["workers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["name"] == "worker")
            .unwrap();
        assert!(w_view2["stop"].is_null(), "confirmed stop clears stop-failure reason: {w_view2}");

        // Meanwhile, a reported worker stopped via `nex done` still uses gentle force:false and waits for idle.
        exec!(
            tx,
            "INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at)
             VALUES(app.current_wid(),'dev:pi:w2','dev','pi','w2','','/src','running',1,1,1)"
        );
        exec!(
            tx,
            "INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,cwd,permissions,status,session_key,created_at,updated_at)
             VALUES(app.current_wid(),'w2','r','second-done','pi','dev','/src','full','active','dev:pi:w2',2,2)"
        );
        exec!(
            tx,
            "INSERT INTO app.cli_team_tasks(wid,id,run_id,worker_id,title,spec,launch_json,status,created_at,updated_at)
             VALUES(app.current_wid(),'t2','r','w2','done task','spec','{}','succeeded',2,2)"
        );
        exec!(
            tx,
            "INSERT INTO app.cli_team_dispatches(wid,id,task_id,worker_id,status,created_at,updated_at,settled_at)
             VALUES(app.current_wid(),'a2','t2','w2','reported',2,2,2)"
        );
        exec!(
            tx,
            "UPDATE app.cli_team_workers SET status='stopped' WHERE wid=app.current_wid() AND id='review'"
        );
        let mut live2 = facts(LEAD, "running");
        live2.sessions.insert(
            "dev:pi:w2".into(),
            json!({"state": "running", "online": true, "synced": true, "turn": 1, "generation": live2.generation}),
        );
        let done_cmd = command(LEAD, "done", json!({"body": "all done"}));
        assert_eq!(tx.team_call(&done_cmd, &live2, c).await?["ok"], true);
        assert!(
            tx.team_claim_background(c, false, false, &live2)
                .await?
                .is_none(),
            "nex done must still wait for idle while running"
        );
        exec!(
            tx,
            "UPDATE app.cli_team_effects SET due_ms=0 WHERE operation='stop'"
        );
        live2.sessions.get_mut("dev:pi:w2").unwrap()["state"] = "idle".into();
        let done_job = tx
            .team_claim_background(c, false, false, &live2)
            .await?
            .expect("nex done claims once idle");
        assert_eq!(done_job.operation["sessionKey"], "dev:pi:w2");
        assert_eq!(action::request(&done_job.operation)["force"], false);
    }
);

case!(
    stop_after_confirmed_stop_reissues_force_when_running_and_stopped_snapshot_clears_unconfirmed_hint,
    |tx, c| {
        // 1) Stop succeeds once, then session becomes running again -> clicking stop again must issue a new force stop!
        let running = facts(LEAD, "running");
        let stop1 = command(LEAD, "stop", json!({"worker": "worker"}));
        assert_eq!(tx.team_call(&stop1, &running, c).await?["ok"], true);
        let job1 = tx
            .team_claim_background(c, false, false, &running)
            .await?
            .expect("first force stop");
        assert_eq!(action::request(&job1.operation)["force"], true);
        tx.team_settle(c, &job1, &json!({"ok": true, "status": "succeeded"}))
            .await?;

        // Session is still/again running -> clicking stop again must NOT be a no-op!
        let stop2 = command(LEAD, "stop", json!({"worker": "worker"}));
        assert_eq!(tx.team_call(&stop2, &running, c).await?["ok"], true);
        let job2 = tx
            .team_claim_background(c, false, false, &running)
            .await?
            .expect("stop after confirmed stop must re-issue force stop when session is running again");
        assert_ne!(job2.operation["id"], job1.operation["id"]);
        assert_eq!(action::request(&job2.operation)["force"], true);

        // 2) This stop fails -> worker shows "停止未确认..." in stop_json.
        tx.team_settle(
            c,
            &job2,
            &json!({"ok": false, "status": "failed", "code": "device_offline", "error": "设备离线"}),
        )
        .await?;
        let r = tx.team_run(LEAD).await?;
        let view_fail = tx.team_view(&r, c, &running, false).await?;
        let w_fail = view_fail["workers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["name"] == "worker")
            .unwrap();
        assert!(
            w_fail["stop"]["text"]
                .as_str()
                .is_some_and(|t| t.contains("停止未确认")),
            "failed stop must display unconfirmed hint: {w_fail}"
        );

        // 3) Later device snapshot reports session state == "stopped" -> sweep clears "停止未确认" hint!
        let stopped_snap = facts(LEAD, "stopped");
        exec!(tx, "UPDATE app.cli_team_runs SET next_check=0 WHERE wid=app.current_wid() AND id='r'");
        tx.team_sweep(c, &stopped_snap).await?;
        let r2 = tx.team_run(LEAD).await?;
        let view_cleared = tx.team_view(&r2, c, &stopped_snap, false).await?;
        let w_cleared = view_cleared["workers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["name"] == "worker")
            .unwrap();
        assert!(
            w_cleared["stop"].is_null(),
            "stopped session snapshot must clear '停止未确认' hint: {w_cleared}"
        );
    }
);

case!(
    t13_1_unknown_stop_after_lookup_allows_force_restop_and_ignores_stale_receipt,
    |tx, c| {
        let running = facts(LEAD, "running");
        let stop1 = command(LEAD, "stop", json!({"worker": "worker"}));
        assert_eq!(tx.team_call(&stop1, &running, c).await?["ok"], true);
        let job1 = tx
            .team_claim_background(c, false, false, &running)
            .await?
            .expect("first force stop");
        assert_eq!(job1.operation["id"], "force-stop:1:w");
        assert_eq!(action::request(&job1.operation)["force"], true);

        // Device disconnects during stop -> settles as unknown (lookup_attempts=0).
        tx.team_settle(c, &job1, &json!({"ok": false, "uncertain": true}))
            .await?;

        // While lookup_attempts=0, clicking stop again must treat it as inflight (no duplicate).
        let dup = command(LEAD, "stop", json!({"worker": "worker"}));
        assert_eq!(tx.team_call(&dup, &running, c).await?["ok"], true);
        assert!(
            tx.team_claim_background(c, false, false, &running)
                .await?
                .is_none(),
            "unknown stop with lookup_attempts=0 must still be inflight"
        );

        // Lookup checks once (lookup_attempts=1) and still gets unknown.
        let lookup1 = tx
            .team_claim(c, true, false)
            .await?
            .expect("lookup for unknown stop");
        tx.team_settle(c, &lookup1, &json!({"ok": false, "uncertain": true}))
            .await?;

        // Hold an in-flight lookup for job1 that will arrive late after job2 succeeds.
        exec!(
            tx,
            "UPDATE app.cli_team_effects SET due_ms=0 WHERE wid=app.current_wid() AND operation='stop'"
        );
        let late_lookup = tx
            .team_claim(c, true, false)
            .await?
            .expect("second lookup claim before new force stop");
        assert_eq!(late_lookup.operation["id"], "force-stop:1:w");

        // Now clicking stop again MUST issue a new force stop (force-stop:2:w)!
        let stop2 = command(LEAD, "stop", json!({"worker": "worker"}));
        assert_eq!(tx.team_call(&stop2, &running, c).await?["ok"], true);
        let job2 = tx
            .team_claim_background(c, false, false, &running)
            .await?
            .expect("unknown stop after lookup must allow a new force stop");
        assert_eq!(job2.operation["id"], "force-stop:2:w");
        assert_eq!(action::request(&job2.operation)["force"], true);

        // Old unknown entry must no longer be in active cli_team_effects lookup queue.
        exec!(
            tx,
            "UPDATE app.cli_team_effects SET due_ms=0 WHERE wid=app.current_wid() AND operation='stop'"
        );
        assert!(
            tx.team_claim(c, true, false).await?.is_none(),
            "superseded unknown stop must not remain in lookup queue"
        );

        // New force stop succeeds -> clears "停止未确认".
        tx.team_settle(c, &job2, &json!({"ok": true, "stopped": true}))
            .await?;
        let r = tx.team_run(LEAD).await?;
        let view_ok = tx.team_view(&r, c, &running, false).await?;
        let w_ok = view_ok["workers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["name"] == "worker")
            .unwrap();
        assert!(w_ok["stop"].is_null(), "new force stop must clear stop_json: {w_ok}");

        // Late failed receipt for old force-stop:1:w arrives -> must NOT overwrite new success!
        tx.team_settle(
            c,
            &late_lookup,
            &json!({"ok": false, "status": "failed", "sourceKey": "force-stop:1:w", "key": KEY, "error": "设备离线"}),
        )
        .await?;
        let view_after = tx.team_view(&r, c, &running, false).await?;
        let w_after = view_after["workers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["name"] == "worker")
            .unwrap();
        assert!(
            w_after["stop"].is_null(),
            "late failure from superseded stop must not overwrite new success: {w_after}"
        );
    }
);

case!(
    t13_2_stop_reply_ok_true_stopped_false_treated_as_failed_for_worker_stop,
    |tx, c| {
        let running = facts(LEAD, "running");
        let stop1 = command(LEAD, "stop", json!({"worker": "worker"}));
        assert_eq!(tx.team_call(&stop1, &running, c).await?["ok"], true);
        let job1 = tx
            .team_claim_background(c, false, false, &running)
            .await?
            .expect("first force stop");
        tx.team_settle(
            c,
            &job1,
            &json!({"ok": false, "status": "failed", "code": "device_offline", "error": "设备离线"}),
        )
        .await?;

        // Retry stop; device replies ok:true but stopped:false -> MUST be treated as failure!
        let stop2 = command(LEAD, "stop", json!({"worker": "worker"}));
        assert_eq!(tx.team_call(&stop2, &running, c).await?["ok"], true);
        let job2 = tx
            .team_claim_background(c, false, false, &running)
            .await?
            .expect("second force stop");
        let effect_key = EffectKey::new(TOPIC, s(&job2.operation, "id"), "stop", 0)?;
        tx.team_settle(c, &job2, &json!({"ok": true, "stopped": false}))
            .await?;

        // Outbox must be failed (not sent), and "停止未确认" must NOT be cleared.
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(state) FROM app.outbox WHERE wid=app.current_wid() AND effect_key=$1",
                effect_key.as_str()
            ),
            "failed"
        );
        let r = tx.team_run(LEAD).await?;
        let view = tx.team_view(&r, c, &running, false).await?;
        let w_view = view["workers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["name"] == "worker")
            .unwrap();
        assert!(
            w_view["stop"]["text"]
                .as_str()
                .is_some_and(|t| t.contains("停止未确认")),
            "ok:true with stopped:false must not clear '停止未确认': {w_view}"
        );
    }
);
