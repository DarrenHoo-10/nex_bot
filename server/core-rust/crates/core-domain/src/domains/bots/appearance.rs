use super::*;
use base64::{
    Engine, alphabet,
    engine::{GeneralPurpose, GeneralPurposeConfig},
};
const MAX: usize = 10 * 1024 * 1024;
pub fn valid_id(id: &str) -> bool {
    (8..=64).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}
pub fn appearance(v: &Value) -> Result<Value> {
    if !v.is_object() {
        return Err(fail("头像配置无效"));
    }
    let id = v["id"].as_str().unwrap_or_default();
    let valid = match v["kind"].as_str() {
        Some("plush") => matches!(
            id,
            "blue" | "green" | "apricot" | "iris" | "petal" | "slate" | "gold" | "lagoon" | "berry"
        ),
        Some("external") => matches!(id, "grok" | "muse" | "dot"),
        Some("custom") => valid_id(id),
        _ => false,
    };
    if !valid {
        return Err(fail("请选择有效的头像"));
    }
    Ok(json!({"kind":v["kind"],"id":id}))
}
pub fn custom(v: &Value) -> Option<&str> {
    if v["kind"] == "custom" {
        v["id"].as_str().filter(|id| valid_id(id))
    } else {
        None
    }
}
pub fn avatar(raw: &str) -> Result<(&'static str, Vec<u8>)> {
    let invalid = || fail("图片编码无效");
    let large = || fail("图片不能超过 10 MB");
    if raw.is_empty() {
        return Err(invalid());
    }
    if raw.len() > MAX.div_ceil(3) * 4 {
        return Err(large());
    }
    let decoder = GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true),
    );
    let bytes = decoder.decode(raw).map_err(|_| invalid())?;
    if bytes.is_empty() {
        return Err(fail("图片内容为空"));
    }
    if bytes.len() > MAX {
        return Err(large());
    }
    let mime = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(&[255, 216, 255]) {
        "image/jpeg"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else {
        return Err(fail("仅支持 PNG、JPG、WebP 或 GIF 图片"));
    };
    Ok((mime, bytes))
}
