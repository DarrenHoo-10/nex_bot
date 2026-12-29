//! Trusted WeCom cutover composition helpers for G.
//!
//! Production G must call `load_required` with the controller-pinned
//! `<base>/config/wecom-<cut_id>.json`, raw-byte lowercase SHA-256, and
//! independently sourced `{primary} ∪ legacy` frozen roster, configure
//! `Gateway::with_wecom_readiness(WecomReadiness::pending())`, and attach the
//! manifest via `EdgeState::with_wecom_cutover` on the public `EdgeState`.
//! Only isolated `local-compose` fixtures may explicitly omit a manifest.
use crate::{
    EdgeState,
    domains::{
        identity::Gateway,
        wecom::{Cutover, WecomReadiness},
    },
    http::jobs,
};
use core_domain::{
    CoreError, Result,
    access::Principal,
    domains::{
        identity::{hex, sha},
        wecom::{Inventory, now},
    },
};
use std::{
    collections::{BTreeSet, HashSet},
    fs::{self, OpenOptions},
    io::Read,
    path::{Component, Path},
    sync::Arc,
};
use uuid::Uuid;

const MAX_INVENTORY_BYTES: u64 = 16 * 1024 * 1024;

/// Independently sourced inputs required by production G to load and validate
/// the WeCom cutover handoff manifest.
pub struct CutoverSpec<'a> {
    pub wid: Uuid,
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    pub primary: Uuid,
    pub legacy: &'a HashSet<Uuid>,
    pub config_dir: &'a Path,
    pub inventory: &'a Path,
    pub sha256: &'a str,
    pub owner_ref: &'a Path,
}

fn valid_sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn clean_absolute(path: &Path) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
}

fn check_no_symlinks_on_ancestors(path: &Path) -> Result<()> {
    for ancestor in path.ancestors() {
        let meta = fs::symlink_metadata(ancestor).map_err(|_| CoreError::Invalid)?;
        if meta.is_symlink() {
            return Err(CoreError::Invalid);
        }
        if ancestor != path && !meta.is_dir() {
            return Err(CoreError::Invalid);
        }
    }
    Ok(())
}

fn read_private_file(path: &Path, owner_ref: &Path) -> Result<Vec<u8>> {
    check_no_symlinks_on_ancestors(path)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let f = options.open(path).map_err(|_| CoreError::Invalid)?;
    let meta = f.metadata().map_err(|_| CoreError::Invalid)?;
    if !meta.is_file() || meta.is_symlink() || meta.len() > MAX_INVENTORY_BYTES {
        return Err(CoreError::Invalid);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let owner_uid = fs::symlink_metadata(owner_ref)
            .map_err(|_| CoreError::Invalid)?
            .uid();
        // Edge-private regular file with no hardlinks, no exec/special bits,
        // no group/other bits (0400/0600), and same owner as edge's root key.
        if meta.nlink() != 1 || meta.mode() & 0o7177 != 0 || meta.uid() != owner_uid {
            return Err(CoreError::Invalid);
        }
    }
    #[cfg(not(unix))]
    let _ = owner_ref;
    let mut bytes = Vec::new();
    f.take(MAX_INVENTORY_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| CoreError::Invalid)?;
    if bytes.len() as u64 > MAX_INVENTORY_BYTES {
        return Err(CoreError::Invalid);
    }
    Ok(bytes)
}

/// Strictly load and validate the required WeCom cutover manifest for official G.
/// Rejects arbitrary paths, symlinks/hardlinks, broad permissions, wrong owner,
/// SHA-256 mismatch, duplicate JSON keys, extra fields, roster mismatch,
/// future unverified `created_at`, and cross-account live 15-minute collisions.
pub fn load_required(spec: CutoverSpec<'_>) -> Result<Cutover> {
    if spec.wid.is_nil()
        || spec.cut_id.is_nil()
        || spec.cut_epoch == 0
        || !valid_sha256(spec.sha256)
    {
        return Err(CoreError::Invalid);
    }
    if !clean_absolute(spec.config_dir)
        || spec.config_dir.file_name().and_then(|s| s.to_str()) != Some("config")
        || spec.config_dir.parent().is_none()
        || !clean_absolute(spec.inventory)
    {
        return Err(CoreError::Invalid);
    }
    let expected_path = spec.config_dir.join(format!("wecom-{}.json", spec.cut_id));
    if spec.inventory.as_os_str() != expected_path.as_os_str() {
        return Err(CoreError::Invalid);
    }
    let bytes = read_private_file(spec.inventory, spec.owner_ref)?;
    if hex(&sha(&bytes)) != spec.sha256 {
        return Err(CoreError::Invalid);
    }
    let inventory = Inventory::parse_strict(&bytes)?;
    if inventory.cut_id != spec.cut_id || inventory.cut_epoch != spec.cut_epoch {
        return Err(CoreError::Invalid);
    }
    if spec.primary.is_nil()
        || spec.primary == spec.wid
        || spec.legacy.contains(&Uuid::nil())
        || spec.legacy.contains(&spec.wid)
        || spec.legacy.contains(&spec.primary)
    {
        return Err(CoreError::Invalid);
    }
    let mut expected = BTreeSet::new();
    expected.insert(spec.primary);
    expected.extend(spec.legacy.iter().copied());
    inventory.validate_live(&expected, now())?;
    Ok(Cutover {
        expected,
        inventory,
    })
}

impl EdgeState {
    /// Attach the strictly validated WeCom cutover manifest to the public
    /// `EdgeState` (where `wecom.registry` `Phase::Recover` runs).
    ///
    /// Requires `Gateway` to have been configured with
    /// `WecomReadiness::pending()` before `Gateway::install` so both listeners,
    /// legacy enrollment, and the legacy WeCom bridge stay fail-closed (503 Busy)
    /// until `Recover` installs or fingerprint-verifies the manifest after
    /// acquiring the edge write lease.
    pub fn with_wecom_cutover(self, cutover: Cutover) -> Result<Self> {
        let gateway = self.service::<Arc<Gateway>>()?;
        let job = self.service::<jobs::Authorization>()?;
        let readiness = self.service::<WecomReadiness>()?;
        self.store()?;
        if !matches!(job.0.principal(), Principal::Job(_))
            || !readiness.is_required()
            || cutover.inventory.cut_epoch != job.0.cut_epoch()
            || cutover.expected != gateway.wecom_frozen_roster()
        {
            return Err(CoreError::Invalid);
        }
        let bridge = gateway.wecom_bridge()?;
        Ok(self.with_service(cutover).with_service(bridge))
    }
}
