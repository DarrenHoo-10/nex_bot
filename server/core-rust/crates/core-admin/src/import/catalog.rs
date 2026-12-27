//! Register production projections once for both offline inspection and audit totals.
use super::{Disposition, Mapping};
use crate::mapping::*;

/// Domains with no persistent SQLite tables (无需导入).
const NO_IMPORT: &[Mapping] = &[];

pub(super) const DOMAINS: &[(&str, &[Mapping])] = &[
    ("D01", public_assets::TABLES),
    ("D02", identity::TABLES),
    ("D02", identity::WORKSPACE),
    ("D03", sync_push::TABLES),
    ("D04", devices::TABLES),
    // D05 听写（dictation）：无持久化表，无需导入。
    ("D05", NO_IMPORT),
    ("D06", bots::TABLES),
    ("D07", conversations::TABLES),
    ("D08", runtime::TABLES),
    ("D08", conversations::sessions::PROJECTIONS),
    ("D09", approvals::TABLES),
    ("D10", todos::TABLES),
    ("D11", routines::TABLES),
    ("D12", jobs::TABLES),
    ("D13", groups::TABLES),
    ("D14", attachments::TABLES),
    ("D15", models::TABLES),
    ("D16", vault::TABLES),
    ("D17", connectors::TABLES),
    ("D18", shared_feishu::TABLES),
    ("D19", feishu::TABLES),
    ("D20", wecom::TABLES),
    ("D21", finance::TABLES),
    ("D22", external_bots::TABLES),
    ("D23", teams::TABLES),
    ("D24", cli_environment::TABLES),
    ("D25", cli_sessions::TABLES),
];

pub(super) fn validate(domains: &[(&str, &[Mapping])]) -> super::Result<()> {
    let mut destinations = std::collections::BTreeSet::new();
    let mut sources = std::collections::BTreeMap::new();
    for &(domain, maps) in domains {
        for m in maps {
            if m.domain.is_some_and(|d| d != domain) || !destinations.insert((m.source, m.target)) {
                return Err(super::Error::Mapping);
            }
            let (owners, split) = sources
                .entry(m.source)
                .or_insert((std::collections::BTreeSet::new(), true));
            owners.insert(domain);
            *split &= m.disposition == Disposition::Split;
            if owners.len() > 1 && !*split {
                return Err(super::Error::Mapping);
            }
        }
    }
    Ok(())
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_domain_code_maps_only_to_its_own_module() {
        validate(DOMAINS).expect("catalog must validate");

        // Canonical binding of every domain code to its own mapping module slice(s).
        // Prevents cross-wiring such as registering external_bots (D22) under D18 (shared_feishu).
        let expected: &[(&str, &[Mapping])] = &[
            ("D01", public_assets::TABLES),
            ("D02", identity::TABLES),
            ("D02", identity::WORKSPACE),
            ("D03", sync_push::TABLES),
            ("D04", devices::TABLES),
            ("D05", NO_IMPORT),
            ("D06", bots::TABLES),
            ("D07", conversations::TABLES),
            ("D08", runtime::TABLES),
            ("D08", conversations::sessions::PROJECTIONS),
            ("D09", approvals::TABLES),
            ("D10", todos::TABLES),
            ("D11", routines::TABLES),
            ("D12", jobs::TABLES),
            ("D13", groups::TABLES),
            ("D14", attachments::TABLES),
            ("D15", models::TABLES),
            ("D16", vault::TABLES),
            ("D17", connectors::TABLES),
            ("D18", shared_feishu::TABLES),
            ("D19", feishu::TABLES),
            ("D20", wecom::TABLES),
            ("D21", finance::TABLES),
            ("D22", external_bots::TABLES),
            ("D23", teams::TABLES),
            ("D24", cli_environment::TABLES),
            ("D25", cli_sessions::TABLES),
        ];

        assert_eq!(DOMAINS.len(), expected.len(), "DOMAINS entry count drifted");
        let mut slice_owners = std::collections::BTreeMap::<usize, &str>::new();
        for (actual, want) in DOMAINS.iter().zip(expected.iter()) {
            assert_eq!(
                actual.0, want.0,
                "domain code order or label mismatch at {}",
                want.0
            );
            assert!(
                std::ptr::eq(actual.1, want.1),
                "domain {} must bind only to its own mapping module",
                actual.0
            );
            if !actual.1.is_empty() {
                let prev = slice_owners.insert(actual.1.as_ptr() as usize, actual.0);
                assert!(
                    prev.is_none(),
                    "mapping slice for {} was also bound to {:?}",
                    actual.0,
                    prev
                );
            }
            for m in actual.1 {
                assert_eq!(
                    domain(m),
                    actual.0,
                    "mapping ({} -> {}) resolved to wrong domain",
                    m.source,
                    m.target
                );
            }
        }

        // D05 (dictation) is explicitly marked no-import; unmerged domains must not be mislabeled.
        assert!(
            DOMAINS
                .iter()
                .any(|(code, maps)| *code == "D05" && maps.is_empty())
        );
        for unmerged in ["D26", "D27"] {
            assert!(
                !DOMAINS.iter().any(|(code, _)| *code == unmerged),
                "unmerged domain {unmerged} must not claim another module's tables"
            );
        }
        assert!(external_bots::TABLES.iter().all(|m| domain(m) == "D22"));
    }
}
