use super::*;
use crate::import::commands::approvals::page;
use core_domain::legacy_digest::{canonical, hash};

// Schema 143 runtime.ts serializes arguments and the request canonically
// but uses JSON.stringify for the authorization snapshot.
const SNAPSHOT: &str = r#"{"policyVersion":1,"localPolicyVersion":null}"#;

fn old_call(src: &Connection) {
    src.execute_batch("
     INSERT INTO user_sessions(id,workspace_id,user_id,token_hash,protocol,revocation_mode,created_at,expires_at)
        VALUES('owner','personal','local-owner',printf('%064d',1),'local','local',1,4102444800000);
     INSERT INTO conversations(id,workspace_id,owner_user_id,bot_id,title,status,created_at)
        VALUES('conv','personal','local-owner','bot','old','open',1);
     INSERT INTO runtime_sessions VALUES('r','personal','local-owner','conv','bot','r','1','pi-public-v1','active',1,1);
     INSERT INTO model_connections(id,workspace_id,owner_user_id,display_name,provider_id,endpoint,default_model,status,created_at)
        VALUES('model','personal','local-owner','fixture','fixture','https://example.invalid','fixture','disabled',1);
     INSERT INTO tasks(id,workspace_id,owner_user_id,conversation_id,bot_id,initiated_by_session_id,
         authorized_session_id,objective,status,legacy_max_model_calls,legacy_max_tool_calls,
         legacy_token_budget,legacy_deadline_at,created_at)
        VALUES('task','personal','local-owner','conv','bot','owner','owner','x','awaiting_approval',1,1,1,4102444800000,1);
     INSERT INTO task_runs VALUES('run','task','personal','local-owner','conv','bot','r',
         1,'worker','model',1,'fixture','waiting',3,4102444800000,2,NULL,1);").unwrap();
    let args = json!({"title":"fixture"});
    let envelope = canonical(
        &json!({"version":1,"callId":"call","botId":"bot","taskId":"task",
        "capability":"todo.create","targetId":"bot","arguments":args}),
    );
    let digest = hash(&envelope);
    src.execute("INSERT INTO tool_calls(id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,
           runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,
           target_id,arguments_json,canonical_envelope,argument_hash,status,authorization_snapshot_json,created_at)
        VALUES('call','task','run','personal','local-owner','conv','bot','r','entry','provider','todo.create','1',
           'connector','bot',?1,?2,?3,'awaiting_approval',?4,3)",
        rusqlite::params![canonical(&args),envelope,digest,SNAPSHOT]).unwrap();
    src.execute("INSERT INTO approvals(id,tool_call_id,workspace_id,owner_user_id,argument_hash,bot_policy_version,
          status,created_at,expires_at) VALUES('card','call','personal','local-owner',?1,1,'pending',3,4102444800000)",
        [digest]).unwrap();
}

#[test]
fn bounded_frozen_pages_preserve_text_and_do_not_drop_a_broken_join() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(r#"
      CREATE TABLE approvals(id TEXT PRIMARY KEY,tool_call_id,workspace_id,owner_user_id,argument_hash,status,version,bot_policy_version,device_grant_id,grant_version,local_policy_version);
      CREATE TABLE tool_calls(id TEXT PRIMARY KEY,workspace_id,owner_user_id,argument_hash,arguments_json,canonical_envelope,authorization_snapshot_json,version,digest_version);
      WITH RECURSIVE seq(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM seq WHERE i<130)
      INSERT INTO tool_calls SELECT printf('c%03d',i),'personal','local-owner',printf('%064d',1),'{ "a":1 }','{}',
          CASE WHEN i=129 THEN NULL ELSE '{"k":1,"k":2}' END,1,1 FROM seq;
      INSERT INTO approvals SELECT id,id,'personal','local-owner',printf('%064d',1),CASE WHEN id='c130' THEN 'expired' ELSE 'pending' END,1,1,NULL,NULL,NULL FROM tool_calls;
    "#).unwrap();
    let first = page(&db, "").unwrap();
    assert_eq!(first.len(), 128);
    assert_eq!(first[0].arguments_json, r#"{ "a":1 }"#);
    assert_eq!(
        first[0].authorization_snapshot_json.as_deref(),
        Some(r#"{"k":1,"k":2}"#)
    );
    let last = page(&db, &first[127].approval_id).unwrap();
    assert_eq!(last.len(), 1);
    assert!(last[0].authorization_snapshot_json.is_none());
    assert!(page(&db, &last[0].approval_id).unwrap().is_empty());
    for change in [
        "UPDATE approvals SET grant_version=1 WHERE id='c129'",
        "UPDATE approvals SET version=0 WHERE id='c129'",
        "UPDATE tool_calls SET version=0 WHERE id='c129'",
        "UPDATE tool_calls SET owner_user_id='other' WHERE id='c129'",
        "UPDATE tool_calls SET workspace_id='other' WHERE id='c129'",
        "DELETE FROM tool_calls WHERE id='c129'",
    ] {
        db.execute_batch("SAVEPOINT check_row").unwrap();
        assert_eq!(db.execute(change, []).unwrap(), 1);
        assert!(page(&db, &first[127].approval_id).is_err());
        db.execute_batch("ROLLBACK TO check_row; RELEASE check_row")
            .unwrap();
    }
    db.execute(
        "UPDATE approvals SET argument_hash='wrong' WHERE id='c129'",
        [],
    )
    .unwrap();
    assert!(page(&db, &first[127].approval_id).is_err());
}

// Match the old runtime.ts writer. Include a full first page, an ambiguous
// effect and a terminal-ineligible card on the tail, sharing the original task.
fn legacy_pages(db: &Connection) {
    old_call(db);
    let cipher = core_domain::legacy_crypto::WorkspaceCipher::from_root(&[42; 32], None).unwrap();
    db.execute(
        "INSERT INTO secrets VALUES('identity-session:owner',?)",
        [cipher.encrypt("fixture").unwrap()],
    )
    .unwrap();
    db.execute_batch(r#"
      INSERT INTO external_identities(id,user_id,protocol,issuer,subject,status,created_at)
        VALUES('ext','local-owner','native-v1','issuer','fixture','active',1);
      INSERT INTO identity_provider VALUES(1,'nex-user','issuer','fixture','ext',1,1);
      UPDATE user_sessions SET protocol='native-v1',revocation_mode='native_status',external_identity_id='ext',
         upstream_session_ref='identity-session:owner';
      INSERT INTO client_sessions VALUES('owner','fixture',1,NULL);
      INSERT INTO bot_policies VALUES('bot','personal','local-owner','{}','ask',1);
      INSERT INTO devices(id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at)
         VALUES('dev','personal','local-owner','fixture','macos','1','bound','[]',1);
      INSERT INTO device_local_grants(device_id,local_grant_id,workspace_id,owner_user_id,policy_version,scope_json,status,reported_at)
         VALUES('dev','shared','personal','local-owner',3,'{}','active',1);
      INSERT INTO agent_task_links VALUES('task','bot','owner','owner-task:task');
      INSERT INTO conversation_inputs(id,workspace_id,owner_user_id,bot_id,conversation_id,task_id,sender_session_id,
        client_message_id,input_seq,input_kind,content_json,request_hash,status,created_at)
        VALUES('source','personal','local-owner','bot','conv','task','owner','human',1,'start',
          '{"role":"user"}',printf('%064d',1),'accepted',1);
    "#).unwrap();
    for n in 0..129 {
        let call = format!("device-{n:03}");
        let args = json!({"action":"device.exec","deviceId":"dev","command":"synthetic"});
        let envelope = canonical(
            &json!({"version":1,"callId":call,"botId":"bot","taskId":"task",
            "capability":"device.exec","targetId":"dev","arguments":args}),
        );
        let digest = hash(&envelope);
        db.execute("INSERT INTO tool_calls(id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,
            runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,
            target_id,arguments_json,canonical_envelope,argument_hash,status,authorization_snapshot_json,created_at)
            VALUES(?1,'task','run','personal','local-owner','conv','bot','r',?1,?1,'device.exec','1',
               'device','dev',?2,?3,?4,?5,?6,3)",rusqlite::params![
                  call,canonical(&args),envelope,digest,if n==128{"unknown"}else{"awaiting_approval"},
                  r#"{"policyVersion":1,"localPolicyVersion":3}"#]).unwrap();
        db.execute("INSERT INTO approvals(id,tool_call_id,workspace_id,owner_user_id,argument_hash,bot_policy_version,
            status,created_at,expires_at) VALUES(?1,?1,'personal','local-owner',?2,1,'pending',3,4102444800000)",
            [call,digest]).unwrap();
    }
}

#[tokio::test]
async fn primary_revisits_pending_legacy_bytes_after_rebuild_and_before_seal() {
    controlled(|db,control,_|async move{
        let (edge,system)=scopes(&db).await;
        let dir=Folder::new();
        let [_,public,primary]=memory::snapshot_with(&dir.0,db.cut,db.wid,edge,system,(None,""),legacy_pages);
        let registry=Registry::production().unwrap();
        let connect=memory::Installed{admin:db.admin.clone(),control,oid:system.1};
        let original=contract::source_digest(&primary.paths(Action::Primary)).unwrap();
        db.admin.execute("UPDATE control.authority SET phase='IMPORTING',cut_epoch=1").await.unwrap();
        assert_eq!(execute(Action::Public,&public,&registry,&connect,|_|true).await.unwrap()["sealed"],true);
        sqlx::query("UPDATE control.authority SET phase='RUST_ACTIVE' WHERE wid=$1").bind(edge).execute(&db.admin).await.unwrap();
        let mut after=0;
        let result=execute(Action::Primary,&primary,&registry,&connect,|r|{
            if r.sessions.is_some(){after+=1;}
            after<3
        }).await;
        assert_eq!(result,Err(Error::Interrupted));
        assert_eq!(after,3);
        let (batch,mapping):(Uuid,String)=sqlx::query_as(
            "SELECT batch_id,mapping FROM control.import_batch WHERE wid=$1 AND state='loading'")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        assert!(mapping.split(':').any(|p|p=="legacy-approval-v1"));
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM app.legacy_approval_proof WHERE wid=$1")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap(),128);
        let update="UPDATE control.import_batch SET mapping=$2 WHERE wid=$1";
        sqlx::query(update).bind(db.wid).bind(mapping.replace(preparation::version(),&"0".repeat(64)))
           .execute(&db.admin).await.unwrap();
        assert_eq!(execute(Action::Primary,&primary,&registry,&connect,|_|panic!()).await,Err(Error::BatchConflict));
        sqlx::query(update).bind(db.wid).bind(mapping).execute(&db.admin).await.unwrap();
        let mut passes=0;
        let interrupted=execute(Action::Primary,&primary,&registry,&connect,|r|{
            if r.sessions.is_some(){passes+=1;}
            passes<5
        }).await;
        assert_eq!(interrupted,Err(Error::Interrupted));
        assert_eq!(passes,5);
        assert!(!primary.batch_root.join(format!("verified-primary-{batch}.json")).exists());
        let unchanged:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.approvals a
          JOIN app.tool_calls c ON (a.wid,a.tool_call_id,a.argument_hash)=(c.wid,c.id,c.argument_hash)
          JOIN control.import_batch b ON b.wid=a.wid
          WHERE a.wid=$1 AND a.status='pending' AND c.status='awaiting_approval' AND a.consumed_at IS NULL
           AND c.authorization_snapshot_json=$2 AND b.batch_id=$3 AND b.state='loading')")
          .bind(db.wid).bind(SNAPSHOT).bind(batch).fetch_one(&db.admin).await.unwrap();
        assert!(unchanged);
        let counts="SELECT count(*) FILTER(WHERE disposition='resume'), count(*) FILTER(WHERE disposition='reissue'),
             count(*) FILTER(WHERE disposition='reconcile') FROM app.legacy_approval_proof
             WHERE (wid,batch_id,cut_id,cut_epoch)=($1,$2,$3,1)";
        assert_eq!(sqlx::query_as::<_,(i64,i64,i64)>(counts).bind(db.wid).bind(batch).bind(db.cut)
              .fetch_one(&db.admin).await.unwrap(),(128,1,1));
        let proof=execute(Action::Primary,&primary,&registry,&connect,|_|true).await.unwrap();
        assert_eq!(proof["sealed"],true);
        assert_eq!(execute(Action::Primary,&primary,&registry,&connect,|_|panic!()).await.unwrap(),proof);
        assert_eq!(sqlx::query_as::<_,(i64,i64,i64)>(counts).bind(db.wid).bind(batch).bind(db.cut)
              .fetch_one(&db.admin).await.unwrap(),(128,1,1));
        assert_eq!(original,contract::source_digest(&primary.paths(Action::Primary)).unwrap());
    }).await;
}

#[tokio::test]
async fn terminal_legacy_history_needs_no_issuer_or_new_grant() {
    controlled(|db, control, _| async move {
        let (edge, system) = scopes(&db).await;
        let dir = Folder::new();
        let [_, public, primary] =
            memory::snapshot_with(&dir.0, db.cut, db.wid, edge, system, (None, ""), |src| {
                old_call(src);
                src.execute_batch(
                    "UPDATE approvals SET status='cancelled';
               UPDATE tool_calls SET status='cancelled';
               UPDATE task_runs SET status='ended',ended_at=4;
               UPDATE tasks SET status='cancelled',ended_at=4;",
                )
                .unwrap();
            });
        let registry = Registry::production().unwrap();
        let connect = memory::Installed {
            admin: db.admin.clone(),
            control,
            oid: system.1,
        };
        db.admin
            .execute("UPDATE control.authority SET phase='IMPORTING',cut_epoch=1")
            .await
            .unwrap();
        execute(Action::Public, &public, &registry, &connect, |_| true)
            .await
            .unwrap();
        sqlx::query("UPDATE control.authority SET phase='RUST_ACTIVE' WHERE wid=$1")
            .bind(edge)
            .execute(&db.admin)
            .await
            .unwrap();
        let proof = execute(Action::Primary, &primary, &registry, &connect, |_| true)
            .await
            .unwrap();
        assert_eq!(proof["sealed"], true);
        assert_eq!(
            execute(Action::Primary, &primary, &registry, &connect, |_| panic!())
                .await
                .unwrap(),
            proof
        );
        let kept: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.approvals a
          JOIN app.tool_calls t ON (a.wid,a.tool_call_id)=(t.wid,t.id)
          WHERE a.wid=$1 AND a.status='cancelled' AND t.status='cancelled' AND a.consumed_at IS NULL
            AND a.decided_by_session_id IS NULL AND t.authorization_snapshot_json=$2)",
        )
        .bind(db.wid)
        .bind(SNAPSHOT)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(kept);
    })
    .await;
}
