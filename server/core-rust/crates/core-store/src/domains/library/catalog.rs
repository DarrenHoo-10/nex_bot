use super::*;
use core_domain::domains::library::shelf::page_index;

impl PgWrite {
    /// D27 also calls this after importing documents, in batches, after
    /// visibility has been resolved. A move must use the destination book.
    pub async fn library_cache_pages(&mut self, book: &Book, pages: &[Page]) -> Result<()> {
        for batch in pages.chunks(128) {
            let data = batch
                .iter()
                .map(|p| json!({"id":p.id,"v":p.version,"m":page_index(book,p)}))
                .collect::<Vec<_>>();
            sqlx::query("INSERT INTO app.library_page_catalog(wid,document_id,book_id,scope,version,meta)
             SELECT $1,id,$2,$3,v,m FROM jsonb_to_recordset($4) AS h(id text,v bigint,m jsonb)
             ON CONFLICT(wid,document_id) DO UPDATE SET book_id=$2,scope=$3,version=excluded.version,meta=excluded.meta")
                .bind(self.context().wid()).bind(&book.id).bind(&book.scope).bind(json!(data))
                .execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(())
    }
    pub async fn library_protected(
        &mut self,
        mem: &dyn MemoryWrite<Self>,
        p: &Page,
    ) -> Result<Page> {
        let mut current = p.clone();
        let version = p
            .matter
            .as_ref()
            .map_or(0, |m| shelf::number(&m["auto_version"]));
        let base = if version > 0 && p.version > version {
            mem.automatic_body(self, &p.id, version).await?
        } else {
            None
        };
        matters::protect(&mut current, base.as_deref())?;
        Ok(current)
    }
}
impl<M: Send> PgTx<M> {
    pub async fn library_catalog(
        &mut self,
        reader: &dyn Sources<Self>,
        cipher: &WorkspaceCipher,
    ) -> Result<Inventory> {
        let input = reader.catalog(self).await?;
        if input.documents.iter().any(|d| !d.page.content.is_empty()) {
            return Err(CoreError::Invalid);
        }
        let mut inv = self.library_inventory(input, cipher).await?;
        let wid = self.context().wid();
        let mut positions = Vec::new();
        for (bi, b) in inv.books.iter().enumerate() {
            for (pi, p) in b.pages.iter().enumerate() {
                if p.catalog.is_none() {
                    positions.push((bi, pi))
                }
            }
        }
        for batch in positions.chunks(256) {
            let ids = batch
                .iter()
                .map(|&(bi, pi)| &inv.books[bi].pages[pi].id)
                .collect::<Vec<_>>();
            let rows = sqlx::query_as::<_, (String, String, String, i64, Value)>(
                "SELECT document_id,book_id,scope,version,meta FROM app.library_page_catalog
                 WHERE wid=$1 AND document_id=ANY($2) LIMIT 256",
            )
            .bind(wid)
            .bind(ids)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            let mut map = rows
                .into_iter()
                .map(|(id, b, s, v, m)| (id, (b, s, v, m)))
                .collect::<HashMap<_, _>>();
            for &(bi, pi) in batch {
                let b = &mut inv.books[bi];
                let p = &mut b.pages[pi];
                // A missing/invalidated projection cannot be filled from the
                // body in a list request. Writers and the index job build it.
                let (book, scope, version, raw) = map.remove(&p.id).ok_or_else(stale)?;
                if book != b.id || scope != b.scope || version != p.version {
                    return Err(stale());
                }
                let index: PageIndex =
                    serde_json::from_value(raw).map_err(|_| CoreError::Internal)?;
                if !b.legacy && index.chapters.len() != 1 {
                    return Err(CoreError::Internal);
                }
                p.catalog = Some(Box::new(index));
            }
        }
        Ok(inv)
    }
    pub async fn library_load_pages(
        &mut self,
        reader: &dyn Sources<Self>,
        book: &mut Book,
        which: std::ops::Range<usize>,
    ) -> Result<()> {
        for start in which.clone().step_by(32) {
            let end = (start + 32).min(which.end);
            let ids = book.pages[start..end]
                .iter()
                .map(|p| p.id.clone())
                .collect::<Vec<_>>();
            let mut docs = reader
                .pages(self, &ids)
                .await?
                .into_iter()
                .map(|d| (d.page.id.clone(), d))
                .collect::<HashMap<_, _>>();
            for i in start..end {
                let p = &book.pages[i];
                let d = docs.remove(&p.id).ok_or_else(stale)?;
                verify(book, p, &d)?;
                book.pages[i].content = d.page.content;
                book.pages[i].catalog = None;
            }
        }
        Ok(())
    }
}
fn verify(b: &Book, p: &Page, d: &Document) -> Result<()> {
    if d.page.version != p.version
        || d.page.access_level != p.access_level
        || d.scope != b.scope
        || d.bot_id != b.bot_id
        || d.book_id.as_deref() != (!b.legacy).then_some(b.id.as_str())
    {
        return Err(stale());
    }
    Ok(())
}
