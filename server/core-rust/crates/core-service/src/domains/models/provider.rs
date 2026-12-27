use super::*;
use core_domain::domains::models::network::{self, Network, Purpose, Url};
use core_store::domains::models::{Catalog, Listing};
use reqwest::{Client, Response as Remote, header::HeaderValue};
use std::{collections::HashSet, net::SocketAddr};
use tokio::time::timeout;

const PRIVATE: &str = "不允许访问本机或私有网络地址";
const LOOKUP: &str = "无法解析目标域名";
const NETWORK: &str = "无法获取模型列表，请检查服务地址或网络连接";
const BAD_JSON: &str = "服务返回的模型列表格式无效";
const LARGE: &str = "模型列表响应过大，请手动填写模型 ID";
const MIB: usize = 1024 * 1024;
fn vetted(policy: &Network, purpose: Purpose, host: &str, addresses: &[SocketAddr]) -> Result<()> {
    if addresses.is_empty() {
        return Err(fail(LOOKUP));
    }
    // Image requests never inherit a private-address exemption for these ranges.
    if purpose == Purpose::Image && addresses.iter().any(|a| network::image_forbidden(a.ip())) {
        return Err(fail(PRIVATE));
    }
    let Network::Public { exceptions } = policy else {
        return Ok(());
    };
    if network::private_name(host) {
        return Err(fail(PRIVATE));
    }
    let allowed = exceptions.iter().any(|name| {
        name.len() <= 253
            && name
                .trim_end_matches('.')
                .eq_ignore_ascii_case(host.trim_end_matches('.'))
            && name.parse::<std::net::IpAddr>().is_err()
    });
    if !allowed && addresses.iter().any(|a| network::forbidden(a.ip())) {
        return Err(fail(PRIVATE));
    }
    Ok(())
}
/// Validate every DNS answer. When direct, bind the original hostname to the
/// vetted addresses for the lifetime of this request (including pagination).
/// When routed via an outbound HTTP proxy, apply the same legacy URL + DNS
/// private-network vetting before returning a proxied client without pinning.
pub(crate) async fn client(policy: &Network, url: &Url, purpose: Purpose) -> Result<Client> {
    let proxy = core_domain::outbound::ProxyConfig::from_env();
    client_with_proxy(policy, url, purpose, &proxy).await
}

async fn client_with_proxy(
    policy: &Network,
    url: &Url,
    purpose: Purpose,
    proxy: &core_domain::outbound::ProxyConfig,
) -> Result<Client> {
    client_with_lookup(policy, url, purpose, proxy, |name, port| async move {
        timeout(
            Duration::from_secs(10),
            tokio::net::lookup_host((name.as_str(), port)),
        )
        .await
        .map_err(|_| fail("域名解析超时"))?
        .map_err(|_| fail(LOOKUP))
        .map(Iterator::collect)
    })
    .await
}

async fn client_with_lookup<F, Fut>(
    policy: &Network,
    url: &Url,
    purpose: Purpose,
    proxy: &core_domain::outbound::ProxyConfig,
    lookup: F,
) -> Result<Client>
where
    F: FnOnce(String, u16) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<SocketAddr>>>,
{
    let public = matches!(policy, Network::Public { .. });
    let mut resolved = None;
    if public || purpose == Purpose::Image {
        let host = url.host_str().ok_or_else(|| fail(LOOKUP))?;
        if public && (url.scheme() != "https" || network::private_name(host)) {
            return Err(fail(PRIVATE));
        }
        let name = host.trim_matches(['[', ']']);
        if purpose == Purpose::Image
            && name
                .parse::<std::net::IpAddr>()
                .is_ok_and(network::image_forbidden)
        {
            return Err(fail(PRIVATE));
        }
        let addrs = lookup(
            name.to_owned(),
            url.port_or_known_default().unwrap_or(443),
        )
        .await?;
        vetted(policy, purpose, host, &addrs)?;
        resolved = Some((host, addrs));
    }
    if let Some(proxy_url) = proxy.proxy_for(url) {
        return core_domain::outbound::client_builder_for_proxy(proxy_url)?
            .build()
            .map_err(|_| CoreError::Internal);
    }
    let mut builder = core_domain::outbound::direct_client_builder();
    if let Some((host, addrs)) = resolved {
        builder = builder.resolve_to_addrs(host, &addrs);
    }
    builder.build().map_err(|_| CoreError::Internal)
}
fn secret(value: &str) -> Result<HeaderValue> {
    let mut h = HeaderValue::from_str(value).map_err(|_| fail(NETWORK))?;
    h.set_sensitive(true);
    Ok(h)
}
pub(crate) async fn read(
    mut response: Remote,
    limit: usize,
    oversize: &'static str,
    failed: &'static str,
) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| fail(failed))? {
        if body.len() + chunk.len() > limit {
            return Err(fail(oversize));
        }
        body.extend_from_slice(&chunk)
    }
    Ok(body)
}
pub(super) async fn list(request: &Listing, policy: &Network) -> Result<Directory> {
    timeout(Duration::from_secs(30), pages(request, policy))
        .await
        .map_err(|_| fail(NETWORK))?
}
async fn pages(r: &Listing, policy: &Network) -> Result<Directory> {
    // Short placeholders like "1" are common on local OpenAI-compatible endpoints.
    let echoes_key = |s: &str| r.key.len() >= 16 && s.contains(r.key.as_str());
    let anthropic = r.provider == "anthropic";
    let mut base = Url::parse(&r.endpoint).map_err(|_| CoreError::Invalid)?;
    let suffix = if anthropic && !base.path().ends_with("/v1")
        || base.path().trim_end_matches('/').is_empty()
    {
        "/v1/models"
    } else {
        "/models"
    };
    base.set_path(&format!("{}{suffix}", base.path().trim_end_matches('/')));
    let http = client(policy, &base, Purpose::List).await?;
    let mut next = base.clone();
    let mut result = Directory::default();
    let mut ids = HashSet::new();
    let mut cursors = HashSet::new();
    let mut left = 8 * MIB;
    for _ in 0..100 {
        let req = http.get(next);
        let req = if anthropic {
            req.header("x-api-key", secret(&r.key)?)
                .header("anthropic-version", "2023-06-01")
        } else {
            req.header(
                "Authorization",
                secret(&zeroize::Zeroizing::new(format!(
                    "Bearer {}",
                    r.key.as_str()
                )))?,
            )
        };
        let resp = req.send().await.map_err(|_| fail(NETWORK))?;
        if !resp.status().is_success() {
            return Err(match resp.status().as_u16() {
                401 | 403 => fail("API Key 无效或没有读取模型列表的权限"),
                404 => fail("此地址未提供模型列表，可手动填写模型 ID"),
                status => fail(format!("获取模型列表失败（{status}），请稍后重试")),
            });
        }
        let bytes = read(resp, left.min(2 * MIB), LARGE, "读取模型列表失败，请重试").await?;
        left -= bytes.len();
        let data: Value = serde_json::from_slice(&bytes).map_err(|_| fail(BAD_JSON))?;
        for item in data["data"].as_array().ok_or_else(|| fail(BAD_JSON))? {
            let Ok(id) = text(&item["id"], 200) else {
                continue;
            };
            let name = item["display_name"].as_str().unwrap_or_default().trim();
            // Even a successful, malicious response can echo the bearer key.
            if echoes_key(id) || echoes_key(name) {
                return Err(fail(BAD_JSON));
            }
            ids.insert(id.to_owned());
            if !name.is_empty()
                && name != id
                && name.encode_utf16().count() <= 200
                && id != "__proto__"
            {
                result.names.insert(id.into(), name.into());
            }
        }
        result.has_more = data["has_more"] == true;
        if !result.has_more || ids.len() >= 10000 {
            break;
        }
        let (param, cursor) = match data["next_cursor"].as_str() {
            Some(s) => ("cursor", s),
            None => ("after_id", data["last_id"].as_str().unwrap_or_default()),
        };
        if echoes_key(cursor) {
            return Err(fail(BAD_JSON));
        }
        if cursor.is_empty()
            || cursor.encode_utf16().count() > 1000
            || !cursors.insert(cursor.to_owned())
        {
            break;
        }
        next = base.clone();
        next.query_pairs_mut().append_pair(param, cursor);
    }
    result.models = ids.into_iter().collect();
    result
        .models
        .sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    Ok(result)
}

pub(super) async fn download(url: &Url, old: Option<&Catalog>) -> Result<(Catalog, &'static str)> {
    let http = client(&Network::Local, url, Purpose::Limits).await?;
    let mut get = http
        .get(url.clone())
        .header("accept", "application/json")
        .header("user-agent", "OpenMausBot");
    let etag = old.and_then(|c| c.etag.as_ref());
    if let Some(etag) = etag {
        get = get.header("if-none-match", etag)
    }
    let resp = get.send().await.map_err(|_| CoreError::Internal)?;
    let (providers, etag, status) = if resp.status().as_u16() == 304 && etag.is_some() {
        (
            old.ok_or(CoreError::Internal)?.document["providers"].clone(),
            etag.cloned(),
            "not-modified",
        )
    } else {
        if !resp.status().is_success() || resp.content_length().is_some_and(|n| n > 20 * MIB as u64)
        {
            return Err(CoreError::Internal);
        }
        let tag = resp
            .headers()
            .get("etag")
            .and_then(|h| h.to_str().ok())
            .filter(|s| s.len() <= 256 && !s.chars().any(char::is_control))
            .map(str::to_owned);
        let body = read(resp, 20 * MIB, LARGE, NETWORK).await?;
        let raw = serde_json::from_slice(&body).map_err(|_| CoreError::Internal)?;
        (
            limits::trim(raw).ok_or(CoreError::Internal)?,
            tag,
            "updated",
        )
    };
    let at = now();
    let timestamp = time::OffsetDateTime::from_unix_timestamp_nanos(at as i128 * 1_000_000)
        .map_err(|_| CoreError::Internal)?
        .format(&time::macros::format_description!(
            "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z"
        ))
        .map_err(|_| CoreError::Internal)?;
    Ok((
        Catalog {
            at,
            etag,
            document: json!({"updatedAt":timestamp,"providers":providers}),
        },
        status,
    ))
}

#[cfg(test)]
#[test]
fn every_dns_record_is_checked_and_only_exact_names_may_be_exempt() {
    let policy = Network::Public {
        exceptions: vec!["relay.example".into()],
    };
    let answers = [
        "8.8.8.8:443".parse().unwrap(),
        "127.0.0.1:443".parse().unwrap(),
    ];
    assert!(vetted(&policy, Purpose::List, "relay.example", &answers).is_ok());
    assert!(vetted(&policy, Purpose::List, "sub.relay.example", &answers).is_err());
    assert!(vetted(&policy, Purpose::List, "relay.example.evil", &answers).is_err());
    assert!(vetted(&policy, Purpose::List, "localhost", &answers).is_err());
    assert!(vetted(&policy, Purpose::List, "other.example", &answers[..1]).is_ok());
}

#[cfg(test)]
#[test]
fn image_dns_veto_precedes_every_network_exemption() {
    for policy in [
        Network::Local,
        Network::Public {
            exceptions: vec!["relay.example".into()],
        },
    ] {
        for denied in [
            "[::]:443",
            "[fe80::abcd]:443",
            "[febf::ffff]:443",
            "[64:ff9b::192.168.0.1]:443",
            "[64:ff9b::7f00:1]:443",
            "169.254.0.1:443",
            "0.1.2.3:443",
            "[::ffff:169.254.0.1]:443",
            "[::ffff:0.1.2.3]:443",
        ] {
            let mixed = ["8.8.8.8:443".parse().unwrap(), denied.parse().unwrap()];
            assert!(vetted(&policy, Purpose::Image, "relay.example", &mixed).is_err());
            assert!(vetted(&policy, Purpose::List, "relay.example", &mixed).is_ok());
        }
        assert!(
            vetted(
                &policy,
                Purpose::Image,
                "relay.example",
                &["10.0.0.1:443".parse().unwrap()]
            )
            .is_ok()
        );
        assert!(vetted(&policy, Purpose::Image, "relay.example", &[]).is_err());
    }
}

#[cfg(test)]
#[tokio::test]
async fn proxied_model_client_still_blocks_private_targets_and_routes_public_via_proxy() {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let proxy = core_domain::outbound::ProxyConfig::from_parts(
        Some(&format!("http://{proxy_addr}")),
        Some(&format!("http://{proxy_addr}")),
        Some("direct.example.test"),
    );

    // Public policy MUST still reject private hostnames and private DNS answers even when proxied.
    let public = Network::Public { exceptions: vec![] };
    assert!(
        client_with_lookup(
            &public,
            &Url::parse("https://localhost/v1").unwrap(),
            Purpose::List,
            &proxy,
            |_, _| async { unreachable!("private hostname must fail before lookup") },
        )
        .await
        .is_err()
    );
    assert!(
        client_with_lookup(
            &public,
            &Url::parse("https://rebind.example.test/v1").unwrap(),
            Purpose::List,
            &proxy,
            |_, _| async { Ok(vec!["127.0.0.1:443".parse().unwrap()]) },
        )
        .await
        .is_err()
    );
    assert!(
        client_with_lookup(
            &Network::Public {
                exceptions: vec!["relay.example.test".into()],
            },
            &Url::parse("https://relay.example.test/v1").unwrap(),
            Purpose::Image,
            &proxy,
            |_, _| async { Ok(vec!["169.254.169.254:443".parse().unwrap()]) },
        )
        .await
        .is_err()
    );

    // Valid public host outside NO_PROXY builds a proxied client that hits the configured proxy.
    let server = tokio::spawn(async move {
        let (mut stream, _) = proxy_listener.accept().await.unwrap();
        let mut buf = [0u8; 2048];
        let n = stream.read(&mut buf).await.unwrap();
        let req = String::from_utf8_lossy(&buf[..n]);
        assert!(
            req.starts_with("GET http://model-api.example.test/v1/models HTTP/1.1"),
            "expected proxied model request, got: {req}"
        );
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await
            .unwrap();
    });
    let http = client_with_proxy(
        &Network::Local,
        &Url::parse("http://model-api.example.test/v1/models").unwrap(),
        Purpose::List,
        &proxy,
    )
    .await
    .unwrap();
    let body = http
        .get("http://model-api.example.test/v1/models")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(body, "ok");
    server.await.unwrap();
}
