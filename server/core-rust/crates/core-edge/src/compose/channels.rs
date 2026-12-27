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
    shutdown: CancellationToken,
    handoff: Option<Handoff>,
}

impl Authority for Accounts {
    fn authorized(&self, target: RouteTarget) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async move {
            if target.wid != self.primary || target.target != Target::Workspace {
                return Err(CoreError::Forbidden);
            }
            let mut tx = self.gateway.read().await?;
            let owner = tx.feishu_account(target.wid).await?;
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

pub(super) fn install(
    gateway: Arc<Gateway>,
    shutdown: CancellationToken,
    link: Link,
    cipher: WorkspaceCipher,
    handoff: Option<Handoff>,
) -> Result<(http::AppState, http::AppState)> {
    let primary = link.target.wid;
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
        links: vec![link],
        cipher,
        authority: Arc::new(Accounts {
            gateway: gateway.clone(),
            primary,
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
