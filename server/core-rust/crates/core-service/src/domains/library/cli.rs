//! D24 binds the session key and the confirmed deletion to a live connection
//! generation. No approval information is read from the command's arguments.
use super::commands::{Approval, Preview, Recorded};
use super::*;
fn compact(v: &mut Value, names: &[&str], cap: usize, flag: &str) {
    let mut truncated = false;
    for name in names {
        if let Some(list) = v[*name].as_array_mut() {
            let total = list.len();
            truncated |= total > cap;
            list.truncate(cap);
            v[format!("{name}Total")] = json!(total);
        }
    }
    v[flag] = json!(truncated)
}
fn done(text: String, data: Value) -> CommandReply {
    CommandReply {
        ok: true,
        text: Some(text),
        data,
        error: None,
    }
}
fn members(book: &Book) -> Vec<(String, i64)> {
    let mut members = book
        .pages
        .iter()
        .map(|p| (p.id.clone(), p.version))
        .collect::<Vec<_>>();
    members.sort_unstable();
    members
}
fn book_snapshot(pages: &[(String, i64)]) -> String {
    // The approval stays bounded even for ten thousand pages. Bind each
    // version to its ID so a content-only edit also invalidates approval.
    json!({"kind":"book","pageIdsHash":hash(&json!(pages).to_string())}).to_string()
}
fn snapshot(b: &Book, key: &str) -> Result<Preview> {
    if b.scope != "workspace" {
        return Err(error(
            403,
            "当前入口仅允许删除工作区共享知识库（scope=workspace）",
        ));
    }
    if !b.legacy && key.is_empty() {
        let mut sample_pages = b.pages.iter().collect::<Vec<_>>();
        sample_pages.sort_unstable_by_key(|p| (p.page_order, &p.id));
        let names = sample_pages
            .iter()
            .take(5)
            .map(|p| p.title.as_str())
            .collect::<Vec<_>>()
            .join("、");
        let sample = if names.is_empty() {
            String::new()
        } else {
            format!("：{names}{}", if b.pages.len() > 5 { "…" } else { "" })
        };
        Ok(Preview {
            id: b.id.clone(),
            snapshot: Some(book_snapshot(&members(b))),
            version: b.version,
            summary: format!("删除知识库「{}」", b.title),
            detail: format!(
                "将删除整本知识库「{}」（v{}，含 {} 篇页面{sample}）并清理检索索引。",
                b.title,
                b.version,
                b.pages.len()
            ),
        })
    } else {
        let p = &b.pages[b.resolve(key, false)?];
        let chars = p
            .catalog
            .as_ref()
            .map_or_else(|| units(&p.content), |c| c.units);
        Ok(Preview {
            id: p.id.clone(),
            snapshot: None,
            version: p.version,
            summary: format!("删除知识库页面「{}」", p.title),
            detail: format!(
                "将删除知识库「{}」中的页面「{}」（v{}，{} 字符）并清理检索索引。",
                b.title, p.title, p.version, chars
            ),
        })
    }
}
fn int(v: &Value, name: &str) -> Result<Option<i64>> {
    if v.is_null() || v == "" {
        return Ok(None);
    }
    v.as_f64()
        .or_else(|| {
            // ECMAScript trim includes the BOM and excludes NEL.
            let raw = v
                .as_str()?
                .trim_matches(|c: char| c == '\u{feff}' || (c != '\u{85}' && c.is_whitespace()));
            if raw.is_empty() {
                return Some(0.0);
            }
            for (prefix, base) in [("0x", 16), ("0b", 2), ("0o", 8)] {
                if let Some(digits) = raw.to_lowercase().strip_prefix(prefix) {
                    if digits.starts_with('+') {
                        return None;
                    }
                    return u64::from_str_radix(digits, base).ok().map(|v| v as f64);
                }
            }
            raw.parse().ok()
        })
        .filter(|n| n.fract() == 0.0 && n.abs() <= 9007199254740991.0)
        .map(|n| n as i64)
        .map(Some)
        .ok_or_else(|| error(400, format!("参数 {name} 必须为整数")))
}
fn version(args: &Value) -> Result<Option<i64>> {
    int(
        args.get("expectedVersion")
            .filter(|v| !v.is_null())
            .unwrap_or(&args["version"]),
        "version",
    )
}
pub(super) fn validate(command: &str, args: &Value) -> Result<()> {
    let key = string(&args["book"]).trim();
    let content = ["body", "content", "text"]
        .iter()
        .find_map(|k| args[k].as_str());
    let title = string(&args["title"]).trim();
    let usage = match command {
        "toc" if key.is_empty() => Some("toc <知识库名或slug>"),
        "read" if key.is_empty() => Some("read <知识库> [页标识]"),
        "links" if key.is_empty() => Some("links <知识库>"),
        "create-book" if title.is_empty() => Some(
            "create-book --title <书名> [--slug <标识>] [--description <简介>] [--file <索引页md>]",
        ),
        "create"
            if key.is_empty()
                || title.is_empty()
                || content.is_none_or(|s| s.trim().is_empty()) =>
        {
            Some(
                "create --book <知识库> --title <页标题> --file <md路径> [--slug <页标识>] [--index]",
            )
        }
        "update" if key.is_empty() => {
            Some("update <知识库> [页标识] --file <md路径> [--version <v>]")
        }
        "delete" if key.is_empty() => Some("delete <知识库> [页标识] [--version <v>]"),
        _ => None,
    };
    if let Some(usage) = usage {
        return Err(error(400, format!("用法: nex kb {usage}")));
    }
    if command == "delete" {
        version(args)?;
    }
    Ok(())
}
pub(super) fn preview(inv: &Inventory, args: &Value) -> Result<Preview> {
    let key = string(&args["book"]).trim();
    let b = find_book(&inv.books, key, "")?
        .ok_or_else(|| error(400, format!("未找到知识库「{key}」")))?;
    let target = snapshot(b, string(&args["page"]).trim())?;
    if target.snapshot.is_some() && inv.source.hidden_books.contains(&b.id) {
        return Err(error(
            409,
            "该知识库存在待删除复核中的页面，请在复核完成后再执行整书删除",
        ));
    }
    if let Some(expected) = version(args)?
        && expected != target.version
    {
        return Err(error(
            409,
            format!("目标版本已变化（当前 v{}）", target.version),
        ));
    }
    Ok(target)
}

pub(super) async fn query(
    state: &AppState,
    svc: &Services,
    ctx: &WorkspaceContext,
    command: &str,
    args: &Value,
) -> Result<CommandReply> {
    let key = string(&args["book"]).trim();
    let page = string(&args["page"]).trim();
    let query = string(&args["query"]).trim();
    if command == "list" {
        let mut tx = state.store()?.read(ctx).await?;
        let inv = tx.library_catalog(&*svc.reader, &svc.cipher).await?;
        let q = query.to_lowercase();
        let mut books = inv
            .books
            .iter()
            .filter(|b| {
                !matches!(string(&args["scope"]), "workspace" | "bot") || args["scope"] == b.scope
            })
            .filter(|b| {
                [&b.title, &b.slug, &b.description]
                    .iter()
                    .any(|s| s.to_lowercase().contains(&q))
            })
            .map(Book::summary)
            .collect::<Vec<_>>();
        let total = books.len();
        books.truncate(250);
        if books.is_empty() {
            return Ok(done(
                if q.is_empty() {
                    "书架上暂无知识库文档。".into()
                } else {
                    format!("没有匹配「{query}」的知识库。")
                },
                json!({"books":[]}),
            ));
        }
        let mut lines = books
            .iter()
            .map(|b| {
                format!(
                    "{}  「{}」  {} 页 · {} 字 · v{} ({})",
                    string(&b["slug"]),
                    string(&b["title"]),
                    b["pageCount"],
                    b["totalChars"],
                    b["version"],
                    matters::format_date(b["updatedAt"].as_i64().unwrap_or_default())
                )
            })
            .collect::<Vec<_>>();
        if total > 250 {
            lines.push(format!("（仅显示前 250 / {total} 本）"))
        }
        return Ok(done(
            lines.join("\n"),
            json!({"books":books,"total":total,"truncated":total>250}),
        ));
    }
    if command == "search" {
        if query.is_empty() {
            return Err(error(400, "用法: nex kb search <查询词> [--book <知识库>]"));
        }
        let result = svc
            .search(
                state,
                ctx,
                query,
                Some(key),
                int(&args["limit"], "limit")?.unwrap_or(8).clamp(1, 30) as usize,
            )
            .await?;
        let lines = array(&result["hits"])
            .iter()
            .enumerate()
            .map(|(i, h)| {
                format!(
                    "{}. 「{}」/{} ({}/{} v{}, 分数 {})\n   {}",
                    i + 1,
                    string(&h["bookTitle"]),
                    string(&h["pageTitle"]),
                    string(&h["bookSlug"]),
                    string(&h["pageSlug"]),
                    h["version"],
                    h["score"],
                    string(&h["snippet"])
                )
            })
            .collect::<Vec<_>>();
        return Ok(done(
            if lines.is_empty() {
                format!("知识库中未找到与「{query}」相关的内容。")
            } else {
                lines.join("\n")
            },
            result,
        ));
    }
    if matches!(command, "toc" | "links" | "read") {
        let mut tx = state.store()?.read(ctx).await?;
        let mut inv = tx.library_catalog(&*svc.reader, &svc.cipher).await?;
        let id = find_book(&inv.books, key, "")?
            .ok_or_else(|| error(400, format!("未找到知识库「{key}」")))?
            .id
            .clone();
        let b = inv
            .books
            .iter_mut()
            .find(|b| b.id == id)
            .ok_or(CoreError::NotFound)?;
        if command == "read" {
            let i = b.resolve(page, false)?;
            tx.library_load_pages(&*svc.reader, b, i..i + 1).await?;
            let p = &b.pages[i];
            let mut value = b.detail(i);
            let mut lines = vec![format!(
                "「{}」 / {} ({}/{} · v{} · {}字)",
                b.title,
                p.title,
                b.slug,
                p.slug,
                p.version,
                units(&p.content)
            )];
            if !p.summary.is_empty() {
                lines.push(format!("摘要: {}", p.summary))
            }
            for (k, label) in [("outLinks", "关联页"), ("backLinks", "被引用自")] {
                let refs = array(&value[k]);
                if !refs.is_empty() {
                    lines.push(format!(
                        "{label}: {}",
                        refs.iter()
                            .take(30)
                            .map(|l| format!(
                                "[[{}|{}]]",
                                string(&l["pageSlug"]),
                                string(&l["title"])
                            ))
                            .collect::<Vec<_>>()
                            .join("、")
                    ))
                }
            }
            lines.push("---".into());
            lines.push(p.content.clone());
            compact(
                &mut value,
                &["outLinks", "backLinks", "brokenLinks"],
                80,
                "linksTruncated",
            );
            return Ok(done(lines.join("\n"), json!({"page":value})));
        }
        return Ok(toc_response(b.toc(), command == "links"));
    }
    Err(CoreError::Invalid)
}

pub(super) async fn mutate(
    tx: &mut PgWrite,
    svc: &Services,
    session: &str,
    command: &str,
    args: &Value,
    approved: Option<Approval<'_>>,
    at: i64,
) -> Result<Recorded> {
    let key = string(&args["book"]).trim();
    let page = string(&args["page"]).trim();
    let content = ["body", "content", "text"]
        .iter()
        .find_map(|k| args[k].as_str());
    let op = match command {
        "create-book" => "create-book",
        "create" => "create-page",
        "update" => "update-page",
        "delete" => "delete",
        _ => return Err(error(400, format!("未知的知识库子命令: {command}"))),
    };
    if args["scope"] == "bot" {
        return Err(error(400, "CLI 暂不支持 --scope bot，请使用 workspace"));
    }
    let mut body =
        json!({"book":key,"page":page,"isIndex":args["index"]==true||args["isIndex"]==true});
    for k in ["title", "description", "slug", "summary", "cover"] {
        if args[k].is_string() {
            body[k] = args[k].clone()
        }
    }
    if let Some(s) = if command == "create-book" {
        args["body"].as_str().or(args["content"].as_str())
    } else {
        content
    } {
        body[if command == "create-book" {
            "indexContent"
        } else {
            "content"
        }] = json!(s)
    }
    if matches!(command, "create" | "update")
        && let Some(n) = int(&args["order"], "order")?
    {
        body["order"] = json!(n)
    }
    if command == "update"
        && let Some(n) = version(args)?
    {
        body["expectedVersion"] = json!(n)
    }
    let deletion = if command == "delete" {
        let approval = approved.ok_or_else(|| error(403, "用户拒绝或删除审批超时，未执行删除"))?;
        let whole = approval.snapshot.is_some();
        if whole {
            tx.library_lock_delete_book(approval.id).await?;
        }
        let locked = svc
            .memory
            .lock_delete_target(tx, approval.id, whole)
            .await?;
        Some((approval, locked))
    } else {
        None
    };
    // A whole-book delete only needs authorized row identities and
    // versions. Never read every page body while holding the parent lock.
    let source = if deletion.as_ref().is_some_and(|(a, _)| a.snapshot.is_some()) {
        svc.memory.catalog(tx).await?
    } else {
        svc.memory.snapshot(tx).await?
    };
    let current = tx.library_inventory(source, &svc.cipher).await?;
    let mut deleted = None;
    if let Some((approval, locked)) = deletion {
        // Resolve the original arguments against the locked snapshot. Never
        // allow a rebound slug or a change of target kind to authorize a delete.
        let changed = || {
            error(
                409,
                if approval.snapshot.is_some() {
                    "审批期间知识库已发生变化，已中止删除，请重新发起确认"
                } else {
                    "审批期间页面版本已发生变化，已中止删除，请重新发起确认"
                },
            )
        };
        let b = find_book(&current.books, key, "")?.ok_or_else(changed)?;
        let whole = !b.legacy && page.is_empty();
        if whole != approval.snapshot.is_some() {
            return Err(error(
                409,
                "审批期间文档结构已发生变化（例如已升级为多页知识库），已中止删除，请重新发起确认",
            ));
        }
        if b.scope != "workspace" {
            return Err(error(
                403,
                "当前入口仅允许删除工作区共享知识库（scope=workspace）",
            ));
        }
        let (id, live_version, title) = if whole {
            (&b.id, b.version, &b.title)
        } else {
            let p = &b.pages[b.resolve(page, false).map_err(|_| changed())?];
            (&p.id, p.version, &p.title)
        };
        if id != approval.id
            || live_version != approval.version
            || version(args)?.is_some_and(|v| v != approval.version)
        {
            return Err(changed());
        }
        if whole && current.source.hidden_books.contains(&b.id) {
            return Err(error(
                409,
                "该知识库存在待删除复核中的页面，已中止整书删除，请在复核完成后重试",
            ));
        }
        if let Some(snapshot) = approval.snapshot {
            if snapshot != book_snapshot(&locked) || locked != members(b) {
                return Err(error(
                    409,
                    "审批期间知识库页面清单已变化，已中止删除，请重新发起确认",
                ));
            }
        } else if locked.len() != 1 || locked[0].0 != approval.id || locked[0].1 != approval.version
        {
            return Err(changed());
        }
        body["book"] = json!(b.id);
        body["targetKind"] = json!(if b.legacy { "legacy_doc" } else { "book" });
        if !whole {
            body["page"] = json!(approval.id)
        }
        body["expectedVersion"] = json!(approval.version);
        deleted = Some(title.clone());
    }
    let actor = format!("cli-session:{session}");
    let result = tx
        .library_edit(
            &current,
            &*svc.memory,
            Edit {
                op,
                body: &body,
                actor: &actor,
                at,
            },
        )
        .await?;
    if let Some(title) = deleted {
        let mut data = result.http;
        data["title"] = json!(title);
        data["deleted"] = json!(true);
        data.as_object_mut().unwrap().remove("ok");
        let message = if data["kind"] == "book" {
            format!("已删除知识库「{title}」（含 {} 页）", data["count"])
        } else {
            format!(
                "已删除知识库页面「{title}」{}",
                if data["bookDeleted"] == true {
                    "（末页已删，知识库已一并移除）"
                } else {
                    ""
                }
            )
        };
        return Ok(Recorded {
            response: done(message, data),
            refs: vec![],
        });
    }
    let b = result.book;
    let i = result.page.ok_or(CoreError::Internal)?;
    let p = &b.pages[i];
    let mut detail = b.detail(i);
    compact(
        &mut detail,
        &["outLinks", "backLinks", "brokenLinks"],
        80,
        "linksTruncated",
    );
    let mut data = json!({"warnings":result.http["warnings"]});
    if command != "update" {
        data["book"] = b.summary()
    }
    data[if command == "create-book" {
        "indexPage"
    } else {
        "page"
    }] = detail;
    let message = match command {
        "create-book" => format!("已创建知识库「{}」 ({})", b.title, b.slug),
        "create" => format!(
            "已在「{}」中创建页面「{}」 ({}/{} · v{} · {}字)",
            b.title,
            p.title,
            b.slug,
            p.slug,
            p.version,
            units(&p.content)
        ),
        _ => format!(
            "已更新「{}」/{} 至 v{}（{}字）",
            b.title,
            p.title,
            p.version,
            units(&p.content)
        ),
    };
    let mut lines = vec![message];
    lines.extend(
        array(&data["warnings"])
            .iter()
            .map(|w| format!("提示: {}", string(w))),
    );
    Recorded::capture(&b, done(lines.join("\n"), data))
}

pub(super) fn toc_response(mut toc: Value, links: bool) -> CommandReply {
    let b = &toc["book"];
    let pages = array(&toc["pages"]);
    let orphans = array(&toc["orphanSlugs"]);
    let broken = array(&toc["brokenLinks"]);
    let names = |limit| {
        orphans
            .iter()
            .take(limit)
            .map(string)
            .collect::<Vec<_>>()
            .join("、")
    };
    let link = |v: &Value| format!("{} -> [[{}]]", string(&v["fromSlug"]), string(&v["target"]));
    let mut lines = vec![];
    if links {
        lines.push(format!(
            "知识库「{}」互链体检：共 {} 页",
            string(&b["title"]),
            pages.len()
        ));
        lines.push(format!("未解析双链: {} 处", broken.len()));
        lines.extend(broken.iter().take(50).map(|v| format!("  - {}", link(v))));
        if broken.len() > 50 {
            lines.push(format!("  … 其余 {} 处已省略", broken.len() - 50))
        }
        let suffix = if orphans.is_empty() {
            String::new()
        } else {
            format!("（{}）", names(20))
        };
        lines.push(format!("无反链孤立页: {} 页{suffix}", orphans.len()));
    } else {
        lines.push(format!(
            "知识库: 「{}」 ({}) · {} 页 · {} 字",
            string(&b["title"]),
            string(&b["slug"]),
            pages.len(),
            b["totalChars"]
        ));
        if let Some(s) = b["description"].as_str().filter(|s| !s.is_empty()) {
            lines.push(format!("简介: {s}"))
        }
        for p in pages.iter().take(250) {
            let summary = p["summary"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|s| format!(" — {s}"))
                .unwrap_or_default();
            lines.push(format!(
                "  - {}{} · {} (v{}, {}字, 出链{}/反链{}){summary}",
                if p["isIndex"] == true {
                    "[索引] "
                } else {
                    ""
                },
                string(&p["slug"]),
                string(&p["title"]),
                p["version"],
                p["chars"],
                p["outLinkCount"],
                p["backLinkCount"]
            ));
        }
        if !broken.is_empty() {
            let suffix = if broken.len() > 30 {
                format!(" 等 {} 处", broken.len())
            } else {
                String::new()
            };
            lines.push(format!(
                "未解析双链: {}{suffix}",
                broken
                    .iter()
                    .take(30)
                    .map(link)
                    .collect::<Vec<_>>()
                    .join("；")
            ))
        }
        if !orphans.is_empty() {
            lines.push(format!("无反向引用的孤立页: {}", names(30)))
        }
    }
    compact(
        &mut toc,
        &["pages", "brokenLinks", "orphanSlugs"],
        250,
        "truncated",
    );
    toc.as_object_mut().unwrap().remove("orphanSlugsTotal");
    done(lines.join("\n"), json!({"toc":toc}))
}
