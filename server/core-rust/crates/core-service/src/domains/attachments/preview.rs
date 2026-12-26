use super::media::{Media, Source};
use super::*;
use cap_std::fs::Dir;
use std::{io::Read, sync::LazyLock};
static CATALOG: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!(concat!(env!("CARGO_MANIFEST_DIR"),"/../../../../apps/apple/Packages/NexClientKit/Sources/NexClientKit/Resources/file-formats.json"))).expect("checked file format catalog")
});
fn title(name: &str) -> &str {
    name.rsplit(['/', '\\']).next().unwrap_or(name)
}
fn format(name: &str) -> Option<&'static Value> {
    let base = title(name).to_lowercase();
    let formats = CATALOG["formats"].as_array()?;
    for field in ["names", "prefixes", "extensions"] {
        for entry in formats {
            if entry[field].as_array().is_some_and(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|v| match field {
                        "names" => v == base,
                        "prefixes" => base.starts_with(v),
                        _ => base.rsplit_once('.').is_some_and(|(_, e)| v == e),
                    })
            }) {
                return Some(entry);
            }
        }
    }
    None
}
fn kind(name: &str, attached: bool) -> (&'static str, &'static str) {
    let ext = title(name)
        .rsplit_once('.')
        .map(|v| v.1.to_ascii_lowercase())
        .unwrap_or_default();
    let binary = "application/octet-stream";
    match ext.as_str() {
        "png" => ("image", "image/png"),
        "jpg" | "jpeg" => ("image", "image/jpeg"),
        "svg" => ("image", "image/svg+xml; charset=utf-8"),
        "bmp" => ("image", "image/bmp"),
        "webp" => ("image", "image/webp"),
        "ico" => ("image", "image/x-icon"),
        "avif" => ("image", "image/avif"),
        "gif" => ("image", "image/gif"),
        "mp4" | "m4v" => ("video", "video/mp4"),
        "webm" => ("video", "video/webm"),
        "mov" => ("video", "video/quicktime"),
        "mp3" => ("audio", "audio/mpeg"),
        "m4a" => ("audio", "audio/mp4"),
        "wav" => ("audio", "audio/wav"),
        "ogg" => ("audio", "audio/ogg"),
        "pdf" => ("pdf", "application/pdf"),
        "htm" | "html" | "xhtml" => ("html", binary),
        "md" | "markdown" | "mdown" | "mkd" | "mdx" => ("markdown", binary),
        "docx" | "xlsx" | "pptx" | "doc" | "xls" | "ppt" | "zip" | "woff" | "woff2" | "ttf"
        | "otf" | "wasm" => ("binary", binary),
        _ if attached && format(name).is_none() => ("binary", binary),
        _ => ("text", binary),
    }
}
fn textual(k: &str, name: &str) -> bool {
    matches!(k, "text" | "html" | "markdown") || name.to_lowercase().ends_with(".svg")
}
fn decode(bytes: &[u8], partial: bool) -> String {
    if bytes.starts_with(&[255, 254]) || bytes.starts_with(&[254, 255]) {
        let units = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| {
                if bytes[0] == 255 {
                    u16::from_le_bytes([p[0], p[1]])
                } else {
                    u16::from_be_bytes([p[0], p[1]])
                }
            })
            .collect::<Vec<_>>();
        String::from_utf16_lossy(&units)
    } else {
        let bytes = if partial
            && let Err(e) = std::str::from_utf8(bytes)
            && e.error_len().is_none()
        {
            &bytes[..e.valid_up_to()]
        } else {
            bytes
        };
        String::from_utf8_lossy(bytes).into_owned()
    }
}
struct Input {
    name: String,
    origin: String,
    size: u64,
    updated: Option<f64>,
    source: Source,
    previous: Option<String>,
    truncated: bool,
    attached: bool,
}
fn local(root: &std::path::Path, target: &str, raw: bool) -> Result<Option<Input>> {
    let Ok(base) = root.canonicalize() else {
        return Ok(None);
    };
    let candidate = base.join(target);
    let Ok(relative) = candidate.strip_prefix(&base) else {
        return Ok(None);
    };
    if relative
        .components()
        .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Ok(None);
    }
    let Ok(dir) = Dir::open_ambient_dir(&base, cap_std::ambient_authority()) else {
        return Ok(None);
    };
    let Ok(origin) = dir.canonicalize(relative) else {
        return Ok(None);
    };
    if !dir.metadata(&origin).is_ok_and(|m| m.is_file()) {
        return Ok(None);
    }
    // cap-std resolves links relative to the trusted directory even if a path
    // component changes between the metadata check and open.
    let mut f = dir
        .open(&origin)
        .map_err(|_| CoreError::NotFound)?
        .into_std();
    let meta = f.metadata().map_err(|_| CoreError::Internal)?;
    if !meta.is_file() {
        return Ok(None);
    }
    let size = meta.len();
    let k = kind(target, false).0;
    let source = if raw {
        if size > RAW as u64 && !matches!(k, "video" | "audio") {
            return Err(error(413, "文件超过 8 MB，请在电脑上打开"));
        }
        Source::Local(tokio::fs::File::from_std(f))
    } else {
        let mut bytes = vec![
            0;
            if textual(k, target) {
                size.min(VIEW as u64) as usize
            } else {
                0
            }
        ];
        f.read_exact(&mut bytes)
            .map_err(|_| error(409, "文件已变化，请重新打开"))?;
        Source::Memory(bytes.into())
    };
    Ok(Some(Input {
        name: target.into(),
        origin: base.join(origin).to_string_lossy().into_owned(),
        size,
        source,
        updated: meta
            .modified()
            .ok()
            .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs_f64() * 1000.),
        previous: None,
        truncated: size > VIEW as u64,
        attached: false,
    }))
}
async fn source(
    app: &AppState,
    ctx: &WorkspaceContext,
    call: &Call,
    q: &Query,
    raw: bool,
) -> Result<Option<Input>> {
    session(ctx)?;
    let files = app.service::<Files>()?;
    let bot = q.bot_id.as_deref().or(q.bot.as_deref());
    let mut tx = app.store()?.read(ctx).await?;
    if raw && !tx.attachment_bot(bot.unwrap_or_default(), false).await? {
        return Err(error(404, "助手不存在"));
    }
    if let Some(id) = q.attachment_id.as_deref() {
        if q.path.is_some() {
            return Err(bad("请指定一个文件"));
        }
        let bot = text(bot, 100)?;
        let id = text(Some(id), 100)?;
        let row = files.authorize(&mut tx, &id, Some(&bot)).await?;
        let name = row.file.name.clone();
        let size = row.file.size as u64;
        let need = raw || textual(kind(&name, true).0, &name);
        if need && size > RAW as u64 {
            return Err(error(413, "文件过大，请下载原件"));
        }
        let blob = if need {
            Some(tx.attachment_blob(&id).await?)
        } else {
            None
        };
        drop(tx);
        let bytes = match blob {
            Some(b) => files.bytes(b, &row).await?,
            None => vec![],
        };
        files.auth.recheck(ctx, call).await?;
        files
            .authorize(&mut app.store()?.read(ctx).await?, &id, Some(&bot))
            .await?;
        return Ok(Some(Input {
            name,
            origin: format!("attachment:{id}"),
            size,
            source: Source::Memory(bytes.into()),
            updated: None,
            previous: None,
            truncated: size > VIEW as u64,
            attached: true,
        }));
    }
    let name = text(q.path.as_deref(), 1024)?;
    drop(tx);
    if let Some(root) = files.root.clone() {
        let target = name.clone();
        if let Some(file) = tokio::task::spawn_blocking(move || local(&root, &target, raw))
            .await
            .map_err(|_| CoreError::Internal)??
        {
            return Ok(Some(file));
        }
    }
    if raw {
        return Err(error(404, "共享目录中找不到该文件"));
    }
    let mut tx = app.store()?.read(ctx).await?;
    Ok(files
        .references
        .snapshot(&mut tx, bot, &name)
        .await?
        .map(|s| Input {
            name,
            origin: s.origin,
            size: s.size,
            source: Source::Head,
            updated: Some(s.updated as f64),
            previous: Some(s.content),
            truncated: s.truncated,
            attached: false,
        }))
}
pub(super) async fn raw(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    LegacyQuery(q): LegacyQuery<Query>,
    headers: HeaderMap,
    method: Method,
) -> Reply {
    let f = source(&app, &ctx, &call, &q, true)
        .await?
        .ok_or(CoreError::NotFound)?;
    let (k, mime) = kind(&f.name, f.attached);
    let inline = q.download != "1" && matches!(k, "image" | "video" | "audio");
    Ok(Media {
        source: f.source,
        size: f.size,
        name: title(&f.name),
        inline: inline.then_some(mime),
        ranges: matches!(k, "audio" | "video") && (!f.attached || inline),
        raw: true,
        etag: None,
    }
    .serve(&headers, method == Method::HEAD)
    .await?)
}
fn utf16_prefix(value: &str, n: usize) -> String {
    String::from_utf16_lossy(&value.encode_utf16().take(n).collect::<Vec<_>>())
}
fn pretty(content: &str) -> Option<String> {
    let parsed: Value = serde_json::from_str(content).ok()?;
    let pretty = serde_json::to_string_pretty(&parsed).ok()?;
    if pretty == content || pretty.encode_utf16().count() > 24000 {
        return None;
    }
    let mut quoted = false;
    let mut escape = false;
    let stripped = content
        .chars()
        .filter(|&c| {
            if escape {
                escape = false
            } else if quoted && c == '\\' {
                escape = true
            } else if c == '"' {
                quoted = !quoted
            }
            quoted || !c.is_whitespace()
        })
        .collect::<String>();
    (stripped == serde_json::to_string(&parsed).ok()?).then_some(pretty)
}
fn describe(input: Input, bot: bool) -> Value {
    let Input {
        name,
        size,
        source,
        origin,
        updated,
        previous,
        truncated,
        attached,
    } = input;
    let mut k = kind(&name, attached).0;
    let download =
        previous.is_none() && (size <= RAW as u64 || !attached && matches!(k, "audio" | "video"));
    let content = if let Some(text) = previous {
        if !textual(k, &name) {
            k = "text"
        }
        text
    } else if let Source::Memory(data) = source {
        decode(&data[..data.len().min(VIEW)], truncated)
    } else {
        String::new()
    };
    if content.contains('\0') {
        k = "binary"
    }
    let mut out = json!({"kind":"file","title":title(&name),"path":name,"exists":true,"size":size,"canDownload":download,"fileKind":k,"content":"","truncated":false,"annotations":[]});
    if let Some(ms) = updated {
        out["updatedAt"] = json!(ms)
    }
    if !textual(k, &name) {
        return out;
    }
    let len = content.encode_utf16().count();
    let formatted = if bot && !truncated && len <= 24000 && name.to_lowercase().ends_with(".json") {
        pretty(&content)
    } else {
        None
    };
    out["revision"] = json!(hash(json!([origin, content, formatted]).to_string()));
    if !attached && len > 24000 {
        out["prefixRevision"] = json!(hash(
            json!([origin, utf16_prefix(&content, 24000), null]).to_string()
        ))
    }
    if let Some(s) = formatted {
        out["formatted"] = json!(s)
    }
    out["content"] = Value::String(content);
    out["truncated"] = json!(truncated);
    if bot && let Some(fmt) = format(&name) {
        out["format"] = fmt["label"].clone()
    }
    out
}
pub(super) async fn inspect(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    LegacyQuery(q): LegacyQuery<Query>,
) -> Reply {
    session(&ctx)?;
    let files = app.service::<Files>()?;
    if let Some(bot) = q.bot_id.as_deref().or(q.bot.as_deref()) {
        app.store()?
            .read(&ctx)
            .await?
            .check_selected_bot(bot)
            .await?;
    }
    if let Some(id) = &q.call_id {
        let id = text(Some(id), 100)?;
        let call = files
            .references
            .tool(&mut app.store()?.read(&ctx).await?, &id)
            .await?
            .ok_or(bad("操作记录不存在或已遗忘"))?;
        let mut out = json!({"kind":"tool","id":id,"title":call.title,"status":call.status,"arguments":call.arguments,"createdAt":call.created});
        let mut content = call.result.unwrap_or_default();
        if call.status != "failed"
            && let Ok(mut val) = serde_json::from_str::<Value>(&content)
        {
            if !val.is_object() {
                val = json!({"value":val})
            }
            if let Some(images) = val.as_object_mut().and_then(|v| v.remove("images"))
                && matches!(call.title.as_str(), "device.computer" | "device.phone")
                && let Some(img) = images.as_array().and_then(|a| {
                    a.iter().find(|v| {
                        v["data"]
                            .as_str()
                            .is_some_and(|s| !s.is_empty() && s.encode_utf16().count() <= 2800000)
                            && v["mimeType"]
                                .as_str()
                                .is_some_and(|s| s.starts_with("image/"))
                    })
                })
            {
                out["images"] = json!([{"mimeType":img["mimeType"],"data":img["data"]}])
            }
            content = serde_json::to_string_pretty(&val).map_err(|_| CoreError::Internal)?;
        }
        out["content"] = json!(utf16_prefix(&content, 24000));
        return Ok(ok(out));
    }
    let bot = q.bot_id.as_deref().or(q.bot.as_deref());
    let Some(input) = source(&app, &ctx, &call, &q, false).await? else {
        let name = text(q.path.as_deref(), 1024)?;
        return Ok(ok(
            json!({"kind":"file","path":name,"title":title(&name),"exists":false,"content":"未在当前授权共享目录或最近读取记录中找到该文件。可在「设备网络」中配置后端允许读取的目录或让助手调用 device.read 读取。"}),
        ));
    };
    let mut out = describe(input, bot.is_some());
    if bot.is_some()
        && let Some(syntax) = out["path"]
            .as_str()
            .and_then(format)
            .and_then(|v| v["syntax"].as_str())
        && let Some(display) = out["formatted"].as_str().or(out["content"].as_str())
        && out.get("revision").is_some()
        && display.encode_utf16().count() <= 200000
    {
        out["highlights"] = highlights(syntax, display);
    }
    if let (Some(bot), Some(rev)) = (bot, out["revision"].as_str()) {
        let notes = app
            .store()?
            .read(&ctx)
            .await?
            .annotations(bot, rev, out["prefixRevision"].as_str(), &files.key)
            .await?;
        out["annotations"] = json!(notes);
    }
    Ok(ok(out))
}
pub(super) async fn annotate(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    Required(fence): Required<WriteFence>,
    uri: Uri,
    data: LegacyJson<Value>,
) -> Reply {
    let files = app.service::<Files>()?;
    let data = data.value;
    let bot = required(&data, "botId", 100)?;
    let id = required(&data, "id", 100)?;
    if !app
        .store()?
        .read(&ctx)
        .await?
        .attachment_bot(&bot, false)
        .await?
    {
        return Err(error(404, "助手不存在").into());
    }
    let q = Query {
        bot_id: Some(bot.clone()),
        path: data
            .get("path")
            .map(|v| v.as_str().unwrap_or_default().into()),
        attachment_id: data
            .get("attachmentId")
            .map(|v| v.as_str().unwrap_or_default().into()),
        ..Default::default()
    };
    let changed = || error(409, "文件已变化，请重新打开后注释");
    let info = describe(
        source(&app, &ctx, &call, &q, false)
            .await?
            .ok_or_else(changed)?,
        true,
    );
    let revision = info["revision"].as_str().ok_or_else(changed)?;
    if required(&data, "revision", 64)? != revision {
        return Err(changed().into());
    }
    let remove = uri.path().ends_with("/delete");
    let mut note = Annotation {
        id,
        start: 0,
        end: 0,
        body: String::new(),
    };
    if !remove {
        let invalid = || bad("选区无效");
        note.start = data["start"].as_i64().ok_or_else(invalid)?;
        note.end = data["end"].as_i64().ok_or_else(invalid)?;
        let len = info["formatted"]
            .as_str()
            .or(info["content"].as_str())
            .ok_or_else(changed)?
            .encode_utf16()
            .count() as i64;
        if note.start < 0 || note.start > note.end || note.end > len {
            return Err(invalid().into());
        }
        note.body = required(&data, "body", 2000)?;
    }
    files.auth.recheck(&ctx, &call).await?;
    let mut tx = app.store()?.write(&ctx, &fence).await?;
    let notes = tx
        .change_annotation(
            &bot,
            revision,
            info["prefixRevision"].as_str(),
            note,
            remove,
            &files.key,
        )
        .await?;
    tx.commit().await?;
    Ok(ok(json!({"annotations":notes})))
}

fn highlights(syntax: &str, source: &str) -> Value {
    use regex::Regex;
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?m)(?P<comment>//[^\r\n]*|/\*(?s:.*?)(?:\*/|\z))|(?P<string>"(?:\\.|[^"\\\r\n])*"?|'(?:\\.|[^'\\\r\n])*'?)|(?P<number>\b(?:0[xX][\da-fA-F_]+|0[bB][01_]+|\d[\d_]*(?:\.\d[\d_]*)?(?:[eE][+-]?\d+)?)\b)|(?P<keyword>\b(?:true|false|null|None|nil|undefined|True|False|let|fn|def|class|const|function|return|import|export|if|else|for|while|match|use|pub|async|await|struct|enum|trait|impl|var)\b)"#).expect("syntax pattern")
    });
    static MARKDOWN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)(?P<heading>^ {0,3}#{1,6}[ \t]+[^\r\n]+)|(?P<property>\[[^\]\[\r\n]+\]\([^\s)\r\n]+\))").expect("markdown")
    });
    static DIFF: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^(?:(?P<heading>(?:@@|diff |index |--- |\+\+\+ )[^\r\n]*)|(?P<added>\+[^\r\n]*)|(?P<removed>-[^\r\n]*))").expect("diff")
    });
    let lexer = match syntax {
        "markdown" => &MARKDOWN,
        "diff" => &DIFF,
        _ => &TOKEN,
    };
    let mut prev = 0;
    let mut offset = 0;
    let mut spans = vec![];
    for cap in lexer.captures_iter(source).take(4096) {
        let Some(m) = cap.get(0) else { continue };
        let Some(mut kind) = lexer
            .capture_names()
            .flatten()
            .find(|name| cap.name(name).is_some())
        else {
            continue;
        };
        let start = offset + source[prev..m.start()].encode_utf16().count();
        offset = start + m.as_str().encode_utf16().count();
        prev = m.end();
        if matches!(syntax, "json" | "jsonc")
            && kind == "string"
            && source[prev..].trim_start().starts_with(':')
        {
            kind = "property"
        }
        spans.push(json!({"kind":kind,"start":start,"end":offset}));
    }
    Value::Array(spans)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_preview_and_path() {
        let root = std::env::temp_dir().join(format!("core_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("a.json");
        std::fs::write(&path, r#"{"a":"🦀"}"#).unwrap();
        assert!(local(&root, "../a.json", true).unwrap().is_none());
        let info = describe(local(&root, "a.json", false).unwrap().unwrap(), true);
        assert!(info["revision"].is_string());
        assert_eq!(info["format"], "JSON");
        let spans = highlights("json", info["formatted"].as_str().unwrap());
        assert_eq!(spans[0]["kind"], "property");
        assert_eq!(
            spans[1]["end"].as_i64().unwrap() - spans[1]["start"].as_i64().unwrap(),
            4
        );
        assert_eq!(decode(&[255, 254, 65, 0], false), "A");
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}
