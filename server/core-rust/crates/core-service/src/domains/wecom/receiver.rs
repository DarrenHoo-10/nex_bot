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
        // Register the wakeup before scanning so a concurrent `wecom.collect`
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
            tx.lock_workflow().await?;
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
                let cli = storage.references.cli_bytes(&mut tx).await?;
                let ids =
                    files::save(&mut tx, uploads, session, cli, storage.objects.as_ref()).await?;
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
        tx.lock_workflow().await?;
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
            let origin = read.wecom_origin(task).await?.ok_or(CoreError::Forbidden)?;
            if origin["chat_type"] == "group" && row["role"] == "system" {
                "任务执行失败，请在 NexBot 中查看详情".to_string()
            } else {
                read.vault_redact(&self.api.vault, s(&row["content"]))
                    .await?
            }
        };
        let parts = chunks(&content);
        for (i, part) in parts.iter().enumerate() {
            let mut tx = self.write().await?;
            tx.lock_workflow().await?;
            let origin = tx.wecom_allowed(&self.r, task, Some(row)).await?;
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
        tx.lock_workflow().await?;
        let (row, payload) = tx.wecom_approval(id, &self.api.vault).await?;
        if row["status"] != "pending" || row["expires"].as_i64().unwrap_or(0) <= now() {
            return Ok(());
        }
        let origin = tx.wecom_allowed(&self.r, s(&row["task_id"]), None).await?;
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
}
