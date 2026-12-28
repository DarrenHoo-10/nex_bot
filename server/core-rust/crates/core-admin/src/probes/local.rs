//! All cut operations, including primary reads, are confined to the
//! peer-checked local channel. No user credential or public HTTP fallback.
use super::*;
#[cfg(test)]
use reqwest::{Client, ClientBuilder, Response, header::CONTENT_TYPE};
#[cfg(test)]
use zeroize::Zeroizing;

pub(super) struct Local<'a> {
    pub ctx: &'a Context,
    pub run: Uuid,
    #[cfg(unix)]
    sampling: Option<Sampling>,
    pub frozen: BTreeMap<Uuid, u64>,
    #[cfg(unix)]
    endpoint: Option<endpoint::Endpoint>,
    #[cfg(test)]
    fixture: Option<(Client, String)>,
}

#[cfg(unix)]
struct Sampling {
    started: std::time::Instant,
    last: tokio::sync::Mutex<Option<crate::site::health::SampleTime>>,
}

#[cfg(test)]
fn builder() -> ClientBuilder {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .http1_only()
        .connect_timeout(Duration::from_secs(1))
        .timeout(Duration::from_secs(4))
}

#[cfg(test)]
async fn body<T: serde::de::DeserializeOwned>(
    mut response: Response,
    reason: &'static str,
) -> Result<T> {
    require(response.status() == 200, reason)?;
    let mut data = Zeroizing::new(Vec::new());
    while let Some(bytes) = response.chunk().await.map_err(|_| reason)? {
        require(data.len() + bytes.len() <= 4 << 20, reason)?;
        data.extend_from_slice(&bytes);
    }
    serde_json::from_slice(&data).map_err(|_| reason)
}

impl<'a> Local<'a> {
    pub fn connect(ctx: &'a Context) -> Result<Self> {
        protected(&ctx.root, true)?;
        protected(&ctx.batch_root, true)?;
        #[cfg(unix)]
        let endpoint = endpoint::Endpoint::installed(ctx)?;
        let frozen = if ctx.accounts.is_empty() {
            BTreeMap::new()
        } else {
            crate::import::commands::frozen_session_counts(
                &ctx.batch_root,
                ctx.cut_id,
                ctx.cut_epoch,
                ctx.edge,
                ctx.snapshot.as_deref().ok_or(INPUT)?,
                &ctx.accounts,
            )
            .map_err(|_| "frozen session count unavailable")?
        };
        #[cfg(unix)]
        {
            Ok(Self {
                ctx,
                run: Uuid::new_v4(),
                frozen,
                endpoint: Some(endpoint),
                sampling: Some(Sampling {
                    started: std::time::Instant::now(),
                    last: tokio::sync::Mutex::new(None),
                }),
                #[cfg(test)]
                fixture: None,
            })
        }
        #[cfg(not(unix))]
        {
            let _ = (ctx.probe_uid, frozen);
            Err("private Unix probe channel required")
        }
    }
    #[cfg(test)]
    pub fn fixture(ctx: &'a Context, port: u16) -> Result<Self> {
        Ok(Self {
            ctx,
            run: Uuid::new_v4(),
            frozen: ctx.accounts.keys().map(|id| (*id, 3)).collect(),
            #[cfg(unix)]
            endpoint: None,
            #[cfg(unix)]
            sampling: None,
            fixture: Some((
                builder().build().map_err(|_| LIVE)?,
                format!("http://127.0.0.1:{port}"),
            )),
        })
    }
    #[cfg(all(unix, test))]
    pub fn unix_fixture(ctx: &'a Context, endpoint: endpoint::Endpoint) -> Self {
        Self {
            ctx,
            run: Uuid::new_v4(),
            frozen: BTreeMap::new(),
            endpoint: Some(endpoint),
            sampling: None,
            fixture: None,
        }
    }
    // Serialize refreshes for concurrent account reads. The timestamp is
    // taken before collection, never when an answer arrives. Clear on error.
    pub async fn invalidate_sample(&self) {
        #[cfg(unix)]
        if let Some(scope) = &self.sampling {
            *scope.last.lock().await = None;
        }
    }
    #[cfg(unix)]
    async fn sample(&self) -> Result<Option<crate::site::health::SampleTime>> {
        if let Some(scope) = &self.sampling {
            use crate::site::health::{
                SampleTime,
                sampling::{Binding, publish},
            };
            let mut last = scope.last.lock().await;
            if let Some(current) = *last
                && current.start.elapsed() < Duration::from_secs(2)
            {
                return Ok(Some(current));
            }
            *last = None;
            let c = self.ctx;
            let timing = SampleTime {
                run: scope.started,
                start: std::time::Instant::now(),
                observed_ms: now(),
            };
            let sample = Binding {
                root: c.root.clone(),
                cut: c.cut_id,
                epoch: c.cut_epoch,
                step: c.step.clone(),
                run: self.run,
                edge: c.edge,
                wid: c.wid,
                release: c.release.clone(),
                snapshot: c.snapshot.clone().ok_or(INPUT)?,
                oid: c.database_oid.ok_or(INPUT)?,
                cluster: c.pg_system_id.ok_or(INPUT)?,
                listener: c.listener_pid,
                active: c.accounts.clone(),
                held: c.quarantined_accounts.clone(),
                timing,
            };
            tokio::task::spawn_blocking(move || publish(sample))
                .await
                .map_err(|_| LIVE)?
                .map_err(|_| LIVE)?;
            timing
                .remaining(std::time::Instant::now())
                .map_err(|_| LIVE)?;
            *last = Some(timing);
            return Ok(Some(timing));
        }
        Ok(None)
    }

    pub fn marker(&self) -> String {
        core_store::postgres::probe_todos::marker(self.ctx.cut_id, self.run)
    }
    pub async fn call<T: serde::de::DeserializeOwned>(
        &self,
        path: &'static str,
        wid: Uuid,
        details: Value,
    ) -> Result<T> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Reply<T> {
            cut_id: Uuid,
            epoch: u64,
            release: String,
            run: Uuid,
            wid: Uuid,
            observed_ms: i64,
            data: T,
        }
        let c = self.ctx;
        let input = json!({"version":2,"cut_id":c.cut_id,"cut_epoch":c.cut_epoch,"rollback_id":c.rollback_id,"epoch":c.epoch,"release":c.release,"edge":c.edge,
            "run":self.run,"wid":wid,"step":c.step,"details":details});
        let send = self.send(path, input);
        #[cfg(unix)]
        let r: Reply<T> = sampled(path, self.sample(), send, std::time::Instant::now).await?;
        #[cfg(not(unix))]
        let r: Reply<T> = send.await?;
        require(
            r.cut_id == c.cut_id
                && r.epoch == c.epoch
                && r.release == c.release
                && r.run == self.run
                && r.wid == wid
                && (0..=10_000).contains(&now().saturating_sub(r.observed_ms)),
            LIVE,
        )?;
        Ok(r.data)
    }

    async fn send<T: serde::de::DeserializeOwned>(&self, path: &str, input: Value) -> Result<T> {
        #[cfg(test)]
        if let Some((client, control)) = &self.fixture {
            let response = client
                .post(format!("{control}/v1/probes/{path}"))
                .header(CONTENT_TYPE, "application/json")
                .body(input.to_string())
                .send()
                .await
                .map_err(|_| LIVE)?;
            return body(response, LIVE).await;
        }
        #[cfg(unix)]
        {
            let endpoint = self.endpoint.as_ref().ok_or(LIVE)?;
            timeout(Duration::from_secs(4), endpoint.post(path, input))
                .await
                .map_err(|_| LIVE)?
        }
        #[cfg(not(unix))]
        {
            let _ = (path, input);
            Err(LIVE)
        }
    }

    pub async fn cleanup(&self) -> Result<()> {
        #[derive(Deserialize)]
        struct Closed {
            sealed: bool,
            remaining_rows: u64,
            live_sessions: u64,
        }
        // Close is idempotent on the run id. Retry only a missing receipt,
        // never replay a business operation or ignore an explicit dirty result.
        let close = || self.call::<Closed>("close", self.ctx.wid, json!({}));
        let closed = match timeout(Duration::from_millis(800), close()).await {
            Ok(Ok(receipt)) => receipt,
            _ => close().await.map_err(|_| CLEAN)?,
        };
        require(
            closed.sealed && closed.remaining_rows == 0 && closed.live_sessions == 0,
            CLEAN,
        )
    }
}

// Open consumes Live.latest just like account inspection. Cleanup is
// deliberately independent of discovery, even if the first window expired.
#[cfg(any(unix, test))]
async fn sampled<T>(
    path: &str,
    refresh: impl std::future::Future<Output = Result<Option<crate::site::health::SampleTime>>>,
    send: impl std::future::Future<Output = Result<T>>,
    clock: impl Fn() -> std::time::Instant,
) -> Result<T> {
    if !matches!(
        path,
        "legacy" | "primary-status" | "resources" | "measure" | "open"
    ) {
        return send.await;
    }
    let Some(sample) = refresh.await? else {
        return send.await;
    };
    let remaining = sample.remaining(clock()).map_err(|_| LIVE)?;
    let reply = timeout(remaining.min(Duration::from_secs(3)), send)
        .await
        .map_err(|_| LIVE)??;
    sample.remaining(clock()).map_err(|_| LIVE)?;
    Ok(reply)
}

#[cfg(test)]
#[tokio::test]
async fn open_requires_a_current_sample_through_response_and_cleanup_does_not() {
    use crate::site::health::SampleTime;
    use std::{cell::Cell, time::Instant};
    let start = Instant::now();
    let sample = SampleTime {
        run: start,
        start,
        observed_ms: now(),
    };
    let clock = Cell::new(start + Duration::from_millis(4999));
    let refreshed = Cell::new(false);
    let observed = sampled(
        "open",
        async {
            refreshed.set(true);
            Ok(Some(sample))
        },
        async {
            assert!(refreshed.get());
            Ok(1)
        },
        || clock.get(),
    )
    .await;
    assert_eq!(observed, Ok(1));
    assert!(
        sampled(
            "open",
            async { Ok(Some(sample)) },
            async {
                clock.set(start + Duration::from_millis(5001));
                Ok(1)
            },
            || clock.get()
        )
        .await
        .is_err()
    );
    for result in [Ok(Some(sample)), Err(LIVE)] {
        let r: Result<()> = sampled(
            "open",
            async { result },
            async { panic!("sent open after failed refresh") },
            || clock.get(),
        )
        .await;
        assert!(r.is_err());
    }
    let renewed = SampleTime {
        start: start + Duration::from_secs(5),
        ..sample
    };
    clock.set(start + Duration::from_secs(7));
    let r: Result<()> = sampled(
        "open",
        async { Ok(Some(renewed)) },
        async { panic!("renewed total deadline") },
        || clock.get(),
    )
    .await;
    assert!(r.is_err());
    for cleanup in ["todo-delete", "close", "shutdown"] {
        assert_eq!(
            sampled(
                cleanup,
                async { panic!("cleanup waited for a sample") },
                async { Ok(()) },
                || clock.get()
            )
            .await,
            Ok(())
        );
    }
}

pub(super) fn protected(path: &Path, dir: bool) -> Result<()> {
    for parent in path.ancestors() {
        let m = parent.symlink_metadata().map_err(|_| INPUT)?;
        require(!m.is_symlink(), INPUT)?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            require(m.file_attributes() & 0x400 == 0, INPUT)?;
        }
    }
    let m = path.symlink_metadata().map_err(|_| INPUT)?;
    require(if dir { m.is_dir() } else { m.is_file() }, INPUT)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        require(m.mode() & 0o077 == 0 && (dir || m.nlink() == 1), INPUT)?;
        #[cfg(not(test))]
        require(m.uid() == 0, INPUT)?;
    }
    Ok(())
}
