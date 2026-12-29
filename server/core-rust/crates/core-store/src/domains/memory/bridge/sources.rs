use super::*;

// Header reads never take locks. A full write snapshot must lock books
// before pages, unlike the read-only projection.
macro_rules! library_sources {
    ($tx:ty,$snapshot:ident) => {
        impl Sources<$tx> for LibraryBridge {
            fn snapshot<'a>(&'a self, tx: &'a mut $tx) -> Reply<'a, Snapshot> {
                Box::pin(async move { Ok(self.$snapshot(tx).await?.source) })
            }
            fn catalog<'a>(&'a self, tx: &'a mut $tx) -> Reply<'a, Snapshot> {
                Box::pin(async move { Ok(LibraryBridge::catalog(self, tx).await?.source) })
            }
            fn pages<'a>(&'a self, tx: &'a mut $tx, ids: &'a [String]) -> Reply<'a, Vec<Document>> {
                Box::pin(async move { LibraryBridge::pages(self, tx, ids).await })
            }
            fn note_index_input<'a>(
                &'a self,
                tx: &'a mut $tx,
                id: &'a str,
            ) -> Reply<'a, Option<NoteIndexInput>> {
                Box::pin(async move { LibraryBridge::note_index_input(self, tx, id).await })
            }
            fn page_vectors<'a>(
                &'a self,
                tx: &'a mut $tx,
                ids: &'a [String],
                query: &'a lib::Vector,
            ) -> Reply<'a, Vec<PageVector>> {
                Box::pin(async move { LibraryBridge::page_vectors(self, tx, ids, query).await })
            }
            fn lexical_pages<'a>(
                &'a self,
                tx: &'a mut $tx,
                query: &'a str,
                allowed: &'a [String],
            ) -> Reply<'a, Vec<String>> {
                Box::pin(async move { self.ranked_pages(tx, query, allowed).await })
            }
        }
    };
}
library_sources!(PgRead, owned_snapshot);
library_sources!(PgWrite, locked_snapshot);

impl LibraryBridge {
    pub(super) async fn source_ids(
        &self,
        tx: &mut PgWrite,
        after: &str,
        limit: usize,
        notes: bool,
    ) -> Result<Vec<String>> {
        let owner = self.authorize(tx).await?;
        tx.check_owner(&owner)?;
        // This stream authorizes pruning. A device's partial view is not a complete catalog.
        if matches!(
            tx.context().principal(),
            Principal::Device(_) | Principal::ExternalBot(_)
        ) {
            return Err(CoreError::Forbidden);
        }
        let sql = if notes {
            format!(
                r#"SELECT n.id FROM app.workspace_memories n WHERE {} AND n.content<>'' AND n.sensitivity='normal'
            AND n.id COLLATE "C">$3 ORDER BY n.id COLLATE "C" LIMIT $4"#,
                notes::visible_note()
            )
        } else {
            format!(
                r#"SELECT d.id FROM app.memory_documents d JOIN app.memory_content c ON c.wid=d.wid AND c.document_id=d.id
            WHERE {} AND c.content<>'' AND d.id COLLATE "C">$3 ORDER BY d.id COLLATE "C" LIMIT $4"#,
                page_visibility(false)
            )
        };
        Ok(vals!(
            tx,
            &sql,
            &owner,
            false,
            after,
            i64::try_from(limit).map_err(|_| CoreError::TooLarge)?
        ))
    }
    async fn ranked_pages<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        query: &str,
        allowed: &[String],
    ) -> Result<Vec<String>> {
        let owner = self.authorize(tx).await?;
        tx.check_owner(&owner)?;
        if allowed.is_empty() || query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let acl = page_visibility(matches!(
            tx.context().principal(),
            Principal::Device(_) | Principal::ExternalBot(_)
        ));
        let grams = read::posting_keys(Some(query));
        let mut sql = format!(
            "SELECT d.id,d.title,c.content FROM app.memory_documents d
             JOIN app.memory_content c ON c.wid=d.wid AND c.document_id=d.id
             WHERE {acl} AND d.id=ANY($3)"
        );
        if !grams.is_empty() {
            sql.push_str(
                " AND d.id IN (SELECT ref FROM app.memory_posting WHERE wid=app.current_wid()
              AND kind IN ('document','body') AND gram=ANY($4))",
            )
        }
        sql.push_str(" ORDER BY d.legacy_seq");
        let mut q = sqlx::query_as::<_, (String, String, String)>(&sql)
            .bind(owner)
            .bind(false)
            .bind(allowed);
        if !grams.is_empty() {
            q = q.bind(grams)
        }
        let rows = q.fetch_all(tx.connection()).await.map_err(db_error)?;
        let fields = rows
            .iter()
            .map(|(_, t, b)| (t.as_str(), b.as_str()))
            .collect::<Vec<_>>();
        Ok(lexical(query, &fields, 4)
            .into_iter()
            .take(40)
            .map(|(i, _)| rows[i].0.clone())
            .collect())
    }
}
