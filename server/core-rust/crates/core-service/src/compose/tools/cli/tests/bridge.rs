use super::*;
use core_domain::domains::sync_push::now_ms;

pub(super) async fn reader(
    h: &Harness,
) -> (WorkspaceContext, Arc<crate::domains::devices::Gateway>) {
    let owner = cli_owner(h.job.wid()).await;
    let gateway = crate::domains::devices::tests::cli_reader_gateway(owner.clone());
    h.hub.bind(&gateway).unwrap();
    (owner, gateway)
}

async fn reads(h: &Harness, owner: &WorkspaceContext, id: &str, ticket: &str, allow: bool) {
    for proof in [Some(ticket), None] {
        let result = h.hub.image(owner, id, proof, false, &call()).await;
        if allow {
            assert_eq!(result.unwrap().1, b"\x89PNG\r\n\x1a\n");
        } else {
            assert!(matches!(result, Err(CoreError::NotFound)));
        }
    }
}

pub(super) async fn check_wire(h: &Harness, text: &str, allow: bool) {
    let (owner, _gateway) = reader(h).await;
    let (id, tail) = text
        .split_once("/api/cli-agents/images/")
        .unwrap()
        .1
        .split_once("?ticket=")
        .unwrap();
    reads(h, &owner, id, tail.split_once(')').unwrap().0, allow).await;
}

fn ticket(id: &str) -> String {
    crate::domains::attachments::oss::ImageTickets::new(&[7; 32])
        .unwrap()
        .issue(id, now_ms())
}

pub(super) async fn copies(h: &Harness) -> Vec<String> {
    sqlx::query_scalar("SELECT id FROM app.cli_bridge_images WHERE wid=$1 ORDER BY id")
        .bind(h.job.wid())
        .fetch_all(&h.db.admin)
        .await
        .unwrap()
}

pub(super) async fn setup(
    h: &Harness,
    resources: Arc<LocalImages>,
    text: &str,
    ids: &[&str],
) -> Operation {
    h.hub
        .bind_files(crate::domains::cli_sessions::Files::new(resources, &[7; 32]).unwrap())
        .unwrap();
    h.seed_bot("bot-a", "Alpha", "conv-a").await;
    h.seed_sessions(json!([{"engine":"pi","nativeId":"lead","cwd":"/demo","configDir":"","title":"Lead","state":"idle","lastActivityAt":500}]),HashMap::new()).await;
    let send=h.seed_task_and_call("bot-a","conv-a","task-a","owner-sess","media","cli.send",
        &json!({"action":"cli.send","key":"dev-1:pi:lead","text":text,"attachmentIds":ids,"title":"work"}),Some("owner")).await;
    let ct = h
        .registry
        .cli_services()
        .unwrap()
        .files
        .key
        .encrypt("iVBORw0KGgo=")
        .unwrap();
    for id in ids {
        h.seed(&format!("INSERT INTO app.chat_attachments(wid,id,bot_id,session_id,name,mime,size,created_at)
           VALUES(app.current_wid(),'{id}','bot-a','owner-sess','demo.png','image/png',8,1);
           INSERT INTO app.attachment_bytes(wid,id,ciphertext) VALUES(app.current_wid(),'{id}','{ct}');
           INSERT INTO app.transcript(wid,id,conversation_id,task_id,role,content,source_key,created_at)
           VALUES(app.current_wid(),'msg-{id}','conv-a','task-a','assistant','![demo](/api/attachments/{id})','image:{id}',1)")).await;
    }
    send
}

pub(super) async fn rejected(h: &Harness, owner: &WorkspaceContext, n: usize) -> Vec<String> {
    let ids = copies(h).await;
    assert_eq!(ids.len(), n);
    for id in &ids {
        reads(h, owner, id, &ticket(id), false).await;
    }
    h.seed("DO $$ BEGIN IF EXISTS(SELECT FROM app.cli_bridge_images WHERE phase<>'revoke')
        OR EXISTS(SELECT FROM app.cli_agent_images JOIN app.cli_bridge_images USING(wid,id))
        OR EXISTS(SELECT FROM app.outbox WHERE kind='cli.team' AND state IN ('ready','claimed','sending','unknown'))
        OR EXISTS(SELECT FROM app.bot_cli_dispatches WHERE status='running')
        OR NOT EXISTS(SELECT FROM app.cli_agent_outbox WHERE status='withdrawn' AND error_code='not_sent')
        OR NOT EXISTS(SELECT FROM app.attachment_bytes WHERE id='pic')
        THEN RAISE EXCEPTION 'bridge or claim was not released'; END IF; END $$").await;
    ids
}

#[tokio::test]
async fn partial_directory_registration_denies_both_reads_before_edge_recovers() {
    isolated(|db|async move {
        let wid:Uuid=sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        let workspace=db.other.clone();
        let h=Harness::with_store(db,workspace,wid).await;
        let (owner,_gateway)=reader(&h).await;
        let edge=h.db.edge_store().await;
        let auth=core_store::test_support::workspace(h.db.wid,1).0;
        let resources=Arc::new(LocalImages{edge:Some((edge.clone(),auth.clone())),fail_on:2,..Default::default()});
        resources.offline.store(true,Ordering::SeqCst);
        let op=setup(&h,resources.clone(),"test",&["pic","second"]).await;
        for _ in 0..2{
            assert!(matches!(h.registry.dispatch(&op,&call()).await.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed));
        }
        assert_eq!(resources.count.load(Ordering::SeqCst),2);
        assert!(h.sender.frames().is_empty());
        let ids=rejected(&h,&owner,2).await;
        for id in &ids{
            assert!(edge.read(&auth).await.unwrap().resource_route("cli_image",&hash(id)).await.is_ok());
        }
        resources.offline.store(false,Ordering::SeqCst);
        h.seed("UPDATE app.cli_bridge_images SET next_check=0 WHERE phase='revoke'").await;
        h.hub.retry_image_revocations(None).await.unwrap();
        for id in &ids {
            assert!(matches!(edge.read(&auth).await.unwrap().resource_route("cli_image",&hash(id)).await,Err(CoreError::Unauthorized)));
        }
    }).await;
}

#[tokio::test]
async fn restart_during_registration_releases_only_provably_unsent_claims() {
    isolated(|db|async move {
        let h=Harness::new(db).await;
        let (owner,_gateway)=reader(&h).await;
        let gate=Arc::new(Barrier::default());
        let images=Arc::new(LocalImages{gate:Some(gate.clone()),..Default::default()});
        let op=setup(&h,images,"test",&["pic"]).await;
        let ctx=call();
        tokio::select! {
            _=gate.wait()=>{},
            _=h.registry.dispatch(&op,&ctx)=>panic!("did not reach directory")
        }
        let ids=copies(&h).await;
        assert_eq!(ids.len(),1);
        reads(&h,&owner,&ids[0],&ticket(&ids[0]),false).await;
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE boot IS NOT NULL").execute(&h.db.admin).await.unwrap();
        let fresh=h.db.fresh_store().await;
        let next=h.job.claim(&fresh,&call()).await.unwrap();
        let mut tx=fresh.write(&h.job,&next).await.unwrap();
        tx.lock_workflow().await.unwrap();
        tx.recover_effects().await.unwrap();
        tx.cli_recover(true,&h.cipher).await.unwrap();
        tx.commit().await.unwrap();
        assert!(h.sender.frames().is_empty());
        h.db.seed(&fresh,&h.job,&next,"DO $$ BEGIN IF EXISTS(SELECT FROM app.cli_agent_images)
           OR NOT EXISTS(SELECT FROM app.cli_bridge_images WHERE phase='revoke')
           OR EXISTS(SELECT FROM app.outbox WHERE kind='cli.team' AND state IN ('ready','claimed','sending','unknown'))
           OR NOT EXISTS(SELECT FROM app.cli_agent_outbox WHERE status='withdrawn' AND error_code='not_sent')
           OR EXISTS(SELECT FROM app.bot_cli_dispatches WHERE status='running')
           THEN RAISE EXCEPTION 'incomplete recovery'; END IF; END $$").await;
    }).await;
}

#[tokio::test]
async fn writer_rejection_discards_the_new_copy_and_preserves_the_original() {
    isolated(|db|async move{
        let h=Harness::new(db).await;
        let (owner,_gateway)=reader(&h).await;
        let source=Uuid::new_v4().to_string();
        let text=format!("reuse ![existing](/api/cli-agents/images/{source})");
        let op=setup(&h,Arc::new(LocalImages::default()),&text,&["pic"]).await;
        let ct=h.cipher.encrypt("iVBORw0KGgo=").unwrap();
        h.seed(&format!("INSERT INTO app.cli_agent_images(wid,id,device_id,origin,mime,size,ciphertext,published,created_at)
             VALUES(app.current_wid(),'{source}','dev-1','https://media.invalid','image/png',8,'{ct}',1,1);
             INSERT INTO app.cli_history_images(wid,id,session_key,item_id,locator,file_id)
             VALUES(app.current_wid(),'ref','dev-1:pi:lead','item','loc','{source}');
             INSERT INTO app.inbox(wid,bot_id,owner_id) VALUES(app.current_wid(),'bot-a','local-owner');
             INSERT INTO app.message(wid,id,bot_id,owner_id,workspace_id,task_id,conversation_id,seq,role,kind,source_key,content,created_ms)
             VALUES(app.current_wid(),'orig','bot-a','local-owner','personal','task-a','conv-a',1,'user','message','agent-input:bot-a:new','{text}',1);
             UPDATE app.inbox SET next_seq=2 WHERE bot_id='bot-a'")).await;
        let gate=Arc::new(Barrier::default());
        h.sender.push(SendBehavior::BeforeRejection(gate.clone()));
        let c=call();
        let (result,())=tokio::join!(h.registry.dispatch(&op,&c),async {
            gate.wait().await;
            let ids=copies(&h).await;
            assert_eq!(ids.len(),1);
            reads(&h,&owner,&ids[0],&ticket(&ids[0]),false).await;
            h.seed("UPDATE app.cli_bridge_images SET next_check=0 WHERE phase='armed'").await;
            let fence=h.job.claim(&h.store,&call()).await.unwrap();
            let mut tx=h.store.write(&h.job,&fence).await.unwrap();
            tx.lock_workflow().await.unwrap();
            tx.cli_recover(false,&h.cipher).await.unwrap();
            tx.commit().await.unwrap();
            assert_eq!(copies(&h).await,ids);
            reads(&h,&owner,&ids[0],&ticket(&ids[0]),false).await;
            // The same attempt can be marked unknown before the original
            // writer returns its definitive rejection. Use the outbox API.
            use core_store::postgres::{Attempt,Outcome};
            use core_domain::access::EffectKey;
            let (raw,attempt_id,payload_ref):(String,Uuid,String)=sqlx::query_as(
                "SELECT effect_key,attempt_id,payload_ref FROM app.outbox WHERE wid=$1 AND kind='cli.team' AND state='sending'")
                .bind(h.job.wid()).fetch_one(&h.db.admin).await.unwrap();
            let attempt=Attempt{key:EffectKey::from_stored(&raw).unwrap(),attempt_id,kind:"cli.team".into(),payload_ref};
            let fence=h.job.claim(&h.store,&call()).await.unwrap();
            let mut tx=h.store.write(&h.job,&fence).await.unwrap();
            tx.lock_workflow().await.unwrap();
            tx.finish(&attempt,Outcome::Unknown).await.unwrap();
            tx.commit().await.unwrap();
            gate.resume.notify_one();
        });
        assert!(matches!(result.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed));
        let discarded=rejected(&h,&owner,1).await;
        let frames=h.sender.frames();
        let wire=frames[0].2["args"]["text"].as_str().unwrap();
        for id in [source.as_str(),discarded[0].as_str()]{
            let proof=wire.split_once(&format!("/{id}?ticket=")).unwrap().1.split_once(')').unwrap().0;
            reads(&h,&owner,id,proof,id==source).await;
        }
    }).await;
}

#[tokio::test]
async fn lost_membership_during_registration_never_opens_private_copy() {
    isolated(|db| async move {
        let h = Harness::new(db).await;
        let (owner, _gateway) = reader(&h).await;
        let gate = Arc::new(Barrier::default());
        let op = setup(
            &h,
            Arc::new(LocalImages {
                gate: Some(gate.clone()),
                ..Default::default()
            }),
            "test",
            &["pic"],
        )
        .await;
        let c = call();
        let (result, ()) = tokio::join!(h.registry.dispatch(&op, &c), async {
            gate.wait().await;
            h.seed("UPDATE app.memberships SET status='revoked' WHERE user_id='local-owner'")
                .await;
            gate.resume.notify_one();
        });
        assert!(matches!(result.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed));
        assert!(h.sender.frames().is_empty());
        rejected(&h, &owner, 1).await;
    })
    .await;
}

#[tokio::test]
async fn signed_image_registration_uses_verified_expiry_and_one_workspace_digest() {
    use crate::domains::cli_sessions::Resources;
    isolated(|db|async move{
        let wid:Uuid=sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1").bind(db.wid).fetch_one(&db.admin).await.unwrap();
        let workspace=db.other.clone();
        let h=Harness::with_store(db,workspace,wid).await;
        let edge=h.db.edge_store().await;
        let auth=core_store::test_support::workspace(h.db.wid,1).0;
        let resources=Arc::new(LocalImages{edge:Some((edge.clone(),auth.clone())),..Default::default()});
        h.hub.bind_files(crate::domains::cli_sessions::Files::new(resources.clone(),&[7;32]).unwrap()).unwrap();
        let id=Uuid::new_v4().to_string();
        let digest=hash(&id);
        let key=crate::domains::attachments::oss::ImageTickets::new(&[7;32]).unwrap();
        let issued=now_ms()-120000;
        let args=|ticket:&str|json!({"text":format!("![image](https://media.invalid/api/cli-agents/images/{id}?ticket={ticket})")});
        for invalid in [key.issue(&id,issued-3600000),key.issue("other",issued),"bad".into()]{
            assert!(matches!(h.hub.register_images(&args(&invalid)).await,Err(CoreError::Forbidden)));
        }
        assert_eq!(resources.count.load(Ordering::SeqCst),0);
        for delta in [0,30000,0]{
            h.hub.register_images(&args(&key.issue(&id,issued+delta))).await.unwrap();
        }
        let row=edge.read(&auth).await.unwrap().resource_route("cli_image",&digest).await.unwrap();
        assert_eq!(row.destination.wid,wid);
        assert!(row.principal==format!("cli_image:{digest}"));
        assert_eq!(row.version,issued+30000+3600000);
        let other=core_store::test_support::workspace(Uuid::new_v4(),1).0;
        assert!(resources.revoke_image(&other,digest.clone(),&call()).await.is_err());
        assert!(edge.read(&auth).await.unwrap().resource_route("cli_image",&digest).await.is_ok());
    }).await;
}

#[tokio::test]
async fn blocked_first_revoke_cannot_starve_the_four_other_images() {
    isolated(|db|async move{
        let wid:Uuid=sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        let workspace=db.other.clone();
        let h=Harness::with_store(db,workspace,wid).await;
        let edge=h.db.edge_store().await;
        let auth=core_store::test_support::workspace(h.db.wid,1).0;
        let resources=Arc::new(LocalImages{edge:Some((edge.clone(),auth.clone())),fail_on:5,stall_first:true,..Default::default()});
        let op=setup(&h,resources.clone(),"test",&["pic","two","three","four","five"]).await;
        assert!(matches!(h.registry.dispatch(&op,&call()).await.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed));
        assert!(h.sender.frames().is_empty());
        let attempts=resources.revocations.lock().unwrap().clone();
        assert_eq!(attempts.len(),5);
        let debt=copies(&h).await;
        assert_eq!(debt.len(),1);
        assert!(hash(&debt[0])==attempts[0]);
        for (i,digest) in attempts.iter().enumerate(){
            assert_eq!(edge.read(&auth).await.unwrap().resource_route("cli_image",digest).await.is_ok(),i==0);
        }
        let hub=Hub::new(h.store.clone(),h.job.clone(),h.cipher.clone(),Arc::new(DummyExt)).unwrap();
        assert!(matches!(hub.retry_image_revocations(None).await,Err(CoreError::MissingService)));
        h.seed("UPDATE app.cli_bridge_images SET next_check=0 WHERE phase='revoke'").await;
        hub.bind_files(crate::domains::cli_sessions::Files::new(resources.clone(),&[7;32]).unwrap()).unwrap();
        hub.retry_image_revocations(None).await.unwrap();
        assert!(copies(&h).await.is_empty());
        assert_eq!(resources.revocations.lock().unwrap().len(),6);
        assert!(matches!(edge.read(&auth).await.unwrap().resource_route("cli_image",&attempts[0]).await,Err(CoreError::Unauthorized)));
    }).await;
}

fn signed_url(frame: &Value) -> String {
    let wire = frame["args"]["text"].as_str().unwrap();
    wire.split_once("https://media.invalid")
        .unwrap()
        .1
        .split_once(')')
        .unwrap()
        .0
        .into()
}
async fn get_image(
    h: &Harness,
    url: &str,
    ctx: &WorkspaceContext,
    c: Call,
) -> axum::response::Response {
    use tower::ServiceExt;
    let request = axum::http::Request::builder()
        .method("GET")
        .uri(url)
        .header("accept", "application/vnd.nexbot.oss-download+json")
        .extension(ctx.clone())
        .extension(c)
        .body(axum::body::Body::empty())
        .unwrap();
    h.hub.test_image_router().oneshot(request).await.unwrap()
}

#[tokio::test]
async fn first_get_waits_for_flush_and_publication_without_an_open_transaction() {
    isolated(|db|async move{
        let h=Harness::new(db).await;
        let (owner,_gateway)=reader(&h).await;
        let op=setup(&h,Arc::new(LocalImages::default()),"immediate",&["pic"]).await;
        let gate=Arc::new(Barrier::default());
        let flushed=Arc::new(tokio::sync::Notify::new());
        h.sender.push(SendBehavior::DelayedFlush(gate.clone(),flushed.clone()));
        let registry=h.registry.clone();
        let producer=tokio::spawn(async move{registry.dispatch(&op,&call()).await});
        gate.wait().await;
        let frame=h.sender.frames()[0].2.clone();
        let url=signed_url(&frame);
        let mut bad=url.clone();
        bad.push('0');
        assert!(!get_image(&h,&bad,&owner,call()).await.status().is_success());
        let cancelled=call();
        let mut rejected=Box::pin(get_image(&h,&url,&owner,cancelled.clone()));
        assert!(futures_util::poll!(&mut rejected).is_pending());
        cancelled.cancel.cancel();
        assert!(!rejected.await.status().is_success());
        let fence=h.job.claim(&h.store,&call()).await.unwrap();
        let mut publication=h.store.write(&h.job,&fence).await.unwrap();
        publication.lock_workflow().await.unwrap();
        // The real handler is already polling the one GET when flush returns.
        let mut first=Box::pin(get_image(&h,&url,&owner,call()));
        assert!(futures_util::poll!(&mut first).is_pending());
        gate.resume.notify_one();
        flushed.notified().await;
        assert!(futures_util::poll!(&mut first).is_pending());
        publication.commit().await.unwrap();
        let response=first.await;
        assert_eq!(response.status(),axum::http::StatusCode::OK);
        assert_eq!(&axum::body::to_bytes(response.into_body(),16).await.unwrap()[..],b"\x89PNG\r\n\x1a\n");
        // Receipt follows the download, never the other way around.
        let mut tx=h.store.write(&h.job,&fence).await.unwrap();
        tx.cli_reply("dev-1",&json!({"opId":frame["opId"],"ok":true,"result":{"started":true,"turn":1,"delivery":"confirmed"}}),&h.cipher).await.unwrap();
        tx.commit().await.unwrap();
        h.hub.notify_receipts();
        assert!(matches!(producer.await.unwrap().unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Succeeded));
        assert_eq!(h.sender.frames().len(),1);
    }).await;
}

#[tokio::test]
async fn true_takeover_preserves_an_armed_copy_without_resending() {
    isolated(|db|async move{
        let h=Harness::new(db).await;
        let gate=Arc::new(Barrier::default());
        let op=setup(&h,Arc::new(LocalImages::default()),"restart",&["pic"]).await;
        h.sender.push(SendBehavior::DelayedFlush(gate.clone(),Arc::new(tokio::sync::Notify::new())));
        let ctx=call();
        tokio::select! {
            _=gate.wait()=>{},
            _=h.registry.dispatch(&op,&ctx)=>panic!("writer was not entered")
        }
        let frame=h.sender.frames()[0].2.clone();
        let url=signed_url(&frame);
        let ids=copies(&h).await;
        assert_eq!(ids.len(),1);
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE boot IS NOT NULL").execute(&h.db.admin).await.unwrap();
        let fresh=h.db.fresh_store().await;
        let next=h.job.claim(&fresh,&call()).await.unwrap();
        let mut tx=fresh.write(&h.job,&next).await.unwrap();
        tx.lock_workflow().await.unwrap();
        tx.recover_effects().await.unwrap();
        tx.cli_recover(true,&h.cipher).await.unwrap();
        tx.commit().await.unwrap();
        let hub=Hub::new(fresh.clone(),h.job.clone(),h.cipher.clone(),Arc::new(DummyExt)).unwrap();
        hub.bind_files(crate::domains::cli_sessions::Files::new(Arc::new(LocalImages::default()),&[7;32]).unwrap()).unwrap();
        let owner=cli_owner(h.job.wid()).await;
        let (_,proof)=url.split_once("?ticket=").unwrap();
        assert!(hub.image(&owner,&ids[0],Some(proof),false,&call()).await.is_ok());
        assert_eq!(h.sender.frames().len(),1);
        h.db.seed(&fresh,&h.job,&next,"DO $$ BEGIN IF EXISTS(SELECT FROM app.cli_bridge_images)
          OR NOT EXISTS(SELECT FROM app.outbox WHERE kind='cli.team' AND state='unknown')
          OR NOT EXISTS(SELECT FROM app.cli_agent_ops WHERE status='unknown')
          THEN RAISE EXCEPTION 'unknown changed to unsent'; END IF; END $$").await;
    }).await;
}
