use super::*;
use crate::{domains::cli_environment as env, http as web};
use core_domain::domains::cli_environment::calls::{Commands, Live, Reply};
use core_store::domains::cli_environment::CommandReceipt;
use env::dcp;
use tokio::time::{sleep, timeout};

impl web::RequestAuth for Adapter {
    fn authorize<'a>(
        &'a self,
        _: RouteId,
        _: &'a axum::http::request::Parts,
        _: &'a Call,
    ) -> Pending<'a, WorkspaceContext> {
        unreachable!("DCP already carries a verified device context")
    }
}
impl env::stats::Identity for Adapter {
    fn owner<'a>(
        &'a self,
        _: &'a PgStore,
        _: &'a WorkspaceContext,
        _: &'a Call,
    ) -> Pending<'a, Option<env::stats::Owner>> {
        unreachable!("nex commands do not request account stats")
    }
}
impl env::Audit for Adapter {
    fn record<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'static str,
        _: &'static str,
        _: &'a str,
        _: Value,
    ) -> Pending<'a, ()> {
        unreachable!("no D24 device operation")
    }
}

// Use a disposable alias as the business target of an approved command.
// The router, approval and command receipt all use real adapters.
struct DeleteAlias(PgStore);
impl Commands for DeleteAlias {
    fn preview<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a Live,
        req: &'a Request<'_>,
        _: &'a Call,
    ) -> Pending<'a, Preview> {
        Box::pin(async move {
            Ok(Preview {
                id: string(req.args, "id")?.into(),
                version: 3,
                snapshot: Some("revision".into()),
                summary: "Delete alias".into(),
                detail: "fixture".into(),
            })
        })
    }
    fn execute<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        _: &'a Live,
        req: &'a Request<'_>,
        receipt: &'a str,
        call: &'a Call,
    ) -> Pending<'a, Reply> {
        Box::pin(async move {
            let id = string(req.args, "id")?;
            assert_eq!(req.approved(), Some((id, 3)));
            assert_eq!(req.approved_snapshot(), Some("revision"));
            assert!(req.write_check().is_some());
            let fence = ctx.claim(&self.0, call).await?;
            let mut tx = self.0.write(ctx, &fence).await?;
            if tx.cli_accept_command(req, receipt).await?.is_none() {
                tx.cli_change_alias(id, Some("d"), None).await?;
            }
            tx.commit().await?;
            Ok(Reply {
                text: Some("deleted".into()),
                error: None,
                data: None,
                undelivered: None,
            })
        })
    }
    fn replay<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a Live,
        _: &'a Request<'_>,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, Reply> {
        unreachable!("a rejected generation must leave no receipt")
    }
}

fn state(h: &Hub, adapter: Arc<Adapter>) -> web::AppState {
    let hub = Arc::new(h.clone());
    let handler: Arc<dyn Commands> = Arc::new(DeleteAlias(h.0.store.clone()));
    web::AppState::new(
        Default::default(),
        web::Config {
            core_id: "test".into(),
            now: std::time::SystemTime::now,
        },
        h.0.store.clone(),
        adapter.clone(),
    )
    .with_service(env::Services {
        executor: hub.clone(),
        sessions: Arc::new(Environment {
            hub: h.clone(),
            audit: adapter.clone(),
        }),
        flows: Default::default(),
        stats: None,
        identity: adapter.clone(),
        audit: adapter,
    })
    .with_service(dcp::Router::new(
        hub,
        HashMap::from([(Family::Kb, handler)]),
    ))
}

#[tokio::test]
async fn approved_nex_write_waiting_for_receipt_rolls_back_on_hub_generation_change() {
    async fn run(db: Database) {
        let (h, adapter, device, socket) = prepare(&db).await;
        let app = state(&h, adapter);
        let mut tx = h.write(&h.0.job, &call()).await.unwrap();
        let alias = tx
            .cli_save_alias("d", "/code/project", "/code/project/sub", "sample")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let frame = json!({"type":"cli.kb.call","ref":"pi:n","command":"delete",
            "callId":"delete","requestId":"once","args":{"id":alias["id"],"expectedVersion":3}});
        let req = Request::parse("d", &frame).unwrap();

        // Retry the same command on the replacement as a positive control.
        for replace in [true, false] {
            let generation = h.nex_stamp(KEY, socket).unwrap().0;
            assert!(h.is_current(KEY, socket, generation));
            assert!(!h.is_current(KEY, Uuid::new_v4(), generation));
            let mut events = h.0.events.subscribe();
            let call = call();
            let input = dcp::Incoming {
                state: &app,
                ctx: &device,
                fence: None,
                call: &call,
                device: "d",
                socket,
            };
            let mut receive = Box::pin(dcp::receive(input, &frame));
            let card = tokio::select! {
                event=events.recv()=>event.unwrap(),
                reply=&mut receive=>panic!("command returned before approval: {reply:?}"),
                _=tokio::time::sleep_until(call.deadline)=>panic!("approval card did not arrive"),
            };
            assert_eq!(card["type"], "requests");
            let id = card["requests"][0]["id"].as_str().unwrap();
            let waiter = h.get_card(id).unwrap().unwrap();
            assert_eq!(waiter.card.generation, generation);
            h.commit_choice(h.write(&h.0.job, &call).await.unwrap(), &waiter, true)
                .await
                .unwrap();

            // Keep receive suspended until receipt insertion is blocked.
            // Then wait for an actual PostgreSQL waiter before changing only
            // the session generation on this same device connection.
            let mut blocker = db.admin.begin().await.unwrap();
            sqlx::query("LOCK TABLE app.inbound_receipt IN SHARE MODE")
                .execute(&mut *blocker)
                .await
                .unwrap();
            let during = async {
                timeout(Duration::from_secs(1),async {
                    while !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM pg_locks
                        WHERE locktype='relation' AND relation='app.inbound_receipt'::regclass AND NOT granted
                        AND database=(SELECT oid FROM pg_database WHERE datname=current_database()))")
                        .fetch_one(&db.admin).await.unwrap() {
                        sleep(Duration::from_millis(5)).await;
                    }
                }).await.expect("approved command must wait on its receipt");
                if replace {
                    let mut links = h.links().unwrap();
                    let l = links.get_mut("d").unwrap();
                    l.observe(KEY, &json!({"state":"stopped"}));
                    l.observe(KEY, &session());
                }
                assert_eq!(h.is_current(KEY, socket, generation), !replace);
                blocker.commit().await.unwrap();
            };
            let (reply, ()) = tokio::join!(receive, during);
            let reply = reply.unwrap();
            let mut read = h.0.store.read(&device).await.unwrap();
            let target = read.cli_alias("d", "/code/project/sub").await.unwrap();
            let receipt = read.cli_command_receipt(&req).await.unwrap();
            if replace {
                assert_eq!(reply["error"], "会话已结束，没有执行");
                assert_eq!(target.as_ref(), Some(&alias));
                assert_eq!(receipt, CommandReceipt::Missing);
            } else {
                assert_eq!(reply["ok"], true);
                assert!(target.is_none());
                assert!(matches!(receipt, CommandReceipt::Committed(_)));
            }
        }
    }
    isolated(run).await;
}
