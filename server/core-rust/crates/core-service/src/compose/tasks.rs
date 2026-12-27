//! Read stored workflow records without inventing live worker facts.
use super::missing;
use core_domain::domains::{routines, todos::Pending};
use core_store::postgres::PgRead;

pub(super) struct PendingRuntime;
impl routines::Reader<PgRead> for PendingRuntime {
    fn detail<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, routines::Detail> {
        Box::pin(async { Err(missing("D11 routines / D08 task detail")) })
    }
}
