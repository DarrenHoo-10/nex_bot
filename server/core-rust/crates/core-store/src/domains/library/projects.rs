use super::*;
use core_domain::domains::library::{projects, shelf::number};
use core_domain::legacy_digest::hash;
fn internal(k: &str) -> &str {
    if k == "@me" { "me" } else { k }
}
fn book_for<'a>(inv: &'a Inventory, key: &str) -> Option<&'a Book> {
    inv.books
        .iter()
        .find(|b| b.scope == "workspace" && b.project_key.as_deref() == Some(key))
}
fn free_slug(inv: &Inventory, b: &Book, key: &str) -> String {
    let mut value = key.to_owned();
    let mut n = 2;
    while b.pages.iter().any(|p| p.slug == value)
        || inv
            .source
            .retired_pages
            .contains(&(b.id.clone(), value.clone()))
    {
        value = format!("{}-{n}", clip(key, 58));
        n += 1
    }
    value
}
impl PgWrite {
    pub(super) async fn project_book(
        &mut self,
        inv: &Inventory,
        key: &str,
        name: &str,
        mem: &dyn MemoryWrite<Self>,
        at: i64,
    ) -> Result<Book> {
        if let Some(b) = book_for(inv, key) {
            if inv.source.hidden_books.contains(&b.id) {
                return Err(stale());
            }
            return Ok(b.clone());
        }
        if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.kb_books WHERE wid=$1 AND project_key=$2 AND status='deleted')").bind(self.context().wid()).bind(key).fetch_one(self.connection()).await.map_err(db_error)?{return Err(error(404,"项目已删除"))}
        let b = Self::new_project(inv, key, name, mem, at)?;
        self.insert_book(inv, &b, at).await?;
        self.put_page(&b, 0, mem, "owner", at).await?;
        Ok(b)
    }
    pub(super) fn new_project(
        inv: &Inventory,
        key: &str,
        name: &str,
        mem: &dyn MemoryWrite<Self>,
        at: i64,
    ) -> Result<Book> {
        let mut slug = slug(&format!("matters-{key}"), "item");
        if inv.books.iter().any(|b| b.slug == slug) {
            slug = format!("{}-{}", clip(&slug, 54), &hash(key)[..8])
        }
        let mut b = create_book(
            &inv.books,
            &json!({"title":format!("事项 · {name}"),"slug":slug}),
            "owner",
            at,
            mem,
        )?;
        b.project_key = Some(key.to_owned());
        b.pages[0].access_level = "L3".into();
        Ok(b)
    }
    async fn store_matter(&mut self, p: &Page, key: &str, meta: &Value, at: i64) -> Result<()> {
        sqlx::query("INSERT INTO app.matter_pages(wid,document_id,project_key,aliases_json,open,ongoing,concluded_at,turns_json,absorbed_json,auto_version,edits_json,updated_at)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)
            ON CONFLICT(wid,document_id) DO UPDATE SET project_key=$3,aliases_json=$4,open=$5,ongoing=$6,concluded_at=$7,turns_json=$8,absorbed_json=$9,auto_version=$10,edits_json=$11,updated_at=$12")
            .bind(self.context().wid()).bind(&p.id).bind(key).bind(json!(array(&meta["aliases"])).to_string()).bind(string(&meta["open"])).bind(meta["ongoing"]==true).bind(number(&meta["concluded_at"])).bind(json!(array(&meta["turns"])).to_string()).bind(json!(array(&meta["absorbed"])).to_string()).bind(p.version).bind(meta["edits"].to_string()).bind(at).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub(super) fn plan_matter(
        inv: &Inventory,
        mem: &dyn MemoryWrite<Self>,
        b: &mut Book,
        old: Option<&Page>,
        data: &mut Value,
        edit: (&str, i64),
    ) -> Result<usize> {
        let (actor, at) = edit;
        if actor != "owner"
            && ["slug", "title"].iter().any(|field| {
                let value = string(&data[*field]);
                inv.retired_loose.contains(value)
                    || inv
                        .source
                        .retired_pages
                        .contains(&(b.id.clone(), value.to_owned()))
            })
        {
            return Err(stale());
        }
        let op = if let Some(old) = old {
            data["page"] = json!(old.id);
            data["expectedVersion"] = json!(old.version);
            data["targetKind"] = json!("book");
            "update-page"
        } else {
            if actor == "owner" {
                data["slug"] = json!(free_slug(inv, b, string(&data["slug"])))
            }
            "create-page"
        };
        let i = edit_page(b, &inv.books, op, data, actor, at, mem)?;
        Ok(i)
    }
    pub(super) async fn write_matter(
        &mut self,
        inv: &Inventory,
        mem: &dyn MemoryWrite<Self>,
        key: &str,
        old: Option<&Page>,
        mut data: Value,
        edit: (&str, i64),
    ) -> Result<(String, Book)> {
        let (actor, at) = edit;
        let mut b = self.project_book(inv, key, key, mem, at).await?;
        let i = Self::plan_matter(inv, mem, &mut b, old, &mut data, edit)?;
        self.put_page(&b, i, mem, actor, at).await?;
        self.persist_book(&b, at).await?;
        self.store_matter(&b.pages[i], key, &data["meta"], at)
            .await?;
        data["meta"]["auto_version"] = json!(b.pages[i].version);
        data["meta"]["project_key"] = json!(key);
        b.pages[i].matter = Some(data["meta"].take());
        Ok((format!("document:{}", b.pages[i].id), b))
    }
    pub(super) async fn move_pages(
        &mut self,
        inv: &Inventory,
        mem: &dyn MemoryWrite<Self>,
        from: &Book,
        to: &mut Book,
        ids: &[String],
        at: i64,
    ) -> Result<Book> {
        if from.id == to.id {
            return Ok(from.clone());
        }
        if inv.source.hidden_books.contains(&from.id) {
            return Err(stale());
        }
        let mut src = from.clone();
        let wid = self.context().wid();
        for p in from.pages.iter().filter(|p| ids.contains(&p.id)) {
            let mut page = p.clone();
            page.slug = free_slug(inv, to, &p.slug);
            mem.change(
                self,
                Change::Move {
                    page: p,
                    source_book: (!from.legacy).then_some(from.id.as_str()),
                    book_id: &to.id,
                    slug: &page.slug,
                    order: p.page_order,
                },
                "owner",
                at,
            )
            .await?;
            let key = to.project_key.as_deref().ok_or(CoreError::Invalid)?;
            sqlx::query("INSERT INTO app.matter_pages(wid,document_id,project_key,aliases_json,open,ongoing,concluded_at,turns_json,absorbed_json,auto_version,edits_json,updated_at) VALUES($1,$2,$3,'[]','',false,$4,'[]','[]',0,'{}',$4) ON CONFLICT(wid,document_id) DO UPDATE SET project_key=$3")
                .bind(wid).bind(&p.id).bind(key).bind(p.updated_at).execute(self.connection()).await.map_err(db_error)?;
            let old = anchor(json!(["wiki-page", from.id, p.id]));
            let new = anchor(json!(["wiki-page", to.id, p.id]));
            if let Some(r) = inv.readings.get(&old) {
                let pass = blocks(&p.content, &[]);
                let seen = r["seen_revision"] == revision(&old, &from.scope, &pass);
                let before = identify(&old, pass.clone());
                let after = identify(&new, pass.clone());
                let block = before
                    .iter()
                    .position(|v| v["id"] == r["position_block"])
                    .and_then(|i| after[i]["id"].as_str());
                sqlx::query("DELETE FROM app.library_reading WHERE wid=$1 AND chapter_id=$2")
                    .bind(wid)
                    .bind(&new)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                sqlx::query("UPDATE app.library_reading SET chapter_id=$3,book_id=$4,seen_revision=coalesce($5,seen_revision),seen_blocks=$6,position_block=$7,position_offset=CASE WHEN $7 IS NOT NULL THEN position_offset END WHERE wid=$1 AND chapter_id=$2")
                    .bind(wid).bind(old).bind(&new).bind(&to.id).bind(seen.then(||revision(&new,&to.scope,&pass))).bind(seen.then(||json!(after.iter().map(|v|&v["id"]).collect::<Vec<_>>()).to_string())).bind(block).execute(self.connection()).await.map_err(db_error)?;
            }
            src.pages.retain(|v| v.id != p.id);
            page.version = page.version.checked_add(1).ok_or_else(stale)?;
            page.updated_at = at;
            self.library_cache_pages(to, std::slice::from_ref(&page))
                .await?;
            to.pages.push(page);
        }
        if src
            .pages
            .iter()
            .all(|p| p.slug == "index" && p.content == format!("# {}", src.title))
        {
            for p in &src.pages {
                mem.change(
                    self,
                    Change::Delete {
                        page: p,
                        source_book: (!src.legacy).then_some(src.id.as_str()),
                    },
                    "owner",
                    at,
                )
                .await?;
                self.library_invalidate(&p.id, true).await?
            }
            src.pages.clear();
            src.index_document_id = None;
            sqlx::query("UPDATE app.kb_books SET slug='retired-'||id,project_key=NULL WHERE wid=$1 AND id=$2").bind(wid).bind(&src.id).execute(self.connection()).await.map_err(db_error)?;
        } else if src
            .index_document_id
            .as_ref()
            .is_some_and(|id| ids.contains(id))
        {
            src.index_document_id = src.pages.first().map(|p| p.id.clone())
        }
        src.version += 1;
        to.version += 1;
        self.persist_book(&src, at).await?;
        self.persist_book(to, at).await?;
        Ok(src)
    }
    /// A user merge remains one atomic operation. The organizer records
    /// the already moved IDs with its receipt and finalizes history once.
    pub async fn library_merge(
        &mut self,
        inv: &Inventory,
        mem: &dyn MemoryWrite<Self>,
        key: &str,
        into: &str,
        previous: Option<&[String]>,
        at: i64,
    ) -> Result<Option<(Book, Book)>> {
        let existing = book_for(inv, key);
        let mut changed = None;
        let wid = self.context().wid();
        let mut docs: Vec<String> = vec![];
        if let Some(b) = existing {
            let mut target = self.project_book(inv, into, into, mem, at).await?;
            docs = b
                .pages
                .iter()
                .filter(|p| p.slug != "index")
                .map(|p| p.id.clone())
                .collect();
            if let Some(previous) = previous {
                // The last automatic page and the alias/history must commit
                // together. Earlier pages were already checkpointed.
                if docs.len() > 1 {
                    return Err(CoreError::Invalid);
                }
                let source = self.move_pages(inv, mem, b, &mut target, &docs, at).await?;
                changed = Some((source, target.clone()));
                docs.extend(
                    previous
                        .iter()
                        .filter(|id| target.pages.iter().any(|p| p.id == **id))
                        .cloned(),
                );
            } else {
                self.move_pages(inv, mem, b, &mut target, &docs, at).await?;
            }
        }
        let aliases = inv
            .merged
            .get(key)
            .into_iter()
            .flatten()
            .map(|v| internal(string(&v["key"])))
            .collect::<Vec<_>>();
        mem.write_memory(self,"project-merge-notes",&json!({"key":key,"into":into,"name":existing.map_or(key,|b|b.title.trim_start_matches("事项 · ")),"cover":existing.and_then(|b|b.cover.as_deref()),"documents":docs,"notes":core_domain::domains::library::projects::notes(inv,key,None),"aliases":aliases})).await?;
        sqlx::query("UPDATE app.matter_aliases SET target=$3 WHERE wid=$1 AND target=$2")
            .bind(wid)
            .bind(key)
            .bind(into)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        sqlx::query("DELETE FROM app.matter_aliases WHERE wid=$1 AND project_key=$2")
            .bind(wid)
            .bind(into)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        sqlx::query("INSERT INTO app.matter_aliases(wid,project_key,target) VALUES($1,$2,$3) ON CONFLICT(wid,project_key) DO UPDATE SET target=$3").bind(wid).bind(key).bind(into).execute(self.connection()).await.map_err(db_error)?;
        Ok(changed)
    }
    pub async fn library_project_update(
        &mut self,
        inv: &Inventory,
        mem: &dyn MemoryWrite<Self>,
        key: &str,
        body: &Value,
        at: i64,
    ) -> Result<Book> {
        let b = self.project_book(inv, key, key, mem, at).await?;
        let name = if body.get("name").is_some() {
            text(&body["name"], 24)?
        } else {
            b.title.trim_start_matches("事项 · ")
        };
        let mut data = json!({"book":b.id,"title":format!("事项 · {name}")});
        if let Some(cover) = body.get("cover") {
            data["cover"] = cover.clone()
        }
        let mut next = b.clone();
        let i = edit_page(
            &mut next,
            &inv.books,
            "update-book",
            &data,
            "owner",
            at,
            mem,
        )?;
        self.put_page(&next, i, mem, "owner", at).await?;
        self.persist_book(&next, at).await?;
        Ok(next)
    }
    pub async fn library_memory(
        &mut self,
        inv: &Inventory,
        mem: &dyn MemoryWrite<Self>,
        op: &str,
        body: &Value,
        at: i64,
    ) -> Result<Value> {
        let wid = self.context().wid();
        let valid = |key: &str| {
            key == "日常"
                || book_for(inv, key).is_some()
                || inv.source.notes.iter().any(|n| n["project_key"] == key)
        };
        if op.starts_with("project-") {
            let raw = text(&body["key"], 100)?;
            let key = internal(raw);
            if raw == "me" || key == "日常" || op != "project-unmerge" && !valid(key) {
                return Err(error(404, "项目不存在"));
            }
            let existing = book_for(inv, key);
            match op {
                "project-update" => {
                    self.library_project_update(inv, mem, key, body, at).await?;
                }
                "project-delete" => {
                    if let Some(b) = existing {
                        self.library_edit(
                            inv,
                            mem,
                            Edit {
                                op: "delete",
                                body: &json!({"book":b.id,"targetKind":"book"}),
                                actor: "owner",
                                at,
                            },
                        )
                        .await?;
                    } else {
                        let mut b = empty_book(&inv.books, &format!("事项 · {key}"), "")?;
                        b.project_key = Some(key.into());
                        self.insert_book(inv, &b, at).await?;
                        b.version += 1;
                        self.persist_book(&b, at).await?;
                    }
                    mem.write_memory(self, "project-delete-notes", &json!({"key":key}))
                        .await?;
                }
                "project-merge" => {
                    let into = internal(text(&body["into"], 100)?);
                    if body["into"] == "me" || key == into || !valid(into) {
                        return Err(error(400, "不能并入这个项目"));
                    }
                    self.library_merge(inv, mem, key, into, None, at).await?;
                }
                "project-unmerge" => {
                    let into:String=sqlx::query_scalar("DELETE FROM app.matter_aliases WHERE wid=$1 AND project_key=$2 RETURNING target").bind(wid).bind(key).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||error(404,"没有可拆开的合并记录"))?;
                    let history = inv.source.merge_history.get(key).ok_or_else(stale)?;
                    let aliases = array(&history["aliases"])
                        .iter()
                        .map(string)
                        .collect::<Vec<_>>();
                    sqlx::query("UPDATE app.matter_aliases SET target=$4 WHERE wid=$1 AND target=$2 AND project_key=ANY($3)").bind(wid).bind(&into).bind(aliases).bind(key).execute(self.connection()).await.map_err(db_error)?;
                    if let Some(from) = book_for(inv, &into) {
                        let ids = array(&history["documents"])
                            .iter()
                            .map(|v| string(v).to_owned())
                            .filter(|id| from.pages.iter().any(|p| &p.id == id))
                            .collect::<Vec<_>>();
                        if !ids.is_empty() {
                            let historical = history["name"]
                                .as_str()
                                .filter(|v| !v.is_empty())
                                .unwrap_or(key);
                            let wanted = projects::plain_name(historical);
                            let taken = wanted.is_empty()
                                || wanted == "日常"
                                || units(historical) > 24
                                || inv.books.iter().any(|b| {
                                    b.project_key.as_deref() != Some(key)
                                        && projects::plain_name(projects::name(b)) == wanted
                                })
                                || inv.source.notes.iter().any(|n| {
                                    n["scope"] == "project"
                                        && n["project_key"] != key
                                        && book_for(inv, string(&n["project_key"])).is_none()
                                        && projects::plain_name(string(&n["project_key"])) == wanted
                                });
                            let mut b = self
                                .project_book(
                                    inv,
                                    key,
                                    if taken { key } else { historical },
                                    mem,
                                    at,
                                )
                                .await?;
                            if book_for(inv, key).is_none()
                                && let Some(cover) =
                                    history["cover"].as_str().filter(|s| cover_valid(s))
                            {
                                b.cover = Some(cover.into());
                            }
                            self.move_pages(inv, mem, from, &mut b, &ids, at).await?;
                        }
                    }
                    mem.write_memory(
                        self,
                        "project-unmerge-notes",
                        &json!({"key":key,"into":into,"notes":history["notes"]}),
                    )
                    .await?;
                    return Ok(json!({"ok":true,"key":raw}));
                }
                _ => return Err(CoreError::Invalid),
            }
            return Ok(json!({"ok":true}));
        }
        if op == "memory-add" {
            let raw = matters::checked(&body["text"], mem)?;
            if body["project"] == "me" {
                return mem.write_memory(self, op, body).await;
            }
            let key = internal(body["project"].as_str().unwrap_or("日常"));
            if !valid(key) {
                return Err(error(404, "项目不存在"));
            }
            let (id, _) = self
                .write_matter(
                    inv,
                    mem,
                    key,
                    None,
                    matters::manual(raw, None, false, at)?,
                    ("owner", at),
                )
                .await?;
            return Ok(json!({"ok":true,"id":id}));
        }
        let s = inv.render(mem);
        let e = s.entry(&body["id"])?;
        let action = op.strip_prefix("memory-").ok_or(CoreError::Invalid)?;
        if action != "done" && !array(&e["can"]).contains(&json!(action)) {
            return Err(error(
                400,
                match action {
                    "move" => "这条记忆不能换项目",
                    "fix" => "这条记忆不能直接改",
                    _ => "这条记忆不能删除",
                },
            ));
        }
        if op == "memory-fix" {
            matters::checked(&body["text"], mem)?;
        }
        if e["matter"] != true {
            if action == "done" {
                return Err(error(400, "这条记忆没有未完成的事"));
            }
            return mem.write_memory(self, op, body).await;
        }
        let (b, p) = inv
            .books
            .iter()
            .find_map(|b| {
                b.pages
                    .iter()
                    .find(|p| p.id == e["documentId"])
                    .map(|p| (b, p))
            })
            .ok_or_else(stale)?;
        let key = internal(string(&e["project"]));
        match action {
            "done" => {
                sqlx::query("UPDATE app.matter_pages SET open='',ongoing=false,updated_at=$3 WHERE wid=$1 AND document_id=$2").bind(wid).bind(&p.id).bind(at).execute(self.connection()).await.map_err(db_error)?;
            }
            "delete" => {
                self.library_edit(
                    inv,
                    mem,
                    Edit {
                        op: "delete",
                        body: &json!({"book":b.id,"page":p.id,"targetKind":"book"}),
                        actor: "owner",
                        at,
                    },
                )
                .await?;
            }
            "fix" => {
                let protected = self.library_protected(mem, p).await?;
                let p = &protected;
                let data =
                    matters::manual(string(&body["text"]), Some(p), body["replace"] == true, at)?;
                let (id, _) = self
                    .write_matter(inv, mem, key, Some(p), data, ("owner", at))
                    .await?;
                return Ok(json!({"ok":true,"id":id}));
            }
            "move" => {
                if body["project"] == "me" {
                    return Err(error(400, "不能放进「关于我」"));
                }
                let name = body["name"]
                    .as_str()
                    .or(body["project"].as_str())
                    .ok_or(CoreError::Invalid)?
                    .trim();
                if name.is_empty()
                    || body["name"].is_string() && units(name) > 24
                    || mem.looks_secret(name)
                {
                    return Err(error(400, "项目名须为 1 到 24 个字"));
                }
                let mut key = if let Some(raw) = body["project"].as_str() {
                    internal(raw).to_owned()
                } else {
                    core_domain::domains::library::projects::named(inv, name, mem)
                        .ok_or_else(|| error(400, "项目名须为 1 到 24 个字"))?
                        .0
                };
                if body["name"].is_string() && self.library_retired(&key).await? {
                    key = format!("{}-{}", clip(&key, 50), &hash(&format!("{key}{at}"))[..8]);
                }
                if !valid(&key) && !body["name"].is_string() {
                    return Err(error(404, "项目不存在"));
                }
                let mut to = self.project_book(inv, &key, name, mem, at).await?;
                self.move_pages(inv, mem, b, &mut to, std::slice::from_ref(&p.id), at)
                    .await?;
                return Ok(json!({"ok":true,"project":feed::project(&key)}));
            }
            _ => return Err(CoreError::Invalid),
        }
        Ok(json!({"ok":true}))
    }
}
