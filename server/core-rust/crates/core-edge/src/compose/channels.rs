//! Gateway channel ownership belongs to the running writer. A shared socket
//! additionally needs a controller receipt for the old receiver's disconnect.
use super::*;
use crate::{
    composition::feishu::SharedFeishu,
    domains::shared_feishu::{Authority, Ownership},
};
use core_domain::{domains::shared_feishu::Link, legacy_crypto::WorkspaceCipher};
use core_wire::internal::{RouteTarget, Target};
use futures_util::future::BoxFuture;

#[derive(Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
pub(super) struct Handoff {
    app: String,
    disconnected: i64,
    last_key: Option<String>,
    catchup: String,
}

struct Accounts {
    gateway: Arc<Gateway>,
    primary: Uuid,
    legacy: HashSet<Uuid>,
    shutdown: CancellationToken,
    handoff: Option<Handoff>,
}

impl Authority for Accounts {
    fn authorized(&self, target: RouteTarget) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async move {
            match target.target {
                Target::Legacy if self.legacy.contains(&target.wid) => {
                    self.gateway.admit_legacy(target.wid).await?;
                }
                Target::Workspace if target.wid == self.primary => {}
                _ => return Err(CoreError::Forbidden),
            }
            let mut tx = self.gateway.read().await?;
            let owner = tx.feishu_account(target.wid).await?;
            // Legacy identities live in the gateway directory, not in the
            // primary workspace's finance / external identity projection.
            if target.target == Target::Legacy {
                return Ok(true);
            }
            match tx
                .finance_active(target.wid, None, &owner.issuer, &owner.subject)
                .await
            {
                Ok(()) => Ok(true),
                Err(CoreError::Forbidden | CoreError::Unauthorized) => Ok(false),
                Err(e) => Err(e),
            }
        })
    }

    fn ownership(&self, app: &str) -> Result<Ownership> {
        let receipt = self
            .handoff
            .as_ref()
            .filter(|h| h.app == app && h.disconnected > 0)
            .ok_or(CoreError::Forbidden)?;
        Ok(Ownership {
            revoked: self.shutdown.child_token(),
            disconnected: receipt.disconnected,
            last_key: receipt.last_key.clone(),
            catchup: receipt.catchup.clone(),
        })
    }
}

fn address(endpoint: &Endpoint) -> Result<String> {
    match endpoint {
        Endpoint::Loopback(addr) => Ok(addr.to_string()),
        #[cfg(unix)]
        Endpoint::Unix(path) => Ok(path.to_str().ok_or(CoreError::Invalid)?.to_owned()),
    }
}

pub(super) fn links(
    legacy: &HashSet<Uuid>,
    node: &Endpoint,
    node_key: &Key,
    workspace: &Endpoint,
    primary: Uuid,
    epoch: u64,
    keys: [&Key; 2],
) -> Result<Vec<Link>> {
    let mut links = Vec::with_capacity(1 + legacy.len());
    links.push(Link::new(
        RouteTarget {
            wid: primary,
            target: Target::Workspace,
        },
        epoch,
        keys[0].clone(),
        keys[1].clone(),
        &address(workspace)?,
    )?);
    let address = address(node)?;
    for &wid in legacy {
        let (outbound, inbound) = node_key.legacy_feishu_keys(wid)?;
        links.push(Link::new(
            RouteTarget {
                wid,
                target: Target::Legacy,
            },
            epoch,
            outbound,
            inbound,
            &address,
        )?);
    }
    Ok(links)
}

pub(super) fn install(
    gateway: Arc<Gateway>,
    shutdown: CancellationToken,
    links: Vec<Link>,
    cipher: WorkspaceCipher,
    handoff: Option<Handoff>,
) -> Result<(http::AppState, http::AppState)> {
    let primary = links
        .iter()
        .find(|l| l.target.target == Target::Workspace)
        .ok_or(CoreError::MissingService)?
        .target
        .wid;
    let legacy = links
        .iter()
        .filter(|l| l.target.target == Target::Legacy)
        .map(|l| l.target.wid)
        .collect();
    if handoff.as_ref().is_some_and(|h| {
        h.app.trim().is_empty() || h.disconnected <= 0 || h.catchup.trim().is_empty()
    }) {
        eprintln!("D18 shared Feishu requires a complete handoff receipt");
        return Err(CoreError::Invalid);
    }
    let shared = Arc::new(SharedFeishu {
        primary,
        app: handoff.as_ref().map(|h| h.app.clone()),
        managed: handoff.is_some(),
        links,
        cipher,
        authority: Arc::new(Accounts {
            gateway: gateway.clone(),
            primary,
            legacy,
            shutdown: shutdown.clone(),
            handoff,
        }),
    });
    let (public, internal) = gateway.install(shutdown);
    let attach = |state: http::AppState| -> Result<_> {
        let state = state.with_shared_feishu(shared.clone())?;
        match core_service::compose::stock()? {
            Some(stock) => state.with_finance(stock),
            None => Ok(state),
        }
    };
    Ok((attach(public)?, attach(internal)?))
}
