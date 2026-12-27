use super::*;
use crate::{
    Store, WriteTx,
    postgres::{
        PgRead,
        fixture::{Database, call, isolated},
    },
    test_support::workspace,
};
use core_domain::domains::library::work::{Answer, Flight, Organizer, Request};
use std::time::Duration;

struct Fixture {
    source: OrganizerTurns,
}
impl Organizer<PgWrite> for Fixture {
    fn turns<'a>(&'a self, tx: &'a mut PgWrite, c: &'a Cursor) -> Reply<'a, Option<Batch>> {
        self.source.turns(tx, c)
    }
    fn read_turns<'a>(&'a self, tx: &'a mut PgRead, c: &'a Cursor) -> Reply<'a, Option<Batch>> {
        self.source.read_turns(tx, c)
    }
    fn organized(&self, _: &str) -> bool {
        unreachable!()
    }
    fn window(&self, _: &str) -> usize {
        unreachable!()
    }
    fn inbox<'a>(&'a self, _: &'a mut PgWrite, _: Request<'a>) -> Reply<'a, Answer> {
        unreachable!()
    }
    fn receipt<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: bool) -> Reply<'a, Answer> {
        unreachable!()
    }
    fn model<'a>(&'a self, _: &'a mut PgWrite, _: Request<'a>) -> Reply<'a, Answer> {
        unreachable!()
    }
    fn folders<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: i64,
    ) -> Reply<'a, Vec<(String, String)>> {
        unreachable!()
    }
}

fn cursor() -> Cursor {
    Cursor {
        key: "src".into(),
        covered: Default::default(),
        retry: Default::default(),
        limit: 99,
        ..Default::default()
    }
}

async fn fixture(tx: &mut PgWrite, n: usize) -> Fixture {
    let cipher = WorkspaceCipher::from_root(&[48; 32], None).unwrap();
    tx.lock_workflow().await.unwrap();
    sqlx::query("INSERT INTO app.sync_head(wid) VALUES(app.current_wid())")
        .execute(tx.connection())
        .await
        .unwrap();
    sqlx::query("INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,repo_root,state,last_activity_at,first_seen_at,updated_at)
      VALUES(app.current_wid(),'d:pi:sample','d','pi','sample','','/work/demo/src','/work/demo','idle',1,1,1)")
        .execute(tx.connection()).await.unwrap();
    let digest = cipher
        .encrypt_json(&json!({"prompt":"ledger must never escape"}))
        .unwrap();
    for i in 1..=n {
        let id = format!("t:{i:02}");
        sqlx::query("INSERT INTO app.cli_agent_turns(wid,session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at)
            VALUES(app.current_wid(),'d:pi:sample',$1,1,42,'end',$2,42)")
            .bind(&id).bind(&digest).execute(tx.connection()).await.unwrap();
        for (seq,item) in [
            json!({"kind":"user","text":"[NexAgent team] From lead"}),
            json!({"kind":"user","text":"<nexbot-memory-context>private</nexbot-memory-context> 用户决定"}),
            json!({"kind":"user","text":"queued","queued":true}),
            json!({"kind":"tool","text":"internal"}),
            json!({"kind":"assistant","text":"answer","replyPhase":"final"}),
            json!({"kind":"assistant","text":"commentary","replyPhase":"commentary"}),
        ].iter().enumerate(){
            let turn=if seq<=2 {format!("{id}:started")} else {id.clone()};
            sqlx::query("INSERT INTO app.cli_agent_conversation(wid,session_key,item_id,turn_id,ts,seq,epoch,body)
              VALUES(app.current_wid(),'d:pi:sample',$1,$2,2,$3,1,$4)")
                .bind(format!("{id}/{seq}")).bind(turn).bind(seq as i64)
                .bind(cipher.encrypt_json(item).unwrap()).execute(tx.connection()).await.unwrap();
        }
    }
    Fixture {
        source: OrganizerTurns::new(cipher),
    }
}

#[tokio::test]
async fn read_turns_matches_writer_without_waiting_for_workflow_or_source_locks() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let owner = fixture(&mut tx, 14).await;
        tx.commit().await.unwrap();

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        sqlx::query("SELECT 1 FROM app.cli_agent_sessions s JOIN app.cli_agent_turns t ON t.wid=s.wid AND t.session_key=s.key
            JOIN app.cli_agent_conversation c ON c.wid=s.wid AND c.session_key=s.key WHERE s.wid=app.current_wid() FOR UPDATE")
            .fetch_all(tx.connection()).await.unwrap();
        let mut read: PgRead = store.read(&ctx).await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, String>("SHOW transaction_read_only")
                .fetch_one(read.connection())
                .await
                .unwrap(),
            "on"
        );
        for (c, len) in [
            (cursor(), 12),
            (
                Cursor {
                    covered: (42, "t:03".into()),
                    retry: (42, "t:06".into()),
                    ..cursor()
                },
                3,
            ),
            (
                Cursor {
                    limit: 1,
                    ..cursor()
                },
                1,
            ),
            (
                Cursor {
                    limit: 0,
                    ..cursor()
                },
                0,
            ),
            (
                Cursor {
                    key: "other".into(),
                    ..cursor()
                },
                0,
            ),
            (
                Cursor {
                    covered: (42, "t:14".into()),
                    ..cursor()
                },
                0,
            ),
        ] {
            let pass = owner
                .source
                .prepare(store.read(&ctx).await.unwrap(), &c)
                .await
                .unwrap();
            let expected = pass.scope(owner.turns(&mut tx, &c)).await.unwrap();
            let actual = tokio::time::timeout(
                Duration::from_secs(1),
                pass.scope(owner.read_turns(&mut read, &c)),
            )
            .await
            .expect("reader blocked")
            .unwrap();
            assert_eq!(
                actual.as_ref().map(|b| (&b.project, &b.turns)),
                expected.as_ref().map(|b| (&b.project, &b.turns))
            );
            if let Some(b) = actual.as_ref() {
                b.end(&c).unwrap();
            }
            assert_eq!(actual.as_ref().map_or(0, |b| b.turns.len()), len);
            if let Some(batch) = actual {
                assert_eq!(batch.project, "demo");
                let start = if len == 3 { 4 } else { 1 };
                for (n, item) in batch.turns.iter().enumerate() {
                    let id = format!("t:{:02}", n + start);
                    assert_eq!(
                        item,
                        &json!({"turnId":id,"at":42,"ref":format!("cli:d:pi:sample:{id}"),
                      "speaker":"user","digestOnly":false,"prompt":"用户决定","reply":"answer"})
                    );
                }
            }
        }
        tx.commit().await.unwrap();
    }
    isolated(run).await
}

async fn revoked(sql: &'static str) {
    isolated(move |db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let owner = fixture(&mut tx, 1).await;
        tx.commit().await.unwrap();
        let c = cursor();
        assert!(
            TurnPass::read(|| async { owner.read_turns(&mut store.read(&ctx).await?, &c).await })
                .await
                .unwrap()
                .is_some()
        );
        db.seed(&store, &ctx, &fence, sql).await;
        let pass = owner
            .source
            .prepare(store.read(&ctx).await.unwrap(), &c)
            .await
            .unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        assert!(
            pass.scope(owner.read_turns(&mut read, &c))
                .await
                .unwrap()
                .is_none_or(|b| b.turns.is_empty() && b.scanned.is_some())
        );
        let mut write = store.write(&ctx, &fence).await.unwrap();
        assert!(
            pass.scope(owner.turns(&mut write, &c))
                .await
                .unwrap()
                .is_none_or(|b| b.turns.is_empty() && b.scanned.is_some())
        );
    })
    .await
}

#[tokio::test]
async fn deleted_session_cannot_supply_turns() {
    revoked("DELETE FROM app.cli_agent_sessions WHERE wid=app.current_wid()").await
}

#[tokio::test]
async fn forgotten_prompt_never_falls_back_to_digest_or_assistant() {
    revoked("DELETE FROM app.cli_agent_conversation WHERE wid=app.current_wid() AND turn_id='t:01:started'").await
}

#[tokio::test]
async fn new_generation_cannot_read_retained_transcript() {
    revoked("UPDATE app.cli_agent_sessions SET conversation_generation=gen_random_uuid() WHERE wid=app.current_wid()").await
}

#[tokio::test]
async fn hidden_session_is_excluded() {
    revoked("UPDATE app.cli_agent_sessions SET hidden=1 WHERE wid=app.current_wid()").await
}

#[tokio::test]
async fn group_session_is_excluded() {
    revoked("INSERT INTO app.group_cli_sessions VALUES(app.current_wid(),'d:pi:sample','g')").await
}

#[tokio::test]
async fn late_team_start_is_excluded_before_the_worker_has_a_session_key() {
    revoked("INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
        VALUES(app.current_wid(),'op','d','d:pi:sample','start','{}','succeeded','team:run:worker',1)").await
}

#[test]
fn forgotten_and_quoted_content_stays_out_of_material() {
    let source = OrganizerTurns::new(WorkspaceCipher::from_root(&[89; 32], None).unwrap());
    let seal = |v: Value| source.cipher.encrypt_json(&v).unwrap();
    let ledger = seal(json!({}));
    let question = seal(json!({"kind":"user","text":"决定"}));
    for value in [
        json!({"kind":"user","text":"[已遗忘]"}),
        json!({"kind":"user","text":"内容","forgotten":true}),
        json!({"kind":"user","text":"<!-- reply -->\n> 原答复"}),
        json!({"kind":"user","text":"看看 @[Quote: earlier]"}),
        json!({"kind":"user","text":"[来自自动监督，不是用户本人]\n继续"}),
        json!({"kind":"user","text":format!("{}ticket=test","x".repeat(3200))}),
    ] {
        assert!(
            source
                .exchange(&ledger, vec![seal(value)])
                .unwrap()
                .is_none()
        );
    }
    assert!(
        source
            .exchange(&seal(json!({"forgotten":true})), vec![question.clone()])
            .unwrap()
            .is_none()
    );
    let reply = seal(json!({"kind":"assistant","text":"ticket=test","replyPhase":"final"}));
    assert_eq!(
        source.exchange(&ledger, vec![question, reply]).unwrap(),
        Some(("决定".into(), String::new()))
    );
}

#[tokio::test]
async fn bound_turn_ignores_other_domains_but_refetches_changed_cli_sources() {
    isolated(|db|async move{
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let owner = fixture(&mut tx, 1).await;
        let mut flight = Flight {
            turn_ids: vec!["t:01".into()],
            turn_refs: vec!["cli:d:pi:sample:t:01".into()],
            ..Default::default()
        };
        tx.library_bind_input(&mut flight, "bot", String::new(), vec!["document:note".into(),"book:doc".into()])
            .await.unwrap();
        let binding=flight.binding.clone().unwrap();
        let c = Cursor {flight: Some(flight), ..cursor()};
        tx.commit().await.unwrap();
        db.seed(&store, &ctx, &fence,"UPDATE app.sync_head SET privacy_epoch=privacy_epoch+1 WHERE wid=app.current_wid();
            INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
            VALUES(app.current_wid(),'doc','w','local-owner','doc','Library','','workspace','active',1,1,1,'demo')").await;
        let versions=store.read(&ctx).await.unwrap().library_dependency_versions(&binding.keys).await.unwrap();
        assert_ne!(binding.versions,dependency_stamp(&binding.keys,&versions));
        let pass=owner.source.prepare(store.read(&ctx).await.unwrap(),&c).await.unwrap();
        let mut read=store.read(&ctx).await.unwrap();
        assert!(pass.scope(owner.read_turns(&mut read,&c)).await.unwrap().is_some());
        drop(read);
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        assert!(pass.scope(owner.turns(&mut tx,&c)).await.unwrap().is_some());
        tx.commit().await.unwrap();
        db.seed(&store, &ctx, &fence,"UPDATE app.cli_agent_sessions SET conversation_generation=gen_random_uuid() WHERE wid=app.current_wid();
             UPDATE app.cli_agent_conversation c SET generation=s.conversation_generation FROM app.cli_agent_sessions s
              WHERE c.wid=app.current_wid() AND c.wid=s.wid AND c.session_key=s.key").await;
        let mut read=store.read(&ctx).await.unwrap();
        assert!(matches!(pass.scope(owner.read_turns(&mut read,&c)).await,Err(e) if e==changed()));
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        assert!(matches!(pass.scope(owner.turns(&mut tx,&c)).await,Err(e) if e==changed()));
    }).await;
}

#[tokio::test]
async fn a_shared_folder_stops_at_the_first_different_repository_and_follows_aliases() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let owner = fixture(&mut tx, 3).await;
        tx.commit().await.unwrap();
        db.seed(&store, &ctx, &fence, "INSERT INTO app.matter_aliases(wid,project_key,target) VALUES(app.current_wid(),'demo','canonical');
            INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,repo_root,state,last_activity_at,first_seen_at,updated_at)
            VALUES(app.current_wid(),'d:pi:other','d','pi','other','','/work/second/src','/work/second','idle',1,1,1);
            UPDATE app.cli_agent_turns SET session_key='d:pi:other' WHERE wid=app.current_wid() AND turn_id='t:02';
            UPDATE app.cli_agent_conversation SET session_key='d:pi:other' WHERE wid=app.current_wid() AND turn_id IN ('t:02','t:02:started')").await;
        let mut c = cursor();
        let mut read = store.read(&ctx).await.unwrap();
        for project in ["canonical", "second", "canonical"] {
            let pass = owner
                .source
                .prepare(store.read(&ctx).await.unwrap(), &c)
                .await
                .unwrap();
            let batch = pass
                .scope(owner.read_turns(&mut read, &c))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(batch.project, project);
            assert_eq!(batch.turns.len(), 1);
            c.covered = batch.end(&c).unwrap();
        }
        assert!(owner.read_turns(&mut read, &c).await.unwrap().is_none());
    }
    isolated(run).await
}

#[tokio::test]
async fn two_thousand_sessions_and_twenty_thousand_items_keep_both_ends_in_budget() {
    isolated(|db| async move {
        let store=db.store().await;
        let (ctx,_) = workspace(db.wid,1);
        let fence=ctx.claim(&store,&call()).await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let owner=fixture(&mut tx,1).await;
        tx.commit().await.unwrap();
        let seal=|v:Value| owner.source.cipher.encrypt_json(&v).unwrap();
        let body=seal(json!({"kind":"tool","text":"x".repeat(512)}));
        let digest=seal(json!({}));
        for start in (1..=1999).step_by(100) {
            let end=(start+99).min(1999);
            db.seed(&store,&ctx,&fence,&format!("
              INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,repo_root,state,last_activity_at,first_seen_at,updated_at)
              SELECT app.current_wid(),'s'||i,'d','pi','n'||i,'','/work/sample/other','/work/sample','idle',1,1,1 FROM generate_series({start},{end}) i;
              INSERT INTO app.cli_agent_turns(wid,session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at)
              SELECT app.current_wid(),'s'||i,'a'||i,1,2,'end','{digest}',2 FROM generate_series({start},{end}) i;
              INSERT INTO app.cli_agent_conversation(wid,session_key,item_id,turn_id,ts,seq,epoch,body)
              SELECT app.current_wid(),'s'||i,'id','a'||i,2,1,1,'{body}' FROM generate_series({start},{end}) i;")).await;
            store.renew_current().await.unwrap();
        }
        let reply=seal(json!({"kind":"assistant","text":"last reply","replyPhase":"final"}));
        for start in (7..=20000).step_by(250) {
            let end=(start+249).min(20000);
            db.seed(&store,&ctx,&fence,&format!("
              INSERT INTO app.cli_agent_conversation(wid,session_key,item_id,turn_id,ts,seq,epoch,body)
              SELECT app.current_wid(),'d:pi:sample','item'||i,'t:01',2,i,1,
                  CASE WHEN i=20000 THEN '{reply}' ELSE '{body}' END FROM generate_series({start},{end}) i")).await;
            if start%1000==7 { store.renew_current().await.unwrap(); }
        }
        for table in ["cli_agent_conversation","cli_agent_sessions","cli_agent_turns"] {
            sqlx::query(&format!("ANALYZE app.{table}")).execute(&db.admin).await.unwrap();
        }
        let c=cursor();
        let began=std::time::Instant::now();
        let pass=owner.source.prepare(store.read(&ctx).await.unwrap(),&c).await.unwrap();
        let elapsed=began.elapsed();
        let began=std::time::Instant::now();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let batch=pass.scope(owner.turns(&mut tx,&c)).await.unwrap().unwrap();
        tx.commit().await.unwrap();
        let confirm=began.elapsed();
        eprintln!("D25 2000 sessions 20000 items read+decode={elapsed:?} write+commit={confirm:?}");
        assert!(elapsed+confirm<Duration::from_secs(1));
        assert_eq!(batch.turns.len(),1);
        assert_eq!(batch.turns[0]["prompt"],"用户决定");
        assert_eq!(batch.turns[0]["reply"],"last reply");
    }).await
}
