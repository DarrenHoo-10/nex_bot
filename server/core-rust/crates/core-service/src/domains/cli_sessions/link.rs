use super::*;
use core_domain::domains::{
    cli_sessions::sync::{Advance, Fragments, Round},
    devices::Cli,
};
use tokio::sync::Semaphore;

struct IncomingFrames {
    round: Round,
    synced: bool,
    deferred: Vec<(String, Option<Value>, Value)>,
    lanes: HashMap<String, mpsc::Sender<Value>>,
    slots: Arc<Semaphore>,
}

impl IncomingFrames {
    fn new(round: Round) -> Self {
        Self {
            synced: round.id.is_none(),
            round,
            deferred: Vec::new(),
            lanes: HashMap::new(),
            slots: Arc::new(Semaphore::new(4)),
        }
    }
}

impl Cli for Hub {
    fn online(&self, d: &str, socket: Uuid, capability: Option<&Value>, id: Option<Uuid>) {
        let previous = self
            .links()
            .ok()
            .and_then(|links| links.get(d).map(|l| l.socket));
        if let Some(old_socket) = previous {
            self.offline(d, old_socket);
        }
        let Some(cap) = capability.and_then(CliAgentsCapability::parse) else {
            return;
        };
        let (tx, rx) = mpsc::channel(512);
        let round = Round::new(id, &cap);
        let link = Link {
            socket,
            round: id,
            installed: false,
            ready: false,
            cap,
            tx,
            sessions: HashMap::new(),
            generations: HashMap::new(),
        };
        if let Ok(mut l) = self.links() {
            l.insert(d.into(), link);
            self.0.receipts.send_modify(|n| *n = n.wrapping_add(1));
        }
        let h = self.clone();
        let device = d.to_owned();
        tokio::spawn(async move {
            let _ = h.consume(&device, socket, round, rx).await;
            h.disconnect(&device, socket).await;
        });
    }
    fn offline(&self, d: &str, socket: Uuid) {
        self.close_terms(socket);
        self.cancel_queries(socket);
        if let Ok(mut l) = self.links()
            && l.get(d).is_some_and(|s| s.socket == socket)
        {
            l.remove(d);
            self.0.receipts.send_modify(|n| *n = n.wrapping_add(1));
            self.emit(json!({"type":"offline","deviceId":d,"socket":socket}));
        }
    }
    fn synced(&self, d: &str, round: Uuid) {
        let failed = self.links().ok().and_then(|l| {
            let link = l.get(d).filter(|l| l.round == Some(round))?;
            // The sentinel must be ordered behind all previous frames.
            link.tx.try_send(Value::Null).err().map(|_| link.socket)
        });
        if let Some(socket) = failed {
            let h = self.clone();
            let device = d.to_owned();
            tokio::spawn(async move { h.disconnect(&device, socket).await });
        }
    }
    fn message(
        &self,
        d: &str,
        socket: Uuid,
        text: Option<Value>,
        binary: Option<&[u8]>,
    ) -> Result<()> {
        if !self.current(d, socket) {
            return Ok(());
        }
        if let Some(bytes) = binary {
            return self.binary(d, socket, bytes);
        }
        let Some(v) = text.filter(Value::is_object) else {
            return self.frame_result(Err(CoreError::Invalid));
        };
        if v["type"]
            .as_str()
            .is_some_and(|s| s.starts_with("cli.term."))
        {
            return self.frame_result(self.terminal(d, socket, v));
        }
        if let Some(link) = self.links()?.get(d).filter(|l| l.socket == socket) {
            link.tx.try_send(v).map_err(|_| CoreError::Busy)?
        }
        Ok(())
    }
}
impl Hub {
    fn frame_result(&self, result: Result<()>) -> Result<()> {
        match result {
            Err(
                CoreError::Invalid
                | CoreError::TooLarge
                | CoreError::Conflict
                | CoreError::NotFound,
            ) => {
                self.0
                    .dropped_frames
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(())
            }
            other => other,
        }
    }

    async fn disconnect(&self, d: &str, socket: Uuid) {
        if !self.current(d, socket) {
            return;
        }
        // D04's close is addressed by device. Pin its persisted generation
        // across close so a late lane cannot close a replacement connection.
        let pinned = retry_busy!(async {
            let mut tx = self.write(&self.0.job, &self.call()).await?;
            let current = tx.cli_pin_device(d, socket).await?;
            Ok((tx, current))
        });
        // If the database itself is unavailable, close the current socket
        // rather than leaving a live DCP stream with no consumer.
        if !matches!(pinned, Ok((_, false)))
            && self.current(d, socket)
            && let Ok(g) = self.gateway()
        {
            g.close(d);
        }
        drop(pinned);
        self.offline(d, socket);
    }

    async fn consume(
        &self,
        d: &str,
        socket: Uuid,
        mut round: Round,
        mut rx: mpsc::Receiver<Value>,
    ) -> Result<()> {
        let job = &self.0.job;
        retry_busy!(async {
            let mut tx = self.write(job, &self.call()).await?;
            tx.lock_workflow().await?;
            tx.cli_link(d, socket).await?;
            if !self.current(d, socket) {
                return Ok(());
            }
            tx.commit().await?;
            Ok(())
        })?;
        if let Some(link) = self.links()?.get_mut(d).filter(|l| l.socket == socket) {
            link.installed = true;
        } else {
            return Ok(());
        }
        let page =
            retry_busy!(async { self.0.store.read(job).await?.cli_unknown(d, &round).await })?;
        self.frame(d, socket, round.page(page))?;
        let keys = self
            .0
            .streams
            .lock()
            .map_err(|_| CoreError::Internal)?
            .watchers
            .keys()
            .filter(|k| session_key(k).is_some_and(|(device, _)| device == d))
            .cloned()
            .collect::<Vec<_>>();
        for key in keys {
            let page = self
                .0
                .store
                .read(job)
                .await?
                .cli_page(&key, None, false, &self.0.cipher)
                .await?;
            if self.current(d, socket) {
                self.watch_key(&key, page["epoch"].as_i64())?
            }
        }
        let mut frames = IncomingFrames::new(round);
        let stop = self.0.store.revoked();
        loop {
            let mut v = tokio::select! {_=stop.cancelled()=>break,f=rx.recv()=>match f{Some(v)=>v,None=>break}};
            if !self.current(d, socket) {
                break;
            }
            if v.is_null() {
                for (key, board, event) in frames.deferred.drain(..) {
                    if !self.current(d, socket) {
                        return Ok(());
                    }
                    self.frame_result(retry_busy!(async {
                        let current = self
                            .0
                            .store
                            .read(job)
                            .await?
                            .cli_board_ref(&key)
                            .await?
                            .map(|b| b["id"].clone());
                        if board == current {
                            self.ingest(d, socket, &key, &event).await?;
                        }
                        Ok(())
                    }))?;
                }
                if let Some(l) = self.links()?.get_mut(d).filter(|l| l.socket == socket) {
                    l.ready = true
                }
                frames.synced = true;
                self.send_team_config(d, socket).await?;
                continue;
            }
            pi_time::frame(&mut v);
            self.frame_result(retry_busy!(self.receive_frame(
                d,
                socket,
                &mut frames,
                &mut v
            )))?;
        }
        Ok(())
    }

    async fn receive_frame(
        &self,
        d: &str,
        socket: Uuid,
        frames: &mut IncomingFrames,
        v: &mut Value,
    ) -> Result<()> {
        let IncomingFrames {
            round,
            synced,
            deferred,
            lanes,
            slots,
        } = frames;
        let job = &self.0.job;
        if !self.current(d, socket) {
            return Ok(());
        }
        let kind = string(v, "type")?;
        match kind {
            "cli.sessions" => {
                let seq = v["seq"]
                    .as_i64()
                    .filter(|n| *n >= 0)
                    .ok_or(CoreError::Invalid)?;
                if v["full"] != true && round.seq.is_some_and(|s| s >= seq) {
                    return Ok(());
                }
                let mut tx = self.write(job, &self.call()).await?;
                let team = self.0.teams.get().filter(|_| v["full"] == true);
                tx.lock_workflow().await?;
                tx.cli_connected(d, socket).await?;
                let removes = tx.cli_directory(d, v).await?;
                let accepted = tx.cli_visible_upserts(d, v).await?;
                let orphans = if v["full"] == true {
                    tx.cli_close_orphans(d).await?
                } else {
                    vec![]
                };
                if let Some(hooks) = team {
                    for (key, id) in &orphans {
                        hooks.team_request_closed(&mut tx, key, id).await?;
                    }
                    for (key, id) in tx.cli_held_requests(d).await? {
                        if !hooks.team_approval_held(&mut tx, &key, &id).await? {
                            tx.cli_hold_request(&key, &id, false).await?;
                        }
                    }
                }
                if !self.current(d, socket) {
                    return Ok(());
                }
                tx.commit().await?;
                if self.current(d, socket) {
                    for (key, id) in orphans {
                        self.emit(json!({"type":"request.resolved","id":id,"key":key,"by":"gone"}));
                    }
                }
                let initial = round.seq.is_none() && round.id.is_none();
                round.seq = Some(seq);
                round.directory |= v["full"] == true;
                let mut upserts = vec![];
                if let Some(l) = self.links()?.get_mut(d).filter(|l| l.socket == socket) {
                    if v["full"] == true {
                        l.sessions.clear()
                    }
                    if round.id.is_none() {
                        l.ready = true
                    }
                    for mut s in v["upserts"].as_array().ok_or(CoreError::Invalid)?.clone() {
                        let k =
                            format!("{d}:{}:{}", string(&s, "engine")?, string(&s, "nativeId")?);
                        let Some(extra) = accepted.get(&k) else {
                            continue;
                        };
                        let fields = s.as_object_mut().ok_or(CoreError::Invalid)?;
                        fields.retain(|_, v| !v.is_null());
                        for name in ["hidden", "createdAt", "sortOrder", "accountId"] {
                            fields.remove(name);
                            if let Some(v) = extra.get(name) {
                                fields.insert(name.into(), v.clone());
                            }
                        }
                        s["key"] = json!(k);
                        s["deviceId"] = json!(d);
                        s["online"] = json!(true);
                        l.observe(&k, &s);
                        l.sessions.insert(k, s.clone());
                        upserts.push(s)
                    }
                    for k in &removes {
                        l.sessions.remove(k);
                        l.generations.remove(k);
                        lanes.remove(k);
                    }
                    l.generations.retain(|k, _| l.sessions.contains_key(k));
                    self.0.receipts.send_modify(|n| *n = n.wrapping_add(1));
                }
                if self.current(d, socket) {
                    self.emit(json!({"type":"list.delta","upserts":upserts,"removes":removes}));
                    if initial {
                        self.send_team_config(d, socket).await?;
                    }
                }
            }
            "cli.reconcile.page.done" => {
                let mut next = round.clone();
                if let Some(p) = next.finish_page(v) {
                    let mut tx = self.write(job, &self.call()).await?;
                    tx.cli_connected(d, socket).await?;
                    tx.cli_missing(d, &p.missing).await?;
                    if !self.current(d, socket) {
                        return Ok(());
                    }
                    tx.commit().await?;
                    match p.advance {
                        Advance::Next => {
                            let page = self.0.store.read(job).await?.cli_unknown(d, &next).await?;
                            self.frame(d, socket, next.page(page))?
                        }
                        Advance::Retry(frame) => self.frame(d, socket, frame)?,
                        Advance::Complete => {}
                    }
                    *round = next;
                }
            }
            "cli.sync.done" => {
                let mut next = round.clone();
                if next.finish(v)
                    && let Some(id) = next.id
                {
                    self.gateway()?.cli_synced(d, socket, id)?;
                    *round = next;
                }
            }
            "cli.reply" => {
                if self.resolve_query(socket, v)? {
                    return Ok(());
                }

                let mut tx = self.write(job, &self.call()).await?;
                let team = self.0.teams.get();
                tx.lock_workflow().await?;
                tx.cli_connected(d, socket).await?;
                let op = string(v, "opId")?;
                let bound = if team.is_some() {
                    tx.cli_late_team_effect(op).await?
                } else {
                    None
                };
                let before = tx.cli_op_status(op).await?;
                let key = tx.cli_queue_key(op).await?;
                let valid = tx.cli_reply(d, v, &self.0.cipher).await?;
                let after = tx.cli_op_status(op).await?;
                let card = tx.cli_reply_card(d, op).await?;
                // Triage was already announced at admission. Only a definite
                // rejection reopens the card and needs another publication.
                if before != after && after.as_deref() == Some("succeeded") {
                    tx.cli_close_triage(op).await?;
                }
                if let Some(hooks) = team
                    && before != after
                {
                    if let Some((key, id)) = &card
                        && after.as_deref() != Some("failed")
                    {
                        hooks.team_request_closed(&mut tx, key, id).await?;
                    }
                    if valid
                        && matches!(after.as_deref(), Some("succeeded" | "failed"))
                        && let Some((kind, source)) = bound
                    {
                        hooks.team_receipt_ready(&mut tx, &kind, &source).await?;
                    }
                }
                if !self.current(d, socket) {
                    return Ok(());
                }
                tx.commit().await?;
                round.reply(string(v, "opId")?, valid);
                if let Some((key, id)) = card
                    && before != after
                {
                    if after.as_deref() == Some("failed") {
                        if let Ok(mut read) = self.0.store.read(job).await
                            && let Ok(rows) = read.cli_requests(Some(&key), &self.0.cipher).await
                        {
                            self.emit(json!({"type":"requests","key":key,"requests":rows}));
                        }
                    } else {
                        self.emit(
                            json!({"type":"request.resolved","key":key,"id":id,"by":"nexbot"}),
                        );
                    }
                    let _ = self.publish_summary().await;
                }
                self.0.receipts.send_modify(|n| *n = n.wrapping_add(1));
                if let Some(key) = key {
                    if v["result"]["outcome"] == "interrupted" && before != after {
                        let _ = self.pump(&key).await;
                    }
                    let _ = self.publish_queue(&key).await;
                }
                if valid
                    && before != after
                    && matches!(after.as_deref(), Some("succeeded" | "failed"))
                {
                    self.emit(json!({"type":"settled","opId":v["opId"]}));
                }
            }
            "cli.items" | "cli.turns" | "cli.turn" | "cli.request" | "cli.suggestion" => {
                let key = format!("{d}:{}", string(v, "ref")?);
                split(&key)?;
                if !self
                    .links()?
                    .get(d)
                    .is_some_and(|l| l.sessions.contains_key(&key))
                {
                    return Ok(());
                }
                if kind == "cli.turn" {
                    if *synced {
                        self.ingest(d, socket, &key, v).await?
                    } else {
                        if deferred.len() >= 1024 {
                            return Err(CoreError::Busy);
                        }
                        let board = self
                            .0
                            .store
                            .read(job)
                            .await?
                            .cli_board_ref(&key)
                            .await?
                            .map(|b| b["id"].clone());
                        deferred.push((key, board, v.take()));
                    }
                    return Ok(());
                }
                if !lanes.contains_key(&key) {
                    let (tx, rx) = mpsc::channel(256);
                    lanes.insert(key.clone(), tx);
                    let hub = self.clone();
                    let k = key.clone();
                    let device = d.to_owned();
                    let slots = slots.clone();
                    tokio::spawn(async move {
                        if hub.history(&k, socket, rx, slots).await.is_err() {
                            hub.disconnect(&device, socket).await;
                        }
                    });
                }
                lanes
                    .get(&key)
                    .ok_or(CoreError::Internal)?
                    .try_reserve()
                    .map_err(|_| CoreError::Busy)?
                    .send(v.take());
            }
            "cli.request.resolved" => {
                if !matches!(
                    v["by"].as_str(),
                    Some("terminal" | "gone" | "timeout" | "nexbot")
                ) {
                    return Err(CoreError::Invalid);
                }
                let mut tx = self.write(job, &self.call()).await?;
                let team = self.0.teams.get();
                tx.lock_workflow().await?;
                tx.cli_connected(d, socket).await?;
                if let Some(key) = tx
                    .cli_resolve(string(v, "id")?, d, string(v, "by")?)
                    .await?
                {
                    if let Some(hooks) = team {
                        hooks
                            .team_request_closed(&mut tx, &key, string(v, "id")?)
                            .await?;
                    }
                    if !self.current(d, socket) {
                        return Ok(());
                    }
                    tx.commit().await?;
                    self.emit(
                        json!({"type":"request.resolved","key":key,"id":v["id"],"by":v["by"]}),
                    );
                }
            }
            "cli.team.call" | "cli.todo.call" | "cli.memory.call" | "cli.kb.call"
            | "cli.secret.call" | "cli.accounts" | "cli.auth" => {
                let hub = self.clone();
                let device = d.to_owned();
                let v = v.take();
                tokio::spawn(async move {
                    hub.forward(&device, socket, v).await;
                });
            }
            _ => {}
        }
        Ok(())
    }

    async fn history(
        &self,
        key: &str,
        socket: Uuid,
        mut rx: mpsc::Receiver<Value>,
        slots: Arc<Semaphore>,
    ) -> Result<()> {
        let (d, _) = split(key)?;
        let mut parts = Fragments::default();
        while let Some(mut v) = rx.recv().await {
            let _permit = slots.acquire().await.map_err(|_| CoreError::Busy)?;
            if !self.current(d, socket) {
                break;
            }
            if v["type"] == "cli.items" {
                let assembled = if v["items"].as_array().is_some_and(|a| a.len() <= 200) {
                    parts.push(v)
                } else {
                    Err(CoreError::Invalid)
                };
                v = match assembled {
                    Ok(Some(v)) => v,
                    Ok(None) => continue,
                    Err(e) => {
                        parts = Fragments::default();
                        self.frame_result(Err(e))?;
                        continue;
                    }
                };
            }
            self.frame_result(retry_busy!(async {
                if !self.current(d, socket) {
                    return Ok(());
                }
                match string(&v, "type")? {
                    "cli.items" => {
                        let mut tx = self.write(&self.0.job, &self.call()).await?;
                        tx.cli_connected(d, socket).await?;
                        // Keep the original locators across lock-timeout retries.
                        let mut mapped = v.clone();
                        Self::resolve_history_images(&mut tx, key, &mut mapped).await?;
                        tx.cli_bind_pastes(key, &mut mapped, &self.0.cipher).await?;
                        if !tx.cli_history(key, &mapped, &self.0.cipher).await?
                            || !self.current(d, socket)
                        {
                            return Ok(());
                        }
                        tx.commit().await?;
                        v = mapped;
                        if v["items"]
                            .as_array()
                            .is_some_and(|items| items.iter().any(|x| x["kind"] == "user"))
                        {
                            let _ = self.publish_queue(key).await;
                        }
                        v["type"] = json!("items");
                    }
                    "cli.suggestion" => return self.native_suggestion(key, socket, &v).await,
                    _ => return self.ingest(d, socket, key, &v).await,
                }
                if self.current(d, socket) {
                    v["key"] = json!(key);
                    self.emit(v.take());
                }
                Ok(())
            }))?;
        }
        Ok(())
    }

    async fn ingest(&self, d: &str, socket: Uuid, key: &str, v: &Value) -> Result<()> {
        let job = &self.0.job;
        let mut tx = self.write(job, &self.call()).await?;
        tx.lock_workflow().await?;
        tx.cli_connected(d, socket).await?;
        if v["type"] == "cli.turns" {
            tx.cli_event(key, v, &self.0.cipher, "", "").await?;
            if !self.current(d, socket) {
                return Ok(());
            }
            tx.commit().await?;
            return Ok(());
        }
        if v["type"] == "cli.request" {
            let created = tx.cli_event(key, v, &self.0.cipher, "", "").await?;
            let mut held = false;
            if let Some(expires) = created
                && let Some(hooks) = self.0.teams.get()
            {
                let mut req = http::select(
                    v,
                    &[
                        "id",
                        "kind",
                        "tool",
                        "summary",
                        "detail",
                        "trust",
                        "always",
                        "sensitive",
                    ],
                );
                req["key"] = json!(key);
                req["expiresAt"] = json!(expires);
                held = hooks.team_request_created(&mut tx, key, &req).await?;
                if held {
                    tx.cli_hold_request(key, string(v, "id")?, true).await?;
                }
            }
            if !self.current(d, socket) {
                return Ok(());
            }
            tx.commit().await?;
            if created.is_some() && !held && self.current(d, socket) {
                let requests = self
                    .0
                    .store
                    .read(job)
                    .await?
                    .cli_requests(Some(key), &self.0.cipher)
                    .await?;
                self.emit(json!({"type":"requests","key":key,"requests":requests}));
            }
            return Ok(());
        }
        let g = self.gateway()?;
        if v["type"] == "cli.turn"
            && (!self.current(d, socket) || !tx.cli_accept_end(key, v).await?)
        {
            return Ok(());
        }
        tx.cli_event(key, v, &self.0.cipher, &g.owner.workspace, &g.owner.user)
            .await?;
        if v["type"] == "cli.turn" {
            self.0.ext.turn(&mut tx, key, v).await?;
            tx.cli_plan_turn(key, v, &self.0.cipher).await?;
        }
        if !self.current(d, socket) {
            return Ok(());
        }
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "link_tests.rs"]
mod tests;
