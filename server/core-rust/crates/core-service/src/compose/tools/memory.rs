//! Only broker fields go through normalization. The ledger supplies task,
//! bot, audience, approval and write identity at dispatch.
use super::*;
use crate::domains::memory::retrieval_input;
use core_domain::domains::memory::{self as d27, Filter, Pool, Reader, Row, error, string};
use core_domain::domains::runtime::source::Source;

const OWNER: &str = "local-owner";

pub(super) const ENTRIES: &[Entry] = &[
    Entry {
        name: "memory.find",
        scope: Task,
        gate: Direct,
        handler: Handler::Find,
    },
    local("memory.open", Task, Direct, run),
    local("memory.source", Task, Direct, run),
    local("memory.save", Task, Direct, run),
    local("memory.access", Task, Direct, run),
    local("memory.write", Task, Direct, run),
    Entry {
        name: "memory.reflect",
        scope: Task,
        gate: Direct,
        handler: Handler::Reflect,
    },
    local("memory.core.update", Task, Direct, run),
    local("memory.topic", Task, Direct, run),
    local("memory.delete", Task, ToolGate::Standard, run),
];

use core_domain::domains::library::wiki::{fence, text, units};
fn key(s: &str) -> &str {
    s.strip_prefix("memory:")
        .or_else(|| s.strip_prefix("personal:"))
        .unwrap_or(s)
}
fn exact(s: &str) -> Option<&str> {
    s.split_once(':')
        .filter(|(_, id)| !id.is_empty() && !id.contains(char::is_whitespace))
        .map(|(p, _)| p)
}
fn number(v: &Value) -> Option<u64> {
    v.as_u64().filter(|n| *n <= 9_007_199_254_740_991)
}
fn only(args: &Value, names: &[&str]) -> Value {
    Value::Object(
        names
            .iter()
            .filter_map(|k| args.get(k).map(|v| ((*k).to_owned(), v.clone())))
            .collect(),
    )
}

const OPEN: &str = "这是记忆或档案标识，请改用 memory.open(ref) 打开正文";
const PROJECT: &str = "按项目查找请改用 memory.find(query, project)";
fn find_args(args: &Value) -> Result<Value> {
    if args.get("ref").is_some() {
        return Err(error(
            "memory.find 用于按问题查找；按标识打开正文请用 memory.open(ref)，看原话请用 memory.source(ref)",
        ));
    }
    let q = text(&args["query"], 200)?;
    match exact(q) {
        Some("memory" | "episode" | "personal") => return Err(error(OPEN)),
        Some("message" | "entry") => {
            return Err(error(
                "这是原文或运行记录标识，请改用 memory.source(ref) 查看原文",
            ));
        }
        _ => {}
    }
    let (project, query) = if !args["project"].is_null() && args["project"] != "" {
        let project = text(&args["project"], 100)?;
        if project.contains(char::is_whitespace) {
            return Err(error("project 参数不能包含空格"));
        }
        if q.starts_with("project:") {
            return Err(error("已传 project 参数，query 里不要重复写 project:"));
        }
        if q.encode_utf16().count() + project.encode_utf16().count() + 9 > 200 {
            return Err(error("查询过长，请控制在 200 字以内"));
        }
        (project, q)
    } else if let Some(rest) = q.strip_prefix("project:") {
        rest.split_once(char::is_whitespace)
            .ok_or_else(|| error("请提供项目名和查询内容"))?
    } else {
        return Ok(json!({"query":q}));
    };
    if project.is_empty() || query.trim().is_empty() {
        return Err(error("请提供项目名和查询内容"));
    }
    Ok(json!({"query":query.trim(),"project":project}))
}
fn read_args(args: &Value, source: bool) -> Result<Value> {
    let raw = &args["ref"];
    if raw.is_null() || raw.as_str().is_some_and(|s| s.trim().is_empty()) {
        return Err(error(if source {
            "memory.source 需要提供 ref（message:<id> 或 entry:<id>）"
        } else {
            "memory.open 需要提供 ref（如 memory:<id> 或 episode:<id>）"
        }));
    }
    let r = text(raw, if source { 200 } else { 100 })?;
    if r.starts_with("project:") {
        return Err(error(PROJECT));
    }
    let mut out = json!({"ref":r});
    if source {
        match exact(r) {
            Some("memory" | "episode" | "personal") => return Err(error(OPEN)),
            Some("entry") => {
                for k in ["offset", "limit"] {
                    if let Some(v) = args.get(k) {
                        let n = number(v).ok_or_else(|| error("分页参数无效"))?;
                        if k == "limit" && !(1..=100_000).contains(&n) {
                            return Err(error("limit 须为 1 到 100000 的整数"));
                        }
                        out[k] = json!(n);
                    }
                }
            }
            Some("message") if args.get("offset").is_some() || args.get("limit").is_some() => {
                return Err(error("分页仅支持 entry:<id> 原文查询"));
            }
            Some("message") => {}
            _ => {
                return Err(error(
                    "memory.source 只接受 message:<id> 或 entry:<id> 原文标识；打开记忆正文请用 memory.open(ref)，查找记忆请用 memory.find(query)",
                ));
            }
        }
    } else {
        if r.starts_with("message:") || r.starts_with("entry:") {
            return Err(error(
                "这是原文或运行记录标识，请改用 memory.source(ref) 查看原话",
            ));
        }
        if r.contains(char::is_whitespace) {
            return Err(error(
                "memory.open 只接受单条标识（memory:<id>、episode:<id> 或 id）；按问题查找请改用 memory.find(query)",
            ));
        }
        if args["toc"] == true {
            out["toc"] = json!(true)
        }
        for k in ["section", "chunk", "startLine", "endLine"] {
            if number(&args[k]).is_some_and(|n| n > 0) {
                out[k] = args[k].clone()
            }
        }
        if !string(args, "section").is_empty() {
            out["section"] = json!(d27::clip(string(args, "section"), 200))
        }
    }
    Ok(out)
}
pub(super) fn write_args(name: &str, args: &Value) -> Result<Value> {
    let deleting = name == "memory.delete";
    let access = name == "memory.access";
    if args.get("ref").is_some()
        && args.get("documentId").is_some()
        && string(args, "ref") != string(args, "documentId")
    {
        return Err(error("ref 和 documentId 不能同时指定不同值"));
    }
    if deleting && args.get("purge").is_some_and(|v| !v.is_boolean()) {
        return Err(error("purge 须为布尔值"));
    }
    let raw = args.get("ref").unwrap_or(&args["documentId"]);
    let mut out = only(args, &["expectedVersion"]);
    if !raw.is_null() && raw != "" {
        let r = text(raw, 200)?;
        let original = r.starts_with("message:") || r.starts_with("entry:");
        if access && (original || r.starts_with("episode:")) {
            return Err(error("memory.access 仅支持调整文档权限级别（memory:<id>）"));
        }
        if r.starts_with("episode:") {
            return Err(error(if deleting {
                "对话档案不支持删除"
            } else {
                "对话档案不支持修改；如需记录结论，请不传 ref 新记一条记忆"
            }));
        }
        if original {
            return Err(error(if deleting {
                "原文消息和运行记录不支持用 memory.delete 删除"
            } else {
                "原文消息和运行记录不支持修改"
            }));
        }
        if key(r).is_empty() {
            return Err(error("记忆标识无效"));
        }
        out["documentId"] = json!(key(r));
    } else if access || deleting {
        return Err(error(if access {
            "memory.access 需要提供 ref（文档标识 memory:<id> 或 id）"
        } else {
            "memory.delete 需要提供 ref（记忆标识）"
        }));
    }
    if deleting {
        out["purge"] = json!(args["purge"] == true);
        return Ok(out);
    }
    let level = if access {
        args.get("level").or(args.get("accessLevel"))
    } else {
        args.get("accessLevel").or(args.get("level"))
    };
    if access || level.is_some() {
        let level = level
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_ascii_uppercase();
        if !matches!(level.as_str(), "L1" | "L2" | "L3") {
            return Err(error(if access {
                "memory.access 需要提供有效的 level（L1、L2 或 L3）"
            } else {
                "权限级别无效，请使用 L1、L2 或 L3"
            }));
        }
        out["accessLevel"] = json!(level);
    }
    if !access {
        if args["scope"] == "context" && out["documentId"].is_string() {
            return Err(error("本会话工作笔记（scope=context）不能传 ref"));
        }
        if args
            .get("scope")
            .is_some_and(|v| v != "bot" && v != "workspace")
        {
            return Err(error("记忆范围无效"));
        }
        out["scope"] = json!(if args["scope"] == "workspace" {
            "workspace"
        } else {
            "bot"
        });
        out["title"] = json!(text(&args["title"], 200)?);
        out["content"] = json!(text(&args["content"], 50_000)?);
    }
    Ok(out)
}

fn normalize(name: &str, args: &Value) -> Result<Value> {
    match name {
        "memory.find" => find_args(args),
        "memory.open" | "memory.source" => read_args(args, name == "memory.source"),
        "memory.reflect" => Ok(json!({"query":text(&args["query"],1000)?})),
        "memory.write" if args["scope"] == "context" => {
            if args.get("content").is_some() {
                return Err(error(
                    "工作笔记已改为逐条更新，不再支持传 content 整篇覆盖或 expectedVersion。请改传 changes 数组",
                ));
            }
            if !args["changes"].as_array().is_some_and(|v| !v.is_empty()) {
                return Err(error(
                    "工作笔记更新必须提供非空数组 changes（不再使用 content 或 expectedVersion）",
                ));
            }
            Ok(only(args, &["scope", "changes"]))
        }
        "memory.save" | "memory.write" | "memory.delete" | "memory.access" => {
            write_args(name, args)
        }
        "memory.core.update" => {
            if args
                .get("scope")
                .is_some_and(|s| s != "bot" && s != "workspace")
            {
                return Err(error("核心记忆范围无效"));
            }
            if !args["patch"].is_object()
                || args["patch"].to_string().encode_utf16().count() > 20_000
            {
                return Err(error("核心记忆补丁无效"));
            }
            if args["scope"] != "workspace" && number(&args["expectedVersion"]).is_none() {
                return Err(error("核心记忆版本无效"));
            }
            Ok(only(args, &["scope", "patch", "expectedVersion", "quote"]))
        }
        "memory.topic" => {
            if !matches!(
                args["op"].as_str(),
                Some(
                    "tree"
                        | "access"
                        | "grant"
                        | "revoke"
                        | "resident"
                        | "group"
                        | "move"
                        | "rename"
                        | "merge"
                        | "revert"
                )
            ) {
                return Err(error(
                    "memory.topic 的 op 须为 tree、access、grant、revoke、resident、group、move、rename、merge 或 revert",
                ));
            }
            Ok(only(
                args,
                &[
                    "op", "topic", "topics", "name", "anchor", "aliases", "summary", "to", "into",
                    "moveId", "bot", "role", "quote", "on",
                ],
            ))
        }
        _ => Err(CoreError::Forbidden),
    }
}

// The tool counts UTF-16 units and returns complete lines. D26 search
// chunks have different boundaries and must not be used for open(chunk).
fn document(r: &Row, args: &Value) -> Result<Value> {
    let mut out = json!({"id":r.id,"ref":r.reference(),"documentId":r.id,"source":"文档","title":r.title,
        "version":r.version,"scope":r.extra["scope"],"updatedAt":r.updated,
        "accessLevel":r.extra["accessLevel"]});
    let body = r.content.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<_> = body.split('\n').collect();
    let mut blocks = Vec::new();
    let (mut start, mut size) = (0, 0);
    let mut stack: Vec<(usize, &str)> = Vec::new();
    let mut headings = vec![];
    let mut marker = None;
    for (i, line) in lines.iter().copied().enumerate() {
        let len = units(line);
        if i > start && size + 1 + len > 4000 {
            blocks.push((start, i));
            start = i;
            size = 0;
        }
        size += usize::from(i > start) + len;
        if let Some(mark) = fence(line) {
            match marker {
                None => marker = Some(mark),
                Some(open) if mark.starts_with(open) => marker = None,
                _ => {}
            }
            continue;
        }
        let trimmed = line.trim_start();
        let rest = trimmed.trim_start_matches('#');
        let level = trimmed.len() - rest.len();
        if marker.is_some()
            || line.len() - trimmed.len() > 3
            || !(1..=6).contains(&level)
            || !rest.starts_with(char::is_whitespace)
        {
            continue;
        }
        let title = rest.trim_end().trim_end_matches('#').trim();
        if title.is_empty() {
            continue;
        }
        if headings.is_empty() && i > 0 && lines[..i].iter().any(|l| !l.trim().is_empty()) {
            headings.push((0, "开头", "开头".to_owned()));
        }
        while stack.last().is_some_and(|(l, _)| *l >= level) {
            stack.pop();
        }
        stack.push((level, title));
        headings.push((
            i,
            title,
            stack
                .iter()
                .map(|(_, s)| *s)
                .collect::<Vec<_>>()
                .join(" > "),
        ));
    }
    blocks.push((start, lines.len()));
    let sections: Vec<Value> = headings
        .iter()
        .enumerate()
        .map(|(i, (start, title, path))| {
            let end = headings.get(i + 1).map_or(lines.len(), |h| h.0);
            json!({"index":i+1,"title":title,"headingPath":path,"startLine":start+1,
            "endLine":end,"chars":units(&lines[*start..end].join("\n"))})
        })
        .collect();
    let n = |k: &str| args[k].as_u64().map(|n| n as usize);
    if args["toc"] == true
        || !args["section"].is_null()
        || n("chunk").is_some()
        || n("startLine").is_some()
        || n("endLine").is_some()
        || blocks.len() > 1
        || !sections.is_empty()
    {
        out["totalChars"] = json!(units(&body));
        out["totalLines"] = json!(lines.len());
        out["totalChunks"] = json!(blocks.len());
    }
    let (first, end) = if args["toc"] == true {
        out["mode"] = json!("toc");
        out["sections"] = json!(sections);
        return Ok(out);
    } else if !args["section"].is_null() {
        let q = string(args, "section").to_lowercase();
        let index = n("section").or_else(|| q.parse().ok());
        let section = if let Some(index) = index {
            sections.get(index.wrapping_sub(1))
        } else {
            let matches = |s: &&Value, partial: bool| {
                ["title", "headingPath"].iter().any(|k| {
                    let title = string(s, k).to_lowercase();
                    if partial {
                        title.contains(&q)
                    } else {
                        title == q
                    }
                })
            };
            sections
                .iter()
                .find(|s| matches(s, false))
                .or_else(|| sections.iter().find(|s| matches(s, true)))
        }
        .ok_or_else(|| {
            error(if sections.is_empty() {
                "该文档没有章节标题，请改用 chunk 或 startLine/endLine 拉取"
            } else {
                "未找到章节"
            })
        })?;
        out["mode"] = json!("section");
        out["section"] = section.clone();
        (
            section["startLine"].as_u64().ok_or(CoreError::Internal)? as usize - 1,
            section["endLine"].as_u64().ok_or(CoreError::Internal)? as usize,
        )
    } else if let Some(chunk) = n("chunk") {
        out["mode"] = json!("chunk");
        out["chunk"] = json!(chunk);
        *blocks
            .get(chunk.wrapping_sub(1))
            .ok_or_else(|| error(format!("chunk 超出范围（有效范围：1-{}）", blocks.len())))?
    } else if n("startLine").is_some() || n("endLine").is_some() {
        out["mode"] = json!("lines");
        let first = n("startLine").unwrap_or(1).saturating_sub(1);
        let end = n("endLine").unwrap_or(lines.len()).min(lines.len());
        if first >= end {
            return Err(error(format!("行号范围无效（文档共 {} 行）", lines.len())));
        }
        (first, end)
    } else {
        if !sections.is_empty() {
            out["sections"] = json!(sections)
        }
        out["content"] = json!(r.content);
        return Ok(out);
    };
    out["startLine"] = json!(first + 1);
    out["endLine"] = json!(end);
    out["content"] = json!(lines[first..end].join("\n"));
    Ok(out)
}

fn guard(source: Source, public: bool, name: &str, args: &Value) -> Result<()> {
    if matches!(
        source,
        Source::Group | Source::Unknown | Source::Finance | Source::ExternalBot
    ) {
        return Err(CoreError::Forbidden);
    }
    if public {
        match name {
            "memory.find" if args["project"].is_string() => {
                return Err(error("群聊中不能查询项目记忆"));
            }
            "memory.core.update" => return Err(CoreError::Forbidden),
            "memory.access" => {
                return Err(error(
                    "群聊里不能修改文档权限级别，请主人在私聊或 NexBot 里操作",
                ));
            }
            "memory.topic" => return Err(error("群聊中不能查看或调整记忆主题")),
            _ => {}
        }
    }
    Ok(())
}
fn note_access(source: Source, public: bool, deleting: bool) -> Result<()> {
    if public
        || matches!(
            source,
            Source::ChannelOwner | Source::ChannelOther | Source::Routine
        )
    {
        return Err(error(if deleting {
            "删除自动记忆或笔记目前只接受用户在 NexBot 里发消息提出的要求，请用户在 NexBot 里说"
        } else {
            "修改笔记目前只接受用户在 NexBot 里发消息提出的要求，请用户在 NexBot 里说"
        }));
    }
    Ok(())
}
struct BrokerReader<'a> {
    inner: Reader<'a>,
    local_notes: bool,
}
impl<'a> std::ops::Deref for BrokerReader<'a> {
    type Target = Reader<'a>;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}
async fn lookup(
    tx: &mut PgWrite,
    reader: &BrokerReader<'_>,
    id: &str,
    pool: Pool,
) -> Result<Option<Row>> {
    let ids = [id.to_owned()];
    let filter = Filter {
        ids: &ids,
        exact: true,
        all: pool != Pool::Note || reader.local_notes,
        unified: pool == Pool::Note && !reader.local_notes,
        ..Default::default()
    };
    Ok(tx
        .memory_rows(reader, pool, &filter, 1)
        .await?
        .pop()
        .filter(|r| in_scope(reader, r)))
}

fn in_scope(reader: &Reader<'_>, row: &Row) -> bool {
    row.pool != Pool::Document
        || row.extra["scope"] == "workspace"
        || row.extra["botId"] == reader.bot
}
fn evidence(r: &Row) -> Vec<String> {
    match r.pool {
        Pool::Episode => vec![r.reference()],
        Pool::Document => vec![format!("document:{}", r.id)],
        Pool::Message => vec![r.id.clone()],
        Pool::Memory => r.extra["refs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v["id"].as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}
async fn open(
    tx: &mut PgWrite,
    reader: &BrokerReader<'_>,
    task: &str,
    args: &Value,
) -> Result<Value> {
    let reference = string(args, "ref");
    let (key, pools): (&str, &[_]) = match reference.strip_prefix("episode:") {
        Some(id) => (id, &[Pool::Episode]),
        None => (key(reference), &[Pool::Document, Pool::Memory, Pool::Note]),
    };
    for &pool in pools {
        if pool == Pool::Memory && !tx.memory_enabled(reader.owner, reader.bot).await? {
            continue;
        }
        let Some(row) = lookup(tx, reader, key, pool).await? else {
            continue;
        };
        if pool == Pool::Document {
            let out = document(&row, args)?;
            tx.memory_tool_evidence(task, &evidence(&row)).await?;
            return Ok(out);
        }
        let mut item = only(
            &row.item(),
            &[
                "id",
                "kind",
                "scope",
                "projectKey",
                "title",
                "content",
                "version",
                "updatedAt",
            ],
        );
        item["ref"] = json!(if pool == Pool::Episode {
            row.reference()
        } else {
            format!("memory:{}", row.id)
        });
        item["source"] = json!(match pool {
            Pool::Episode => "对话档案",
            Pool::Note => "笔记",
            Pool::Memory => "助手记忆",
            Pool::Document => "文档",
            Pool::Message => return Err(CoreError::Invalid),
        });
        if pool == Pool::Memory {
            item["refs"] = row.extra["refs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| r["id"].as_str())
                .map(|s| {
                    if s.starts_with("episode:") {
                        json!(s)
                    } else {
                        json!(format!("message:{s}"))
                    }
                })
                .collect::<Vec<_>>()
                .into();
        }
        tx.memory_tool_evidence(task, &evidence(&row)).await?;
        return Ok(item);
    }
    Err(error("没有这条记忆"))
}

fn message(r: &Row) -> Value {
    json!({"id":r.id,"role":r.title,"kind":"message","content":r.content,"created_at":r.updated})
}
fn hit(r: &Row, q: &str, zone: &core_domain::zone::Zone) -> Result<Value> {
    let (prefix, source) = match r.pool {
        Pool::Episode => ("episode", "对话档案"),
        Pool::Note => ("memory", "笔记"),
        Pool::Memory => ("memory", "助手记忆"),
        Pool::Document => ("memory", "文档"),
        Pool::Message => return Err(CoreError::Invalid),
    };
    let mut v = json!({"ref":format!("{prefix}:{}",r.id),"title":r.title,
        "date":zone.local_date(r.updated)?.to_string(),"source":source,
        "conclusion":d27::clip(d27::conclusion(r),160)});
    if r.pool == Pool::Document {
        let chunks = core_domain::domains::library::chunks::chunks(&r.content);
        let fields: Vec<_> = chunks
            .iter()
            .map(|c| (c.heading.as_str(), c.content.as_str()))
            .collect();
        let mut matches = Vec::new();
        for (index, _) in d27::lexical(q, &fields, 2).into_iter().take(3) {
            let c = &chunks[index];
            matches.push(
                json!({"location":format!("{} 第 {}–{} 行",c.heading,c.start,c.end).trim(),
                "excerpt":d27::clip(&c.content,800)}),
            );
        }
        if let Some(first) = matches.first() {
            v["location"] = first["location"].clone();
            v["excerpt"] = first["excerpt"].clone();
            v["matches"] = json!(matches);
        } else {
            v["excerpt"] = json!(d27::clip(&r.content, 800));
        }
    }
    Ok(v)
}
async fn find_lexical(
    tx: &mut PgWrite,
    reader: &BrokerReader<'_>,
    task: &str,
    args: &Value,
    zone: &core_domain::zone::Zone,
) -> Result<Value> {
    let query = string(args, "query");
    let project = args["project"].as_str();
    let enabled = tx.memory_enabled(reader.owner, reader.bot).await?;
    let mut groups = Vec::new();
    let mut msg_rows = Vec::new();
    if let Some(project) = project {
        if !reader.local_notes {
            return Err(CoreError::Forbidden);
        }
        let mut pages = tx.memory_project_pages(reader, project, query).await?;
        pages.retain(|row| in_scope(reader, row));
        groups.push(pages);
        groups.push(
            tx.memory_rows(
                reader,
                Pool::Note,
                &Filter {
                    query: Some(query),
                    project: Some(project),
                    project_only: true,
                    ..Default::default()
                },
                200,
            )
            .await?,
        );
    } else {
        let scoped_ids = tx
            .memory_tool_scoped_document_ids(reader, query, 200)
            .await?;
        let mut docs = if scoped_ids.is_empty() {
            Vec::new()
        } else {
            tx.memory_rows(
                reader,
                Pool::Document,
                &Filter {
                    ids: &scoped_ids,
                    ..Default::default()
                },
                200,
            )
            .await?
        };
        docs.retain(|row| in_scope(reader, row));
        groups.push(docs);
        if !reader.public && reader.search_allowed {
            groups.push(
                tx.memory_rows(
                    reader,
                    Pool::Note,
                    &Filter {
                        query: Some(query),
                        all: reader.local_notes,
                        unified: !reader.local_notes,
                        ..Default::default()
                    },
                    200,
                )
                .await?,
            );
        }
        if enabled && reader.search_allowed {
            groups.push(
                tx.memory_rows(
                    reader,
                    Pool::Memory,
                    &Filter {
                        query: Some(query),
                        ..Default::default()
                    },
                    200,
                )
                .await?,
            );
        }
        if reader.search_allowed {
            groups.push(
                tx.memory_rows(
                    reader,
                    Pool::Episode,
                    &Filter {
                        query: Some(query),
                        ..Default::default()
                    },
                    200,
                )
                .await?,
            );
            msg_rows = tx
                .memory_rows(
                    reader,
                    Pool::Message,
                    &Filter {
                        query: Some(query),
                        ..Default::default()
                    },
                    64,
                )
                .await?;
        }
    }
    let mut ranked = fuse_routes(groups, query, None, &[], false);
    complete_hits(&mut ranked, None);
    ranked.truncate(5);
    let mut hits = Vec::new();
    let mut messages = Vec::new();
    let mut refs = Vec::new();
    for item in &ranked {
        refs.extend(evidence(&item.row));
        hits.push(hit(&item.row, query, zone)?);
    }
    if project.is_none() && !msg_rows.is_empty() {
        let fields: Vec<_> = msg_rows
            .iter()
            .map(|r| (r.title.as_str(), r.content.as_str()))
            .collect();
        for (index, _) in d27::lexical(query, &fields, 4).into_iter().take(10) {
            let r = &msg_rows[index];
            refs.extend(evidence(r));
            messages.push(message(r));
        }
    }
    tx.memory_tool_evidence(task, &refs).await?;
    Ok(if let Some(project) = project {
        json!({"project":{"name":project,"source":"编码代理的项目记忆（只读）","items":hits}})
    } else {
        json!({"hits":hits,"messages":messages,"hint":"用 memory.open(ref) 打开正文，memory.source(ref) 查看原文。"})
    })
}

async fn note_or_automatic(
    tx: &mut PgWrite,
    reader: &BrokerReader<'_>,
    source: Source,
    args: &Value,
    task: &str,
    deleting: bool,
) -> Result<Value> {
    note_access(source, reader.public || !reader.local_notes, deleting)?;
    if !reader.search_allowed {
        return Err(CoreError::Forbidden);
    }
    let id = string(args, "documentId");
    let version = args
        .get("expectedVersion")
        .map(|v| {
            v.as_i64()
                .filter(|n| *n >= 1)
                .ok_or_else(|| error("记忆版本已变化"))
        })
        .transpose()?;
    if let Some(row) = lookup(tx, reader, id, Pool::Note).await? {
        if version.is_some_and(|v| v != row.version) {
            return Err(error("记忆版本已变化"));
        }
        let mut data = json!({"id":id,"expectedVersion":row.version});
        if deleting {
            return tx.memory_tool_note(reader, task, "delete", &data).await;
        }
        data["title"] = args["title"].clone();
        data["content"] = args["content"].clone();
        data["supersede"] = json!(true);
        let saved = tx.memory_tool_note(reader, task, "update", &data).await?;
        let item = &saved["item"];
        let id = item["id"].as_str().ok_or(CoreError::Internal)?;
        return Ok(json!({"saved":true,"id":id,"ref":format!("memory:{id}"),
            "supersededId":saved["supersededId"],"version":item["version"],"title":item["title"]}));
    }
    if deleting {
        // Owner deletion accepts titles. Broker deletion accepts only an
        // exact, currently visible ID owned by this assistant.
        let row = lookup(tx, reader, id, Pool::Memory)
            .await?
            .filter(|row| row.id == id && row.extra["botId"] == reader.bot)
            .ok_or_else(|| error("没有这条记忆"))?;
        if version.is_some_and(|v| v != row.version) {
            return Err(error("记忆版本已变化"));
        }
        let removed = tx
            .remove_automatic(reader.owner, id, Some(row.version), true)
            .await?;
        return Ok(json!({"deleted":true,"id":removed["id"]}));
    }
    if lookup(tx, reader, id, Pool::Memory).await?.is_some() {
        return Err(error(
            "自动记忆不支持用 memory.save 修改；可以不传 ref 新记一条，或用 memory.delete 删除",
        ));
    }
    Err(error("没有这条记忆"))
}

use core_store::ReadTx;
async fn write_document(
    tx: &mut PgWrite,
    reader: &BrokerReader<'_>,
    source: Source,
    op: &Operation,
    args: &Value,
) -> Result<Value> {
    let deleting = op.action == "memory.delete";
    let access = op.action == "memory.access";
    let id = string(args, "documentId");
    if !id.is_empty() {
        let Some(current) = lookup(tx, reader, id, Pool::Document).await? else {
            if access {
                return Err(error("文档不存在或已删除"));
            }
            return note_or_automatic(tx, reader, source, args, &op.task, deleting).await;
        };
        if reader.public && !tx.memory_public_writer(id).await? {
            return Err(error(
                "群聊中不能修改主人的文档，请主人在私聊或 NexBot 里处理",
            ));
        }
        if access {
            return tx
                .memory_tool_access(reader, op, &current, string(args, "accessLevel"))
                .await;
        }
        if args["expectedVersion"].as_i64() != Some(current.version) {
            return Err(error("记忆版本已变化"));
        }
        if deleting {
            tx.memory_tool_delete(reader.owner, id, current.version)
                .await?;
            return Ok(json!({"deleted":true}));
        }
        if current.extra["generated"] == true || id.starts_with("nexagent-") {
            return Err(error("自动生成的项目决定文档不支持通过通用编辑修改"));
        }
    } else if deleting
        || access
        || args
            .get("expectedVersion")
            .is_some_and(|v| v.as_i64() != Some(0))
    {
        return Err(error("记忆版本无效"));
    }
    tx.memory_tool_document(reader, args, &op.call_id).await
}

// Convert one-based broker patches into the D27 editor's versioned input.
// All selectors refer to the original list, even after earlier removals.
fn lines(original: &Value, patch: &Value, name: &str) -> Result<Value> {
    if patch.is_null() {
        return Ok(original.clone());
    }
    let list = original.as_array().ok_or(CoreError::Internal)?;
    let topics = name == "topics";
    let mut total = 0;
    for (k, v) in patch.as_object().ok_or_else(|| error("核心记忆补丁无效"))? {
        if !matches!(k.as_str(), "update" | "add" | "remove") {
            return Err(error(format!("{name}只支持 add、update、remove")));
        }
        total += v
            .as_array()
            .ok_or_else(|| error(format!("{name}.{k} 须为数组")))?
            .len();
    }
    if total > 60 {
        return Err(error(format!("{name}一次最多 60 处修改")));
    }
    let mut rows = list.clone();
    let mut touched = std::collections::HashSet::new();
    for op in ["update", "remove"] {
        for change in patch[op].as_array().into_iter().flatten() {
            let selector = change
                .get("index")
                .or_else(|| change.get("ref"))
                .unwrap_or(change);
            let position = if let Some(n) = number(selector) {
                n.checked_sub(1)
                    .and_then(|n| usize::try_from(n).ok())
                    .filter(|i| *i < list.len())
            } else if topics && selector.as_str().is_some_and(|s| !s.is_empty()) {
                list.iter().position(|v| v["ref"] == *selector)
            } else {
                None
            }
            .ok_or_else(|| {
                error(if topics {
                    "主题定位须含有效的 index 或 ref"
                } else {
                    "关于用户条目编号无效"
                })
            })?;
            if !touched.insert(position) {
                return Err(error("同一条目被多次修改"));
            }
            if op == "remove" {
                rows[position] = Value::Null
            } else if topics {
                for (field, target) in [("title", "title"), ("line", "line"), ("newRef", "ref")] {
                    if let Some(v) = change.get(field) {
                        rows[position][target] = v.clone()
                    }
                }
            } else {
                rows[position] = json!(text(&change["text"], 300)?);
            }
        }
    }
    rows.retain(|v| !v.is_null());
    for add in patch["add"].as_array().into_iter().flatten() {
        if topics {
            rows.push(add.clone())
        } else {
            let value = json!(
                text(add, 300)?
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            if !rows.contains(&value) {
                rows.push(value)
            }
        }
    }
    Ok(Value::Array(rows))
}
async fn core_update(
    tx: &mut PgWrite,
    reader: &Reader<'_>,
    task: &str,
    args: &Value,
) -> Result<Value> {
    let patch = &args["patch"];
    if args["scope"] == "workspace" {
        if patch.get("topics").is_some() {
            return Err(error("共享核心记忆只能修改「关于用户」（patch.about）"));
        }
        tx.memory_user_quote(reader.bot, task, string(args, "quote"))
            .await?;
    }
    if patch
        .as_object()
        .is_none_or(|p| p.keys().any(|s| !matches!(s.as_str(), "about" | "topics")))
    {
        return Err(error("patch 只支持 about 与 topics"));
    }
    let old = tx.memory_core(reader.owner, reader.bot).await?;
    let scope = if args["scope"] == "workspace" {
        "workspace"
    } else {
        "bot"
    };
    let current = &old[scope];
    if scope == "bot" && args["expectedVersion"] != current["version"] {
        return Err(error("核心记忆已被更新，请按最新版本重新提交"));
    }
    let mut input = json!({"scope":scope,"botId":reader.bot,"version":current["version"]});
    for k in ["about", "topics"] {
        input[k] = lines(&current["content"][k], &patch[k], k)?;
    }
    let result = tx.save_memory_core(reader.owner, &input).await?;
    let v = &result[scope]["version"];
    Ok(
        json!({"scope":scope,"saved":true,"version":v,"changed":*v!=current["version"],"tokens":result["tokens"],"limit":result["limit"]}),
    )
}

fn run<'a>(_: &'a Workspace, tx: &'a mut PgWrite, c: ToolContext<'a>) -> Pending<'a, Value> {
    Box::pin(async move {
        tx.memory_tool_attempt(c.operation).await?;
        execute(
            tx,
            &c.bot,
            c.source,
            c.public || c.channel.is_some(),
            c.operation,
        )
        .await
    })
}
async fn execute(
    tx: &mut PgWrite,
    bot: &str,
    source: Source,
    public: bool,
    op: &Operation,
) -> Result<Value> {
    let name = op.action.as_str();
    let args = normalize(name, &json!(op.args))?;
    let search = tx.memory_tool_search_allowed(bot).await?;
    let mut reader = tx.task_memory_reader(OWNER, bot, &op.task, search).await?;
    reader.public |= public || matches!(source, Source::PublicTopic | Source::ChannelOther);
    guard(source, reader.public, name, &args)?;
    let local_notes = !reader.public
        && search
        && matches!(
            source,
            Source::OwnerChat | Source::PrivateTopic | Source::Delegated | Source::Job
        )
        && matches!(
            name,
            "memory.open" | "memory.write" | "memory.save" | "memory.delete"
        )
        && tx.memory_local_request(&op.task).await?;
    let reader = BrokerReader {
        inner: reader,
        local_notes,
    };
    match name {
        "memory.open" => open(tx, &reader, &op.task, &args).await,
        "memory.source" => {
            let Some(id) = string(&args, "ref").strip_prefix("message:") else {
                if !reader.search_allowed {
                    return Err(CoreError::Forbidden);
                }
                let id = string(&args, "ref")
                    .strip_prefix("entry:")
                    .ok_or(CoreError::Invalid)?;
                let messages = tx
                    .memory_entry(
                        bot,
                        id,
                        &op.task,
                        reader.public,
                        number(&args["offset"]),
                        number(&args["limit"]),
                    )
                    .await?;
                return Ok(json!({"messages":messages,"documents":[],"episodes":[]}));
            };
            let messages: Vec<_> = lookup(tx, &reader, id, Pool::Message)
                .await?
                .as_ref()
                .map(message)
                .into_iter()
                .collect();
            if !messages.is_empty() {
                tx.memory_tool_evidence(&op.task, &[id.to_owned()]).await?;
            }
            Ok(json!({"messages":messages,"documents":[],"episodes":[]}))
        }
        "memory.core.update" => core_update(tx, &reader, &op.task, &args).await,
        "memory.write" if args["scope"] == "context" => {
            tx.memory_context_changes(
                bot,
                &op.task,
                &args["changes"],
                !reader.public && matches!(source, Source::OwnerChat | Source::PrivateTopic),
            )
            .await
        }
        "memory.topic" if !reader.search_allowed => Err(CoreError::Forbidden),
        "memory.topic" => tx.memory_topic_tool(&reader, &op.task, &args).await,
        "memory.delete" if args["purge"] == true => {
            let id = string(&args, "documentId");
            if let Some(doc) = lookup(tx, &reader, id, Pool::Document).await? {
                if reader.public && !tx.memory_public_writer(id).await? {
                    return Err(CoreError::Forbidden);
                }
                if args["expectedVersion"] != doc.version {
                    return Err(error("记忆版本已变化"));
                }
                tx.memory_tool_purge(&reader, id, &op.call_id).await
            } else {
                note_access(source, reader.public || !reader.local_notes, true)?;
                let row = lookup(tx, &reader, id, Pool::Note)
                    .await?
                    .ok_or_else(|| error("自动记忆不支持彻底清理，请用 memory.delete 删除"))?;
                if args
                    .get("expectedVersion")
                    .is_some_and(|v| *v != row.version)
                {
                    return Err(error("记忆版本已变化"));
                }
                tx.memory_tool_purge_note(&reader, id, &op.call_id).await
            }
        }
        "memory.save" | "memory.access" | "memory.write" | "memory.delete" => {
            write_document(tx, &reader, source, op, &args).await
        }
        _ => Err(CoreError::Forbidden),
    }
}

use crate::domains::memory::{Config, FindHit, Providers, Results, complete_hits, fuse_routes};
use core_domain::{access::WriteFence, domains::runtime::ToolRecheck};
use core_store::{
    Store, WriteTx,
    postgres::{PgStore, PgTx},
};
use std::collections::HashSet;
use tokio::time::Instant;

fn clone_operation(op: &Operation) -> Operation {
    Operation {
        call_id: op.call_id.clone(),
        task: op.task.clone(),
        action: op.action.clone(),
        args: op.args.clone(),
        hash: op.hash.clone(),
        target: op.target.clone(),
        version: op.version,
    }
}

fn merge_vector_winners(rows: &mut Vec<Row>, winners: Vec<Row>) {
    for winner in winners.into_iter().filter(Row::fresh) {
        if let Some(existing) = rows.iter_mut().find(|r| r.id == winner.id) {
            *existing = winner;
        } else {
            rows.push(winner);
        }
    }
}

async fn refresh_hits<M: Send>(
    tx: &mut PgTx<M>,
    reader: &BrokerReader<'_>,
    enabled: bool,
    project: Option<&str>,
    hits: &mut Vec<FindHit>,
) -> Result<()> {
    if hits.is_empty() {
        return Ok(());
    }
    let mut doc_ids = Vec::new();
    let mut note_ids = Vec::new();
    let mut mem_ids = Vec::new();
    let mut ep_ids = Vec::new();
    for item in hits.iter() {
        match item.row.pool {
            Pool::Document => doc_ids.push(item.row.id.clone()),
            Pool::Note => note_ids.push(item.row.id.clone()),
            Pool::Memory => mem_ids.push(item.row.id.clone()),
            Pool::Episode => ep_ids.push(item.row.id.clone()),
            Pool::Message => {}
        }
    }
    let mut live: HashMap<(&'static str, String), Row> = HashMap::new();
    if let Some(project) = project {
        if !reader.local_notes || reader.public || !reader.search_allowed {
            hits.clear();
            return Ok(());
        }
        if !doc_ids.is_empty() {
            let allowed: HashSet<String> = tx
                .memory_project_page_ids(reader, project)
                .await?
                .into_iter()
                .collect();
            let ids: Vec<String> = doc_ids
                .into_iter()
                .filter(|id| allowed.contains(id))
                .collect();
            if !ids.is_empty() {
                let rows = tx
                    .memory_rows(
                        reader,
                        Pool::Document,
                        &Filter {
                            unified: true,
                            ids: &ids,
                            ..Default::default()
                        },
                        ids.len() as i64,
                    )
                    .await?;
                for row in rows {
                    if in_scope(reader, &row) {
                        live.insert((row.pool.key(), row.id.clone()), row);
                    }
                }
            }
        }
        if !note_ids.is_empty() {
            let rows = tx
                .memory_rows(
                    reader,
                    Pool::Note,
                    &Filter {
                        ids: &note_ids,
                        project: Some(project),
                        project_only: true,
                        ..Default::default()
                    },
                    note_ids.len() as i64,
                )
                .await?;
            for row in rows {
                live.insert((row.pool.key(), row.id.clone()), row);
            }
        }
    } else {
        if !doc_ids.is_empty() {
            let rows = tx
                .memory_rows(
                    reader,
                    Pool::Document,
                    &Filter {
                        ids: &doc_ids,
                        ..Default::default()
                    },
                    doc_ids.len() as i64,
                )
                .await?;
            for row in rows {
                if in_scope(reader, &row) {
                    live.insert((row.pool.key(), row.id.clone()), row);
                }
            }
        }
        if !note_ids.is_empty() && !reader.public && reader.search_allowed {
            let rows = tx
                .memory_rows(
                    reader,
                    Pool::Note,
                    &Filter {
                        ids: &note_ids,
                        all: reader.local_notes,
                        unified: !reader.local_notes,
                        ..Default::default()
                    },
                    note_ids.len() as i64,
                )
                .await?;
            for row in rows {
                live.insert((row.pool.key(), row.id.clone()), row);
            }
        }
        if !mem_ids.is_empty() && enabled && reader.search_allowed {
            let rows = tx
                .memory_rows(
                    reader,
                    Pool::Memory,
                    &Filter {
                        ids: &mem_ids,
                        ..Default::default()
                    },
                    mem_ids.len() as i64,
                )
                .await?;
            for row in rows {
                live.insert((row.pool.key(), row.id.clone()), row);
            }
        }
        if !ep_ids.is_empty() && reader.search_allowed {
            let rows = tx
                .memory_rows(
                    reader,
                    Pool::Episode,
                    &Filter {
                        ids: &ep_ids,
                        ..Default::default()
                    },
                    ep_ids.len() as i64,
                )
                .await?;
            for row in rows {
                live.insert((row.pool.key(), row.id.clone()), row);
            }
        }
    }
    let mut verified = Vec::new();
    for mut item in hits.drain(..) {
        if let Some(row) = live.remove(&(item.row.pool.key(), item.row.id.clone()))
            && row.version == item.row.version
            && row.updated == item.row.updated
            && row.content == item.row.content
            && row.title == item.row.title
            && row.extra == item.row.extra
        {
            item.row = row;
            verified.push(item);
        }
    }
    *hits = verified;
    Ok(())
}

async fn refresh_messages<M: Send>(
    tx: &mut PgTx<M>,
    reader: &BrokerReader<'_>,
    messages: &mut Vec<Row>,
) -> Result<()> {
    if messages.is_empty() {
        return Ok(());
    }
    if !reader.search_allowed {
        messages.clear();
        return Ok(());
    }
    let ids: Vec<String> = messages.iter().map(|r| r.id.clone()).collect();
    let mut live: HashMap<String, Row> = tx
        .memory_rows(
            reader,
            Pool::Message,
            &Filter {
                ids: &ids,
                ..Default::default()
            },
            ids.len() as i64,
        )
        .await?
        .into_iter()
        .map(|r| (r.id.clone(), r))
        .collect();
    let mut verified = Vec::new();
    for msg in messages.drain(..) {
        if let Some(row) = live.remove(&msg.id)
            && row.updated == msg.updated
            && row.content == msg.content
            && row.title == msg.title
        {
            verified.push(row);
        }
    }
    *messages = verified;
    Ok(())
}

enum FindBinding {
    Memory {
        store: PgStore,
        config: Arc<Config>,
    },
    Store {
        store: PgStore,
        cipher: Arc<WorkspaceCipher>,
    },
}

impl FindBinding {
    fn store(&self) -> &PgStore {
        match self {
            Self::Memory { store, .. } | Self::Store { store, .. } => store,
        }
    }
}

struct FindScope {
    workspace: Workspace,
    fence: WriteFence,
    op: Operation,
    attempt: (String, Uuid),
}

fn find_dispatch(call_id: String, value: Result<Value>) -> Dispatch {
    let (outcome, result) = match value {
        Ok(answer) => (ToolOutcome::Succeeded, answer),
        Err(CoreError::Timeout | CoreError::UnknownEffect | CoreError::StaleFence) => {
            return Dispatch::Unknown;
        }
        Err(e) => {
            let public = e.public();
            (
                ToolOutcome::Failed,
                json!({"code": public.code, "error": public.message}),
            )
        }
    };
    Dispatch::Delivered(ToolResult {
        call_id,
        outcome,
        result,
        media: vec![],
    })
}

async fn find_local_fallback(w: &Workspace, tx: &mut PgWrite, op: &Operation) -> Result<Value> {
    w.recheck(tx, op).await?;
    if !matches!(
        tx.check_group_tool(&w.bridge(), &op.task, &op.action, &json!(op.args))
            .await?,
        core_store::domains::groups::ToolPermission::Allowed
    ) {
        return Err(CoreError::Forbidden);
    }
    let (bot, source, public, search_allowed, local_notes) =
        tx.memory_tool_find_actor(&op.task).await?;
    let args = normalize("memory.find", &json!(op.args))?;
    guard(source, public, "memory.find", &args)?;
    let reader = BrokerReader {
        inner: Reader {
            owner: OWNER,
            bot: &bot,
            public,
            search_allowed,
        },
        local_notes,
    };
    let output = find_lexical(
        tx,
        &reader,
        &op.task,
        &args,
        &core_domain::zone::Zone::parse(&w.zone)?,
    )
    .await?;
    let (_, masks) = tx.vault_mask_snapshot(&w.vault).await?;
    Ok(masks.mask_deep(&output).0)
}

async fn run_find(
    binding: &FindBinding,
    ctx: &WorkspaceContext,
    scope: &FindScope,
) -> Result<Value> {
    let store = binding.store();
    // Phase 1: short read transaction for live task authorization, argument
    // validation, Vault mask snapshot, and measured provider loading.
    let mut read = store.read(ctx).await?;
    scope.workspace.recheck(&mut read, &scope.op).await?;
    let (bot, source, public, search_allowed, local_notes) =
        read.memory_tool_find_actor(&scope.op.task).await?;
    let args = normalize("memory.find", &json!(scope.op.args))?;
    guard(source, public, "memory.find", &args)?;
    let query = string(&args, "query").to_owned();
    let project = args["project"].as_str().map(str::to_owned);
    if project.is_some() && !local_notes {
        return Err(CoreError::Forbidden);
    }
    let enabled = read.memory_enabled(OWNER, &bot).await?;
    let (_, initial_masks) = read.vault_mask_snapshot(&scope.workspace.vault).await?;
    let providers_res = match binding {
        FindBinding::Memory { store, config } => Providers::load(&mut read, OWNER, config)
            .await
            .map(|p| p.measured(store, ctx, &bot, "memory_find")),
        FindBinding::Store { store, cipher } => {
            Providers::configured(&mut read, OWNER, cipher, false)
                .await
                .map(|p| p.measured(store, ctx, &bot, "memory_find"))
        }
    };
    let providers = match providers_res {
        Ok(p) => p,
        Err(CoreError::Legacy { .. } | CoreError::Invalid) => Providers::default(),
        Err(e) => return Err(e),
    };
    drop(read);

    // Phase 2: optional query embedding outside any database transaction.
    let start = Instant::now();
    let deadline = start + Duration::from_secs(4);
    let utf: Vec<u16> = query.encode_utf16().collect();
    let clipped = String::from_utf16_lossy(&utf[utf.len().saturating_sub(2000)..]);
    let safe = retrieval_input::query_allowed(&initial_masks, &query);
    let mut vector = None;
    if safe
        && providers.model().is_some()
        && let Ok(Ok(Some(mut vectors))) = Providers::timeout_at(
            start + Duration::from_secs(2),
            d27::Retrieval::embed(&providers, std::slice::from_ref(&clipped)),
        )
        .await
    {
        vector = vectors.pop();
    }

    // Phase 3a: bounded scoped candidate reads on fresh read snapshots.
    let mut groups = Vec::new();
    let mut members = Vec::new();
    let mut msg_candidates = Vec::new();
    {
        let reader = Reader {
            owner: OWNER,
            bot: &bot,
            public,
            search_allowed,
        };
        let model = vector.as_ref().map(|v| (v.model.as_str(), v.values.len()));
        if let Some(project_key) = project.as_deref() {
            let doc_vec_ids = if let Some(v) = &vector {
                store
                    .read(ctx)
                    .await?
                    .memory_tool_document_vector_ids(&reader, v, Some(project_key))
                    .await?
            } else {
                Vec::new()
            };
            let note_filter = Filter {
                project: Some(project_key),
                project_only: true,
                query: Some(&query),
                model,
                ..Default::default()
            };
            let note_vec_ids = if let Some(v) = &vector {
                store
                    .read(ctx)
                    .await?
                    .memory_vector_ids(&reader, Pool::Note, &note_filter, v)
                    .await?
            } else {
                Vec::new()
            };
            let mut tx = store.read(ctx).await?;
            let project_ids = tx.memory_project_page_ids(&reader, project_key).await?;
            if !project_ids.is_empty() {
                let mut docs = tx
                    .memory_rows(
                        &reader,
                        Pool::Document,
                        &Filter {
                            unified: true,
                            ids: &project_ids,
                            query: Some(&query),
                            ..Default::default()
                        },
                        200,
                    )
                    .await?;
                if !doc_vec_ids.is_empty() {
                    let allowed: HashSet<&str> = project_ids.iter().map(String::as_str).collect();
                    let winner_ids: Vec<String> = doc_vec_ids
                        .into_iter()
                        .filter(|id| allowed.contains(id.as_str()))
                        .collect();
                    if !winner_ids.is_empty() {
                        let winners = tx
                            .memory_rows(
                                &reader,
                                Pool::Document,
                                &Filter {
                                    unified: true,
                                    ids: &winner_ids,
                                    model,
                                    ..Default::default()
                                },
                                50,
                            )
                            .await?;
                        let winners = winners
                            .into_iter()
                            .filter(|r| in_scope(&reader, r))
                            .collect();
                        merge_vector_winners(&mut docs, winners);
                    }
                }
                docs.retain(|r| in_scope(&reader, r));
                groups.push(docs);
            }
            let mut notes = tx
                .memory_rows(
                    &reader,
                    Pool::Note,
                    &Filter {
                        model: None,
                        ..note_filter
                    },
                    200,
                )
                .await?;
            if !note_vec_ids.is_empty() {
                let winners = tx
                    .memory_rows(
                        &reader,
                        Pool::Note,
                        &Filter {
                            ids: &note_vec_ids,
                            query: None,
                            ..note_filter
                        },
                        50,
                    )
                    .await?;
                merge_vector_winners(&mut notes, winners);
            }
            groups.push(notes);
        } else {
            // Pool::Document (strictly scoped to workspace + this bot in SQL and Rust)
            let doc_vec_ids = if let Some(v) = &vector {
                store
                    .read(ctx)
                    .await?
                    .memory_tool_document_vector_ids(&reader, v, None)
                    .await?
            } else {
                Vec::new()
            };
            {
                let mut tx = store.read(ctx).await?;
                let scoped_ids = tx
                    .memory_tool_scoped_document_ids(&reader, &query, 200)
                    .await?;
                let mut docs = if scoped_ids.is_empty() {
                    Vec::new()
                } else {
                    tx.memory_rows(
                        &reader,
                        Pool::Document,
                        &Filter {
                            ids: &scoped_ids,
                            ..Default::default()
                        },
                        200,
                    )
                    .await?
                };
                if !doc_vec_ids.is_empty() {
                    let winners = tx
                        .memory_rows(
                            &reader,
                            Pool::Document,
                            &Filter {
                                ids: &doc_vec_ids,
                                model,
                                ..Default::default()
                            },
                            50,
                        )
                        .await?;
                    let winners = winners
                        .into_iter()
                        .filter(|r| in_scope(&reader, r))
                        .collect();
                    merge_vector_winners(&mut docs, winners);
                }
                docs.retain(|r| in_scope(&reader, r));
                groups.push(docs);
            }

            // Pool::Note (private only; local_notes controls restricted + project notes)
            if !public && search_allowed {
                let note_filter = Filter {
                    all: local_notes,
                    unified: !local_notes,
                    query: Some(&query),
                    model,
                    ..Default::default()
                };
                let note_vec_ids = if let Some(v) = &vector {
                    store
                        .read(ctx)
                        .await?
                        .memory_vector_ids(&reader, Pool::Note, &note_filter, v)
                        .await?
                } else {
                    Vec::new()
                };
                let mut tx = store.read(ctx).await?;
                let mut notes = tx
                    .memory_rows(
                        &reader,
                        Pool::Note,
                        &Filter {
                            model: None,
                            ..note_filter
                        },
                        200,
                    )
                    .await?;
                if !note_vec_ids.is_empty() {
                    let winners = tx
                        .memory_rows(
                            &reader,
                            Pool::Note,
                            &Filter {
                                ids: &note_vec_ids,
                                query: None,
                                ..note_filter
                            },
                            50,
                        )
                        .await?;
                    merge_vector_winners(&mut notes, winners);
                }
                groups.push(notes);
            }

            // Pool::Memory (only when automatic memory is enabled & search allowed)
            if enabled && search_allowed {
                let mem_filter = Filter {
                    query: Some(&query),
                    model,
                    ..Default::default()
                };
                let mem_vec_ids = if let Some(v) = &vector {
                    store
                        .read(ctx)
                        .await?
                        .memory_vector_ids(&reader, Pool::Memory, &mem_filter, v)
                        .await?
                } else {
                    Vec::new()
                };
                let mut tx = store.read(ctx).await?;
                let mut memories = tx
                    .memory_rows(
                        &reader,
                        Pool::Memory,
                        &Filter {
                            model: None,
                            ..mem_filter
                        },
                        200,
                    )
                    .await?;
                if !mem_vec_ids.is_empty() {
                    let winners = tx
                        .memory_rows(
                            &reader,
                            Pool::Memory,
                            &Filter {
                                ids: &mem_vec_ids,
                                query: None,
                                ..mem_filter
                            },
                            50,
                        )
                        .await?;
                    merge_vector_winners(&mut memories, winners);
                }
                groups.push(memories);
            }

            // Pool::Episode (only when search allowed)
            if search_allowed {
                let ep_filter = Filter {
                    query: Some(&query),
                    model,
                    ..Default::default()
                };
                let ep_vec_ids = if let Some(v) = &vector {
                    store
                        .read(ctx)
                        .await?
                        .memory_vector_ids(&reader, Pool::Episode, &ep_filter, v)
                        .await?
                } else {
                    Vec::new()
                };
                let mut tx = store.read(ctx).await?;
                let mut episodes = tx
                    .memory_rows(
                        &reader,
                        Pool::Episode,
                        &Filter {
                            model: None,
                            ..ep_filter
                        },
                        200,
                    )
                    .await?;
                if !ep_vec_ids.is_empty() {
                    let winners = tx
                        .memory_rows(
                            &reader,
                            Pool::Episode,
                            &Filter {
                                ids: &ep_vec_ids,
                                query: None,
                                ..ep_filter
                            },
                            50,
                        )
                        .await?;
                    merge_vector_winners(&mut episodes, winners);
                }
                groups.push(episodes);
            }

            if !public && enabled && search_allowed {
                let targets: Vec<String> = groups
                    .iter()
                    .flatten()
                    .filter(|r| matches!(r.pool, Pool::Document | Pool::Episode))
                    .map(|r| r.id.clone())
                    .collect();
                if !targets.is_empty() {
                    members = store
                        .read(ctx)
                        .await?
                        .routing_members(&reader, &targets)
                        .await?;
                }
            }

            // Pool::Message (lexical-only original chat messages, bounded to 64)
            if search_allowed {
                let raw_messages = store
                    .read(ctx)
                    .await?
                    .memory_rows(
                        &reader,
                        Pool::Message,
                        &Filter {
                            query: Some(&query),
                            ..Default::default()
                        },
                        64,
                    )
                    .await?;
                if !raw_messages.is_empty() {
                    let fields: Vec<_> = raw_messages
                        .iter()
                        .map(|r| (r.title.as_str(), r.content.as_str()))
                        .collect();
                    let order: Vec<usize> = d27::lexical(&query, &fields, 4)
                        .into_iter()
                        .take(20)
                        .map(|(i, _)| i)
                        .collect();
                    for idx in order {
                        msg_candidates.push(raw_messages[idx].clone());
                    }
                }
            }
        }
    }

    let route = !public && project.is_none();
    let query_owned = query.clone();
    let mut hits = tokio::task::spawn_blocking(move || {
        fuse_routes(groups, &query_owned, vector.as_ref(), &members, route)
    })
    .await
    .map_err(|_| CoreError::Internal)?;

    // Phase 3b: pre-rerank live permission recheck + secret sanitization,
    // followed by optional remote reranking outside any DB transaction.
    let mut scores = None;
    if safe && providers.ranked() && !hits.is_empty() && Instant::now() < deadline {
        let mut read = store.read(ctx).await?;
        scope.workspace.recheck(&mut read, &scope.op).await?;
        let (live_bot, live_source, live_public, live_search, live_local_notes) =
            read.memory_tool_find_actor(&scope.op.task).await?;
        if live_bot != bot {
            return Err(CoreError::Forbidden);
        }
        guard(live_source, live_public, "memory.find", &args)?;
        if project.is_some() && !live_local_notes {
            return Err(CoreError::Forbidden);
        }
        let live_enabled = read.memory_enabled(OWNER, &live_bot).await?;
        let live_reader = BrokerReader {
            inner: Reader {
                owner: OWNER,
                bot: &live_bot,
                public: live_public,
                search_allowed: live_search,
            },
            local_notes: live_local_notes,
        };
        refresh_hits(
            &mut read,
            &live_reader,
            live_enabled,
            project.as_deref(),
            &mut hits,
        )
        .await?;
        let (_, rerank_masks) = read.vault_mask_snapshot(&scope.workspace.vault).await?;
        drop(read);
        if !hits.is_empty() && retrieval_input::query_allowed(&rerank_masks, &query) {
            let docs: Vec<String> = hits
                .iter()
                .map(|h| retrieval_input::document(&rerank_masks, &h.row))
                .collect();
            if docs.iter().any(|s| !s.is_empty())
                && Instant::now() < deadline
                && let Ok(Ok(Some(v))) = Providers::timeout_at(
                    deadline,
                    d27::Retrieval::rerank(&providers, &clipped, &docs),
                )
                .await
            {
                scores = Some(v);
            }
        }
    }
    complete_hits(&mut hits, scores);

    // Phase 4: final short write transaction re-verifies attempt, live
    // permissions, and immutable row state before recording evidence.
    let zone = core_domain::zone::Zone::parse(&scope.workspace.zone)?;
    let mut tx = store.write(ctx, &scope.fence).await?;
    let op = tx.operation(&scope.op.call_id).await?;
    if op.task != scope.op.task
        || op.version != scope.op.version
        || op.hash != scope.op.hash
        || op.target != scope.op.target
        || op.action != "memory.find"
    {
        return Err(CoreError::Forbidden);
    }
    if tx.memory_tool_attempt(&op).await? != scope.attempt {
        return Err(CoreError::Forbidden);
    }
    scope.workspace.recheck(&mut tx, &op).await?;
    if !matches!(
        tx.check_group_tool(
            &scope.workspace.bridge(),
            &op.task,
            &op.action,
            &json!(op.args)
        )
        .await?,
        core_store::domains::groups::ToolPermission::Allowed
    ) {
        return Err(CoreError::Forbidden);
    }
    let (live_bot, live_source, live_public, live_search, live_local_notes) =
        tx.memory_tool_find_actor(&op.task).await?;
    if live_bot != bot {
        return Err(CoreError::Forbidden);
    }
    guard(live_source, live_public, "memory.find", &args)?;
    if project.is_some() && !live_local_notes {
        return Err(CoreError::Forbidden);
    }
    let live_enabled = tx.memory_enabled(OWNER, &live_bot).await?;
    let live_reader = BrokerReader {
        inner: Reader {
            owner: OWNER,
            bot: &live_bot,
            public: live_public,
            search_allowed: live_search,
        },
        local_notes: live_local_notes,
    };
    refresh_hits(
        &mut tx,
        &live_reader,
        live_enabled,
        project.as_deref(),
        &mut hits,
    )
    .await?;
    hits.truncate(5);
    if project.is_none() {
        refresh_messages(&mut tx, &live_reader, &mut msg_candidates).await?;
        msg_candidates.truncate(10);
    } else {
        msg_candidates.clear();
    }

    let mut formatted_hits = Vec::with_capacity(hits.len());
    let mut formatted_messages = Vec::with_capacity(msg_candidates.len());
    let mut refs = Vec::new();
    for item in &hits {
        refs.extend(evidence(&item.row));
        formatted_hits.push(hit(&item.row, &query, &zone)?);
    }
    for msg in &msg_candidates {
        refs.extend(evidence(msg));
        formatted_messages.push(message(msg));
    }
    tx.memory_tool_evidence(&op.task, &refs).await?;
    let (_, live_masks) = tx.vault_mask_snapshot(&scope.workspace.vault).await?;
    let output = if let Some(project_key) = project.as_deref() {
        json!({"project":{"name":project_key,"source":"编码代理的项目记忆（只读）","items":formatted_hits}})
    } else {
        json!({"hits":formatted_hits,"messages":formatted_messages,"hint":"用 memory.open(ref) 打开正文，memory.source(ref) 查看原文。"})
    };
    let output = live_masks.mask_deep(&output).0;
    tx.commit().await?;
    Ok(output)
}

// Runs hybrid retrieval only after D08 has committed the sending lease.
// No database transaction is held across embedding or rerank network I/O.
pub(super) async fn find_outbound(
    memory: Option<&(PgStore, std::sync::Weak<Config>)>,
    services: Option<&Services>,
    w: &Workspace,
    tx: &mut PgWrite,
    op: &Operation,
) -> Result<Outbound> {
    let attempt = tx.memory_tool_attempt(op).await?;
    let id = op.call_id.clone();
    let binding = if let Some((store, weak)) = memory {
        let config = weak.upgrade().ok_or(CoreError::StaleFence)?;
        FindBinding::Memory {
            store: store.clone(),
            config,
        }
    } else if let Some(svc) = services {
        FindBinding::Store {
            store: svc.store.clone(),
            cipher: w.cipher.clone(),
        }
    } else {
        let value = match find_local_fallback(w, tx, op).await {
            Err(
                e @ (CoreError::Busy
                | CoreError::Timeout
                | CoreError::StaleFence
                | CoreError::Internal),
            ) => return Err(e),
            other => other,
        };
        return Ok(Box::new(move |call| {
            Box::pin(async move {
                call.check()?;
                Ok(find_dispatch(id, value))
            })
        }));
    };
    let ctx = tx.context().clone();
    let scope = FindScope {
        workspace: w.clone(),
        fence: tx.fence().clone(),
        op: clone_operation(op),
        attempt,
    };
    Ok(Box::new(move |call| {
        Box::pin(async move {
            call.check()?;
            let value = tokio::select! {
                biased;
                _ = call.cancel.cancelled() => return Ok(Dispatch::Unknown),
                result = Providers::timeout_at(call.deadline,run_find(&binding, &ctx, &scope)) => match result {
                    Ok(value)=>value, Err(_)=>return Ok(Dispatch::Unknown),
                },
            };
            if call.check().is_err() {
                return Ok(Dispatch::Unknown);
            }
            Ok(find_dispatch(id, value))
        })
    }))
}

#[derive(Clone)]
pub(super) struct Reflector {
    store: PgStore,
    config: Arc<Config>,
}
async fn recall(
    store: &PgStore,
    ctx: &WorkspaceContext,
    task: &str,
    q: &str,
) -> Result<(String, Option<Vec<Value>>)> {
    let mut read = store.read(ctx).await?;
    let (bot, public) = read.memory_tool_actor(task).await?;
    if !read.memory_enabled(OWNER, &bot).await? || !read.memory_tool_search_allowed(&bot).await? {
        return Ok((bot, None));
    }
    let mut reader = read.task_memory_reader(OWNER, &bot, task, true).await?;
    reader.public |= public;
    let rows = read
        .memory_rows(
            &reader,
            Pool::Memory,
            &Filter {
                query: Some(q),
                ..Default::default()
            },
            64,
        )
        .await?;
    drop(read);
    Ok((bot, Some(Results::tool_facts(rows, q))))
}
struct AttemptScope {
    workspace: Workspace,
    fence: WriteFence,
    call_id: String,
    version: i64,
    attempt: (String, uuid::Uuid),
}
impl Reflector {
    // Check the exact D08 delivery generation and every fact actually sent.
    // The network is outside both short transactions. A late answer must
    // pass the same authorization check and D08's receipt fence.
    async fn check_facts(
        &self,
        ctx: &WorkspaceContext,
        scope: &AttemptScope,
        task: &str,
        bot: &str,
        facts: &[Value],
    ) -> Result<()> {
        let mut tx = self.store.write(ctx, &scope.fence).await?;
        let op = tx.operation(&scope.call_id).await?;
        if op.task != task || op.version != scope.version || op.action != "memory.reflect" {
            return Err(CoreError::Forbidden);
        }
        if tx.memory_tool_attempt(&op).await? != scope.attempt {
            return Err(CoreError::Forbidden);
        }
        scope.workspace.recheck(&mut tx, &op).await?;
        let (actor, public) = tx.memory_tool_actor(task).await?;
        if actor != bot
            || !tx.memory_tool_search_allowed(bot).await?
            || !tx.memory_enabled(OWNER, bot).await?
        {
            return Err(CoreError::Forbidden);
        }
        let mut reader = tx.task_memory_reader(OWNER, bot, task, true).await?;
        reader.public |= public;
        let ids: Vec<_> = facts
            .iter()
            .map(|f| key(string(f, "ref")).to_owned())
            .collect();
        let rows = tx
            .memory_rows(
                &reader,
                Pool::Memory,
                &Filter {
                    ids: &ids,
                    exact: true,
                    ..Default::default()
                },
                ids.len() as i64,
            )
            .await?;
        let mut used = Vec::new();
        for (fact, id) in facts.iter().zip(&ids) {
            let row = rows
                .iter()
                .find(|r| r.id == *id)
                .ok_or(CoreError::Forbidden)?;
            let refs = evidence(row);
            let shown: Vec<_> = refs
                .iter()
                .map(|r| {
                    if r.starts_with("episode:") {
                        r.clone()
                    } else {
                        format!("message:{r}")
                    }
                })
                .collect();
            if refs.is_empty()
                || fact["updatedAt"] != row.updated
                || fact["text"] != row.content
                || fact["refs"] != json!(shown)
            {
                return Err(CoreError::Forbidden);
            }
            used.extend(refs);
        }
        tx.memory_tool_evidence(task, &used).await?;
        tx.commit().await?;
        Ok(())
    }
    async fn answer(
        &self,
        ctx: &WorkspaceContext,
        task: &str,
        args: &Value,
        scope: &AttemptScope,
    ) -> Result<Value> {
        let args = normalize("memory.reflect", args)?;
        let q = string(&args, "query");
        let (bot, facts) = recall(&self.store, ctx, task, q).await?;
        let Some(facts) = facts else {
            return Ok(json!({"status":"disabled","answers":[]}));
        };
        if facts.is_empty() {
            return Ok(json!({"status":"no_evidence","answers":[]}));
        }
        d27::validate_outbound(&json!([q, facts]))?;
        self.check_facts(ctx, scope, task, &bot, &facts).await?;
        let result = self.config.ports.reflect(&bot, q, facts.clone()).await?;
        self.check_facts(ctx, scope, task, &bot, &facts).await?;
        let refs = result["sources"]
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or_else(|| error("综合结果缺少有效来源"))?;
        if refs.iter().any(|r| {
            !facts
                .iter()
                .any(|f| f["refs"].as_array().is_some_and(|a| a.contains(r)))
        }) {
            return Err(error("综合结果缺少有效来源"));
        }
        Ok(
            json!({"status":"available","answers":[{"scope":"bot","text":text(&result["text"],12000)?,"refs":refs}]}),
        )
    }
}
// This closure runs only after D08 has committed the sending lease. Both
// the query and the post-provider recheck use fresh scoped snapshots.
pub(super) async fn reflection(
    config: Option<&(PgStore, std::sync::Weak<Config>)>,
    w: &Workspace,
    tx: &mut PgWrite,
    op: &Operation,
) -> Result<Outbound> {
    let binding = config.and_then(|(store, c)| {
        Some(Reflector {
            store: store.clone(),
            config: c.upgrade()?,
        })
    });
    let ctx = tx.context().clone();
    let scope = AttemptScope {
        workspace: w.clone(),
        fence: tx.fence().clone(),
        call_id: op.call_id.clone(),
        version: op.version,
        attempt: tx.memory_tool_attempt(op).await?,
    };
    let (task, id, args) = (op.task.clone(), op.call_id.clone(), json!(op.args));
    Ok(Box::new(move |call| {
        Box::pin(async move {
            call.check()?;
            let value = match binding {
                Some(b) => tokio::select! {
                    biased;
                    _=call.cancel.cancelled()=>return Ok(Dispatch::Unknown),
                    _=tokio::time::sleep_until(call.deadline)=>return Ok(Dispatch::Unknown),
                    r=b.answer(&ctx,&task,&args,&scope)=>r,
                },
                None => Err(missing("D15 / D27 记忆综合")),
            };
            if call.check().is_err() {
                return Ok(Dispatch::Unknown);
            }
            let (outcome, result) = match value {
                Ok(answer) => (ToolOutcome::Succeeded, answer),
                Err(CoreError::Timeout | CoreError::UnknownEffect | CoreError::StaleFence) => {
                    return Ok(Dispatch::Unknown);
                }
                Err(e) => {
                    let public = e.public();
                    (
                        ToolOutcome::Failed,
                        json!({"code":public.code,"error":public.message}),
                    )
                }
            };
            Ok(Dispatch::Delivered(ToolResult {
                call_id: id,
                outcome,
                result,
                media: vec![],
            }))
        })
    }))
}

#[cfg(test)]
#[path = "memory_find_tests.rs"]
mod find_tests;
