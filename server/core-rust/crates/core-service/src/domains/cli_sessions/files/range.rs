use super::*;
use axum::{
    body::{Body, Bytes},
    response::Response,
};
use core_domain::domains::attachments::{Range, byte_range};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

pub(super) enum Source {
    Local(tokio::fs::File),
    Bytes(Bytes),
}

impl Source {
    pub(super) async fn serve(
        self,
        headers: &HeaderMap,
        method: &Method,
        mime: &str,
        name: Option<&str>,
        download: bool,
        ranges: bool,
    ) -> Result<Response> {
        let size = match &self {
            Self::Local(f) => {
                let meta = f.metadata().await.map_err(|_| CoreError::NotFound)?;
                if !meta.is_file() {
                    return Err(CoreError::Forbidden);
                }
                meta.len()
            }
            Self::Bytes(b) => b.len() as u64,
        };
        let mut builder = Response::builder();
        let (start, len) = if ranges {
            builder = builder.header("accept-ranges", "bytes");
            match byte_range(headers.get("range").and_then(|s| s.to_str().ok()), size) {
                Range::Invalid => {
                    return builder
                        .status(416)
                        .header("content-range", format!("bytes */{size}"))
                        .body(Body::empty())
                        .map_err(|_| CoreError::Internal);
                }
                Range::Full => (0, size),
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
        if let Some(name) = name {
            let mode = if download { "attachment" } else { "inline" };
            builder = builder.header(
                "content-disposition",
                format!("{mode}; filename*=UTF-8''{}", encode(name)),
            );
        }
        let body = if method == Method::HEAD || len == 0 {
            Body::empty()
        } else {
            match self {
                Self::Local(mut f) => {
                    f.seek(std::io::SeekFrom::Start(start))
                        .await
                        .map_err(|_| CoreError::Internal)?;
                    Body::from_stream(ReaderStream::new(f.take(len)))
                }
                Self::Bytes(b) => Body::from(b.slice(start as usize..(start + len) as usize)),
            }
        };
        builder
            .header(
                "content-type",
                if download {
                    "application/octet-stream"
                } else {
                    mime
                },
            )
            .header("content-length", len)
            .body(body)
            .map_err(|_| CoreError::Invalid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn ranges_are_bounded_and_sandboxed() {
        for (header, method, status, range, expected) in [
            ("bytes=1-3", Method::GET, 206, "bytes 1-3/6", "bcd"),
            ("bytes=-2", Method::HEAD, 206, "bytes 4-5/6", ""),
            ("bytes=6-", Method::GET, 416, "bytes */6", ""),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert("range", header.parse().unwrap());
            let response = Source::Bytes(Bytes::from_static(b"abcdef"))
                .serve(&headers, &method, "video/mp4", Some("片.mp4"), false, true)
                .await
                .unwrap();
            let response = isolated(Ok(response), RAW_CSP).ok().unwrap();
            assert_eq!(response.status(), status);
            assert_eq!(response.headers()["content-range"], range);
            assert_eq!(response.headers()["content-security-policy"], RAW_CSP);
            assert_eq!(
                axum::body::to_bytes(response.into_body(), 10)
                    .await
                    .unwrap(),
                expected
            );
        }
    }
}
