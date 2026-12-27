use super::*;
use crate::postgres::{PgStore, fixture::Database};
use core_domain::{
    access::{Grant, GrantVerifier, Session, SignedEnvelope, Verification, WorkspaceContext},
    ports::{Authorize, Call},
};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
use organizer::{Access, MemorySource, Organized, Verdict};
use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

struct Actor(Uuid, Principal);
impl GrantVerifier for Actor {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
        Ok(req.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            self.1.clone(),
            Default::default(),
            1,
            matches!(self.1, Principal::User(_)).then_some(Session {
                id: "owner".into(),
                version: 1,
            }),
        ))
    }
}
pub(in crate::domains::memory) async fn context(
    wid: Uuid,
    principal: Principal,
) -> WorkspaceContext {
    let user = matches!(principal, Principal::User(_));
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: "POST /fixture".into(),
        session_id: user.then_some("owner".into()),
        session_version: user.then_some(1),
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "test".into(),
    })
    .unwrap();
    Actor(wid, principal)
        .check(
            SignedEnvelope {
                raw: &raw,
                signature: b"fixture",
            },
            "POST",
            RouteId("/fixture"),
            &call(),
        )
        .await
        .unwrap()
}
pub(in crate::domains::memory) const OWNER: &str = "local-owner";
pub(in crate::domains::memory) async fn setup(db: &Database) -> (PgStore, WorkspaceContext) {
    let ctx = context(db.wid, Principal::User(OWNER.into())).await;
    let store = db.store().await;
    let fence = ctx.claim(&store, &call()).await.unwrap();
    db.seed(&store, &ctx, &fence, &BASE.replace("fixture", OWNER))
        .await;
    db.seed(&store,&ctx,&fence,"UPDATE app.bots SET name='Muse' WHERE id='b';
        INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at) VALUES(app.current_wid(),'b','muse',repeat('e',64),1,1);
        UPDATE app.workspace_memory_settings SET organizer_bot_id='b',version=7;
        INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at) VALUES(app.current_wid(),'a',1,1)").await;
    (store, ctx)
}
pub(in crate::domains::memory) async fn writer(store: &PgStore, ctx: &WorkspaceContext) -> PgWrite {
    let fence = ctx.claim(store, &call()).await.unwrap();
    store.write(ctx, &fence).await.unwrap()
}

#[derive(Default)]
pub(in crate::domains::memory) struct Gate(pub AtomicU8);
impl Access for Gate {
    fn allowed<'a>(&'a self, _: &'a mut PgWrite, bot: &'a str) -> Reply<'a, bool> {
        assert_eq!(bot, "a");
        Box::pin(async move {
            match self.0.load(Ordering::SeqCst) {
                0 => Ok(true),
                1 => Ok(false),
                _ => Err(CoreError::Busy),
            }
        })
    }
}
struct Desk(AtomicU8);
impl Organizer<PgWrite> for Desk {
    fn allowed<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Reply<'a, bool> {
        Box::pin(async { Ok(true) })
    }
    fn enqueue<'a>(
        &'a self,
        _: &'a mut PgWrite,
        bot: &'a str,
        job: &'a Work,
    ) -> Reply<'a, OrganizerState> {
        assert_eq!(bot, "b");
        assert_eq!(job.bot, "a");
        assert_eq!(job.settings["version"], 7);
        let (instruction, content) = organizer::material(job).unwrap();
        assert!(instruction.contains("sources") && content.contains("周报"));
        Box::pin(async move {
            match self.0.load(Ordering::SeqCst) {
                5 => Ok(OrganizerState::TaskUndelivered),
                6 => Err(CoreError::NotFound),
                7 => Ok(OrganizerState::RequestDropped),
                _ => Ok(OrganizerState::Pending),
            }
        })
    }
    fn receipt<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        version: i64,
    ) -> Reply<'a, Option<OrganizerState>> {
        assert_eq!(version, 7);
        Box::pin(async move {
            match self.0.load(Ordering::SeqCst) {
                0 => Ok(None),
                1 => Ok(Some(OrganizerState::Pending)),
                2 => Err(CoreError::Busy),
                3 => Ok(Some(OrganizerState::TaskUndelivered)),
                _ => Ok(Some(OrganizerState::RequestDropped)),
            }
        })
    }
    fn cancel<'a>(&'a self, _: &'a mut PgWrite) -> Reply<'a, ()> {
        unreachable!()
    }
}
#[tokio::test]
async fn exact_source_policy_digest_and_forgetting_are_rechecked() {
    isolated(|db| async move {
        let (store, owner) = setup(&db).await;
        let ports = Organized {
            model: Arc::new(Inbox),
            queue: Arc::new(Desk(AtomicU8::new(0))),
        };
        let mut tx = writer(&store, &owner).await;
        assert!(tx.memory_schedule(OWNER, "a", &ports).await.unwrap());
        let row = tx.organizer_work("a").await.unwrap().unwrap();
        let key = string(&row, "id");
        tx.commit().await.unwrap();
        let gate = Arc::new(Gate::default());
        let source = MemorySource {
            access: gate.clone(),
        };
        let actor = context(db.wid, Principal::ExternalBot("b".into())).await;
        let mut tx = writer(&store, &actor).await;
        assert!(matches!(
            source.material(&mut tx, "a", key, 7).await,
            Err(CoreError::Forbidden)
        ));
        assert!(
            source
                .material(&mut tx, "b", key, 6)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            source
                .material(&mut tx, "b", "other", 7)
                .await
                .unwrap()
                .is_none()
        );
        let first = source
            .material(&mut tx, "b", key, 7)
            .await
            .unwrap()
            .unwrap();
        assert!(first.1.contains("周报"));
        assert!(matches!(
            tx.memory_complete(OWNER, key, &json!({"items":[]}), &ports)
                .await,
            Err(CoreError::Forbidden)
        ));
        assert!(matches!(
            source
                .apply(&mut tx, "b", key, 7, &json!({"failed":true}))
                .await
                .unwrap(),
            Verdict::Invalid(_)
        ));
        let invalid=json!({"items":[{"title":"周报","content":"未完成","sources":["msg"]},{"title":"周报","content":"来源错误","sources":["other"]}]});
        assert!(matches!(source.apply(&mut tx,"b",key,7,&invalid).await.unwrap(),Verdict::Invalid(_)));
        assert_eq!(work_count(&mut tx).await,1);
        let partial:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.assistant_memories WHERE content='未完成')")
            .fetch_one(tx.connection()).await.unwrap();
        assert!(!partial);
        gate.0.store(2, Ordering::SeqCst);
        assert!(matches!(
            source.material(&mut tx, "b", key, 7).await,
            Err(CoreError::Busy)
        ));
        gate.0.store(1, Ordering::SeqCst);
        assert!(
            source
                .material(&mut tx, "b", key, 7)
                .await
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            source
                .apply(&mut tx, "b", key, 7, &json!({"items":[]}))
                .await
                .unwrap(),
            Verdict::Dropped
        ));
        gate.0.store(0, Ordering::SeqCst);
        tx.commit().await.unwrap();
        let mut tx = writer(&store, &owner).await;
        tx.lock_workflow().await.unwrap();
        sqlx::query("UPDATE app.memory_work SET source_hash='changed'")
            .execute(tx.connection())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = writer(&store, &actor).await;
        assert!(
            source
                .material(&mut tx, "b", key, 7)
                .await
                .unwrap()
                .is_none()
        );
        tx.commit().await.unwrap();
        let mut tx = writer(&store, &owner).await;
        tx.lock_workflow().await.unwrap();
        sqlx::query("UPDATE app.memory_work SET source_hash=$1")
            .bind(string(&row, "source_hash"))
            .execute(tx.connection())
            .await
            .unwrap();
        tx.queue_forget(&JournalEntry {
            id: "forgot".into(),
            plan: ForgetPlan {
                messages: vec!["msg".into()],
                ..Default::default()
            },
        },None,Some(&crate::domains::memory::tests::FixtureCleanup))
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let mut tx = writer(&store, &actor).await;
        assert!(
            source
                .material(&mut tx, "b", key, 7)
                .await
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            source
                .apply(&mut tx, "b", key, 7, &json!({"items":[]}))
                .await
                .unwrap(),
            Verdict::Dropped
        ));
    })
    .await
}

#[tokio::test]
async fn only_explicit_non_delivery_can_replace_an_attempt() {
    isolated(|db| async move {
        let (store, owner) = setup(&db).await;
        let desk = Arc::new(Desk(AtomicU8::new(6)));
        let ports = Organized {
            model: Arc::new(Inbox),
            queue: desk.clone(),
        };
        let mut tx = writer(&store, &owner).await;
        assert!(matches!(
            tx.memory_schedule(OWNER, "a", &ports).await,
            Err(CoreError::NotFound)
        ));
        desk.0.store(0, Ordering::SeqCst);
        assert!(tx.memory_schedule(OWNER, "a", &ports).await.unwrap());
        let row = tx.organizer_work("a").await.unwrap().unwrap();
        let key = string(&row, "id");
        assert!(
            !tx.memory_complete(OWNER, key, &json!({"failed":true}), &ports)
                .await
                .unwrap()
        );
        for state in 0..3 {
            desk.0.store(state, Ordering::SeqCst);
            let result = tx.memory_schedule(OWNER, "a", &ports).await;
            assert!(matches!(
                (state, result),
                (2, Err(CoreError::Busy)) | (0 | 1, Ok(false))
            ));
            assert_eq!(tx.organizer_work("a").await.unwrap().unwrap(), row);
        }
        desk.0.store(4, Ordering::SeqCst);
        assert!(!tx.memory_schedule(OWNER, "a", &ports).await.unwrap());
        assert_eq!(work_count(&mut tx).await, 0);
        assert!(!tx.memory_due(OWNER).await.unwrap().contains(&"a".into()));
        sqlx::query("UPDATE app.assistant_memory_settings SET next_attempt=0 WHERE bot_id='a'")
            .execute(tx.connection())
            .await
            .unwrap();
        desk.0.store(5, Ordering::SeqCst);
        assert!(tx.memory_schedule(OWNER, "a", &ports).await.unwrap());
        assert_eq!(work_count(&mut tx).await, 1);
        assert!(tx.organizer_work("a").await.unwrap().is_none());
        tx.commit().await.unwrap();
    })
    .await
}
async fn work_count(tx: &mut PgWrite) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM app.memory_work")
        .fetch_one(tx.connection())
        .await
        .unwrap()
}

#[tokio::test]
async fn terminal_failure_does_not_authorize_newer_material() {
    isolated(|db| async move {
        let (store, owner) = setup(&db).await;
        let desk = Arc::new(Desk(AtomicU8::new(0)));
        let ports = Organized {
            model: Arc::new(Inbox),
            queue: desk.clone(),
        };
        let mut tx = writer(&store, &owner).await;
        assert!(tx.memory_schedule(OWNER, "a", &ports).await.unwrap());
        tx.commit().await.unwrap();
        let mut tx = writer(&store, &owner).await;
        tx.lock_workflow().await.unwrap();
        sqlx::query("UPDATE app.workspace_memory_settings SET version=version+1")
            .execute(tx.connection())
            .await
            .unwrap();
        desk.0.store(3, Ordering::SeqCst);
        assert!(!tx.memory_schedule(OWNER, "a", &ports).await.unwrap());
        assert_eq!(work_count(&mut tx).await, 0);
        let cursor: i64 = sqlx::query_scalar(
            "SELECT cursor_seq FROM app.assistant_memory_settings WHERE bot_id='a'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(cursor, 0);
        tx.commit().await.unwrap();
    })
    .await
}

#[tokio::test]
async fn deletion_and_episode_never_reach_the_external_queue_or_material() {
    isolated(|db|async move{
        let (store,owner)=setup(&db).await;
        let actor=context(db.wid,Principal::ExternalBot("b".into())).await;
        let ports=Organized{model:Arc::new(Inbox),queue:Arc::new(Desk(AtomicU8::new(0)))};
        let source=MemorySource{access:Arc::new(Gate::default())};
        for kind in ["message-deletion","episode"] {
            let mut tx=writer(&store,&owner).await;
            tx.lock_workflow().await.unwrap();
            if kind=="message-deletion" {
                tx.lock_workflow().await.unwrap();
        sqlx::query("INSERT INTO app.message_deletion_jobs(wid,id,bot_id,message_ids,created_at) VALUES(app.current_wid(),'removal','a',$1,1)").bind(json!(["msg"]).to_string()).execute(tx.connection()).await.unwrap();
        tx.memory_revoke_messages("a",&["msg".into()]).await.unwrap();
            }else{
                for sql in "DELETE FROM app.memory_work; DELETE FROM app.message_deletion_jobs;
                    DELETE FROM app.assistant_topic_evidence; DELETE FROM app.assistant_topics; DELETE FROM app.assistant_memories;
                    UPDATE app.assistant_memory_settings SET cursor_seq=1 WHERE bot_id='a';
                    INSERT INTO app.conversation_topic_marks(wid,conversation_id,input_seq,created_at) VALUES(app.current_wid(),'chat',1,1)".split(';'){
                    sqlx::query(sql).execute(tx.connection()).await.unwrap();
                }
            }
            assert!(tx.memory_schedule(OWNER,"a",&ports).await.unwrap());
            let (key,actual,target):(String,String,Option<String>)=sqlx::query_as(
                "SELECT id,kind,organizer FROM app.memory_work WHERE bot_id='a'")
                .fetch_one(tx.connection()).await.unwrap();
            assert_eq!(actual,kind);
            assert!(target.is_none());
            // A previous binary may have already addressed this row to Muse.
            sqlx::query("UPDATE app.memory_work SET organizer='b' WHERE id=$1")
                .bind(&key).execute(tx.connection()).await.unwrap();
            tx.commit().await.unwrap();
            let mut tx=writer(&store,&actor).await;
            assert!(source.material(&mut tx,"b",&key,7).await.unwrap().is_none());
            assert!(matches!(source.apply(&mut tx,"b",&key,7,&json!({"action":"retire"})).await.unwrap(),Verdict::Dropped));
            tx.commit().await.unwrap();
        }
    }).await;
}

#[test]
fn only_mapped_background_kinds_have_external_instructions() {
    for kind in [
        "retain",
        "topic",
        "topic-correction",
        "migrate",
        "classes-v1",
        "dedupe-v1",
        "message-deletion",
        "episode",
        "other",
    ] {
        let job = Work {
            id: "attempt".into(),
            bot: "a".into(),
            kind: kind.into(),
            organizer: Some("b".into()),
            settings: json!({}),
            input: json!([]),
        };
        let result = organizer::material(&job);
        if matches!(kind, "message-deletion" | "episode" | "other") {
            assert_eq!(result, Err(CoreError::Forbidden));
        } else {
            assert!(result.is_ok(), "{kind}");
        }
    }
}

#[tokio::test]
async fn inactive_or_forgotten_organizer_bypasses_the_queue_and_drop_yields() {
    isolated(|db| async move {
        let (store, owner) = setup(&db).await;
        let desk = Arc::new(Desk(AtomicU8::new(6)));
        let ports = Organized {
            model: Arc::new(Inbox),
            queue: desk.clone(),
        };
        for cause in ["blocked", "archived", "unlinked"] {
            let mut tx = writer(&store, &owner).await;
            tx.lock_workflow().await.unwrap();
            match cause {
                "blocked" => tx
                    .queue_forget(
                        &JournalEntry {
                            id: id(),
                            plan: ForgetPlan {
                                bots: vec!["b".into()],
                                ..Default::default()
                            },
                        },
                        None,
                        Some(&FixtureCleanup),
                    )
                    .await
                    .unwrap(),
                "archived" => {
                    sqlx::query("UPDATE app.bots SET status='archived' WHERE id='b'")
                        .execute(tx.connection())
                        .await
                        .unwrap();
                }
                _ => {
                    sqlx::query("DELETE FROM app.external_bots WHERE bot_id='b'")
                        .execute(tx.connection())
                        .await
                        .unwrap();
                }
            }
            assert!(tx.memory_schedule(OWNER, "a", &ports).await.unwrap());
            assert!(tx.organizer_work("a").await.unwrap().is_none());
            assert_eq!(work_count(&mut tx).await, 1);
            drop(tx);
        }
        let mut tx = writer(&store, &owner).await;
        assert!(
            tx.save_memory_settings_with_organizer(
                OWNER,
                &json!({"version":7,"enabled":true,"organizerBotId":"a"}),
                ports.organizer()
            )
            .await
            .is_err()
        );
        desk.0.store(7, Ordering::SeqCst);
        assert!(!tx.memory_schedule(OWNER, "a", &ports).await.unwrap());
        assert_eq!(work_count(&mut tx).await, 0);
        assert!(!tx.memory_due(OWNER).await.unwrap().contains(&"a".into()));
        assert!(!tx.memory_schedule(OWNER, "a", &ports).await.unwrap());
    })
    .await;
}
