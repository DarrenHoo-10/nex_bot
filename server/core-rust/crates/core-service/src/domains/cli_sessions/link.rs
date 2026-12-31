use super::*;
use core_domain::domains::{
    cli_sessions::sync::{Advance, Fragments, Round},
    devices::Cli,
};
use tokio::sync::Semaphore;

// Bounded retry window for transient DB contention/timeouts on live CLI
// socket operations so brief PG pressure does not kick healthy devices off.
const CONSUME_RETRY_WINDOW: Duration = Duration::from_secs(8);

// Construct a fresh future per attempt so large history frames can be
// borrowed mutably across retries without cloning their contents.
macro_rules! retry_connected {
    ($hub:expr,$device:expr,$socket:expr,$until:expr,$work:expr) => {{
        let until: Option<Instant> = $until;
        let stop = $hub.0.store.revoked();
        let mut delay = Duration::from_millis(25);
        loop {
            if !$hub.current($device, $socket) || stop.is_cancelled() {
                break Err(CoreError::Conflict);
            }
            match ($work).await {
                Err(CoreError::Busy | CoreError::Timeout)
                    if until.is_none_or(|at| Instant::now() < at) =>
                {
                    tokio::select! {
                        _=stop.cancelled()=>break Err(CoreError::Conflict),
                        _=tokio::time::sleep(delay)=>{}
                    }
                    delay = (delay * 2).min(Duration::from_millis(500));
                }
                result => break result,
            }
        }
    }};
}

// Match the device's recent-resolution window. A terminal answer can
// cancel creation while the worker is still waiting for a database lock.
struct RecentResolution {
    id: String,
    provisional: bool,
}

#[derive(Default, Clone)]
struct Resolutions(Arc<Mutex<std::collections::VecDeque<RecentResolution>>>);
impl Resolutions {
    fn remember(&self, id: &str) -> Result<()> {
        self.record(id, false)
    }
    fn record(&self, id: &str, provisional: bool) -> Result<()> {
        let mut recent = self.0.lock().map_err(|_| CoreError::Internal)?;
        if provisional && recent.iter().any(|entry| entry.id == id) {
            return Ok(());
        }
        recent.retain(|entry| entry.id != id);
        recent.push_back(RecentResolution {
            id: id.to_owned(),
            provisional,
        });
        if recent.len() > 512 {
            recent.pop_front();
        }
        Ok(())
    }
    // A different card can have been committed while a snapshot of this
    // session was in flight. Order the final filter and broadcast against
    // remember(), including resolutions coming from the reply reader.
    fn publish(
        &self,
        hub: &Hub,
        key: &str,
        mut rows: Vec<Value>,
        rejected: Option<&str>,
    ) -> Result<()> {
        let mut recent = self.0.lock().map_err(|_| CoreError::Internal)?;
        if let Some(id) = rejected {
            recent.retain(|entry| !entry.provisional || entry.id != id);
        }
        rows.retain(|row| !recent.iter().any(|entry| row["id"] == entry.id.as_str()));
        hub.emit(json!({"type":"requests","key":key,"requests":rows}));
        Ok(())
    }

    fn contains(&self, id: &str) -> Result<bool> {
        Ok(self
            .0
            .lock()
            .map_err(|_| CoreError::Internal)?
            .iter()
            .any(|entry| entry.id == id))
    }
}

enum Approval {
    Create(String, Value),
    Resolve(Value),
}
struct Approvals {
    tx: mpsc::Sender<Approval>,
    resolved: Resolutions,
    _worker: tokio::task::JoinHandle<()>,
}

impl Approvals {
    fn start(hub: Hub, device: String, socket: Uuid) -> Self {
        let (tx, mut rx) = mpsc::channel(256);
        let resolved = Resolutions::default();
        let recent = resolved.clone();
        let worker = tokio::spawn(async move {
            while let Some(work) = rx.recv().await {
                if !hub.current(&device, socket) {
                    break;
                }
                let result = match work {
                    Approval::Create(key, frame) => {
                        retry_connected!(
                            hub,
                            &device,
                            socket,
                            None,
                            hub.create_approval(&device, socket, &key, &frame, &recent)
                        )
                    }
                    Approval::Resolve(frame) => hub.resolve_approval(&device, socket, &frame).await,
                };
                if hub.frame_result(result).is_err() {
                    hub.disconnect(&device, socket);
                    break;
                }
            }
        });
        Self {
            tx,
            resolved,
            _worker: worker,
        }
    }

    #[cfg(test)]
    async fn finish(self) -> Result<()> {
        drop(self.tx);
        self._worker.await.map_err(|_| CoreError::Internal)
    }
}

struct DeferredTurn {
    key: String,
    board: Option<Value>,
    generation: Option<Uuid>,
    event: Value,
}

struct IncomingFrames {
    round: Round,
    // Keep the full frame's evidence even when the missing page arrives later.
    directory: HashMap<String, (String, bool)>,
    synced: bool,
    deferred: Vec<DeferredTurn>,
    lanes: HashMap<String, mpsc::Sender<Value>>,
    slots: Arc<Semaphore>,
    approvals: Option<Approvals>,
}

impl IncomingFrames {
    fn new(round: Round) -> Self {
        Self {
            directory: HashMap::new(),
            synced: round.id.is_none(),
            round,
            deferred: Vec::new(),
            lanes: HashMap::new(),
            slots: Arc::new(Semaphore::new(4)),
            approvals: None,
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
            meta: DeviceMeta::default(),
            tx,
            sessions: HashMap::new(),
            generations: HashMap::new(),
            review_generations: HashMap::new(),
            turns: HashMap::new(),
        };
        if let Ok(mut l) = self.links() {
            l.insert(d.into(), link);
            self.0.receipts.send_modify(|n| *n = n.wrapping_add(1));
        }
        let h = self.clone();
        let device = d.to_owned();
        tokio::spawn(async move {
            if let Err(error) = h.consume(&device, socket, round, rx).await
                && h.current(&device, socket)
            {
                eprintln!(
                    "WARN: CLI device lane disconnected after error ({:?})",
                    error.public().code
                );
            }
            h.disconnect(&device, socket);
        });
    }
    fn offline(&self, d: &str, socket: Uuid) {
        self.close_terms(socket);
        self.cancel_queries(socket);
        let removed = if let Ok(mut l) = self.links()
            && l.get(d).is_some_and(|s| s.socket == socket)
        {
            l.remove(d);
            true
        } else {
            false
        };
        if removed {
            self.clear_device_fresh_auto_context(d, socket);
            self.0.receipts.send_modify(|n| *n = n.wrapping_add(1));
            self.emit(json!({"type":"offline","deviceId":d,"socket":socket}));
            self.overview_device_offline(d);
        }
    }
    fn synced(&self, d: &str, round: Uuid) {
        let failed = self.links().ok().and_then(|l| {
            let link = l.get(d).filter(|l| l.round == Some(round))?;
            // The sentinel must be ordered behind all previous frames.
            link.tx.try_send(Value::Null).err().map(|_| link.socket)
        });
        if let Some(socket) = failed {
            self.disconnect(d, socket);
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
                | CoreError::InputMismatch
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

    fn disconnect(&self, d: &str, socket: Uuid) {
        if !self.current(d, socket) {
            return;
        }
        // DCP can replace its socket before the next CLI hello. Gateway
        // compares and closes under one lock, even if the store is offline.
        if let Ok(gateway) = self.gateway() {
            gateway.close_socket(d, socket);
        }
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
        retry_connected!(
            self,
            d,
            socket,
            Some(Instant::now() + CONSUME_RETRY_WINDOW),
            async {
                let mut tx = self.write(job, &self.call()).await?;
                tx.cli_link(d, socket).await?;
                if !self.current(d, socket) {
                    return Ok(());
                }
                tx.commit().await?;
                Ok(())
            }
        )?;
        if let Some(link) = self.links()?.get_mut(d).filter(|l| l.socket == socket) {
            link.installed = true;
        } else {
            return Ok(());
        }
        self.refresh_device_meta(d, socket).await;
        if let Ok(devices) = self.devices(job).await {
            self.emit(json!({"type":"list.delta","upserts":[],"removes":[],"devices":devices}));
        }
        let page = retry_connected!(
            self,
            d,
            socket,
            Some(Instant::now() + CONSUME_RETRY_WINDOW),
            async { self.0.store.read(job).await?.cli_unknown(d, &round).await }
        )?;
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
            let epoch = retry_connected!(
                self,
                d,
                socket,
                Some(Instant::now() + CONSUME_RETRY_WINDOW),
                async {
                    self.0
                        .store
                        .read(job)
                        .await?
                        .cli_history_epoch(&key)
                        .await
                }
            )?;
            self.watch_socket(&key, socket, epoch)?;
        }
        let mut frames = IncomingFrames::new(round);
        let stop = self.0.store.revoked();
        loop {
            let mut v = tokio::select! {_=stop.cancelled()=>break,f=rx.recv()=>match f{Some(v)=>v,None=>break}};
            if !self.current(d, socket) {
                break;
            }
            if v.is_null() {
                for DeferredTurn {
                    key,
                    board,
                    generation,
                    event,
                } in frames.deferred.drain(..)
                {
                    if !self.current(d, socket) || stop.is_cancelled() {
                        return Ok(());
                    }
                    let result = retry_connected!(
                        self,
                        d,
                        socket,
                        Some(Instant::now() + CONSUME_RETRY_WINDOW),
                        async {
                            let current = self
                                .0
                                .store
                                .read(job)
                                .await?
                                .cli_board_ref(&key)
                                .await?
                                .map(|b| b["id"].clone());
                            if board == current
                                && self.links()?.get(d).is_some_and(|l| {
                                    l.socket == socket
                                        && l.sessions.contains_key(&key)
                                        && l.generations.get(&key).copied() == generation
                                })
                            {
                                self.ingest(d, socket, &key, &event).await?;
                            }
                            Ok(())
                        }
                    );
                    if !self.current(d, socket) || stop.is_cancelled() {
                        return Ok(());
                    }
                    self.frame_result(result)?;
                }
                if let Some(l) = self.links()?.get_mut(d).filter(|l| l.socket == socket) {
                    l.ready = true
                }
                frames.synced = true;
                self.overview_device_ready(d).await;
                self.send_team_config(d, socket).await?;
                continue;
            }
            pi_time::frame(&mut v);
            // External receipts already have the common bounded registration
            // policy. Never put an entire transport handler in its retry loop.
            let result = if matches!(
                v["type"].as_str(),
                Some("cli.reply" | "cli.request.resolved")
            ) {
                self.receive_frame(d, socket, &mut frames, &mut v).await
            } else {
                retry_connected!(
                    self,
                    d,
                    socket,
                    Some(Instant::now() + CONSUME_RETRY_WINDOW),
                    self.receive_frame(d, socket, &mut frames, &mut v)
                )
            };
            if !self.current(d, socket) || stop.is_cancelled() {
                break;
            }
            self.frame_result(result)?;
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
            directory,
            synced,
            deferred,
            lanes,
            slots,
            approvals,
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
                let frame = core_store::domains::cli_sessions::PreparedDirectory::parse(d, v)?;
                let team = self.0.teams.get().filter(|_| v["full"] == true);
                let mut tx = self.write(job, &self.call()).await?;
                let removes = tx.apply_directory_frame(frame, socket).await?;
                let accepted = tx.cli_visible_upserts(d, v).await?;
                let mut full = None;
                let mut repaired = vec![];
                let mut orphans = if v["full"] == true {
                    let mut evidence = HashMap::new();
                    for session in v["upserts"].as_array().ok_or(CoreError::Invalid)? {
                        let key = format!(
                            "{d}:{}:{}",
                            string(session, "engine")?,
                            string(session, "nativeId")?
                        );
                        evidence.insert(
                            key,
                            (
                                string(session, "state")?.to_owned(),
                                session["archived"] == true,
                            ),
                        );
                    }
                    tx.cli_reconcile_changes(d, socket, &evidence, &self.0.cipher)
                        .await?;
                    full = Some(evidence);
                    repaired = tx.cli_reconcile_codex_answers(d).await?;
                    tx.cli_close_orphans(d).await?
                } else {
                    vec![]
                };
                let mut unheld_any = false;
                if let Some(hooks) = team {
                    for (key, id, _) in &repaired {
                        hooks.team_request_closed(&mut tx, key, id).await?;
                    }
                    for (key, id) in &orphans {
                        hooks.team_request_closed(&mut tx, key, id).await?;
                    }
                    for (key, id) in tx.cli_held_requests(d).await? {
                        if !hooks.team_approval_held(&mut tx, &key, &id).await? {
                            tx.cli_hold_request(&key, &id, false).await?;
                            unheld_any = true;
                        }
                    }
                }
                if !self.current(d, socket) {
                    return Ok(());
                }
                tx.commit().await?;
                if self.current(d, socket) {
                    for (key, id) in &orphans {
                        self.emit(json!({"type":"request.resolved","id":id,"key":key,"by":"gone"}));
                    }
                    for (key, id, by) in repaired {
                        if let Some(lane) = approvals.as_ref() {
                            lane.resolved.remember(&id)?;
                        }
                        self.emit(json!({"type":"request.resolved","id":id,"key":key,"by":by}));
                        orphans.push((key, id));
                    }
                }
                let initial = round.seq.is_none() && round.id.is_none();
                round.seq = Some(seq);
                if let Some(evidence) = full {
                    *directory = evidence;
                    round.directory = true;
                }
                let mut upserts = vec![];
                let mut samples = vec![];
                let mut overview_upserts = vec![];
                let mut disqualified_auto_context = vec![];
                if let Some(l) = self.links()?.get_mut(d).filter(|l| l.socket == socket) {
                    let mut previous = if v["full"] == true {
                        std::mem::take(&mut l.sessions)
                    } else {
                        HashMap::new()
                    };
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
                        // The native key may survive an ownership change. Keep
                        // its proof out of the public directory and invalidate
                        // callbacks still waiting on the previous generation.
                        let binding = fields.shift_remove("teamBindingId");
                        let binding = binding.as_ref().and_then(Value::as_str).filter(|id| {
                            l.cap.has("team") && l.cap.has("teamResumeV1") && team_binding_id(id)
                        });
                        if l.meta.team_bindings.get(&k).map(String::as_str) != binding {
                            l.generations.remove(&k);
                            l.review_generations.remove(&k);
                            if let Some(id) = binding {
                                l.meta.team_bindings.insert(k.clone(), id.to_owned());
                            } else {
                                l.meta.team_bindings.remove(&k);
                            }
                        }
                        if let Some(raw) = fields.shift_remove("telemetry")
                            && let Some(sample) = stream::telemetry(&raw)
                        {
                            fields.insert("telemetry".into(), sample);
                        }
                        for name in ["hidden", "createdAt", "sortOrder", "accountId"] {
                            fields.remove(name);
                            if let Some(v) = extra.get(name) {
                                fields.insert(name.into(), v.clone());
                            }
                        }
                        fields.remove("permissionsUnknown");
                        for name in ["permissions", "effort"] {
                            if name == "permissions" && extra["permissionsUnknown"] == true {
                                fields.remove(name);
                            } else if let Some(v) = extra.get(name) {
                                fields.insert(name.into(), v.clone());
                            }
                        }
                        s["key"] = json!(k);
                        s["deviceId"] = json!(d);
                        s["online"] = json!(true);
                        overview_upserts.push((
                            k.clone(),
                            OverviewSessionState::parse(s["state"].as_str().unwrap_or("")),
                            extra["hidden"] == true,
                        ));
                        l.turns
                            .insert(k.clone(), extra["turn"].as_i64().unwrap_or_default());
                        l.observe(&k, &s);
                        if auto_context::live_session_disqualified(&s) {
                            disqualified_auto_context.push(k.clone());
                        }
                        let old = l
                            .sessions
                            .insert(k.clone(), s.clone())
                            .or_else(|| previous.remove(&k));
                        stream::directory_update(&k, old, s, &mut upserts, &mut samples);
                    }
                    for k in &removes {
                        l.sessions.remove(k);
                        l.generations.remove(k);
                        l.review_generations.remove(k);
                        lanes.remove(k);
                    }
                    l.generations.retain(|k, _| l.sessions.contains_key(k));
                    l.review_generations
                        .retain(|k, _| l.sessions.contains_key(k));
                    l.turns.retain(|k, _| l.sessions.contains_key(k));
                    l.meta
                        .team_bindings
                        .retain(|k, _| l.sessions.contains_key(k));
                    self.0.receipts.send_modify(|n| *n = n.wrapping_add(1));
                }
                for k in &removes {
                    self.forget_fresh_auto_context(k);
                }
                for k in &disqualified_auto_context {
                    self.forget_fresh_auto_context(k);
                }
                if self.current(d, socket) {
                    self.overview_directory_updated(
                        d,
                        v["full"] == true,
                        &overview_upserts,
                        &removes,
                        &orphans,
                        unheld_any,
                    )
                    .await;
                    if !samples.is_empty() {
                        let streams = self.0.streams.lock().map_err(|_| CoreError::Internal)?;
                        for sample in samples {
                            if streams.watchers.contains_key(string(&sample, "key")?) {
                                self.emit(sample);
                            }
                        }
                    }
                    if !initial && upserts.is_empty() && removes.is_empty() {
                        return Ok(());
                    }
                    if !upserts.is_empty() {
                        let _ = self.enrich_session_list(job, &mut upserts).await;
                    }
                    let mut delta =
                        json!({"type":"list.delta","upserts":upserts,"removes":removes});
                    if initial && let Ok(devices) = self.devices(job).await {
                        delta["devices"] = json!(devices);
                    }
                    self.emit(delta);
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
                    if next.directory && !p.missing.is_empty() {
                        tx.cli_reconcile_changes(d, socket, directory, &self.0.cipher)
                            .await?;
                    }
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

                let fence = job.claim(&self.0.store, &self.call()).await?;
                let RecordedReply {
                    valid,
                    status,
                    changed,
                    queue: key,
                    card,
                    card_resolved_by,
                    session_settings,
                } = self
                    .0
                    .store
                    .register_result(
                        job,
                        &fence,
                        &DeviceReply {
                            observation: Uuid::new_v4(),
                            device: d,
                            socket,
                            frame: v,
                            cipher: &self.0.cipher,
                            teams: self.team_receipts(),
                        },
                    )
                    .await?;
                if !self.current(d, socket) {
                    return Ok(());
                }
                round.reply(string(v, "opId")?, valid);
                if !changed && key.is_none() {
                    // A retry after an ambiguous COMMIT can still wake waiters.
                    self.0.receipts.send_modify(|n| *n = n.wrapping_add(1));
                    return Ok(());
                }
                if let Some((key, id)) = card
                    && changed
                {
                    if let Some(by) = card_resolved_by {
                        if let Some(lane) = approvals.as_ref() {
                            lane.resolved
                                .record(&id, status == "unknown" && by == "nexbot")?;
                        }
                        self.emit(json!({"type":"request.resolved","key":key,"id":id,"by":by}));
                        self.overview_remove_cli_request(&key, &id).await;
                    } else {
                        // A definitive refusal can reopen an uncertain answer.
                        self.overview_mark_requests_dirty();
                        if let Ok(mut read) = self.0.store.read(job).await
                            && let Ok(rows) = read.cli_requests(Some(&key), &self.0.cipher).await
                        {
                            if let Some(lane) = approvals.as_ref() {
                                lane.resolved.publish(self, &key, rows, Some(&id))?;
                            } else {
                                self.emit(json!({"type":"requests","key":key,"requests":rows}));
                            }
                        }
                    }
                    let _ = self.publish_summary().await;
                }
                self.0.receipts.send_modify(|n| *n = n.wrapping_add(1));
                if let Some(key) = key {
                    if v["result"]["outcome"] == "interrupted" && changed {
                        let _ = self.pump(&key).await;
                    }
                    let _ = self.publish_queue(&key).await;
                }
                if valid && changed && matches!(status.as_str(), "succeeded" | "failed") {
                    if status == "succeeded"
                        && let Some((target_key, settings)) = session_settings
                    {
                        let updated = {
                            let mut links = self.links()?;
                            links
                                .get_mut(d)
                                .filter(|l| l.socket == socket)
                                .and_then(|l| {
                                    let mut next = l.sessions.get(&target_key)?.clone();
                                    let mut dirty = false;
                                    if let CliSessionPermission::Recorded(mode) =
                                        settings.permissions
                                    {
                                        if next.get("permissions").and_then(Value::as_str)
                                            != Some(mode.as_str())
                                        {
                                            next["permissions"] = json!(mode);
                                            dirty = true;
                                        }
                                    }
                                    if let Some(eff) = settings.effort {
                                        if next.get("effort").and_then(Value::as_str)
                                            != Some(eff.as_str())
                                        {
                                            next["effort"] = json!(eff);
                                            dirty = true;
                                        }
                                    }
                                    if !dirty {
                                        return None;
                                    }
                                    l.observe(&target_key, &next);
                                    l.sessions.insert(target_key, next.clone());
                                    Some(next)
                                })
                        };
                        if let Some(mut view) = updated {
                            let _ = self.enrich_session_list(job, std::slice::from_mut(&mut view)).await;
                            self.emit(json!({"type":"list.delta","upserts":[view],"removes":[]}));
                        }
                    }
                    if status == "succeeded"
                        && (v["result"]["ref"].as_str().and_then(session_ref).is_some()
                            || v["result"]["key"].is_string())
                    {
                        self.overview_mark_workbench_dirty();
                        self.sync_overview_best_effort(job).await;
                    }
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
                if kind == "cli.request" {
                    let lane = approvals
                        .get_or_insert_with(|| Approvals::start(self.clone(), d.into(), socket));
                    let permit = lane.tx.reserve().await.map_err(|_| CoreError::Internal)?;
                    permit.send(Approval::Create(key, v.take()));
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
                        let generation = self
                            .links()?
                            .get(d)
                            .and_then(|l| l.generations.get(&key).copied());
                        deferred.push(DeferredTurn {
                            key,
                            board,
                            generation,
                            event: v.take(),
                        });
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
                            hub.disconnect(&device, socket);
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
                let id = string(v, "id")?;
                if id.is_empty()
                    || id.len() > 128
                    || !matches!(
                        v["by"].as_str(),
                        Some("terminal" | "gone" | "timeout" | "nexbot")
                    )
                {
                    return Err(CoreError::Invalid);
                }
                let lane = approvals
                    .get_or_insert_with(|| Approvals::start(self.clone(), d.into(), socket));
                lane.resolved.remember(id)?;
                let permit = lane.tx.reserve().await.map_err(|_| CoreError::Internal)?;
                permit.send(Approval::Resolve(v.take()));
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
        let mut awaiting_reset = [false; 2];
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
            if v["type"] == "cli.suggestion" {
                // Older devices may still send predictions. Discard them without reading history.
                continue;
            }
            let result = if v["type"] == "cli.items" {
                let view = usize::from(v["view"] == "conversation");
                if awaiting_reset[view] && v["reset"] != true {
                    continue;
                }
                let result = self.persist_history(d, socket, key, v).await;
                if matches!(result, Err(CoreError::Busy | CoreError::Timeout)) {
                    // A failed reset leaves the previous view intact. Recheck
                    // demand on each read retry and again just before enqueue.
                    awaiting_reset[view] = true;
                    let refresh = retry_connected!(self, d, socket, None, async {
                        if !self
                            .0
                            .streams
                            .lock()
                            .map_err(|_| CoreError::Internal)?
                            .watchers
                            .contains_key(key)
                        {
                            return Ok(());
                        }
                        let epoch = self
                            .0
                            .store
                            .read(&self.0.job)
                            .await?
                            .cli_history_epoch(key)
                            .await?;
                        self.watch_socket(key, socket, epoch)
                    });
                    self.frame_result(refresh)?;
                    continue;
                }
                if matches!(result, Ok(true)) {
                    awaiting_reset[view] = false;
                }
                result.map(|_| ())
            } else {
                retry_connected!(self, d, socket, None, self.ingest(d, socket, key, &v))
            };
            self.frame_result(result)?;
        }
        Ok(())
    }

    async fn persist_history(
        &self,
        d: &str,
        socket: Uuid,
        key: &str,
        mut frame: Value,
    ) -> Result<bool> {
        let job = &self.0.job;
        let has_users = frame["items"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|v| v["kind"] == "user"));
        // Resolve locators and paste layouts in bounded transactions before
        // moving the CPU work off the runtime. Never hold a transaction while
        // encrypting a reassembled conversation.
        let until = Instant::now() + Duration::from_secs(8);
        retry_connected!(
            self,
            d,
            socket,
            Some(until),
            self.resolve_history_images(key, socket, &mut frame)
        )?;
        if has_users {
            retry_connected!(self, d, socket, Some(until), async {
                let mut tx = self.write(job, &self.call()).await?;
                tx.cli_connected(d, socket).await?;
                tx.cli_bind_pastes(key, &mut frame, &self.0.cipher).await?;
                if !self.current(d, socket) {
                    return Err(CoreError::Conflict);
                }
                tx.commit().await?;
                Ok(())
            })?;
        }
        let cipher = self.0.cipher.clone();
        let prepared =
            tokio::task::spawn_blocking(move || PreparedHistory::prepare(frame, &cipher))
                .await
                .map_err(|_| CoreError::Internal)??;
        let mut epoch = None;
        for index in 0..prepared.batch_count() {
            if !self.current(d, socket) {
                return Ok(false);
            }
            let until = Instant::now() + Duration::from_secs(8);
            let accepted = retry_connected!(self, d, socket, Some(until), async {
                let mut tx = self.write(job, &self.call()).await?;
                tx.cli_connected(d, socket).await?;
                let accepted = tx.cli_history_batch(key, &prepared, index, epoch).await?;
                if accepted.is_none() || !self.current(d, socket) {
                    return Ok(None);
                }
                tx.commit().await?;
                Ok(accepted)
            })?;
            if accepted.is_none() {
                return Ok(false);
            }
            epoch = accepted;
        }
        let mut frame = prepared.into_frame();
        if has_users && !split(key)?.1.starts_with("codex:") {
            let items = frame["items"].as_array().ok_or(CoreError::Invalid)?;
            if items.iter().any(|row| {
                row["kind"] == "user"
                    && row["queued"] != true
                    && row["clientMessageId"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
            }) {
                retry_connected!(self, d, socket, None, async {
                    let mut tx = self.write(job, &self.call()).await?;
                    tx.cli_connected(d, socket).await?;
                    tx.cli_confirm_items(key, items, &self.0.cipher).await?;
                    if self.current(d, socket) {
                        tx.commit().await?;
                    }
                    Ok(())
                })?;
                let _ = self.publish_queue(key).await;
            }
        }
        if self.current(d, socket) {
            frame["type"] = json!("items");
            frame["key"] = json!(key);
            self.emit(frame);
        }
        Ok(true)
    }

    async fn resolve_approval(&self, d: &str, socket: Uuid, v: &Value) -> Result<()> {
        let job = &self.0.job;
        let id = string(v, "id")?;
        // A creation cancelled before COMMIT has no receipt to register.
        // Wait for table access off the reader before starting registration.
        let exists = retry_connected!(self, d, socket, None, async {
            self.0
                .store
                .read(job)
                .await?
                .cli_has_device_request(d, id)
                .await
        })?;
        if !exists {
            return Ok(());
        }
        let fence = job.claim(&self.0.store, &self.call()).await?;
        let observation = Uuid::new_v4();
        let (key, origin) = self
            .0
            .store
            .register_result(
                job,
                &fence,
                &ResolvedRequest {
                    observation,
                    device: d,
                    socket,
                    id: string(v, "id")?,
                    by: string(v, "by")?,
                    teams: self.team_receipts(),
                },
            )
            .await?;
        if origin == observation && self.current(d, socket) {
            self.emit(json!({"type":"request.resolved","key":key,"id":v["id"],"by":v["by"]}));
        }
        self.overview_remove_cli_request(&key, id).await;
        Ok(())
    }

    async fn create_approval(
        &self,
        d: &str,
        socket: Uuid,
        key: &str,
        v: &Value,
        resolved: &Resolutions,
    ) -> Result<()> {
        let id = string(v, "id")?;
        if resolved.contains(id)? {
            return Ok(());
        }
        let job = &self.0.job;
        let mut tx = self.write(job, &self.call()).await?;
        tx.cli_connected(d, socket).await?;
        if resolved.contains(id)? {
            return Ok(());
        }
        let created = tx.cli_event(key, v, &self.0.cipher, "", "").await?;
        if resolved.contains(id)? {
            return Ok(());
        }
        let mut held = false;
        if let Some(expires) = created {
            let reviewed =
                v["kind"] == "permission" && self.0.ext.review_permission(&mut tx, key, id).await?;
            if !reviewed && let Some(hooks) = self.0.teams.get() {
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
                        "teamBindingId",
                    ],
                );
                req["key"] = json!(key);
                req["expiresAt"] = json!(expires);
                held = hooks.team_request_created(&mut tx, key, &req).await?;
                if held {
                    tx.cli_hold_request(key, string(v, "id")?, true).await?;
                }
            }
            if !reviewed && !held {
                tx.queue_apple_if_enabled(
                    &format!("card:{id}"),
                    core_store::domains::sync_push::Audience::Cli,
                    core_domain::domains::sync_push::now_ms(),
                )
                .await?;
                tx.notify_push_activity();
            }
        }
        if created.is_none() || !self.current(d, socket) || resolved.contains(id)? {
            return Ok(());
        }
        let check = resolved.clone();
        let card = id.to_owned();
        tx.check_before_commit(Arc::new(move || {
            if check.contains(&card)? {
                Err(CoreError::Conflict)
            } else {
                Ok(())
            }
        }));
        let requests = if held {
            None
        } else {
            Some(tx.cli_requests(Some(key), &self.0.cipher).await?)
        };
        let committed = tx.commit().await.map(|_| ());
        #[cfg(test)]
        let committed = committed.and_then(|()| {
            if self
                .0
                .lose_approval_ack
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                Err(CoreError::Timeout)
            } else {
                Ok(())
            }
        });
        let Some(mut requests) = requests else {
            return committed;
        };
        match committed {
            Ok(()) => {}
            Err(error @ (CoreError::Busy | CoreError::Timeout | CoreError::Internal)) => {
                // Verify an ambiguous COMMIT by id before retrying creation.
                // A duplicate input alone must never cause a second broadcast.
                requests = retry_connected!(self, d, socket, None, async {
                    self.0
                        .store
                        .read(job)
                        .await?
                        .cli_requests(Some(key), &self.0.cipher)
                        .await
                })?;
                if !requests.iter().any(|row| row["id"] == id) {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
        if self.current(d, socket) && !resolved.contains(id)? {
            resolved.publish(self, key, requests, None)?;
            if let Some(expires) = created {
                self.overview_add_cli_request(key, id, expires).await;
                if resolved.contains(id)? {
                    self.overview_remove_cli_request(key, id).await;
                }
            }
        } else {
            self.overview_mark_requests_dirty();
            self.sync_overview_best_effort(job).await;
        }
        Ok(())
    }

    async fn ingest(&self, d: &str, socket: Uuid, key: &str, v: &Value) -> Result<()> {
        let job = &self.0.job;
        let mut tx = self.write(job, &self.call()).await?;
        if v["type"] != "cli.turns" {}
        tx.cli_connected(d, socket).await?;
        if v["type"] == "cli.turns" {
            tx.cli_event(key, v, &self.0.cipher, "", "").await?;
            if !self.current(d, socket) {
                return Ok(());
            }
            tx.commit().await?;
            return Ok(());
        }
        let g = self.gateway()?;
        self.commit_event(tx, (d, socket), key, v, (&g.owner.workspace, &g.owner.user))
            .await
    }

    async fn commit_event(
        &self,
        mut tx: PgWrite,
        (d, socket): (&str, Uuid),
        key: &str,
        v: &Value,
        (workspace, owner): (&str, &str),
    ) -> Result<()> {
        if v["type"] == "cli.turn" {
            // Check again when draining deferred turns. The link can survive
            // a new launch on the same native key.
            let current = self.links()?.get(d).is_some_and(|l| {
                l.socket == socket
                    && l.sessions.contains_key(key)
                    && l.meta.team_bindings.get(key).map(String::as_str)
                        == v["teamBindingId"].as_str()
            });
            if !current {
                return Ok(());
            }
            if !tx.cli_accept_end(key, v).await? {
                if tx.cli_confirm_pool_end(key, v).await? && self.current(d, socket) {
                    tx.commit().await?;
                }
                return Ok(());
            }
        }
        tx.cli_event(key, v, &self.0.cipher, workspace, owner)
            .await?;
        if v["type"] == "cli.turn" {
            let eligible = self
                .links()?
                .get(d)
                .filter(|l| l.socket == socket)
                .and_then(|l| l.sessions.get(key))
                .is_some_and(|s| {
                    s["archived"] != true && s["hidden"] != true && s["state"] != "stopped"
                });
            if eligible {
                self.0.ext.turn(&mut tx, key, v).await?;
            }
            // Only the team hook consumes a binding proof. Keep it out of
            // attention, suggestion, supervision and notification payloads.
            let mut unbound;
            let event = if v.get("teamBindingId").is_some() {
                unbound = v.clone();
                unbound
                    .as_object_mut()
                    .ok_or(CoreError::Invalid)?
                    .remove("teamBindingId");
                &unbound
            } else {
                v
            };
            tx.cli_plan_turn(key, event, &self.0.cipher).await?;
        }
        if !self.current(d, socket) {
            return Ok(());
        }
        tx.commit().await?;
        if v["type"] == "cli.turn" {
            let turn = v["turn"].as_i64().ok_or(CoreError::Invalid)?;
            if let Some(link) = self
                .links()?
                .get_mut(d)
                .filter(|l| l.socket == socket && l.sessions.contains_key(key))
            {
                link.turns.insert(key.into(), turn);
            }
            self.overview_mark_attention_dirty(Some(key));
            self.sync_overview_best_effort(&self.0.job).await;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "link_tests.rs"]
mod tests;

#[cfg(all(test, feature = "site"))]
impl Hub {
    pub(crate) async fn attach_review_fixture(
        &self,
        socket: Uuid,
    ) -> mpsc::Receiver<(String, Uuid, Value)> {
        let session = json!({"engine":"codex","nativeId":"desk","cwd":"/repo","configDir":"","state":"waiting",
            "permissions":"default","liveIn":"terminal","terminal":"main","title":"test","lastActivityAt":1});
        let mut tx = self.write(&self.0.job, &self.call()).await.unwrap();
        tx.cli_link("d", socket).await.unwrap();
        tx.cli_directory("d", &json!({"full":true,"upserts":[session],"removes":[]}))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut link=Link{socket,round:None,installed:true,ready:true,
          cap:CliAgentsCapability::parse(&json!({"version":1,"terminal":{"name":"herdr-core","version":"1","ready":true},"engines":["codex"]})).unwrap(),
          meta:DeviceMeta::default(),
          tx:mpsc::channel(1).0,sessions:HashMap::new(),generations:HashMap::new(),review_generations:HashMap::new(),turns:HashMap::new()};
        let key = "d:codex:desk";
        link.observe(key, &session);
        link.sessions.insert(key.into(), session);
        self.links().unwrap().insert("d".into(), link);
        let (tx, rx) = mpsc::channel(8);
        self.0.test_frames.set(tx).unwrap();
        rx
    }
    pub(crate) async fn review_fixture_card(&self, socket: Uuid, id: &str, tool: &str) {
        self.create_approval("d",socket,"d:codex:desk",&json!({"type":"cli.request","kind":"permission","id":id,
            "summary":"inspect repository","tool":tool,"detail":"{\"command\":\"git status\"}","options":["allow","deny"]}),&Resolutions::default()).await.unwrap();
    }
    pub(crate) fn change_review_session(&self) {
        self.links()
            .unwrap()
            .get_mut("d")
            .unwrap()
            .review_generations
            .insert("d:codex:desk".into(), Uuid::new_v4());
    }
}
