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
            assert!(
                !catalog
                    .documents
                    .iter()
                    .any(|d| d.page.id == "private" || !d.page.content.is_empty())
            );
            assert!(!catalog.notes.iter().any(|n| n["id"] == "restricted-note"));
            if sources[0].id == "evidence" {
                let snapshot = self.reader.snapshot(tx).await?;
                assert!(snapshot.documents.is_empty());
                assert_eq!(snapshot.materials.len(), 1);
                assert_eq!(snapshot.materials[0]["item"]["id"], "memory:t");
                assert_eq!(snapshot.materials[0]["quote"], "周报");
                assert_eq!(
                    snapshot.materials[0]["evidence"][0]["item"]["id"],
                    "memory:f"
                );
                assert!(snapshot.notes.is_empty() && snapshot.merge_history.is_empty());
                assert!(matches!(
                    self.reader.pages(tx, &["doc".into()]).await,
                    Err(CoreError::Forbidden)
                ));
            } else if sources[0].id == "chapter-work" {
                let snapshot = self.reader.snapshot(tx).await?;
                assert_eq!(snapshot.documents.len(), 1);
                assert_eq!(snapshot.documents[0].page.content, "secret body");
                assert!(snapshot.materials.is_empty() && snapshot.notes.is_empty());
            } else {
                if sources[0].id == "mixed" {
                    assert!(matches!(
                        self.reader.pages(tx, &["doc".into()]).await,
                        Err(CoreError::Forbidden)
                    ));
                }
                assert!(matches!(
                    self.reader.snapshot(tx).await,
                    Err(CoreError::Forbidden)
                ));
            }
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
        s: &'a Source,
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
            if s.id == "matter-work" {
                let book = lib::wiki::Book {
                    id: "book".into(),
                    scope: "workspace".into(),
                    project_key: Some("project".into()),
                    ..Default::default()
                };
                let mut page = lib::wiki::Page {
                    id: "doc".into(),
                    version: 3,
                    title: "事项".into(),
                    content: "修改".into(),
                    access_level: "L2".into(),
                    slug: "doc".into(),
                    source: json!({"actor":"nexagent-matters","kind":"wiki"}),
                    ..Default::default()
                };
                let mut other = page.clone();
                other.id = "other".into();
                for denied in [
                    lib::Change::Put {
                        book: &book,
                        page: &other,
                        previous: Some(2),
                    },
                    lib::Change::Share {
                        page: &page,
                        source_book: Some("book"),
                        level: "L1",
                    },
                    lib::Change::Delete {
                        page: &page,
                        source_book: Some("book"),
                    },
                ] {
                    assert!(matches!(
                        self.writer.change(tx, denied, "nexagent-matters", 8).await,
                        Err(CoreError::Forbidden)
                    ));
                }
                page.summary = "新进展".into();
                self.writer
                    .change(
                        tx,
                        lib::Change::Put {
                            book: &book,
                            page: &page,
                            previous: Some(2),
                        },
                        "nexagent-matters",
                        8,
                    )
                    .await?;
            }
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
    if s.id == "matter-work" {
        exec!(tx,"INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
            VALUES(app.current_wid(),'book','personal','local-owner','project','事项 · project','','workspace','active',1,1,1,'project')");
        exec!(
            tx,
            "UPDATE app.memory_documents SET book_id='book',page_slug='doc' WHERE id='doc'"
        );
        exec!(tx,"INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at,book_id,version)
             VALUES(app.current_wid(),'other','personal','local-owner','workspace','other','other',repeat('c',64),'{}','active',1,1,'book',2)");
        exec!(
            tx,
            "INSERT INTO app.memory_content VALUES(app.current_wid(),'other','untouched')"
        );
        tx.library_bind_input(&mut f, "a", payload().digest(), vec![])
            .await?;
        exec!(tx,"INSERT INTO app.matter_state(wid,project_key,covered_until,covered_turn,failures,next_at,retry_until,retry_turn,inflight)
             VALUES(app.current_wid(),'project',0,'',0,0,0,'',$1)",json!(f));
        return Ok(());
    }
    exec!(
        tx,
        r#"UPDATE app.memory_documents SET source_json='{"generatedBy":"nexagent-decisions"}' WHERE id='doc'"#
    );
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

#[tokio::test]
async fn only_matching_open_request_can_write_original_matter() {
    isolated(|db| async move {
        let (store, owner) = setup(&db).await;
        let actor = context(db.wid, Principal::ExternalBot("b".into())).await;
        let other = context(db.wid, Principal::ExternalBot("a".into())).await;
        let bridge = LibraryBridge {
            wid: db.wid,
            gate: Arc::new(Gate),
        };
        let port = LibraryOrganizer::bind(
            bridge,
            Arc::new(|lane| (lane == "matters").then(|| "b".into())),
            |reader, writer, _| {
                Box::new(Probe {
                    reader: Arc::from(reader),
                    writer: Arc::from(writer),
                })
            },
        )
        .unwrap();
        let s = Source {
            domain: Domain::Library,
            id: "matter-work".into(),
            version: 7,
        };
        let mut tx = writer(&store, &owner).await;
        seed(&mut tx, &s).await.unwrap();
        tx.commit().await.unwrap();
        let mut read = store.read(&actor).await.unwrap();
        let prepared = port
            .prepare(&mut read, "b", std::slice::from_ref(&s))
            .await
            .unwrap()
            .unwrap();
        drop(read);
        let mut tx = writer(&store, &other).await;
        assert!(matches!(
            prepared.apply(&mut tx, "b", &s, &Value::Null).await,
            Err(CoreError::Forbidden)
        ));
        drop(tx);
        for sql in [
            "DELETE FROM app.organizer_requests",
            "UPDATE app.organizer_requests SET status='skipped'",
        ] {
            let mut tx = writer(&store, &actor).await;
            tx.lock_workflow().await.unwrap();
            sqlx::query(sql).execute(tx.connection()).await.unwrap();
            assert!(matches!(
                prepared
                    .apply(&mut tx, "b", &s, &Value::Null)
                    .await
                    .unwrap(),
                Check::Dropped
            ));
        }
        let mut tx = writer(&store, &actor).await;
        assert!(matches!(
            prepared
                .apply(&mut tx, "b", &s, &Value::Null)
                .await
                .unwrap(),
            Check::Applied
        ));
        tx.commit().await.unwrap();
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT document_id,content FROM app.memory_content ORDER BY document_id",
        )
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            rows,
            [
                ("doc".into(), "修改".into()),
                ("other".into(), "untouched".into())
            ]
        );
    })
    .await
}

#[tokio::test]
async fn mixed_library_callbacks_never_combine_source_permissions() {
    isolated(|db|async move{
        let (store,owner)=setup(&db).await;
        let actor=context(db.wid,Principal::ExternalBot("b".into())).await;
        let mut tx=writer(&store,&owner).await;
        let first=Source{domain:Domain::Library,id:"chapter-work".into(),version:7};
        seed(&mut tx,&first).await.unwrap();
        for statement in r#"INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,bot_id,title,storage_key,content_hash,source_json,status,created_at,updated_at)
            VALUES(app.current_wid(),'private','personal','local-owner','bot','a','私有页面','private',repeat('c',64),'{"generatedBy":"nexagent-decisions"}','active',1,1),
                  (app.current_wid(),'manual','personal','local-owner','workspace',NULL,'无关手写页','manual',repeat('a',64),'{}','active',1,1);
            INSERT INTO app.memory_content SELECT wid,id,'不可交付' FROM app.memory_documents WHERE id IN ('private','manual');
            INSERT INTO app.workspace_memories(wid,id,workspace_id,owner_user_id,scope,kind,title,content,sensitivity,content_hash,created_at,updated_at)
             VALUES(app.current_wid(),'restricted-note','personal','local-owner','workspace','fact','受限笔记标题','受限笔记正文','restricted',repeat('d',64),1,1);
            INSERT INTO app.assistant_core_memory VALUES(app.current_wid(),'bot','a','{"about":["核心记忆"],"topics":[]}',1,1);"#.split_terminator(';'){sqlx::query(statement).execute(tx.connection()).await.unwrap();}
        let mut sources=vec![first];
        for (i,key) in [(2_i32,"evidence"),(3,"mixed")]{
            let mut f=Flight{key:key.into(),started:7,external:true,organizer:Some("b".into()),..Default::default()};
            let keys=if key=="evidence"{["memory:t","memory:f","message:msg","memory:parent","document:private","document:manual"].map(str::to_owned).to_vec()}else{vec![]};
            tx.library_bind_input(&mut f,"a",payload().digest(),keys).await.unwrap();
            sqlx::query("INSERT INTO app.organizer_requests(wid,serial,bot_id,domain,source_id,version,material_hash,instruction_hash,parts,tokens,status,task_id,item)
                 VALUES(app.current_wid(),$1::integer,'b','library',$2,7,$3,repeat('a',64),1,1,'open','0123456789ab',$1)")
               .bind(i).bind(key).bind(payload().digest()).execute(tx.connection()).await.unwrap();
            let sql=if key=="evidence"{
                "INSERT INTO app.library_drafts(wid,chapter_id,fingerprint,failures,next_at,inflight) VALUES(app.current_wid(),'second','test',0,0,$1)"
            }else{
                "INSERT INTO app.matter_state(wid,project_key,covered_until,covered_turn,failures,next_at,retry_until,retry_turn,inflight)
                   VALUES(app.current_wid(),'project',0,'',0,0,0,'',$1)"
            };
            sqlx::query(sql).bind(json!(f)).execute(tx.connection()).await.unwrap();
            sources.push(Source{domain:Domain::Library,id:key.into(),version:7});
        }
        tx.commit().await.unwrap();
        let bridge=LibraryBridge{wid:db.wid,gate:Arc::new(Gate)};
        let port=LibraryOrganizer::bind(bridge,Arc::new(|_|Some("b".into())),
            |reader,writer,_|Box::new(Probe{reader:Arc::from(reader),writer:Arc::from(writer)})).unwrap();
        let mut read=store.read(&actor).await.unwrap();
        let prepared=port.prepare(&mut read,"b",&sources).await.unwrap().unwrap();
        drop(read);
        let mut tx=writer(&store,&actor).await;
        for source in &sources{
            assert!(prepared.current(&mut tx,"b",source,&payload().digest()).await.unwrap(),"{}",source.id);
        }
    }).await
}
