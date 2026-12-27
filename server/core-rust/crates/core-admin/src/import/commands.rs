//! First-cut commands. The controller is the only writer of the handoff
//! journal. This program never takes a service lease or changes authority.
use super::*;
use serde::{Deserialize, Serialize};
use std::{io::Write, path::PathBuf, time::Instant};

mod contract;
mod database;
mod evidence;
mod mappings;
use contract::{Action, Inputs, Request};
use database::{Batch, Destination};
use evidence::Progress;
use mappings::{Layout, Registry};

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
        let inputs = request.load(action)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let result = runtime.block_on(execute(action, &request, &inputs, &registry))?;
        let mut output = std::io::stdout().lock();
        serde_json::to_writer(&mut output, &result).map_err(|_| Error::Database)?;
        output.write_all(b"\n")?;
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
    if let Batch::Sealed(batch) = current {
        // A sealed replay needs only control-plane verification and statistics.
        let progress = Progress::new(r, action, layout, layout.targets()?.len() as u64);
        let proof = progress.proof(batch)?;
        Destination::analyze(&control, layout).await?;
        return serde_json::to_value(proof).map_err(|_| Error::Integrity);
    }
    let dst = Destination::open(&control, &inputs.cluster, r.target(action)).await?;
    dst.permissions(r.target(action), layout).await?;
    registry.check_names(&inputs.paths[0])?;
    if action == Action::Public {
        mappings::check_directory(&inputs.paths[1], inputs)?;
    }
    let proof = import(&dst, action, r, inputs, layout, |_| true).await?;
    serde_json::to_value(proof).map_err(|_| Error::Integrity)
}

// Preflight precedes the stopped extraction. Check the two projections of
// the restored primary copy and both runtime tables without opening a batch.
fn preflight(r: &Request, inputs: &Inputs, registry: &Registry) -> Result<()> {
    registry.check_names(&inputs.paths[0])?;
    let plan = Plan {
        wid: r.wid,
        version: "first-cut-preflight",
        chunk_size: CHUNK,
        secrets: Some(&inputs.secrets),
        seal: false,
    };
    let mut sources = Vec::from(registry.primary.files(&inputs.paths));
    sources.push(Snapshot {
        path: &inputs.paths[0],
        tables: &registry.public.core,
    });
    for file in sources {
        let mut db = source::Source::open(file.path, file.tables)?;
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
    mut proceed: impl FnMut(&Report) -> bool,
) -> Result<ImportProof> {
    let wid = r.target(action);
    let state = database::check(&dst.control, r, action, &inputs.accounts).await?;
    let version = r.mapping(action)?;
    let files = layout.files(&inputs.paths);
    let plan = Plan {
        wid,
        version: &version,
        chunk_size: CHUNK,
        secrets: Some(&inputs.secrets),
        seal: true,
    };
    let targets = layout.targets()?;
    if targets.is_empty() {
        return Err(Error::Mapping);
    }
    let mut progress = Progress::new(r, action, layout, targets.len() as u64);
    if !matches!(state, Batch::Sealed(_)) {
        let (digest, _) = contract::source_digest(&inputs.paths)?;
        if r.source_hash.as_ref() != Some(&digest) {
            return Err(Error::Integrity);
        }
        let report = plan
            .run(&dst.importer, &files, |report| {
                proceed(report) && progress.observe(report)
            })
            .await;
        if let Some(error) = progress.error.take() {
            return Err(error);
        }
        let report = report?;
        if !report.sealed
            || !progress.saved
            || matches!(state,Batch::Loading(id) if id!=report.batch)
        {
            return Err(Error::Integrity);
        }
    }
    let Batch::Sealed(batch) = database::check(&dst.control, r, action, &inputs.accounts).await?
    else {
        return Err(Error::Integrity);
    };
    let proof = progress.proof(batch)?;
    // On power loss between sealing and ANALYZE, a replay skips all DML
    // but repeats this safe postcondition before returning the same proof.
    Destination::analyze(&dst.control, layout).await?;
    Ok(proof)
}

#[cfg(test)]
mod tests;
