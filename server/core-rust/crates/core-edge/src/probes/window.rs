//! The composition root verifies file ownership, first-cut, host and service
//! boot on every read. G pins the first valid generation for this listener.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowState {
    Open,
    Closing,
    Closed,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeWindow {
    pub version: u8,
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    pub host_boot: Uuid,
    pub boot: Uuid,
    pub issued_ms: i64,
    pub probe_deadline_ms: i64,
    pub state: WindowState,
}

impl ProbeWindow {
    /// Admission is already over for Closed. This observation can only be
    /// used by the local listener to confirm its own prior shutdown receipt.
    #[cfg(any(test, feature = "site"))]
    pub(crate) fn from_site(
        p: core_domain::site::Permit,
        observation: (core_domain::site::Phase, i64, i64),
    ) -> Option<Self> {
        use core_domain::site::{Mode, Phase};
        let (phase, issued_ms, probe_deadline_ms) = observation;
        let state = match (phase, p.mode) {
            (Phase::Open, _) => WindowState::Open,
            (Phase::Closing, Mode::Workspace) => WindowState::Closing,
            (Phase::Closed, Mode::Workspace) => WindowState::Closed,
            _ => return None,
        };
        Some(Self {
            version: 1,
            cut_id: p.cut_id,
            cut_epoch: p.epoch,
            host_boot: p.host_boot,
            boot: p.boot,
            issued_ms,
            probe_deadline_ms,
            state,
        })
    }
}
/// Read the current verified permit and probe-window pair. Return None on
/// any mismatch or read failure. Never substitute the PG lease owner boot.
/// A verified durable Closed must remain readable by the final observer
/// after expiry. It only confirms a receipt already issued by this listener.
pub type ReadWindow = Arc<dyn Fn() -> Option<ProbeWindow> + Send + Sync>;

pub(super) struct Gate {
    pub(super) binding: ProbeWindow,
    read: ReadWindow,
    listener_pid: u32,
    observed: Mutex<Option<(WindowState, i64)>>,
    until: Instant,
}

impl Gate {
    pub(super) fn start(cut: &Cut, read: ReadWindow) -> Option<Arc<Self>> {
        Self::start_at(cut, read, || (now(), Instant::now()))
    }

    pub(super) fn start_at(
        cut: &Cut,
        read: ReadWindow,
        clock: impl FnOnce() -> (i64, Instant),
    ) -> Option<Arc<Self>> {
        let binding = read()?;
        let (at, start) = clock();
        let until = deadline_at(cut, at.max(binding.issued_ms), start)?;
        if binding.version != 1
            || binding.state != WindowState::Open
            || binding.cut_id.is_nil()
            || binding.cut_id != cut.permit.cut_id
            || binding.cut_epoch == 0
            || binding.cut_epoch != cut.permit.cut_epoch
            || binding.boot.is_nil()
            || binding.host_boot.is_nil()
            || binding.issued_ms <= 0
            || binding.issued_ms > at.saturating_add(CLOCK_TOLERANCE_MS)
            || !(1..=MAX_WINDOW_MS)
                .contains(&binding.probe_deadline_ms.checked_sub(binding.issued_ms)?)
            || Some(binding.probe_deadline_ms) != cut.probe_deadline_ms
            || cut.permit.revoked.is_cancelled()
        {
            return None;
        }
        Some(Arc::new(Self {
            binding,
            read,
            listener_pid: std::process::id(),
            observed: Mutex::new(Some((WindowState::Open, at))),
            until,
        }))
    }

    pub(super) fn current(&self) -> WindowState {
        self.observe(|| (now(), Instant::now()))
    }

    pub(super) fn observe(&self, clock: impl FnOnce() -> (i64, Instant)) -> WindowState {
        let Ok(mut seen) = self.observed.lock() else {
            return WindowState::Closed;
        };
        let Some((previous, last_at)) = *seen else {
            return WindowState::Closed;
        };
        if previous == WindowState::Closed {
            return WindowState::Closed;
        }
        let current = (self.read)();
        let (at, instant) = clock();
        let valid = current.filter(|w| {
            let expected = ProbeWindow {
                state: w.state,
                ..self.binding
            };
            *w == expected
                && at.saturating_add(CLOCK_TOLERANCE_MS) >= last_at
                && match w.state {
                    // Read-only terminal observation. It is never an admission.
                    WindowState::Closed => previous == WindowState::Closing,
                    _ => {
                        at < self.binding.probe_deadline_ms
                            && instant < self.until
                            && !(previous == WindowState::Closing && w.state == WindowState::Open)
                    }
                }
        });
        // Invalid input revokes access permanently, but cannot confirm the
        // controller's durable Closed transition.
        *seen = valid.map(|w| (w.state, at.max(last_at)));
        if at < self.binding.issued_ms {
            // A tolerated skew is not permission to act before issuance.
            return WindowState::Closed;
        }
        valid.map_or(WindowState::Closed, |w| w.state)
    }

    pub(super) fn confirmed_closed(&self) -> bool {
        self.observed
            .lock()
            .is_ok_and(|seen| matches!(*seen, Some((WindowState::Closed, _))))
    }
}

// All v2 details are flat string maps. Read each key directly from the
// request so a duplicate cannot disappear into a serde_json::Value.
pub(super) fn details<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Value, D::Error> {
    struct Details;
    impl<'de> serde::de::Visitor<'de> for Details {
        type Value = Value;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a probe details object")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut fields: A,
        ) -> std::result::Result<Value, A::Error> {
            let mut values = serde_json::Map::new();
            while let Some((key, value)) = fields.next_entry::<String, String>()? {
                if values.insert(key, Value::String(value)).is_some() {
                    return Err(serde::de::Error::custom("duplicate probe detail"));
                }
            }
            Ok(Value::Object(values))
        }
    }
    d.deserialize_map(Details)
}

// An explicit null is required on this first-cut-only channel.
pub(super) fn rollback_id<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Uuid>, D::Error> {
    Option::<Uuid>::deserialize(d)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Shutdown {
    boot: Uuid,
    host_boot: Uuid,
}

impl<P: Ports> Channel<P> {
    pub(crate) fn bind_window(mut self, read: ReadWindow) -> Option<Self> {
        let gate = Gate::start(&self.cut, read)?;
        self.until = Some(self.until?.min(gate.until));
        self.gate = Some(gate);
        Some(self)
    }

    pub(super) fn window(&self) -> WindowState {
        match &self.gate {
            Some(gate) => gate.current(),
            #[cfg(test)]
            None => WindowState::Open,
            #[cfg(not(test))]
            None => WindowState::Closed,
        }
    }

    fn current_listener(&self, gate: &Gate) -> Result<()> {
        require(
            gate.listener_pid == std::process::id()
                && !self.listener_gone.is_cancelled()
                && self
                    .listener_check
                    .as_ref()
                    .is_some_and(|current| current()),
        )
    }

    pub(super) async fn shutdown(self: &Arc<Self>, j: &Input) -> Result<Value> {
        require(j.wid == self.cut.primary)?;
        #[cfg(test)]
        if self.gate.is_none() {
            // Original isolated admin fixture has no site window.
            require(j.details == json!({}))?;
            self.drain().await?;
            self.check_permit().await?;
            return Ok(json!({"closed":true}));
        }
        let gate = self.gate.as_ref().ok_or(DENIED)?;
        let details: Shutdown = serde_json::from_value(j.details.clone()).map_err(|_| DENIED)?;
        let binding = gate.binding;
        require(
            j.step == "archive"
                && details.boot == binding.boot
                && details.host_boot == binding.host_boot
                && gate.current() == WindowState::Closing,
        )?;
        self.current_listener(gate)?;
        {
            let mut registry = self.registry.lock().map_err(|_| BUSY)?;
            require(!registry.runs.contains_key(&j.run) && !registry.retired.contains_key(&j.run))?;
            require(*registry.shutdown_run.get_or_insert(j.run) == j.run)?;
        }
        self.drain().await?;
        self.check_permit().await?;
        self.current_listener(gate)?;
        require(gate.current() == WindowState::Closing)?;
        // A run is removed only after its grant was retired and a dirty
        // marker received W's zero-row confirmation. Admission is sealed.
        let registry = self.registry.lock().map_err(|_| BUSY)?;
        require(
            registry.shutdown_run == Some(j.run) && registry.closing && registry.runs.is_empty(),
        )?;
        // The v2 envelope also echoes cut, epoch, primary, release and run.
        // Stay online for a lost receipt until the controller persists Closed.
        Ok(
            json!({"closed":true,"boot":binding.boot,"host_boot":binding.host_boot,
            "listener_pid":gate.listener_pid,"remaining_rows":0,"live_sessions":0}),
        )
    }
}

/// The listener holds the exclusive socket lock for its lifetime. Consume a
/// cut only once, before accepting requests. This is a restart interlock,
/// never evidence that a controller obtained a successful shutdown receipt.
pub(super) fn consume(lock: &mut std::fs::File, cut: Uuid) -> std::io::Result<()> {
    use std::io::{self, Read, Seek, Write};
    let size = lock.metadata()?.len();
    if cut.is_nil() || !size.is_multiple_of(16) || size >= 1024 * 1024 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    lock.rewind()?;
    let mut prior = [0; 16];
    for _ in 0..size / 16 {
        lock.read_exact(&mut prior)?;
        if prior == *cut.as_bytes() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
    }
    lock.write_all(cut.as_bytes())?;
    lock.sync_all()
}
// This entry point is also exercised by the isolated PG tests on Windows.
// The listener cannot bind until both consumption and revalidation succeed.
#[cfg(any(unix, test))]
impl<P: Ports> Channel<P> {
    pub(super) async fn wait_for_issue(&self) -> std::io::Result<()> {
        if let Some(gate) = &self.gate {
            let delay = gate.binding.issued_ms.saturating_sub(now());
            if delay > CLOCK_TOLERANCE_MS {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            if delay > 0 {
                let end = self.until.ok_or(std::io::ErrorKind::PermissionDenied)?;
                tokio::select! {
                    biased;
                    _=self.cut.permit.revoked.cancelled()=>return Err(std::io::ErrorKind::PermissionDenied.into()),
                    _=self.lease_revoked.cancelled()=>return Err(std::io::ErrorKind::PermissionDenied.into()),
                    _=tokio::time::sleep_until(end)=>return Err(std::io::ErrorKind::TimedOut.into()),
                    _=tokio::time::sleep(Duration::from_millis(delay as u64))=>(),
                }
            }
        }
        self.recheck_open().await
    }

    pub(super) async fn recheck_open(&self) -> std::io::Result<()> {
        self.authorize().await.map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "probe authority unavailable",
            )
        })?;
        if self.window() != WindowState::Open || !self.active() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "probe window no longer open",
            ));
        }
        Ok(())
    }

    pub(super) async fn consume_window(&self) -> std::io::Result<()> {
        use core_domain::CoreError;
        use std::io::{Error, ErrorKind};
        let gate = self.gate.as_ref().ok_or(ErrorKind::PermissionDenied)?;
        let auth = self.authority.as_ref().ok_or(ErrorKind::PermissionDenied)?;
        let w = gate.binding;
        let consume = async {
            self.recheck_open().await?;
            auth.edge
                .consume_probe(
                    &auth.context,
                    &auth.fence,
                    core_store::postgres::probe_use::Window {
                        host_boot: w.host_boot,
                        boot: w.boot,
                        issued_ms: w.issued_ms,
                        probe_deadline_ms: w.probe_deadline_ms,
                    },
                )
                .await
                .map_err(|cause| match cause {
                    CoreError::Conflict => {
                        Error::new(ErrorKind::AlreadyExists, "probe cut already consumed")
                    }
                    CoreError::Forbidden => {
                        Error::new(ErrorKind::PermissionDenied, "probe consumption denied")
                    }
                    CoreError::StaleFence => {
                        Error::new(ErrorKind::PermissionDenied, "probe writer expired")
                    }
                    CoreError::Invalid => {
                        Error::new(ErrorKind::InvalidInput, "invalid probe interval")
                    }
                    CoreError::UnknownEffect => Error::other("probe commit unconfirmed"),
                    CoreError::Busy => Error::new(ErrorKind::WouldBlock, "probe database busy"),
                    _ => Error::other("probe consumption unavailable"),
                })?;
            self.recheck_open().await
        };
        tokio::select! {
            biased;
            _=self.cut.permit.revoked.cancelled()=>Err(ErrorKind::PermissionDenied.into()),
            _=self.lease_revoked.cancelled()=>Err(ErrorKind::PermissionDenied.into()),
            _=tokio::time::sleep_until(self.until.ok_or(ErrorKind::PermissionDenied)?)=>Err(ErrorKind::TimedOut.into()),
            result=consume=>result,
        }
    }
}
