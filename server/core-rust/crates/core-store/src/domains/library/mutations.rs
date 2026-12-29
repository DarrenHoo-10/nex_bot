use super::*;
pub struct Edit<'a> {
    pub op: &'a str,
    pub body: &'a Value,
    pub actor: &'a str,
    pub at: i64,
}
pub struct Mutation {
    pub http: Value,
    pub book: Book,
    pub page: Option<usize>,
}
impl Mutation {
    fn changed(book: Book, i: usize, op: &str, body: &Value) -> Self {
        let page = &book.pages[i];
        let warnings = book.warnings(i);
        let http = match op {
            "create-book" => {
                json!({"ok":true,"bookId":book.id,"slug":book.slug,"warnings":warnings})
            }
            "update-book" => {
                json!({"ok":true,"bookId":body["book"],"documentId":page.id,"version":page.version,"warnings":warnings})
            }
            "create-page" => {
                json!({"ok":true,"bookId":book.id,"documentId":page.id,"chapterId":anchor(json!(["wiki-page",book.id,page.id])),"pageSlug":page.slug,"version":page.version,"warnings":warnings})
            }
            _ => json!({"ok":true,"documentId":page.id,"version":page.version,"warnings":warnings}),
        };
        Self {
            http,
            book,
            page: Some(i),
        }
    }
}
impl PgWrite {
    pub(super) async fn insert_book(&mut self, inv: &Inventory, b: &Book, at: i64) -> Result<()> {
        sqlx::query("INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,bot_id,cover,index_document_id,status,version,created_at,updated_at,project_key)
         VALUES($1,$2,$3,$13,$4,$5,$6,$7,$8,$9,$10,'active',1,$11,$11,$12)")
        .bind(self.context().wid()).bind(&b.id).bind(&inv.source.workspace).bind(&b.slug).bind(&b.title).bind(&b.description).bind(&b.scope).bind(&b.bot_id).bind(&b.cover).bind(&b.index_document_id).bind(at).bind(&b.project_key).bind(&inv.source.owner_user_id).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    /// A D27 broker edit has already changed one document. Only this book
    /// needs the D26 graph rebuilt. D26's own edits call persist_book directly.
    pub(in crate::domains) async fn sync_memory_book(
        &mut self,
        owner: &str,
        id: &str,
        removed: Option<&str>,
        at: i64,
    ) -> Result<()> {
        let data:Value=sqlx::query_scalar("SELECT to_jsonb(b)-'wid' FROM app.kb_books b
           WHERE wid=app.current_wid() AND workspace_id='personal' AND owner_user_id=$1 AND id=$2 AND status='active' FOR UPDATE")
            .bind(owner).bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(stale)?;
        let mut book: Book = serde_json::from_value(data).map_err(|_| CoreError::Internal)?;
        // Select physical members rather than a reader's filtered subset.
        // A temporarily hidden last page must never cause book deletion.
        let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',d.id,'title',d.title,'slug',coalesce(d.page_slug,''),'content',
              CASE WHEN p.meta IS NULL THEN coalesce(c.content,'') ELSE '' END,'index',p.meta)
            FROM app.memory_documents d
            LEFT JOIN app.memory_content c ON c.wid=d.wid AND c.document_id=d.id
            LEFT JOIN app.library_page_catalog p ON p.wid=d.wid AND p.document_id=d.id AND p.book_id=d.book_id AND p.version=d.version AND p.scope=d.scope
            WHERE d.wid=app.current_wid() AND d.owner_user_id=$1 AND d.workspace_id='personal' AND d.book_id=$2 AND d.status='active'
            ORDER BY d.page_order,d.created_at,d.legacy_seq")
            .bind(owner).bind(id).fetch_all(self.connection()).await.map_err(db_error)?;
        for mut row in rows {
            let catalog =
                serde_json::from_value(row["index"].take()).map_err(|_| CoreError::Internal)?;
            let mut page: Page = serde_json::from_value(row).map_err(|_| CoreError::Internal)?;
            page.catalog = catalog;
            book.pages.push(page);
        }
        if removed.is_some()
            && (book.pages.is_empty() || book.index_document_id.as_deref() == removed)
        {
            book.index_document_id = book.pages.first().map(|p| p.id.clone());
        }
        book.version += 1;
        self.persist_book(&book, at).await
    }
    pub(super) async fn persist_book(&mut self, b: &Book, at: i64) -> Result<()> {
        if b.legacy {
            return Ok(());
        }
        let wid = self.context().wid();
        let count=sqlx::query("UPDATE app.kb_books SET title=$3,cover=$4,index_document_id=$5,status=$6,updated_at=$7,version=version+1 WHERE wid=$1 AND id=$2 AND version=$8 AND status='active'")
            .bind(wid).bind(&b.id).bind(&b.title).bind(&b.cover).bind(&b.index_document_id).bind(if b.pages.is_empty(){"deleted"}else{"active"}).bind(at).bind(b.version-1).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if count != 1 {
            return Err(stale());
        }
        self.library_links(b).await
    }
    pub async fn library_links(&mut self, b: &Book) -> Result<()> {
        let wid = self.context().wid();
        // A rename may retarget inbound links from other chapters. Resolve
        // the graph once, but never rewrite or lock unchanged edge rows.
        let links = b
            .graph()
            .links
            .into_iter()
            .map(|e| {
                json!({
                    "src":b.pages[e.from].id,"dst":b.pages[e.to].id,"label":e.label,"kind":e.kind
                })
            })
            .collect::<Vec<_>>();
        sqlx::query("WITH desired AS MATERIALIZED (
            SELECT * FROM jsonb_to_recordset($3) AS l(src text,dst text,label text,kind text)
          ), removed AS (
            DELETE FROM app.kb_links k WHERE k.wid=$1 AND k.book_id=$2
              AND NOT EXISTS(SELECT FROM desired d WHERE
                (k.from_document_id,k.to_document_id,k.kind)=(d.src,d.dst,d.kind))
          )
          INSERT INTO app.kb_links(wid,book_id,from_document_id,to_document_id,link_text,kind)
            SELECT $1,$2,d.src,d.dst,d.label,d.kind FROM desired d WHERE NOT EXISTS(
              SELECT FROM app.kb_links k WHERE k.wid=$1 AND k.book_id=$2
              AND (k.from_document_id,k.to_document_id,k.kind,k.link_text)=(d.src,d.dst,d.kind,d.label))
          ON CONFLICT(wid,from_document_id,to_document_id,kind) DO UPDATE
            SET book_id=excluded.book_id,link_text=excluded.link_text")
            .bind(wid).bind(&b.id).bind(json!(links)).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    async fn promote(
        &mut self,
        inv: &Inventory,
        b: &mut Book,
        memory: &dyn MemoryWrite<Self>,
        actor: &str,
        at: i64,
    ) -> Result<()> {
        let p = &mut b.pages[0];
        if decision(p) {
            return Err(error(
                400,
                "自动生成的项目决定文档为系统聚合视图，不支持升级或添加子页面",
            ));
        }
        b.slug = allocate(&inv.books, &b.title, "")?;
        b.id = uid();
        b.version = 1;
        b.legacy = false;
        b.index_document_id = Some(p.id.clone());
        p.slug = "index".into();
        let created = p.created_at;
        self.insert_book(inv, b, created).await?;
        let p = &mut b.pages[0];
        memory
            .change(
                self,
                Change::Move {
                    page: p,
                    source_book: None,
                    book_id: &b.id,
                    slug: "index",
                    order: 0,
                },
                actor,
                at,
            )
            .await?;
        p.version = p.version.checked_add(1).ok_or_else(stale)?;
        p.updated_at = at;
        let id = format!("document:{}", p.id);
        let boundary = if b.scope == "bot" {
            format!("bot:{}", b.bot_id.as_deref().unwrap_or_default())
        } else {
            "workspace".into()
        };
        let old = anchor(json!(["book", boundary, id]));
        let seen = parts(&id, &p.title, &p.content)
            .iter()
            .all(|(key, _, body)| {
                inv.readings.get(key).is_some_and(|r| {
                    r["seen_revision"] == revision(key, &b.scope, &blocks(body, &[]))
                })
            });
        let chapter = anchor(json!(["wiki-page", b.id, p.id]));
        let blocks = blocks(&p.content, &[]);
        let rev = revision(&chapter, &b.scope, &blocks);
        let ids = identify(&chapter, blocks)
            .into_iter()
            .map(|b| b["id"].clone())
            .collect::<Vec<_>>();
        sqlx::query("WITH old AS (DELETE FROM app.library_reading WHERE wid=$1 AND book_id=$2 RETURNING saved,opened_at)
         INSERT INTO app.library_reading(wid,chapter_id,book_id,saved,seen_revision,seen_blocks,position_block,position_offset,opened_at,source_ref)
         SELECT $1,$3,$4,bool_or(saved),$5,$6,CASE WHEN max(opened_at) IS NOT NULL THEN $7 END,CASE WHEN max(opened_at) IS NOT NULL AND $7::text IS NOT NULL THEN 0 END,max(opened_at),$8 FROM old HAVING count(*)>0")
            .bind(self.context().wid()).bind(old).bind(chapter).bind(&b.id).bind(seen.then_some(rev)).bind(seen.then(||json!(ids).to_string())).bind(ids.first().and_then(Value::as_str)).bind(id).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn library_edit(
        &mut self,
        inv: &Inventory,
        memory: &dyn MemoryWrite<Self>,
        edit: Edit<'_>,
    ) -> Result<Mutation> {
        let Edit {
            op,
            body,
            actor,
            at,
        } = edit;
        let cli = actor.starts_with("cli-session:");
        if op == "create-book" {
            let b = create_book(&inv.books, body, actor, at, memory)?;
            self.insert_book(inv, &b, at).await?;
            self.put_page(&b, 0, memory, actor, at).await?;
            return Ok(Mutation::changed(b, 0, op, body));
        }
        let key = text(&body["book"], 200)?;
        let kind = if op == "update-book" {
            "book"
        } else {
            string(&body["targetKind"])
        };
        let mut b = match find_book(&inv.books, key, kind)? {
            Some(b) => b.clone(),
            None if cli && op == "create-page" => {
                if memory.looks_secret(key) {
                    return Err(CoreError::Invalid);
                }
                let b = empty_book(&inv.books, key, "")?;
                self.insert_book(inv, &b, at).await?;
                b
            }
            None => return Err(error(400, format!("未找到知识库「{key}」"))),
        };
        if cli && b.scope != "workspace" {
            return Err(error(
                403,
                "当前入口仅允许修改工作区共享知识库（scope=workspace）",
            ));
        }
        if inv.source.hidden_books.contains(&b.id) {
            return Err(error(
                409,
                "该知识库存在待删除复核中的页面，请在复核完成后再执行整书删除",
            ));
        }
        if op == "delete" {
            let whole = !b.legacy && string(&body["page"]).trim().is_empty();
            let removed = if whole {
                check_version(body, b.version, "book")?;
                std::mem::take(&mut b.pages)
            } else {
                let i = if kind == "legacy_doc" {
                    0
                } else {
                    b.resolve(string(&body["page"]), kind == "book")?
                };
                check_version(body, b.pages[i].version, "page")?;
                vec![b.pages.remove(i)]
            };
            if whole {
                let mut members = removed
                    .iter()
                    .map(|p| (p.id.as_str(), p.version))
                    .collect::<Vec<_>>();
                members.sort_unstable();
                memory
                    .delete_book_pages(self, &b.id, &members, actor, at)
                    .await?;
            } else {
                memory
                    .change(
                        self,
                        Change::Delete {
                            page: &removed[0],
                            source_book: (!b.legacy).then_some(b.id.as_str()),
                        },
                        actor,
                        at,
                    )
                    .await?;
            }
            let ids = removed.iter().map(|p| p.id.as_str()).collect::<Vec<_>>();
            self.library_forget_pages(&ids).await?;
            if b.index_document_id
                .as_ref()
                .is_none_or(|id| removed.iter().any(|p| &p.id == id))
            {
                b.index_document_id = b.pages.first().map(|p| p.id.clone())
            }
            b.version += 1;
            self.persist_book(&b, at).await?;
            let http = json!({"ok":true,"kind":if whole{"book"}else{"page"},"count":removed.len(),"bookDeleted":b.pages.is_empty()});
            return Ok(Mutation {
                http,
                book: b,
                page: None,
            });
        }
        if op == "create-page" && b.legacy {
            if body["isIndex"] == true || body["slug"] == "index" {
                return Err(error(
                    400,
                    format!(
                        "知识库「{}」的索引页「index」将保留原文档，请为新专题页指定不同的标识",
                        b.title
                    ),
                ));
            }
            self.promote(inv, &mut b, memory, actor, at).await?;
        }
        if op == "update-book"
            && (["title", "content"]
                .iter()
                .any(|k| body.get(k).is_some_and(|v| !v.is_string()))
                || body.get("expectedVersion").is_some_and(|v| {
                    !v.as_i64()
                        .is_some_and(|n| n.unsigned_abs() <= 9007199254740991)
                }))
        {
            return Err(error(400, "知识库参数无效"));
        }
        if !matches!(op, "update-book" | "update-page" | "create-page") {
            return Err(CoreError::Invalid);
        }
        let i = edit_page(&mut b, &inv.books, op, body, actor, at, memory)?;
        self.put_page(&b, i, memory, actor, at).await?;
        self.persist_book(&b, at).await?;
        Ok(Mutation::changed(b, i, op, body))
    }
    pub(super) async fn put_page(
        &mut self,
        b: &Book,
        i: usize,
        memory: &dyn MemoryWrite<Self>,
        actor: &str,
        at: i64,
    ) -> Result<()> {
        let page = &b.pages[i];
        let previous = (page.version > 1).then_some(page.version - 1);
        memory
            .change(
                self,
                Change::Put {
                    book: b,
                    page,
                    previous,
                },
                actor,
                at,
            )
            .await?;
        self.library_invalidate(&page.id, false).await?;
        self.library_chunks(page).await?;
        self.library_cache_pages(b, std::slice::from_ref(page))
            .await
    }
    pub async fn library_share(
        &mut self,
        inv: &Inventory,
        memory: &dyn MemoryWrite<Self>,
        body: &Value,
        at: i64,
    ) -> Result<Value> {
        let (page, res) = shares(&inv.books, body, true, memory)?;
        let level = string(&res["accessLevel"]);
        if level != page.access_level {
            let book = inv
                .books
                .iter()
                .find(|b| b.pages.iter().any(|p| p.id == page.id))
                .ok_or_else(stale)?;
            memory
                .change(
                    self,
                    Change::Share {
                        page,
                        level,
                        source_book: (!book.legacy).then_some(book.id.as_str()),
                    },
                    "owner",
                    at,
                )
                .await?;
            self.library_invalidate(&page.id, false).await?;
            let src = memory.snapshot(self).await?;
            if let Some(d) = src.documents.iter().find(|d| d.page.id == page.id)
                && let Some(b) = inv.books.iter().find(|b| {
                    b.id == d.book_id.as_deref().unwrap_or(&d.page.id) && b.scope == d.scope
                })
            {
                self.library_cache_pages(b, std::slice::from_ref(&d.page))
                    .await?;
            }
        }
        Ok(res)
    }
}
