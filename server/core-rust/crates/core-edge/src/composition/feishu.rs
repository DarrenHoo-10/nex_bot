//! Private D19 scan registration requires the primary workspace return key.
//! No ownership receipt, app credentials or shared channel are installed.
pub use crate::domains::shared_feishu::Shared as SharedFeishu;
use crate::{EdgeState, domains::identity::Gateway, http::jobs};
use core_domain::{CoreError, Result, access::Principal};
use std::sync::Arc;

impl EdgeState {
    pub fn with_shared_feishu(self, scans: Arc<SharedFeishu>) -> Result<Self> {
        let gateway = self.service::<Arc<Gateway>>()?;
        let job = self.service::<jobs::Authorization>()?;
        self.store()?;
        let link = &scans.link;
        if !matches!(job.0.principal(), Principal::Job(_))
            || link.target.wid == job.0.wid()
            || !gateway.accepts_scan(link.target, link.epoch)
            || link.outbound.same_as(&link.inbound)
        {
            return Err(CoreError::Forbidden);
        }
        Ok(self.with_service(scans))
    }
}
