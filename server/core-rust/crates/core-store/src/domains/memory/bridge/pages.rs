use super::*;

/// The baseline D26 Snapshot still lacks owner_user_id. Ship the owner and
/// data together so the caller never needs to infer it from the first page.
pub struct LibrarySnapshot {
    pub owner_user_id: String,
    pub source: Snapshot,
}
pub struct PageVector {
    pub id: String,
    pub model: String,
    pub dims: usize,
    pub digest: String,
    pub bytes: Vec<u8>,
}

pub(super) fn page_visibility(device: bool) -> String {
    let device = if device {
        "AND d.scope='workspace' AND d.id NOT LIKE 'nexagent-%' AND coalesce(d.source_json::jsonb->>'origin','')<>'nexagent-decisions' AND coalesce(d.source_json::jsonb->>'generatedBy','')<>'nexagent-decisions'"
    } else {
        ""
    };
    format!("{DOCUMENT_VISIBLE} {device}
       AND (d.scope='workspace' OR EXISTS(SELECT FROM app.bots b WHERE b.wid=d.wid AND b.id=d.bot_id AND b.owner_user_id=$1 AND b.status='active'))
       AND (d.book_id IS NULL OR EXISTS(SELECT FROM app.kb_books k WHERE k.wid=d.wid AND k.id=d.book_id AND k.status='active'
        AND k.owner_user_id=$1 AND k.workspace_id=d.workspace_id AND d.scope=k.scope AND d.bot_id IS NOT DISTINCT FROM k.bot_id))")
}

impl LibraryBridge {
    pub async fn catalog<M: Send>(&self, tx: &mut PgTx<M>) -> Result<LibrarySnapshot> {
        self.load(tx, false, true, &[]).await
    }

    pub async fn pages<M: Send>(&self, tx: &mut PgTx<M>, ids: &[String]) -> Result<Vec<Document>> {
        if ids.len() > 32 {
            return Err(CoreError::TooLarge);
        }
        if ids.is_empty() {
            return Ok(vec![]);
        }
        Ok(self.load(tx, false, false, ids).await?.source.documents)
    }

    pub async fn page_vectors<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        ids: &[String],
        query: &lib::Vector,
    ) -> Result<Vec<PageVector>> {
        let owner = self.authorize(tx.context())?;
        tx.check_owner(&owner)?;
        let dims = query.values.len();
        if ids.is_empty() {
            return Ok(vec![]);
        }
        if !(1..=8192).contains(&dims) || query.model.is_empty() {
            return Err(CoreError::Invalid);
        }
        if ids.len() > 128 {
            return Err(CoreError::TooLarge);
        }
        let acl = page_visibility(matches!(tx.context().principal(), Principal::Device(_)));
        let sql = format!(
            "SELECT v.ref_id,v.content_hash,v.vector
           FROM app.memory_vectors v JOIN app.memory_documents d ON d.wid=v.wid AND d.id=v.ref_id
           WHERE v.kind='document' AND v.ref_id=ANY($3) AND v.model=$4 AND v.dims=$5 AND {acl}
            AND EXISTS(SELECT FROM app.memory_content c WHERE c.wid=d.wid AND c.document_id=d.id)
           ORDER BY v.ref_id LIMIT 128"
        );
        let rows: Vec<(String, String, Vec<u8>)> = sqlx::query_as(&sql)
            .bind(owner)
            .bind(false)
            .bind(ids)
            .bind(&query.model)
            .bind(dims as i64)
            .fetch_all(tx.connection())
            .await
            .map_err(db_error)?;
        Ok(rows
            .into_iter()
            .map(|(id, digest, bytes)| PageVector {
                id,
                digest,
                bytes,
                model: query.model.clone(),
                dims,
            })
            .collect())
    }

    /// The returned (id,version) pairs, in byte order, are the live
    /// approval target. Never substitute a list read before the parent lock.
    pub async fn lock_delete_target(
        &self,
        tx: &mut PgWrite,
        id: &str,
        whole_book: bool,
    ) -> Result<Vec<(String, i64)>> {
        tx.lock_workflow().await?;
        let owner = self.authorize(tx.context())?;
        tx.check_owner(&owner)?;
        let device = matches!(tx.context().principal(), Principal::Device(_));
        let visibility = page_visibility(device);
        if !whole_book {
            let parent = tx.lock_page_books(&owner, id, None).await?;
            let sql = format!(
                "SELECT d.id,d.version FROM app.memory_documents d WHERE d.wid=app.current_wid()
                    AND d.id=$3 AND d.book_id IS NOT DISTINCT FROM $4 AND {visibility} FOR UPDATE OF d"
            );
            let page = sqlx::query_as(&sql)
                .bind(&owner)
                .bind(false)
                .bind(id)
                .bind(parent)
                .fetch_optional(tx.connection())
                .await
                .map_err(db_error)?
                .ok_or_else(stale)?;
            return Ok(vec![page]);
        }
        let _:String=opt!(tx,"SELECT id FROM app.kb_books WHERE wid=app.current_wid() AND id=$1 AND owner_user_id=$2
            AND workspace_id='personal' AND status='active' AND (NOT $3 OR scope='workspace')
            AND id NOT IN (SELECT id FROM app.memory_blocked WHERE kind IN ('kbBooks','matchedKbBooks')) FOR UPDATE",id,&owner,device).ok_or_else(stale)?;
        let mut members = Vec::<(String, i64)>::new();
        let sql = format!(
            r#"SELECT d.id,d.version,coalesce(({visibility}) AND EXISTS(SELECT FROM app.memory_content c WHERE c.wid=d.wid AND c.document_id=d.id),false)
            FROM app.memory_documents d WHERE d.wid=app.current_wid() AND d.book_id=$3 AND d.status='active'
              AND ($4::text IS NULL OR d.id COLLATE "C">$4) ORDER BY d.id COLLATE "C" LIMIT 128 FOR UPDATE OF d"#
        );
        loop {
            let rows: Vec<(String, i64, bool)> = sqlx::query_as(&sql)
                .bind(&owner)
                .bind(false)
                .bind(id)
                .bind(members.last().map(|(key, _)| key.as_str()))
                .fetch_all(tx.connection())
                .await
                .map_err(db_error)?;
            let done = rows.len() < 128;
            for (key, version, visible) in rows {
                if !visible {
                    return Err(stale());
                }
                members.push((key, version));
            }
            if done {
                return Ok(members);
            }
        }
    }
}

impl PgWrite {
    /// Discover the source without locking the child, then lock both ends
    /// of a move in the same order. The caller must recheck the source ID
    /// on its locked page read or conditional mutation.
    pub(in crate::domains::memory) async fn lock_page_books(
        &mut self,
        owner: &str,
        page: &str,
        destination: Option<&str>,
    ) -> Result<Option<String>> {
        let source: Option<String> = val!(
            self,
            "SELECT (SELECT book_id FROM app.memory_documents
          WHERE wid=app.current_wid() AND owner_user_id=$1 AND id=$2 AND status='active')",
            owner,
            page
        );
        if source.is_none() && destination.is_none() {
            return Ok(None);
        }
        let locked: Vec<String> = vals!(
            self,
            r#"SELECT id FROM app.kb_books
          WHERE wid=app.current_wid() AND owner_user_id=$1 AND workspace_id='personal' AND status='active'
            AND (id=$2 OR id=$3) ORDER BY id COLLATE "C" FOR UPDATE"#,
            owner,
            source.as_deref(),
            destination
        );
        if [source.as_deref(), destination]
            .into_iter()
            .flatten()
            .any(|id| !locked.iter().any(|s| s == id))
        {
            return Err(stale());
        }
        Ok(source)
    }
}
