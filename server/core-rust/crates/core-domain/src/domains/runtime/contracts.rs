//! Use the domain contracts directly so adapter signatures are checked together.
pub use crate::domains::{
    approvals, attachments, devices, external_bots, groups, jobs, routines, todos, vault,
};

/// Read-only part of the D04 Views port. The D04 owner delegates the
/// wake check here alongside its existing preview and hold providers.
pub trait DeviceWake<R>: Send + Sync {
    fn wake_operation<'a>(
        &'a self,
        read: &'a mut R,
        id: &'a str,
    ) -> crate::domains::sync_push::Pending<'a, devices::Operation>;
}
