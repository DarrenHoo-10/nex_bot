use super::*;
// D08 computes this directly from the live grants in PgWrite::propose.
pub(super) const ENTRIES: &[Entry] = &[Entry {
    name: "tool.search",
    scope: Task,
    gate: Direct,
    handler: Handler::Catalog,
}];
