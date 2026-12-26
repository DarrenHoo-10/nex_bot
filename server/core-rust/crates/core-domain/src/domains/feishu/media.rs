use super::*;
use std::collections::HashMap;
pub type Refs = HashMap<String, String>;
pub fn message_type(m: &Value) -> &str {
    m["message_type"]
        .as_str()
        .or_else(|| m["msg_type"].as_str())
        .unwrap_or("text")
}
fn content(m: &Value, key: &str) -> Value {
    let raw = m[key]
        .as_str()
        .or_else(|| m["body"][key].as_str())
        .unwrap_or_default();
    serde_json::from_str(raw).unwrap_or_default()
}
fn post_body(data: &Value) -> &Value {
    if data.get("content").is_some() {
        return data;
    }
    ["zh_cn", "en_us", "ja_jp"]
        .into_iter()
        .find_map(|k| data.get(k))
        .or_else(|| {
            data.as_object()?
                .values()
                .find(|v| v.get("content").is_some())
        })
        .unwrap_or(data)
}
struct Walker<'a> {
    refs: &'a Refs,
    card: bool,
    md: bool,
    keys: Vec<String>,
    parts: Vec<String>,
}
impl Walker<'_> {
    fn walk(&mut self, node: &Value, depth: u8) {
        if depth > if self.card { 8 } else { 6 } {
            return;
        }
        if let Some(arr) = node.as_array() {
            for child in arr {
                self.walk(child, depth + 1)
            }
            return;
        }
        let Some(map) = node.as_object() else { return };
        let tag = value(&node["tag"]);
        let text = value(&node["text"]);
        match tag {
            "button" | "action" if self.card => {}
            "md" if !self.card => {
                self.md = true;
                self.parts.push(text.into())
            }
            "lark_md" | "plain_text" | "markdown" if self.card => {
                let val = value(&node["content"]).trim();
                if !val.is_empty() {
                    self.parts.push(val.into())
                }
            }
            "text" | "a" if !self.card => self.parts.push(text.into()),
            "text" | "a" if !text.trim().is_empty() => self.parts.push(text.trim().into()),
            "at" => self
                .parts
                .push(format!("@{}", node["user_name"].as_str().unwrap_or("成员"))),
            "media" => self.parts.push("[视频]".into()),
            "file" => self.parts.push("[文件]".into()),
            "img" => {
                let key = value(&node["image_key"]).trim();
                if !key.is_empty() && self.keys.len() < 10 && !self.keys.iter().any(|k| k == key) {
                    self.keys.push(key.into())
                }
                self.parts.push(
                    self.refs
                        .get(key)
                        .cloned()
                        .unwrap_or_else(|| "[图片]".into()),
                )
            }
            _ => {
                for (key, child) in map {
                    if !self.card || !matches!(key.as_str(), "value" | "config" | "header") {
                        self.walk(child, depth + 1)
                    }
                }
            }
        }
    }
}
pub fn image_keys(m: &Value) -> Vec<String> {
    let data = content(m, "content");
    match message_type(m) {
        "image" => data["image_key"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .into_iter()
            .collect(),
        "post" => {
            let mut parser = Walker {
                refs: &Refs::new(),
                card: false,
                md: false,
                keys: vec![],
                parts: vec![],
            };
            parser.walk(&post_body(&data)["content"], 0);
            parser.keys
        }
        _ => vec![],
    }
}
pub fn mentions(m: &Value, mut text: String, remove: Option<&str>) -> String {
    for mention in m["mentions"].as_array().into_iter().flatten() {
        let key = value(&mention["key"]);
        if key.is_empty() {
            continue;
        }
        let name = mention["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("成员");
        let replacement =
            if remove.is_some_and(|id| !id.is_empty() && mention["id"]["open_id"] == id) {
                String::new()
            } else {
                format!("@{name}")
            };
        text = text.replace(key, &replacement)
    }
    text
}
pub fn extract(m: &Value) -> String {
    render(m, &Refs::new())
}
pub fn render(m: &Value, refs: &Refs) -> String {
    let data = content(m, "content");
    let ty = message_type(m);
    match ty {
        "text" => value(&data["text"]).trim().into(),
        "image" => refs
            .get(value(&data["image_key"]))
            .cloned()
            .unwrap_or_else(|| "[图片]".into()),
        "sticker" => "[表情]".into(),
        "audio" => "[语音]".into(),
        "merge_forward" => "[合并转发消息]".into(),
        "share_chat" => "[群名片]".into(),
        "share_user" => "[个人名片]".into(),
        "file" | "media" => {
            let name = value(&data["file_name"]).trim();
            let label = if ty == "file" { "文件" } else { "视频" };
            if name.is_empty() {
                format!("[{label}]")
            } else {
                format!("[{label}：{name}]")
            }
        }
        _ => {
            let card = ty == "interactive";
            let mut parser = Walker {
                refs,
                card,
                md: card,
                keys: vec![],
                parts: vec![],
            };
            let original = content(m, "content_v2");
            let v2 = post_body(&original);
            let post = if refs.is_empty()
                && ty == "post"
                && v2["content"].as_array().is_some_and(|a| !a.is_empty())
            {
                v2
            } else {
                post_body(&data)
            };
            let title = if card {
                data["header"]["title"]["content"]
                    .as_str()
                    .unwrap_or(value(&data["title"]))
            } else {
                value(&post["title"])
            };
            if !title.trim().is_empty() {
                parser.parts.push(title.trim().into())
            }
            let nodes = if card {
                data.get("elements").unwrap_or(&data["body"]["elements"])
            } else {
                &post["content"]
            };
            parser.walk(nodes, 0);
            if parser.md {
                parser.parts.join("\n").trim().to_owned()
            } else {
                static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new("[ \t]+").unwrap());
                SPACES
                    .replace_all(parser.parts.join(" ").trim(), " ")
                    .into_owned()
            }
        }
    }
}
pub fn quoted_text(m: &Value, refs: &Refs) -> String {
    if m["deleted"] == true {
        return "[原消息已撤回]".into();
    }
    let text = mentions(m, render(m, refs), None).replace("\r\n", "\n");
    let short = clip(text.trim(), 1500);
    if short != text.trim() {
        format!("{}…", short.trim_end())
    } else {
        short.to_owned()
    }
}
pub fn with_quote(body: &str, quote: &str) -> String {
    if quote.is_empty() {
        return body.to_owned();
    }
    let body = if body.is_empty() {
        "请查看上述引用消息"
    } else {
        body
    };
    format!("> 引用消息：{}\n\n{body}", quote.replace('\n', "\n> "))
}
pub fn enrich_judge(v: &mut Value, quoted: Option<&Value>, first: Option<&Value>, has_image: bool) {
    let m = &mut v["currentMessage"];
    m["has_image"] = has_image.into();
    if let Some(parent) = quoted {
        let q = quoted_text(parent, &Refs::new());
        if !q.is_empty() {
            m["quoted_text"] = q.into()
        }
    }
    let Some(img) = first else { return };
    let format = match value(&img["mime"]) {
        "image/jpeg" => "jpeg",
        "image/png" => "png",
        _ => return,
    };
    let data = value(&img["base64"]);
    if data.len() > (4 * 1024 * 1024usize).div_ceil(3) * 4
        || !STANDARD
            .decode(data)
            .is_ok_and(|b| !b.is_empty() && b.len() <= 4 * 1024 * 1024)
    {
        return;
    }
    m["image"] = "current_image".into();
    v["assets"] = json!({"current_image":{"type":"image","format":format,"data_base64":data}});
}
#[test]
fn quote_nested_post_and_jev_image() {
    let m = json!({"msg_type":"post","body":{"content":json!({"ja_jp":{"content":[[{"tag":"img","image_key":"a"},{"tag":"img","image_key":"a"},{"tag":"img","image_key":"b"}]]}}).to_string(),"content_v2":json!({"content":[[{"tag":"md","text":"**original**"}]]}).to_string()}});
    assert_eq!(image_keys(&m), ["a", "b"]);
    assert_eq!(extract(&m), "**original**");
    let refs = Refs::from([("b".into(), "[b](/api/attachments/b)".into())]);
    assert_eq!(render(&m, &refs), "[图片] [图片] [b](/api/attachments/b)");
    let quote = json!({"msg_type":"interactive","body":{"content":json!({"title":"标题","elements":[{"tag":"markdown","content":"文字"},{"tag":"button","text":{"tag":"plain_text","content":"隐藏"}}]}).to_string()}});
    assert_eq!(
        with_quote("答复", &quoted_text(&quote, &refs)),
        "> 引用消息：标题\n> 文字\n\n答复"
    );
    let mut input = json!({"currentMessage":{}});
    enrich_judge(
        &mut input,
        Some(&quote),
        Some(&json!({"mime":"image/png","base64":"iVBORw0KGgo="})),
        true,
    );
    assert_eq!(input["assets"]["current_image"]["format"], "png");
    assert_eq!(input["currentMessage"]["quoted_text"], "标题\n文字");
    assert_eq!(input["currentMessage"]["image"], "current_image");
    let mut input = json!({"currentMessage":{}});
    enrich_judge(
        &mut input,
        None,
        Some(&json!({"mime":"image/gif","base64":"R0lGODlh"})),
        true,
    );
    assert!(input["assets"].is_null());
}
