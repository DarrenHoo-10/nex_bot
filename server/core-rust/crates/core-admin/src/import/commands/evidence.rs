//! A local verification record is durable before Plan can commit its seal.
//! The record cannot authorize activation: a matching PostgreSQL seal is
//! also required. A failed or interrupted loading batch is always rechecked.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::hmac;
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
    #[serde(
        default,
        deserialize_with = "optional_string",
        skip_serializing_if = "Option::is_none"
    )]
    prepared_hash: Option<String>,
    // Local only. Sign the typed record with this field omitted, including
    // the batch, both digests, cut, scope, mapping version and all counters.
    #[serde(
        default,
        deserialize_with = "optional_string",
        skip_serializing_if = "Option::is_none"
    )]
    primary_tag: Option<String>,
    #[serde(
        default,
        deserialize_with = "optional_string",
        skip_serializing_if = "Option::is_none"
    )]
    public_tag: Option<String>,
    batch: Uuid,
    targets: u64,
    checked: u64,
    rebuilt_sessions: bool,
    tables: Vec<Stats>,
}

// Omission has meaning on a public proof. An explicit null is not omission.
fn optional_string<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

pub(super) struct Progress<'a> {
    pub(super) req: &'a Request,
    pub(super) inputs: &'a Inputs,
    pub(super) stock: Option<stock::Frozen>,
    seal_pins: Option<Vec<(PathBuf, source::Pinned)>>,
    pub(super) action: Action,
    layout: &'a Layout,
    mapped: u64,
    count: u64,
    scanned: Vec<u64>,
    times: Vec<u64>,
    last: Instant,
    pub saved: Option<Uuid>,
    sessions: Option<[u8; 32]>,
    approvals: Option<approvals::Verified>,
}

impl<'a> Progress<'a> {
    pub fn new(
        req: &'a Request,
        action: Action,
        layout: &'a Layout,
        inputs: &'a Inputs,
    ) -> Result<Self> {
        let mapped = layout.targets()?.len() as u64;
        if mapped == 0 {
            return Err(Error::Mapping);
        }
        let count = layout.all_targets()?.len() as u64;
        let n = layout.core.len() + layout.companion.len();
        Ok(Self {
            mapped,
            req,
            inputs,
            action,
            layout,
            count,
            scanned: vec![0; n],
            times: vec![0; n],
            last: Instant::now(),
            saved: None,
            approvals: None,
            seal_pins: None,
            stock: layout
                .stock_table()
                .map(|_| stock::Frozen::load(req, inputs))
                .transpose()?,
            // Shared by execute(), direct import(), and controller-only replay.
            sessions: (action == Action::Public)
                .then(|| mappings::check_directory(inputs, req.wid))
                .transpose()?,
        })
    }

    /// Primary-only progress tracker for shared multi-workspace PostgreSQL
    /// imports where `edge` is already live and Stock finance rows are
    /// verified absent in both source SQLite and `app.stock_import_origin`.
    pub(super) fn new_shared_primary(
        req: &'a Request,
        layout: &'a Layout,
        inputs: &'a Inputs,
    ) -> Result<Self> {
        let mapped = layout.targets()?.len() as u64;
        if mapped == 0 {
            return Err(Error::Mapping);
        }
        let count = layout.all_targets()?.len() as u64;
        let n = layout.core.len() + layout.companion.len();
        Ok(Self {
            mapped,
            req,
            inputs,
            action: Action::Primary,
            layout,
            count,
            scanned: vec![0; n],
            times: vec![0; n],
            last: Instant::now(),
            saved: None,
            approvals: None,
            seal_pins: None,
            stock: None,
            sessions: None,
        })
    }
    pub(super) async fn verify_approvals(
        &mut self,
        conn: &mut sqlx::PgConnection,
        dst: &target::Destination,
        report: &Report,
        progress: &mut impl FnMut(&Report) -> bool,
    ) -> Result<()> {
        if self.action == Action::Primary && self.layout.approvals() {
            if report.verified_tables != self.mapped
                || self.layout.sessions() && report.sessions.is_none()
            {
                return Err(Error::Integrity);
            }
            self.approvals =
                Some(approvals::schedule(conn, dst, self.req, report, progress).await?);
        }
        Ok(())
    }
    pub(super) async fn check_approvals(
        &self,
        tx: &mut sqlx::PgConnection,
        batch: Uuid,
    ) -> Result<()> {
        if self.action == Action::Primary && self.layout.approvals() {
            sqlx::query("SELECT control.bind_batch($1)")
                .bind(batch)
                .execute(&mut *tx)
                .await?;
            self.approvals
                .as_ref()
                .ok_or(Error::Integrity)?
                .check(tx, batch)
                .await?;
        }
        Ok(())
    }
    pub(super) async fn verify_sessions(&self, tx: &mut sqlx::PgConnection) -> Result<()> {
        if let Some(expected) = self.sessions {
            let old: Vec<_> = self.req.accounts.keys().copied().collect();
            target::verify_frozen_sessions(tx, self.req.edge, self.req.wid, &old, expected).await?;
        }
        Ok(())
    }
    fn receipt_key(&self) -> Result<&hmac::Key> {
        match &self.inputs.receipt_auth {
            Some((scope, key)) if *scope == self.action => Ok(key),
            _ => Err(Error::Key),
        }
    }
    fn path(&self, batch: Uuid) -> PathBuf {
        self.req
            .batch_root
            .join(format!("verified-{}-{batch}.json", self.action.scope()))
    }

    pub fn measure(&mut self, r: &Report) {
        // Progress callbacks follow committed pages. A cyclic FK group
        // commits together, so its member tables share that interval.
        let elapsed = self.last.elapsed().as_micros() as u64;
        self.last = Instant::now();
        for ((scanned, time), m) in self
            .scanned
            .iter_mut()
            .zip(&mut self.times)
            .zip(&r.mappings)
        {
            if *scanned != m.scanned {
                *time += elapsed;
                *scanned = m.scanned;
            }
        }
    }

    // Complete slow hashing before taking the exclusive loading-batch lock.
    // Hold the exact handles through the last identity check before save.
    pub(super) fn pin_for_seal(&mut self, prepared: &Prepared) -> Result<()> {
        let mut paths = self.inputs.paths.to_vec();
        if self.action == Action::Primary {
            paths.extend(prepared.paths.iter().cloned());
            if prepared.journal.is_some() {
                paths.push(self.req.batch_root.join("primary/forget-journal.json"));
            }
        } else {
            paths.push(self.req.batch_root.join("public/inputs.json"));
        }
        paths.push(self.req.batch_root.join("primary/manifest.json"));
        let pins = paths
            .into_iter()
            .map(|p| Ok((p.clone(), source::Pinned::open(&p)?)))
            .collect::<Result<Vec<_>>>()?;
        prepared.verify(self.req)?;
        self.seal_pins = Some(pins);
        Ok(())
    }

    pub fn before_seal(&mut self, r: &Report, prepared: &Prepared) -> Result<()> {
        self.measure(r);
        if self.saved.is_some()
            || r.mappings.len() != self.times.len()
            || r.verified_tables != self.mapped
            || self.layout.sessions() && r.sessions.is_none()
            || r.batch.is_nil()
            || r.tables != r.mappings.len() as u64
        {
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
        let mut record = Verified {
            primary_tag: None,
            public_tag: None,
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
        let bytes = serde_json::to_vec(&record).map_err(|_| Error::Integrity)?;
        let tag = STANDARD.encode(hmac::sign(self.receipt_key()?, &bytes).as_ref());
        match self.action {
            Action::Primary => record.primary_tag = Some(tag),
            Action::Public => record.public_tag = Some(tag),
            Action::Preflight => return Err(Error::Invalid),
        }
        // The importer's final journal validation and hash pass are complete.
        // Publish immediately before finish_batch, never from a page callback.
        if let Some(pins) = self.seal_pins.take() {
            for (path, pin) in pins {
                pin.check(&path)?;
            }
            if self.action == Action::Primary
                && prepared.journal.is_none()
                && self
                    .req
                    .batch_root
                    .join("primary/forget-journal.json")
                    .try_exists()?
            {
                return Err(Error::Integrity);
            }
        } else {
            prepared.verify(self.req)?;
        }
        self.saved = Some(r.batch);
        save(&self.path(r.batch), &record)
    }

    /// Called before releasing the workspace import lock. A lost COMMIT
    /// acknowledgement must never remove the receipt of a sealed batch.
    pub async fn discard_unsealed(&self, control: &PgPool) -> Result<()> {
        let Some(batch) = self.saved else {
            return Ok(());
        };
        let sealed: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM control.import_batch
            WHERE wid=$1 AND batch_id=$2 AND state='sealed')",
        )
        .bind(self.req.target(self.action))
        .bind(batch)
        .fetch_one(control)
        .await?;
        if !sealed {
            let path = self.path(batch);
            match fs::remove_file(&path) {
                Ok(()) => {
                    #[cfg(unix)]
                    fs::File::open(&self.req.batch_root)?.sync_all()?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    pub fn proof(&self, batch: Uuid, digest: &str) -> Result<ImportProof> {
        let mut verified: Verified = contract::json_file(&self.path(batch), None)?;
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
        let encoded = match (
            self.action,
            verified.primary_tag.take(),
            verified.public_tag.take(),
        ) {
            (Action::Public, None, Some(tag)) | (Action::Primary, Some(tag), None) => tag,
            _ => return Err(Error::Integrity),
        };
        let bytes = serde_json::to_vec(&verified).map_err(|_| Error::Integrity)?;
        let tag = STANDARD.decode(encoded).map_err(|_| Error::Integrity)?;
        hmac::verify(self.receipt_key()?, &bytes, &tag).map_err(|_| Error::Key)?;
        if self.action == Action::Primary {
            if self.saved.is_none() {
                // A sealed retry bypasses Plan. Authenticate the original
                // journal again without opening the retired importer.
                let db = source::Source::reader(&self.inputs.paths[0])?;
                privacy::verified_entries(
                    &db.0,
                    Some(&self.inputs.secrets),
                    self.inputs
                        .journal
                        .as_deref()
                        .map(contract::Journal::content),
                )?;
            }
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
