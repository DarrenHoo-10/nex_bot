use super::*;

async fn active(db: &Database, id: &'static str) -> (WorkspaceContext, WriteFence, Dispatch) {
    let store = db.store().await;
    let ctx = workspace(db.wid, 1).0;
    let f = ctx.claim(&store, &call()).await.unwrap();
    db.seed(&store, &ctx, &f, SEED).await;
    let item = add_mask(&store, &ctx, &f, ORIGINAL).await;
    let sent = dispatch(db, &item, &store, &ctx, &f, id).await;
    (ctx, f, sent)
}

fn count(g: &Gateway) -> usize {
    g.injections.lock().unwrap().len()
}

#[tokio::test]
async fn admission_rejection_drops_secret_material_before_bookkeeping() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let app = device_app(&store, &ctx, "dev");
        let gateway = app.service::<Gateway>().unwrap();
        let fixture = Fixture {
            ctx,
            device: "dev".into(),
            count: AtomicUsize::new(0),
        };
        let mut op = fixture.operation("rejected").await.unwrap();
        op.secret = Some(json!({"env":{"TOKEN":ORIGINAL},"text":ORIGINAL}));
        assert!(matches!(
            dcp::command_frame(&mut op, 0, Err(CoreError::Busy)),
            Err(CoreError::Busy)
        ));
        assert!(op.secret.is_none());
        assert_eq!(count(&gateway), 0);
    })
    .await;
}

#[tokio::test]
async fn cache_expires_at_legacy_deadline_even_without_a_socket_tick() {
    isolated(|db| async move {
        let (_, _, sent) = active(&db, "injected").await;
        let g = sent.app.service::<Gateway>().unwrap();
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(120)).await;
        g.prune_injections();
        assert_eq!(count(&g), 1);
        tokio::time::advance(Duration::from_secs(60)).await;
        g.prune_injections();
        assert_eq!(count(&g), 0);
        tokio::time::resume();
    })
    .await;
}

#[tokio::test]
async fn abandoned_request_and_cancelled_wait_drop_the_copy() {
    isolated(|db| async move {
        let (_, _, sent) = active(&db, "injected").await;
        let g = sent.app.service::<Gateway>().unwrap();
        drop(sent.waiting);
        assert_eq!(count(&g), 0);
    })
    .await;
    isolated(|db| async move {
        let (_, _, sent) = active(&db, "injected").await;
        let g = sent.app.service::<Gateway>().unwrap();
        sent.request.cancel.cancel();
        assert!(sent.waiting.await.is_err());
        assert_eq!(count(&g), 0);
    })
    .await;
}

#[tokio::test]
async fn timeout_forgets_the_copy_before_the_extra_ttl_minute() {
    isolated(|db| async move {
        let (_, _, sent) = active(&db, "injected").await;
        let g = sent.app.service::<Gateway>().unwrap();
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(126)).await;
        tokio::time::resume();
        assert!(sent.waiting.await.is_err());
        assert_eq!(count(&g), 0);
    })
    .await;
}

#[tokio::test]
async fn committed_stop_forgets_the_copy_before_reconciliation() {
    isolated(|db| async move {
        let (ctx, f, sent) = active(&db, "injected").await;
        let g = sent.app.service::<Gateway>().unwrap();
        // Keep the waiter parked to verify that cancellation itself erases it.
        Gateway::cancel_task(&sent.app, &ctx, &f, "task")
            .await
            .unwrap();
        assert_eq!(count(&g), 0);
    })
    .await;
}

#[tokio::test]
async fn http_self_revoke_requires_proof_and_then_erases_the_copy() {
    isolated(|db| async move {
        let (_, _, sent) = active(&db, "injected").await;
        let g = sent.app.service::<Gateway>().unwrap();
        let link = &sent.c.link;
        assert_eq!(
            post_revoke(
                &sent.app,
                json!({"id":link.device,"expectedCredentialId":"stale"})
            )
            .await["revoked"],
            false
        );
        assert_eq!(count(&g), 1);
        assert_eq!(
            post_revoke(
                &sent.app,
                json!({"id":link.device,"expectedCredentialId":link.credential})
            )
            .await["revoked"],
            true
        );
        assert_eq!(count(&g), 0);
    })
    .await;
}

#[tokio::test]
async fn old_socket_cannot_evict_material_on_the_new_socket() {
    isolated(|db| async move {
        let (_, _, sent) = active(&db, "injected").await;
        let g = sent.app.service::<Gateway>().unwrap();
        let link = &sent.c.link;
        assert!(!g.close_socket(&link.device, Uuid::new_v4()));
        assert_eq!(count(&g), 1);
        assert!(g.close_socket(&link.device, link.socket));
        assert_eq!(count(&g), 0);
    })
    .await;
}

#[tokio::test]
async fn terminal_rejection_forgets_the_copy_and_late_receipt_uses_fingerprints() {
    isolated(|db| async move {
        let (ctx, f, sent) = active(&db, "injected").await;
        let store = sent.app.store().unwrap();
        let g = sent.app.service::<Gateway>().unwrap();
        let link = &sent.c.link;
        let raw = json!({"text":ORIGINAL});
        let proof = ReceiptProof {
            id: "injected",
            device: &link.device,
            digest: "mismatched",
            wire_hash: &hash(&raw.to_string()),
            failed: false,
        };
        assert!(matches!(
            dcp::register_device_result(
                &sent.app,
                &ctx,
                &f,
                link,
                (&proof, raw.clone()),
                g.ports.runtime.as_ref(),
                &call()
            )
            .await,
            Err(CoreError::Forbidden)
        ));
        assert_eq!(count(&g), 0);
        db.seed(store, &ctx, &f, TOOL).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let items = tx.vault_list("").await.unwrap();
        let id = items["items"][0]["id"].as_str().unwrap();
        tx.vault_edit(
            &vault_key(),
            id,
            core_store::domains::vault::Edit::Patch,
            &json!({"expectedVersion":1,"values":{"field":"new-test-value"}}),
            &Audit::app("test", None),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let proof = ReceiptProof {
            digest: &sent.digest,
            ..proof
        };
        dcp::register_device_result(
            &sent.app,
            &ctx,
            &f,
            link,
            (&proof, raw),
            g.ports.runtime.as_ref(),
            &call(),
        )
        .await
        .unwrap();
        let suppressed: bool = sqlx::query_scalar(
            "SELECT result_json=$1 FROM app.tool_calls WHERE wid=$2 AND id='injected'",
        )
        .bind(json!("结果含已失效的密钥，未保存").to_string())
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(suppressed);
        assert_eq!(count(&g), 0);
    })
    .await;
}

async fn wait_for_invalidation(g: &Gateway, sent: &mut Dispatch) {
    tokio::select! {
        _=&mut sent.waiting=>panic!("cache invalidation must not terminate or replay a command"),
        done=timeout(Duration::from_secs(3),async{
            while count(g)!=0 {
                tokio::task::yield_now().await;
            }
        })=>done.expect("cache not invalidated by commit"),
    }
    assert_eq!(count(g), 0);
}

#[tokio::test]
async fn recovery_clears_a_read_only_call_without_manual_review() {
    isolated(|db| async move {
        let (ctx, f, mut sent) = active(&db, "injected-read").await;
        let g = sent.app.service::<Gateway>().unwrap();
        let mut tx = sent.app.store().unwrap().write(&ctx, &f).await.unwrap();
        tx.sweep_devices(true, g.ports.runtime.as_ref())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        wait_for_invalidation(&g, &mut sent).await;
    })
    .await;
}

#[tokio::test]
async fn bot_retirement_notice_releases_the_copy_while_call_is_still_pending() {
    isolated(|db| async move {
        let (ctx, f, mut sent) = active(&db, "injected").await;
        let g = sent.app.service::<Gateway>().unwrap();
        let store = sent.app.store().unwrap();
        db.seed(store, &ctx, &f, TOOL).await;
        db.seed(
            store,
            &ctx,
            &f,
            "INSERT INTO app.bot_lifecycle_operations(wid,id,preview_id,bot_id,created_at,phase)
            VALUES(app.current_wid(),'op','preview','b',1,'references');
            UPDATE app.bots SET status='deleted' WHERE id='b'",
        )
        .await;
        // Publish the same post-commit topic as D06 execute_bot.
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.notify_on_commit(core_store::domains::bots::SWEEP);
        tx.commit().await.unwrap();
        wait_for_invalidation(&g, &mut sent).await;
    })
    .await;
}

#[tokio::test]
async fn inactive_phone_and_owner_logout_clear_only_the_matching_session() {
    for direct_logout in [false, true] {
        isolated(move |db| async move {
            let (ctx, _, sent) = active(&db, "injected").await;
            let g = sent.app.service::<Gateway>().unwrap();
            let old = &sent.c.link;
            // Current Android clients do not advertise secret-material.
            // Exercise invalidation with an existing entry on the same socket.
            let phone = Link {
                device: old.device.clone(),
                credential: old.credential.clone(),
                generation: old.generation,
                socket: old.socket,
                phone: true,
                session: Some("expired".into()),
            };
            if direct_logout {
                g.links
                    .lock()
                    .unwrap()
                    .insert(phone.device.clone(), connection(phone).0);
                g.close_session("unrelated");
                assert_eq!(count(&g), 1);
                g.close_session("expired");
            } else {
                assert!(!g.phone_active(&ctx, &phone, &call()).await.unwrap());
            }
            assert_eq!(count(&g), 0);
        })
        .await;
    }
}

#[tokio::test]
async fn device_unknown_and_socket_revoke_clear_the_copy_before_the_waiter_resumes() {
    for revoke in [false, true] {
        isolated(move |db| async move {
            let store = db.store().await;
            let (ctx, _) = workspace(db.wid, 1);
            let f = ctx.claim(&store, &call()).await.unwrap();
            db.seed(&store, &ctx, &f, SEED).await;
            let item = add_mask(&store, &ctx, &f, ORIGINAL).await;
            let mut tx = store.write(&ctx, &f).await.unwrap();
            let pair = tx
                .pair_device(&owner(), "linux", None, "linux", None, &[])
                .await
                .unwrap();
            tx.commit().await.unwrap();
            db.seed(&store, &ctx, &f, CALL_PARENTS).await;
            db.seed(
                &store,
                &ctx,
                &f,
                &injected_parent(&pair.device_id, "injected", &item),
            )
            .await;
            let app = device_app(&store, &ctx, &pair.device_id);
            let g = app.service::<Gateway>().unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let stop = CancellationToken::new();
            let server = tokio::spawn(http::serve(
                listener,
                http::router(&[ROUTES], app.clone()),
                stop.clone(),
            ));
            let mut node = open_device(addr, &pair.token).await;
            let mut h = hello();
            h["identity"]["supported"] = json!(["device.exec", "secret-material"]);
            node.send(Wire::text(h.to_string())).await.unwrap();
            assert_eq!(json_frame(&mut node).await["type"], "bound");
            let op = call();
            let mut waiting = Box::pin(Gateway::execute(
                &app,
                &ctx,
                &f,
                "injected",
                &pair.device_id,
                &op,
            ));
            let frame = tokio::select! {
                frame=json_frame(&mut node)=>frame,
                _=&mut waiting=>panic!("command was not sent"),
            };
            assert!(frame["secretMaterial"]["env"]["TOKEN"] == ORIGINAL);
            assert_eq!(count(&g), 1);
            let message = if revoke {
                json!({"type":"revoke"})
            } else {
                json!({"type":"unknown","callId":"injected"})
            };
            node.send(Wire::text(message.to_string())).await.unwrap();
            timeout(Duration::from_secs(3), async {
                while count(&g) > 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("socket event did not release injection");
            assert_eq!(count(&g), 0);
            drop(waiting);
            drop(node);
            stop.cancel();
            server.await.unwrap().unwrap();
        })
        .await;
    }
}
