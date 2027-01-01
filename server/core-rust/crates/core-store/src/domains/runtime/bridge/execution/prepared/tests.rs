use super::*;
use crate::{
    Store,
    postgres::fixture::{Database, call, isolated},
    test_support::workspace,
};
use core_domain::{
    access::{Grant, GrantVerifier, SignedEnvelope, Verification, WorkspaceContext},
    ports::{Authorize, Call},
};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};

struct FixtureJob(Uuid);
impl GrantVerifier for FixtureJob {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
        Ok(req.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            Principal::Job("prompt-fixture".into()),
            Default::default(),
            1,
            None,
        ))
    }
}
async fn job(wid: Uuid) -> WorkspaceContext {
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: "POST /fixture".into(),
        session_id: None,
        session_version: None,
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "test".into(),
    })
    .unwrap();
    FixtureJob(wid)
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

const SEED: &str = r#"
INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
INSERT INTO app.bots(wid,id,owner_user_id,status) SELECT app.current_wid(),k,'local-owner','active'
 FROM unnest(ARRAY['a','b']) k;
INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,approval_mode)
 SELECT wid,id,'personal',owner_user_id,'{"inheritDefaults":true}','ask' FROM app.bots;
INSERT INTO app.bot_public_profiles(wid,bot_id,workspace_id,owner_user_id)
 SELECT wid,id,'personal',owner_user_id FROM app.bots;
INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id)
 SELECT wid,'chat-'||id,id,owner_user_id,'open','personal' FROM app.bots;
INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,workspace_id)
 VALUES(app.current_wid(),'task','a','local-owner','chat-a','queued',100,101,'personal');
INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key)
 VALUES(app.current_wid(),'task','a','owner','synthetic');
INSERT INTO app.workspace_memory_settings(wid,id,enabled) VALUES(app.current_wid(),1,1);
INSERT INTO app.assistant_memory_settings(wid,bot_id,updated_at) VALUES(app.current_wid(),'a',0);
INSERT INTO app.assistant_core_memory VALUES
 (app.current_wid(),'bot','a','{"about":["fixture-private"],"topics":[]}',1,1);
"#;

async fn hit(tx: &mut PgWrite, vault: &VaultKey) -> Option<Hit> {
    let scope = context::Audience::resolve(tx, "chat-a", "a", Some("task"))
        .await
        .unwrap();
    let (epoch, masks) = tx.vault_mask_snapshot(vault).await.unwrap();
    current(tx, "chat-a", "a", &scope, epoch, &masks)
        .await
        .unwrap()
}

#[tokio::test]
async fn claim_and_permits_share_only_stable_fragments() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let job = job(db.wid).await;
        let vault = VaultKey::from_root(&[7; 32], None).unwrap();
        store
            .read(&job)
            .await
            .unwrap()
            .prepare_task_prompt("chat-a", "a", "task", 1, &vault)
            .await
            .unwrap();
        {
            let mut tx = store.write(&job, &fence).await.unwrap();
            let initial = hit(&mut tx, &vault).await.unwrap();
            assert!(initial.memory.unwrap().contains("fixture-private"));
            let (peers, status) = context::directory(
                tx.bot_directory(true).await.unwrap(),
                "a",
                &Masks::default(),
            );
            assert_eq!((initial.peers, initial.status), (peers, status));
        }
        const START:&str="UPDATE app.tasks SET status='running',run_generation=1,version=version+1;
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,workspace_id)
              VALUES(app.current_wid(),'other','b','local-owner','chat-b','queued',100,101,'personal')";
        db.seed(&store, &ctx, &fence, START).await;
        {
            let mut tx = store.write(&job, &fence).await.unwrap();
            let next = hit(&mut tx, &vault).await.unwrap();
            assert_eq!(next.status["peers"][0]["availability"], "busy");
            assert!(hit(&mut tx, &vault).await.is_some());
            let replacement = VaultKey::from_root(&[8; 32], None).unwrap();
            assert!(hit(&mut tx, &replacement).await.is_none());
        }
        // Each change is made after a fresh read. A same-version edit
        // must invalidate just like a withdrawal or policy revocation.
        for change in [
            "INSERT INTO app.vault_mask_epochs AS e(wid,epoch) VALUES(app.current_wid(),1)
             ON CONFLICT (wid) DO UPDATE SET epoch=e.epoch+1,changed_by=excluded.changed_by",
            "UPDATE app.assistant_core_memory SET content='{}'",
            "UPDATE app.bot_policies SET policy_json='{}' WHERE bot_id='a'",
            "UPDATE app.bots SET version=version+1 WHERE id='b'",
            "INSERT INTO app.memory_pending_targets(wid,kind,target_id,rule_id) VALUES(app.current_wid(),'bots','a','pending')",
            "UPDATE app.agent_task_links SET origin='routine' WHERE task_id='task'",
            "UPDATE app.tasks SET status='cancelled',ended_at=101 WHERE id='task'",
        ] {
            assert!(PromptCache::needs_refresh());
            store
                .read(&job)
                .await
                .unwrap()
                .prepare_task_prompt("chat-a", "a", "task", 1, &vault)
                .await
                .unwrap();
            assert!(
                hit(&mut store.write(&job, &fence).await.unwrap(), &vault)
                    .await
                    .is_some()
            );
            db.seed(&store, &ctx, &fence, change).await;
            assert!(
                hit(&mut store.write(&job, &fence).await.unwrap(), &vault)
                    .await
                    .is_none()
            );
        }
    }
    isolated(|db| PromptCache::scope(scenario(db))).await;
    assert!(!PromptCache::needs_refresh());
}

#[tokio::test]
async fn referenced_memory_is_never_reused_and_generation_is_fenced() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        db.seed(&store,&ctx,&fence,r#"UPDATE app.assistant_core_memory SET content='{"topics":[{"ref":"memory:fixture"}]}'"#).await;
        let job = job(db.wid).await;
        let vault = VaultKey::from_root(&[7; 32], None).unwrap();
        PromptCache::scope(async {
            store
                .read(&job)
                .await
                .unwrap()
                .prepare_task_prompt("chat-a", "a", "task", 1, &vault)
                .await
                .unwrap();
            let mut tx = store.write(&job, &fence).await.unwrap();
            assert!(hit(&mut tx, &vault).await.unwrap().memory.is_none());
            drop(tx);
            db.seed(
                &store,
                &ctx,
                &fence,
                "UPDATE app.tasks SET run_generation=2 WHERE id='task'",
            )
            .await;
            assert!(
                hit(&mut store.write(&job, &fence).await.unwrap(), &vault)
                    .await
                    .is_none()
            );
        })
        .await;
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn private_task_recall_is_reused_without_storing_or_reviving_text() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        db.seed(&store,&ctx,&fence,r#"
            INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq) VALUES(app.current_wid(),'a','local-owner',2)
              ON CONFLICT DO NOTHING;
            INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,content,source_key,task_id,created_ms,conversation_id)
              VALUES(app.current_wid(),'in','a','local-owner',1,'user','message','Which cache?','agent-input:a:query','task',100,'chat-a');
            INSERT INTO app.workspace_memories(wid,id,workspace_id,owner_user_id,scope,kind,title,content,content_hash,created_at,updated_at)
              VALUES(app.current_wid(),'hint','personal','local-owner','workspace','fact','Cache rules','not-for-prompt',encode(sha256(convert_to('not-for-prompt','UTF8')),'hex'),100,100);
        "#).await;
        let job = job(db.wid).await;
        let vault = VaultKey::from_root(&[7; 32], None).unwrap();
        for attempt in 0..2 {
            PromptCache::scope(async {
                let mut read = store.read(&job).await.unwrap();
                read.prepare_task_prompt("chat-a", "a", "task", 1, &vault)
                    .await
                    .unwrap();
                // A failed or oversized prompt projection still permits
                // independent private retrieval.
                if attempt == 0 {
                    PromptCache::disable();
                }
                let q = read
                    .prepare_task_recall("chat-a", "a", "task", 1, &vault)
                    .await
                    .unwrap();
                drop(read);
                if attempt == 0 {
                    let (bot, text, key) = q.unwrap();
                    assert_eq!((bot.as_str(), text.as_str()), ("a", "Which cache?"));
                    assert_eq!(key.len(), 64);
                    PromptCache::ranked_references(vec!["note:hint".into()]);
                } else {
                    assert!(q.is_none())
                }
                let mut tx = store.write(&job, &fence).await.unwrap();
                let scope = context::Audience::resolve(&mut tx, "chat-a", "a", Some("task"))
                    .await
                    .unwrap();
                let (epoch, masks) = tx.vault_mask_snapshot(&vault).await.unwrap();
                let mut prompt = String::new();
                recall::append(
                    &mut tx,
                    &scope,
                    "a",
                    epoch,
                    &masks,
                    Some(b"fixture"),
                    &mut prompt,
                )
                .await
                .unwrap();
                assert!(prompt.contains("Cache rules [memory:hint]"));
                let cache = recall::cached_block_for_test().unwrap();
                let mut reused = String::new();
                recall::append(
                    &mut tx,
                    &scope,
                    "a",
                    epoch,
                    &masks,
                    Some(b"fixture"),
                    &mut reused,
                )
                .await
                .unwrap();
                assert_eq!(reused, prompt);
                assert_eq!(cache, recall::cached_block_for_test().unwrap());
                assert!(!prompt.contains("not-for-prompt"));
                let row: (String, String, i64) = sqlx::query_as(
                    "SELECT status,block,tokens FROM app.task_recall WHERE task_id='task'",
                )
                .fetch_one(tx.connection())
                .await
                .unwrap();
                assert_eq!((&*row.0, &*row.1), ("recalled", ""));
                assert!(row.2 > 0);
                tx.commit().await.unwrap();
                if attempt == 1 {
                    db.seed(
                        &store,
                        &ctx,
                        &fence,
                        "UPDATE app.workspace_memories SET status='deleted' WHERE id='hint'",
                    )
                    .await;
                    let mut tx = store.write(&job, &fence).await.unwrap();
                    let mut stale = String::new();
                    recall::append(
                        &mut tx,
                        &scope,
                        "a",
                        epoch,
                        &masks,
                        Some(b"fixture"),
                        &mut stale,
                    )
                    .await
                    .unwrap();
                    assert!(stale.is_empty());
                }
            })
            .await;
        }
    }
    isolated(scenario).await;
}
