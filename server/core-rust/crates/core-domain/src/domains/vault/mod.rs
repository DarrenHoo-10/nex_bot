use crate::{
    CoreError, Result,
    access::{Principal, WorkspaceContext},
};
use regex::Regex;
use serde_json::{Value, json};
use std::{borrow::Cow, collections::BTreeMap, sync::LazyLock};
use zeroize::{Zeroize, Zeroizing};

mod crypto;
pub use crypto::VaultKey;

/// This port has to be backed by live session facts, including the finance restriction.
pub trait Sessions: Send + Sync {
    fn verify<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<SessionInfo>> + Send + 'a>>;
}
pub struct SessionInfo {
    pub finance: bool,
    pub device: Option<String>,
}
pub struct Identity(pub Box<dyn Sessions>);
pub fn owner(ctx: &WorkspaceContext, finance: bool) -> Result<&str> {
    if finance || !matches!(ctx.principal(), Principal::User(id) if id=="local-owner") {
        return Err(error(403, "此账号没有访问密钥的权限"));
    }
    ctx.session()
        .map(|s| s.id.as_str())
        .ok_or_else(|| error(401, "登录已失效，请重新登录"))
}
pub fn error(status: u16, message: impl Into<Cow<'static, str>>) -> CoreError {
    CoreError::Vault {
        status,
        message: message.into(),
        code: None,
    }
}
fn invalid(s: impl Into<Cow<'static, str>>) -> CoreError {
    error(400, s)
}
pub fn item_id(s: &str) -> Result<&str> {
    let s = s.trim();
    if !s.strip_prefix("sec_").is_some_and(|id| {
        id.len() == 12
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || matches!(b, b'2'..=b'7'))
    }) {
        return Err(invalid("密钥 ID 格式无效"));
    }
    Ok(s)
}
pub fn version(v: &Value) -> Result<i64> {
    v.as_f64()
        .filter(|n| n.fract() == 0. && (1.0..=9007199254740991.).contains(n))
        .map(|n| n as i64)
        .ok_or_else(|| invalid("密钥版本号无效"))
}
static SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)-----BEGIN .*PRIVATE KEY-----|(?-u:\bsk-[\w-]{16,})|(?:密码|密钥|password|api[_ -]?key)\s*[:=：]\s*\S{6,}").expect("static pattern")
});
static EMAIL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[^\s@]+@[^\s@]+\.[^\s@]+$").expect("static pattern"));
fn controls(s: &str) -> bool {
    s.contains(['\r', '\n', '\0'])
}
pub fn scene(v: &Value) -> Result<&str> {
    let s = v
        .as_str()
        .ok_or_else(|| invalid("场景必须为字符串"))?
        .trim();
    if s.is_empty() {
        return Err(invalid("场景不能为空"));
    }
    if controls(s) {
        return Err(invalid("场景不能包含换行或控制字符"));
    }
    if s.encode_utf16().count() > 60 {
        return Err(invalid("场景不能超过 60 字"));
    }
    if SECRET.is_match(s) {
        return Err(invalid("场景不能包含密钥或密码明文"));
    }
    Ok(s)
}
pub fn form(v: &Value) -> Result<Value> {
    if !v.is_object() {
        return Err(invalid("表单格式无效"));
    }
    let fields = v["fields"]
        .as_array()
        .filter(|a| (1..=8).contains(&a.len()))
        .ok_or_else(|| invalid("表单必须包含 1 到 8 个字段"))?;
    let mut out = Vec::<Value>::new();
    for f in fields {
        if !f.is_object() {
            return Err(invalid("表单字段格式无效"));
        }
        let key = f["key"]
            .as_str()
            .filter(|s| {
                s.len() <= 32
                    && s.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                    && s.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
            .ok_or_else(|| {
                invalid("字段 key 必须以小写字母开头，只包含小写字母、数字和下划线（最多 32 字符）")
            })?;
        if out.iter().any(|x| x["key"] == key) {
            return Err(invalid(format!("字段 key 重复：{key}")));
        }
        let label = f["label"]
            .as_str()
            .ok_or_else(|| invalid("字段名称必须为字符串"))?
            .trim();
        if !(1..=20).contains(&label.encode_utf16().count()) || controls(label) {
            return Err(invalid("字段名称须为 1 到 20 字且不能换行"));
        }
        if SECRET.is_match(label) {
            return Err(invalid("字段名称不能包含密钥明文"));
        }
        let kind = f["type"].as_str().unwrap_or("");
        if !matches!(kind, "text" | "email" | "url" | "password" | "multiline") {
            return Err(invalid(format!(
                "字段类型无效：{}",
                if kind.len() < 32 && kind.bytes().all(|b| b.is_ascii_alphabetic()) {
                    kind
                } else {
                    ""
                }
            )));
        }
        let required = f
            .get("required")
            .unwrap_or(&Value::Bool(true))
            .as_bool()
            .ok_or_else(|| invalid("字段 required 须为布尔值"))?;
        let mut field = json!({"key":key,"label":label,"type":kind,"required":required});
        for (name, what) in [("default", "默认值"), ("placeholder", "占位提示")] {
            if f[name].is_null() {
                continue;
            }
            let s = f[name]
                .as_str()
                .filter(|s| s.encode_utf16().count() <= 200 && !controls(s))
                .ok_or_else(|| invalid(format!("字段{what}不能超过 200 字且不能包含换行")))?;
            if SECRET.is_match(s) {
                return Err(invalid(format!(
                    "字段{what}只能填写公开信息，不能包含密钥明文"
                )));
            }
            if !s.is_empty() {
                field[name] = json!(s)
            }
        }
        out.push(field)
    }
    Ok(json!({"fields":out}))
}

pub fn fields(form: &Value) -> Result<&[Value]> {
    form["fields"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or(CoreError::Internal)
}
pub fn string<'a>(v: &'a Value, name: &str) -> Result<&'a str> {
    v[name].as_str().ok_or(CoreError::Internal)
}
/// Not Debug or serializable. Only an explicit reveal or a trusted execution sink may read these.
#[derive(Default)]
pub struct Values(BTreeMap<String, String>);
impl Drop for Values {
    fn drop(&mut self) {
        for s in self.0.values_mut() {
            s.zeroize()
        }
    }
}
impl Values {
    pub fn field(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }
    pub fn reveal(&self) -> Value {
        json!(self.0)
    }
    pub fn redact(&self, text: &str) -> String {
        let mut masks = Masks::default();
        masks.include(self);
        masks.redact(text)
    }
    /// Used by the trusted web.fetch policy checker. Do not pass the underlying value to the model.
    pub fn url_origin(&self, field: &str) -> Option<String> {
        let url = url::Url::parse(self.field(field)?).ok()?;
        matches!(url.scheme(), "http" | "https").then(|| url.origin().ascii_serialization())
    }
}

#[derive(Default)]
pub struct Masks(Vec<Zeroizing<String>>);
impl Masks {
    pub fn include(&mut self, values: &Values) {
        use base64::{
            Engine,
            engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
        };
        use std::fmt::Write;
        for s in values.0.values().filter(|s| !s.is_empty()) {
            self.0.push(Zeroizing::new(s.clone()));
            if s.encode_utf16().count() < 4 {
                continue;
            }
            let mut uri = Zeroizing::new(String::with_capacity(s.len() * 3));
            for b in s.bytes() {
                if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
                    uri.push(char::from(b))
                } else {
                    let _ = write!(&mut *uri, "%{b:02X}");
                }
            }
            if *uri != *s {
                self.0.push(uri)
            }
            self.0.push(Zeroizing::new(STANDARD.encode(s)));
            self.0.push(Zeroizing::new(URL_SAFE_NO_PAD.encode(s)));
            if let Ok(escaped) = serde_json::to_string(s) {
                let escaped = Zeroizing::new(escaped);
                if &escaped[1..escaped.len() - 1] != s {
                    self.0
                        .push(Zeroizing::new(escaped[1..escaped.len() - 1].to_owned()))
                }
            }
        }
    }
    pub fn contains(&self, text: &str) -> bool {
        self.0.iter().any(|s| text.contains(s.as_str()))
    }
    pub fn redact(mut self, text: &str) -> String {
        self.0.sort_by_key(|s| std::cmp::Reverse(s.len()));
        let mut out = Zeroizing::new(text.to_owned());
        for value in self.0 {
            if out.contains(value.as_str()) {
                out = Zeroizing::new(out.replace(value.as_str(), "[已隐藏]"))
            }
        }
        std::mem::take(&mut *out)
    }
}
pub fn merge(form: &Value, input: &Value, previous: Option<(&Value, &Values)>) -> Result<Values> {
    let fields = fields(form)?;
    let obj = input
        .as_object()
        .ok_or_else(|| invalid("私密信息格式无效"))?;
    for k in obj.keys() {
        if !fields.iter().any(|f| f["key"] == *k) {
            return Err(invalid(
                if k.len() <= 32 && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                    format!("存在未知字段：{k}")
                } else {
                    "存在未知字段".to_string()
                },
            ));
        }
    }
    let mut out = Values::default();
    let mut bytes = 0;
    for f in fields {
        let key = string(f, "key")?;
        let label = string(f, "label")?;
        let kind = string(f, "type")?;
        let mut s = match &input[key] {
            Value::Null => "",
            Value::String(s) => s,
            _ => return Err(invalid(format!("字段「{label}」格式无效"))),
        };
        if matches!(kind, "text" | "email" | "url") {
            s = s.trim()
        }
        if s.is_empty() {
            if let Some((old, values)) = previous
                && self::fields(old)?.iter().any(|v| v["key"] == key)
            {
                s = values.field(key).unwrap_or("");
            }
            if s.is_empty() && f["required"] != false {
                return Err(invalid(format!("请填写「{label}」")));
            }
        } else {
            if kind == "multiline" {
                if s.contains('\0') {
                    return Err(invalid(format!("「{label}」包含无效字符")));
                }
            } else if controls(s) {
                return Err(invalid(format!("「{label}」不能包含换行或无效字符")));
            }
            if kind == "email" && !EMAIL.is_match(s) {
                return Err(invalid(format!("「{label}」不是有效的邮箱地址")));
            }
            if kind == "url" {
                let url = url::Url::parse(s).map_err(|_| {
                    invalid(format!("「{label}」须为有效的 http:// 或 https:// 地址"))
                })?;
                if !matches!(url.scheme(), "http" | "https") {
                    return Err(invalid(format!(
                        "「{label}」仅支持 http:// 或 https:// 地址"
                    )));
                }
            }
        }
        bytes += s.len();
        if bytes > 16384 {
            return Err(invalid("私密信息总长度不能超过 16 KB"));
        }
        if !s.is_empty() {
            out.0.insert(key.to_owned(), s.to_owned());
        }
    }
    Ok(out)
}
impl Values {
    pub fn restrict(mut self, keys: &[String]) -> Self {
        self.0.retain(|k, v| {
            if keys.contains(k) {
                true
            } else {
                v.zeroize();
                false
            }
        });
        self
    }
}
pub enum Delivery {
    Accepted,
    Dead,
    Busy,
    External {
        kind: String,
        destination: String,
        payload_ref: String,
    },
}
pub trait Wake<T>: Send + Sync {
    fn route<'a>(
        &'a self,
        tx: &'a mut T,
        row: &'a Value,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<Delivery>> + Send + 'a>>;
}
