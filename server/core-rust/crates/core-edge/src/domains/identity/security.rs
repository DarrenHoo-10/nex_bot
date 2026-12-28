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

/// Parses `NEX_CORE_TRUST_PROXY` and `NEX_CORE_TRUST_PROXY_HEADER` matching
/// legacy `service.ts` / `index.ts`: enabled only when `NEX_CORE_TRUST_PROXY == "1"`,
/// defaulting to `x-forwarded-for`, allowing only `x-forwarded-for`, `x-real-ip`,
/// or `cf-connecting-ip`. Rejects unknown header names when trust-proxy is enabled.
pub fn parse_trust_proxy(
    trust: Option<&str>,
    header: Option<&str>,
) -> Result<Option<&'static str>> {
    if trust != Some("1") {
        return Ok(None);
    }
    let configured = header
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    match configured.as_deref() {
        None | Some("x-forwarded-for") => Ok(Some("x-forwarded-for")),
        Some("x-real-ip") => Ok(Some("x-real-ip")),
        Some("cf-connecting-ip") => Ok(Some("cf-connecting-ip")),
        Some(_) => Err(CoreError::Invalid),
    }
}

pub fn trust_proxy_from_env() -> Result<Option<&'static str>> {
    let trust = std::env::var("NEX_CORE_TRUST_PROXY").ok();
    let header = std::env::var("NEX_CORE_TRUST_PROXY_HEADER").ok();
    parse_trust_proxy(trust.as_deref(), header.as_deref())
}

/// Returns the local Host header values accepted for a bound listener address.
pub fn local_hosts(addr: SocketAddr) -> Vec<String> {
    let mut hosts = vec![addr.to_string()];
    let localhost = format!("localhost:{}", addr.port());
    if !hosts.contains(&localhost) {
        hosts.push(localhost);
    }
    hosts
}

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
                let mut values = headers.get_all(name).iter();
                let value = values.next_back()?.to_str().ok()?;
                if name != "x-forwarded-for" && values.next().is_some() {
                    return None;
                }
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
                ip: if local { ip } else { socket },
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
    let content = Content::classify(path);
    let entry = matches!(path, "/" | "/index.html" | "/personal.html");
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
    if matches!(content, Content::Proxied) && attachment(r.headers()) {
        r.headers_mut()
            .entry(header::CONTENT_SECURITY_POLICY)
            .or_insert(HeaderValue::from_static("sandbox; default-src 'none'"));
    } else if content.requires_sandbox(&r) && !opaque_sandbox(r.headers()) {
        // Drop the body before the first frame is sent, even for 206/HEAD.
        r = rejected();
    }
    let h = r.headers_mut();
    h.entry(header::X_CONTENT_TYPE_OPTIONS)
        .or_insert(HeaderValue::from_static("nosniff"));
    h.entry(header::REFERRER_POLICY)
        .or_insert(HeaderValue::from_static(if entry {
            "same-origin"
        } else {
            "no-referrer"
        }));
    h.entry(header::CONTENT_SECURITY_POLICY)
        .or_insert_with(|| policy.policy.clone());
    r
}

// A second disposition or a comma-joined value is ambiguous. Allow commas
// and semicolons only inside a quoted filename, never as a second directive.
fn attachment(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all(header::CONTENT_DISPOSITION).iter();
    let Some(value) = values.next().and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let (kind, mut rest) = value.split_at(value.find(';').unwrap_or(value.len()));
    if values.next().is_some() || !kind.trim().eq_ignore_ascii_case("attachment") {
        return false;
    }
    let token = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c);
    let mut names = HashSet::new();
    while !rest.is_empty() {
        let Some((key, val)) = rest.strip_prefix(';').and_then(|v| v.split_once('=')) else {
            return false;
        };
        let key = key.trim();
        if key.is_empty() || !key.chars().all(token) || !names.insert(key.to_ascii_lowercase()) {
            return false;
        }
        let val = val.trim_start();
        if let Some(quoted) = val.strip_prefix('"') {
            let mut chars = quoted.chars();
            loop {
                match chars.next() {
                    None => return false,
                    Some('"') => break,
                    Some('\\') => {
                        chars.next();
                    }
                    _ => {}
                }
            }
            rest = chars.as_str().trim_start();
        } else {
            // W and Node both use encodeURIComponent for the extended
            // filename. Parentheses are left literal only in this value.
            let extended = key.eq_ignore_ascii_case("filename*");
            rest = val.trim_start_matches(|c| token(c) || extended && matches!(c, '(' | ')'));
            if val.len() == rest.len() {
                return false;
            }
            rest = rest.trim_start();
        }
    }
    true
}

#[derive(Clone, Copy)]
enum Content {
    Preview,
    Proxied,
    Trusted,
}
impl Content {
    fn classify(path: &str) -> Self {
        match path {
            "/html-preview.html" | "/api/cli-agents/file/raw" | "/api/preview/raw" => Self::Preview,
            p if p.starts_with("/api/cli-agents/site/") => Self::Preview,
            "/api/auth/callback"
            | "/api/connectors/oauth/google/callback"
            | "/api/connectors/oauth/github/callback" => Self::Trusted,
            p if p.starts_with("/api/") => Self::Proxied,
            _ => Self::Trusted,
        }
    }
    fn requires_sandbox(self, r: &Response) -> bool {
        if matches!(self, Self::Trusted) {
            return false;
        }
        if matches!(self, Self::Preview) && r.status().is_success() {
            return true;
        }
        // Catch future API endpoints that expose active content, even if
        // someone omitted the explicit preview classification.
        r.headers().get_all(header::CONTENT_TYPE).iter().any(|v| {
            let Ok(mime) = v.to_str() else { return true };
            let kind = mime
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            matches!(
                kind.as_str(),
                "text/html"
                    | "application/xml"
                    | "text/xml"
                    | "image/svg+xml"
                    | "application/xhtml+xml"
                    | "application/pdf"
            ) || kind.ends_with("+xml")
        })
    }
}
fn opaque_sandbox(h: &HeaderMap) -> bool {
    h.get_all(header::CONTENT_SECURITY_POLICY)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|p| p.split(','))
        .any(|policy| {
            // User agents honor the first instance of a repeated directive.
            policy
                .split(';')
                .find_map(|d| {
                    let mut words = d.split_ascii_whitespace();
                    if !words.next()?.eq_ignore_ascii_case("sandbox") {
                        return None;
                    }
                    Some(!words.any(|s| s.eq_ignore_ascii_case("allow-same-origin")))
                })
                .unwrap_or(false)
        })
}
#[derive(Clone)]
pub(crate) struct LocalJson;

/// Public TCP listener for the composition root. The paired private
/// listener handles termination signals and cancels the shared token.
pub async fn serve_public(
    listener: tokio::net::TcpListener,
    app: Router,
    shutdown: tokio_util::sync::CancellationToken,
) -> std::io::Result<()> {
    let serving = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown.clone().cancelled_owned())
    .into_future();
    tokio::pin!(serving);
    tokio::select! {
        result=&mut serving=>result,
        _=shutdown.cancelled()=>tokio::time::timeout(std::time::Duration::from_secs(15),serving).await.unwrap_or(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn public_listener_attaches_the_trusted_socket() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        let router = Router::new().fallback(|| async { "missing" }).route(
            "/addr",
            axum::routing::get(|ConnectInfo(addr): ConnectInfo<SocketAddr>| async move {
                addr.ip().to_string()
            }),
        );
        let server = tokio::spawn(serve_public(listener, router, shutdown.clone()));
        let ip = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("http://{addr}/addr"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(ip, "127.0.0.1");
        shutdown.cancel();
        server.await.unwrap().unwrap();
    }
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
        let client = Some("192.0.2.2".parse().unwrap());
        assert_eq!(security.peer(&headers, client, "example.org").ip, client);
        for name in ["cf-connecting-ip", "x-real-ip"] {
            let sec = Security::new("https://example.org", &[], Some(name), None).unwrap();
            let mut dup = HeaderMap::new();
            dup.append(name, "192.0.2.33".parse().unwrap());
            assert!(sec.peer(&dup, local, "example.org").ip.is_some());
            dup.append(name, "192.0.2.44".parse().unwrap());
            assert!(sec.peer(&dup, local, "example.org").ip.is_none());
        }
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

    #[test]
    fn trust_proxy_env_parser_and_local_hosts_match_legacy() {
        assert_eq!(parse_trust_proxy(None, None).unwrap(), None);
        assert_eq!(parse_trust_proxy(Some("0"), Some("x-real-ip")).unwrap(), None);
        assert_eq!(parse_trust_proxy(Some("true"), None).unwrap(), None);
        // When trust proxy is disabled, an unused header env var does not break startup.
        assert_eq!(
            parse_trust_proxy(None, Some("x-unknown-header")).unwrap(),
            None
        );

        assert_eq!(
            parse_trust_proxy(Some("1"), None).unwrap(),
            Some("x-forwarded-for")
        );
        assert_eq!(
            parse_trust_proxy(Some("1"), Some("  ")).unwrap(),
            Some("x-forwarded-for")
        );
        assert_eq!(
            parse_trust_proxy(Some("1"), Some(" X-Real-IP ")).unwrap(),
            Some("x-real-ip")
        );
        assert_eq!(
            parse_trust_proxy(Some("1"), Some("CF-Connecting-IP")).unwrap(),
            Some("cf-connecting-ip")
        );
        assert!(parse_trust_proxy(Some("1"), Some("x-evil-ip")).is_err());

        assert_eq!(
            local_hosts("127.0.0.1:8800".parse().unwrap()),
            vec!["127.0.0.1:8800".to_owned(), "localhost:8800".to_owned()]
        );
        assert_eq!(
            local_hosts("[::1]:8800".parse().unwrap()),
            vec!["[::1]:8800".to_owned(), "localhost:8800".to_owned()]
        );
    }

    #[tokio::test]
    async fn ingress_trust_proxy_separates_proxied_clients_and_blocks_spoofing() {
        let header = parse_trust_proxy(Some("1"), Some("x-forwarded-for")).unwrap();
        let trusted = Security::new(
            "https://example.org",
            &local_hosts("127.0.0.1:8800".parse().unwrap()),
            header,
            None,
        )
        .unwrap();
        let untrusted = Security::new(
            "https://example.org",
            &local_hosts("127.0.0.1:8800".parse().unwrap()),
            None,
            None,
        )
        .unwrap();

        async fn peer_from(sec: Security, socket: SocketAddr, xff: Option<&str>) -> Value {
            let state = http::AppState::locked(CancellationToken::new()).with_service(sec);
            let app = layer(
                Router::new().fallback(|req: Request| async move {
                    let peer = req.extensions().get::<Peer>().copied().unwrap_or_default();
                    reply(
                        200,
                        json!({
                            "ip": peer.ip.map(|ip| ip.to_string()),
                            "loopback": peer.loopback,
                            "private": peer.private,
                        }),
                    )
                }),
                &state,
            );
            let mut builder = Request::get("/api/test").header("host", "example.org");
            if let Some(xff) = xff {
                builder = builder.header("x-forwarded-for", xff);
            }
            let mut req = builder.body(Body::empty()).unwrap();
            req.extensions_mut().insert(ConnectInfo(socket));
            let resp = app.oneshot(req).await.unwrap();
            assert_eq!(resp.status(), 200);
            let raw = to_bytes(resp.into_body(), 4096).await.unwrap();
            serde_json::from_slice::<Value>(&raw).unwrap()
        }

        let loopback: SocketAddr = "127.0.0.1:50001".parse().unwrap();
        let remote: SocketAddr = "203.0.113.9:50002".parse().unwrap();

        // Two distinct users behind local reverse proxy get distinct IPs (no shared loopback bucket).
        let u1 = peer_from(trusted.clone(), loopback, Some("198.51.100.1")).await;
        let u2 = peer_from(trusted.clone(), loopback, Some("198.51.100.2")).await;
        assert_eq!(u1["ip"], "198.51.100.1");
        assert_eq!(u2["ip"], "198.51.100.2");
        assert_eq!(u1["loopback"], false);

        // Non-loopback client cannot spoof X-Forwarded-For even when trust-proxy is enabled.
        let spoofed = peer_from(trusted, remote, Some("198.51.100.99")).await;
        assert_eq!(spoofed["ip"], "203.0.113.9");
        assert_eq!(spoofed["loopback"], false);

        // With trust-proxy disabled, forwarded header from loopback is never trusted.
        let disabled = peer_from(untrusted, loopback, Some("198.51.100.1")).await;
        assert!(disabled["ip"].is_null());
        assert_eq!(disabled["loopback"], false);
    }
}
