//! Mount once on W's private router when the cutover role is active.
use crate::{
    domains::identity::WorkspaceAuth,
    probes::{SiteChecks, Workspace},
};
use axum::Router;
use core_domain::{CoreError, Result, access::WriteFence};

pub fn attach<C: SiteChecks>(
    listener: Router,
    auth: &WorkspaceAuth,
    fence: WriteFence,
    checks: C,
) -> Result<Router> {
    if auth.wid != fence.wid() || auth.epoch != fence.cut_epoch() {
        return Err(CoreError::StaleFence);
    }
    let writer = auth
        .store
        .probe_todos(fence)
        .map_err(|_| CoreError::StaleFence)?;
    Ok(listener.merge(Workspace::router(
        writer,
        checks,
        auth.incoming.clone(),
        auth.store.revoked(),
    )))
}
