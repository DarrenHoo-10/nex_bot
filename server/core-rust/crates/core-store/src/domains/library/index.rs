use super::*;
use core_domain::legacy_digest::hash;
use uuid::Uuid;

#[derive(Clone)]
pub struct Ticket {
    pub kind: String,
    pub id: String,
    pub token: Uuid,
    pub step: i64,
}
pub struct IndexView {
    pub version: i64,
    pub lines: Vec<work::Line>,
    pub document: Option<(Book, Page)>,
}
impl IndexView {
    pub(super) fn document(book: Book, page: Page, policy: &dyn Policy) -> Self {
        let aliases = page
            .matter
            .as_ref()
            .map_or(&[][..], |m| array(&m["aliases"]));
        let lines = work::lines(
            &page.title,
            &page.summary,
            aliases,
            Some(&page.content),
            policy,
        );
        Self {
            version: page.version,
            lines,
            document: Some((book, page)),
        }
    }
}
pub struct StoredVector {
    pub id: String,
    pub chunk: i64,
    pub line: i64,
    pub digest: String,
    pub bytes: Vec<u8>,
}
impl<M: Send> PgTx<M> {
    pub(super) async fn library_note_view(
        &mut self,
        reader: &dyn Sources<Self>,
        id: &str,
    ) -> Result<Option<IndexView>> {
        let Some(n) = reader.note_index_input(self, id).await? else {
            return Ok(None);
        };
        if n.id != id || n.first_line.contains(['\r', '\n']) {
            return Err(CoreError::Invalid);
        }
        if n.sensitivity != "normal" {
            return Ok(None);
        }
        let aliases = n.aliases.into_iter().map(Value::String).collect::<Vec<_>>();
        let lines = work::lines(&n.title, &n.first_line, &aliases, None, reader);
        Ok(Some(IndexView {
            version: n.version,
            lines,
            document: None,
        }))
    }
    pub async fn library_current(&mut self, t: &Ticket, at: i64) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.library_work WHERE wid=$1 AND kind=$2 AND ref=$3 AND ticket=$4 AND step=$5 AND (due_at<=$6 OR due_at=9223372036854775807))")
            .bind(self.context().wid()).bind(&t.kind).bind(&t.id).bind(t.token).bind(t.step).bind(at).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub async fn library_due(&mut self, now: i64) -> Result<Vec<Ticket>> {
        // Old installations parked requests at i64::MAX. Recover them
        // alongside normal work using the existing due index.
        let rows = sqlx::query_as::<_, (String, String, Uuid, i64)>(
            "(SELECT kind,ref,ticket,step FROM app.library_work WHERE wid=$1
                AND due_at=9223372036854775807 ORDER BY kind,ref LIMIT 8)
             UNION ALL
             (SELECT kind,ref,ticket,step FROM app.library_work WHERE wid=$1
                AND due_at<=$2 AND due_at<9223372036854775807 ORDER BY due_at,kind,ref LIMIT 16)
             LIMIT 16",
        )
        .bind(self.context().wid())
        .bind(now)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        Ok(rows
            .into_iter()
            .map(|(kind, id, token, step)| Ticket {
                kind,
                id,
                token,
                step,
            })
            .collect())
    }
    pub async fn library_vectors(
        &mut self,
        allowed: &[String],
        query: &Vector,
    ) -> Result<Vec<StoredVector>> {
        let mut out = vec![];
        let wid = self.context().wid();
        for ids in allowed.chunks(128) {
            let mut pos = None::<(String, i64, i64)>;
            loop {
                let rows=sqlx::query_as::<_,(String,i64,i64,String,Vec<u8>)>("SELECT * FROM (
                    SELECT document_id,chunk_index,line_index,line_hash,vector FROM app.document_chunk_vectors WHERE wid=$1 AND document_id=ANY($2) AND model=$3 AND dims=$4
                    UNION ALL SELECT document_id,-1,piece,content_hash,vector FROM app.matter_vectors WHERE wid=$1 AND document_id=ANY($2) AND model=$3 AND dims=$4
                    ) s WHERE ($5::text IS NULL OR (document_id,chunk_index,line_index)>($5,$6,$7)) ORDER BY document_id,chunk_index,line_index LIMIT 512")
                    .bind(wid).bind(ids).bind(&query.model).bind(query.values.len() as i64).bind(pos.as_ref().map(|p|&p.0)).bind(pos.as_ref().map(|p|p.1)).bind(pos.as_ref().map(|p|p.2)).fetch_all(self.connection()).await.map_err(db_error)?;
                let done = rows.len() < 512;
                for (id, chunk, line, digest, bytes) in rows {
                    pos = Some((id.clone(), chunk, line));
                    out.push(StoredVector {
                        id,
                        chunk,
                        line,
                        digest,
                        bytes,
                    })
                }
                if done {
                    break;
                }
            }
        }
        Ok(out)
    }
}
impl PgWrite {
    pub async fn library_current_locked(&mut self, t: &Ticket) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.library_work WHERE wid=$1 AND kind=$2 AND ref=$3 AND ticket=$4 AND step=$5 FOR UPDATE)")
            .bind(self.context().wid()).bind(&t.kind).bind(&t.id).bind(t.token).bind(t.step).fetch_one(self.connection()).await.map_err(db_error)
    }
    /// Retire a locked set in a constant number of statements. Each
    /// source may have no chunks, no catalog or an old chapter ID.
    pub async fn library_forget_pages(&mut self, ids: &[&str]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        self.lock_workflow().await?;
        let w = self.context().wid();
        // D27 can call this after the source triggers. Do not destroy
        // the metadata that those triggers just preserved for undo.
        let permanent: Vec<String> = sqlx::query_scalar(
            "SELECT unnest($2::text[]) EXCEPT SELECT unnest(app.library_retained_documents($1,$2))",
        )
        .bind(w)
        .bind(ids)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        if !permanent.is_empty() {
            for sql in [
                "DELETE FROM app.library_reading r USING unnest($2::text[]) k
             WHERE r.wid=$1 AND r.source_ref='document:'||k",
                r#"DELETE FROM app.library_reading r WHERE r.wid=$1 AND r.chapter_id IN (
                SELECT c->>'id' FROM app.library_page_catalog p JOIN unnest($2::text[]) k ON p.document_id=k,
                    LATERAL jsonb_array_elements(p.meta->'chapters') c WHERE p.wid=$1
                UNION ALL SELECT 'document:'||k FROM unnest($2::text[]) k
                UNION ALL SELECT left(encode(sha256(convert_to(
                  '["wiki-page",'||to_json(p.book_id)::text||','||to_json(p.document_id)::text||']','UTF8')),'hex'),32)
                  FROM app.library_page_catalog p JOIN unnest($2::text[]) k ON p.document_id=k WHERE p.wid=$1
             )"#,
                "DELETE FROM app.matter_pages WHERE wid=$1 AND document_id=ANY($2)",
            ] {
                sqlx::query(sql)
                    .bind(w)
                    .bind(&permanent)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
            }
        }
        for sql in [
            "DELETE FROM app.kb_links WHERE wid=$1 AND (from_document_id=ANY($2) OR to_document_id=ANY($2))",
            "DELETE FROM app.library_work WHERE wid=$1 AND kind IN ('document','backfill') AND ref=ANY($2)",
        ] {
            sqlx::query(sql)
                .bind(w)
                .bind(ids)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
        }
        self.drop_library_projections(ids).await
    }
    async fn drop_library_projections(&mut self, ids: &[&str]) -> Result<()> {
        for sql in [
            "DELETE FROM app.library_drafts d USING app.library_inputs i,unnest($2::text[]) k WHERE d.wid=$1 AND i.wid=$1 AND d.chapter_id=i.chapter_id AND i.source='document:'||k",
            "DELETE FROM app.library_command_results r USING app.library_command_refs x WHERE r.wid=$1 AND x.wid=$1 AND r.receipt=x.receipt AND x.document_id=ANY($2)",
            "DELETE FROM app.library_page_catalog WHERE wid=$1 AND document_id=ANY($2)",
            "DELETE FROM app.document_chunks WHERE wid=$1 AND document_id=ANY($2)",
            "DELETE FROM app.matter_vectors WHERE wid=$1 AND document_id=ANY($2)",
        ] {
            sqlx::query(sql)
                .bind(self.context().wid())
                .bind(ids)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
        }
        Ok(())
    }
    /// D27 can call this even before its migration has attached source triggers.
    pub async fn library_invalidate(&mut self, id: &str, deleted: bool) -> Result<()> {
        if deleted {
            return self.library_forget_pages(&[id]).await;
        }
        let wid = self.context().wid();
        sqlx::query("DELETE FROM app.library_work WHERE wid=$1 AND kind='backfill' AND ref=$2")
            .bind(wid)
            .bind(id)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        self.drop_library_projections(&[id]).await?;
        sqlx::query("INSERT INTO app.library_work(wid,kind,ref) VALUES($1,'document',$2) ON CONFLICT(wid,kind,ref) DO UPDATE SET ticket=excluded.ticket,due_at=0,failures=0").bind(wid).bind(id).execute(self.connection()).await.map_err(db_error)?;
        self.notify_on_commit("library.index");
        Ok(())
    }
    pub async fn library_chunks(&mut self, page: &Page) -> Result<()> {
        self.update_chunks(page).await.map(|_| ())
    }
    pub(super) async fn update_chunks(&mut self, page: &Page) -> Result<(i64, i64)> {
        let mut written = 0;
        let wid = self.context().wid();
        let data=chunks::chunks(&page.content).into_iter().enumerate().map(|(i,c)|json!({"i":i,"h":c.heading,"s":c.start,"e":c.end,"body":c.content,"digest":c.digest})).collect::<Vec<_>>();
        for batch in data.chunks(256) {
            written+=sqlx::query("INSERT INTO app.document_chunks(wid,document_id,chunk_index,heading_path,start_line,end_line,content,content_hash,updated_at)
             SELECT $1,$2,i,h,s,e,body,digest,$3 FROM jsonb_to_recordset($4::jsonb) AS c(i bigint,h text,s bigint,e bigint,body text,digest text)
             ON CONFLICT(wid,document_id,chunk_index) DO UPDATE SET heading_path=excluded.heading_path,start_line=excluded.start_line,end_line=excluded.end_line,content=excluded.content,content_hash=excluded.content_hash,updated_at=excluded.updated_at
             WHERE (document_chunks.heading_path,document_chunks.start_line,document_chunks.end_line,document_chunks.content,document_chunks.content_hash)
                IS DISTINCT FROM (excluded.heading_path,excluded.start_line,excluded.end_line,excluded.content,excluded.content_hash)")
             .bind(wid).bind(&page.id).bind(page.updated_at).bind(json!(batch)).execute(self.connection()).await.map_err(db_error)?.rows_affected() as i64;
        }
        let deleted=sqlx::query(
            "DELETE FROM app.document_chunks WHERE wid=$1 AND document_id=$2 AND (chunk_index<0 OR chunk_index >= $3)",
        )
        .bind(wid)
        .bind(&page.id)
        .bind(data.len() as i64)
        .execute(self.connection())
        .await
        .map_err(db_error)?.rows_affected() as i64;
        Ok((written, deleted))
    }
    pub async fn library_finish_index(
        &mut self,
        t: &Ticket,
        page: Option<&Page>,
        lines: &[work::Line],
        vectors: &[Vector],
        now: i64,
    ) -> Result<bool> {
        let wid = self.context().wid();
        let n = sqlx::query(
            "DELETE FROM app.library_work WHERE wid=$1 AND kind=$2 AND ref=$3 AND ticket=$4
               AND step=$5",
        )
        .bind(wid)
        .bind(&t.kind)
        .bind(&t.id)
        .bind(t.token)
        .bind(t.step)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if n == 0 {
            return Ok(false);
        }
        if let Some(p) = page {
            if p.id != t.id {
                return Err(CoreError::Invalid);
            }
            self.library_chunks(p).await?
        }
        self.library_write_vectors(t, lines, vectors, now).await?;
        Ok(true)
    }
    pub(super) async fn library_write_vectors(
        &mut self,
        t: &Ticket,
        lines: &[work::Line],
        vectors: &[Vector],
        now: i64,
    ) -> Result<()> {
        let wid = self.context().wid();
        if vectors.len() != lines.len() {
            return Err(CoreError::Invalid);
        }
        for (line, v) in lines.iter().zip(vectors) {
            if !v.valid() {
                return Err(CoreError::Invalid);
            }
            let bytes = v
                .values
                .iter()
                .flat_map(|n| n.to_le_bytes())
                .collect::<Vec<_>>();
            let q=if line.chunk<0{
                sqlx::query("INSERT INTO app.matter_vectors(wid,document_id,piece,model,dims,vector,content_hash) VALUES($1,$2,$3,$4,$5,$6,$7)
                 ON CONFLICT(wid,document_id,piece,model) DO UPDATE SET dims=$5,vector=$6,content_hash=$7")
            }else{
                sqlx::query("INSERT INTO app.document_chunk_vectors(wid,document_id,line_index,model,dims,vector,line_hash,chunk_index,updated_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)
                 ON CONFLICT(wid,document_id,chunk_index,line_index,model) DO UPDATE SET dims=$5,vector=$6,line_hash=$7,updated_at=$9")
            }.bind(wid).bind(&t.id).bind(line.line).bind(&v.model).bind(v.values.len() as i64).bind(bytes).bind(hash(&line.text));
            let q = if line.chunk < 0 {
                q
            } else {
                q.bind(line.chunk).bind(now)
            };
            q.execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(())
    }
    pub async fn library_retry(&mut self, t: &Ticket, now: i64) -> Result<()> {
        self.lock_workflow().await?;
        sqlx::query("UPDATE app.library_work SET step=step+1,failures=failures+1,due_at=$5+least(3600000,1000*(1::bigint<<least(12,failures)::int)) WHERE wid=$1 AND kind=$2 AND ref=$3 AND ticket=$4 AND step=$6").bind(self.context().wid()).bind(&t.kind).bind(&t.id).bind(t.token).bind(now).bind(t.step).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}
impl<M: Send> PgTx<M> {
    pub async fn library_ticket(&mut self, id: &str) -> Result<Option<Ticket>> {
        Ok(sqlx::query_as(
            "SELECT ticket,step FROM app.library_work WHERE wid=$1 AND ref=$2 AND kind='document'",
        )
        .bind(self.context().wid())
        .bind(id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .map(|(token, step)| Ticket {
            step,
            kind: "document".into(),
            id: id.into(),
            token,
        }))
    }
}

impl<M: Send> PgTx<M> {
    pub async fn library_needs_scan(&mut self) -> Result<bool> {
        sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.library_index_audit WHERE wid=$1)")
            .bind(self.context().wid())
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }

    pub async fn library_missing_lines(
        &mut self,
        id: &str,
        lines: &mut Vec<work::Line>,
    ) -> Result<()> {
        // Backfill may encounter several models at one position. An older
        // model must not hide a matching line committed before a restart.
        let mut after = (-1i64, -1i64, String::new());
        let mut existing = std::collections::HashSet::new();
        loop {
            let rows = sqlx::query_as::<_, (i64, i64, String)>(
                "SELECT DISTINCT chunk_index,line_index,line_hash
                 FROM (
                    SELECT chunk_index,line_index,line_hash FROM app.document_chunk_vectors
                    WHERE wid=$1 AND document_id=$2
                    UNION ALL SELECT -1,piece,content_hash FROM app.matter_vectors
                    WHERE wid=$1 AND document_id=$2
                 ) v WHERE (chunk_index,line_index,line_hash)>($3,$4,$5)
                 ORDER BY chunk_index,line_index,line_hash LIMIT 256",
            )
            .bind(self.context().wid())
            .bind(id)
            .bind(after.0)
            .bind(after.1)
            .bind(&after.2)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            let done = rows.len() < 256;
            for (c, l, h) in rows {
                after = (c, l, h.clone());
                existing.insert((c, l, h));
            }
            if done {
                break;
            }
        }
        lines.retain(|l| !existing.contains(&(l.chunk, l.line, hash(&l.text))));
        Ok(())
    }
}
