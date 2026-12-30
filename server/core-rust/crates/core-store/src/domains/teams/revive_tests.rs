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
                tx.lock_workflow().await?;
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
        false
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

case!(ordinary_followup_preserves_spec_and_isolates_assignment_mails, |tx, c| {
    let orig_spec = c.encrypt("original readonly spec")?;
    let stale_body = c.encrypt("stale body")?;
    let missing_body = c.encrypt("missing assign body")?;
    exec!(
        tx,
        "UPDATE app.cli_team_workers SET status='active' WHERE wid=app.current_wid() AND id='w'"
    );
    exec!(
        tx,
        "UPDATE app.cli_team_tasks SET status='reported', spec=$1 WHERE wid=app.current_wid() AND id='t'",
        orig_spec
    );
    exec!(
        tx,
        "UPDATE app.cli_team_dispatches SET status='reported',settled_at=5 WHERE wid=app.current_wid() AND id='a'"
    );
    let sent = tx
        .team_call(
            &command(LEAD, "send", json!({"worker":"worker","text":"round 2 followup"})),
            &facts(LEAD, "idle"),
            c,
        )
        .await?;
    assert_eq!(sent["ok"], true, "{sent}");
    let assign2 = sent["data"]["assignmentId"].as_str().unwrap_or_default().to_owned();
    assert!(!assign2.is_empty());
    assert_ne!(assign2, "a");

    // Seed stale round-1 and missing-assignmentId unread mails; `nex task` must neither inject nor consume them.
    exec!(
        tx,
        "INSERT INTO app.cli_team_mail(wid,id,run_id,seq,sender,recipient,type,subject,body,payload_json,status,created_at)
         VALUES(app.current_wid(),'stale-a','r',90,'lead','worker:w','message','stale',$1,'{\"assignmentId\":\"a\"}','pending',9),
               (app.current_wid(),'missing-a','r',91,'lead','worker:w','message','missing',$2,'{\"cardKind\":\"followup\"}','pending',10)",
        stale_body,
        missing_body
    );

    let details = tx
        .team_call(&command(KEY, "task", json!({})), &facts(KEY, "running"), c)
        .await?;
    assert_eq!(details["ok"], true, "{details}");
    assert_eq!(details["data"]["assignmentId"], assign2);
    assert_eq!(details["data"]["spec"], "original readonly spec");
    assert_eq!(details["data"]["followUp"], "round 2 followup");
    let body_text = details["text"].as_str().unwrap_or_default();
    assert!(body_text.contains("## 任务说明\noriginal readonly spec"));
    assert!(body_text.contains("## 本轮跟进要求\nround 2 followup"));
    assert!(body_text.contains(&format!("--assignment {assign2}")));
    assert!(!body_text.contains("stale body"));
    assert!(!body_text.contains("missing assign body"));

    let unconsumed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM app.cli_team_mail WHERE wid=app.current_wid() AND id IN ('stale-a','missing-a') AND read_at IS NULL",
    )
    .fetch_one(tx.connection())
    .await
    .map_err(db_error)?;
    assert_eq!(unconsumed, 2);

    // Round 2 ask/escalate/note all require matching assignmentId; missing/stale note must not mutate progress_note.
    assert_eq!(
        tx.team_call(&command(KEY, "ask", json!({"text":"no assign"})), &facts(KEY, "running"), c).await?["ok"],
        false
    );
    assert_eq!(
        tx.team_call(&command(KEY, "note", json!({"text":"no assign note"})), &facts(KEY, "running"), c).await?["ok"],
        false
    );
    assert_eq!(
        tx.team_call(&command(KEY, "note", json!({"assignmentId":"a","text":"stale note"})), &facts(KEY, "running"), c).await?["ok"],
        false
    );
    assert!(one!(tx, "SELECT to_jsonb(progress_note) FROM app.cli_team_workers WHERE wid=app.current_wid() AND id='w'").is_null());
    assert_eq!(
        tx.team_call(&command(KEY, "escalate", json!({"assignmentId":"a","body":"stale"})), &facts(KEY, "running"), c).await?["ok"],
        false
    );
    assert_eq!(
        tx.team_call(&command(KEY, "note", json!({"assignmentId":assign2,"text":"r2 note"})), &facts(KEY, "running"), c).await?["ok"],
        true
    );
    assert_eq!(
        tx.team_call(&command(KEY, "note", json!({"assignmentId":"a","text":"overwrite"})), &facts(KEY, "running"), c).await?["ok"],
        false
    );
    let saved_note_enc = one!(tx, "SELECT to_jsonb(progress_note) FROM app.cli_team_workers WHERE wid=app.current_wid() AND id='w'");
    assert_eq!(c.decrypt(saved_note_enc.as_str().unwrap_or_default())?.as_str(), "r2 note");
    assert_eq!(
        tx.team_call(&command(KEY, "ask", json!({"assignmentId":assign2,"text":"ok"})), &facts(KEY, "running"), c).await?["ok"],
        true
    );
    assert_eq!(
        tx.team_call(&command(KEY, "report", json!({"outcome":"succeeded","assignmentId":assign2,"brief":"r2"})), &facts(KEY, "idle"), c).await?["ok"],
        true
    );
    assert_eq!(
        tx.team_call(&command(KEY, "ask", json!({"assignmentId":assign2,"text":"late"})), &facts(KEY, "idle"), c).await?["ok"],
        false
    );
    assert_eq!(
        tx.team_call(&command(KEY, "escalate", json!({"assignmentId":assign2,"body":"late"})), &facts(KEY, "idle"), c).await?["ok"],
        false
    );
    assert_eq!(
        tx.team_call(&command(KEY, "note", json!({"assignmentId":assign2,"text":"late"})), &facts(KEY, "idle"), c).await?["ok"],
        false
    );
});
case!(duplicate_report_compares_outcome_and_verdict, |tx, c| {
    exec!(tx, "UPDATE app.cli_team_workers SET status='active' WHERE wid=app.current_wid() AND id='w'");
    exec!(tx, "UPDATE app.cli_team_tasks SET status='running' WHERE wid=app.current_wid() AND id='t'");
    exec!(tx, "UPDATE app.cli_team_dispatches SET status='running', settled_at=NULL WHERE wid=app.current_wid() AND id='a'");

    let first = tx.team_call(&command(KEY, "report", json!({"outcome":"succeeded","body":"done"})), &facts(KEY, "idle"), c).await?;
    assert_eq!(first["ok"], true, "{first}");

    let same = tx.team_call(&command(KEY, "report", json!({"outcome":"succeeded","body":"retry same"})), &facts(KEY, "idle"), c).await?;
    assert_eq!(same["ok"], true, "{same}");
    assert_eq!(same["data"]["idempotent"], true);

    let diff_outcome = tx.team_call(&command(KEY, "report", json!({"outcome":"failed","body":"flip failed"})), &facts(KEY, "idle"), c).await?;
    assert_eq!(diff_outcome["ok"], false, "{diff_outcome}");
    assert_eq!(diff_outcome["data"]["code"], "idempotency_conflict");

    // Gated reviewer assignment: identical verdict replay succeeds idempotently; differing/missing verdict conflicts.
    exec!(tx, "UPDATE app.cli_team_workers SET session_key='dev:pi:impl', cwd='/src' WHERE wid=app.current_wid() AND id='review'");
    exec!(tx, "UPDATE app.cli_team_tasks SET status='running', result=NULL WHERE wid=app.current_wid() AND id='t'");
    exec!(tx, "UPDATE app.cli_team_dispatches SET status='running', settled_at=NULL, review_result=NULL WHERE wid=app.current_wid() AND id='a'");
    gate(tx, "review", "reviewing", None).await?;
    let mut f = facts(KEY, "idle");
    f.sessions.insert("dev:pi:impl".into(), json!({"state":"idle","online":true,"synced":true,"turn":1}));
    let findings = json!([{"file":"src/a.rs","issue":"bug","severity":"P1"}]);

    let r1 = tx.team_call(&command(KEY, "report", json!({"outcome":"succeeded","assignmentId":"a","verdict":"fail","findings":findings,"body":"found bug"})), &f, c).await?;
    assert_eq!(r1["ok"], true, "{r1}");

    let r_same = tx.team_call(&command(KEY, "report", json!({"outcome":"succeeded","assignmentId":"a","verdict":"fail","findings":findings,"body":"retry same"})), &f, c).await?;
    assert_eq!(r_same["ok"], true, "{r_same}");
    assert_eq!(r_same["data"]["idempotent"], true);

    let r_diff_verdict = tx.team_call(&command(KEY, "report", json!({"outcome":"succeeded","assignmentId":"a","verdict":"pass","body":"flip pass"})), &f, c).await?;
    assert_eq!(r_diff_verdict["ok"], false, "{r_diff_verdict}");
    assert_eq!(r_diff_verdict["data"]["code"], "idempotency_conflict");

    let r_missing_verdict = tx.team_call(&command(KEY, "report", json!({"outcome":"succeeded","assignmentId":"a","body":"missing verdict"})), &f, c).await?;
    assert_eq!(r_missing_verdict["ok"], false, "{r_missing_verdict}");
    assert_eq!(r_missing_verdict["data"]["code"], "idempotency_conflict");

    let r_diff_outcome = tx.team_call(&command(KEY, "report", json!({"outcome":"failed","assignmentId":"a","body":"flip failed"})), &f, c).await?;
    assert_eq!(r_diff_outcome["ok"], false, "{r_diff_outcome}");
    assert_eq!(r_diff_outcome["data"]["code"], "idempotency_conflict");
});
