use super::*;
use axum::{body::Body, http::header};
use http_body_util::BodyExt;
use std::{
    error::Error,
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Copy)]
pub(super) struct Upload(&'static str, usize);
pub(super) const UPLOADS: [Upload; 8] = [
    Upload("/api/attachments/archive", 8_390_656),
    Upload("/api/attachments", 36_000_000),
    Upload("/api/groups/upload", 36_000_000),
    Upload("/api/feishu/stickers/import", 36_000_000),
    Upload("/api/feishu/stickers/create", 15_000_000),
    Upload("/api/bots/avatars", 15_000_000),
    Upload("/api/cli-agents/attach", 8_388_608),
    Upload("/api/cli-agents/images", 26_214_400),
];
impl Upload {
    pub const fn route(self) -> Route {
        Route::new(self.0, Timeout::Upload, || any(routes::proxy))
            .public()
            .body_limit(self.1)
    }
    pub fn for_path(path: &str) -> Self {
        UPLOADS
            .iter()
            .copied()
            .find(|r| r.0 == path)
            .unwrap_or(Upload("", 256_000))
    }
    pub fn overflow(self) -> CoreError {
        let (status, message, code) = match self.0 {
            "/api/cli-agents/images" => (413, "视频不能超过 25 MB", Some("too_large")),
            "/api/cli-agents/attach" => (413, "附件不能超过 8 MB", Some("too_large")),
            "/api/feishu/stickers/create" | "/api/bots/avatars" => {
                (400, "图片不能超过 10 MB", None)
            }
            _ => return CoreError::TooLarge,
        };
        CoreError::Legacy {
            status,
            message: message.into(),
            code,
        }
    }
    pub async fn forward(self, backend: &Backend, req: Request) -> Result<Response> {
        if req
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
            .is_some_and(|n| n > self.1 as u64)
        {
            return Err(self.overflow());
        }
        // Hyper may report only "connection closed" to send_request when the
        // connection driver encounters a body error. Observe the original cause.
        let over = Arc::new(AtomicBool::new(false));
        let flag = over.clone();
        let req = req.map(|body| {
            Body::new(body.map_err(move |err| {
                if err
                    .source()
                    .is_some_and(|e| e.is::<http_body_util::LengthLimitError>())
                {
                    flag.store(true, Ordering::Release);
                }
                err
            }))
        });
        let result = backend.send(req).await;
        if over.load(Ordering::Acquire) {
            return Err(self.overflow());
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_node_override_has_an_upload_route() {
        let legacy = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../personal-os");
        let input = std::fs::read_to_string(legacy.join("http-body.ts")).unwrap();
        let index = std::fs::read_to_string(legacy.join("index.ts")).unwrap();
        let binary = index
            .split("const bytes = await readCliAttachment(request")
            .next()
            .unwrap()
            .rsplit("if ((url.pathname ===")
            .next()
            .unwrap();
        let routes = regex::Regex::new(r#""(/api/[^"]+)""#).unwrap();
        let expected: std::collections::BTreeSet<_> = routes
            .captures_iter(&input)
            .chain(routes.captures_iter(binary))
            .map(|c| c[1].to_string())
            .collect();
        assert_eq!(expected, UPLOADS.iter().map(|s| s.0.to_string()).collect());
    }
}
