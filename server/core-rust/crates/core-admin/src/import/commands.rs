//! First-cut commands. The controller is the only writer of the handoff
//! journal. This program never takes a service lease or changes authority.
use super::*;
use serde::{Deserialize, Serialize};
use std::{io::Write, path::PathBuf, time::Instant};

mod contract;
mod database;
pub use database::verify_control_role;
mod evidence;
mod mappings;
mod preparation;
use contract::{Action, Inputs, Request};
use database::{Batch, Destination};
use evidence::Progress;
use mappings::{Layout, Registry};
use preparation::{Hooks, Prepared};

const CHUNK: u32 = 512;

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
        // Refuse preflight before the stop window if a release registered
        // both mappings but omitted their snapshot preparers.
        if action == Action::Preflight {
            preparation::require(preparation::RELEASE)?;
        }
        let inputs = request.load(action)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let result = runtime.block_on(execute(action, &request, &inputs, &registry))?;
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

async fn execute(
    action: Action,
    r: &Request,
    inputs: &Inputs,
    registry: &Registry,
) -> Result<serde_json::Value> {
    let control = database::control(&inputs.cluster).await?;
    let current = database::check(&control, r, action, &inputs.accounts).await?;
    database::independent(&control, registry).await?;
    if action == Action::Preflight {
        for scope in [Action::Public, Action::Primary] {
            let wid = r.target(scope);
            let dst = Destination::open(&control, &inputs.cluster, wid).await?;
            dst.permissions(wid, registry.scope(scope)?).await?;
        }
        preflight(r, inputs, registry)?;
        return Ok(serde_json::Value::Bool(true));
    }
    let layout = registry.scope(action)?;
    if let Batch::Sealed(batch, digest) = current {
        let progress = Progress::new(r, action, layout)?;
        return serde_json::to_value(progress.proof(batch, &digest)?).map_err(|_| Error::Integrity);
    }
    let dst = Destination::open(&control, &inputs.cluster, r.target(action)).await?;
    dst.permissions(r.target(action), layout).await?;
    registry.check_names(&inputs.paths[0])?;
    if action == Action::Public {
        mappings::check_directory(&inputs.paths[1], inputs)?;
    }
    let proof = import(
        &dst,
        action,
        r,
        inputs,
        layout,
        preparation::RELEASE,
        |_| true,
    )
    .await?;
    serde_json::to_value(proof).map_err(|_| Error::Integrity)
}

// Preflight precedes the stopped extraction. Check the two projections of
// the restored primary copy and both runtime tables without opening a batch.
fn preflight(r: &Request, inputs: &Inputs, registry: &Registry) -> Result<()> {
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
        privacy::preflight(&db.0, &file, plan.secrets)?;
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
    r.verify_files(Action::Preflight, &inputs.paths)
}

async fn import(
    dst: &Destination,
    action: Action,
    r: &Request,
    inputs: &Inputs,
    layout: &Layout,
    hooks: Option<Hooks>,
    mut proceed: impl FnMut(&Report) -> bool,
) -> Result<ImportProof> {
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
    let mut progress = Progress::new(r, action, layout)?;
    if !matches!(state, Batch::Sealed(..)) {
        let prepared = Prepared::open(r, action, inputs, hooks)?;
        if matches!(&state,Batch::Loading(_,digest) if *digest!=prepared.hash) {
            return Err(Error::BatchConflict);
        }
        let files = layout.files(&prepared.paths);
        let report = plan
            .run(&dst.importer, &files, |report| {
                proceed(report) && progress.observe(report, &prepared)
            })
            .await;
        if let Some(error) = progress.error.take() {
            return Err(error);
        }
        let report = report?;
        if !report.sealed
            || !progress.saved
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
    progress.proof(batch, &digest)
}

#[cfg(test)]
mod tests;
