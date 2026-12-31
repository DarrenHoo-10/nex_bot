mod cut;
mod host;
mod sync;
use super::{
    Checkpoint, Source,
    catalog::{Catalog, CatalogError, CdcTablesPolicy},
    progress,
    snapshot::{self, SnapshotError},
};
use crate::{Command, switch::files};
use core_domain::site::config::ISSUER;
use rusqlite::{Connection, ErrorCode};
use serde::Deserialize;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::ExitCode,
};

pub(crate) const COMMAND: Command = Command {
    name: "forward",
    run,
};

#[derive(Deserialize)]
#[serde(transparent)]
struct Request(#[serde(deserialize_with = "files::named")] Selection);

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Selection {
    version: u8,
    data: PathBuf,
    primary: bool,
    workspace_key: String,
    generation: String,
    destination: Option<PathBuf>,
}

pub(super) fn private(path: &Path, directory: bool) -> Result<(), SnapshotError> {
    files::private(path, directory).map_err(|_| SnapshotError::Permission)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = path
            .symlink_metadata()
            .map_err(|_| SnapshotError::Permission)?;
        if meta.uid() != nix::unistd::geteuid().as_raw()
            || meta.mode() & 0o7777 != if directory { 0o700 } else { 0o600 }
        {
            return Err(SnapshotError::Permission);
        }
    }
    Ok(())
}

impl Selection {
    fn workspace(&self) -> Result<PathBuf, SnapshotError> {
        if self.version != 1
            || !progress::valid_hex(&self.workspace_key, 64)
            || !progress::valid_hex(&self.generation, 32)
        {
            return Err(SnapshotError::InvalidInput);
        }
        private(&self.data, true)?;
        let workspace = if self.primary {
            self.data.clone()
        } else {
            let dir = self
                .data
                .join("account-workspaces")
                .join(&self.workspace_key);
            files::live_directory(&dir).map_err(|_| SnapshotError::Permission)?;
            dir
        };
        for name in ["core.db", "runtime.db"] {
            files::live_database(&workspace.join(name)).map_err(|_| SnapshotError::Permission)?;
        }
        Ok(workspace)
    }

    fn verify(
        &self,
        core: &Connection,
        runtime: &Connection,
        cp: &Checkpoint,
    ) -> Result<(), SnapshotError> {
        if !cp.valid()
            || cp.core.workspace_key != self.workspace_key
            || cp.core.generation != self.generation
        {
            return Err(SnapshotError::Watermark);
        }
        let catalog = Catalog::production().map_err(|_| SnapshotError::Integrity)?;
        let map_catalog = |err: CatalogError| match err {
            CatalogError::Busy => SnapshotError::Busy,
            _ => SnapshotError::Integrity,
        };
        catalog
            .verify_live_core(core, !self.primary)
            .map_err(map_catalog)?;
        catalog
            .verify_connection(runtime, Source::Runtime, CdcTablesPolicy::Required)
            .map_err(map_catalog)?;
        let subject: String = core
            .query_row(
                "SELECT e.subject FROM main.identity_provider p JOIN main.external_identities e
             ON e.id=p.external_identity_id WHERE p.id=1 AND p.connected=1 AND p.base_url=?1
             AND e.issuer=?1 AND e.status='active' AND e.revoked_at IS NULL AND
             (SELECT count(*) FROM main.external_identities WHERE status='active')=1",
                [ISSUER],
                |row| row.get(0),
            )
            .map_err(|err| match err.sqlite_error_code() {
                Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => SnapshotError::Busy,
                _ => SnapshotError::Permission,
            })?;
        if progress::derive_workspace_key(ISSUER, &subject).as_deref()
            != Ok(self.workspace_key.as_str())
        {
            return Err(SnapshotError::Permission);
        }
        let key = (!self.primary).then_some(self.workspace_key.as_str());
        let workspace = key
            .map(|k| self.data.join("account-workspaces").join(k))
            .unwrap_or_else(|| self.data.clone());
        let secrets =
            crate::import::Secrets::load(&self.data, key).map_err(|_| SnapshotError::Permission)?;
        crate::import::verify_forget_state(core, &workspace, Some(&secrets))
            .map_err(|_| SnapshotError::UnfinishedPrivacy)?;
        let trash = self.data.join("deleted-workspaces");
        files::live_directory(&trash).map_err(|_| SnapshotError::Permission)?;
        let intent = trash.join(format!("{}.json", self.workspace_key));
        if !matches!(intent.symlink_metadata(), Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
            return Err(SnapshotError::UnfinishedPrivacy);
        }
        self.verify_registry(&subject)
    }
}

fn execute(args: &[OsString]) -> Result<Checkpoint, SnapshotError> {
    let [action, file] = args else {
        return Err(SnapshotError::InvalidInput);
    };
    if !cfg!(unix) {
        return Err(SnapshotError::Permission);
    }
    let path = Path::new(file);
    private(path.parent().ok_or(SnapshotError::InvalidInput)?, true)?;
    private(path, false)?;
    let Request(selection) = files::json(path).map_err(|_| SnapshotError::InvalidInput)?;
    let workspace = selection.workspace()?;
    let key = &selection.workspace_key;
    match (action.to_str(), selection.destination.as_deref()) {
        (Some("inspect"), None) => snapshot::with_snapshot(&workspace, key, |core, runtime, cp| {
            selection.verify(core, runtime, cp)?;
            Ok(cp.clone())
        }),
        (Some("snapshot"), Some(dest)) => {
            private(dest.parent().ok_or(SnapshotError::InvalidInput)?, true)?;
            if dest.starts_with(&selection.data) {
                return Err(SnapshotError::InvalidInput);
            }
            snapshot::capture_checked(&workspace, dest, key, |core, runtime, cp| {
                selection.verify(core, runtime, cp)
            })
        }
        _ => Err(SnapshotError::InvalidInput),
    }
}

fn configure_projection(stickers: Option<&Path>) -> super::wire::Result<()> {
    crate::mapping::shared_feishu::configure(None).map_err(super::project::map_import_error)?;
    if let Some(dir) = stickers {
        sync::directory(dir)?;
        crate::mapping::feishu::configure_images(dir).map_err(super::project::map_import_error)?;
    }
    Ok(())
}

fn run(args: &[OsString]) -> ExitCode {
    if let [action, file] = args
        && let Some(
            name @ ("prepare-cut"
            | "request-freeze"
            | "seal-source"
            | "stage-import"
            | "import-frozen"
            | "verify-import"
            | "enter-business-shadow"
            | "verify-leases"
            | "check-devices"
            | "activate-business"
            | "stage-route"
            | "publish-route"),
        ) = action.to_str()
    {
        return match cut::run(name, Path::new(file)) {
            Ok(()) => {
                match name {
                    "activate-business" => {
                        println!("writer admission recorded; no services started or routes changed")
                    }
                    "stage-route" | "publish-route" => {
                        println!("{name} complete; offline manifest only, no gateway reload")
                    }
                    "verify-leases" => println!("both business leases verified; no route changes"),
                    _ => println!("{name} complete; activation=false"),
                }
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("{name}: {error:?}");
                ExitCode::FAILURE
            }
        };
    }
    if let [action, path] = args
        && (action == "prepare-shadow" || action == "verify-empty-shadow")
    {
        return match super::peer::provision(Path::new(path), action == "verify-empty-shadow") {
            Ok(()) => {
                println!("empty shadow verified, activation=false");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("forward shadow: {error:?}");
                ExitCode::FAILURE
            }
        };
    }
    if let [action, path] = args
        && action == "sync-once"
    {
        return match sync::once(Path::new(path)) {
            Ok(count) => {
                println!("shadow round: {count} accounts, activation=false");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("forward sync: {error:?}");
                ExitCode::FAILURE
            }
        };
    }
    match execute(args) {
        Ok(cp) => {
            println!(
                "source verified: core={} runtime={} target_commit=unverified",
                cp.core.seq, cp.runtime.seq
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("forward: {error}");
            ExitCode::FAILURE
        }
    }
}
