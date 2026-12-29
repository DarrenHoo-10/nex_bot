//! Only the verified installation selects the process and database names.
//! Per-call state also lets independent drills run in separate processes.
use super::Mode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Targets {
    pub base: &'static str,
    pub prefix: &'static str,
    pub node: &'static str,
    pub http: u16,
    pub pg: u16,
    pub restore: u16,
    pub edge: &'static str,
    pub workspace: &'static str,
    pub legacy: &'static str,
    pub export: &'static str,
    pub database: &'static str,
}

impl Mode {
    pub const fn targets(self) -> Targets {
        match self {
            Self::Production => Targets {
                base: super::PRODUCTION,
                prefix: "cn.nexorai.core",
                node: "cn.nexorai.nexbot-core",
                http: 8799,
                pg: 55432,
                restore: 55433,
                edge: "system/cn.nexorai.core.edge",
                workspace: "system/cn.nexorai.core.workspace",
                legacy: "system/cn.nexorai.core.legacy",
                export: "system/cn.nexorai.core.export",
                database: "system/cn.nexorai.core.pg17",
            },
            Self::Drill => Targets {
                base: super::DRILL,
                prefix: "cn.nexorai.drill",
                node: "cn.nexorai.drill.node",
                http: 18799,
                pg: 56432,
                restore: 56433,
                edge: "system/cn.nexorai.drill.edge",
                workspace: "system/cn.nexorai.drill.workspace",
                legacy: "system/cn.nexorai.drill.legacy",
                export: "system/cn.nexorai.drill.export",
                database: "system/cn.nexorai.drill.pg17",
            },
        }
    }
}
impl Targets {
    pub(crate) fn export_label(self) -> &'static str {
        &self.export["system/".len()..]
    }

    pub(crate) fn labels(self) -> [&'static str; 4] {
        [self.database, self.legacy, self.edge, self.workspace].map(|id| &id["system/".len()..])
    }
}

#[test]
fn production_keeps_every_installed_name_and_socket() {
    let p = Mode::Production.targets();
    assert_eq!(p.base, "/Users/Shared/nexbot-local");
    assert_eq!(p.prefix, "cn.nexorai.core");
    assert_eq!(p.node, "cn.nexorai.nexbot-core");
    assert_eq!(
        p.labels(),
        [
            "cn.nexorai.core.pg17",
            "cn.nexorai.core.legacy",
            "cn.nexorai.core.edge",
            "cn.nexorai.core.workspace"
        ]
    );
    assert_eq!(p.export, "system/cn.nexorai.core.export");
    assert_eq!((p.http, p.pg, p.restore), (8799, 55432, 55433));
    let d = Mode::Drill.targets();
    assert_eq!(d.base, "/Users/Shared/nexbot-drill");
    assert_eq!(d.node, "cn.nexorai.drill.node");
    assert_eq!((d.http, d.pg, d.restore), (18799, 56432, 56433));
    assert_eq!(d.export, "system/cn.nexorai.drill.export");
    assert!(
        d.labels()
            .iter()
            .all(|label| label.starts_with("cn.nexorai.drill."))
    );
}
