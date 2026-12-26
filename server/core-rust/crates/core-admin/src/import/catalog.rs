//! Register production projections once for both offline inspection and audit totals.
use super::{Disposition, Mapping};
use crate::mapping::*;

pub(super) const DOMAINS: &[(&str, &[Mapping])] = &[
    ("D01", public_assets::TABLES),
    ("D02", identity::TABLES),
    ("D02", identity::WORKSPACE),
    ("D03", sync_push::TABLES),
    ("D04", devices::TABLES),
    ("D07", conversations::TABLES),
    ("D08", conversations::sessions::PROJECTIONS),
    ("D09", approvals::TABLES),
    ("D10", todos::TABLES),
    ("D11", routines::TABLES),
    ("D12", jobs::TABLES),
    ("D13", groups::TABLES),
    ("D14", attachments::TABLES),
    ("D16", vault::TABLES),
];

pub(super) fn domain(m: &Mapping) -> &'static str {
    m.domain
        .or_else(|| {
            DOMAINS.iter().find_map(|(domain, maps)| {
                maps.iter()
                    .any(|other| other.source == m.source && other.target == m.target)
                    .then_some(*domain)
            })
        })
        .unwrap_or("unassigned")
}

pub(super) fn reason(m: &Mapping) -> &'static str {
    m.filter_reason.unwrap_or(match (m.disposition, m.source) {
        (Disposition::Skip, _) => "skip",
        (Disposition::Rebuild, _) => "rebuild",
        (_, "auto_approval_settings") => "default_script",
        (_, "chat_attachments") => "offloaded",
        (_, "secrets") => "other_authority",
        (Disposition::Split, _) => "other_projection",
        _ => "mapping_filter",
    })
}
