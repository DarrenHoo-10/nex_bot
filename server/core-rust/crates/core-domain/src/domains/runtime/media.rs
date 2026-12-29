//! Model-side tool image projection, video byte stripping, secret-safe media
//! masking, and bounded chunk slicing shared across D08 runtime and D04/D14.
use crate::domains::vault::Masks;
use base64::{Engine, engine::general_purpose::STANDARD};
use core_wire::runner::v1::Media;
use serde_json::{Map, Value};

/// Protocol-wide maximum media object size (aligned with `core-runner` and `pi-runner`).
pub const MAX_MEDIA_BYTES: usize = 32 * 1024 * 1024;
/// Global maximum number of images any single tool call may expose to the model.
pub const MAX_TOOL_IMAGES: usize = 2;
pub const MAX_COMPUTER_IMAGES: usize = 2;
pub const MAX_DEVICE_READ_IMAGES: usize = 1;
pub const MAX_ATTACHMENT_READ_IMAGES: usize = 1;
pub const MAX_PHONE_SCREENSHOT_IMAGES: usize = 1;

/// Maximum decoded image bytes per tool:
/// - `device.computer`: protocol cap (screenshots from desktop executor)
/// - `device.read`: 5 MiB (matches `server/personal-os/node.ts`)
/// - `attachment.read`: 5 MiB (matches `core-domain` attachment upload cap)
/// - `device.phone` (`screenshot`): 2,000,000 bytes (matches Android `PhoneScreenshot.kt`)
pub const MAX_COMPUTER_IMAGE_BYTES: usize = MAX_MEDIA_BYTES;
pub const MAX_READ_IMAGE_BYTES: usize = 5 * 1024 * 1024;
pub const MAX_PHONE_SCREENSHOT_BYTES: usize = 2_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolImagePolicy {
    pub max_images: usize,
    pub max_bytes: usize,
    pub allow_failed: bool,
    pub jpeg_only: bool,
}

impl ToolImagePolicy {
    pub fn allows_mime(self, mime: &str) -> bool {
        if self.jpeg_only {
            mime == "image/jpeg"
        } else {
            allowed_image_mime(mime)
        }
    }

    pub fn allows_status(self, status: &str, interrupted: bool) -> bool {
        if interrupted {
            return false;
        }
        if self.allow_failed {
            matches!(status, "succeeded" | "failed")
        } else {
            status == "succeeded"
        }
    }
}

/// Strict allowlist of tools permitted to project model-side `ToolResult.media`
/// image references (`tool-image:<call_id>:<index>`). Arbitrary tools are never
/// allowed to forge model images.
pub fn tool_image_policy(tool_name: &str) -> Option<ToolImagePolicy> {
    match tool_name {
        "device.computer" => Some(ToolImagePolicy {
            max_images: MAX_COMPUTER_IMAGES,
            max_bytes: MAX_COMPUTER_IMAGE_BYTES,
            allow_failed: true,
            jpeg_only: false,
        }),
        "device.read" => Some(ToolImagePolicy {
            max_images: MAX_DEVICE_READ_IMAGES,
            max_bytes: MAX_READ_IMAGE_BYTES,
            allow_failed: false,
            jpeg_only: false,
        }),
        "attachment.read" => Some(ToolImagePolicy {
            max_images: MAX_ATTACHMENT_READ_IMAGES,
            max_bytes: MAX_READ_IMAGE_BYTES,
            allow_failed: false,
            jpeg_only: false,
        }),
        "device.phone" => Some(ToolImagePolicy {
            max_images: MAX_PHONE_SCREENSHOT_IMAGES,
            max_bytes: MAX_PHONE_SCREENSHOT_BYTES,
            allow_failed: false,
            jpeg_only: true,
        }),
        _ => None,
    }
}

pub fn allowed_image_mime(mime: &str) -> bool {
    matches!(mime, "image/png" | "image/jpeg" | "image/webp")
}

fn max_encoded_len(max_bytes: usize) -> usize {
    max_bytes.div_ceil(3).saturating_mul(4)
}

/// Masks a tool result object with `Masks`, dropping any image/video entry whole
/// if its base64 or decoded bytes contain a secret (never corrupting binary
/// payloads with inline redaction markers).
pub fn mask_media_value(value: &Value, masks: &Masks) -> (Value, usize) {
    let Some(map) = value.as_object() else {
        return masks.mask_deep(value);
    };
    let has_media = map.get("images").is_some_and(Value::is_array)
        || map.get("videos").is_some_and(Value::is_array);
    if !has_media {
        return masks.mask_deep(value);
    }
    let mut out = Map::with_capacity(map.len());
    let mut total = 0usize;
    for (k, v) in map {
        if matches!(k.as_str(), "images" | "videos")
            && let Some(items) = v.as_array()
        {
            let mut kept = Vec::with_capacity(items.len());
            for item in items {
                if let Some(obj) = item.as_object()
                    && let Some(data) = obj.get("data").and_then(Value::as_str)
                {
                    let tainted = masks.contains(data)
                        || STANDARD
                            .decode(data.as_bytes())
                            .ok()
                            .is_some_and(|raw| masks.contains(&String::from_utf8_lossy(&raw)));
                    if tainted {
                        total += 1;
                        continue;
                    }
                    let mut clean = Map::with_capacity(obj.len());
                    for (ik, iv) in obj {
                        if ik == "data" {
                            clean.insert(ik.clone(), iv.clone());
                        } else {
                            let (mv, c) = masks.mask_deep(iv);
                            total += c;
                            clean.insert(ik.clone(), mv);
                        }
                    }
                    kept.push(Value::Object(clean));
                } else {
                    let (mv, c) = masks.mask_deep(item);
                    total += c;
                    kept.push(mv);
                }
            }
            out.insert(k.clone(), Value::Array(kept));
            continue;
        }
        let (mv, c) = masks.mask_deep(v);
        total += c;
        out.insert(k.clone(), mv);
    }
    (Value::Object(out), total)
}

/// Removes raw `videos` payloads before sending a tool result to the model,
/// preserving top-level video metadata (`path`, `mime`, `size`, `attachmentId`,
/// `url`, `published`, `note`, etc.). Videos are never sent to the model.
pub fn strip_tool_videos(result: &mut Value) -> bool {
    let Some(obj) = result.as_object_mut() else {
        return false;
    };
    let Some(videos) = obj.remove("videos") else {
        return false;
    };
    if !obj.contains_key("mime")
        && let Some(mime) = videos
            .as_array()
            .and_then(|items| items.first())
            .and_then(|item| item.get("mimeType"))
            .and_then(Value::as_str)
            .filter(|m| !m.trim().is_empty())
    {
        obj.insert("mime".into(), Value::String(mime.to_owned()));
    }
    true
}

/// Removes `images` base64 payloads from a tool result object without emitting
/// any `Media` references.
pub fn strip_tool_images(result: &mut Value) -> bool {
    result
        .as_object_mut()
        .and_then(|obj| obj.remove("images"))
        .is_some()
}

/// Returns true when the JSON object carries a non-empty `images` array.
pub fn has_non_empty_images(result: &Value) -> bool {
    result
        .as_object()
        .and_then(|obj| obj.get("images"))
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty())
}

/// Strips base64 `images` from an allowlisted tool result before sending the
/// JSON body over the runner pipe, returning bounded `Media` entries referencing
/// the stored call result via `tool-image:<call_id>:<index>`.
pub fn extract_tool_images(tool_name: &str, result: &mut Value, call_id: &str) -> Vec<Media> {
    let Some(policy) = tool_image_policy(tool_name) else {
        return Vec::new();
    };
    let Some(obj) = result.as_object_mut() else {
        return Vec::new();
    };
    let Some(images) = obj.remove("images") else {
        return Vec::new();
    };
    let Some(items) = images.as_array() else {
        return Vec::new();
    };
    let max_b64 = max_encoded_len(policy.max_bytes);
    let mut media = Vec::new();
    for (idx, item) in items
        .iter()
        .enumerate()
        .take(policy.max_images.min(MAX_TOOL_IMAGES))
    {
        let Some(mime) = item.get("mimeType").and_then(Value::as_str) else {
            continue;
        };
        let Some(data) = item.get("data").and_then(Value::as_str) else {
            continue;
        };
        if !policy.allows_mime(mime) || data.trim().is_empty() || data.len() > max_b64 {
            continue;
        }
        if STANDARD
            .decode(data.as_bytes())
            .ok()
            .is_some_and(|raw| !raw.is_empty() && raw.len() <= policy.max_bytes)
        {
            media.push(Media {
                attachment_ref: format!("tool-image:{call_id}:{idx}"),
                mime: mime.to_owned(),
            });
        }
    }
    media
}

/// Parses a `tool-image:<call_id>:<index>` attachment reference produced by
/// `extract_tool_images`.
pub fn parse_tool_image_ref(reference: &str) -> Option<(&str, usize)> {
    let rest = reference.strip_prefix("tool-image:")?;
    let (call_id, idx_str) = rest.rsplit_once(':')?;
    if call_id.is_empty()
        || call_id.len() > 100
        || call_id.contains(':')
        || call_id.chars().any(char::is_control)
    {
        return None;
    }
    let idx: usize = idx_str.parse().ok()?;
    (idx < MAX_TOOL_IMAGES).then_some((call_id, idx))
}

/// Extracts and decodes the `index`-th image bytes from a stored allowlisted
/// tool's `result_json` payload for chunked `MediaRead` streaming.
pub fn decode_stored_tool_image(
    tool_name: &str,
    result_json: &str,
    index: usize,
) -> Option<Vec<u8>> {
    let policy = tool_image_policy(tool_name)?;
    if index >= policy.max_images.min(MAX_TOOL_IMAGES) {
        return None;
    }
    let value: Value = serde_json::from_str(result_json).ok()?;
    let item = value.get("images")?.as_array()?.get(index)?;
    let mime = item.get("mimeType").and_then(Value::as_str)?;
    let data = item.get("data").and_then(Value::as_str)?;
    if !policy.allows_mime(mime)
        || data.trim().is_empty()
        || data.len() > max_encoded_len(policy.max_bytes)
    {
        return None;
    }
    let bytes = STANDARD.decode(data.as_bytes()).ok()?;
    (!bytes.is_empty() && bytes.len() <= policy.max_bytes).then_some(bytes)
}

/// Slices a validated decoded image buffer for a `MediaRead` chunk response,
/// enforcing offset, limit, and maximum image size invariants matching
/// `core-runner` protocol validation.
pub fn slice_media_chunk(
    bytes: &[u8],
    offset: u64,
    limit: u32,
    max_bytes: usize,
) -> Option<(String, bool)> {
    let cap = max_bytes.min(MAX_MEDIA_BYTES);
    if limit == 0 || bytes.is_empty() || bytes.len() > cap {
        return None;
    }
    let total = bytes.len() as u64;
    if offset > total || (offset == total && offset == 0) {
        return None;
    }
    let start = usize::try_from(offset).ok()?;
    let end = start.saturating_add(limit as usize).min(bytes.len());
    let data = STANDARD.encode(&bytes[start..end]);
    Some((data, end >= bytes.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn device_read_extracts_large_image_and_enforces_count_size_and_mime_caps() {
        let large_png = vec![0x89_u8; 600 * 1024];
        let large_b64 = STANDARD.encode(&large_png);
        assert!(large_b64.len() > 512 * 1024);

        let mut payload = json!({
            "path": "screenshots/big.png",
            "mime": "image/png",
            "size": large_png.len(),
            "images": [
                {"type": "image", "mimeType": "image/png", "data": large_b64},
                {"type": "image", "mimeType": "image/png", "data": STANDARD.encode(b"second-ignored")}
            ]
        });
        let stored = payload.to_string();
        let media = extract_tool_images("device.read", &mut payload, "call-dr-1");
        assert!(payload.get("images").is_none());
        assert_eq!(payload["path"], "screenshots/big.png");
        assert_eq!(payload["mime"], "image/png");
        assert_eq!(payload["size"], large_png.len());
        assert_eq!(media.len(), 1);
        assert_eq!(media[0].attachment_ref, "tool-image:call-dr-1:0");
        assert_eq!(media[0].mime, "image/png");
        assert_eq!(
            decode_stored_tool_image("device.read", &stored, 0).as_deref(),
            Some(large_png.as_slice())
        );
        // Second image exceeds device.read max_images (1).
        assert!(decode_stored_tool_image("device.read", &stored, 1).is_none());

        // Over 5 MiB is rejected.
        let oversized = vec![0x42_u8; MAX_READ_IMAGE_BYTES + 1];
        let mut over_payload = json!({
            "path": "huge.png",
            "images": [{"type": "image", "mimeType": "image/png", "data": STANDARD.encode(&oversized)}]
        });
        let over_stored = over_payload.to_string();
        assert!(extract_tool_images("device.read", &mut over_payload, "call-over").is_empty());
        assert!(over_payload.get("images").is_none());
        assert!(decode_stored_tool_image("device.read", &over_stored, 0).is_none());

        // Disallowed formats (gif, svg, video) never produce Media.
        for bad_mime in ["image/gif", "image/svg+xml", "video/mp4"] {
            let mut bad = json!({
                "path": "bad",
                "images": [{"type": "image", "mimeType": bad_mime, "data": STANDARD.encode(b"bytes")}]
            });
            let bad_stored = bad.to_string();
            assert!(extract_tool_images("device.read", &mut bad, "call-bad").is_empty());
            assert!(bad.get("images").is_none());
            assert!(decode_stored_tool_image("device.read", &bad_stored, 0).is_none());
        }
    }

    #[test]
    fn video_stripping_removes_raw_bytes_and_preserves_metadata() {
        let big_video = vec![0x00_u8; 600 * 1024];
        let mut payload = json!({
            "path": "clips/demo.mp4",
            "mime": "video/mp4",
            "size": big_video.len(),
            "attachmentId": "att-v1",
            "url": "/api/attachments/att-v1",
            "published": true,
            "videos": [{"type": "video", "mimeType": "video/mp4", "data": STANDARD.encode(&big_video)}]
        });
        assert!(strip_tool_videos(&mut payload));
        assert!(payload.get("videos").is_none());
        assert_eq!(payload["path"], "clips/demo.mp4");
        assert_eq!(payload["mime"], "video/mp4");
        assert_eq!(payload["size"], big_video.len());
        assert_eq!(payload["attachmentId"], "att-v1");
        assert_eq!(payload["url"], "/api/attachments/att-v1");
        assert_eq!(payload["published"], true);
        assert!(payload.to_string().len() < 512);

        // Missing top-level mime is recovered from video entry metadata.
        let mut no_mime = json!({
            "path": "clips/demo.webm",
            "size": 123,
            "videos": [{"type": "video", "mimeType": "video/webm", "data": STANDARD.encode(b"raw")}]
        });
        assert!(strip_tool_videos(&mut no_mime));
        assert!(no_mime.get("videos").is_none());
        assert_eq!(no_mime["mime"], "video/webm");
    }

    #[test]
    fn phone_screenshot_enforces_jpeg_only_single_image_and_two_million_byte_cap() {
        let ok_jpg = vec![0xff_u8; MAX_PHONE_SCREENSHOT_BYTES];
        let mut ok_payload = json!({
            "text": "已截取手机屏幕",
            "images": [{"type": "image", "mimeType": "image/jpeg", "data": STANDARD.encode(&ok_jpg)}]
        });
        let stored = ok_payload.to_string();
        let media = extract_tool_images("device.phone", &mut ok_payload, "call-phone-1");
        assert!(ok_payload.get("images").is_none());
        assert_eq!(media.len(), 1);
        assert_eq!(media[0].attachment_ref, "tool-image:call-phone-1:0");
        assert_eq!(media[0].mime, "image/jpeg");
        assert_eq!(
            decode_stored_tool_image("device.phone", &stored, 0)
                .unwrap()
                .len(),
            MAX_PHONE_SCREENSHOT_BYTES
        );

        // 2,000,001 bytes is rejected.
        let too_big = vec![0xff_u8; MAX_PHONE_SCREENSHOT_BYTES + 1];
        let mut over = json!({
            "images": [{"type": "image", "mimeType": "image/jpeg", "data": STANDARD.encode(&too_big)}]
        });
        let over_stored = over.to_string();
        assert!(extract_tool_images("device.phone", &mut over, "call-phone-big").is_empty());
        assert!(over.get("images").is_none());
        assert!(decode_stored_tool_image("device.phone", &over_stored, 0).is_none());

        // Non-JPEG formats (png/webp) are rejected for device.phone.
        for bad_mime in ["image/png", "image/webp", "image/gif"] {
            let mut bad = json!({
                "images": [{"type": "image", "mimeType": bad_mime, "data": STANDARD.encode(b"img")}]
            });
            let bad_stored = bad.to_string();
            assert!(extract_tool_images("device.phone", &mut bad, "call-phone-mime").is_empty());
            assert!(decode_stored_tool_image("device.phone", &bad_stored, 0).is_none());
        }
    }

    #[test]
    fn arbitrary_tools_cannot_forge_media_and_chunks_respect_bounds() {
        let mut forged = json!({
            "output": "ok",
            "images": [{"type": "image", "mimeType": "image/png", "data": STANDARD.encode(b"fake")}]
        });
        let stored = forged.to_string();
        assert!(extract_tool_images("device.exec", &mut forged, "call-exec").is_empty());
        assert!(extract_tool_images("web.fetch", &mut forged, "call-web").is_empty());
        assert!(decode_stored_tool_image("device.exec", &stored, 0).is_none());

        assert_eq!(
            parse_tool_image_ref("tool-image:call-1:0"),
            Some(("call-1", 0))
        );
        assert_eq!(
            parse_tool_image_ref("tool-image:call-1:1"),
            Some(("call-1", 1))
        );
        assert_eq!(parse_tool_image_ref("tool-image:call-1:2"), None);
        assert_eq!(parse_tool_image_ref("tool-image::0"), None);
        assert_eq!(parse_tool_image_ref("tool-image:a:b:0"), None);
        assert_eq!(parse_tool_image_ref("other:call-1:0"), None);

        let bytes = b"abcdefghij";
        let (first, eof1) = slice_media_chunk(bytes, 0, 4, 100).unwrap();
        assert_eq!(STANDARD.decode(first).unwrap(), b"abcd");
        assert!(!eof1);
        let (second, eof2) = slice_media_chunk(bytes, 4, 4, 100).unwrap();
        assert_eq!(STANDARD.decode(second).unwrap(), b"efgh");
        assert!(!eof2);
        let (third, eof3) = slice_media_chunk(bytes, 8, 4, 100).unwrap();
        assert_eq!(STANDARD.decode(third).unwrap(), b"ij");
        assert!(eof3);
        let (tail, eof_tail) = slice_media_chunk(bytes, 10, 4, 100).unwrap();
        assert!(tail.is_empty());
        assert!(eof_tail);
        assert!(slice_media_chunk(bytes, 11, 4, 100).is_none());
        assert!(slice_media_chunk(bytes, 0, 0, 100).is_none());
        assert!(slice_media_chunk(b"", 0, 4, 100).is_none());
        assert!(slice_media_chunk(bytes, 0, 4, 5).is_none());
    }

    #[test]
    fn mask_media_value_drops_tainted_images_whole_for_attachment_read() {
        let mut masks = Masks::default();
        masks.include_injected("super-secret-token-42");
        let clean = STANDARD.encode(b"\x89PNG\r\n\x1a\nclean-image");
        let tainted = STANDARD.encode(b"img-super-secret-token-42-end");
        let raw = json!({
            "name": "report-super-secret-token-42.png",
            "mime": "image/png",
            "images": [
                {"type": "image", "mimeType": "image/png", "data": clean},
                {"type": "image", "mimeType": "image/png", "data": tainted}
            ]
        });
        let (masked, count) = mask_media_value(&raw, &masks);
        assert!(count >= 2);
        assert!(
            !masked["name"]
                .as_str()
                .unwrap()
                .contains("super-secret-token-42")
        );
        assert_eq!(masked["images"].as_array().unwrap().len(), 1);
        assert_eq!(masked["images"][0]["data"], clean);
    }
}
