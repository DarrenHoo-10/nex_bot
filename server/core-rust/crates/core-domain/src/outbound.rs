//! Shared outbound HTTP proxy policy matching Node's `NODE_USE_ENV_PROXY=1`
//! (`HTTP_PROXY`/`HTTPS_PROXY`/`NO_PROXY`). Loopback and internal endpoints
//! always bypass proxies. Proxy URLs (which may contain credentials) are never
//! rendered in `Debug` output or errors.
use crate::{CoreError, Result};
use reqwest::{ClientBuilder, Proxy, redirect::Policy};
use std::{fmt, net::IpAddr};
use url::Url;

#[derive(Clone, Default)]
pub struct ProxyConfig {
    http_proxy: Option<Url>,
    https_proxy: Option<Url>,
    no_proxy: NoProxy,
}

impl fmt::Debug for ProxyConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyConfig")
            .field("http_proxy", &self.http_proxy.is_some())
            .field("https_proxy", &self.https_proxy.is_some())
            .field("no_proxy_rules", &self.no_proxy.rules.len())
            .finish()
    }
}

#[derive(Clone, Default)]
struct NoProxy {
    wildcard: bool,
    rules: Vec<NoProxyRule>,
}

#[derive(Clone)]
struct NoProxyRule {
    matcher: HostMatcher,
    port: Option<u16>,
}

#[derive(Clone)]
enum HostMatcher {
    Domain(String),
    Ip(IpAddr),
    CidrV4 { network: u32, mask: u32 },
    CidrV6 { network: u128, mask: u128 },
}

fn env_pair(upper: &str, lower: &str) -> Option<String> {
    for name in [upper, lower] {
        if let Ok(value) = std::env::var(name) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn parse_proxy_url(raw: Option<&str>) -> Option<Url> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("http://{trimmed}")
    };
    let url = Url::parse(&normalized).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none_or(str::is_empty) {
        return None;
    }
    Some(url)
}

fn is_loopback_host(host: &str) -> bool {
    let bare = host
        .trim()
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if bare == "localhost" || bare.ends_with(".localhost") {
        return true;
    }
    bare.parse::<IpAddr>()
        .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

fn parse_cidr(raw: &str) -> Option<HostMatcher> {
    let (ip_str, prefix_str) = raw.split_once('/')?;
    let prefix: u32 = prefix_str.parse().ok()?;
    let ip: IpAddr = ip_str.trim_matches(['[', ']']).parse().ok()?;
    match ip.to_canonical() {
        IpAddr::V4(v4) if prefix <= 32 => {
            let mask = if prefix == 0 {
                0
            } else {
                u32::MAX << (32 - prefix)
            };
            Some(HostMatcher::CidrV4 {
                network: u32::from(v4) & mask,
                mask,
            })
        }
        IpAddr::V6(v6) if prefix <= 128 => {
            let mask = if prefix == 0 {
                0
            } else {
                u128::MAX << (128 - prefix)
            };
            Some(HostMatcher::CidrV6 {
                network: u128::from(v6) & mask,
                mask,
            })
        }
        _ => None,
    }
}

fn split_host_port(entry: &str) -> (&str, Option<u16>) {
    if let Some(rest) = entry.strip_prefix('[') {
        if let Some((host, after)) = rest.split_once(']') {
            let port = after.strip_prefix(':').and_then(|p| p.parse::<u16>().ok());
            return (host, port);
        }
        return (entry, None);
    }
    if entry.contains('/') {
        return (entry, None);
    }
    // Only split `host:port` when there is a single colon (IPv6 literals have multiple).
    if let Some((host, port_str)) = entry.rsplit_once(':')
        && !host.contains(':')
        && let Ok(port) = port_str.parse::<u16>()
    {
        return (host, Some(port));
    }
    (entry, None)
}

impl NoProxy {
    fn parse(raw: Option<&str>) -> Self {
        let Some(raw) = raw else {
            return Self::default();
        };
        let mut out = Self::default();
        for token in raw.split(|c: char| c == ',' || c.is_whitespace()) {
            let entry = token.trim();
            if entry.is_empty() {
                continue;
            }
            if entry == "*" {
                out.wildcard = true;
                continue;
            }
            let (host_part, port) = split_host_port(entry);
            if let Some(cidr) = parse_cidr(host_part) {
                out.rules.push(NoProxyRule {
                    matcher: cidr,
                    port,
                });
                continue;
            }
            let bare = host_part.trim_matches(['[', ']']);
            if let Ok(ip) = bare.parse::<IpAddr>() {
                out.rules.push(NoProxyRule {
                    matcher: HostMatcher::Ip(ip.to_canonical()),
                    port,
                });
                continue;
            }
            let mut domain = bare.to_ascii_lowercase();
            while let Some(stripped) = domain
                .strip_prefix("*.")
                .or_else(|| domain.strip_prefix('.'))
            {
                domain = stripped.to_owned();
            }
            let domain = domain.trim_end_matches('.');
            if !domain.is_empty() {
                out.rules.push(NoProxyRule {
                    matcher: HostMatcher::Domain(domain.to_owned()),
                    port,
                });
            }
        }
        out
    }

    fn matches(&self, host: &str, port: Option<u16>) -> bool {
        if self.wildcard {
            return true;
        }
        let bare = host
            .trim()
            .trim_matches(['[', ']'])
            .trim_end_matches('.')
            .to_ascii_lowercase();
        let parsed_ip = bare.parse::<IpAddr>().ok().map(|ip| ip.to_canonical());
        for rule in &self.rules {
            if let Some(want_port) = rule.port
                && port != Some(want_port)
            {
                continue;
            }
            let matched = match (&rule.matcher, parsed_ip) {
                (HostMatcher::Ip(target), Some(ip)) => *target == ip,
                (HostMatcher::CidrV4 { network, mask }, Some(IpAddr::V4(v4))) => {
                    (u32::from(v4) & *mask) == *network
                }
                (HostMatcher::CidrV6 { network, mask }, Some(IpAddr::V6(v6))) => {
                    (u128::from(v6) & *mask) == *network
                }
                (HostMatcher::Domain(domain), _) => {
                    bare == *domain
                        || bare
                            .strip_suffix(domain.as_str())
                            .is_some_and(|prefix| prefix.ends_with('.'))
                }
                _ => false,
            };
            if matched {
                return true;
            }
        }
        false
    }
}

impl ProxyConfig {
    pub fn from_env() -> Self {
        let http = env_pair("HTTP_PROXY", "http_proxy");
        let https = env_pair("HTTPS_PROXY", "https_proxy");
        let no_proxy = env_pair("NO_PROXY", "no_proxy");
        Self::from_parts(http.as_deref(), https.as_deref(), no_proxy.as_deref())
    }

    pub fn from_parts(http: Option<&str>, https: Option<&str>, no_proxy: Option<&str>) -> Self {
        Self {
            http_proxy: parse_proxy_url(http),
            https_proxy: parse_proxy_url(https),
            no_proxy: NoProxy::parse(no_proxy),
        }
    }

    pub fn has_proxy(&self) -> bool {
        self.http_proxy.is_some() || self.https_proxy.is_some()
    }

    pub fn proxy_for(&self, url: &Url) -> Option<&Url> {
        let host = url.host_str()?;
        self.proxy_for_host_port(url.scheme(), host, url.port_or_known_default())
    }

    pub fn proxy_for_host_port(
        &self,
        scheme: &str,
        host: &str,
        port: Option<u16>,
    ) -> Option<&Url> {
        if is_loopback_host(host) || self.no_proxy.matches(host, port) {
            return None;
        }
        match scheme {
            "http" => self.http_proxy.as_ref(),
            "https" => self.https_proxy.as_ref().or(self.http_proxy.as_ref()),
            _ => None,
        }
    }

    /// Builds a `reqwest::ClientBuilder` that disables retries and redirects,
    /// clears reqwest's own default proxy detection, and routes requests
    /// through `self` (always keeping loopback and `NO_PROXY` hosts direct).
    pub fn client_builder(&self) -> ClientBuilder {
        let builder = direct_client_builder();
        if !self.has_proxy() {
            return builder;
        }
        let cfg = self.clone();
        builder.proxy(Proxy::custom(move |url| cfg.proxy_for(url).cloned()))
    }

    /// Selects a proxied or direct `ClientBuilder` for a single known target URL.
    /// Returns `(builder, via_proxy)`.
    pub fn client_builder_for_url(&self, url: &Url) -> Result<(ClientBuilder, bool)> {
        if let Some(proxy_url) = self.proxy_for(url) {
            Ok((client_builder_for_proxy(proxy_url)?, true))
        } else {
            Ok((direct_client_builder(), false))
        }
    }
}

/// Direct-only `ClientBuilder` for loopback/internal links and DNS-pinned hops.
pub fn direct_client_builder() -> ClientBuilder {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
}

/// Shared outbound `ClientBuilder` honoring `HTTP_PROXY`/`HTTPS_PROXY`/`NO_PROXY`
/// while keeping loopback and internal addresses direct.
pub fn client_builder() -> ClientBuilder {
    ProxyConfig::from_env().client_builder()
}

/// Builds a `ClientBuilder` pinned to a single already-selected proxy URL.
pub fn client_builder_for_proxy(proxy_url: &Url) -> Result<ClientBuilder> {
    let proxy = Proxy::all(proxy_url.as_str()).map_err(|_| CoreError::Invalid)?;
    Ok(direct_client_builder().proxy(proxy))
}

/// Resolves the HTTP proxy URL for a gRPC target `(host, port)` following
/// gRPC + Node env rules: loopback and `no_grpc_proxy`/`NO_PROXY` hosts stay
/// direct; otherwise checks `grpc_proxy` -> `HTTPS_PROXY` -> `HTTP_PROXY`.
pub fn resolve_grpc_proxy(
    grpc_proxy: Option<&str>,
    https_proxy: Option<&str>,
    http_proxy: Option<&str>,
    no_grpc_proxy: Option<&str>,
    no_proxy: Option<&str>,
    host: &str,
    port: u16,
) -> Option<Url> {
    if is_loopback_host(host) {
        return None;
    }
    if NoProxy::parse(no_grpc_proxy).matches(host, Some(port))
        || NoProxy::parse(no_proxy).matches(host, Some(port))
    {
        return None;
    }
    parse_proxy_url(grpc_proxy)
        .or_else(|| parse_proxy_url(https_proxy))
        .or_else(|| parse_proxy_url(http_proxy))
}

pub fn grpc_proxy_from_env(host: &str, port: u16) -> Option<Url> {
    let grpc = env_pair("grpc_proxy", "GRPC_PROXY");
    let https = env_pair("HTTPS_PROXY", "https_proxy");
    let http = env_pair("HTTP_PROXY", "http_proxy");
    let no_grpc = env_pair("no_grpc_proxy", "NO_GRPC_PROXY");
    let no_proxy = env_pair("NO_PROXY", "no_proxy");
    resolve_grpc_proxy(
        grpc.as_deref(),
        https.as_deref(),
        http.as_deref(),
        no_grpc.as_deref(),
        no_proxy.as_deref(),
        host,
        port,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    #[test]
    fn proxy_selection_matches_node_env_proxy_and_no_proxy_rules() {
        let cfg = ProxyConfig::from_parts(
            Some("http://127.0.0.1:12000"),
            Some("http://127.0.0.1:12001"),
            Some(
                ".aliyuncs.com, *.feishu.cn, qyapi.weixin.qq.com, example.org:8443, 10.0.0.0/8, 192.168.1.5, fc00::/7",
            ),
        );

        let url = |s: &str| Url::parse(s).unwrap();
        // External HTTPS & HTTP outside NO_PROXY go through respective proxies.
        assert_eq!(
            cfg.proxy_for(&url("https://api.github.com/user"))
                .map(Url::as_str),
            Some("http://127.0.0.1:12001/")
        );
        assert_eq!(
            cfg.proxy_for(&url("https://oauth2.googleapis.com/token"))
                .map(Url::as_str),
            Some("http://127.0.0.1:12001/")
        );
        assert_eq!(
            cfg.proxy_for(&url("http://external.example.net/x"))
                .map(Url::as_str),
            Some("http://127.0.0.1:12000/")
        );

        // Domain suffix rules match exact and subdomains, never unrelated suffixes.
        assert!(cfg.proxy_for(&url("https://aliyuncs.com/a")).is_none());
        assert!(
            cfg.proxy_for(&url("https://bucket.oss-cn-hangzhou.aliyuncs.com/a"))
                .is_none()
        );
        assert!(cfg.proxy_for(&url("https://open.feishu.cn/x")).is_none());
        assert!(cfg.proxy_for(&url("https://feishu.cn/x")).is_none());
        assert!(
            cfg.proxy_for(&url("https://qyapi.weixin.qq.com/x"))
                .is_none()
        );
        assert!(
            cfg.proxy_for(&url("https://notfeishu.cn/x")).is_some(),
            "suffix match must require a dot boundary"
        );
        assert!(
            cfg.proxy_for(&url("https://evilaliyuncs.com/x")).is_some(),
            "leading-dot rule must require a dot boundary"
        );

        // Port-scoped NO_PROXY only bypasses matching port.
        assert!(cfg.proxy_for(&url("https://example.org:8443/x")).is_none());
        assert!(cfg.proxy_for(&url("https://example.org/x")).is_some());

        // IP and CIDR NO_PROXY rules.
        assert!(cfg.proxy_for(&url("https://10.20.30.40/x")).is_none());
        assert!(cfg.proxy_for(&url("https://192.168.1.5/x")).is_none());
        assert!(cfg.proxy_for(&url("https://192.168.1.6/x")).is_some());
        assert!(cfg.proxy_for(&url("https://[fd12::1]/x")).is_none());

        // Loopback is ALWAYS direct even when NO_PROXY is empty.
        let no_bypass = ProxyConfig::from_parts(None, Some("http://127.0.0.1:12001"), None);
        for local in [
            "http://127.0.0.1:8799/health",
            "https://127.0.0.2/x",
            "http://[::1]:8800/x",
            "http://localhost:8801/x",
            "https://api.localhost/x",
        ] {
            assert!(no_bypass.proxy_for(&url(local)).is_none(), "{local}");
        }

        // HTTPS falls back to HTTP_PROXY when HTTPS_PROXY is unset; HTTP does not use HTTPS_PROXY.
        let http_only = ProxyConfig::from_parts(Some("127.0.0.1:12001"), None, None);
        assert_eq!(
            http_only
                .proxy_for(&url("https://api.github.com/"))
                .map(Url::as_str),
            Some("http://127.0.0.1:12001/")
        );
        let https_only = ProxyConfig::from_parts(None, Some("http://127.0.0.1:12001"), None);
        assert!(https_only.proxy_for(&url("http://example.net/")).is_none());
        assert!(https_only.proxy_for(&url("https://example.net/")).is_some());

        // Wildcard NO_PROXY disables proxying for everything.
        let star = ProxyConfig::from_parts(Some("http://127.0.0.1:12001"), None, Some("*"));
        assert!(star.proxy_for(&url("https://api.github.com/")).is_none());
    }

    #[test]
    fn debug_never_exposes_proxy_credentials() {
        let cfg = ProxyConfig::from_parts(
            Some("http://alice:super-secret-pass@127.0.0.1:12001"),
            Some("http://bob:another-secret@127.0.0.1:12002"),
            None,
        );
        let rendered = format!("{cfg:?}");
        assert!(!rendered.contains("super-secret-pass"));
        assert!(!rendered.contains("another-secret"));
        assert!(!rendered.contains("alice"));
    }

    #[tokio::test]
    async fn client_builder_routes_external_via_proxy_and_keeps_loopback_and_no_proxy_direct() {
        // Minimal mock HTTP forward proxy listening on loopback.
        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();
        let proxy_task = tokio::spawn(async move {
            let (mut stream, _) = proxy_listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(
                req.starts_with("GET http://proxied.example.test/ping HTTP/1.1"),
                "unexpected proxied request line: {req}"
            );
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nvia-proxy!",
                )
                .await
                .unwrap();
        });

        // Direct loopback target (must NEVER go through the proxy).
        let direct_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let direct_addr = direct_listener.local_addr().unwrap();
        let direct_task = tokio::spawn(async move {
            let (mut stream, _) = direct_listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf).await.unwrap();
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\ndirect",
                )
                .await
                .unwrap();
        });

        let cfg = ProxyConfig::from_parts(
            Some(&format!("http://{proxy_addr}")),
            Some(&format!("http://{proxy_addr}")),
            Some("bypass.example.test"),
        );
        let client = cfg.client_builder().build().unwrap();

        let proxied_body = client
            .get("http://proxied.example.test/ping")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(proxied_body, "via-proxy!");

        let direct_body = client
            .get(format!("http://{direct_addr}/local"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(direct_body, "direct");

        proxy_task.await.unwrap();
        direct_task.await.unwrap();
    }

    #[test]
    fn grpc_proxy_resolution_respects_priority_no_proxy_and_loopback() {
        assert_eq!(
            resolve_grpc_proxy(
                Some("http://127.0.0.1:12002"),
                Some("http://127.0.0.1:12001"),
                Some("http://127.0.0.1:12000"),
                None,
                Some(".aliyuncs.com"),
                "us-speech.googleapis.com",
                443,
            )
            .map(|u| u.to_string()),
            Some("http://127.0.0.1:12002/".to_owned())
        );
        // Falls back to HTTPS_PROXY when grpc_proxy is unset.
        assert_eq!(
            resolve_grpc_proxy(
                None,
                Some("http://127.0.0.1:12001"),
                None,
                None,
                None,
                "us-speech.googleapis.com",
                443,
            )
            .map(|u| u.to_string()),
            Some("http://127.0.0.1:12001/".to_owned())
        );
        // Bypassed by either no_grpc_proxy or NO_PROXY.
        assert!(
            resolve_grpc_proxy(
                Some("http://127.0.0.1:12002"),
                None,
                None,
                Some(".googleapis.com"),
                None,
                "us-speech.googleapis.com",
                443,
            )
            .is_none()
        );
        assert!(
            resolve_grpc_proxy(
                Some("http://127.0.0.1:12002"),
                None,
                None,
                None,
                Some("us-speech.googleapis.com:443"),
                "us-speech.googleapis.com",
                443,
            )
            .is_none()
        );
        // Loopback is always direct.
        assert!(
            resolve_grpc_proxy(
                Some("http://127.0.0.1:12002"),
                None,
                None,
                None,
                None,
                "127.0.0.1",
                443,
            )
            .is_none()
        );
    }
}
