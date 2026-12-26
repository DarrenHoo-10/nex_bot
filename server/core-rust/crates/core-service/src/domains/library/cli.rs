//! D24 binds the session key and the confirmed deletion to a live connection
//! generation. No approval information is read from the command's arguments.
use super::*;
pub struct CliContext<'a> {
    pub context: &'a WorkspaceContext,
    pub fence: &'a WriteFence,
    pub session: &'a str,
    pub public_group: bool,
    pub approved: Option<&'a Value>,
}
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
fn done(text: String, data: Value) -> Value {
    json!({"ok":true,"text":text,"data":data})
}
fn snapshot(b: &Book, key: &str) -> Result<Value> {
    if b.scope != "workspace" {
        return Err(error(
            403,
            "当前入口仅允许删除工作区共享知识库（scope=workspace）",
        ));
    }
    if !b.legacy && key.is_empty() {
        let mut ids = b.pages.iter().map(|p| &p.id).collect::<Vec<_>>();
        ids.sort();
        Ok(
            json!({"kind":"book","targetId":b.id,"bookId":b.id,"version":b.version,"pageIds":ids,"title":b.title,"detail":format!("将删除整本知识库「{}」（v{}，含 {} 篇页面）并清理检索索引。",b.title,b.version,b.pages.len())}),
        )
    } else {
        let p = &b.pages[b.resolve(key, false)?];
        Ok(
            json!({"kind":if b.legacy{"legacy_doc"}else{"page"},"targetId":p.id,"bookId":(!b.legacy).then_some(&b.id),"version":p.version,"title":p.title,"detail":format!("将删除知识库「{}」中的页面「{}」（v{}，{} 字符）并清理检索索引。",b.title,p.title,p.version,units(&p.content))}),
        )
    }
}
fn int(v: &Value, name: &str) -> Result<Option<i64>> {
    if v.is_null() || v == "" {
        return Ok(None);
    }
    v.as_i64()
        .or_else(|| v.as_str()?.trim().parse::<i64>().ok())
        .filter(|n| n.unsigned_abs() <= 9007199254740991)
        .map(Some)
        .ok_or_else(|| error(400, format!("参数 {name} 必须为整数")))
}
pub async fn kb(
    state: &AppState,
    call: CliContext<'_>,
    command: &str,
    args: &Value,
) -> Result<Value> {
    if call.public_group {
        return Ok(json!({"ok":false,"error":"含外部 Bot 的群协作不能访问私人记忆和知识库"}));
    }
    if !matches!(call.context.principal(), Principal::Device(_)) || call.session.is_empty() {
        return Err(CoreError::Forbidden);
    }
    match execute(state, call, command, args).await {
        Err(CoreError::Legacy { message, .. }) => Ok(json!({"ok":false,"error":message})),
        res => res,
    }
}
async fn execute(
    state: &AppState,
    call: CliContext<'_>,
    command: &str,
    args: &Value,
) -> Result<Value> {
    let svc = state.service::<Services>()?;
    let key = string(&args["book"]).trim();
    let page = string(&args["page"]).trim();
    let query = string(&args["query"]).trim();
    let inv = svc.inventory(state, call.context).await?;
    if command == "list" {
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
                call.context,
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
    if command != "create-book" && key.is_empty() {
        return Err(error(400, format!("用法: nex kb {command} <知识库>")));
    }
    if matches!(command, "toc" | "links" | "read") {
        let b = find_book(&inv.books, key, "")?
            .ok_or_else(|| error(400, format!("未找到知识库「{key}」")))?;
        if command == "read" {
            let i = b.resolve(page, false)?;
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
        let mut toc = b.toc();
        let mut lines = vec![format!(
            "知识库: 「{}」 ({}) · {} 页 · {} 字",
            b.title,
            b.slug,
            b.pages.len(),
            toc["book"]["totalChars"]
        )];
        if command == "toc" {
            if !b.description.is_empty() {
                lines.push(format!("简介: {}", b.description))
            }
            for p in array(&toc["pages"]).iter().take(250) {
                lines.push(format!(
                    "  - {}{} · {} (v{}, {}字, 出链{}/反链{}) {}",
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
                    p["backLinkCount"],
                    string(&p["summary"])
                ))
            }
        }
        lines.push(format!(
            "未解析双链: {} 处",
            array(&toc["brokenLinks"]).len()
        ));
        for v in array(&toc["brokenLinks"]).iter().take(50) {
            lines.push(format!(
                "  - {} -> [[{}]]",
                string(&v["fromSlug"]),
                string(&v["target"])
            ))
        }
        lines.push(format!(
            "无反链孤立页: {} 页",
            array(&toc["orphanSlugs"]).len()
        ));
        compact(
            &mut toc,
            &["pages", "brokenLinks", "orphanSlugs"],
            250,
            "truncated",
        );
        return Ok(done(lines.join("\n"), json!({"toc":toc})));
    }
    let op = match command {
        "create-book" => "create-book",
        "create" => "create-page",
        "update" => "update-page",
        "delete" => "delete",
        _ => return Err(error(400, format!("未知的知识库子命令: {command}"))),
    };
    if command.starts_with("create") && args["scope"] == "bot" {
        return Err(error(400, "CLI 暂不支持 --scope bot，请使用 workspace"));
    }
    let mut body =
        json!({"book":key,"page":page,"isIndex":args["index"]==true||args["isIndex"]==true});
    for k in ["title", "description", "slug", "summary", "cover"] {
        if args[k].is_string() {
            body[k] = args[k].clone()
        }
    }
    if let Some(s) = ["body", "content", "text"]
        .iter()
        .find_map(|k| args[k].as_str())
    {
        body[if command == "create-book" {
            "indexContent"
        } else {
            "content"
        }] = json!(s)
    }
    for (dst, key) in [("order", "order"), ("expectedVersion", "version")] {
        if let Some(n) = int(args.get(dst).unwrap_or(&args[key]), key)? {
            body[dst] = json!(n)
        }
    }
    let mut tx = state.store()?.write(call.context, call.fence).await?;
    let current = svc.write(&mut tx).await?;
    let mut deleted = None;
    if command == "delete" {
        let b = find_book(&current.books, key, "")?.ok_or_else(edit::stale)?;
        let preview = snapshot(b, page)?;
        if body["expectedVersion"].is_number() && body["expectedVersion"] != preview["version"] {
            return Err(error(
                409,
                format!("目标版本已变化（当前 v{}）", preview["version"]),
            ));
        }
        let Some(approved) = call.approved else {
            return Ok(json!({"ok":false,"confirmation":preview}));
        };
        if approved != &preview {
            return Err(error(
                409,
                "审批期间页面版本已发生变化，已中止删除，请重新发起确认",
            ));
        }
        body["expectedVersion"] = preview["version"].clone();
        deleted = Some(preview)
    }
    let actor = format!("cli-session:{}", call.session);
    let result = tx
        .library_edit(
            &current,
            &*svc.memory,
            Edit {
                op,
                body: &body,
                actor: &actor,
                at: now(state)?,
            },
        )
        .await?;
    tx.commit().await?;
    if let Some(d) = deleted {
        let mut data = result.http;
        data["title"] = d["title"].clone();
        data["deleted"] = json!(true);
        return Ok(done(
            format!(
                "已删除知识库{}「{}」",
                if data["kind"] == "page" { "页面" } else { "" },
                string(&d["title"])
            ),
            data,
        ));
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
    if args["syncEmbed"] == true || args["sync"] == true {
        let _ = worker::sync_page(state, &svc, call.context, call.fence, &p.id).await;
    }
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
    Ok(done(message, data))
}
