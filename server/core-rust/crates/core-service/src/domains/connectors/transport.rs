//! Outbound D17 HTTP. A client belongs to a single checked origin and
//! address set. Never log a request, response, or reqwest error with its URL.
use super::*;
use reqwest::{
    Client, Method, Response as Remote, Url,
    dns::{Addrs, Name, Resolve, Resolving},
    header::{HeaderName, HeaderValue},
};
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

mod mcp;
#[cfg(test)]
pub(super) mod tests;

pub(super) struct SystemDns;
impl Resolve for SystemDns {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let answers = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let addresses = answers.take(65).collect::<Vec<_>>();
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

// Overrides must be exhaustive. Never fall back to a second system
// lookup if reqwest cannot match the name to the checked origin.
struct RejectDns;
impl Resolve for RejectDns {
    fn resolve(&self, _: Name) -> Resolving {
        Box::pin(async { Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied).into()) })
    }
}

pub(super) struct Http<R = SystemDns> {
    resolver: Arc<R>,
    proxy: Option<core_domain::outbound::ProxyConfig>,
}
impl Default for Http {
    fn default() -> Self {
        Self {
            resolver: Arc::new(SystemDns),
            proxy: None,
        }
    }
}
impl<R> Http<R> {
    #[cfg(test)]
    pub(super) fn with_resolver(resolver: Arc<R>) -> Self {
        Self {
            resolver,
            proxy: None,
        }
    }
    #[cfg(test)]
    pub(super) fn with_proxy(
        resolver: Arc<R>,
        proxy: core_domain::outbound::ProxyConfig,
    ) -> Self {
        Self {
            resolver,
            proxy: Some(proxy),
        }
    }
    fn proxy_config(&self) -> core_domain::outbound::ProxyConfig {
        self.proxy
            .clone()
            .unwrap_or_else(core_domain::outbound::ProxyConfig::from_env)
    }
}

fn network(e: reqwest::Error) -> CoreError {
    // Only these failures prove that no request reached the provider.
    if e.is_builder() || e.is_connect() {
        CoreError::Invalid
    } else {
        CoreError::UnknownEffect
    }
}

async fn body(mut response: Remote, limit: usize) -> Result<Vec<u8>> {
    if response.content_length().is_some_and(|n| n > limit as u64) {
        return Err(CoreError::TooLarge);
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network)? {
        if chunk.len() > limit - data.len() {
            return Err(CoreError::TooLarge);
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

impl<R: Resolve + 'static> Http<R> {
    fn proxied(&self, proxy_url: &Url) -> Result<Client> {
        core_domain::outbound::client_builder_for_proxy(proxy_url)?
            .pool_max_idle_per_host(0)
            .user_agent("NexBot/1")
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|_| CoreError::Internal)
    }

    fn pinned(&self, url: &Url, ips: &[IpAddr]) -> Result<Client> {
        let host = url.host_str().ok_or(CoreError::Invalid)?;
        let port = url.port_or_known_default().ok_or(CoreError::Invalid)?;
        if ips.is_empty() || ips.len() > 64 || port == 0 {
            return Err(CoreError::Invalid);
        }
        // Hyper handles literal IPs without consulting its resolver.
        if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>()
            && !ips.contains(&ip)
        {
            return Err(CoreError::Forbidden);
        }
        let addrs = ips
            .iter()
            .map(|ip| SocketAddr::new(*ip, port))
            .collect::<Vec<_>>();
        core_domain::outbound::direct_client_builder()
            .pool_max_idle_per_host(0)
            .user_agent("NexBot/1")
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .dns_resolver(Arc::new(RejectDns))
            .resolve_to_addrs(host, &addrs)
            .build()
            .map_err(|_| CoreError::Internal)
    }

    /// Selects a proxied client when `proxy_config()` matches `url` (after
    /// caller-side URL + DNS validation supplied `ips`), otherwise keeps
    /// direct DNS pinning (`resolve_to_addrs` + `RejectDns`).
    fn client_for_vetted(&self, url: &Url, ips: &[IpAddr]) -> Result<Client> {
        let host = url.host_str().ok_or(CoreError::Invalid)?;
        let port = url.port_or_known_default().ok_or(CoreError::Invalid)?;
        if ips.is_empty() || ips.len() > 64 || port == 0 {
            return Err(CoreError::Invalid);
        }
        if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>()
            && !ips.contains(&ip)
        {
            return Err(CoreError::Forbidden);
        }
        let proxy_cfg = self.proxy_config();
        if let Some(proxy_url) = proxy_cfg.proxy_for(url) {
            return self.proxied(proxy_url);
        }
        self.pinned(url, ips)
    }

    async fn exchange(&self, req: provider::Request) -> Result<provider::Reply> {
        let url = Url::parse(&req.url).map_err(|_| CoreError::Invalid)?;
        let host = url.host_str().ok_or(CoreError::Invalid)?;
        if url.scheme() != "https"
            || url.port().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || !matches!(
                host,
                "github.com" | "api.github.com" | "oauth2.googleapis.com" | "gmail.googleapis.com"
            )
        {
            return Err(CoreError::Forbidden);
        }
        let proxy_cfg = self.proxy_config();
        let client = if let Some(proxy_url) = proxy_cfg.proxy_for(&url) {
            // Fixed first-party HTTPS hosts follow legacy oauthFetch via proxy
            // without letting local/poisoned DNS block GitHub/Google OAuth.
            self.proxied(proxy_url)?
        } else {
            let ips = connector_addresses(self, url.as_str(), false).await?;
            self.pinned(&url, &ips)?
        };
        self.send_with_client(client, url, req).await
    }

    #[cfg(test)]
    async fn send_pinned(
        &self,
        url: Url,
        ips: &[IpAddr],
        req: provider::Request,
    ) -> Result<provider::Reply> {
        let client = self.client_for_vetted(&url, ips)?;
        self.send_with_client(client, url, req).await
    }

    async fn send_with_client(
        &self,
        client: Client,
        url: Url,
        req: provider::Request,
    ) -> Result<provider::Reply> {
        let method = Method::from_bytes(req.method.as_bytes()).map_err(|_| CoreError::Invalid)?;
        let mut request = client.request(method, url);
        for (key, v) in req.headers.as_object().ok_or(CoreError::Invalid)? {
            let key = HeaderName::from_bytes(key.as_bytes()).map_err(|_| CoreError::Invalid)?;
            if !matches!(
                key.as_str(),
                "authorization"
                    | "accept"
                    | "content-type"
                    | "x-github-api-version"
                    | "if-modified-since"
            ) {
                return Err(CoreError::Invalid);
            }
            let mut value = HeaderValue::from_str(v.as_str().ok_or(CoreError::Invalid)?)
                .map_err(|_| CoreError::Invalid)?;
            value.set_sensitive(key == header::AUTHORIZATION);
            request = request.header(key, value);
        }
        request = match req.body {
            Value::Null => request,
            Value::String(form) => request.body(form),
            other => request.body(serde_json::to_vec(&other).map_err(|_| CoreError::Invalid)?),
        };
        let response = request.send().await.map_err(network)?;
        let status = response.status();
        if status.is_redirection() && status != StatusCode::NOT_MODIFIED {
            return Err(CoreError::Forbidden);
        }
        let modified = response
            .headers()
            .get(header::LAST_MODIFIED)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        // A size limit protects memory, but cannot establish whether a
        // POST/DELETE has already rotated or revoked a credential.
        let bytes = body(response, req.limit).await.map_err(|error| {
            if req.method == "GET" {
                error
            } else {
                CoreError::UnknownEffect
            }
        })?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            match serde_json::from_slice(&bytes) {
                Ok(v) => v,
                Err(_) if !status.is_success() => Value::Null,
                Err(_) if req.method == "GET" => return Err(CoreError::Invalid),
                Err(_) => return Err(CoreError::UnknownEffect),
            }
        };
        Ok(provider::Reply {
            status: status.as_u16(),
            body,
            modified,
        })
    }
}

impl<R: Resolve + 'static> Transport for Http<R> {
    fn request<'a>(&'a self, req: provider::Request) -> Pending<'a, provider::Reply> {
        Box::pin(self.exchange(req))
    }
    fn resolve<'a>(&'a self, host: &'a str) -> Pending<'a, Vec<IpAddr>> {
        Box::pin(async move {
            let name = host.parse::<Name>().map_err(|_| CoreError::Invalid)?;
            let answers = timeout(Duration::from_secs(5), self.resolver.resolve(name))
                .await
                .map_err(|_| CoreError::Timeout)?
                .map_err(|_| CoreError::Invalid)?;
            let ips = answers.take(65).map(|addr| addr.ip()).collect::<Vec<_>>();
            if ips.is_empty() || ips.len() > 64 {
                return Err(CoreError::Invalid);
            }
            Ok(ips)
        })
    }
    fn mcp<'a>(
        &'a self,
        url: &'a str,
        transport: &'a str,
        credentials: provider::McpCredentials<'a>,
        pinned: Vec<IpAddr>,
    ) -> Pending<'a, Value> {
        Box::pin(async move {
            let base = Url::parse(url).map_err(|_| CoreError::Invalid)?;
            credentials.token_for(&base)?;
            let client = self.client_for_vetted(&base, &pinned)?;
            timeout(
                Duration::from_secs(15),
                mcp::probe(client, base, transport, credentials),
            )
            .await
            .map_err(|_| CoreError::Timeout)?
        })
    }
    fn mcp_call<'a>(&'a self, call: provider::McpCall<'a>) -> Pending<'a, Value> {
        Box::pin(async move {
            let base = Url::parse(call.url).map_err(|_| CoreError::Invalid)?;
            call.credentials.token_for(&base)?;
            let client = self.client_for_vetted(&base, &call.pinned)?;
            match timeout(
                Duration::from_secs(45),
                mcp::call(
                    client,
                    base,
                    call.transport,
                    call.credentials,
                    call.tool,
                    call.arguments,
                    call.dispatched,
                ),
            )
            .await
            {
                Ok(res) => res,
                Err(_) if call.dispatched.load(std::sync::atomic::Ordering::SeqCst) => {
                    Err(CoreError::UnknownEffect)
                }
                Err(_) => Err(CoreError::Timeout),
            }
        })
    }
    fn github_log<'a>(&'a self, path: &'a str, token: &'a str) -> Pending<'a, Option<String>> {
        Box::pin(async move {
            if !path.starts_with("/repos/")
                || path.contains("..")
                || path.contains(['?', '#', '\r', '\n'])
            {
                return Err(CoreError::Invalid);
            }
            let url = Url::parse(&format!("{GITHUB}{path}")).map_err(|_| CoreError::Invalid)?;
            if url.scheme() != "https" || url.host_str() != Some("api.github.com") {
                return Err(CoreError::Forbidden);
            }
            let proxy_cfg = self.proxy_config();
            let client = if let Some(proxy_url) = proxy_cfg.proxy_for(&url) {
                self.proxied(proxy_url)?
            } else {
                let ips = connector_addresses(self, url.as_str(), false).await?;
                self.pinned(&url, &ips)?
            };
            let mut auth = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| CoreError::Invalid)?;
            auth.set_sensitive(true);
            let resp = client
                .get(url)
                .header(header::AUTHORIZATION, auth)
                .header(header::ACCEPT, "application/vnd.github+json")
                .header("x-github-api-version", "2022-11-28")
                .send()
                .await
                .map_err(network)?;
            let status = resp.status();
            if status == StatusCode::NOT_FOUND {
                return Ok(None);
            }
            let final_resp = if status.is_redirection() {
                let location = resp
                    .headers()
                    .get(header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or(CoreError::Invalid)?;
                let target = core_domain::domains::external_bots::net::address(location, true)?;
                // Validate public destination before following GitHub's signed blob redirect,
                // and NEVER forward the GitHub Authorization token to the blob host.
                let blob_ips = connector_addresses(self, target.as_str(), false).await?;
                let blob_client = self.client_for_vetted(&target, &blob_ips)?;
                let blob_resp = blob_client.get(target).send().await.map_err(network)?;
                if blob_resp.status() == StatusCode::NOT_FOUND {
                    return Ok(None);
                }
                if !blob_resp.status().is_success() {
                    return Err(CoreError::Invalid);
                }
                blob_resp
            } else if status.is_success() {
                resp
            } else if status == StatusCode::UNAUTHORIZED {
                return Err(CoreError::Unauthorized);
            } else {
                return Err(CoreError::Invalid);
            };
            let bytes = body(final_resp, 4_000_000).await?;
            Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
        })
    }
}
