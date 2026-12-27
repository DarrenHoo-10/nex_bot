//! Read stored workflow records without inventing live worker facts.
use super::missing;
use core_domain::domains::{jobs, routines, todos::Pending};
use core_store::postgres::PgRead;
use serde_json::Value;

pub(super) struct PendingRuntime;
impl routines::Reader<PgRead> for PendingRuntime {
    fn detail<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, routines::Detail> {
        Box::pin(async { Err(missing("D11 routines / D08 task detail")) })
    }
}

fn unavailable<'a, T: Send + 'a>() -> Pending<'a, T> {
    Box::pin(async { Err(missing("D12 jobs / D08 task facts")) })
}
impl jobs::Reader<PgRead> for PendingRuntime {
    fn context<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, jobs::ToolContext> {
        unavailable()
    }
    fn worker_tasks<'a>(&'a self, _: &'a mut PgRead) -> Pending<'a, Vec<String>> {
        unavailable()
    }
    fn facts<'a>(
        &'a self,
        _: &'a mut PgRead,
        _: &'a str,
        _: Option<&'a str>,
        _: Option<&'a str>,
    ) -> Pending<'a, jobs::Facts> {
        unavailable()
    }
    fn transcript<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, jobs::Transcript> {
        unavailable()
    }
    fn visual<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, Option<(String, Value)>> {
        unavailable()
    }
}
