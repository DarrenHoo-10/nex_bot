use super::*;

const INITIAL_CANDIDATE_PAGE: usize = 64;
const MAX_CANDIDATE_PAGE: usize = 512;
pub(super) const MAX_SCAN_PAGES: usize = 32;

fn next_page_size(current: usize) -> usize {
    current
        .saturating_mul(2)
        .clamp(INITIAL_CANDIDATE_PAGE, MAX_CANDIDATE_PAGE)
}

// A scan cursor is NOT a migration watermark. In particular a full migrate
// batch can still be displaced by a single orphan anywhere in the snapshot.
// Persist only sequence numbers (unique within wid) and versions, never ids,
// references, text, permissions or model input.
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Scan {
    scope: String,
    stage: Selection,
    targets: bool,
    after: i64,
    through: i64,
    picks: Vec<(i64, i64)>,
}

impl Scan {
    fn start(state: &State, stage: Selection) -> Result<Self> {
        let mut migration = state.migrations[stage.migration()].clone();
        migration
            .as_object_mut()
            .ok_or(CoreError::Internal)?
            .remove("scan_progress");
        let scope = hash(
            &json!([
                stage,
                migration,
                state.version,
                state.settings["version"],
                state.privacy
            ])
            .to_string(),
        );
        Ok(Self {
            scope,
            stage,
            targets: false,
            after: if stage == Selection::Topics {
                i64::MIN
            } else {
                migration["triaged_rowid"]
                    .as_i64()
                    .ok_or(CoreError::Internal)?
            },
            through: i64::MAX,
            picks: Vec::new(),
        })
    }

    fn classify(&mut self, page: Vec<(i64, i64, bool, bool)>) {
        for (seq, version, verified, pending) in page {
            if !verified && !pending {
                if self.stage == Selection::Migrate {
                    self.stage = Selection::Orphans;
                    self.picks.clear();
                }
                self.picks.push((seq, version));
                if self.picks.len() == self.stage.limit() {
                    break;
                }
            } else if verified
                && self.stage == Selection::Migrate
                && self.picks.len() < self.stage.limit()
            {
                self.picks.push((seq, version));
            }
        }
    }

    fn collect(&mut self, rows: &[Value]) -> Result<()> {
        for row in rows.iter().take(self.stage.limit() - self.picks.len()) {
            self.picks.push((
                row["seq"].as_i64().ok_or(CoreError::Internal)?,
                row["version"].as_i64().ok_or(CoreError::Internal)?,
            ));
        }
        Ok(())
    }

    // The lookahead row belongs to the NEXT page and must not advance after.
    fn page(&mut self, mut rows: Vec<(String, i64)>, size: usize) -> (Vec<String>, bool) {
        let more = rows.len() > size;
        rows.truncate(size);
        if let Some((_, last)) = rows.last() {
            self.after = *last;
        }
        (rows.into_iter().map(|(id, _)| id).collect(), more)
    }

    fn finished(&mut self, more: bool) -> bool {
        if self.stage != Selection::Migrate && self.picks.len() == self.stage.limit() {
            return true;
        }
        if more {
            return false;
        }
        if self.stage == Selection::Topics && !self.targets && !self.picks.is_empty() {
            self.targets = true;
            self.after = i64::MIN;
            return false;
        }
        true
    }

    // Resolve the saved keys afresh, including grants, hidden rows, review
    // barriers and current ref hashes. A changed pick invalidates the whole
    // prefix, not just that slot (it may now be an orphan).
    pub(super) async fn resolve<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        owner: &str,
        bot: &str,
    ) -> Result<Option<Vec<Value>>> {
        if self.picks.is_empty() {
            return Ok(Some(vec![]));
        }
        if self.picks.len() > self.stage.limit() {
            return Ok(None);
        }
        let seqs: Vec<_> = self.picks.iter().map(|p| p.0).collect();
        let ids: Vec<String> = vals!(tx, "SELECT id FROM app.assistant_memories
            WHERE wid=app.current_wid() AND bot_id=$1 AND legacy_seq=ANY($2::bigint[]) AND status='active'", bot, &seqs);
        let rows = tx.selection(owner, bot, self.stage, &ids).await?;
        let matches = rows.len() == self.picks.len()
            && rows
                .iter()
                .zip(&self.picks)
                .all(|(row, (seq, version))| row["seq"] == *seq && row["version"] == *version);
        Ok(matches.then_some(rows))
    }

    pub(super) fn migration(&self) -> &'static str {
        self.stage.migration()
    }
}

impl<M: Send> PgTx<M> {
    async fn candidate_page(
        &mut self,
        bot: &str,
        scan: &mut Scan,
        migration: &Value,
        size: usize,
    ) -> Result<(Vec<String>, bool)> {
        // Apply coverage, topic metadata and ref checks only to this bounded
        // range, even if an entire index prefix turns out to be ineligible.
        let predicate = match scan.stage {
            Selection::Classes => "m.asserted_by IS NULL AND m.kind IN ('fact','experience')",
            Selection::Topics if scan.targets => "m.kind='topic'",
            _ => "m.kind IN ('fact','experience','observation')",
        };
        let upper = if scan.targets || migration["state"] == "done" {
            scan.through
        } else {
            migration["snapshot_rowid"]
                .as_i64()
                .ok_or(CoreError::Internal)?
        };
        let sql = format!(
            "SELECT m.id,m.legacy_seq FROM app.assistant_memories m
            WHERE m.wid=app.current_wid() AND m.bot_id=$1 AND m.status='active'
            AND {predicate} AND m.legacy_seq>$2 AND m.legacy_seq<=$3
            ORDER BY m.legacy_seq LIMIT $4"
        );
        let rows = sqlx::query_as(&sql)
            .bind(bot)
            .bind(scan.after)
            .bind(upper)
            .bind((size + 1) as i64)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        Ok(scan.page(rows, size))
    }

    pub(super) async fn scan_action(
        &mut self,
        owner: &str,
        bot: &str,
        state: &State,
        stage: Selection,
        pages: usize,
    ) -> Result<Action> {
        let migration = &state.migrations[stage.migration()];
        let mut scan = Scan::start(state, stage)?;
        if let Some(saved) = migration
            .get("scan_progress")
            .and_then(|v| serde_json::from_value::<Scan>(v.clone()).ok())
            && saved.scope == scan.scope
            && (saved.stage == stage
                || (stage == Selection::Migrate && saved.stage == Selection::Orphans))
            && (!saved.targets || (stage == Selection::Topics && !saved.picks.is_empty()))
            && (saved.stage != Selection::Orphans || !saved.picks.is_empty())
            && (saved.stage == Selection::Migrate || saved.picks.len() < saved.stage.limit())
            && saved.after >= scan.after
            && saved.after <= saved.through
            && saved.resolve(self, owner, bot).await?.is_some()
        {
            scan = saved;
        }

        let mut size = INITIAL_CANDIDATE_PAGE;
        for _ in 0..pages {
            let (ids, more) = self.candidate_page(bot, &mut scan, migration, size).await?;
            if !ids.is_empty() {
                match scan.stage {
                    Selection::Migrate | Selection::Orphans => {
                        scan.classify(self.classify_page(owner, bot, &ids).await?);
                    }
                    Selection::Classes => {
                        scan.collect(&self.verify_classes(owner, bot, &ids, true).await?)?
                    }
                    Selection::Topics => {
                        scan.collect(&self.verify_topics(owner, bot, &ids, true).await?)?
                    }
                }
            }
            if scan.finished(more) {
                if !scan.picks.is_empty() {
                    let rows = scan
                        .resolve(self, owner, bot)
                        .await?
                        .ok_or(CoreError::Conflict)?;
                    return Ok(Action::Select(scan.stage, rows));
                }
                return Ok(match scan.stage {
                    Selection::Migrate => Action::Triaged,
                    Selection::Orphans => return Err(CoreError::Conflict),
                    Selection::Classes => Action::Complete("classes-v1"),
                    Selection::Topics if migration["state"] == "running" => {
                        Action::Complete("topics-v1")
                    }
                    Selection::Topics => self
                        .episode_page(owner, bot)
                        .await?
                        .map_or(Action::Idle, Action::Episode),
                });
            }
            size = if more {
                next_page_size(size)
            } else {
                INITIAL_CANDIDATE_PAGE
            };
        }
        // Freeze live fact / target scans too. Appends cannot keep moving the
        // finish line; they will be considered on the next complete pass.
        if stage == Selection::Topics && scan.through == i64::MAX {
            scan.through = val!(
                self,
                "SELECT coalesce(greatest(
                    (SELECT legacy_seq FROM app.assistant_memories WHERE wid=app.current_wid()
                       AND bot_id=$1 AND status='active' AND kind IN ('fact','experience','observation')
                       ORDER BY legacy_seq DESC LIMIT 1),
                    (SELECT legacy_seq FROM app.assistant_memories WHERE wid=app.current_wid()
                       AND bot_id=$1 AND status='active' AND kind='topic'
                       ORDER BY legacy_seq DESC LIMIT 1)),0)",
                bot
            );
        }
        Ok(Action::Checkpoint(scan))
    }
}

#[cfg(all(test, feature = "test-support"))]
mod pg_tests;
#[cfg(test)]
mod tests;
