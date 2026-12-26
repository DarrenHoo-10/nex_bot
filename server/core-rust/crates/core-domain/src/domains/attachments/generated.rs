//! Images already decoded by D15 use the same D14 limits, format checks
//! and encrypted storage representation as an owner upload.
use super::*;
use crate::legacy_crypto::WorkspaceCipher;
use base64::{Engine, engine::general_purpose::STANDARD};

pub fn generated_image(
    bot: &str,
    declared: &str,
    bytes: &[u8],
    cipher: &WorkspaceCipher,
) -> Result<Upload> {
    if bytes.len() > 5 * MB {
        return Err(bad("生成的图片超过 5 MB"));
    }
    let extension = match mime(bytes) {
        "image/png" if declared == "image/png" => "png",
        "image/jpeg" if declared == "image/jpeg" && bytes.get(2) == Some(&255) => "jpg",
        "image/webp" if declared == "image/webp" => "webp",
        _ => return Err(bad("生图服务返回了无效图片")),
    };
    upload(
        &serde_json::json!({"botId":bot,"name":format!("生成图片.{extension}"),"data":STANDARD.encode(bytes)}),
        cipher,
    )
}
