//! The private adapter owns ephemeral, run-scoped logins. Never forward a
//! user cookie or a finance exchange code. The public listener, Unix socket
//! name and operation paths are fixed here, never selected by the caller.
//!
//! POST /v1/probes/{operation} on the protected Unix socket. An adapter
//! must bind each operation to the live cut, listener and run. "measure"
//! and "resources" return independent counters. "login" checks the frozen
//! directory binding and issues a short-lived synthetic session restricted
//! to the read routes and, only for isolated runs, its own marker. "route"
//! reports observed requests. "finance-login" exercises local admission
//! only. "message" publishes the marker and a change in one isolated commit,
//! with no worker, notification or external delivery. "close" fences late
//! requests, revokes all grants and removes the entire run even when a write
//! receipt was lost. Expiry must perform the same cleanup on a client crash.
use super::*;
use reqwest::ClientBuilder;
use reqwest::{Client, Response, header::CONTENT_TYPE};
use zeroize::Zeroizing;

pub(super) struct Local<'a> {
    pub ctx: &'a Context,
    pub run: Uuid,
    pub http: Client,
    pub listener: std::net::SocketAddrV4,
    adapter: Option<(Client, String)>,
}

fn builder() -> ClientBuilder {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .http1_only()
        .connect_timeout(Duration::from_secs(1))
        .timeout(Duration::from_secs(4))
}

pub(super) async fn body<T: serde::de::DeserializeOwned>(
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
    pub fn connect(ctx: &'a Context, action: Action) -> Result<Self> {
        protected(&ctx.root, true)?;
        protected(&ctx.batch_root, true)?;
        if action == Action::Admission {
            return Self::new(ctx, 8799, None);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{FileTypeExt, MetadataExt};
            let path = ctx.root.join("probes.sock");
            let meta = path.symlink_metadata().map_err(|_| LIVE)?;
            require(
                meta.file_type().is_socket() && meta.uid() == 0 && meta.mode() & 0o077 == 0,
                LIVE,
            )?;
            Self::new(
                ctx,
                8799,
                Some((builder().unix_socket(path), "http://localhost".into())),
            )
        }
        #[cfg(not(unix))]
        {
            Err("private Unix probe channel required")
        }
    }
    pub(super) fn new(
        ctx: &'a Context,
        port: u16,
        adapter: Option<(ClientBuilder, String)>,
    ) -> Result<Self> {
        Ok(Self {
            ctx,
            run: Uuid::new_v4(),
            listener: std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, port),
            http: builder().build().map_err(|_| LIVE)?,
            adapter: adapter
                .map(|(client, url)| client.build().map(|http| (http, url)))
                .transpose()
                .map_err(|_| LIVE)?,
        })
    }
    #[cfg(test)]
    pub fn fixture(ctx: &'a Context, port: u16, adapter: u16) -> Result<Self> {
        Self::new(
            ctx,
            port,
            Some((builder(), format!("http://127.0.0.1:{adapter}"))),
        )
    }
    pub fn marker(&self) -> String {
        format!("cut-probe-{}", self.run)
    }
    pub async fn health(&self) -> Result<()> {
        let response = self
            .http
            .get(format!("http://{}/health", self.listener))
            .send()
            .await
            .map_err(|_| LIVE)?;
        let v: Value = body(response, LIVE).await?;
        require(v["app"] == "NexBot" && v["backend"] == "personal-os", LIVE)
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
        let (private, control) = self.adapter.as_ref().ok_or(LIVE)?;
        let response = private
            .post(format!("{control}/v1/probes/{path}"))
            .header(CONTENT_TYPE, "application/json")
            .body(input.to_string())
            .send()
            .await
            .map_err(|_| LIVE)?;
        let r: Reply<T> = body(response, LIVE).await?;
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

    pub async fn cleanup(&self) -> Result<()> {
        #[derive(Deserialize)]
        struct Closed {
            sealed: bool,
            remaining_rows: u64,
            live_sessions: u64,
            external_effects: u64,
        }
        // Close is idempotent on the run id. Retry only a missing receipt,
        // never replay a business operation or ignore an explicit dirty result.
        let close = || self.call::<Closed>("close", self.ctx.wid, json!({}));
        let closed = match timeout(Duration::from_millis(800), close()).await {
            Ok(Ok(receipt)) => receipt,
            _ => close().await.map_err(|_| CLEAN)?,
        };
        require(
            closed.sealed
                && closed.remaining_rows == 0
                && closed.live_sessions == 0
                && closed.external_effects == 0,
            CLEAN,
        )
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
