//! Service configuration written for a single frozen cut by core-admin.
//! These records deliberately do not deserialize the local development DSNs.
use super::{DRILL, LOCAL, Permit, Role};
use core_wire::health::{digest, unique_map};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub const ISSUER: &str = "https://user.nexorai.com.cn";
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Postgres {
    pub socket: PathBuf,
    pub port: u16,
    pub database: String,
    pub role: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Edge {
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    pub wid: Uuid,
    pub primary_wid: Uuid,
    pub public_core_id: String,
    pub issuer: String,
    pub public_origin: String,
    pub release: String,
    pub address: SocketAddr,
    pub socket: PathBuf,
    pub legacy_socket: PathBuf,
    pub workspace_socket: PathBuf,
    pub ui_root: PathBuf,
    pub protection: PathBuf,
    pub postgres: Postgres,
    pub g_to_w_key: PathBuf,
    pub w_to_g_key: PathBuf,
    pub bridge_key: PathBuf,
    pub root_key: PathBuf,
    pub routing_key: PathBuf,
    pub legacy_key: PathBuf,
    #[serde(rename = "shared_feishu_app_id", deserialize_with = "required_id")]
    pub shared_feishu_app_id: Option<String>,
    #[serde(rename = "shared_feishu")]
    pub shared_feishu: Option<Handoff>,
    #[serde(deserialize_with = "unique_map")]
    pub frozen: BTreeMap<Uuid, String>,
    #[serde(rename = "wecom_inventory")]
    pub wecom_inventory: PathBuf,
    #[serde(rename = "wecom_inventory_sha256")]
    pub wecom_inventory_sha256: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Workspace {
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    pub wid: Uuid,
    pub edge: Uuid,
    pub origin: String,
    pub public_core_id: String,
    pub workspace_core_id: String,
    pub release: String,
    pub socket: PathBuf,
    pub edge_socket: PathBuf,
    pub protection: PathBuf,
    pub postgres: Postgres,
    pub g_to_w_key: PathBuf,
    pub w_to_g_key: PathBuf,
    pub bridge_key: PathBuf,
    pub root_key: PathBuf,
    #[serde(rename = "shared_feishu_app_id", deserialize_with = "required_id")]
    pub shared_feishu_app_id: Option<String>,
    #[serde(rename = "shared_feishu")]
    pub shared_feishu: Option<Shared>,
}
fn required_id<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(d)
}
fn origin(base: &Path, s: &str) -> bool {
    if base == Path::new(DRILL) {
        return s == "https://127.0.0.1:18799";
    }
    base == Path::new(LOCAL)
        && url::Url::parse(s).is_ok_and(|u| {
            u.scheme() == "https" && u.host_str().is_some() && u.origin().ascii_serialization() == s
        })
}
fn core_id(s: &str) -> bool {
    !s.trim().is_empty() && s != "personal" && s.trim() == s && !s.chars().any(char::is_control)
}
fn same(file: &Path, base: &Path, rel: &str) -> bool {
    file.as_os_str() == base.join(rel).as_os_str()
}
impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Self::Edge => "edge",
            Self::Workspace => "workspace",
        }
    }
    pub fn pool(self) -> u32 {
        match self {
            Self::Edge => 2,
            Self::Workspace => 6,
        }
    }
    pub fn config(self, base: &Path, cut: Uuid) -> PathBuf {
        base.join(format!("config/{}-{cut}.json", self.name()))
    }
    fn keys(self, base: &Path, keys: [&Path; 4]) -> bool {
        keys.into_iter()
            .zip(["g-to-w", "w-to-g", "bridge", "root"])
            .all(|(k, n)| same(k, base, &format!("config/{}-{n}.bin", self.name())))
    }
}
impl Postgres {
    fn valid(&self, base: &Path, role: Role, cut: Uuid) -> bool {
        self.role == format!("nex_{}", role.name())
            && self.database == format!("nexbot_{}", cut.simple())
            && same(&self.socket, base, "run/pg")
            && self.port
                == if base == Path::new(DRILL) {
                    56432
                } else {
                    55432
                }
    }
}
impl Edge {
    pub fn valid(&self, base: &Path, p: Permit) -> bool {
        let mut dirs = BTreeSet::new();
        self.wid != self.primary_wid
            && !self.wid.is_nil()
            && !self.primary_wid.is_nil()
            && self.cut_id == p.cut_id
            && self.cut_epoch == p.epoch
            && self.issuer == ISSUER
            && core_id(&self.public_core_id)
            && digest(&self.release)
            && origin(base, &self.public_origin)
            && self.address
                == SocketAddr::from((
                    [127, 0, 0, 1],
                    if base == Path::new(DRILL) {
                        18799
                    } else {
                        8799
                    },
                ))
            && self.postgres.valid(base, Role::Edge, p.cut_id)
            && same(&self.socket, base, "run/edge/edge.sock")
            && same(&self.workspace_socket, base, "run/workspace/workspace.sock")
            && same(
                &self.legacy_socket,
                base,
                &format!("legacy/cuts/{}/legacy.sock", p.cut_id),
            )
            && same(&self.protection, base, "recovery/edge")
            && same(&self.ui_root, base, "current/ui")
            && same(&self.routing_key, base, "config/routes.bin")
            && same(&self.legacy_key, base, "config/legacy.bin")
            && Role::Edge.keys(
                base,
                [
                    &self.g_to_w_key,
                    &self.w_to_g_key,
                    &self.bridge_key,
                    &self.root_key,
                ],
            )
            && self.frozen.iter().all(|(id, d)| {
                *id != self.wid
                    && *id != self.primary_wid
                    && !id.is_nil()
                    && digest(d)
                    && dirs.insert(d)
            })
            && same(
                &self.wecom_inventory,
                base,
                &format!("config/wecom-{}.json", p.cut_id),
            )
            && digest(&self.wecom_inventory_sha256)
    }
}
impl Workspace {
    pub fn valid(&self, base: &Path, p: Permit) -> bool {
        p.mode == super::Mode::Workspace
            && self.wid != self.edge
            && !self.wid.is_nil()
            && !self.edge.is_nil()
            && self.cut_id == p.cut_id
            && self.cut_epoch == p.epoch
            && digest(&self.release)
            && self.workspace_core_id == self.public_core_id
            && core_id(&self.public_core_id)
            && origin(base, &self.origin)
            && self.postgres.valid(base, Role::Workspace, p.cut_id)
            && same(&self.socket, base, "run/workspace/workspace.sock")
            && same(&self.edge_socket, base, "run/edge/edge.sock")
            && same(&self.protection, base, "recovery/workspace")
            && Role::Workspace.keys(
                base,
                [
                    &self.g_to_w_key,
                    &self.w_to_g_key,
                    &self.bridge_key,
                    &self.root_key,
                ],
            )
    }
}

#[derive(Clone, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Handoff {
    pub app: String,
    pub disconnected: i64,
    #[serde(deserialize_with = "required_id")]
    pub last_key: Option<String>,
    pub catchup: String,
}
impl Handoff {
    pub fn matches(&self, id: Option<&str>, at: i64) -> bool {
        id == Some(self.app.as_str())
            && !self.app.trim().is_empty()
            && self.app.trim() == self.app
            && (1..=at).contains(&self.disconnected)
            && self.last_key.as_deref().is_none_or(digest)
            && self.catchup == "unconfirmed"
    }
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shared {
    pub app: String,
    pub bot: String,
    pub open_id: String,
}
impl Shared {
    pub fn matches(&self, id: Option<&str>) -> bool {
        id == Some(self.app.as_str())
            && [&self.app, &self.bot, &self.open_id]
                .iter()
                .all(|v| !v.is_empty() && v.trim() == v.as_str())
    }
}
