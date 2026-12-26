//! One bounded merge of authorized D27 source IDs and local projections per
//! commit. A model is never called while advancing the cursor.
use super::*;
use core_domain::legacy_digest::hash;
use std::collections::BTreeSet;

const BATCH: usize = 4;

#[derive(Default)]
struct Counts {
    written: i64,
    deleted: i64,
    missing: i64,
    changed: i64,
    extra: i64,
    queued: i64,
}

fn check_ids(ids: &[String], after: &str) -> Result<()> {
    if ids.len() > BATCH
        || ids.first().is_some_and(|k| k.as_str() <= after)
        || ids.windows(2).any(|v| v[0] >= v[1])
    {
        return Err(CoreError::Invalid);
    }
    Ok(())
}

impl PgWrite {
    async fn projection_ids(&mut self, after: &str) -> Result<Vec<String>> {
        // Chunk vectors have a cascading parent. No second scan of the
        // much larger vector table is needed to find orphan documents.
        sqlx::query_scalar(
            r#"
            (SELECT document_id COLLATE "C" FROM app.library_page_catalog
             WHERE wid=$1 AND document_id COLLATE "C">$2 ORDER BY 1 LIMIT $3)
            UNION
            (SELECT DISTINCT document_id COLLATE "C" FROM app.document_chunks
             WHERE wid=$1 AND document_id COLLATE "C">$2 ORDER BY 1 LIMIT $3)
            UNION
            (SELECT DISTINCT document_id COLLATE "C" FROM app.matter_vectors
             WHERE wid=$1 AND document_id COLLATE "C">$2 ORDER BY 1 LIMIT $3)
            ORDER BY 1 LIMIT $3"#,
        )
        .bind(self.context().wid())
        .bind(after)
        .bind(BATCH as i64)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)
    }

    // D27 pages() has already resolved the owner, workspace and visibility.
    // Only the destination book's index flag and matter aliases are needed
    // to reproduce the projection. Avoid a full catalog per group.
    async fn scan_document(
        &mut self,
        mut d: Document,
        policy: &dyn Policy,
    ) -> Result<Option<IndexView>> {
        let wid = self.context().wid();
        let mut book = Book {
            scope: d.scope,
            ..Default::default()
        };
        if let Some(id) = d.book_id {
            let index = sqlx::query_scalar::<_, Option<String>>(
                "SELECT index_document_id FROM app.kb_books WHERE wid=$1 AND id=$2
                   AND status='active' AND scope=$3 AND bot_id IS NOT DISTINCT FROM $4",
            )
            .bind(wid)
            .bind(&id)
            .bind(&book.scope)
            .bind(&d.bot_id)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
            let Some(index) = index else { return Ok(None) };
            book.id = id;
            book.index_document_id = index;
        } else {
            book.id = d.page.id.clone();
            book.legacy = true;
        }
        let aliases: Option<String> = sqlx::query_scalar(
            "SELECT aliases_json FROM app.matter_pages WHERE wid=$1 AND document_id=$2",
        )
        .bind(wid)
        .bind(&d.page.id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        d.page.matter = aliases
            .as_deref()
            .map(parse)
            .transpose()?
            .map(|a| json!({"aliases":a}));
        Ok(Some(IndexView::document(book, d.page, policy)))
    }

    // Work in position/hash space only. A matching vector in any model
    // survives, even when another model at that position has gone stale.
    async fn compare_vectors(
        &mut self,
        id: &str,
        lines: &[work::Line],
        totals: &mut Counts,
    ) -> Result<bool> {
        let expected = lines
            .iter()
            .map(|l| json!({"c":l.chunk,"i":l.line,"h":hash(&l.text)}))
            .collect::<Vec<_>>();
        let (missing,changed,extra,needs_work) = sqlx::query_as::<_,(i64,i64,i64,bool)>(
            "WITH wanted AS (
                SELECT * FROM jsonb_to_recordset($3) AS t(c bigint,i bigint,h text)
             ), present AS (
                SELECT chunk_index AS c,line_index AS i,line_hash AS h
                FROM app.document_chunk_vectors WHERE wid=$1 AND document_id=$2 AND chunk_index>=0
                UNION ALL
                SELECT -1,piece,content_hash FROM app.matter_vectors WHERE wid=$1 AND document_id=$2
             ), dropped_chunks AS (
                DELETE FROM app.document_chunk_vectors v WHERE wid=$1 AND document_id=$2
                AND NOT EXISTS (SELECT FROM wanted WHERE c>=0 AND (c,i,h)=(v.chunk_index,v.line_index,v.line_hash))
                RETURNING chunk_index AS c,line_index AS i
             ), dropped_pieces AS (
                DELETE FROM app.matter_vectors v WHERE wid=$1 AND document_id=$2
                AND NOT EXISTS (SELECT FROM wanted WHERE (c,i,h)=(-1,v.piece,v.content_hash))
                RETURNING -1 AS c,piece AS i
             ), dropped AS (
                SELECT * FROM dropped_chunks UNION ALL SELECT * FROM dropped_pieces
             )
             SELECT
              (SELECT count(*) FROM wanted w WHERE NOT EXISTS (SELECT FROM present p WHERE (p.c,p.i)=(w.c,w.i))),
              count(*) FILTER (WHERE w.h IS NOT NULL),
              count(*) FILTER (WHERE w.h IS NULL),
              EXISTS (SELECT FROM wanted w WHERE NOT EXISTS (SELECT FROM present p WHERE (p.c,p.i,p.h)=(w.c,w.i,w.h)))
             FROM dropped LEFT JOIN wanted w USING(c,i)")
            .bind(self.context().wid()).bind(id).bind(json!(expected))
            .fetch_one(self.connection()).await.map_err(db_error)?;
        totals.missing += missing;
        totals.changed += changed;
        totals.extra += extra;
        Ok(needs_work)
    }

    async fn repair_projection(
        &mut self,
        id: &str,
        view: Option<IndexView>,
        totals: &mut Counts,
    ) -> Result<()> {
        let wid = self.context().wid();
        let lines = view.as_ref().map_or(&[][..], |v| v.lines.as_slice());
        // Compare before removing extra chunks so cascades cannot hide them.
        let missing = self.compare_vectors(id, lines, totals).await?;
        let kind = if let Some((book, page)) = view.and_then(|v| v.document) {
            let (written, deleted) = self.update_chunks(&page).await?;
            totals.written +=
                written + self.cache_pages(&book, std::slice::from_ref(&page)).await?;
            totals.deleted += deleted;
            "backfill"
        } else {
            // Notes own matter pieces only. An absent source owns nothing.
            for sql in [
                "DELETE FROM app.library_page_catalog WHERE wid=$1 AND document_id=$2",
                "DELETE FROM app.document_chunks WHERE wid=$1 AND document_id=$2",
            ] {
                totals.deleted += sqlx::query(sql)
                    .bind(wid)
                    .bind(id)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?
                    .rows_affected() as i64;
            }
            "note"
        };
        if missing {
            // Preserve foreground work and its current backoff.
            totals.queued+=sqlx::query("INSERT INTO app.library_work(wid,kind,ref,due_at)
                SELECT $1,$2,$3,1 WHERE NOT EXISTS (
                    SELECT FROM app.library_work WHERE wid=$1 AND ref=$3 AND kind IN ('document','backfill','note'))
                ON CONFLICT DO NOTHING")
                .bind(wid).bind(kind).bind(id).execute(self.connection()).await.map_err(db_error)?.rows_affected() as i64;
        }
        Ok(())
    }

    pub async fn library_scan_missing(&mut self, mem: &dyn MemoryWrite<Self>) -> Result<()> {
        self.lock_workflow().await?;
        if !self.library_needs_scan().await? {
            return Ok(());
        }
        let wid = self.context().wid();
        let after: String = sqlx::query_scalar(
            "SELECT after_id FROM app.library_vector_scan WHERE wid=$1 AND checked IS NOT NULL FOR UPDATE")
            .bind(wid).fetch_optional(self.connection()).await.map_err(db_error)?.unwrap_or_default();
        let docs = mem.document_ids_after(self, &after, BATCH).await?;
        let notes = mem.note_ids_after(self, &after, BATCH).await?;
        check_ids(&docs, &after)?;
        check_ids(&notes, &after)?;
        // A matter piece key does not distinguish a note from a document.
        // Never choose between two live owners of the same projection.
        if docs.iter().any(|id| notes.contains(id)) {
            return Err(CoreError::Invalid);
        }
        let mut ids = BTreeSet::from_iter(self.projection_ids(&after).await?);
        ids.extend(docs.iter().cloned());
        ids.extend(notes.iter().cloned());
        let ids = ids.into_iter().take(BATCH).collect::<Vec<_>>();
        let page_ids = docs
            .into_iter()
            .filter(|id| ids.contains(id))
            .collect::<Vec<_>>();
        let live = self.live_documents(&page_ids).await?;
        let page_ids = page_ids
            .into_iter()
            .filter(|id| live.contains(id))
            .collect::<Vec<_>>();
        let mut pages = HashMap::new();
        if !page_ids.is_empty() {
            for doc in mem.pages(self, &page_ids).await? {
                let id = doc.page.id.clone();
                if !page_ids.contains(&id) || pages.insert(id, doc).is_some() {
                    return Err(CoreError::Invalid);
                }
            }
        }
        // A live header with no body is inconsistent. Retry from the last
        // cursor rather than treating a partial read as a deletion.
        if pages.len() != page_ids.len() {
            return Err(CoreError::Conflict);
        }
        let mut totals = Counts::default();
        for id in &ids {
            let view = if let Some(doc) = pages.remove(id) {
                self.scan_document(doc, mem).await?
            } else if notes.contains(id) {
                self.library_note_view(mem, id).await?
            } else {
                None
            };
            self.repair_projection(id, view, &mut totals).await?;
        }
        let finished = ids.len() < BATCH;
        let cursor = if finished {
            ""
        } else {
            ids.last().ok_or(CoreError::Invalid)?
        };
        sqlx::query(
            "INSERT INTO app.library_vector_scan AS s(wid,after_id,finished,checked,written,deleted,missing,changed,extra,queued)
             VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
             ON CONFLICT(wid) DO UPDATE SET after_id=$2,finished=$3,checked=coalesce(s.checked,0)+$4,
                written=s.written+$5,deleted=s.deleted+$6,missing=s.missing+$7,changed=s.changed+$8,
                extra=s.extra+$9,queued=s.queued+$10")
            .bind(wid).bind(cursor).bind(finished)
            .bind(ids.len() as i64).bind(totals.written).bind(totals.deleted).bind(totals.missing)
            .bind(totals.changed).bind(totals.extra).bind(totals.queued)
            .execute(self.connection()).await.map_err(db_error)?;
        if finished {
            sqlx::query("INSERT INTO app.library_index_audit(wid,checked,written,deleted,missing,changed,extra,queued)
                SELECT wid,checked,written,deleted,missing,changed,extra,queued FROM app.library_vector_scan WHERE wid=$1")
                .bind(wid).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(())
    }
}
