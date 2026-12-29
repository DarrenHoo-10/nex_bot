//! The W -> G scan registrar is independent of shared channel ownership.
use super::*;
use crate::composition::feishu::SharedFeishu;
use core_domain::domains::shared_feishu::Link;
use core_wire::internal::{RouteTarget, Target};

fn address(endpoint: &Endpoint) -> Result<String> {
    match endpoint {
        Endpoint::Loopback(addr) => Ok(addr.to_string()),
        #[cfg(unix)]
        Endpoint::Unix(path) => Ok(path.to_str().ok_or(CoreError::Invalid)?.to_owned()),
    }
}

pub(super) fn install(
    gateway: Arc<Gateway>,
    shutdown: CancellationToken,
    workspace: &Endpoint,
    primary: Uuid,
    epoch: u64,
    keys: [&Key; 2],
) -> Result<(http::AppState, http::AppState)> {
    let link = Link::new(
        RouteTarget {
            wid: primary,
            target: Target::Workspace,
        },
        epoch,
        keys[0].clone(),
        keys[1].clone(),
        &address(workspace)?,
    )?;
    let scans = Arc::new(SharedFeishu { link });
    let (public, internal) = gateway.install(shutdown);
    Ok((
        public.with_shared_feishu(scans.clone())?,
        internal.with_shared_feishu(scans)?,
    ))
}
