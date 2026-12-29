//! Signed client for Multi-W's loopback admin listener (`/internal/admin/workspaces`).
//! Shared by Unified Mode account deletion (Batch 3B) and dynamic activation (Batch 3A).
use super::*;
use core_wire::{
    domains::identity::{ENVELOPE, SIGNATURE},
    internal::{RouteTarget, Target},
};
use std::{net::SocketAddr, time::Duration};

const ADMIN_BASE: &str = "/internal/admin/workspaces";
const MAX_RESPONSE_BYTES: usize = 65_536;
// Cover Multi-W's 60s START_LIMIT and 18s STOP_LIMIT with margin.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(85);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceSlotStatus {
    pub wid: Uuid,
    pub epoch: u64,
    pub ready: bool,
}

#[derive(Clone)]
pub struct WorkspaceAdminClient {
    listen: SocketAddr,
    key: Key,
    epoch: u64,
    client: reqwest::Client,
}

impl WorkspaceAdminClient {
    pub fn new(listen: SocketAddr, key: Key, epoch: u64) -> Result<Self> {
        if !listen.ip().is_loopback() || listen.port() == 0 || epoch == 0 || epoch > i64::MAX as u64
        {
            return Err(CoreError::Invalid);
        }
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(CLIENT_TIMEOUT)
            .build()
            .map_err(|_| CoreError::Internal)?;
        Ok(Self {
            listen,
            key,
            epoch,
            client,
        })
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub async fn activate(&self, wid: Uuid, call: &Call) -> Result<()> {
        self.mutate(wid, true, call).await
    }

    pub async fn deactivate(&self, wid: Uuid, call: &Call) -> Result<()> {
        self.mutate(wid, false, call).await
    }

    pub async fn list(&self, call: &Call) -> Result<Vec<WorkspaceSlotStatus>> {
        let value = self.send("GET", ADMIN_BASE, Uuid::nil(), 0, call).await?;
        let items = value["workspaces"].as_array().ok_or(CoreError::Busy)?;
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let wid = item["wid"]
                .as_str()
                .and_then(|s| Uuid::parse_str(s).ok())
                .ok_or(CoreError::Busy)?;
            let epoch = item["epoch"].as_u64().ok_or(CoreError::Busy)?;
            let ready = item["ready"].as_bool().ok_or(CoreError::Busy)?;
            out.push(WorkspaceSlotStatus { wid, epoch, ready });
        }
        Ok(out)
    }

    async fn mutate(&self, wid: Uuid, activate: bool, call: &Call) -> Result<()> {
        if wid.is_nil() {
            return Err(CoreError::Invalid);
        }
        let op = if activate { "activate" } else { "deactivate" };
        let path = format!("{ADMIN_BASE}/{wid}/{op}");
        let value = self.send("POST", &path, wid, self.epoch, call).await?;
        if value["wid"].as_str() != Some(&wid.to_string())
            || value["epoch"].as_u64() != Some(self.epoch)
            || value["ready"].as_bool() != Some(activate)
        {
            return Err(CoreError::Busy);
        }
        Ok(())
    }

    async fn send(
        &self,
        method: &str,
        path: &str,
        wid: Uuid,
        epoch: u64,
        call: &Call,
    ) -> Result<Value> {
        call.check()?;
        let env = envelope(
            RouteTarget {
                wid,
                target: Target::Workspace,
            },
            epoch,
            Uuid::new_v4(),
            None,
            format!("{method} {path}"),
            path,
        )?;
        let (raw, sig) = self.key.sign(&env)?.encode();
        let req_method = match method {
            "GET" => reqwest::Method::GET,
            "POST" => reqwest::Method::POST,
            _ => return Err(CoreError::Invalid),
        };
        let url = format!("http://{}{path}", self.listen);
        let send = async {
            let mut response = self
                .client
                .request(req_method, url)
                .header(ENVELOPE, raw)
                .header(SIGNATURE, sig)
                .send()
                .await
                .map_err(|_| CoreError::Busy)?;
            if !response.status().is_success() {
                let status = response.status().as_u16();
                return Err(match status {
                    400 => CoreError::Invalid,
                    401 => CoreError::Unauthorized,
                    403 => CoreError::Forbidden,
                    409 => CoreError::Conflict,
                    429 => CoreError::RateLimited,
                    504 => CoreError::Timeout,
                    _ => CoreError::Busy,
                });
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| CoreError::Busy)? {
                if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
                    return Err(CoreError::TooLarge);
                }
                bytes.extend_from_slice(&chunk);
            }
            serde_json::from_slice(&bytes).map_err(|_| CoreError::Busy)
        };
        tokio::select! {
            biased;
            () = call.cancel.cancelled() => Err(CoreError::Busy),
            result = tokio::time::timeout_at(call.deadline, send) => {
                result.map_err(|_| CoreError::Timeout)?
            }
        }
    }
}
