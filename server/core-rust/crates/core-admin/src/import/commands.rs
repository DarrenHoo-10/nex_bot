//! First-cut commands. The controller is the only writer of the handoff
//! journal. This program never takes a service lease or changes authority.
use super::*;
use serde::{Deserialize, Serialize};
use std::{io::Write, path::PathBuf, time::Instant};

pub(crate) mod approvals;
mod contract;
pub(crate) use contract::frozen_session_counts;
#[cfg(all(test, windows))]
pub(crate) use contract::load_installed_feishu;
mod database;
pub(crate) use database::check_forward_registry;
pub use database::verify_control_role;
mod evidence;
pub(crate) mod forward;
pub(crate) mod mappings;
mod preparation;
mod receipts;
pub(crate) mod shared;
mod stock;
use contract::{Action, Inputs, Request};
use database::{Batch, Destination};
use evidence::Progress;
use mappings::{Layout, Registry};
use preparation::{Hooks, Prepared};

const CHUNK: u32 = 512;

/// Only commands have a controller digest, an authenticated journal and a
/// durable proof. Standalone Plan callers keep their sibling-file checks.
pub(super) struct Cut<'a, 'r> {
    prepared: &'a Prepared,
    progress: &'a mut Progress<'r>,
    control: &'a PgPool,
}
impl Cut<'_, '_> {
    pub(super) fn verify_digest(&self, hash: &[u8]) -> Result<()> {
        if contract::hex(hash) != self.prepared.hash {
            return Err(Error::Integrity);
        }
        Ok(())
    }
    pub(super) fn journal(&self) -> privacy::Journal<'_> {
        if self.progress.action == Action::Public {
            return privacy::Journal::Public;
        }
        privacy::Journal::Verified(
            self.prepared
                .journal
                .as_deref()
                .map(contract::Journal::content),
        )
    }
    pub(super) fn record(&mut self, report: &Report) {
        self.progress.measure(report)
    }
    pub(super) async fn verify_origins(
        &mut self,
        conn: &mut sqlx::PgConnection,
        dst: &target::Destination,
        report: &Report,
        progress: &mut impl FnMut(&Report) -> bool,
    ) -> Result<()> {
        // Both current and historical references are produced by triggers
        // on the already verified parents. Only the controller needs to read
        // the projection, even when resuming an interrupted batch.
        if self.progress.action == Action::Primary
            && report.mappings.iter().any(|m| {
                matches!(
                    m.target,
                    "app.assistant_memories" | "app.assistant_memory_versions"
                )
            })
        {
            database::verify_memory_refs(self.control, self.progress.req.wid).await?;
        }
        self.progress
            .verify_approvals(conn, dst, report, progress)
            .await?;
        if let Some(frozen) = &self.progress.stock {
            frozen.insert(self, conn, dst, report, progress).await?;
        }
        Ok(())
    }
    pub(super) fn pin_for_seal(&mut self) -> Result<()> {
        self.progress.pin_for_seal(self.prepared)
    }
    pub(super) async fn before_seal(
        &mut self,
        tx: &mut sqlx::PgConnection,
        report: &Report,
    ) -> Result<()> {
        let p = &self.progress;
        if let Some(frozen) = &p.stock {
            let w = p.req.target(p.action);
            sqlx::query("SELECT control.bind_batch($1)")
                .bind(report.batch)
                .execute(&mut *tx)
                .await?;
            sqlx::query("SELECT app.lock_import_proofs($1,$2,$3,$4,$5)")
                .bind(w)
                .bind(report.batch)
                .bind(p.req.cut_id)
                .bind(p.req.cut_epoch)
                .bind(format!("{}:{CHUNK}", p.req.mapping(p.action)?))
                .execute(&mut *tx)
                .await?;
            frozen
                .verify(tx, p.req, p.action, report.batch, false)
                .await?;
        }
        self.progress.verify_sessions(tx).await?;
        self.progress.check_approvals(tx, report.batch).await?;
        self.progress.before_seal(report, self.prepared)
    }
    pub(super) async fn discard_unsealed(&self, importer: &mut sqlx::PgConnection) -> Result<()> {
        if self.progress.saved.is_some() {
            // Drain the session that attempted COMMIT first. If it was lost,
            // another connection may still see a pre-commit snapshot.
            sqlx::query("SELECT 1").execute(importer).await?;
        }
        self.progress.discard_unsealed(self.control).await
    }
}

pub const COMMAND: Command = Command {
    name: "import",
    run: command,
};

#[derive(Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(deny_unknown_fields)]
struct ImportProof {
    cut_id: Uuid,
    cut_epoch: i64,
    wid: Uuid,
    batch: Uuid,
    snapshot: String,
    source_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    prepared_hash: Option<String>,
    tables: u64,
    verified_tables: u64,
    sealed: bool,
    mismatches: u64,
    ciphertext: bool,
    objects: bool,
    projections: bool,
    chains: bool,
}

pub fn command(args: &[OsString]) -> ExitCode {
    let run = || -> Result<()> {
        let action = Action::parse(args)?;
        let request: Request = contract::decode(std::io::stdin().lock())?;
        request.validate(action)?;
        let registry = Registry::production()?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let result = runtime.block_on(execute(
            action,
            &request,
            &registry,
            &database::Peer,
            |_| true,
        ))?;
        let mut bytes = serde_json::to_vec(&result).map_err(|_| Error::Database)?;
        bytes.push(b'\n');
        let mut output = std::io::stdout().lock();
        output.write_all(&bytes)?;
        output.flush()?;
        Ok(())
    };
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("first-cut import refused ({error})");
            ExitCode::FAILURE
        }
    }
}

// Tests substitute only the local PostgreSQL transport and the stop signal.
// Both roles still go through the installed principal and permission checks.
async fn execute(
    action: Action,
    r: &Request,
    registry: &Registry,
    connect: &impl database::Connector,
    proceed: impl FnMut(&Report) -> bool,
) -> Result<serde_json::Value> {
    // Preflight must refuse an incomplete release before loading any files
    // or contacting the target. A sealed proof replay does not need hooks.
    let preflight_hooks = (action == Action::Preflight)
        .then(|| preparation::require(preparation::RELEASE))
        .transpose()?;
    let inputs = &r.load(action)?;
    let control = connect
        .open(&inputs.cluster, &inputs.cluster.role, r.database_oid)
        .await?;
    let current = database::check(&control, r, action, &inputs.accounts).await?;
    database::independent(&control, registry).await?;
    if let Some(hooks) = preflight_hooks {
        for scope in [Action::Public, Action::Primary] {
            let wid = r.target(scope);
            let dst =
                Destination::open(&control, &inputs.cluster, r.database_oid, wid, connect).await?;
            dst.permissions(wid, registry.scope(scope)?).await?;
        }
        r.configure_feishu(action)?;
        preflight(r, inputs, registry, hooks)?;
        return Ok(serde_json::Value::Bool(true));
    }
    let layout = registry.scope(action)?;
    if let Batch::Sealed(batch, digest) = current {
        let progress = Progress::new(r, action, layout, inputs)?;
        if let Some(frozen) = &progress.stock {
            frozen.replay(&control, r, action, batch).await?;
        }
        return serde_json::to_value(progress.proof(batch, &digest)?).map_err(|_| Error::Integrity);
    }
    let dst = Destination::open(
        &control,
        &inputs.cluster,
        r.database_oid,
        r.target(action),
        connect,
    )
    .await?;
    dst.permissions(r.target(action), layout).await?;
    {
        let db = source::Source::reader(&inputs.paths[0])?;
        registry.check_catalog(&db.0)?;
        inputs.check_feishu(&db.0)?;
        // The preflight backup predates the stopped extraction. Check the
        // actual cut too, before either importer can reserve its first page.
        super::preflight::channels::require_drained(&db.0)?;
    }
    r.configure_feishu(action)?;
    let proof = import(
        &dst,
        action,
        r,
        inputs,
        registry,
        preparation::RELEASE,
        proceed,
    )
    .await?;
    serde_json::to_value(proof).map_err(|_| Error::Integrity)
}

// Preflight precedes the stopped extraction. Check the two projections of
// the restored primary copy and both runtime tables without opening a batch.
fn preflight(r: &Request, inputs: &Inputs, registry: &Registry, hooks: Hooks) -> Result<()> {
    preparation::require(Some(hooks))?;
    let plan = Plan {
        wid: r.wid,
        version: "first-cut-preflight",
        chunk_size: CHUNK,
        secrets: Some(&inputs.secrets),
        seal: false,
    };
    let mut sources = registry.primary.files(&inputs.paths);
    sources[0].tables = &registry.preflight_core;
    for file in sources {
        let mut db = match source::Source::open(file.path, file.tables) {
            Ok(db) => db,
            Err(Error::Unmapped) if file.path == inputs.paths[0] => {
                // A second open is useful only to diagnose a bad inventory.
                registry.check_names(file.path)?;
                return Err(Error::Unmapped);
            }
            Err(e) => return Err(e),
        };
        if file.path == inputs.paths[0] {
            // Use the same read-only transaction as the page scan. There
            // is no device ledger in runtime.db.
            inputs.check_feishu(&db.0)?;
            receipts::report(super::preflight::receipt_summary(&db.0)?);
            super::preflight::channels::require_drained(&db.0)?;
        }
        privacy::check(
            &db.0,
            &file,
            plan.secrets,
            privacy::Journal::Verified(inputs.journal.as_deref().map(contract::Journal::content)),
        )?;
        for m in file.tables {
            if m.omitted() {
                continue;
            }
            let start = Instant::now();
            let (rows, _, _) = db.stats(m)?;
            let mut scanned = 0;
            for page in db.pages(m, &plan) {
                scanned += page?.scanned;
            }
            if rows as u64 != scanned {
                return Err(Error::Integrity);
            }
            eprintln!(
                "preflight table={} rows={rows} elapsed_ms={}",
                m.target,
                start.elapsed().as_millis()
            );
        }
    }
    r.verify_files(Action::Preflight, &inputs.paths, inputs.journal.as_deref())
}

async fn import(
    dst: &Destination,
    action: Action,
    r: &Request,
    inputs: &Inputs,
    registry: &Registry,
    hooks: Option<Hooks>,
    proceed: impl FnMut(&Report) -> bool,
) -> Result<ImportProof> {
    let layout = registry.scope(action)?;
    let wid = r.target(action);
    let state = database::check(&dst.control, r, action, &inputs.accounts).await?;
    let version = r.mapping(action)?;
    let plan = Plan {
        wid,
        version: &version,
        chunk_size: CHUNK,
        secrets: Some(&inputs.secrets),
        seal: true,
    };
    let mut progress = Progress::new(r, action, layout, inputs)?;
    if !matches!(state, Batch::Sealed(..)) {
        let prepared = Prepared::open(r, action, inputs, hooks)?;
        if action == Action::Primary {
            // Both preparers can alter the catalog. Check the final copy
            // before comparing a resumed batch or reserving a new one.
            registry.check_names(&prepared.paths[0])?;
        }
        if matches!(&state,Batch::Loading(_,digest) if *digest!=prepared.hash) {
            return Err(Error::BatchConflict);
        }
        let files = layout.files(&prepared.paths);
        let cut = Cut {
            prepared: &prepared,
            progress: &mut progress,
            control: &dst.control,
        };
        let report = plan
            .run_checked(&dst.importer, &files, 300, Some(cut), proceed)
            .await?;
        if !report.sealed
            || progress.saved != Some(report.batch)
            || matches!(state,Batch::Loading(id,_) if id!=report.batch)
        {
            return Err(Error::Integrity);
        }
    }
    let Batch::Sealed(batch, digest) =
        database::check(&dst.control, r, action, &inputs.accounts).await?
    else {
        return Err(Error::Integrity);
    };
    if let Some(frozen) = &progress.stock {
        frozen.replay(&dst.control, r, action, batch).await?;
    }
    progress.proof(batch, &digest)
}

#[cfg(test)]
mod tests;
