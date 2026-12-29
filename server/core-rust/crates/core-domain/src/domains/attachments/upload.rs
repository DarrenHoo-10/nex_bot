use super::*;
use crate::{legacy_crypto::WorkspaceCipher, legacy_digest::hash};
use base64::{Engine, engine::general_purpose::STANDARD};
use uuid::Uuid;

fn filename(data: &Value) -> Result<String> {
    Ok(required(data, "name", 200)?.replace(['\\', '/', '\r', '\n', '\0'], "_"))
}
pub fn mime(b: &[u8]) -> &'static str {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        return "image/png";
    }
    if b.starts_with(&[255, 216]) {
        return "image/jpeg";
    }
    if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") {
        return "image/webp";
    }
    if b.len() >= 13 && (b.starts_with(b"GIF89a") || b.starts_with(b"GIF87a")) {
        return "image/gif";
    }
    if b.starts_with(b"%PDF") {
        return "application/pdf";
    }
    if b.len() >= 12 && &b[4..8] == b"ftyp" {
        let size = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize;
        let size = if size == 0 { 4096 } else { size };
        let major = &b[8..12];
        if (12..=b.len().max(4096)).contains(&size)
            && !matches!(
                major,
                b"heic"
                    | b"heix"
                    | b"hevc"
                    | b"hevx"
                    | b"heim"
                    | b"heis"
                    | b"mif1"
                    | b"msf1"
                    | b"avif"
                    | b"avis"
                    | b"M4A "
                    | b"M4B "
                    | b"M4P "
                    | b"mp4a"
                    | b"jp2 "
                    | b"jpx "
                    | b"jxl "
            )
        {
            let mut qt = false;
            for (i, brand) in b[8..size.min(b.len()).min(4096)]
                .as_chunks::<4>()
                .0
                .iter()
                .enumerate()
            {
                if i == 1 {
                    continue;
                }
                if brand == b"qt  " {
                    if i == 0 {
                        return "video/quicktime";
                    }
                    qt = true
                }
                if matches!(
                    brand,
                    b"isom"
                        | b"iso2"
                        | b"iso3"
                        | b"iso4"
                        | b"iso5"
                        | b"iso6"
                        | b"mp41"
                        | b"mp42"
                        | b"mp71"
                        | b"avc1"
                        | b"hvc1"
                        | b"hev1"
                        | b"M4V "
                        | b"M4VH"
                        | b"M4VP"
                        | b"3gp4"
                        | b"3gp5"
                        | b"3gp6"
                        | b"3gp7"
                        | b"3g2a"
                        | b"dash"
                        | b"msnv"
                        | b"f4v "
                        | b"kddi"
                        | b"mmp4"
                        | b"ndas"
                        | b"ndsc"
                        | b"ndsh"
                        | b"ndsm"
                        | b"ndsp"
                        | b"ndss"
                        | b"ndxc"
                        | b"ndxh"
                        | b"ndxm"
                        | b"ndxp"
                        | b"ndxs"
                ) {
                    return "video/mp4";
                }
            }
            if qt {
                return "video/quicktime";
            }
        }
    }
    if b.len() >= 12 && b.starts_with(&[26, 69, 223, 163]) {
        let bytes = &b[4..128.min(b.len())];
        for (i, tag) in bytes.windows(2).enumerate() {
            if tag == [66, 130]
                && bytes[i + 2..bytes.len().min(i + 10)]
                    .windows(4)
                    .any(|v| v == b"webm")
            {
                return "video/webm";
            }
        }
    }
    "application/octet-stream"
}
pub struct Upload {
    pub file: File,
    pub ciphertext: String,
    pub part: Option<Part>,
}
pub struct Part {
    pub index: i32,
    pub count: i32,
    pub digest: String,
}
/// An archive consists of independently encoded chunks. Reconstruct and
/// verify the raw size before changing encryption or attachment authority.
pub fn forward_payload(
    parts: impl IntoIterator<Item = Result<String>>,
    size: i64,
) -> Result<String> {
    let expected = usize::try_from(size)
        .ok()
        .filter(|s| (1..=MAX_ARCHIVE).contains(s))
        .ok_or(crate::CoreError::TooLarge)?;
    let mut raw = Vec::new();
    for part in parts {
        let part = part?;
        if part.len() > (expected - raw.len()).div_ceil(3) * 4 {
            return Err(bad("附件完整性校验失败"));
        }
        STANDARD
            .decode_vec(part, &mut raw)
            .map_err(|_| bad("附件完整性校验失败"))?;
        if raw.len() > expected {
            return Err(bad("附件完整性校验失败"));
        }
    }
    if raw.len() != expected {
        return Err(bad("附件完整性校验失败"));
    }
    Ok(STANDARD.encode(raw))
}

pub fn upload(data: &Value, cipher: &WorkspaceCipher) -> Result<Upload> {
    let encoded = data["data"].as_str().unwrap_or_default().trim();
    if encoded.len() > (25 * MB).div_ceil(3) * 4 {
        return Err(bad("视频不能超过 25 MB"));
    }
    let bytes = STANDARD.decode(encoded).map_err(|_| bad("文件编码无效"))?;
    if bytes.is_empty() {
        return Err(bad("文件编码无效"));
    }
    let mime = mime(&bytes);
    if mime.starts_with("video/") {
        if bytes.len() > 25 * MB {
            return Err(bad("视频不能超过 25 MB"));
        }
    } else if bytes.len() > 5 * MB {
        return Err(bad("文件不能超过 5 MB"));
    }
    Ok(Upload {
        file: File {
            id: Uuid::new_v4().to_string(),
            bot_id: required(data, "botId", 100)?,
            name: filename(data)?,
            mime: mime.into(),
            size: bytes.len() as i64,
        },
        ciphertext: cipher.encrypt(encoded)?,
        part: None,
    })
}
pub enum Archive {
    Cancel(String, String),
    Part(Upload),
}
fn archive_type(name: &str) -> Option<(&'static str, &'static [&'static [u8]])> {
    Some(match name.rsplit_once('.')?.1.to_lowercase().as_str() {
        "zip" => (
            "application/zip",
            &[b"PK\x03\x04", b"PK\x05\x06", b"PK\x07\x08"],
        ),
        "rar" => (
            "application/vnd.rar",
            &[b"Rar!\x1a\x07\0", b"Rar!\x1a\x07\x01\0"],
        ),
        "7z" => ("application/x-7z-compressed", &[b"7z\xbc\xaf\x27\x1c"]),
        "tar" => ("application/x-tar", &[]),
        "gz" | "tgz" => ("application/gzip", &[b"\x1f\x8b\x08"]),
        "bz2" => ("application/x-bzip2", &[b"BZh"]),
        "xz" => ("application/x-xz", &[b"\xfd7zXZ\0"]),
        _ => return None,
    })
}
pub fn archive(data: &Value, cipher: &WorkspaceCipher) -> Result<Archive> {
    let bot_id = required(data, "botId", 100)?;
    let invalid = || bad("压缩包上传参数无效");
    let id = data["uploadId"]
        .as_str()
        .ok_or_else(invalid)?
        .to_ascii_lowercase();
    let uuid = Uuid::parse_str(&id).map_err(|_| invalid())?;
    if uuid.to_string() != id
        || uuid.get_version_num() != 4
        || uuid.get_variant() != uuid::Variant::RFC4122
    {
        return Err(invalid());
    }
    if data["cancel"] == true {
        return Ok(Archive::Cancel(id, bot_id));
    }
    let name = filename(data)?;
    let (mime, magic) = archive_type(&name).ok_or_else(invalid)?;
    let size = data["size"]
        .as_u64()
        .filter(|v| *v > 0)
        .ok_or_else(invalid)?;
    let index = data["part"].as_u64().ok_or_else(invalid)?;
    if size > MAX_ARCHIVE as u64 {
        return Err(bad("压缩包不能超过 100 MB"));
    }
    let count = (size as usize).div_ceil(PART);
    let invalid_part = || bad("压缩包分片无效");
    if index >= count as u64 {
        return Err(invalid_part());
    }
    let n = PART.min(size as usize - index as usize * PART);
    let encoded = data["data"]
        .as_str()
        .filter(|s| s.len() == n.div_ceil(3) * 4)
        .ok_or_else(invalid_part)?;
    let bytes = STANDARD.decode(encoded).map_err(|_| invalid_part())?;
    let header = if mime == "application/x-tar" {
        bytes.len() >= 512 && &bytes[257..262] == b"ustar"
    } else {
        magic.iter().any(|p| bytes.starts_with(p))
    };
    if bytes.len() != n || index == 0 && !header {
        return Err(bad("压缩包格式或分片无效"));
    }
    Ok(Archive::Part(Upload {
        file: File {
            id,
            name,
            mime: mime.into(),
            bot_id,
            size: size as i64,
        },
        part: Some(Part {
            index: index as i32,
            count: count as i32,
            digest: hash(encoded),
        }),
        ciphertext: cipher.encrypt(encoded)?,
    }))
}

#[test]
fn forwarding_verifies_archive_chunks_before_rebinding() {
    assert_eq!(
        forward_payload([Ok("YQ==".into()), Ok("Yg==".into())], 2).unwrap(),
        "YWI="
    );
    assert!(forward_payload([Ok("Yg==".into())], 2).is_err());
    assert!(forward_payload([Ok("YWI=".into())], 1).is_err());
    assert!(forward_payload([Ok("bad+".into())], 0).is_err());
}
