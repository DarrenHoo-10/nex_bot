use super::media::{Media, Source};
use super::syntax::highlights;
use super::*;
use cap_std::fs::Dir;
use std::{io::Read, sync::LazyLock};
pub(super) static CATALOG: LazyLock<Value> = LazyLock::new(|| {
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
        .filter(|(base, _)| !base.is_empty())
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
    matches!(k, "text" | "html" | "markdown")
        || k == "image" && name.to_lowercase().ends_with(".svg")
}
fn decode(bytes: &[u8], partial: bool) -> String {
    if bytes.starts_with(&[255, 254]) || bytes.starts_with(&[254, 255]) {
        let (pairs, odd) = bytes[2..].as_chunks::<2>();
        let mut units: Vec<_> = pairs
            .iter()
            .map(|p| {
                if bytes[0] == 255 {
                    u16::from_le_bytes(*p)
                } else {
                    u16::from_be_bytes(*p)
                }
            })
            .collect();
        if units.last().is_some_and(|u| (0xd800..=0xdbff).contains(u)) {
            // A pending high surrogate and dangling byte form one incomplete
            // decoder state. TextDecoder flushes it once, or waits in stream mode.
            if partial {
                units.pop();
            }
        } else if !partial && !odd.is_empty() {
            units.push(0xfffd);
        }
        return String::from_utf16_lossy(&units);
    }
    // Only an incomplete suffix is held back, even after earlier errors.
    let mut end = bytes.len();
    if partial {
        for i in bytes.len().saturating_sub(3)..bytes.len() {
            if let Err(err) = std::str::from_utf8(&bytes[i..])
                && err.error_len().is_none()
            {
                end = i + err.valid_up_to();
                break;
            }
        }
    }
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

// Node realpathSync exposes ordinary drive/UNC paths. Normalize the string
// used for comparison and revision only. All I/O stays directory-relative.
fn node_path(path: &std::path::Path) -> PathBuf {
    #[cfg(windows)]
    if let Some(s) = path.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
        if let Some(unc) = s.strip_prefix(r"UNC\") {
            return PathBuf::from(format!(r"\\{unc}"));
        }
        if s.as_bytes().get(1) == Some(&b':') {
            return PathBuf::from(s);
        }
    }
    path.to_owned()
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
    let ordinary = node_path(&base);
    let candidate = ordinary.join(node_path(std::path::Path::new(target)));
    let Ok(relative) = candidate
        .strip_prefix(&ordinary)
        .or_else(|_| candidate.strip_prefix(node_path(root)))
    else {
        return Ok(None);
    };
    let relative: PathBuf = relative
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .collect();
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
        origin: node_path(&ordinary.join(origin))
            .to_string_lossy()
            .into_owned(),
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
    if raw && files.root.is_none() {
        return Err(super::unavailable("共享目录"));
    }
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
use core_domain::legacy_digest::{JsValue, json_stringify};
fn revision(origin: &str, content: &str, formatted: Option<&str>, high: Option<u16>) -> String {
    let fields = JsValue::Array(vec![
        JsValue::String(origin.into()),
        JsValue::String(content.into()),
        formatted.map_or(JsValue::Undefined, |s| JsValue::String(s.into())),
    ]);
    // The root is always an array. JS slice can leave one unpaired high
    // surrogate at the end of the old prefix, which Rust strings cannot hold.
    let mut tuple = json_stringify(&fields).expect("an array always has a JSON encoding");
    if let Some(high) = high {
        tuple.insert_str(tuple.len() - r#"",null]"#.len(), &format!(r"\u{high:04x}"));
    }
    hash(&tuple)
}
fn prefix_revision(origin: &str, content: &str) -> String {
    let mut units: Vec<u16> = content.encode_utf16().take(24000).collect();
    let high = if units.last().is_some_and(|u| (0xd800..=0xdbff).contains(u)) {
        units.pop()
    } else {
        None
    };
    revision(origin, &String::from_utf16_lossy(&units), None, high)
}

// Re-indent the shared serializer's output without parsing numbers a second
// time. Only punctuation outside quoted strings changes spacing.
fn indent(compact: &str) -> String {
    let mut output = String::with_capacity(compact.len());
    let mut depth = 0;
    let mut quoted = false;
    let mut escape = false;
    let mut chars = compact.chars().peekable();
    while let Some(ch) = chars.next() {
        if quoted {
            if escape {
                escape = false
            } else if ch == '\\' {
                escape = true
            } else if ch == '"' {
                quoted = false
            }
            output.push(ch);
            continue;
        }
        match ch {
            '"' => {
                quoted = true;
                output.push(ch)
            }
            '[' | '{' => {
                output.push(ch);
                if matches!(chars.peek(), Some(']' | '}')) {
                    output.push(chars.next().expect("peeked closing delimiter"));
                } else {
                    depth += 1;
                    output.push('\n');
                    output.push_str(&"  ".repeat(depth));
                }
            }
            ']' | '}' => {
                depth -= 1;
                output.push('\n');
                output.push_str(&"  ".repeat(depth));
                output.push(ch);
            }
            ',' => {
                output.push_str(",\n");
                output.push_str(&"  ".repeat(depth));
            }
            ':' => output.push_str(": "),
            _ => output.push(ch),
        }
    }
    output
}
fn compact_json(raw: &str) -> Option<String> {
    json_stringify(&serde_json::from_str::<JsValue>(raw).ok()?)
}
fn pretty(content: &str) -> Option<String> {
    let compact = compact_json(content)?;
    let mut quoted = false;
    let mut escape = false;
    let stripped = content.chars().filter(|&c| {
        if escape {
            escape = false
        } else if quoted && c == '\\' {
            escape = true
        } else if c == '"' {
            quoted = !quoted
        }
        quoted || !c.is_whitespace()
    });
    if !stripped.eq(compact.chars()) {
        return None;
    }
    let pretty = indent(&compact);
    (pretty != content && pretty.encode_utf16().count() <= 24000).then_some(pretty)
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
    out["revision"] = json!(revision(&origin, &content, formatted.as_deref(), None));
    if !attached && len > 24000 {
        out["prefixRevision"] = json!(prefix_revision(&origin, &content))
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
            content = indent(&compact_json(&val.to_string()).ok_or(CoreError::Internal)?);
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

#[cfg(test)]
mod tests {
    use super::*;
    fn compare_node_samples(json: bool) {
        let rows: Vec<Value> = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/D14/revisions.json"
        )))
        .unwrap();
        let mut count = 0;
        for row in rows {
            let name = row["name"].as_str().unwrap();
            if name.ends_with(".json") != json {
                continue;
            }
            let mut data = STANDARD.decode(row["head"].as_str().unwrap()).unwrap();
            data.resize(data.len() + row["repeat"].as_u64().unwrap() as usize, b'a');
            data.extend(STANDARD.decode(row["tail"].as_str().unwrap()).unwrap());
            let path = row["origin"].as_str().unwrap();
            #[cfg(windows)]
            let origin = node_path(std::path::Path::new(&format!(r"\\?\{path}")))
                .to_string_lossy()
                .into_owned();
            #[cfg(not(windows))]
            let origin = path.to_owned();
            let out = describe(
                Input {
                    name: name.into(),
                    origin,
                    size: data.len() as u64,
                    updated: None,
                    truncated: data.len() > VIEW,
                    source: Source::Memory(data.into()),
                    previous: None,
                    attached: false,
                },
                true,
            );
            let content = out["content"].as_str().unwrap();
            assert_eq!(row["units"], content.encode_utf16().count(), "{name}");
            assert_eq!(row["contentHash"], hash(content), "{name}");
            for field in [
                "fileKind",
                "truncated",
                "revision",
                "prefixRevision",
                "formatted",
            ] {
                assert_eq!(row.get(field), out.get(field), "{name} {field}");
            }
            count += 1;
        }
        assert_eq!(count, if json { 8 } else { 14 });
    }
    #[test]
    fn node_annotation_revisions() {
        compare_node_samples(false)
    }
    #[test]
    fn node_json_revisions() {
        compare_node_samples(true)
    }
    #[test]
    fn bounded_preview_and_path() {
        let root = std::env::temp_dir().join(format!("core_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("a.json");
        std::fs::write(&path, r#"{"a":"🦀"}"#).unwrap();
        assert!(local(&root, "../a.json", true).unwrap().is_none());
        for target in ["./a.json", path.to_str().unwrap()] {
            let input = local(&root, target, false)
                .unwrap()
                .unwrap_or_else(|| panic!("unresolved target {target}"));
            assert_eq!(
                input.origin,
                node_path(&root.canonicalize().unwrap())
                    .join("a.json")
                    .to_str()
                    .unwrap()
            );
            assert!(!input.origin.starts_with(r"\\?\"));
        }
        #[cfg(unix)]
        {
            let outside = root.with_extension("txt");
            std::fs::write(&outside, "outside").unwrap();
            let link = root.join("link");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            assert!(local(&root, "link", false).unwrap().is_none());
            std::fs::remove_file(link).unwrap();
            std::fs::remove_file(outside).unwrap();
        }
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
