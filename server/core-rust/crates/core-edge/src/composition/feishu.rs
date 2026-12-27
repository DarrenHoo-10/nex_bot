//! Install on both states returned by Gateway::install. The edge job
//! registry is started once by the public listener supervisor. D02 resolves
//! /feishu/s/{token} to its registered W or legacy backend.
pub use crate::domains::shared_feishu::Shared as SharedFeishu;
use crate::{EdgeState, domains::identity::Gateway, http::jobs};
use core_domain::{CoreError, Result, access::Principal};
use core_wire::internal::Target;
use std::{collections::HashSet, sync::Arc};

impl EdgeState {
    pub fn with_shared_feishu(self, c: Arc<SharedFeishu>) -> Result<Self> {
        let gateway = self.service::<Arc<Gateway>>()?;
        let job = self.service::<jobs::Authorization>()?;
        self.store()?;
        if !matches!(job.0.principal(), Principal::Job(_))
            || c.primary.is_nil()
            || c.primary == job.0.wid()
        {
            return Err(CoreError::Forbidden);
        }
        if c.app.as_ref().is_some_and(|app| app.trim().is_empty()) {
            eprintln!("ERROR: missing shared Feishu application ID");
            return Err(CoreError::MissingService);
        }
        let mut seen = HashSet::new();
        let mut keys = Vec::with_capacity(c.links.len() * 2);
        for link in &c.links {
            for key in [&link.outbound, &link.inbound] {
                if keys.iter().any(|&prior| key.same_as(prior)) {
                    return Err(CoreError::Invalid);
                }
                keys.push(key);
            }
            if !seen.insert(link.target.wid)
                || (link.target.wid == c.primary) != (link.target.target == Target::Workspace)
                || !gateway.accepts_channel(link.target, link.epoch)
            {
                return Err(CoreError::Invalid);
            }
        }
        if !seen.contains(&c.primary) {
            eprintln!("ERROR: missing primary Feishu workspace link");
            return Err(CoreError::MissingService);
        }
        Ok(self.with_service(c))
    }
}
