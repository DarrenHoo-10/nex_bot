//! Off-thread preparation for `device.read` image/video chat publication
//! (`server/personal-os/runtime.ts:publishDeviceImage` parity).
//!
//! Operates strictly on the already D16-masked result value (`DeviceMasks::prepare_value`).
//! Never performs network I/O, never fetches external URLs, never reads Core local
//! paths, and derives workspace/bot/session/OSS-key bindings exclusively from
//! verified Core state.
use crate::domains::attachments::Files;
use core_domain::domains::{attachments, conversations::prefix};
use core_store::domains::devices::{DeviceReadTarget, PreparedReadMedia, PreparedUpload};
use serde_json::{Map, Value, json};

const MAX_IMAGE_BYTES: usize = 5 * attachments::MB;
const MAX_VIDEO_BYTES: usize = 25 * attachments::MB;
const MAX_NAME_UTF16: usize = 200;

/// Inspects an already-masked `device.read` result object on a blocking worker.
///
/// Returns `Some((media, staged_oss_id))` when either:
/// - raw `videos` bytes must be stripped from the settled tool result, or
/// - a valid image/video upload has been encrypted for D14/D07 publication.
///
/// Any invalid base64, spoofed MIME, or oversized media is rejected cleanly
/// without failing the DCP receipt; raw `videos` payloads are still stripped.
pub(super) fn prepare(
    masked: &Value,
    target: Option<&DeviceReadTarget>,
    files: Option<&Files>,
) -> Option<(PreparedReadMedia, Option<String>)> {
    let map = masked.as_object()?;
    let has_videos_key = map.contains_key("videos");
    let first_image = map
        .get("images")
        .and_then(Value::as_array)
        .and_then(|items| items.first());
    let first_video = map
        .get("videos")
        .and_then(Value::as_array)
        .and_then(|items| items.first());

    let is_video = first_image.is_none() && (first_video.is_some() || has_videos_key);
    let stripped = if is_video {
        let mut out = Map::new();
        for key in ["path", "mime", "size", "masked"] {
            if let Some(value) = map.get(key) {
                out.insert(key.into(), value.clone());
            }
        }
        Some(Value::Object(out))
    } else if has_videos_key {
        // Never retain raw video bytes even if a rogue device supplies both
        // `images` and `videos` keys in the same `device.read` result.
        let mut out = map.clone();
        out.remove("videos");
        Some(Value::Object(out))
    } else {
        None
    };

    let data = first_image
        .or(first_video)
        .and_then(|item| item.get("data"))
        .and_then(Value::as_str);

    let upload = match (data, target, files) {
        (Some(raw_b64), Some(target), Some(files)) => build_upload(
            map.get("path").and_then(Value::as_str),
            raw_b64,
            is_video,
            &target.bot_id,
            files,
        ),
        _ => None,
    };

    let staged_oss_id = upload
        .as_ref()
        .and_then(|item| item.object_key.as_ref().map(|_| item.file.id.clone()));

    if upload.is_none() && stripped.is_none() {
        return None;
    }

    Some((
        PreparedReadMedia {
            is_video,
            stripped,
            upload,
        },
        staged_oss_id,
    ))
}

fn build_upload(
    raw_path: Option<&str>,
    raw_b64: &str,
    is_video: bool,
    bot_id: &str,
    files: &Files,
) -> Option<PreparedUpload> {
    let encoded = raw_b64.trim();
    let max_bytes = if is_video {
        MAX_VIDEO_BYTES
    } else {
        MAX_IMAGE_BYTES
    };
    if encoded.is_empty() || encoded.len() > max_bytes.div_ceil(3) * 4 {
        return None;
    }
    let name = sanitize_media_name(raw_path, is_video);
    let uploaded = attachments::upload(
        &json!({
            "botId": bot_id,
            "name": name,
            "data": encoded,
        }),
        &files.key,
    )
    .ok()?;
    let mime_ok = if is_video {
        matches!(
            uploaded.file.mime.as_str(),
            "video/mp4" | "video/webm" | "video/quicktime"
        ) && uploaded.file.size > 0
            && uploaded.file.size <= MAX_VIDEO_BYTES as i64
    } else {
        matches!(
            uploaded.file.mime.as_str(),
            "image/png" | "image/jpeg" | "image/webp" | "image/gif"
        ) && uploaded.file.size > 0
            && uploaded.file.size <= MAX_IMAGE_BYTES as i64
    };
    if !mime_ok {
        return None;
    }
    let object_key = match &files.objects {
        Some(oss) => Some(oss.key(&uploaded.file.id).ok()?),
        None => None,
    };
    let label = sanitize_markdown_label(&uploaded.file.name, is_video);
    Some(PreparedUpload {
        file: uploaded.file,
        ciphertext: uploaded.ciphertext,
        label,
        object_key,
    })
}

fn sanitize_media_name(raw_path: Option<&str>, is_video: bool) -> String {
    let fallback = if is_video { "视频.mp4" } else { "图片" };
    let Some(segment) = raw_path
        .unwrap_or_default()
        .rsplit(['/', '\\'])
        .next()
        .map(|s| {
            s.chars()
                .filter(|c| *c >= ' ' && *c != '\x7f' && *c != '\0')
                .collect::<String>()
        })
    else {
        return fallback.into();
    };
    let trimmed = segment.trim();
    if trimmed.is_empty() || matches!(trimmed, "." | "..") {
        return fallback.into();
    }
    let bounded = prefix(trimmed, MAX_NAME_UTF16);
    let bounded = bounded.trim();
    if bounded.is_empty() || matches!(bounded, "." | "..") {
        fallback.into()
    } else {
        bounded.to_owned()
    }
}

fn sanitize_markdown_label(name: &str, is_video: bool) -> String {
    let fallback = if is_video { "视频.mp4" } else { "图片" };
    let cleaned = name.replace(['[', ']', '\\', '\r', '\n', '\0'], " ");
    if cleaned.trim().is_empty() {
        fallback.into()
    } else {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use core_domain::{
        access::WorkspaceContext,
        domains::{
            attachments::{Authorization, Record, References, Snapshot, Tool},
            devices::computer::mask_device_value,
            sync_push::Pending,
            vault::Masks,
        },
        legacy_crypto::WorkspaceCipher,
        ports::Call,
    };
    use core_store::{
        domains::devices::finalize_device_read_json,
        postgres::{PgRead, PgWrite},
    };
    use std::sync::Arc;

    struct DummyAuth;
    impl Authorization for DummyAuth {
        fn recheck<'a>(&'a self, _: &'a WorkspaceContext, _: &'a Call) -> Pending<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }

    struct DummyRefs;
    impl References<PgRead, PgWrite> for DummyRefs {
        fn visible<'a>(
            &'a self,
            _: &'a mut PgRead,
            _: &'a Record,
            _: Option<&'a str>,
        ) -> Pending<'a, bool> {
            Box::pin(async { Ok(false) })
        }
        fn retained<'a>(&'a self, _: &'a mut PgWrite, _: &'a Record) -> Pending<'a, bool> {
            Box::pin(async { Ok(true) })
        }
        fn cli_bytes<'a>(&'a self, _: &'a mut PgWrite) -> Pending<'a, i64> {
            Box::pin(async { Ok(0) })
        }
        fn cli_object<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
            Box::pin(async { Ok(false) })
        }
        fn tool<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, Option<Tool>> {
            Box::pin(async { Ok(None) })
        }
        fn snapshot<'a>(
            &'a self,
            _: &'a mut PgRead,
            _: Option<&'a str>,
            _: &'a str,
        ) -> Pending<'a, Option<Snapshot>> {
            Box::pin(async { Ok(None) })
        }
    }

    fn test_files() -> Files {
        Files {
            key: WorkspaceCipher::from_root(&[17; 32], None).unwrap(),
            objects: None,
            root: None,
            auth: Arc::new(DummyAuth),
            references: Arc::new(DummyRefs),
        }
    }

    fn test_target() -> DeviceReadTarget {
        DeviceReadTarget {
            task_id: "task-1".into(),
            bot_id: "bot-1".into(),
            conversation_id: "conv-1".into(),
            session_id: "sess-1".into(),
            run_generation: 1,
        }
    }

    fn sample_png() -> Vec<u8> {
        b"\x89PNG\r\n\x1a\nfake-png-payload".to_vec()
    }

    fn sample_mp4() -> Vec<u8> {
        let mut bytes = vec![0, 0, 0, 20];
        bytes.extend_from_slice(b"ftypisom\0\0\0\0isom");
        bytes
    }

    #[test]
    fn prepares_valid_image_and_preserves_model_images() {
        let files = test_files();
        let target = test_target();
        let png_b64 = STANDARD.encode(sample_png());
        let masked = json!({
            "path": "C:\\Users\\alice\\Desktop\\shot[1].png",
            "mime": "image/png",
            "size": 24,
            "images": [{"type": "image", "mimeType": "image/png", "data": png_b64}]
        });

        let (media, oss_id) = prepare(&masked, Some(&target), Some(&files)).unwrap();
        assert!(oss_id.is_none());
        assert!(!media.is_video);
        assert!(media.stripped.is_none());
        let upload = media.upload.as_ref().unwrap();
        assert_eq!(upload.file.bot_id, "bot-1");
        assert_eq!(upload.file.name, "shot[1].png");
        assert_eq!(upload.file.mime, "image/png");
        assert_eq!(upload.file.size, sample_png().len() as i64);
        assert_eq!(upload.label, "shot 1 .png");
        // Images keep original masked JSON intact for model reading.
        assert!(
            finalize_device_read_json(&media, Some(&upload.file.id))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn prepares_valid_video_strips_raw_bytes_and_gates_published_flag() {
        let files = test_files();
        let target = test_target();
        let mp4_b64 = STANDARD.encode(sample_mp4());
        // Include hostile device-supplied fields that must never survive stripping.
        let masked = json!({
            "path": "../../evil/clip.mp4",
            "mime": "video/mp4",
            "size": sample_mp4().len(),
            "published": true,
            "url": "https://evil.example/hijack.mp4",
            "attachmentId": "stolen-id",
            "videos": [{"type": "video", "mimeType": "video/mp4", "data": mp4_b64}]
        });

        let (media, _) = prepare(&masked, Some(&target), Some(&files)).unwrap();
        assert!(media.is_video);
        let upload = media.upload.as_ref().unwrap();
        assert_eq!(upload.file.bot_id, "bot-1");
        assert_eq!(upload.file.name, "clip.mp4");
        assert_eq!(upload.file.mime, "video/mp4");

        // When publish fails/skipped, stripped result has NO published/url/attachmentId/videos.
        let (unpublished_json, _) = finalize_device_read_json(&media, None).unwrap().unwrap();
        let unpublished: Value = serde_json::from_str(&unpublished_json).unwrap();
        assert_eq!(unpublished["path"], "../../evil/clip.mp4");
        assert_eq!(unpublished["mime"], "video/mp4");
        assert!(unpublished.get("videos").is_none());
        assert!(unpublished.get("published").is_none());
        assert!(unpublished.get("url").is_none());
        assert!(unpublished.get("attachmentId").is_none());

        // When publish succeeds, video result contains ONLY server-owned metadata.
        let (published_json, _) = finalize_device_read_json(&media, Some(&upload.file.id))
            .unwrap()
            .unwrap();
        let published: Value = serde_json::from_str(&published_json).unwrap();
        assert_eq!(published["attachmentId"], upload.file.id);
        assert_eq!(
            published["url"],
            format!("/api/attachments/{}", upload.file.id)
        );
        assert_eq!(published["published"], true);
        assert!(published.get("videos").is_none());
    }

    #[test]
    fn rejects_spoofed_mime_oversized_and_tainted_media_while_stripping_videos() {
        let files = test_files();
        let target = test_target();

        // Spoofed HTML inside images[0] is rejected.
        let html_b64 = STANDARD.encode(b"<html><script>alert(1)</script></html>");
        let spoofed_img = json!({
            "path": "x.png",
            "images": [{"type": "image", "mimeType": "image/png", "data": html_b64}]
        });
        assert!(prepare(&spoofed_img, Some(&target), Some(&files)).is_none());

        // Spoofed PDF inside videos[0] is rejected AND videos base64 is still stripped.
        let pdf_b64 = STANDARD.encode(b"%PDF-1.7 fake");
        let spoofed_vid = json!({
            "path": "x.mp4",
            "mime": "video/mp4",
            "size": 13,
            "videos": [{"type": "video", "mimeType": "video/mp4", "data": pdf_b64}]
        });
        let (media, _) = prepare(&spoofed_vid, Some(&target), Some(&files)).unwrap();
        assert!(media.is_video);
        assert!(media.upload.is_none());
        let (stripped_json, _) = finalize_device_read_json(&media, None).unwrap().unwrap();
        assert!(!stripped_json.contains("videos"));
        assert!(!stripped_json.contains(&pdf_b64));

        // Oversized image (> 5 MB) is rejected.
        let mut big_png = sample_png();
        big_png.resize(MAX_IMAGE_BYTES + 1, b'x');
        let big_img = json!({
            "path": "big.png",
            "images": [{"type": "image", "mimeType": "image/png", "data": STANDARD.encode(&big_png)}]
        });
        assert!(prepare(&big_img, Some(&target), Some(&files)).is_none());

        // Vault-tainted image is dropped by D16 mask_device_value before prepare sees it.
        let mut tainted_bytes = sample_png();
        tainted_bytes.extend_from_slice(b"super-secret-token-value");
        let raw_tainted = json!({
            "path": "secret.png",
            "images": [{"type": "image", "mimeType": "image/png", "data": STANDARD.encode(&tainted_bytes)}]
        });
        let mut masks = Masks::default();
        masks.include_injected("super-secret-token-value");
        let (masked_val, count) = mask_device_value(&raw_tainted, &masks);
        assert_eq!(count, 1);
        assert!(prepare(&masked_val, Some(&target), Some(&files)).is_none());

        // Rogue payload with both images and videos strips videos while keeping valid images.
        let both = json!({
            "path": "both.png",
            "images": [{"type": "image", "mimeType": "image/png", "data": STANDARD.encode(sample_png())}],
            "videos": [{"type": "video", "mimeType": "video/mp4", "data": STANDARD.encode(sample_mp4())}]
        });
        let (media, _) = prepare(&both, Some(&target), Some(&files)).unwrap();
        assert!(!media.is_video);
        assert!(media.upload.is_some());
        let (cleaned_json, _) = finalize_device_read_json(&media, Some("att-1"))
            .unwrap()
            .unwrap();
        let cleaned: Value = serde_json::from_str(&cleaned_json).unwrap();
        assert!(cleaned.get("images").is_some());
        assert!(cleaned.get("videos").is_none());
        assert!(cleaned.get("published").is_none());
    }

    #[test]
    fn sanitizes_path_names_and_markdown_labels() {
        assert_eq!(sanitize_media_name(Some(""), false), "图片");
        assert_eq!(sanitize_media_name(Some(".."), true), "视频.mp4");
        assert_eq!(sanitize_media_name(Some("/"), false), "图片");
        assert_eq!(
            sanitize_media_name(Some("https://evil.test/a/b/pic.png"), false),
            "pic.png"
        );
        assert_eq!(
            sanitize_media_name(Some(&"a".repeat(250)), false).len(),
            200
        );
        assert_eq!(sanitize_markdown_label("a[b]\\c\nd", false), "a b  c d");
        assert_eq!(sanitize_markdown_label("[]\\", true), "视频.mp4");
    }

    #[test]
    fn binds_staged_oss_key_strictly_to_workspace_prefix() {
        let oss = crate::domains::attachments::oss::Oss::new(
            "core-alpha",
            "https://oss-cn-hangzhou.aliyuncs.com",
            "test-bucket".into(),
            "ak-fixture".into(),
            "sk-fixture".into(),
        )
        .unwrap();
        let files = Files {
            key: WorkspaceCipher::from_root(&[19; 32], None).unwrap(),
            objects: Some(oss),
            root: None,
            auth: Arc::new(DummyAuth),
            references: Arc::new(DummyRefs),
        };
        let target = test_target();
        let masked = json!({
            "path": "folder/photo.png",
            "images": [{"type": "image", "mimeType": "image/png", "data": STANDARD.encode(sample_png())}]
        });
        let (media, oss_id) = prepare(&masked, Some(&target), Some(&files)).unwrap();
        let upload = media.upload.as_ref().unwrap();
        assert_eq!(oss_id.as_deref(), Some(upload.file.id.as_str()));
        let key = upload.object_key.as_deref().unwrap();
        assert!(key.starts_with(&format!(
            "nexbot/attachments/v1/{}/",
            core_domain::legacy_digest::hash("core-alpha")
        )));
        assert!(key.ends_with(&format!("{}.enc", upload.file.id)));
        files.objects.as_ref().unwrap().validate(key).unwrap();
    }
}
