//! Host and Origin validation runs even for method misses and static files.
//! Only a trusted local proxy can supply the address used for attestation.
use super::*;
use crate::domains::public_assets::{self, RequestOrigin};
use axum::{
    Router,
    body::{Body, HttpBody, to_bytes},
    extract::ConnectInfo,
    http::{HeaderMap, HeaderValue, Method},
    middleware::{self, Next},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{collections::HashSet, net::SocketAddr};
use url::Url;

#[derive(Clone)]
pub struct Security {
    hosts: HashSet<String>,
    public_host: String,
    public_origin: String,
    proxy: Option<&'static str>,
    policy: HeaderValue,
}
impl Security {
    /// Pass the bound host and localhost:port; for a wildcard listener
    /// enumerate its interfaces in the composition root.
    pub fn new(
        public: &str,
        local: &[String],
        proxy: Option<&str>,
        upload: Option<&str>,
    ) -> Result<Self> {
        let url = Url::parse(public).map_err(|_| CoreError::Invalid)?;
        if !matches!(url.scheme(), "http" | "https") || url.origin().ascii_serialization() != public
        {
            return Err(CoreError::Invalid);
        }
        let public_host = url[url::Position::BeforeHost..url::Position::AfterPort].to_owned();
        let mut hosts: HashSet<_> = local.iter().cloned().collect();
        hosts.insert(public_host.clone());
        let proxy = match proxy {
            None => None,
            Some("x-forwarded-for") => Some("x-forwarded-for"),
            Some("x-real-ip") => Some("x-real-ip"),
            Some("cf-connecting-ip") => Some("cf-connecting-ip"),
            _ => return Err(CoreError::Invalid),
        };
        let extra = if let Some(s) = upload {
            let target = Url::parse(s).map_err(|_| CoreError::Invalid)?;
            if !matches!(target.scheme(), "http" | "https")
                || target.origin().ascii_serialization() != s
            {
                return Err(CoreError::Invalid);
            }
            format!(" {s}")
        } else {
            String::new()
        };
        let hash = STANDARD.encode(sha(include_str!("../public_assets/templates/theme.txt")
            .trim_end()
            .as_bytes()));
        let policy=HeaderValue::from_str(&format!("default-src 'self'; script-src 'self' 'sha256-{hash}'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob: https://*.feishucdn.com https://*.larksuitecdn.com https://*.feishu.cn https://*.larksuite.com; media-src 'self' data: blob:; connect-src 'self'{extra}; frame-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'")).map_err(|_|CoreError::Invalid)?;
        Ok(Self {
            hosts,
            public_host,
            public_origin: public.into(),
            proxy,
            policy,
        })
    }
    fn peer(&self, headers: &HeaderMap, socket: Option<IpAddr>, host: &str) -> Peer {
        let socket = socket.map(|ip| ip.to_canonical());
        let local = socket.is_some_and(|ip| ip.is_loopback());
        let public = !matches!(
            self.public_host.split(':').next(),
            Some("localhost" | "127.0.0.1")
        ) && !self.public_host.starts_with("[::1]");
        let forwarded = [
            "forwarded",
            "cf-connecting-ip",
            "x-forwarded-for",
            "x-real-ip",
        ]
        .iter()
        .any(|k| headers.contains_key(*k))
            || public && (host == self.public_host || self.proxy.is_some());
        if forwarded {
            let ip = self.proxy.filter(|_| local).and_then(|name| {
                let value = headers.get_all(name).iter().next_back()?.to_str().ok()?;
                let value = if name == "x-forwarded-for" {
                    value.rsplit(',').next()?
                } else {
                    value
                };
                value
                    .trim()
                    .parse::<IpAddr>()
                    .ok()
                    .map(|s| s.to_canonical())
                    .filter(|ip| !ip.is_loopback())
            });
            return Peer {
                ip,
                private: false,
                loopback: false,
            };
        }
        Peer {
            ip: socket,
            loopback: local,
            private: local
                || self.proxy.is_none() && matches!(socket,Some(IpAddr::V4(ip)) if ip.is_private()),
        }
    }
}

pub(super) fn layer(app: Router, state: &http::AppState) -> Router {
    let policy = state.service::<Security>().ok();
    app.layer(middleware::from_fn(move |req: Request, next: Next| {
        apply(policy.clone(), req, next)
    }))
}
fn rejected() -> Response {
    http::errors::api(CoreError::Forbidden)
}
async fn apply(policy: Option<Arc<Security>>, mut req: Request, next: Next) -> Response {
    let Some(policy) = policy else {
        return rejected();
    };
    let h = req.headers();
    let Some(host) = h
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .filter(|s| policy.hosts.contains(*s))
    else {
        return rejected();
    };
    if h.get_all(header::HOST).iter().count() != 1 {
        return rejected();
    }
    let origin = if host == policy.public_host {
        policy.public_origin.clone()
    } else {
        format!("http://{host}")
    };
    let path = req.uri().path();
    let scan = path.starts_with("/feishu/s/");
    let callback = path == "/api/auth/callback";
    let entry = matches!(path, "/" | "/index.html" | "/personal.html");
    let preview = path == "/html-preview.html";
    let ws = h.contains_key(header::UPGRADE);
    let check_origin =
        ws || (!matches!(*req.method(), Method::GET | Method::HEAD) && path != "/health" && !scan);
    let invalid = check_origin
        && h.get_all(header::ORIGIN)
            .iter()
            .any(|o| o.as_bytes() != origin.as_bytes());
    let gzip = public_assets::compression::accepts(h, "gzip");
    let peer = policy.peer(
        h,
        req.extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0.ip()),
        host,
    );
    if req.extensions().get::<Peer>().is_none() {
        req.extensions_mut().insert(peer);
    }
    req.extensions_mut().insert(RequestOrigin(origin));
    let mut r = if invalid {
        rejected()
    } else {
        next.run(req).await
    };
    if gzip
        && r.extensions().get::<LocalJson>().is_some()
        && r.body()
            .size_hint()
            .exact()
            .is_some_and(|n| (1400..=4_000_000).contains(&n))
    {
        let (mut parts, body) = r.into_parts();
        let Ok(raw) = to_bytes(body, 4_000_000).await else {
            return http::errors::api(CoreError::Internal);
        };
        let copy = raw.clone();
        let data = if let Ok(Ok(bytes)) = tokio::task::spawn_blocking(move || {
            public_assets::compression::encode(&copy, "gzip", 1)
        })
        .await
        {
            parts
                .headers
                .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
            bytes
        } else {
            raw
        };
        parts
            .headers
            .insert(header::CONTENT_LENGTH, data.len().into());
        r = Response::from_parts(parts, Body::from(data));
    }
    let h = r.headers_mut();
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static(if entry { "same-origin" } else { "no-referrer" }),
    );
    if !scan && (!(callback || preview) || !h.contains_key(header::CONTENT_SECURITY_POLICY)) {
        h.insert(header::CONTENT_SECURITY_POLICY, policy.policy.clone());
    }
    r
}
#[derive(Clone)]
pub(crate) struct LocalJson;

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_util::sync::CancellationToken;
    use tower::ServiceExt;
    #[tokio::test]
    async fn host_origin_csp_and_proxy_trust() {
        let security = Security::new(
            "https://example.org",
            &["localhost:8800".into()],
            Some("x-forwarded-for"),
            Some("https://uploads.example.org"),
        )
        .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "8.8.8.8, 127.0.0.1".parse().unwrap());
        let local = Some("127.0.0.1".parse().unwrap());
        assert!(security.peer(&headers, local, "example.org").ip.is_none());
        headers.insert("x-forwarded-for", "127.0.0.1, 192.0.2.1".parse().unwrap());
        let peer = security.peer(&headers, local, "example.org");
        assert!(!peer.loopback && peer.ip == Some("192.0.2.1".parse().unwrap()));
        assert!(
            security
                .peer(&headers, Some("192.0.2.2".parse().unwrap()), "example.org")
                .ip
                .is_none()
        );
        let state = http::AppState::locked(CancellationToken::new()).with_service(security);
        let app = layer(
            Router::new().fallback(|| async { reply(200, json!({"example":"x".repeat(2000)})) }),
            &state,
        );
        for (host, origin, status) in [
            ("evil.org", "https://evil.org", 403),
            ("example.org", "http://example.org", 403),
            ("example.org", "https://example.org", 200),
            ("localhost:8800", "http://localhost:8800", 200),
        ] {
            let r = app
                .clone()
                .oneshot(
                    Request::post("/api/test")
                        .header("host", host)
                        .header("origin", origin)
                        .header("accept-encoding", "gzip")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(r.status(), status);
            if status == 200 {
                assert_eq!(r.headers()["content-encoding"], "gzip");
                assert_eq!(r.headers()["referrer-policy"], "no-referrer");
                assert!(
                    r.headers()["content-security-policy"]
                        .to_str()
                        .unwrap()
                        .contains("connect-src 'self' https://uploads.example.org;")
                );
            }
        }
    }
}
