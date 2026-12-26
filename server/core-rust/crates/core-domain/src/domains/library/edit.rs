use super::{wiki::*, *};
use regex::Regex;
use serde_json::json;
use std::sync::LazyLock;
use uuid::Uuid;

pub fn uid() -> String {
    Uuid::new_v4().to_string()
}
pub fn stale() -> CoreError {
    error(409, "文档已变化，请刷新后重试")
}
fn overview(title: &str) -> String {
    if units(title) <= 194 {
        format!("{title} · 总览")
    } else {
        title.to_owned()
    }
}
fn unique(base: String, used: impl Fn(&str) -> bool) -> String {
    if !used(&base) {
        return base;
    }
    let short = clip(&base, 58);
    for n in 2.. {
        let s = format!("{short}-{n}");
        if !used(&s) {
            return s;
        }
    }
    unreachable!()
}
fn field<'a>(v: &'a Value, default: &'a str) -> &'a str {
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default)
}
fn secret(policy: &dyn Policy, body: &Value, fields: &[(&str, &str)]) -> Result<()> {
    for (key, label) in fields {
        if policy.looks_secret(string(&body[key])) {
            return Err(error(
                400,
                format!("{label}包含疑似密钥或凭据，已拒绝写入；请使用 nex secret 管理凭据"),
            ));
        }
    }
    Ok(())
}
fn level(book: &Book, page: &Page, policy: &dyn Policy, actor: &str) -> String {
    static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("关于我|个人档案|个人资料|个人偏好|个人隐私|个人日记|私人笔记|家庭成员|家庭关系|亲属|体检|病历|健康档案|财务|资产|收入|银行|账单|账号|密码|证件|身份证|护照").unwrap()
    });
    if actor == "nexagent-matters"
        || book.project_key.is_some()
        || book.cover.as_deref() == Some("me")
        || PRIVATE.is_match(&page.title)
        || !policy
            .sensitive_words(&format!("{}\n{}", page.title, page.content))
            .is_empty()
    {
        "L3"
    } else {
        "L1"
    }
    .to_owned()
}
pub fn allocate(books: &[Book], title: &str, provided: &str) -> Result<String> {
    let base = slug(
        if provided.trim().is_empty() {
            title
        } else {
            provided
        },
        "book",
    );
    let used = |s: &str| books.iter().any(|b| !b.legacy && b.slug == s);
    if used(&base) && !provided.trim().is_empty() {
        return Err(error(400, format!("知识库标识「{base}」已存在")));
    }
    if books
        .iter()
        .any(|b| !b.legacy && b.title.trim().to_lowercase() == title.to_lowercase())
    {
        return Err(error(400, format!("知识库「{title}」已存在")));
    }
    Ok(unique(base, used))
}
pub fn empty_book(books: &[Book], title: &str, provided: &str) -> Result<Book> {
    Ok(Book {
        id: uid(),
        title: title.into(),
        slug: allocate(books, title, provided)?,
        scope: "workspace".into(),
        version: 1,
        ..Book::default()
    })
}
pub fn create_book(
    books: &[Book],
    body: &Value,
    actor: &str,
    at: i64,
    policy: &dyn Policy,
) -> Result<Book> {
    secret(
        policy,
        body,
        &[
            ("title", "知识库书名"),
            ("slug", "知识库标识"),
            ("description", "知识库简介"),
            ("indexContent", "索引页正文"),
        ],
    )?;
    let title = text(&body["title"], 200)?;
    let mut b = empty_book(books, title, string(&body["slug"]))?;
    b.description = clip(string(&body["description"]).trim(), 500).into();
    b.cover = body["cover"]
        .as_str()
        .filter(|s| cover_valid(s))
        .map(String::from);
    let summary = if b.description.is_empty() {
        format!("{title} 索引页")
    } else {
        b.description.clone()
    };
    let content = field(&body["indexContent"], &format!("# {title}")).to_owned();
    if units(&content) > 50000 || content.contains('\0') {
        return Err(CoreError::Invalid);
    }
    let mut page = Page {
        id: uid(),
        title: overview(title),
        content,
        summary: clip(&summary, 300).into(),
        slug: "index".into(),
        version: 1,
        created_at: at,
        updated_at: at,
        source: json!({"actor":actor,"callId":null,"kind":"wiki"}),
        ..Default::default()
    };
    page.access_level = level(&b, &page, policy, actor);
    b.index_document_id = Some(page.id.clone());
    b.pages.push(page);
    Ok(b)
}
pub fn decision(page: &Page) -> bool {
    page.source["generatedBy"] == "nexagent-decisions"
        || page.source["origin"] == "nexagent-decisions"
        || page.id.starts_with("nexagent-")
}
pub fn check_version(body: &Value, version: i64, kind: &str) -> Result<()> {
    if body["expectedVersion"].is_number()
        && body["expectedVersion"].as_f64() != Some(version as f64)
    {
        let msg = match kind {
            "book" => format!("知识库版本已变化（当前 v{version}）"),
            "page" => format!("页面版本已变化（当前 v{version}）"),
            _ => format!("页面版本已变化（当前 v{version}，请先读取后再更新）"),
        };
        return Err(error(409, msg));
    }
    Ok(())
}
pub fn edit_page(
    b: &mut Book,
    books: &[Book],
    op: &str,
    body: &Value,
    actor: &str,
    at: i64,
    policy: &dyn Policy,
) -> Result<usize> {
    let create = op == "create-page";
    let edit = op == "update-book";
    secret(
        policy,
        body,
        &[
            (
                "title",
                if edit {
                    "知识库书名"
                } else {
                    "页面标题"
                },
            ),
            ("slug", "页面标识"),
            ("summary", "页面摘要"),
            ("content", "知识库正文"),
        ],
    )?;
    let mut page = if create {
        let title = text(&body["title"], 200)?;
        let is_index = body["isIndex"] == true;
        let key = slug(
            field(&body["slug"], if is_index { "index" } else { title }),
            "page",
        );
        let used = |s: &str| b.pages.iter().any(|p| p.slug == s);
        if used(&key) && (is_index || !string(&body["slug"]).trim().is_empty()) {
            return Err(error(
                400,
                format!(
                    "知识库「{}」中已存在页面「{key}」，请使用 update 更新",
                    b.title
                ),
            ));
        }
        let order = if is_index {
            0
        } else {
            b.pages
                .iter()
                .map(|p| p.page_order)
                .max()
                .unwrap_or(0)
                .checked_add(10)
                .ok_or(CoreError::Invalid)?
        };
        let mut p = Page {
            id: uid(),
            slug: unique(key, used),
            title: title.into(),
            content: text(&body["content"], 50000)?.into(),
            created_at: at,
            page_order: order,
            ..Default::default()
        };
        if is_index || b.index_document_id.is_none() {
            b.index_document_id = Some(p.id.clone())
        }
        p.access_level = level(b, &p, policy, actor);
        p
    } else {
        let key = if edit {
            b.index_document_id.as_deref().ok_or_else(stale)?
        } else {
            string(&body["page"])
        };
        let mut p = b.pages[b.resolve(
            key,
            matches!(string(&body["targetKind"]), "book" | "legacy_doc"),
        )?]
        .clone();
        if decision(&p) {
            return Err(error(
                400,
                "自动生成的项目决定文档为系统聚合视图，不支持通过知识库通用编辑修改",
            ));
        }
        check_version(body, p.version, "update")?;
        if edit {
            if body.get("cover").is_some() && !cover_valid(string(&body["cover"])) {
                return Err(error(400, "封面无效"));
            }
            b.cover = Some(
                body["cover"]
                    .as_str()
                    .or(b.cover.as_deref())
                    .unwrap_or_else(|| cover(&b.title, &b.id))
                    .into(),
            );
            let title = if body.get("title").is_some() {
                text(&body["title"], 200)?
            } else {
                &b.title
            }
            .to_owned();
            if books.iter().any(|o| {
                !o.legacy && o.id != b.id && o.title.to_lowercase() == title.to_lowercase()
            }) {
                return Err(error(400, format!("知识库「{title}」已存在")));
            }
            if p.title == format!("{} · 总览", b.title) {
                p.title = overview(&title)
            } else if p.title == b.title {
                p.title = title.clone()
            }
            if p.content == format!("# {}", b.title)
                || body["content"]
                    .as_str()
                    .is_some_and(|s| s.trim().is_empty())
            {
                p.content = format!("# {title}")
            }
            b.title = title;
        } else if body["title"].is_string() {
            p.title = text(&body["title"], 200)?.into()
        }
        if body["content"].is_string() && (!edit || !string(&body["content"]).trim().is_empty()) {
            let content = text(&body["content"], 50000)?;
            let content = if actor == "nexagent-matters" {
                string(&body["content"])
            } else {
                content
            };
            if p.content != content {
                p.summary.clear()
            }
            p.content = content.into()
        }
        p
    };
    if !edit
        && b.pages
            .iter()
            .any(|p| p.id != page.id && p.title.trim().to_lowercase() == page.title.to_lowercase())
    {
        return Err(error(
            400,
            format!(
                "知识库「{}」中已存在同名页面「{}」{}",
                b.title,
                page.title,
                if create {
                    "，请使用 update 更新"
                } else {
                    ""
                }
            ),
        ));
    }
    if !edit && let Some(t) = body["summary"].as_str() {
        page.summary = clip(t.trim(), 300).to_owned()
    }
    if !edit && let Some(order) = body["order"].as_f64() {
        if order.abs() > 9007199254740991.0 {
            return Err(CoreError::Invalid);
        }
        page.page_order = (order + 0.5).floor() as i64
    }
    page.version += 1;
    page.updated_at = at;
    page.source = json!({"actor":actor,"callId":null,"kind":"wiki"});
    let i = b
        .pages
        .iter()
        .position(|p| p.id == page.id)
        .unwrap_or(b.pages.len());
    if create {
        b.pages.push(page)
    } else {
        b.pages[i] = page
    }
    b.version += 1;
    Ok(i)
}
pub fn shares<'a>(
    books: &'a [Book],
    body: &Value,
    write: bool,
    policy: &dyn Policy,
) -> Result<(&'a Page, Value)> {
    let id = text(body.get("documentId").unwrap_or(&body["ref"]), 100)?;
    let id = id
        .strip_prefix("document:")
        .or_else(|| id.strip_prefix("memory:"))
        .unwrap_or(id);
    let page = books
        .iter()
        .flat_map(|b| &b.pages)
        .find(|p| p.id == id)
        .ok_or_else(|| error(404, "文档不存在或已删除"))?;
    let old = match page.access_level.as_str() {
        "L1" => "L1",
        "L2" => "L2",
        _ => "L3",
    };
    let target = if write {
        string(body.get("accessLevel").unwrap_or(&body["level"]))
            .trim()
            .to_uppercase()
    } else {
        old.to_owned()
    };
    if !matches!(target.as_str(), "L1" | "L2" | "L3") {
        return Err(error(400, "权限级别无效，请使用 L1、L2 或 L3"));
    }
    let words = policy.sensitive_words(&format!("{}\n{}", page.title, page.content));
    if target.as_str() < old && body["confirmed"] != true && !words.is_empty() {
        let quoted = words
            .iter()
            .take(3)
            .map(|w| format!("「{w}」"))
            .collect::<String>();
        return Err(error(409, format!("文档提到{quoted}，请确认后再放宽权限")));
    }
    Ok((
        page,
        json!({"documentId":id,"title":page.title,"accessLevel":target,"sensitiveWords":words}),
    ))
}
