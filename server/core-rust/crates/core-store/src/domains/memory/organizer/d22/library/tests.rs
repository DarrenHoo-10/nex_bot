use super::*;
use crate::{
    Store, WriteTx,
    domains::memory::tests::{
        FixtureCleanup,
        organizer_flow::{context, setup, writer},
    },
    postgres::fixture::isolated,
};
use core_domain::{
    access::WorkspaceContext,
    domains::library::work::{Flight, PageRef},
};
use std::sync::atomic::{AtomicBool, Ordering};

struct Gate;
impl LibraryGate for Gate {
    fn verify(&self, _: &WorkspaceContext) -> Result<LibraryGrant> {
        Ok(LibraryGrant {
            owner: OWNER.into(),
            finance: false,
            public_group: false,
        })
    }
}

#[derive(Clone)]
struct Probe {
    reader: Arc<dyn lib::Sources<PgRead>>,
    writer: Arc<dyn lib::MemoryWrite<PgWrite>>,
}
fn payload() -> Material {
    Material {
        instruction: "chapter".into(),
        content: "secret body".into(),
    }
}
impl Sources<PgWrite> for Probe {
    fn available(&self) -> bool {
        self.reader.organizer_access() && self.writer.organizer_access()
    }
    fn prepare<'a>(
        &'a self,
        tx: &'a mut PgRead,
        _: &'a str,
        sources: &'a [Source],
    ) -> Reply<'a, Option<Box<Resolver>>> {
        Box::pin(async move {
            assert_eq!(sources.len(), 1);
            let catalog = self.reader.catalog(tx).await?;
            assert_eq!(catalog.owner_user_id, OWNER);
            assert_eq!(catalog.compose_bot.as_deref(), Some("a"));
            assert!(catalog.documents[0].page.content.is_empty());
            assert_eq!(
                self.reader.snapshot(tx).await?.documents[0].page.content,
                "secret body"
            );
            assert!(matches!(
                self.reader.pages(tx, &["other".into()]).await,
                Err(CoreError::Forbidden)
            ));
            Ok(Some(Box::new(self.clone()) as Box<Resolver>))
        })
    }
    fn current<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        _: &'a str,
        _: &'a Source,
        digest: &'a str,
    ) -> Reply<'a, bool> {
        Box::pin(async move {
            assert_eq!(digest, payload().digest());
            Ok(self.writer.catalog(tx).await?.enabled)
        })
    }
    fn material<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        _: &'a str,
        _: &'a Source,
    ) -> Reply<'a, Option<Material>> {
        Box::pin(async move {
            let mut docs = self.writer.pages(tx, &["doc".into()]).await?;
            Ok(Some(Material {
                content: docs.remove(0).page.content,
                ..payload()
            }))
        })
    }
    fn apply<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        _: &'a str,
        _: &'a Source,
        _: &'a Value,
    ) -> Reply<'a, Check> {
        Box::pin(async move {
            assert_eq!(self.writer.catalog(tx).await?.owner_user_id, OWNER);
            assert!(matches!(
                self.writer
                    .write_memory(tx, "memory-delete", &Value::Null)
                    .await,
                Err(CoreError::Forbidden)
            ));
            assert!(matches!(
                self.writer
                    .delete_book_pages(tx, "book", &[], OWNER, 1)
                    .await,
                Err(CoreError::Forbidden)
            ));
            Ok(Check::Applied)
        })
    }
}
async fn seed(tx: &mut PgWrite, s: &Source) -> Result<()> {
    tx.lock_workflow().await?;
    exec!(tx,"INSERT INTO app.library_settings(wid,id,initialized,compose_enabled,version)
             VALUES(app.current_wid(),1,true,true,1) ON CONFLICT (wid,id) DO UPDATE SET compose_enabled=true");
    exec!(
        tx,
        "INSERT INTO app.organizer_tasks(wid,id,bot_id,created_at,last_at)
             SELECT app.current_wid(),'0123456789ab','b',now,now FROM (SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint AS now) clock"
    );
    exec!(tx,"INSERT INTO app.organizer_requests(wid,serial,bot_id,domain,source_id,version,material_hash,instruction_hash,parts,tokens,status,task_id,item)
             VALUES(app.current_wid(),1,'b','library',$1,$2,$3,repeat('a',64),1,1,'open','0123456789ab',1)",&s.id,s.version,payload().digest());
    let mut f = Flight {
        key: s.id.clone(),
        external: true,
        started: s.version,
        organizer: Some("b".into()),
        pages: vec![PageRef {
            id: "doc".into(),
            version: 2,
            binding: "doc".into(),
            numbered: true,
            loose: false,
        }],
        ..Default::default()
    };
    tx.library_bind_input(&mut f, "a", payload().digest(), vec![])
        .await?;
    exec!(
        tx,
        "INSERT INTO app.library_drafts(wid,chapter_id,fingerprint,failures,next_at,inflight)
               VALUES(app.current_wid(),'chapter','test',0,0,$1)",
        json!(f)
    );
    Ok(())
}

#[tokio::test]
async fn only_live_bound_library_work_can_read_and_submit() {
    isolated(|db| async move {
        let (store, owner) = setup(&db).await;
        let actor = context(db.wid, Principal::ExternalBot("b".into())).await;
        let s = Source {
            domain: Domain::Library,
            id: "chapter-work".into(),
            version: 7,
        };
        let mut tx = writer(&store, &owner).await;
        seed(&mut tx, &s).await.unwrap();
        tx.commit().await.unwrap();
        let selected = Arc::new(AtomicBool::new(true));
        let flag = selected.clone();
        let bridge = LibraryBridge {
            wid: db.wid,
            gate: Arc::new(Gate),
        };
        let mut captured = None;
        let port = LibraryOrganizer::bind(
            bridge.clone(),
            Arc::new(move |lane| {
                (lane == "library:a" && flag.load(Ordering::SeqCst)).then(|| "b".into())
            }),
            |reader, writer, _| {
                let probe = Probe {
                    reader: Arc::from(reader),
                    writer: Arc::from(writer),
                };
                captured = Some(probe.clone());
                Box::new(probe)
            },
        )
        .unwrap();
        let captured = captured.unwrap();
        let mut read = store.read(&actor).await.unwrap();
        assert!(matches!(
            bridge.catalog(&mut read).await,
            Err(CoreError::Forbidden)
        ));
        assert!(matches!(
            bridge.owned_snapshot(&mut read).await,
            Err(CoreError::Forbidden)
        ));
        assert!(matches!(
            read.library_materials(OWNER).await,
            Err(CoreError::Forbidden)
        ));
        assert!(matches!(
            captured.reader.catalog(&mut read).await,
            Err(CoreError::Forbidden)
        ));
        assert!(
            port.prepare(&mut read, "a", std::slice::from_ref(&s))
                .await
                .unwrap()
                .is_none()
        );
        let stale = Source {
            version: 8,
            ..s.clone()
        };
        let prepared = port
            .prepare(&mut read, "b", &[s.clone(), stale.clone()])
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            captured.reader.snapshot(&mut read).await,
            Err(CoreError::Forbidden)
        ));
        drop(read);
        let mut tx = writer(&store, &actor).await;
        let hash = payload().digest();
        assert!(port.material(&mut tx, "b", &s).await.unwrap().is_none());
        assert!(prepared.current(&mut tx, "b", &s, &hash).await.unwrap());
        drop(tx);
        let mut tx = writer(&store, &actor).await;
        tx.lock_workflow().await.unwrap();
        sqlx::query("UPDATE app.organizer_tasks SET created_at=0")
            .execute(tx.connection())
            .await
            .unwrap();
        assert!(prepared.material(&mut tx, "b", &s).await.unwrap().is_none());
        assert!(matches!(
            prepared
                .apply(&mut tx, "b", &s, &Value::Null)
                .await
                .unwrap(),
            Check::Dropped
        ));
        drop(tx);
        let mut tx = writer(&store, &actor).await;
        assert!(!prepared.current(&mut tx, "b", &s, "wrong").await.unwrap());
        assert!(
            prepared
                .material(&mut tx, "b", &stale)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            prepared
                .material(&mut tx, "b", &s)
                .await
                .unwrap()
                .unwrap()
                .digest(),
            hash
        );
        assert!(matches!(
            prepared
                .apply(&mut tx, "b", &s, &Value::Null)
                .await
                .unwrap(),
            Check::Applied
        ));
        assert!(matches!(
            captured.writer.catalog(&mut tx).await,
            Err(CoreError::Forbidden)
        ));
        selected.store(false, Ordering::SeqCst);
        assert!(prepared.material(&mut tx, "b", &s).await.unwrap().is_none());
        selected.store(true, Ordering::SeqCst);
        drop(tx);
        for update in [
            "UPDATE app.organizer_tasks SET outcome='done',report='{}'",
            "UPDATE app.memory_documents SET version=version+1 WHERE id='doc'",
            "UPDATE app.library_drafts SET inflight='{}'",
            "UPDATE app.organizer_requests SET material_hash=repeat('c',64)",
        ] {
            let mut tx = writer(&store, &actor).await;
            tx.lock_workflow().await.unwrap();
            sqlx::query(update).execute(tx.connection()).await.unwrap();
            assert!(
                !prepared.current(&mut tx, "b", &s, &hash).await.unwrap(),
                "{update}"
            );
            assert!(
                prepared.material(&mut tx, "b", &s).await.unwrap().is_none(),
                "{update}"
            );
            assert!(matches!(
                prepared
                    .apply(&mut tx, "b", &s, &Value::Null)
                    .await
                    .unwrap(),
                Check::Dropped
            ));
        }
        let mut tx = writer(&store, &owner).await;
        tx.queue_forget(
            &JournalEntry {
                id: id(),
                plan: ForgetPlan {
                    documents: vec!["doc".into()],
                    ..Default::default()
                },
            },
            None,
            Some(&FixtureCleanup),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let mut read = store.read(&actor).await.unwrap();
        assert!(
            port.prepare(&mut read, "b", std::slice::from_ref(&s))
                .await
                .unwrap()
                .is_none()
        );
        drop(read);
        let mut tx = writer(&store, &actor).await;
        assert!(prepared.material(&mut tx, "b", &s).await.unwrap().is_none());
        assert!(matches!(
            prepared
                .apply(&mut tx, "b", &s, &Value::Null)
                .await
                .unwrap(),
            Check::Dropped
        ));
    })
    .await;
}
