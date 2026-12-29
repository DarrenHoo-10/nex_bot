use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use core_domain::domains::devices::{Release, UpdateLookup};
use regex::Regex;
use reqwest::Client;
use ring::hmac;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;

const RELEASES: &str = "https://github.com/DarrenHoo-10/nex_bot/releases";
const API: &str = "https://api.github.com/repos/DarrenHoo-10/nex_bot/releases?per_page=20";
const MANIFEST: &str = "nexbot/releases/manifest.json";
const PLATFORMS: [&str; 6] = [
    "windows",
    "android",
    "mac",
    "ios",
    "linux-x64",
    "linux-arm64",
];
fn matches_pattern(pattern: &str, s: &str) -> bool {
    Regex::new(pattern).is_ok_and(|p| p.is_match(s))
}
fn safe(s: &str) -> bool {
    !s.is_empty()
        && !matches!(s, "." | "..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}
fn version(s: &str) -> Option<[u64; 3]> {
    let mut parts = s.split('.');
    let mut part = || {
        parts
            .next()
            .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))?
            .parse()
            .ok()
    };
    let result = [part()?, part()?, part()?];
    parts.next().is_none().then_some(result)
}
fn strval(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn manifest(v: &Value) -> Value {
    let mut out = json!({});
    if v["version"] != 1 || !v["tag"].is_string() || !v["platforms"].is_object() {
        return out;
    }
    for platform in PLATFORMS.into_iter().chain(["windows-setup"]) {
        let item = &v["platforms"][platform];
        let Some((tag, file)) = strval(&item["key"])
            .strip_prefix("nexbot/releases/")
            .and_then(|s| s.split_once('/'))
        else {
            continue;
        };
        if !safe(tag)
            || !safe(file)
            || item["file"] != file
            || version(strval(&item["version"])).is_none()
            || !item["size"]
                .as_u64()
                .is_some_and(|s| (1..=9007199254740991).contains(&s))
            || !matches_pattern("^[a-f0-9]{64}$", strval(&item["sha256"]))
        {
            continue;
        }
        let tag = item["tag"].as_str().filter(|s| safe(s)).unwrap_or(tag);
        let fallback = |name: &str| {
            item[name]
                .as_str()
                .or_else(|| v[name].as_str().filter(|_| tag == v["tag"]))
                .unwrap_or_default()
                .to_owned()
        };
        let mut entry = json!({"tag":tag,"version":item["version"],"file":file,"key":item["key"],"size":item["size"],"sha256":item["sha256"],
 "notes":fallback("notes").chars().take(2000).collect::<String>(),"publishedAt":fallback("publishedAt")});
        if platform == "mac" && item["notarized"] == true {
            entry["notarized"] = json!(true)
        }
        if platform == "ios" {
            for (k, re) in [
                (
                    "testFlightUrl",
                    r"^https://testflight\.apple\.com/join/[A-Za-z0-9]+$",
                ),
                (
                    "appStoreUrl",
                    r"^https://apps\.apple\.com/(?:[a-z]{2}/)?app/(?:[^/?#]+/)?id[0-9]+$",
                ),
            ] {
                if matches_pattern(re, strval(&item[k])) {
                    entry[k] = item[k].clone()
                }
            }
        }
        out[platform] = entry;
    }
    out
}
fn github(v: &Value) -> Value {
    let mut out = json!({"releasesPage":RELEASES});
    for row in v.as_array().into_iter().flatten() {
        if row["draft"] != false || !row["tag_name"].is_string() {
            continue;
        }
        for asset in row["assets"].as_array().into_iter().flatten() {
            let name = strval(&asset["name"]);
            let url = strval(&asset["browser_download_url"]);
            if asset["state"] != "uploaded" || !url.starts_with(&format!("{RELEASES}/download/")) {
                continue;
            }
            for (platform, pattern) in [
                (
                    "windows",
                    r"^NexBot-([0-9]+\.[0-9]+\.[0-9]+)-x64-Client-(?:Setup|Portable)\.exe$",
                ),
                (
                    "android",
                    r"^nexbot-([0-9]+\.[0-9]+\.[0-9]+)-([a-z]+)\.apk$",
                ),
            ] {
                if out.get(platform).is_some() {
                    continue;
                }
                if let Ok(re) = Regex::new(pattern)
                    && let Some(c) = re.captures(name)
                    && !c.get(2).is_some_and(|s| s.as_str().starts_with("unsigned"))
                {
                    out[platform] = json!({"name":name,"url":url,"size":asset["size"].as_u64().unwrap_or(0),"version":&c[1],"tag":row["tag_name"],"publishedAt":strval(&row["published_at"])});
                }
            }
        }
    }
    out
}
pub struct Mirror {
    origin: String,
    bucket: String,
    id: String,
    key: hmac::Key,
}
impl Mirror {
    pub fn new(endpoint: &str, bucket: &str, id: &str, secret: &[u8]) -> Result<Self> {
        let endpoint = endpoint
            .strip_prefix("https://")
            .unwrap_or(endpoint)
            .trim_end_matches('/');
        if id.is_empty()
            || secret.is_empty()
            || !matches_pattern("^[a-z0-9][a-z0-9-]{1,61}[a-z0-9]$", bucket)
            || !matches_pattern(
                r"^(?:[a-z0-9-]+\.)?oss-[a-z0-9-]+\.aliyuncs\.com$",
                endpoint,
            )
        {
            return Err(CoreError::Invalid);
        }
        let host = if endpoint.starts_with(&format!("{bucket}.")) {
            endpoint.into()
        } else {
            format!("{bucket}.{endpoint}")
        };
        Ok(Self {
            origin: format!("https://{host}"),
            bucket: bucket.into(),
            id: id.into(),
            key: hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, secret),
        })
    }
    /// Browser POSTs use the public regional endpoint even when the server
    /// talks to OSS over an internal network.
    pub(crate) fn direct_upload_origin(&self) -> Option<String> {
        let endpoint = self
            .origin
            .strip_prefix(&format!("https://{}.", self.bucket))?;
        matches_pattern(r"^oss-[a-z]{2}-[a-z0-9-]+\.aliyuncs\.com$", endpoint).then(|| {
            self.origin
                .replace("-internal.aliyuncs.com", ".aliyuncs.com")
        })
    }
    fn signature(&self, key: &str, date: &str) -> String {
        let material = format!("GET\n\n\n{date}\n/{}/{key}", self.bucket);
        STANDARD.encode(hmac::sign(&self.key, material.as_bytes()))
    }
    fn signed(&self, key: &str, ttl: u64) -> String {
        let expires = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            + ttl;
        let encode = |s: &str| {
            url::form_urlencoded::byte_serialize(s.as_bytes())
                .collect::<String>()
                .replace('+', "%20")
        };
        format!(
            "{}/{key}?OSSAccessKeyId={}&Expires={expires}&Signature={}",
            self.origin,
            encode(&self.id),
            encode(&self.signature(key, &expires.to_string()))
        )
    }
    async fn download(&self, client: &Client, key: &str) -> Result<Body> {
        let date = httpdate::fmt_http_date(SystemTime::now());
        let auth = format!("OSS {}:{}", self.id, self.signature(key, &date));
        let response = client
            .get(format!("{}/{key}", self.origin))
            .timeout(Duration::from_secs(300))
            .header("date", date)
            .header("authorization", auth)
            .send()
            .await
            .map_err(|_| CoreError::Busy)?;
        if !response.status().is_success() {
            return Err(CoreError::Busy);
        }
        Ok(Body::from_stream(response.bytes_stream()))
    }
}
pub struct Downloads {
    mirror: Option<Mirror>,
    client: Client,
    releases: Mutex<Option<(Instant, Value)>>,
    entries: Mutex<Option<(Instant, Value)>>,
    refreshing: Mutex<()>,
}
impl Downloads {
    #[cfg(test)]
    pub(crate) async fn fixture(addr: std::net::SocketAddr) -> Self {
        assert!(addr.ip().is_loopback());
        let mut mirror =
            Mirror::new("oss-fixture.aliyuncs.com", "fixture", "test", b"fixture").unwrap();
        mirror.origin = format!("http://{addr}");
        let mut downloads = Self::offline().await;
        downloads.client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        downloads.mirror = Some(mirror);
        let mut entries = json!({});
        for p in PLATFORMS {
            entries[p] = json!({"file":"fixture.bin","key":format!("{p}/fixture.bin"),"size":7,"version":"1.2.3"});
        }
        *downloads.entries.lock().await =
            Some((Instant::now() + Duration::from_secs(3600), entries));
        downloads
    }
    #[cfg(test)]
    pub(crate) async fn offline() -> Self {
        let downloads = Self::new(None).unwrap();
        // Keep inventory checks isolated even when the development machine
        // can reach GitHub. No installer artifacts exist in this fixture.
        *downloads.releases.lock().await =
            Some((Instant::now() + Duration::from_secs(3600), json!({})));
        downloads
    }

    pub fn new(mirror: Option<Mirror>) -> Result<Self> {
        let client = core_domain::outbound::client_builder()
            .timeout(Duration::from_secs(8))
            .user_agent("NexBot-Core")
            .build()
            .map_err(|_| CoreError::Internal)?;
        Ok(Self {
            mirror,
            client,
            releases: Mutex::default(),
            entries: Mutex::default(),
            refreshing: Mutex::default(),
        })
    }
    pub(crate) async fn device_release(
        self: &std::sync::Arc<Self>,
        platform: &str,
        current: &str,
        lookup: UpdateLookup,
    ) -> Option<Release> {
        if self.mirror.is_none()
            || !matches!(platform, "linux-x64" | "linux-arm64" | "windows" | "mac")
        {
            return None;
        }
        let entries = if lookup == UpdateLookup::Cached {
            let cached = self.entries.lock().await.clone();
            if cached
                .as_ref()
                .is_none_or(|(until, _)| *until <= Instant::now())
                && self.refreshing.try_lock().is_ok()
            {
                let source = self.clone();
                tokio::spawn(async move {
                    source.load(true).await;
                });
            }
            cached?.1
        } else {
            self.load_inner(true, true).await
        };
        Self::select_device_release(&entries, platform, current, lookup)
    }
    fn select_device_release(
        entries: &Value,
        platform: &str,
        current: &str,
        lookup: UpdateLookup,
    ) -> Option<Release> {
        // Status accepts a portable Windows entry. Automatic upgrades only
        // use the NSIS release, exactly as the client update endpoint does.
        let setup = platform == "windows" && entries.get("windows-setup").is_some();
        let item = &entries[if setup { "windows-setup" } else { platform }];
        let latest = item["version"].as_str()?;
        let field = |name: &str| {
            item[name]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        Some(Release {
            version: latest.into(),
            available: version(latest) > version(current)
                && (platform != "windows" || setup || lookup != UpdateLookup::Upgrade),
            notes: field("notes"),
            published: field("publishedAt").map(Value::String),
        })
    }
    async fn load(&self, oss: bool) -> Value {
        self.load_inner(oss, false).await
    }
    async fn load_inner(&self, oss: bool, force: bool) -> Value {
        // Serialize refreshes independently of cached status reads. A forced
        // lookup racing a pending fetch shares its result.
        let (cache, _refresh, force) = if oss {
            match self.refreshing.try_lock() {
                Ok(guard) => (&self.entries, Some(guard), force),
                Err(_) => (&self.entries, Some(self.refreshing.lock().await), false),
            }
        } else {
            (&self.releases, None, false)
        };
        let guard = cache.lock().await;
        let at = Instant::now();
        if !force
            && let Some((t, v)) = &*guard
            && *t > at
        {
            return v.clone();
        }
        let req = if oss {
            let Some(m) = &self.mirror else {
                return json!({});
            };
            self.client.get(m.signed(MANIFEST, 120))
        } else {
            self.client
                .get(API)
                .header("accept", "application/vnd.github+json")
        };
        let held = if oss {
            drop(guard);
            None
        } else {
            Some(guard)
        };
        let got = async {
            let mut r = req.send().await.ok()?;
            if oss && r.status() == 404 {
                return Some(json!({}));
            }
            if !r.status().is_success() {
                return None;
            }
            let mut bytes = Vec::new();
            while let Some(c) = r.chunk().await.ok()? {
                if bytes.len() + c.len() > 8_000_000 {
                    return None;
                }
                bytes.extend_from_slice(&c);
            }
            let raw: Value = serde_json::from_slice(&bytes).ok()?;
            Some(if oss { manifest(&raw) } else { github(&raw) })
        }
        .await;
        let ttl = if got.is_none() {
            60
        } else if oss {
            300
        } else {
            600
        };
        let mut guard = match held {
            Some(g) => g,
            None => cache.lock().await,
        };
        let current = got.unwrap_or_else(|| {
            guard.as_ref().map(|(_, v)| v.clone()).unwrap_or_else(|| {
                if oss {
                    json!({})
                } else {
                    json!({"releasesPage":RELEASES})
                }
            })
        });
        *guard = Some((at + Duration::from_secs(ttl), current.clone()));
        current
    }
    pub(super) async fn serve(&self, req: Request, origin: &str) -> Answer {
        let path = req.uri().path();
        let q = url::form_urlencoded::parse(req.uri().query().unwrap_or_default().as_bytes());
        let field = |k: &str| {
            q.clone()
                .find(|(key, _)| key == k)
                .map(|(_, s)| s.into_owned())
                .unwrap_or_default()
        };
        let platform = field("platform");
        if path.ends_with("/update") && !PLATFORMS.contains(&platform.as_str()) {
            return Err(failure(400, "不支持的平台").into());
        }
        let entries = self.load(true).await;
        let public = |p: &str| {
            if p == "windows" && !entries["windows-setup"].is_null() {
                &entries["windows-setup"]
            } else {
                &entries[p]
            }
        };
        let relay = |p: &str, e: &Value| {
            format!("{origin}/api/client/installer/{p}/{}", strval(&e["file"]))
        };
        let sign = |e: &Value| {
            self.mirror
                .as_ref()
                .map(|m| m.signed(strval(&e["key"]), 3600))
                .ok_or(CoreError::Busy)
        };
        let body = match path {
            "/api/client/downloads" => {
                let mut out = self.load(false).await;
                for p in &PLATFORMS[..4] {
                    let e = public(p);
                    if e.is_null() {
                        continue;
                    }
                    let url = if matches!(*p, "windows" | "mac") {
                        format!("{origin}/api/client/installer/{p}/latest")
                    } else {
                        relay(p, e)
                    };
                    let mut a = json!({"name":e["file"],"url":url});
                    for k in [
                        "size",
                        "version",
                        "tag",
                        "publishedAt",
                        "sha256",
                        "notarized",
                        "testFlightUrl",
                        "appStoreUrl",
                    ] {
                        if let Some(v) = e.get(k) {
                            a[k] = v.clone()
                        }
                    }
                    out[*p] = a;
                }
                out
            }
            "/api/client/update" => {
                let current = field("version").chars().take(40).collect::<String>();
                let e = &entries[if platform == "windows" && field("format") == "nsis" {
                    "windows-setup"
                } else {
                    &platform
                }];
                let available = version(strval(&e["version"])) > version(&current);
                let mut out = json!({"platform":platform,"current":current,"available":available});
                if available {
                    for k in [
                        "version",
                        "file",
                        "size",
                        "sha256",
                        "notes",
                        "tag",
                        "publishedAt",
                    ] {
                        out[k] = e[k].clone()
                    }
                    out["url"] = json!(if matches!(platform.as_str(), "windows" | "mac") {
                        sign(e)?
                    } else {
                        relay(&platform, e)
                    });
                }
                out
            }
            _ => {
                let missing = || failure(404, "安装包不存在");
                let (platform, file) = path
                    .strip_prefix("/api/client/installer/")
                    .and_then(|p| p.split_once('/'))
                    .ok_or_else(missing)?;
                let e = public(platform);
                if e.is_null() {
                    return Err(missing().into());
                }
                if matches!(platform, "windows" | "mac") && file == "latest" {
                    return Ok((
                        StatusCode::FOUND,
                        [
                            (header::LOCATION, sign(e)?),
                            (header::CACHE_CONTROL, "no-store".into()),
                        ],
                    )
                        .into_response());
                }
                let mime = match platform {
                    "android" => "application/vnd.android.package-archive",
                    "ios" => "application/octet-stream",
                    "linux-x64" | "linux-arm64" => "application/gzip",
                    _ => return Err(missing().into()),
                };
                if file != e["file"] || req.method() != "GET" {
                    return Err(missing().into());
                }
                let mirror = self.mirror.as_ref().ok_or_else(missing)?;
                let body = mirror
                    .download(&self.client, strval(&e["key"]))
                    .await
                    .map_err(|_| failure(502, "安装包暂时无法下载"))?;
                let mut r = answer(mime, "no-store", body);
                r.headers_mut().insert(
                    header::CONTENT_LENGTH,
                    e["size"].as_u64().ok_or_else(missing)?.into(),
                );
                r.headers_mut().insert(
                    header::CONTENT_DISPOSITION,
                    HeaderValue::from_str(&format!("attachment; filename=\"{file}\""))
                        .map_err(|_| CoreError::Internal)?,
                );
                return Ok(r);
            }
        };
        let mut r = http::legacy(LegacyResponse { status: 200, body });
        r.extensions_mut()
            .insert(crate::domains::identity::LocalJson);
        Ok(r)
    }
}
fn failure(status: u16, msg: &'static str) -> CoreError {
    CoreError::Legacy {
        status,
        message: msg.into(),
        code: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn device_upgrade_never_takes_portable_windows_build() {
        let mut entries = json!({"windows":{"version":"2.0.0"}});
        let offer = |entries: &Value, mode| {
            Downloads::select_device_release(entries, "windows", "1.0.0", mode).unwrap()
        };
        assert!(offer(&entries, UpdateLookup::Cached).available);
        assert!(offer(&entries, UpdateLookup::Refresh).available);
        assert!(!offer(&entries, UpdateLookup::Upgrade).available);
        entries["windows-setup"] = json!({"version":"1.0.1"});
        let setup = offer(&entries, UpdateLookup::Upgrade);
        assert_eq!(setup.version, "1.0.1");
        assert!(setup.available);
    }
    #[tokio::test]
    async fn download_preference_version_and_mirror_validation() {
        let entry = |name: &str, v: &str| json!({"version":v,"key":format!("nexbot/releases/r1/{name}"),"file":name,"sha256":"a".repeat(64),"size":123});
        let raw = json!({"version":1,"tag":"r1","notes":"release","platforms":{
 "windows":entry("portable.exe","1.0.0"),"windows-setup":entry("setup.exe","2.0.0"),
 "android":entry("mobile.apk","3.0.0"),"ios":entry("../other","1.0.0")}});
        let entries = manifest(&raw);
        assert!(entries["ios"].is_null());
        let d = Downloads::new(Some(
            Mirror::new("oss-example.aliyuncs.com", "sample", "demo", b"fixture").unwrap(),
        ))
        .unwrap();
        let until = Instant::now() + Duration::from_secs(60);
        *d.entries.lock().await = Some((until, entries));
        *d.releases.lock().await = Some((until, github(&json!([]))));
        for (query, expected) in [
            ("platform=windows&version=1.0.0", None),
            (
                "platform=windows&format=nsis&version=1.0.0",
                Some("setup.exe"),
            ),
            ("platform=android&version=0.0.0", Some("mobile.apk")),
            ("platform=windows&version=bad", Some("portable.exe")),
        ] {
            let req = Request::get(format!("/api/client/update?{query}"))
                .body(Body::empty())
                .unwrap();
            let Ok(r) = d.serve(req, "https://example.org").await else {
                panic!("update")
            };
            let v: Value =
                serde_json::from_slice(&axum::body::to_bytes(r.into_body(), 4096).await.unwrap())
                    .unwrap();
            assert_eq!(v["file"].as_str(), expected);
            if expected == Some("mobile.apk") {
                assert_eq!(
                    v["url"],
                    "https://example.org/api/client/installer/android/mobile.apk"
                )
            }
        }
        let req = Request::get("/api/client/downloads")
            .body(Body::empty())
            .unwrap();
        let Ok(r) = d.serve(req, "https://example.org").await else {
            panic!("downloads")
        };
        let v: Value =
            serde_json::from_slice(&axum::body::to_bytes(r.into_body(), 4096).await.unwrap())
                .unwrap();
        assert_eq!(v["windows"]["name"], "setup.exe");
        assert_eq!(
            v["windows"]["url"],
            "https://example.org/api/client/installer/windows/latest"
        );
    }
}
