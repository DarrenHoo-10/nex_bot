use super::*;
use core_domain::domains::{
    cli_sessions::sync::{Advance, Fragments, Round},
    devices::Cli,
};
use tokio::sync::Semaphore;

impl Cli for Hub {
    fn online(&self, d: &str, socket: Uuid, capability: Option<&Value>, id: Option<Uuid>) {
        let Some(cap) = capability.and_then(CliAgentsCapability::parse) else {
            if let Ok(mut l) = self.links() {
                l.remove(d);
            }
            return;
        };
        let (tx, rx) = mpsc::channel(512);
        let round = Round::new(id, &cap);
        let link = Link {
            socket,
            round: id,
            ready: false,
            cap,
            tx,
            sessions: HashMap::new(),
        };
        if let Ok(mut l) = self.links() {
            l.insert(d.into(), link);
        }
        let h = self.clone();
        let device = d.to_owned();
        tokio::spawn(async move {
            if h.consume(&device, socket, round, rx).await.is_err() && h.current(&device, socket) {
                h.offline(&device, socket);
            }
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
        if let Ok(mut l) = self.links()
            && let Some(link) = l.get_mut(d).filter(|l| l.round == Some(round))
        {
            // A private sentinel orders sync completion behind all earlier DCP frames.
            if link.tx.try_send(Value::Null).is_err() {
                l.remove(d);
            }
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
        let v = text.filter(Value::is_object).ok_or(CoreError::Invalid)?;
        if v["type"]
            .as_str()
            .is_some_and(|s| s.starts_with("cli.term."))
        {
            return self.terminal(d, socket, v);
        }
        if let Some(link) = self.links()?.get(d).filter(|l| l.socket == socket) {
            link.tx.try_send(v).map_err(|_| CoreError::Busy)?
        }
        Ok(())
    }
}
impl Hub {
    async fn consume(
        &self,
        d: &str,
        socket: Uuid,
        mut round: Round,
        mut rx: mpsc::Receiver<Value>,
    ) -> Result<()> {
        let job = &self.0.job;
        let mut tx = self.write(job, &self.call()).await?;
        tx.cli_link(d, socket).await?;
        if !self.current(d, socket) {
            return Ok(());
        }
        tx.commit().await?;
        let page = self.0.store.read(job).await?.cli_unknown(d, &round).await?;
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
        let mut deferred = Vec::<(String, Option<Value>, Value)>::new();
        let mut synced = round.id.is_none();
        let mut lanes = HashMap::<String, mpsc::Sender<Value>>::new();
        let slots = Arc::new(Semaphore::new(4));
        let stop = self.0.store.revoked();
        loop {
            let mut v = tokio::select! {_=stop.cancelled()=>break,f=rx.recv()=>match f{Some(v)=>v,None=>break}};
            if !self.current(d, socket) {
                break;
            }
            if v.is_null() {
                for (key, board, event) in deferred.drain(..) {
                    if !self.current(d, socket) {
                        return Ok(());
                    }
                    let current = self
                        .0
                        .store
                        .read(job)
                        .await?
                        .cli_board_ref(&key)
                        .await?
                        .map(|b| b["id"].clone());
                    if board == current {
                        self.ingest(d, socket, &key, event).await?;
                    }
                }
                if let Some(l) = self.links()?.get_mut(d).filter(|l| l.socket == socket) {
                    l.ready = true
                }
                synced = true;
                continue;
            }
            pi_time::frame(&mut v);
            let kind = string(&v, "type")?;
            match kind {
                "cli.sessions" => {
                    let seq = v["seq"]
                        .as_i64()
                        .filter(|n| *n >= 0)
                        .ok_or(CoreError::Invalid)?;
                    if v["full"] != true && round.seq.is_some_and(|s| s >= seq) {
                        continue;
                    }
                    let mut tx = self.write(job, &self.call()).await?;
                    tx.cli_connected(d, socket).await?;
                    let removes = tx.cli_directory(d, &v).await?;
                    let accepted = tx.cli_visible_upserts(d, &v).await?;
                    tx.commit().await?;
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
                            let k = format!(
                                "{d}:{}:{}",
                                string(&s, "engine")?,
                                string(&s, "nativeId")?
                            );
                            if !accepted.contains(&k) {
                                continue;
                            }
                            s["key"] = json!(k);
                            s["deviceId"] = json!(d);
                            s["online"] = json!(true);
                            s["hidden"] = json!(false);
                            l.sessions.insert(k, s.clone());
                            upserts.push(s)
                        }
                        for k in &removes {
                            l.sessions.remove(k);
                            lanes.remove(k);
                        }
                    }
                    self.emit(json!({"type":"list.delta","upserts":upserts,"removes":removes}));
                }
                "cli.reconcile.page.done" => {
                    if let Some(p) = round.finish_page(&v) {
                        let mut tx = self.write(job, &self.call()).await?;
                        tx.cli_connected(d, socket).await?;
                        tx.cli_missing(d, &p.missing).await?;
                        tx.commit().await?;
                        match p.advance {
                            Advance::Next => {
                                let page =
                                    self.0.store.read(job).await?.cli_unknown(d, &round).await?;
                                self.frame(d, socket, round.page(page))?
                            }
                            Advance::Retry(frame) => self.frame(d, socket, frame)?,
                            Advance::Complete => {}
                        }
                    }
                }
                "cli.sync.done" => {
                    if round.finish(&v)
                        && let Some(id) = round.id
                    {
                        self.gateway()?.cli_synced(d, socket, id)?
                    }
                }
                "cli.reply" => {
                    if self.resolve_query(socket, &v)? {
                        continue;
                    }

                    let mut tx = self.write(job, &self.call()).await?;
                    tx.cli_connected(d, socket).await?;
                    let op = string(&v, "opId")?;
                    let before = tx.cli_op_status(op).await?;
                    let key = tx.cli_queue_key(op).await?;
                    let valid = tx.cli_reply(d, &v, &self.0.cipher).await?;
                    let after = tx.cli_op_status(op).await?;
                    tx.commit().await?;
                    round.reply(string(&v, "opId")?, valid);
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
                    let key = format!("{d}:{}", string(&v, "ref")?);
                    split(&key)?;
                    if !self
                        .links()?
                        .get(d)
                        .is_some_and(|l| l.sessions.contains_key(&key))
                    {
                        continue;
                    }
                    if kind == "cli.turn" {
                        if synced {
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
                            deferred.push((key, board, v));
                        }
                        continue;
                    }
                    if !lanes.contains_key(&key) {
                        let (tx, rx) = mpsc::channel(256);
                        lanes.insert(key.clone(), tx);
                        let hub = self.clone();
                        let k = key.clone();
                        let slots = slots.clone();
                        tokio::spawn(async move {
                            if hub.history(k, socket, rx, slots).await.is_err() {
                                eprintln!("CLI history lane closed")
                            }
                        });
                    }
                    lanes
                        .get(&key)
                        .ok_or(CoreError::Internal)?
                        .try_send(v)
                        .map_err(|_| CoreError::Busy)?;
                }
                "cli.request.resolved" => {
                    let mut tx = self.write(job, &self.call()).await?;
                    tx.cli_connected(d, socket).await?;
                    if let Some(key) = tx
                        .cli_resolve(string(&v, "id")?, d, string(&v, "by")?)
                        .await?
                    {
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
                    let is_call = kind.ends_with(".call");
                    if is_call {
                        let key = format!("{d}:{}", string(&v, "ref")?);
                        if !self.links()?.get(d).is_some_and(|l| {
                            l.ready
                                && l.sessions
                                    .get(&key)
                                    .is_some_and(|s| s["state"] != "stopped")
                        }) {
                            continue;
                        }
                    }
                    let reply = kind.replace(".call", ".result");
                    tokio::spawn(async move {
                        if !hub.current(&device, socket) {
                            return;
                        }
                        let call_id = v["callId"].clone();
                        let result = hub.0.ext.handle(&device, socket, v).await;
                        if is_call && hub.current(&device, socket) {
                            let mut r = result
                                .ok()
                                .filter(Value::is_object)
                                .unwrap_or(json!({"ok":false,"error":"操作失败"}));
                            r["type"] = json!(reply);
                            r["callId"] = call_id;
                            let _ = hub.frame(&device, socket, r);
                        }
                    });
                }
                _ => {}
            }
        }
        Ok(())
    }
    async fn history(
        &self,
        key: String,
        socket: Uuid,
        mut rx: mpsc::Receiver<Value>,
        slots: Arc<Semaphore>,
    ) -> Result<()> {
        let (d, _) = split(&key)?;
        let mut parts = Fragments::default();
        while let Some(v) = rx.recv().await {
            let _permit = slots.acquire().await.map_err(|_| CoreError::Busy)?;
            if !self.current(d, socket) {
                break;
            }
            let mut v = match string(&v, "type")? {
                "cli.items" => {
                    if v["items"].as_array().is_none_or(|a| a.len() > 200) {
                        continue;
                    }
                    let Some(mut v) = parts.push(v)? else {
                        continue;
                    };
                    let mut tx = self.write(&self.0.job, &self.call()).await?;
                    tx.cli_connected(d, socket).await?;
                    tx.cli_bind_pastes(&key, &mut v, &self.0.cipher).await?;
                    if !tx.cli_history(&key, &v, &self.0.cipher).await? {
                        continue;
                    }
                    tx.commit().await?;
                    if v["items"]
                        .as_array()
                        .is_some_and(|items| items.iter().any(|x| x["kind"] == "user"))
                    {
                        let _ = self.publish_queue(&key).await;
                    }
                    v["type"] = json!("items");
                    v
                }
                "cli.suggestion" => {
                    let mut v = v;
                    v["type"] = json!("suggestion");
                    v
                }
                _ => {
                    self.ingest(d, socket, &key, v).await?;
                    continue;
                }
            };
            v["key"] = json!(key);
            self.emit(v);
        }
        Ok(())
    }
}

impl Hub {
    async fn ingest(&self, d: &str, socket: Uuid, key: &str, v: Value) -> Result<()> {
        let job = &self.0.job;
        let mut tx = self.write(job, &self.call()).await?;
        tx.lock_workflow().await?;
        tx.cli_connected(d, socket).await?;
        let g = self.gateway()?;
        if v["type"] == "cli.turn"
            && (!self.current(d, socket) || !tx.cli_accept_end(key, &v).await?)
        {
            return Ok(());
        }
        tx.cli_event(key, &v, &self.0.cipher, &g.owner.workspace, &g.owner.user)
            .await?;
        if v["type"] == "cli.turn" {
            self.0.ext.turn(&mut tx, key, &v).await?;
            tx.cli_plan_turn(key, &v, &self.0.cipher).await?;
        }
        tx.commit().await?;
        if v["type"] == "cli.request" {
            let requests = self
                .0
                .store
                .read(job)
                .await?
                .cli_requests(Some(key), &self.0.cipher)
                .await?;
            self.emit(json!({"type":"requests","key":key,"requests":requests}));
        }
        Ok(())
    }
}
