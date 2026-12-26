//! D25 performs bounded reads. No open DB transaction while a device is slow.
use core_domain::{
    access::WorkspaceContext,
    domains::teams::shots::{self, Batch, Image, MAX_BYTES, Pair, Source},
};
use serde_json::Value;
use std::io::Cursor;
use std::time::Duration;

async fn one(
    source: &dyn Source,
    ctx: &WorkspaceContext,
    key: &str,
    dir: &str,
    path: &Value,
) -> Option<Image> {
    let path = path.as_str()?;
    let root = shots::root(path, dir)?;
    let data = source.read(ctx, key, path, root, MAX_BYTES).await.ok()?;
    if data.truncated || data.bytes.len() > MAX_BYTES || shots::root(&data.path, dir)? != root {
        return None;
    }
    tokio::task::spawn_blocking(move || {
        let mut reader = image::ImageReader::new(Cursor::new(&data.bytes))
            .with_guessed_format()
            .ok()?;
        if !matches!(
            reader.format(),
            Some(image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP)
        ) {
            return None;
        }
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        limits.max_alloc = Some(128 * 1024 * 1024);
        reader.limits(limits);
        let picture = reader.decode().ok()?;
        let (width, height) = (picture.width(), picture.height());
        if width == 0 || height == 0 {
            return None;
        }
        Some(Image {
            bytes: data.bytes,
            width,
            height,
        })
    })
    .await
    .ok()?
}
pub async fn collect(source: &dyn Source, ctx: &WorkspaceContext, plan: &Value) -> Option<Batch> {
    let key = plan["key"].as_str()?;
    let dir = plan["dir"].as_str()?;
    let mut images = vec![];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    for entry in plan["entries"].as_array()?.iter().take(3) {
        let name = entry["name"].as_str()?.to_owned();
        let after = tokio::time::timeout_at(deadline, one(source, ctx, key, dir, &entry["after"]))
            .await
            .ok()
            .flatten();
        let held = plan["known"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|v| v["name"] == name && v["before"].is_object());
        let before = if held {
            None
        } else {
            tokio::time::timeout_at(deadline, one(source, ctx, key, dir, &entry["before"]))
                .await
                .ok()
                .flatten()
        };
        if before.is_some() || after.is_some() {
            images.push(Pair {
                name,
                before,
                after,
            })
        }
        if tokio::time::Instant::now() >= deadline {
            break;
        }
    }
    Some(Batch {
        session: key.into(),
        dir: dir.into(),
        at: plan["at"].as_i64()?,
        images,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    struct Files;
    impl Source for Files {
        fn read<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            _: &'a str,
            path: &'a str,
            _: &'a str,
            _: usize,
        ) -> shots::Read<'a> {
            Box::pin(async move {
                let mut data = Cursor::new(Vec::new());
                image::DynamicImage::new_rgb8(4, 3)
                    .write_to(&mut data, image::ImageFormat::Png)
                    .unwrap();
                Ok(shots::File {
                    path: if path.ends_with("escape.png") {
                        "/tmp/other/escape.png".into()
                    } else {
                        path.into()
                    },
                    bytes: data.into_inner(),
                    truncated: false,
                })
            })
        }
    }
    #[tokio::test]
    async fn capture_checks_resolved_directory_and_dimensions() {
        let (ctx, _) = core_store::test_support::workspace(uuid::Uuid::new_v4(), 1);
        let plan = serde_json::json!({"dir":"nex-shots-abc","key":"d:pi:w","at":1,"entries":[{"name":"ui","after":"/tmp/nex-shots-abc/after.png","before":"/tmp/nex-shots-abc/escape.png"}]});
        let batch = collect(&Files, &ctx, &plan).await.unwrap();
        assert_eq!(batch.images.len(), 1);
        let p = &batch.images[0];
        assert!(p.before.is_none());
        assert_eq!(p.after.as_ref().unwrap().width, 4);
    }
}
