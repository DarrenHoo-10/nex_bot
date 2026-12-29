use super::*;
use axum::body::Bytes;

use std::io::Cursor;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

pub enum Source {
    Memory(Bytes),
    Local(tokio::fs::File),
    Head,
}
pub struct Media<'a> {
    pub source: Source,
    pub size: u64,
    pub name: &'a str,
    pub inline: Option<&'a str>,
    pub ranges: bool,
    pub raw: bool,
    pub etag: Option<&'a str>,
}
fn encode(name: &str) -> String {
    let mut out = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char)
        } else {
            out.push_str(&format!("%{b:02X}"))
        }
    }
    out
}
impl Media<'_> {
    pub async fn serve(self, headers: &HeaderMap, head: bool) -> Result<Response> {
        let size = self.size;
        let mut builder = Response::builder();
        let (start, n) = if self.ranges {
            builder = builder.header("accept-ranges", "bytes");
            match byte_range(headers.get("range").and_then(|h| h.to_str().ok()), size) {
                Range::Full => (0, size),
                Range::Invalid => {
                    return builder
                        .status(416)
                        .header("content-range", format!("bytes */{size}"))
                        .header("cache-control", "no-store")
                        .body(Body::empty())
                        .map_err(|_| CoreError::Internal);
                }
                Range::Part(a, b) => {
                    builder = builder
                        .status(206)
                        .header("content-range", format!("bytes {a}-{b}/{size}"));
                    (a, b - a + 1)
                }
            }
        } else {
            (0, size)
        };
        let disposition = if self.inline.is_some() {
            "inline"
        } else {
            "attachment"
        };
        builder = builder
            .header(
                "content-type",
                self.inline.unwrap_or("application/octet-stream"),
            )
            .header(
                "content-disposition",
                format!("{disposition}; filename*=UTF-8''{}", encode(self.name)),
            )
            .header("content-length", n)
            .header("x-content-type-options", "nosniff");
        if self.raw {
            builder = builder
                .header(
                    "content-security-policy",
                    "sandbox; default-src 'none'; style-src 'unsafe-inline'",
                )
                .header("cache-control", "private, no-store")
        } else if let Some(tag) = self.etag {
            builder = builder
                .header("cache-control", "private, no-cache")
                .header("etag", tag)
                .header("vary", "Cookie, Authorization")
        } else {
            builder = builder.header("cache-control", "no-store")
        }
        let body = if head {
            Body::empty()
        } else {
            match self.source {
                Source::Memory(b) => Body::from(b.slice(start as usize..(start + n) as usize)),
                Source::Head => Body::empty(),
                Source::Local(mut f) => {
                    f.seek(std::io::SeekFrom::Start(start))
                        .await
                        .map_err(|_| CoreError::Internal)?;
                    Body::from_stream(ReaderStream::new(f.take(n)))
                }
            }
        };
        builder.body(body).map_err(|_| CoreError::Internal)
    }
}
pub(crate) fn compact(bytes: Vec<u8>) -> Result<Vec<u8>> {
    let invalid = || bad("图片尺寸过大或格式无效");
    if bytes.len() > 32 * MB {
        return Err(invalid());
    }
    let reader = || {
        image::ImageReader::new(Cursor::new(&bytes))
            .with_guessed_format()
            .map_err(|_| invalid())
    };
    let (w, h) = reader()?.into_dimensions().map_err(|_| invalid())?;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 48000000 {
        return Err(invalid());
    }
    let image = reader()?.decode().map_err(|_| invalid())?;
    for edge in [1920, 1440, 1024, 640] {
        let scale = (f64::from(edge) / f64::from(w.max(h))).min(1.);
        let dimension = |v| ((f64::from(v) * scale).round() as u32).max(1);
        let (width, height) = (dimension(w), dimension(h));
        let rgba = if (w, h) == (width, height) {
            image.to_rgba8()
        } else {
            image.thumbnail_exact(width, height).into_rgba8()
        };
        let out = webp::Encoder::from_rgba(rgba.as_raw(), width, height)
            .encode_simple(false, 80.)
            .map_err(|_| bad("图片压缩失败"))?;
        if out.len() <= 512 * 1024 {
            return Ok(out.to_vec());
        }
    }
    Err(bad("图片压缩失败"))
}
pub(super) async fn download(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    LegacyPath(id): LegacyPath<String>,
    LegacyQuery(q): LegacyQuery<Query>,
    headers: HeaderMap,
    method: Method,
) -> Reply {
    session(&ctx)?;
    let files = app.service::<Files>()?;
    let id = text(Some(&id), 100)?;
    let mut tx = app.store()?.read(&ctx).await?;
    let row = files.authorize(&mut tx, &id, None).await?;
    let file = &row.file;
    let image = q.preview == "1"
        && matches!(
            file.mime.as_str(),
            "image/png" | "image/jpeg" | "image/webp" | "image/gif"
        );
    let video = q.preview == "1"
        && matches!(
            file.mime
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "video/webm" | "video/mp4" | "video/quicktime" | "video/x-m4v"
        );
    let small = image && file.mime != "image/gif" && q.compact == "1";
    let tag = format!("\"{}{id}\"", if small { "compact-v1-" } else { "" });
    if (image || video)
        && !headers.contains_key("range")
        && headers
            .get("if-none-match")
            .is_some_and(|v| v == tag.as_str())
    {
        return Ok(Response::builder()
            .status(304)
            .header("etag", tag)
            .header("vary", "Cookie, Authorization")
            .header("cache-control", "private, no-cache")
            .body(Body::empty())
            .map_err(|_| CoreError::Internal)?);
    }
    let head = method == Method::HEAD;
    if head && q.preview != "1" {
        return Ok(Media {
            source: Source::Head,
            size: file.size as u64,
            name: &file.name,
            inline: None,
            ranges: false,
            raw: false,
            etag: None,
        }
        .serve(&headers, true)
        .await?);
    }
    let blob = tx.attachment_blob(&id).await?;
    drop(tx);
    let mut bytes = files.bytes(blob, &row).await?;
    if small {
        bytes = tokio::task::spawn_blocking(move || compact(bytes))
            .await
            .map_err(|_| CoreError::Internal)??
    }
    files.auth.recheck(&ctx, &call).await?;
    files
        .authorize(&mut app.store()?.read(&ctx).await?, &id, None)
        .await?;
    let inline = if small {
        Some("image/webp")
    } else if image || video {
        Some(file.mime.as_str())
    } else if q.preview == "1"
        && file.mime == "application/octet-stream"
        && mime(&bytes) == "image/gif"
    {
        Some("image/gif")
    } else {
        None
    };
    Ok(Media {
        size: bytes.len() as u64,
        source: Source::Memory(bytes.into()),
        name: &file.name,
        inline,
        ranges: video,
        raw: false,
        etag: inline.map(|_| tag.as_str()),
    }
    .serve(&headers, head)
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::GenericImageView;
    fn check_photo(data: Vec<u8>) {
        let len = data.len();
        let original = image::load_from_memory(&data).unwrap().dimensions();
        let output = compact(data).unwrap();
        assert!(output.len() <= 512 * 1024);
        assert_eq!(&output[12..16], b"VP8 ");
        let dim = image::load_from_memory(&output).unwrap().dimensions();
        eprintln!(
            "D14 JPEG {original:?} {len} bytes -> WebP80 {dim:?} {} bytes",
            output.len()
        );
        assert!([1920, 1440, 1024, 640].contains(&dim.0.max(dim.1)));
        assert!(dim.0 <= original.0 && dim.1 <= original.1);
    }
    #[test]
    fn lossy_high_detail_photo_and_alpha() {
        let mut seed = 1234u32;
        let mut byte = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u8
        };
        let noise =
            image::RgbImage::from_fn(1920, 1080, |_, _| image::Rgb([byte(), byte(), byte()]));
        let mut out = Cursor::new(vec![]);
        noise.write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
        check_photo(out.into_inner());
        // Optional local photograph. Do not include private photos in fixtures.
        if let Some(file) = std::env::var_os("D14_PHOTO") {
            check_photo(std::fs::read(file).unwrap());
        }
        let rgba =
            image::RgbaImage::from_fn(64, 40, |x, _| image::Rgba([230, 19, 12, (x * 4) as u8]));
        let mut out = Cursor::new(vec![]);
        rgba.write_to(&mut out, image::ImageFormat::Png).unwrap();
        let compressed = compact(out.into_inner()).unwrap();
        let decoded = image::load_from_memory(&compressed).unwrap().into_rgba8();
        assert_eq!(decoded.dimensions(), (64, 40));
        for (x, _, p) in decoded.enumerate_pixels() {
            assert_eq!(p.0[3], (x * 4) as u8)
        }
    }
}
