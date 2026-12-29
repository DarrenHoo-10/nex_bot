//! Scriptable single-account cutover. The operator runs forward import-frozen
//! and verify-import before supplying the sealed snapshot. No PG login or
//! second edge lease is used by this process.
mod source;
#[cfg(test)]
mod tests;
use crate::{Command, switch::files};
use core_domain::domains::identity::{Key, Vault, envelope, hex, sha};
use core_wire::{
    domains::identity::{ENVELOPE, SIGNATURE},
    internal::{RouteTarget, Target},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
pub use source::{Locator, Snapshot};
use std::{
    ffi::OsString,
    fs::File,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};
use uuid::Uuid;

pub(crate) const COMMAND: Command = Command {
    name: "unified-cutover",
    run,
};

#[derive(Debug)]
pub enum Error {
    Config,
    Busy,
    Evidence,
    Snapshot,
    Signing,
    Transport,
    Rejected(u16),
    Response,
    State,
    RollbackIncomplete,
    ActivationUnconfirmed,
}
type Result<T> = std::result::Result<T, Error>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Config {
    pub account_wid: Uuid,
    pub account_sha256: String,
    pub primary: bool,
    pub edge_admin_listen: SocketAddr,
    pub edge_admin_key: PathBuf,
    pub edge_cut_epoch: u64,
    pub service_admin_listen: SocketAddr,
    pub service_admin_key: PathBuf,
    pub workspace_epoch: u64,
    pub edge_root: PathBuf,
    pub edge_index: PathBuf,
    pub node_root: PathBuf,
    pub preview: Option<Snapshot>,
    pub frozen: Option<Snapshot>,
    pub sealed: Option<PathBuf>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Report {
    pub account_wid: Uuid,
    pub route_epoch: i64,
    pub state: String,
    pub imported_sessions: usize,
    pub imported_resources: usize,
    pub disconnected_ws: usize,
    pub workspace_ready: bool,
}

struct Endpoint {
    listen: SocketAddr,
    key: Key,
    epoch: u64,
    collection: &'static str,
}
impl Endpoint {
    fn new(listen: SocketAddr, path: &Path, epoch: u64, collection: &'static str) -> Result<Self> {
        if !listen.ip().is_loopback() || listen.port() == 0 || epoch == 0 || epoch > i64::MAX as u64
        {
            return Err(Error::Config);
        }
        Ok(Self {
            listen,
            key: Key::load(path).map_err(|_| Error::Config)?,
            epoch,
            collection,
        })
    }
    async fn send(&self, wid: Uuid, op: &str, body: String) -> Result<Value> {
        let base = format!("/internal/admin/{}", self.collection);
        let (method, path, epoch) = if op.is_empty() {
            ("GET", base, 0)
        } else {
            ("POST", format!("{base}/{wid}/{op}"), self.epoch)
        };
        let mut env = envelope(
            RouteTarget {
                wid,
                target: Target::Workspace,
            },
            epoch,
            Uuid::new_v4(),
            None,
            format!("{method} {path}"),
            &path,
        )
        .map_err(|_| Error::Signing)?;
        if !body.is_empty() {
            let (salt, path) = env.nonce.split_once('.').ok_or(Error::Signing)?;
            env.nonce = format!("{salt}~{}.{path}", hex(&sha(body.as_bytes())));
        }
        let (raw, sig) = self.key.sign(&env).map_err(|_| Error::Signing)?.encode();
        let response = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(85))
            .build()
            .map_err(|_| Error::Transport)?
            .request(
                if method == "GET" {
                    reqwest::Method::GET
                } else {
                    reqwest::Method::POST
                },
                format!("http://{}{path}", self.listen),
            )
            .header(ENVELOPE, raw)
            .header(SIGNATURE, sig)
            .body(body)
            .send()
            .await
            .map_err(|_| Error::Transport)?;
        if !response.status().is_success() {
            return Err(Error::Rejected(response.status().as_u16()));
        }
        serde_json::from_slice(&response.bytes().await.map_err(|_| Error::Transport)?)
            .map_err(|_| Error::Response)
    }
    async fn list(&self) -> Result<Vec<Value>> {
        let mut v = self.send(Uuid::nil(), "", String::new()).await?;
        v[self.collection]
            .as_array_mut()
            .map(std::mem::take)
            .ok_or(Error::Response)
    }
}

struct Controller<'a> {
    config: &'a Config,
    edge: Endpoint,
    service: Endpoint,
}
impl Controller<'_> {
    async fn edge(&self, op: &str, body: String) -> Result<Report> {
        let wid = self.config.account_wid;
        let v = self.edge.send(wid, op, body).await?;
        let report: Report = serde_json::from_value(v).map_err(|_| Error::Response)?;
        if report.account_wid != wid || report.state.is_empty() {
            return Err(Error::Response);
        }
        Ok(report)
    }
    async fn workspace(&self, activate: bool) -> Result<()> {
        let wid = self.config.account_wid;
        let v = self
            .service
            .send(
                wid,
                if activate { "activate" } else { "deactivate" },
                String::new(),
            )
            .await?;
        if v["wid"] != wid.to_string() || v["epoch"] != self.service.epoch || v["ready"] != activate
        {
            return Err(Error::Response);
        }
        Ok(())
    }
    async fn status(&self) -> Result<Report> {
        let wid = self.config.account_wid;
        let mut report = Report {
            account_wid: wid,
            state: "node".into(),
            ..Default::default()
        };
        for item in self.edge.list().await? {
            if item["accountWid"] == wid.to_string() {
                // Prevent an incorrect wid from draining or rolling back a neighbour.
                if item["accountSha256"] != self.config.account_sha256 {
                    return Err(Error::State);
                }
                report = serde_json::from_value(item).map_err(|_| Error::Response)?;
            }
        }
        for item in self.service.list().await? {
            if item["wid"] == wid.to_string() {
                if item["epoch"] != self.service.epoch {
                    return Err(Error::State);
                }
                report.workspace_ready = item["ready"].as_bool().ok_or(Error::Response)?;
            }
        }
        Ok(report)
    }
    async fn rollback(&self, mut r: Report) -> Result<Report> {
        if r.state == "node" {
            return if r.workspace_ready {
                Err(Error::State)
            } else {
                Ok(r)
            };
        }
        if r.state == "active" {
            r = self.edge("drain", String::new()).await?;
        }
        if r.state != "draining" {
            return Err(Error::State);
        }
        self.workspace(false).await?;
        self.edge("withdraw", r.route_epoch.to_string()).await
    }
    async fn project(&self, stage: bool) -> Result<Report> {
        let c = self.config;
        let snapshot = if stage {
            c.preview
                .as_ref()
                .or(c.frozen.as_ref())
                .ok_or(Error::Config)?
        } else {
            c.verified()?
        };
        self.edge(
            if stage { "stage" } else { "import" },
            c.projection(snapshot)?,
        )
        .await
    }
    async fn execute(&self, action: &str) -> Result<Report> {
        let mut status = self.status().await?;
        match action {
            "status" => return Ok(status),
            "rollback-to-node" => return self.rollback(status).await,
            "disconnect-ws" => {
                let mut r = self.edge("disconnect-ws", String::new()).await?;
                r.workspace_ready = status.workspace_ready;
                return Ok(r);
            }
            "stage-edge-drain" | "import-edge" | "flip-active" | "run" => {}
            _ => return Err(Error::Config),
        }
        if status.state == "active" {
            if !status.workspace_ready {
                return Err(Error::State);
            }
            // A lost activate response can leave old relays to be cancelled.
            if matches!(action, "run" | "flip-active") {
                status.disconnected_ws = self
                    .edge("disconnect-ws", String::new())
                    .await?
                    .disconnected_ws;
            }
            return Ok(status);
        }
        if status.state == "node" && status.workspace_ready {
            return Err(Error::State);
        }
        if action == "stage-edge-drain" {
            return self.project(true).await;
        }
        let started_here = action == "run" && status.state == "node";
        if started_here {
            status = self.project(true).await?;
        }
        if status.state != "draining" || status.route_epoch != 1 {
            return Err(Error::State);
        }
        // Replaying the verified projection also gates a standalone flip.
        let prepare = async {
            let mut r = self.project(false).await?;
            r.workspace_ready = status.workspace_ready;
            if action != "import-edge" {
                self.workspace(true).await?;
                r.workspace_ready = true;
            }
            Ok(r)
        }
        .await;
        let imported = match prepare {
            Ok(r) => r,
            Err(err) => {
                if started_here {
                    self.rollback(status)
                        .await
                        .map_err(|_| Error::RollbackIncomplete)?;
                }
                return Err(err);
            }
        };
        if action == "import-edge" {
            return Ok(imported);
        }
        // G commits even if the reply is lost. Never stop W on an ambiguous
        // result. A fresh signature safely retries the idempotent activation.
        let mut result = match self.edge("activate", String::new()).await {
            Ok(r) => r,
            Err(_) => self
                .edge("activate", String::new())
                .await
                .map_err(|_| Error::ActivationUnconfirmed)?,
        };
        if result.state != "active" {
            return Err(Error::ActivationUnconfirmed);
        }
        result.imported_sessions = imported.imported_sessions;
        result.imported_resources = imported.imported_resources;
        result.workspace_ready = true;
        Ok(result)
    }
}

pub async fn execute(config: &Config, action: &str) -> Result<Report> {
    if config.account_wid.is_nil() || config.edge_admin_listen == config.service_admin_listen {
        return Err(Error::Config);
    }
    files::private(&config.edge_admin_key, false).map_err(|_| Error::Config)?;
    let lock = File::open(&config.edge_admin_key).map_err(|_| Error::Config)?;
    let edge = Endpoint::new(
        config.edge_admin_listen,
        &config.edge_admin_key,
        config.edge_cut_epoch,
        "accounts",
    )?;
    let service = Endpoint::new(
        config.service_admin_listen,
        &config.service_admin_key,
        config.workspace_epoch,
        "workspaces",
    )?;
    if edge.key.same_as(&service.key) {
        return Err(Error::Config);
    }
    lock.try_lock().map_err(|_| Error::Busy)?;
    Controller {
        config,
        edge,
        service,
    }
    .execute(action)
    .await
}

fn run(args: &[OsString]) -> ExitCode {
    let command = || -> Result<Report> {
        let [action, path] = args else {
            return Err(Error::Config);
        };
        let config = files::json(Path::new(path)).map_err(|_| Error::Config)?;
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| Error::Config)?
            .block_on(execute(&config, action.to_str().ok_or(Error::Config)?))
    };
    match command() {
        Ok(r) => {
            println!("{}", serde_json::json!(r));
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("unified-cutover failed ({e:?})");
            ExitCode::FAILURE
        }
    }
}
