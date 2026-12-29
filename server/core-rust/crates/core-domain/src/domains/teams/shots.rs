//! Untrusted shot lists are usable only inside the random directory issued
//! for this dispatch. Validate the resolved path again after the device read.
use super::*;
use crate::access::WorkspaceContext;
use std::collections::HashSet;

pub const MAX_BYTES: usize = 5 * 1024 * 1024;
pub struct File {
    pub path: String,
    pub bytes: Vec<u8>,
    pub truncated: bool,
}
pub type Read<'a> = std::pin::Pin<Box<dyn Future<Output = crate::Result<File>> + Send + 'a>>;
pub trait Source: Send + Sync {
    fn read<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        key: &'a str,
        path: &'a str,
        root: &'a str,
        max: usize,
    ) -> Read<'a>;
}
pub struct Image {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}
pub struct Pair {
    pub name: String,
    pub before: Option<Image>,
    pub after: Option<Image>,
}
pub struct Batch {
    pub dir: String,
    pub at: i64,
    pub session: String,
    pub images: Vec<Pair>,
}
pub fn wants(flag: &Value, title: &str, text: &str) -> bool {
    static VISUAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)界面|页面|样式|布局|配色|按钮|图标|弹窗|菜单|导航|侧栏|卡片|动画|深色|浅色|首页|前端|视觉|排版|改版|设计稿|\b(?:ui|ux|css|scss|tailwind|swiftui|frontend|front-end|layout|dark mode)\b").unwrap()
    });
    flag.as_bool()
        .unwrap_or_else(|| VISUAL.is_match(title) || VISUAL.is_match(text))
}
pub fn folder() -> String {
    format!(
        "nex-shots-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    )
}
pub fn root<'a>(path: &'a str, dir: &str) -> Option<&'a str> {
    if !dir.starts_with("nex-shots-")
        || dir.contains(['/', '\\'])
        || path.encode_utf16().count() > 1024
        || path.chars().any(char::is_control)
    {
        return None;
    }
    let bytes = path.as_bytes();
    let windows = bytes.len() > 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\');
    if !windows && (!path.starts_with('/') || path[1..].starts_with(['/', '\\'])) {
        return None;
    }
    let (base, file) = path.rsplit_once(['/', '\\'])?;
    if file.contains(':')
        || base.split(['/', '\\']).any(|p| p == "..")
        || base.rsplit(['/', '\\']).next() != Some(dir)
    {
        return None;
    }
    let ext = file.rsplit_once('.')?.1.to_ascii_lowercase();
    matches!(&*ext, "png" | "jpeg" | "jpg" | "webp").then_some(base)
}
pub fn split(text: &str, dir: &str) -> (String, Vec<Value>) {
    static FENCE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^[ \t]*```nex-shots[ \t]*\n([\s\S]*?)\n[ \t]*```[ \t]*$").unwrap()
    });
    for captures in FENCE
        .captures_iter(text)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        let Ok(raw) = serde_json::from_str::<Vec<Value>>(&captures[1]) else {
            continue;
        };
        let mut entries: Vec<Value> = vec![];
        for entry in raw {
            let path = |k: &str| {
                entry[k]
                    .as_str()
                    .map(str::trim)
                    .filter(|p| root(p, dir).is_some())
            };
            let before = path("before");
            let after = path("after");
            if before.is_none() && after.is_none() {
                continue;
            }
            let name = entry["name"]
                .as_str()
                .unwrap_or_default()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(20)
                .collect::<String>();
            let name = if name.is_empty() { "界面" } else { &name };
            let mut item = json!({"name":name});
            if let Some(v) = before {
                item["before"] = v.into()
            }
            if let Some(v) = after {
                item["after"] = v.into()
            }
            if let Some(existing) = entries.iter_mut().find(|v| v["name"] == name) {
                *existing = item
            } else if entries.len() < 3 {
                entries.push(item)
            }
        }
        if !entries.is_empty()
            && let Some(range) = captures.get(0)
        {
            let head = text[..range.start()]
                .strip_suffix('\n')
                .unwrap_or(&text[..range.start()]);
            return (
                format!("{}{}", head, &text[range.end()..]).trim().into(),
                entries,
            );
        }
    }
    (text.to_owned(), vec![])
}
pub fn merge(old: &[Value], new: &[Value]) -> Vec<Value> {
    let mut result = vec![];
    let mut names = HashSet::new();
    for v in new.iter().chain(old) {
        let name = v["name"].as_str().unwrap_or_default();
        if !names.insert(name) {
            continue;
        }
        let mut item = v.clone();
        if let Some(prior) = old.iter().find(|p| p["name"] == name) {
            if prior["before"].is_object() {
                item["before"] = prior["before"].clone()
            }
            if item["after"].is_null() && prior["after"].is_object() {
                item["after"] = prior["after"].clone();
                item["at"] = prior["at"].clone()
            }
        }
        result.push(item);
        if result.len() == 3 {
            break;
        }
    }
    result
}
pub fn prompt(text: &str, dir: &str, initial: bool) -> String {
    let instructions = if initial {
        format!(
            "【画面】这次会改到用户看得见的地方，请让用户直接看到改成什么样：\n1. 动手前截一张「之前」，改完在同一处、同样大小截一张「现在」。全新的页面只截「现在」。\n2. 存成 PNG，放进系统临时目录里的 {dir} 文件夹（自己新建，只认这个文件夹）。最多 3 处，挑变化最大的。\n3. 最后一条回复的末尾原样附上这一段，路径用绝对路径："
        )
    } else {
        format!(
            "【画面】界面有变化就重新截「现在」，放进系统临时目录里的 {dir} 文件夹，同一处沿用原来的 name；还没动手、也没截过「之前」的，先补一张。最后一条回复的末尾附上："
        )
    };
    let mut sample = json!({"name":"首页"});
    if initial {
        sample["before"] = format!("/tmp/{dir}/home-before.png").into()
    }
    sample["after"] = format!("/tmp/{dir}/home-after.png").into();
    let footer = if initial {
        "\n由别人实现时，让实现的人截好把路径交给你。项目规则不允许运行，或者没有能截图的环境，就用一句话写明原因，不要为此安装东西。"
    } else {
        ""
    };
    let extended = format!("{text}\n\n{instructions}\n```nex-shots\n[{sample}]\n```{footer}");
    if extended.len() + 4096 <= 32768 {
        extended
    } else {
        text.into()
    }
}
pub fn prompt_hash(text: &str) -> String {
    use std::sync::LazyLock;
    static HEADER: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?s)^\s*(?:<nexbot-memory-context\b[^>]*>.*?(?:</nexbot-memory-context>\s*|$)|\[来自 Bot「[^」\r\n]+」，不是用户本人\](?:\r?\n)*)").unwrap()
    });
    let mut raw = text;
    while let Some(header) = HEADER.find(raw) {
        raw = &raw[header.end()..]
    }
    crate::legacy_digest::hash(&raw.split_whitespace().collect::<Vec<_>>().join(" "))[..32].into()
}
pub fn sender(name: &str, body: &str) -> String {
    let clean = name.replace(['\r', '\n'], " ").replace('」', "");
    let label = if clean.trim().is_empty() {
        "Bot"
    } else {
        clean.trim()
    };
    if body.trim_start().starts_with("[来自 Bot「")
        && body
            .lines()
            .next()
            .is_some_and(|s| s.trim_end().ends_with("」，不是用户本人]"))
    {
        return body.into();
    }
    format!("[来自 Bot「{label}」，不是用户本人]\n{body}")
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paths_and_before_after_merge_match_legacy() {
        let fixture: Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/D23/legacy.json"
        )))
        .unwrap();
        let data = &fixture["shots"];
        for entry in data["cases"].as_array().unwrap() {
            let (text, entries) = split(entry["text"].as_str().unwrap(), "nex-shots-0123456789ab");
            assert_eq!(json!({"text":text,"entries":entries}), entry["expected"]);
        }
        assert_eq!(
            json!(merge(
                data["old"].as_array().unwrap(),
                data["new"].as_array().unwrap()
            )),
            data["merged"]
        );
        assert!(root("/tmp/other/a.png", "nex-shots-0123456789ab").is_none());
    }
}
