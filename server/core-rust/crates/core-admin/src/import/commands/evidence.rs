//! A local verification record is durable before Plan can commit its seal.
//! The record cannot authorize activation: a matching PostgreSQL seal is
//! also required. A failed or interrupted loading batch is always rechecked.
use super::*;
use std::{fs, fs::OpenOptions};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stats {
    source: String,
    target: String,
    scanned: u64,
    rows: u64,
    elapsed_us: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Verified {
    cut_id: Uuid,
    cut_epoch: i64,
    wid: Uuid,
    version: String,
    source_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    prepared_hash: Option<String>,
    batch: Uuid,
    targets: u64,
    checked: u64,
    rebuilt_sessions: bool,
    tables: Vec<Stats>,
}

pub(super) struct Progress<'a> {
    req: &'a Request,
    action: Action,
    layout: &'a Layout,
    mapped: u64,
    count: u64,
    scanned: Vec<u64>,
    times: Vec<u64>,
    last: Instant,
    pub error: Option<Error>,
    pub saved: bool,
}

impl<'a> Progress<'a> {
    pub fn new(req: &'a Request, action: Action, layout: &'a Layout) -> Result<Self> {
        let mapped = layout.targets()?.len() as u64;
        if mapped == 0 {
            return Err(Error::Mapping);
        }
        let count = layout.all_targets()?.len() as u64;
        let n = layout.core.len() + layout.companion.len();
        Ok(Self {
            mapped,
            req,
            action,
            layout,
            count,
            scanned: vec![0; n],
            times: vec![0; n],
            last: Instant::now(),
            error: None,
            saved: false,
        })
    }
    fn path(&self, batch: Uuid) -> PathBuf {
        self.req
            .batch_root
            .join(format!("verified-{}-{batch}.json", self.action.scope()))
    }

    pub fn observe(&mut self, r: &Report, prepared: &Prepared) -> bool {
        if let Err(error) = self.track(r, prepared) {
            self.error = Some(error);
            return false;
        }
        true
    }

    fn track(&mut self, r: &Report, prepared: &Prepared) -> Result<()> {
        if r.mappings.len() != self.times.len() {
            return Err(Error::Mapping);
        }
        // Progress callbacks follow committed pages. A cyclic FK group
        // commits together, so its member tables share that interval.
        let elapsed = self.last.elapsed().as_micros() as u64;
        self.last = Instant::now();
        for (index, m) in r.mappings.iter().enumerate() {
            if self.scanned[index] != m.scanned {
                self.times[index] += elapsed;
                self.scanned[index] = m.scanned;
            }
        }
        if self.saved
            || r.verified_tables != self.mapped
            || self.layout.sessions() && r.sessions.is_none()
        {
            return Ok(());
        }
        if r.batch.is_nil() || r.tables != r.mappings.len() as u64 {
            return Err(Error::Integrity);
        }
        let tables = r
            .mappings
            .iter()
            .enumerate()
            .map(|(index, m)| Stats {
                source: m.source.into(),
                target: m.target.into(),
                scanned: m.scanned,
                rows: if m.target.is_empty() {
                    0
                } else {
                    m.scanned - m.filtered
                },
                elapsed_us: self.times[index],
            })
            .collect::<Vec<_>>();
        if tables.iter().map(|t| t.rows).sum::<u64>() != r.checked {
            return Err(Error::Integrity);
        }
        let record = Verified {
            cut_id: self.req.cut_id,
            cut_epoch: self.req.cut_epoch,
            wid: self.req.target(self.action),
            version: self.req.mapping(self.action)?,
            source_hash: self.req.source_hash.clone().ok_or(Error::Invalid)?,
            prepared_hash: (self.action == Action::Primary).then(|| prepared.hash.clone()),
            batch: r.batch,
            // The session callback is delivered only after its independent
            // readback. All nine rebuild targets now count towards the proof.
            targets: self.count,
            checked: r.checked,
            rebuilt_sessions: r.sessions.is_some(),
            tables,
        };
        // Last progress callback before Plan finishes the batch. Re-pin
        // both inputs and journal to the controller's immutable manifest.
        self.req
            .verify_files(self.action, &self.req.paths(self.action))?;
        prepared.verify(self.req)?;
        save(&self.path(r.batch), &record)?;
        self.saved = true;
        Ok(())
    }

    pub fn proof(&self, batch: Uuid, digest: &str) -> Result<ImportProof> {
        let verified: Verified = contract::json_file(&self.path(batch), None)?;
        let r = self.req;
        if verified.cut_id != r.cut_id
            || verified.cut_epoch != r.cut_epoch
            || verified.batch != batch
            || verified.wid != r.target(self.action)
            || verified.version != r.mapping(self.action)?
            || Some(&verified.source_hash) != r.source_hash.as_ref()
            || verified.prepared_hash.as_deref()
                != (self.action == Action::Primary).then_some(digest)
            || (self.action == Action::Public && verified.source_hash != digest)
            || verified.targets != self.count
            || verified.rebuilt_sessions != self.layout.sessions()
            || verified
                .tables
                .iter()
                .map(|t| (t.source.as_str(), t.target.as_str()))
                .ne(self
                    .layout
                    .core
                    .iter()
                    .chain(&self.layout.companion)
                    .map(|m| (m.source, m.target)))
            || verified.tables.iter().any(|t| t.rows > t.scanned)
            || verified
                .tables
                .iter()
                .try_fold(0u64, |n, t| n.checked_add(t.rows))
                != Some(verified.checked)
        {
            return Err(Error::Integrity);
        }
        if self.action == Action::Primary {
            Prepared::discard_interrupted(&r.batch_root)?;
        }
        for table in verified.tables {
            eprintln!(
                "table={} target={} source_rows={} rows={} elapsed_us={}",
                table.source, table.target, table.scanned, table.rows, table.elapsed_us
            );
        }
        // Source projection and readback verify encrypted fields, object
        // descriptors, keys and row digests. Session conversion rejects
        // broken event chains and verifies every rebuilt projection.
        Ok(ImportProof {
            cut_id: r.cut_id,
            cut_epoch: r.cut_epoch,
            wid: verified.wid,
            batch,
            snapshot: r.snapshot.clone().ok_or(Error::Invalid)?,
            source_hash: verified.source_hash,
            prepared_hash: verified.prepared_hash,
            tables: self.count,
            verified_tables: verified.targets,
            sealed: true,
            mismatches: 0,
            ciphertext: true,
            objects: true,
            projections: true,
            chains: true,
        })
    }
}

fn save(path: &Path, verified: &Verified) -> Result<()> {
    let directory = path.parent().ok_or(Error::Source)?;
    let temporary = directory.join(format!(".verify-{}", Uuid::new_v4()));
    let mut opts = OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&temporary)?;
    let result = (|| {
        serde_json::to_writer(&mut file, verified).map_err(|_| Error::Integrity)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)?;
        #[cfg(unix)]
        fs::File::open(directory)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}
