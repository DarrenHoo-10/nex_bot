use super::*;
use futures_util::{StreamExt, stream::FuturesUnordered};
use transport::Output;

// Keep the socket pump independent of downloads, database work and ACKs.
// These futures are owned by the receiver and cannot survive replacement.
async fn dispatch<E, F: Future<Output = ()>>(
    mut events: mpsc::Receiver<E>,
    mut handle: impl FnMut(E) -> F,
) {
    let mut active = FuturesUnordered::new();
    loop {
        tokio::select! {
            item=events.recv(),if active.len()<512=>match item{
                Some(item)=>active.push(handle(item)),
                None=>break,
            },
            _=active.next(),if !active.is_empty()=>(),
        }
    }
    while active.next().await.is_some() {}
}
async fn periodically<F: Future<Output = Result<()>>>(
    out: &Output,
    wake: &Notify,
    mut scan: impl FnMut() -> F,
) {
    while !out.is_closed() {
        // Register the wakeup before scanning so a concurrent producer
        // commit is never lost between the query and the sleep.
        let notified = wake.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        // A queued write may just have become provably unsent. Finish its
        // receipt before observing the disconnect between scans.
        let _ = scan().await;
        tokio::select! {
            _ = out.closed() => break,
            _ = &mut notified => (),
            _ = sleep(Duration::from_secs(15)) => (),
        }
    }
}

async fn drain(
    callbacks: impl Future<Output = ()>,
    answers: impl Future<Output = ()>,
    approvals: impl Future<Output = ()>,
) {
    tokio::join!(callbacks, answers, approvals);
}
impl Channel {
    pub(super) async fn process(
        &self,
        events: mpsc::Receiver<transport::Event>,
        out: Output,
        name: &str,
    ) -> Result<()> {
        let out = &out;
        let callbacks = dispatch(events, |event| async move {
            match event {
                transport::Event::Late(key, attempt, outcome) => {
                    let _ = self
                        .register(ChannelResult::Receipt {
                            key: &key,
                            attempt,
                            outcome,
                        })
                        .await;
                }
                transport::Event::Frame(frame) if !out.is_closed() => match s(&frame["cmd"]) {
                    "aibot_msg_callback" => {
                        if let Ok(m) = Incoming::parse(&frame, &self.r.account, name) {
                            let _ = self.receive(out, m).await;
                        }
                    }
                    "aibot_event_callback"
                        if frame["body"]["event"]["eventtype"] == "template_card_event" =>
                    {
                        let _ = self.click(out, &frame).await;
                    }
                    _ => (),
                },
                _ => (),
            }
        });
        drain(
            callbacks,
            periodically(out, &self.api.outbound, || self.scan_answers(out)),
            periodically(out, &self.api.outbound, || self.scan_approvals(out)),
        )
        .await;
        Ok(())
    }
    async fn receive(&self, out: &Output, m: Incoming) -> Result<()> {
        let mut tx = self.write().await?;
        let intake = tx.wecom_receive(&self.r, &m, &self.api.key).await?;
        tx.commit().await?;
        let token = match intake {
            Intake::Ignore => return Ok(()),
            Intake::Bound => return self.notify(out, &m, "已绑定主人").await,
            Intake::Claim(token) => token,
        };
        let result: Result<()> = async {
            if m.files.len() > 5 {
                return Err(CoreError::TooLarge);
            }
            let mut uploads = Vec::with_capacity(m.files.len());
            for f in &m.files {
                let _own = self
                    .downloads
                    .acquire()
                    .await
                    .map_err(|_| CoreError::Busy)?;
                let _all = self.slots.acquire().await.map_err(|_| CoreError::Busy)?;
                self.row().await?;
                let file = timeout(Duration::from_secs(30), transport::download(f))
                    .await
                    .map_err(|_| CoreError::Timeout)??;
                // Validate and encrypt outside the transaction and the socket read loop.
                let storage = self.api.files.clone();
                let bot = self.r.bot.clone();
                uploads.push(
                    tokio::task::spawn_blocking(move || files::prepare(file, &bot, &storage.key))
                        .await
                        .map_err(|_| CoreError::Internal)??,
                );
            }
            let mut tx = self.write().await?;
            tx.wecom_live(&self.r).await?;
            let session = &self.api.session;
            let bot = &self.r.bot;
            let (ids, refs) = if uploads.is_empty() {
                (Vec::new(), String::new())
            } else {
                let storage = &self.api.files;
                for row in tx.sweep_attachments(now(), false).await? {
                    if !storage.references.retained(&mut tx, &row).await? {
                        tx.withdraw_attachment(&row.file.id).await?;
                    }
                }
                let ids = files::save(&mut tx, uploads, session, storage.objects.as_ref()).await?;
                let refs = tx.attachment_links(&ids, bot, session).await?;
                (ids, refs)
            };
            let input = [m.content.as_str(), refs.as_str()]
                .into_iter()
                .filter(|v| !v.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            let message = tx
                .wecom_accept(&self.r, &m, &token, &input, session, self.api.chat.as_ref())
                .await?;
            if !ids.is_empty() {
                tx.bind_attachments(&ids, bot, session, &message).await?;
            }
            tx.commit().await?;
            Ok(())
        }
        .await;
        if result.is_err() {
            let mut tx = self.write().await?;
            tx.wecom_live(&self.r).await?;
            tx.wecom_finish(&self.r, &m, &token, false, None).await?;
            tx.commit().await?;
            self.notify(out, &m, "消息处理失败，请检查助手配置或附件后重新发送")
                .await?;
        }
        result
    }
    async fn notify(&self, out: &Output, m: &Incoming, body: &str) -> Result<()> {
        let mut tx = self.write().await?;
        let key = format!("notice:{}", m.client_id(&self.r));
        let reservation = tx
            .wecom_reserve(
                &self.r,
                Outgoing {
                    key: &key,
                    chat: &m.chat,
                    card: false,
                    answer: None,
                },
            )
            .await?;
        tx.commit().await?;
        self.deliver(
            out,
            reservation,
            &key,
            &m.chat,
            &m.request,
            &json!({"markdown":body}),
        )
        .await?;
        Ok(())
    }
    async fn deliver(
        &self,
        out: &Output,
        reservation: Reservation,
        key: &str,
        chat: &str,
        request: &str,
        payload: &Value,
    ) -> Result<bool> {
        let attempt = match reservation {
            Reservation::Sent => return Ok(true),
            Reservation::Blocked => return Ok(false),
            Reservation::New(a) => a,
        };
        let mut outcome = if self.row().await.is_ok() {
            transport::send(out, chat, request, payload, (key, attempt)).await
        } else {
            Outcome::NotSent
        };
        if !request.is_empty()
            && matches!(outcome, Outcome::Rejected)
            && payload["update"].is_null()
            && self.row().await.is_ok()
        {
            outcome = transport::send(out, chat, "", payload, (key, attempt)).await
        }
        let sent = matches!(outcome, Outcome::Sent(_));
        self.register(ChannelResult::Receipt {
            key,
            attempt,
            outcome,
        })
        .await?;
        Ok(sent)
    }
    async fn click(&self, out: &Output, frame: &Value) -> Result<()> {
        let b = &frame["body"];
        let sender = text(&b["from"]["userid"], 256)?;
        if b["aibotid"] != self.r.account || b["chattype"] == "group" {
            return Err(CoreError::Forbidden);
        }
        let request = text(&frame["headers"]["req_id"], 512)?;
        let id = text(&b["event"]["task_id"], 100)?;
        let mut tx = self.write().await?;
        let (row, payload) = tx.wecom_approval(id, &self.api.vault).await?;
        let origin = tx.wecom_allowed(&self.r, s(&row["task_id"]), None).await?;
        if origin["sender_userid"] != sender || payload["card"].is_null() {
            return Err(CoreError::Forbidden);
        }
        tx.wecom_card(&self.r, sender, id).await?;
        let hash = s(&row["argument_hash"]);
        let action = s(&b["event"]["event_key"]);
        let allow = action == format!("allow:{hash}");
        if !allow && action != format!("deny:{hash}") {
            return Err(CoreError::Forbidden);
        }
        if row["status"] == "pending" {
            tx.decide_approval(
                self.api.approvals.as_ref(),
                &Decision {
                    id,
                    hash,
                    allow,
                    remember: false,
                    discuss: false,
                    session: &self.api.session,
                    via: Via::Channel,
                },
            )
            .await?;
        }
        let status = tx.wecom_approval(id, &self.api.vault).await?.0;
        let title = match s(&status["status"]) {
            "approved" | "consumed" => "已同意",
            "rejected" => "已拒绝",
            _ => "已处理",
        };
        let key = format!("update:{id}:{request}");
        let reservation = tx
            .wecom_reserve(
                &self.r,
                Outgoing {
                    key: &key,
                    chat: sender,
                    card: false,
                    answer: None,
                },
            )
            .await?;
        tx.commit().await?;
        self.deliver(out,reservation,&key,sender,request,&json!({"update":{"card_type":"text_notice","task_id":id,"main_title":{"title":title}}})).await?;
        Ok(())
    }
    async fn scan_answers(&self, out: &Output) -> Result<()> {
        let db = self.run.state.store()?;
        let mut cursor = (i64::MIN, i64::MIN);
        loop {
            let rows = db
                .read(&self.run.context)
                .await?
                .wecom_answers(&self.r.id, cursor)
                .await?;
            for row in &rows {
                if out.is_closed() {
                    return Ok(());
                }
                cursor = (
                    row["time"].as_i64().ok_or(CoreError::Invalid)?,
                    row["pos"].as_i64().ok_or(CoreError::Invalid)?,
                );
                let _ = self.answer(out, row).await;
            }
            if rows.len() < 32 {
                break;
            }
        }
        Ok(())
    }
    async fn scan_approvals(&self, out: &Output) -> Result<()> {
        let db = self.run.state.store()?;
        let mut after = String::new();
        loop {
            let list = db
                .read(&self.run.context)
                .await?
                .wecom_pending(&self.r.id, &after)
                .await?;
            for approval in &list {
                if out.is_closed() {
                    return Ok(());
                }
                after = s(approval).to_string();
                let _ = self.approval(out, &after).await;
            }
            if list.len() < 32 {
                break;
            }
        }
        Ok(())
    }
    async fn answer(&self, out: &Output, row: &Value) -> Result<()> {
        let task = s(&row["task_id"]);
        let id = s(&row["id"]);
        let content = {
            let mut read = self.run.state.store()?.read(&self.run.context).await?;
            let Some(origin) = read.wecom_origin(task).await? else {
                drop(read);
                let mut tx = self.write().await?;
                if matches!(
                    tx.wecom_check_delivery(&self.r, task, Some(row)).await?,
                    WecomDeliveryCheck::PermanentInvalid
                ) {
                    tx.wecom_dequeue_invalid(&self.r, "answer", id).await?;
                    tx.commit().await?;
                }
                return Ok(());
            };
            if origin["chat_type"] == "group" && row["role"] == "system" {
                "任务执行失败，请在 NexBot 中查看详情".to_string()
            } else {
                read.vault_redact(&self.api.vault, s(&row["content"]))
                    .await?
            }
        };
        let parts = chunks(&content);
        if parts.is_empty() {
            let mut tx = self.write().await?;
            if matches!(
                tx.wecom_check_delivery(&self.r, task, Some(row)).await?,
                WecomDeliveryCheck::PermanentInvalid
            ) {
                tx.wecom_dequeue_invalid(&self.r, "answer", id).await?;
                tx.commit().await?;
            }
            return Ok(());
        }
        for (i, part) in parts.iter().enumerate() {
            let mut tx = self.write().await?;
            let origin = match tx.wecom_check_delivery(&self.r, task, Some(row)).await? {
                WecomDeliveryCheck::Allowed(origin) => origin,
                WecomDeliveryCheck::Defer => return Ok(()),
                WecomDeliveryCheck::PermanentInvalid => {
                    tx.wecom_dequeue_invalid(&self.r, "answer", id).await?;
                    tx.commit().await?;
                    return Ok(());
                }
            };
            let key = if i + 1 == parts.len() {
                format!("answer:{id}")
            } else {
                format!("answer:{id}:{i}")
            };
            let chat = s(&origin["chat_id"]);
            let req = if i == 0 && row["report"].is_null() {
                tx.wecom_reply(
                    s(&origin["task_id"]),
                    row["seq"].as_i64().ok_or(CoreError::Invalid)?,
                )
                .await?
            } else {
                String::new()
            };
            let reservation = tx
                .wecom_reserve(
                    &self.r,
                    Outgoing {
                        key: &key,
                        chat,
                        answer: Some(id),
                        card: false,
                    },
                )
                .await?;
            tx.commit().await?;
            if !self
                .deliver(
                    out,
                    reservation,
                    &key,
                    chat,
                    &req,
                    &json!({"markdown":part}),
                )
                .await?
            {
                break;
            }
        }
        Ok(())
    }
    async fn approval(&self, out: &Output, id: &str) -> Result<()> {
        let mut tx = self.write().await?;
        let (row, payload) = match tx.wecom_approval(id, &self.api.vault).await {
            Ok(found) => found,
            Err(CoreError::NotFound) => {
                if tx.wecom_approval_missing(id).await? {
                    tx.wecom_live(&self.r).await?;
                    tx.wecom_dequeue_invalid(&self.r, "approval", id).await?;
                    tx.commit().await?;
                }
                return Ok(());
            }
            Err(err) => return Err(err),
        };
        if row["status"] != "pending" || row["expires"].as_i64().unwrap_or(0) <= now() {
            tx.wecom_live(&self.r).await?;
            tx.wecom_dequeue_invalid(&self.r, "approval", id).await?;
            tx.commit().await?;
            return Ok(());
        }
        let origin = match tx
            .wecom_check_delivery(&self.r, s(&row["task_id"]), None)
            .await?
        {
            WecomDeliveryCheck::Allowed(origin) => origin,
            WecomDeliveryCheck::Defer => return Ok(()),
            WecomDeliveryCheck::PermanentInvalid => {
                tx.wecom_dequeue_invalid(&self.r, "approval", id).await?;
                tx.commit().await?;
                return Ok(());
            }
        };
        let user = s(&origin["sender_userid"]);
        let key = format!("approval:{id}");
        let req = if origin["chat_type"] == "single" {
            tx.wecom_reply(s(&origin["task_id"]), i64::MAX).await?
        } else {
            String::new()
        };
        let reservation = tx
            .wecom_reserve(
                &self.r,
                Outgoing {
                    key: &key,
                    chat: user,
                    card: payload["card"].is_object(),
                    answer: None,
                },
            )
            .await?;
        tx.commit().await?;
        self.deliver(out, reservation, &key, user, &req, &payload)
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn slow_download_does_not_delay_click_and_busy_scan_retries() {
        let (tx, rx) = mpsc::channel(4);
        tx.try_send("download").unwrap();
        tx.try_send("click").unwrap();
        let (sent, mut clicks) = mpsc::channel(1);
        let worker = tokio::spawn(dispatch(rx, move |kind| {
            let sent = sent.clone();
            async move {
                if kind == "download" {
                    sleep(Duration::from_secs(150)).await;
                } else {
                    sent.try_send(kind).unwrap();
                }
            }
        }));
        assert_eq!(
            timeout(Duration::from_secs(5), clicks.recv())
                .await
                .unwrap(),
            Some("click")
        );
        let (scanned, mut scans) = mpsc::channel(2);
        let (out, _requests) = mpsc::channel(1);
        let wake = Arc::new(Notify::new());
        let wake_scan = wake.clone();
        let scan = tokio::spawn(async move {
            periodically(&out, &wake_scan, move || {
                let _ = scanned.try_send(());
                async { Err(CoreError::Busy) }
            })
            .await
        });
        for _ in 0..2 {
            assert!(
                timeout(Duration::from_secs(16), scans.recv())
                    .await
                    .unwrap()
                    .is_some()
            );
        }
        // Outbound notification wakes the scanner immediately without waiting 15s.
        wake.notify_waiters();
        assert!(
            timeout(Duration::from_secs(1), scans.recv())
                .await
                .unwrap()
                .is_some()
        );
        assert!(!worker.is_finished());
        worker.abort();
        scan.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn disconnect_drains_both_queued_receipts_after_callbacks_end() {
        let (out, mut requests) = mpsc::channel(2);
        let (events, input) = mpsc::channel::<()>(1);
        let (record, mut receipts) = mpsc::channel(2);
        let wake = Notify::new();
        let scan = || async {
            let outcome = transport::send(
                &out,
                "chat",
                "",
                &json!({"markdown":"test"}),
                ("test", Uuid::new_v4()),
            )
            .await;
            sleep(Duration::from_millis(20)).await;
            record.try_send(outcome).unwrap();
            Ok(())
        };
        let disconnect = async move {
            let first = requests.recv().await.unwrap();
            let second = requests.recv().await.unwrap();
            drop((events, requests, first, second));
        };
        let process = drain(
            dispatch(input, |_| async {}),
            periodically(&out, &wake, scan),
            periodically(&out, &wake, scan),
        );
        timeout(Duration::from_secs(5), async {
            tokio::join!(disconnect, process);
        })
        .await
        .unwrap();
        for _ in 0..2 {
            assert!(matches!(receipts.try_recv(), Ok(Outcome::NotSent)));
        }
    }

    struct TestAuth(WorkspaceContext);
    impl crate::http::RequestAuth for TestAuth {
        fn authorize<'a>(
            &'a self,
            _: core_wire::public::RouteId,
            _: &'a axum::http::request::Parts,
            _: &'a core_domain::ports::Call,
        ) -> core_domain::domains::sync_push::Pending<'a, WorkspaceContext> {
            Box::pin(async { Ok(self.0.clone()) })
        }
    }

    struct TestRegistry;
    impl Registry for TestRegistry {
        fn verified<'a>(&'a self, _: Uuid, _: &'a str) -> Reply<'a, Vec<(String, String)>> {
            Box::pin(async { Ok(vec![]) })
        }
        fn update<'a>(&'a self, _: Uuid, _: &'static str, _: &'a str, _: &'a str) -> Reply<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }

    struct TestApprovals;
    impl Runtime<PgWrite> for TestApprovals {
        fn lock_call<'a>(
            &'a self,
            _: &'a mut PgWrite,
            _: &'a str,
            _: bool,
        ) -> core_domain::domains::approvals::Pending<'a, core_domain::domains::approvals::Call>
        {
            unreachable!("unexpected approval lock_call")
        }
        fn apply<'a>(
            &'a self,
            _: &'a mut PgWrite,
            _: &'a str,
            _: &'a Decision<'a>,
        ) -> core_domain::domains::approvals::Pending<'a, ()> {
            unreachable!("unexpected approval apply")
        }
        fn expired<'a>(
            &'a self,
            _: &'a mut PgWrite,
            _: &'a str,
        ) -> core_domain::domains::approvals::Pending<'a, ()> {
            unreachable!("unexpected approval expired")
        }
        fn audit<'a>(
            &'a self,
            _: &'a mut PgWrite,
            _: &'static str,
            _: &'a str,
            _: Value,
        ) -> core_domain::domains::approvals::Pending<'a, ()> {
            unreachable!("unexpected approval audit")
        }
    }

    #[tokio::test]
    async fn receiver_scans_dequeue_permanent_invalid_only_and_keep_temporary_failures() {
        use core_store::{
            postgres::fixture::{Database, call, isolated},
            test_support::workspace,
        };
        async fn scenario(db: Database) {
            let store = db.store().await;
            let (ctx, _) = workspace(db.wid, 1);
            let fence = ctx.claim(&store, &call()).await.unwrap();
            let seed = "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
            INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name)
              VALUES(app.current_wid(),'b','personal','local-owner','active','bot');
            INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq)
              VALUES(app.current_wid(),'b','local-owner',200);
            INSERT INTO app.conversations(wid,id,workspace_id,owner_user_id,bot_id,title,status,created_at)
              VALUES(app.current_wid(),'conv_root','personal','local-owner','b','root','open',1),
                    (app.current_wid(),'conv_job','personal','local-owner','b','job','open',2),
                    (app.current_wid(),'conv_keep','personal','local-owner','b','keep','open',3);
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at,workspace_id)
              VALUES(app.current_wid(),'t_root','b','local-owner','conv_root','succeeded',1,50,2,'personal'),
                    (app.current_wid(),'t_job','b','local-owner','conv_job','succeeded',3,50,4,'personal'),
                    (app.current_wid(),'t_keep','b','local-owner','conv_keep','succeeded',5,50,6,'personal');
            INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,origin_task_id,title,brief_json,source_key,created_at)
              VALUES(app.current_wid(),'job1','b','conv_job','t_root','bg','{}','job:1',3);
            INSERT INTO app.personal_connectors(wid,id,workspace_id,owner_user_id,kind,name,enabled,version,url,transport,created_at)
              VALUES(app.current_wid(),'c','personal','local-owner','wecom','test',1,1,'wss://example.test','http',1);
            INSERT INTO app.personal_wecom_apps(wid,connector_id,wecom_bot_id,bot_secret,bot_id,connection,created_at,owner_userid)
              VALUES(app.current_wid(),'c','w','fixture','b','connected',1,'u');
            INSERT INTO app.personal_wecom_task_origins(wid,task_id,connector_id,bot_id,receiver_generation,chat_id,chat_type,sender_userid)
              VALUES(app.current_wid(),'t_root','c','b',1,'u','single','u'),
                    (app.current_wid(),'t_keep','c','b',1,'u','single','u');
            INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
              VALUES(app.current_wid(),'run1','t_job','personal','local-owner','conv_job','b','run1',1,'worker','model',1,'m','active',1);
            INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,authorization_snapshot_json,created_at)
              VALUES(app.current_wid(),'call_job','t_job','run1','personal','local-owner','conv_job','b','run1','e1','p1','run','1','device','d','{}','{}',repeat('a',64),'awaiting_approval','{}',1),
                    (app.current_wid(),'call_keep','t_keep','run1','personal','local-owner','conv_keep','b','run1','e2','p2','run','1','device','d','{}','{}',repeat('b',64),'awaiting_approval','{}',2);
            INSERT INTO app.approvals(wid,id,tool_call_id,workspace_id,owner_user_id,argument_hash,bot_policy_version,status,created_at,expires_at)
              VALUES(app.current_wid(),'appr_job','call_job','personal','local-owner',repeat('a',64),1,'pending',1,9000000000000),
                    (app.current_wid(),'appr_keep','call_keep','personal','local-owner',repeat('b',64),1,'pending',2,9000000000000);
            INSERT INTO app.approval_reviews
              VALUES(app.current_wid(),'rev_keep','NexBot','appr_keep',decode('00','hex'),1,1,9000000000000);
            INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id,task_id)
              VALUES(app.current_wid(),'ans_job','personal','b','local-owner',1,'assistant','result','job-report:rep1','JOB_SECRET',10,'conv_job','t_job'),
                    (app.current_wid(),'ans_keep','personal','b','local-owner',2,'assistant','message','answer:k1','LIVE_REPLY',11,'conv_keep','t_keep');
            INSERT INTO app.agent_job_reports(wid,id,job_id,task_id,state,summary,automatic,message_id,created_at)
              VALUES(app.current_wid(),'rep1','job1','t_job','ready','ok',1,'ans_job',10);
            INSERT INTO app.memory_forgotten_tasks(wid,task_id)
              VALUES(app.current_wid(),'t_root');
            INSERT INTO app.wecom_queue(wid,kind,id,connector_id,generation,created_at,position)
              VALUES(app.current_wid(),'answer','ans_job','c',1,10,1),
                    (app.current_wid(),'answer','ans_keep','c',1,11,2),
                    (app.current_wid(),'approval','appr_job','c',1,1,1),
                    (app.current_wid(),'approval','appr_keep','c',1,2,2);";
            db.seed(&store, &ctx, &fence, seed).await;

            let row = store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_app("c")
                .await
                .unwrap();
            let r = Receiver::from_row(&row).unwrap();
            let root = [7u8; 32];
            let api = Arc::new(Wecom {
                registry: Arc::new(TestRegistry),
                key: WorkspaceCipher::from_root(&root, None).unwrap(),
                vault: VaultKey::from_root(&root, None).unwrap(),
                chat: Arc::new(core_store::domains::conversations::fixture::Local),
                files: Arc::new(crate::domains::attachments::tests::fixture_files(
                    ctx.clone(),
                )),
                approvals: Arc::new(TestApprovals),
                session: "desktop-owner".into(),
                changed: Notify::new(),
                outbound: Notify::new(),
                endpoint: "ws://127.0.0.1:1/ws".into(),
            });
            let state = AppState::new(
                CancellationToken::new(),
                crate::http::Config {
                    core_id: "public".into(),
                    now: std::time::SystemTime::now,
                },
                store.clone(),
                Arc::new(TestAuth(ctx.clone())),
            );
            let run = Arc::new(jobs::Run {
                state,
                context: ctx.clone(),
                fence: fence.clone(),
                stop: CancellationToken::new(),
                phase: jobs::Phase::Tick,
            });

            // A stale receiver snapshot (temporarily mismatched version) must
            // NOT delete any queued items when scanning.
            let mut stale = r.clone();
            stale.version = 999;
            let stale_channel = Channel {
                api: api.clone(),
                run: run.clone(),
                r: stale,
                slots: Arc::new(Semaphore::new(2)),
                downloads: Arc::new(Semaphore::new(2)),
            };
            let (out, mut requests) = mpsc::channel(8);
            let dropped_sends = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let sent_counter = dropped_sends.clone();
            let sink = tokio::spawn(async move {
                while let Some(req) = requests.recv().await {
                    sent_counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    drop(req);
                }
            });
            stale_channel.scan_answers(&out).await.unwrap();
            stale_channel.scan_approvals(&out).await.unwrap();
            let count_after_stale: i64 =
                sqlx::query_scalar("SELECT count(*) FROM app.wecom_queue WHERE wid=$1")
                    .bind(db.wid)
                    .fetch_one(&db.admin)
                    .await
                    .unwrap();
            assert_eq!(count_after_stale, 4);
            assert_eq!(dropped_sends.load(std::sync::atomic::Ordering::SeqCst), 0);

            // Live receiver scans:
            // - Permanently invalid descendant answer/approval (forgotten ancestor)
            //   are removed without sending any frame.
            // - Live answer whose transport send fails (Outcome::NotSent -> retry)
            //   and live approval under active auto-approval review stay queued.
            let live_channel = Channel {
                api,
                run,
                r,
                slots: Arc::new(Semaphore::new(2)),
                downloads: Arc::new(Semaphore::new(2)),
            };
            live_channel.scan_answers(&out).await.unwrap();
            live_channel.scan_approvals(&out).await.unwrap();
            // Directly invoke approval on actively-reviewed item to verify
            // NotFound due to active review never removes the queue entry.
            live_channel.approval(&out, "appr_keep").await.unwrap();
            assert_eq!(dropped_sends.load(std::sync::atomic::Ordering::SeqCst), 1);

            let remaining: Vec<(String, String)> =
                sqlx::query_as("SELECT kind,id FROM app.wecom_queue WHERE wid=$1 ORDER BY kind,id")
                    .bind(db.wid)
                    .fetch_all(&db.admin)
                    .await
                    .unwrap();
            assert_eq!(
                remaining,
                [
                    ("answer".into(), "ans_keep".into()),
                    ("approval".into(), "appr_keep".into()),
                ]
            );
            let outbound_state: String = sqlx::query_scalar(
                "SELECT state FROM app.personal_wecom_outbound WHERE wid=$1 AND source_key='answer:ans_keep'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(outbound_state, "retry");

            drop(out);
            sink.await.unwrap();
        }
        isolated(scenario).await;
    }
}
