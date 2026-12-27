//! Only the fields used by google.cloud.speech.v2.StreamingRecognize.
//! Tags correspond to cloud_speech.proto, including the two request oneof arms.
use super::{
    Arc, CoreError, Duration, Event, HANDSHAKE, Input, Instant, Pending, Provider, Result, emit,
    env, mpsc,
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use futures_util::stream;
use hyper_util::rt::TokioIo;
use ring::{
    rand::SystemRandom,
    signature::{RSA_PKCS1_SHA256, RsaKeyPair},
};
use serde_json::{Value, json};
use std::{
    future::Future,
    io,
    path::{Path, PathBuf},
    pin::Pin,
    task::{Context, Poll},
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::TcpStream,
    sync::{Mutex, OnceCell},
};
use tokio_rustls::{
    TlsConnector,
    rustls::{ClientConfig, RootCertStore, pki_types::ServerName},
};
use tonic::{
    client::Grpc,
    codegen::{
        Service,
        http::{Uri, uri::PathAndQuery},
    },
    transport::{Channel, ClientTlsConfig, Endpoint},
};
use url::Url;
use zeroize::Zeroizing;

#[derive(Clone, PartialEq, prost::Message)]
struct Recognize {
    #[prost(string, tag = "3")]
    recognizer: String,
    #[prost(message, optional, tag = "6")]
    streaming_config: Option<StreamingConfig>,
    #[prost(bytes, tag = "5")]
    audio: Vec<u8>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct StreamingConfig {
    #[prost(message, optional, tag = "1")]
    config: Option<Config>,
    #[prost(message, optional, tag = "2")]
    streaming_features: Option<StreamingFeatures>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct StreamingFeatures {
    #[prost(bool, tag = "2")]
    interim_results: bool,
}
#[derive(Clone, PartialEq, prost::Message)]
struct Config {
    #[prost(message, optional, tag = "8")]
    explicit_decoding_config: Option<Decoding>,
    #[prost(string, tag = "9")]
    model: String,
    #[prost(string, repeated, tag = "10")]
    language_codes: Vec<String>,
    #[prost(message, optional, tag = "2")]
    features: Option<Features>,
    #[prost(message, optional, tag = "6")]
    adaptation: Option<Adaptation>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct Decoding {
    #[prost(int32, tag = "1")]
    encoding: i32,
    #[prost(int32, tag = "2")]
    sample_rate_hertz: i32,
    #[prost(int32, tag = "3")]
    audio_channel_count: i32,
}
#[derive(Clone, PartialEq, prost::Message)]
struct Features {
    #[prost(bool, tag = "4")]
    enable_automatic_punctuation: bool,
}
#[derive(Clone, PartialEq, prost::Message)]
struct Adaptation {
    #[prost(message, repeated, tag = "1")]
    phrase_sets: Vec<AdaptationSet>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct AdaptationSet {
    #[prost(message, optional, tag = "2")]
    inline_phrase_set: Option<PhraseSet>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct PhraseSet {
    #[prost(message, repeated, tag = "3")]
    phrases: Vec<Phrase>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct Phrase {
    #[prost(string, tag = "1")]
    value: String,
}
#[derive(Clone, PartialEq, prost::Message)]
struct Response {
    #[prost(message, repeated, tag = "6")]
    results: Vec<Segment>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct Segment {
    #[prost(message, repeated, tag = "1")]
    alternatives: Vec<Alternative>,
    #[prost(bool, tag = "2")]
    is_final: bool,
}
#[derive(Clone, PartialEq, prost::Message)]
struct Alternative {
    #[prost(string, tag = "1")]
    transcript: String,
}

const PACKET: usize = 12 * 1024;
const CUTOFF: Duration = Duration::from_secs(295);
const SPEECH_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
const DEFAULT_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
const MAX_CONNECT_RESPONSE_BYTES: usize = 16 * 1024;
const MAX_TOKEN_RESPONSE_BYTES: usize = 64 * 1024;
const TOKEN_REFRESH_MARGIN: Duration = Duration::from_secs(60);

enum ProxyStream {
    Plain(TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
}

impl AsyncRead for ProxyStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match &mut *self {
            Self::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for ProxyStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match &mut *self {
            Self::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut *self {
            Self::Plain(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut *self {
            Self::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

#[derive(Clone)]
struct HttpConnectProxy {
    proxy: Url,
}

impl Service<Uri> for HttpConnectProxy {
    type Response = TokioIo<ProxyStream>;
    type Error = io::Error;
    type Future =
        Pin<Box<dyn Future<Output = std::result::Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<std::result::Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, dst: Uri) -> Self::Future {
        let proxy = self.proxy.clone();
        Box::pin(async move { open_connect_tunnel(proxy, dst).await })
    }
}

fn proxy_tls_connector() -> io::Result<TlsConnector> {
    let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    #[allow(deprecated)]
    let provider = tokio_rustls::rustls::crypto::ring::default_provider();
    let config = ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|_| io::Error::other("proxy tls configuration failed"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(config)))
}

fn proxy_basic_auth_header(proxy: &Url) -> Option<Zeroizing<String>> {
    if proxy.username().is_empty() && proxy.password().is_none() {
        return None;
    }
    let user = percent_encoding::percent_decode_str(proxy.username()).decode_utf8_lossy();
    let pass = proxy
        .password()
        .map(|p| percent_encoding::percent_decode_str(p).decode_utf8_lossy())
        .unwrap_or_default();
    let raw = Zeroizing::new(format!("{user}:{pass}"));
    Some(Zeroizing::new(STANDARD.encode(raw.as_bytes())))
}

/// Opens an HTTP/1.1 `CONNECT` tunnel through `proxy` to `dst`, reading the
/// response headers one byte at a time so zero tunneled bytes are over-read.
/// Never includes proxy URLs or credentials in returned errors.
async fn open_connect_tunnel(proxy: Url, dst: Uri) -> io::Result<TokioIo<ProxyStream>> {
    let target_host = dst
        .host()
        .filter(|h| !h.is_empty() && !h.chars().any(|c| c.is_control() || c.is_whitespace()))
        .ok_or_else(|| io::Error::other("invalid grpc target host"))?;
    let target_port = dst
        .port_u16()
        .unwrap_or_else(|| if dst.scheme_str() == Some("http") { 80 } else { 443 });
    let authority = format!("{target_host}:{target_port}");

    let proxy_host = proxy
        .host_str()
        .ok_or_else(|| io::Error::other("invalid grpc proxy host"))?
        .trim_matches(['[', ']']);
    let proxy_port = proxy
        .port_or_known_default()
        .ok_or_else(|| io::Error::other("invalid grpc proxy port"))?;

    let tcp = TcpStream::connect((proxy_host, proxy_port))
        .await
        .map_err(|_| io::Error::other("grpc proxy connection failed"))?;
    let _ = tcp.set_nodelay(true);

    let mut stream = if proxy.scheme() == "https" {
        let name = ServerName::try_from(proxy_host.to_owned())
            .map_err(|_| io::Error::other("invalid grpc proxy tls host"))?;
        let tls = proxy_tls_connector()?
            .connect(name, tcp)
            .await
            .map_err(|_| io::Error::other("grpc proxy tls handshake failed"))?;
        ProxyStream::Tls(Box::new(tls))
    } else {
        ProxyStream::Plain(tcp)
    };

    let mut request = Zeroizing::new(format!(
        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: Keep-Alive\r\n"
    ));
    if let Some(encoded) = proxy_basic_auth_header(&proxy) {
        request.push_str("Proxy-Authorization: Basic ");
        request.push_str(encoded.as_str());
        request.push_str("\r\n");
    }
    request.push_str("\r\n");

    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|_| io::Error::other("grpc proxy connect write failed"))?;
    stream
        .flush()
        .await
        .map_err(|_| io::Error::other("grpc proxy connect flush failed"))?;

    let mut response = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    loop {
        let n = stream
            .read(&mut byte)
            .await
            .map_err(|_| io::Error::other("grpc proxy connect read failed"))?;
        if n == 0 {
            return Err(io::Error::other("grpc proxy closed during connect"));
        }
        response.push(byte[0]);
        if response.ends_with(b"\r\n\r\n") {
            break;
        }
        if response.len() >= MAX_CONNECT_RESPONSE_BYTES {
            return Err(io::Error::other("grpc proxy connect response too large"));
        }
    }

    let status_end = response
        .windows(2)
        .position(|w| w == b"\r\n")
        .ok_or_else(|| io::Error::other("malformed grpc proxy response"))?;
    let status_line = std::str::from_utf8(&response[..status_end])
        .map_err(|_| io::Error::other("malformed grpc proxy status"))?;
    let rest = status_line
        .strip_prefix("HTTP/1.1 ")
        .or_else(|| status_line.strip_prefix("HTTP/1.0 "))
        .ok_or_else(|| io::Error::other("unsupported grpc proxy response"))?;
    let code_str = rest.split_ascii_whitespace().next().unwrap_or_default();
    let status: u16 = code_str
        .parse()
        .map_err(|_| io::Error::other("invalid grpc proxy status code"))?;
    if !(200..=299).contains(&status) {
        return Err(io::Error::other("grpc proxy rejected connect"));
    }

    Ok(TokioIo::new(stream))
}

struct CachedToken {
    value: Zeroizing<String>,
    expires_at: Instant,
}

enum CredentialSource {
    ServiceAccount {
        client_email: String,
        key: RsaKeyPair,
        token_uri: Url,
    },
    AuthorizedUser {
        client_id: String,
        client_secret: Zeroizing<String>,
        refresh_token: Zeroizing<String>,
        token_uri: Url,
    },
}

struct ProxiedGoogleAuth {
    source: CredentialSource,
    http: reqwest::Client,
    cache: Mutex<Option<CachedToken>>,
}

enum GoogleAuth {
    Proxied(Box<ProxiedGoogleAuth>),
    Fallback(Arc<dyn gcp_auth::TokenProvider>),
}

fn parse_pkcs8_pem(pem: &str) -> Result<Zeroizing<Vec<u8>>> {
    let mut in_block = false;
    let mut body = Zeroizing::new(String::new());
    for line in pem.lines() {
        let trimmed = line.trim();
        if trimmed == "-----BEGIN PRIVATE KEY-----" {
            in_block = true;
            continue;
        }
        if trimmed == "-----END PRIVATE KEY-----" {
            break;
        }
        if in_block {
            body.push_str(trimmed);
        }
    }
    if body.is_empty() {
        return Err(CoreError::Unauthorized);
    }
    let der = STANDARD
        .decode(body.as_bytes())
        .map_err(|_| CoreError::Unauthorized)?;
    Ok(Zeroizing::new(der))
}

fn parse_token_uri(raw: Option<&str>, allow_http: bool) -> Result<Url> {
    let uri = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_TOKEN_URI);
    let url = Url::parse(uri).map_err(|_| CoreError::Unauthorized)?;
    let scheme_ok = url.scheme() == "https" || (allow_http && url.scheme() == "http");
    if !scheme_ok
        || !url.username().is_empty()
        || url.password().is_some()
        || url.host_str().is_none_or(str::is_empty)
    {
        return Err(CoreError::Unauthorized);
    }
    Ok(url)
}

fn parse_credential_json(raw: &[u8], allow_http_token_uri: bool) -> Result<Option<CredentialSource>> {
    let doc: Value = serde_json::from_slice(raw).map_err(|_| CoreError::Unauthorized)?;
    let kind = doc["type"].as_str().unwrap_or_default();
    match kind {
        "service_account" => {
            let client_email = doc["client_email"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or(CoreError::Unauthorized)?
                .to_owned();
            let private_key = doc["private_key"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or(CoreError::Unauthorized)?;
            let der = parse_pkcs8_pem(private_key)?;
            let key = RsaKeyPair::from_pkcs8(&der).map_err(|_| CoreError::Unauthorized)?;
            let token_uri = parse_token_uri(doc["token_uri"].as_str(), allow_http_token_uri)?;
            Ok(Some(CredentialSource::ServiceAccount {
                client_email,
                key,
                token_uri,
            }))
        }
        "authorized_user" => {
            let client_id = doc["client_id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or(CoreError::Unauthorized)?
                .to_owned();
            let client_secret = Zeroizing::new(
                doc["client_secret"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or(CoreError::Unauthorized)?
                    .to_owned(),
            );
            let refresh_token = Zeroizing::new(
                doc["refresh_token"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or(CoreError::Unauthorized)?
                    .to_owned(),
            );
            let token_uri = parse_token_uri(doc["token_uri"].as_str(), allow_http_token_uri)?;
            Ok(Some(CredentialSource::AuthorizedUser {
                client_id,
                client_secret,
                refresh_token,
                token_uri,
            }))
        }
        _ => Ok(None),
    }
}

fn default_adc_path() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CLOUDSDK_CONFIG").filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(dir).join("application_default_credentials.json"));
    }
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA")
            .filter(|s| !s.is_empty())
            .map(|d| PathBuf::from(d).join("gcloud").join("application_default_credentials.json"))
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .filter(|s| !s.is_empty())
            .map(|h| {
                PathBuf::from(h)
                    .join(".config")
                    .join("gcloud")
                    .join("application_default_credentials.json")
            })
    }
}

impl ProxiedGoogleAuth {
    fn from_file(
        path: &Path,
        proxy: &core_domain::outbound::ProxyConfig,
        allow_http_token_uri: bool,
    ) -> Result<Option<Self>> {
        let raw = Zeroizing::new(std::fs::read(path).map_err(|_| CoreError::Unauthorized)?);
        let Some(source) = parse_credential_json(&raw, allow_http_token_uri)? else {
            return Ok(None);
        };
        let http = proxy
            .client_builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|_| CoreError::Internal)?;
        Ok(Some(Self {
            source,
            http,
            cache: Mutex::default(),
        }))
    }

    async fn token(&self) -> Result<Zeroizing<String>> {
        let mut guard = self.cache.lock().await;
        if let Some(cached) = guard.as_ref()
            && Instant::now() + TOKEN_REFRESH_MARGIN < cached.expires_at
        {
            return Ok(cached.value.clone());
        }
        let fresh = self.fetch_token().await?;
        let token = fresh.value.clone();
        *guard = Some(fresh);
        Ok(token)
    }

    async fn fetch_token(&self) -> Result<CachedToken> {
        let response = match &self.source {
            CredentialSource::ServiceAccount {
                client_email,
                key,
                token_uri,
            } => {
                let now_secs = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|_| CoreError::Internal)?
                    .as_secs();
                let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256","typ":"JWT"}"#);
                let claims = URL_SAFE_NO_PAD.encode(
                    json!({
                        "iss": client_email,
                        "scope": SPEECH_SCOPE,
                        "aud": token_uri.as_str(),
                        "iat": now_secs,
                        "exp": now_secs + 3600,
                    })
                    .to_string(),
                );
                let signing_input = format!("{header}.{claims}");
                let mut sig = vec![0u8; key.public().modulus_len()];
                key.sign(
                    &RSA_PKCS1_SHA256,
                    &SystemRandom::new(),
                    signing_input.as_bytes(),
                    &mut sig,
                )
                .map_err(|_| CoreError::Unauthorized)?;
                let assertion = Zeroizing::new(format!(
                    "{signing_input}.{}",
                    URL_SAFE_NO_PAD.encode(&sig)
                ));
                let body = Zeroizing::new(
                    url::form_urlencoded::Serializer::new(String::new())
                        .append_pair("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer")
                        .append_pair("assertion", assertion.as_str())
                        .finish(),
                );
                self.http
                    .post(token_uri.clone())
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(body.as_str().to_owned())
                    .send()
                    .await
                    .map_err(|_| CoreError::Unauthorized)?
            }
            CredentialSource::AuthorizedUser {
                client_id,
                client_secret,
                refresh_token,
                token_uri,
            } => {
                let body = Zeroizing::new(
                    json!({
                        "client_id": client_id,
                        "client_secret": client_secret.as_str(),
                        "refresh_token": refresh_token.as_str(),
                        "grant_type": "refresh_token",
                    })
                    .to_string(),
                );
                self.http
                    .post(token_uri.clone())
                    .header("content-type", "application/json")
                    .body(body.as_str().to_owned())
                    .send()
                    .await
                    .map_err(|_| CoreError::Unauthorized)?
            }
        };
        if !response.status().is_success() {
            return Err(CoreError::Unauthorized);
        }
        let mut resp = response;
        let mut bytes = Zeroizing::new(Vec::new());
        while let Some(chunk) = resp.chunk().await.map_err(|_| CoreError::Unauthorized)? {
            if bytes.len() + chunk.len() > MAX_TOKEN_RESPONSE_BYTES {
                return Err(CoreError::Unauthorized);
            }
            bytes.extend_from_slice(&chunk);
        }
        let parsed: Value = serde_json::from_slice(&bytes).map_err(|_| CoreError::Unauthorized)?;
        let token = parsed["access_token"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(CoreError::Unauthorized)?;
        let expires_in = parsed["expires_in"].as_u64().unwrap_or(3600).clamp(60, 86400);
        Ok(CachedToken {
            value: Zeroizing::new(token.to_owned()),
            expires_at: Instant::now() + Duration::from_secs(expires_in),
        })
    }
}

impl GoogleAuth {
    async fn resolve() -> Result<Self> {
        let proxy = core_domain::outbound::ProxyConfig::from_env();
        if let Some(path) = env("GOOGLE_APPLICATION_CREDENTIALS") {
            if let Some(proxied) = ProxiedGoogleAuth::from_file(Path::new(&path), &proxy, false)? {
                return Ok(Self::Proxied(Box::new(proxied)));
            }
            // Non-SA/authorized_user ADC file: fall back to gcp_auth.
        } else if let Some(path) = default_adc_path().filter(|p| p.is_file())
            && let Ok(Some(proxied)) = ProxiedGoogleAuth::from_file(&path, &proxy, false)
        {
            return Ok(Self::Proxied(Box::new(proxied)));
        }
        let fallback = gcp_auth::provider()
            .await
            .map_err(|_| CoreError::Unauthorized)?;
        Ok(Self::Fallback(fallback))
    }

    async fn token(&self) -> Result<Zeroizing<String>> {
        match self {
            Self::Proxied(p) => p.token().await,
            Self::Fallback(provider) => {
                let tok = provider
                    .token(&[SPEECH_SCOPE])
                    .await
                    .map_err(|_| CoreError::Unauthorized)?;
                Ok(Zeroizing::new(tok.as_str().to_owned()))
            }
        }
    }
}

pub struct Google {
    host: String,
    endpoint: Endpoint,
    initial: Recognize,
    channel: Mutex<Option<Arc<Channel>>>,
    auth: OnceCell<GoogleAuth>,
}
fn config(
    project: &str,
    location: &str,
    model: String,
    language: String,
    hotwords: Vec<String>,
) -> Recognize {
    let adaptation = (!hotwords.is_empty()).then(|| Adaptation {
        phrase_sets: vec![AdaptationSet {
            inline_phrase_set: Some(PhraseSet {
                phrases: hotwords.into_iter().map(|value| Phrase { value }).collect(),
            }),
        }],
    });
    Recognize {
        recognizer: format!("projects/{project}/locations/{location}/recognizers/_"),
        streaming_config: Some(StreamingConfig {
            config: Some(Config {
                explicit_decoding_config: Some(Decoding {
                    encoding: 1,
                    sample_rate_hertz: 16000,
                    audio_channel_count: 1,
                }),
                model,
                language_codes: vec![language],
                features: Some(Features {
                    enable_automatic_punctuation: true,
                }),
                adaptation,
            }),
            streaming_features: Some(StreamingFeatures {
                interim_results: true,
            }),
        }),
        audio: vec![],
    }
}
impl Google {
    pub(super) fn from_environment(hotwords: Vec<String>) -> Option<Self> {
        let project =
            env("NEXBOT_GOOGLE_STT_PROJECT_ID").or_else(|| env("GOOGLE_CLOUD_PROJECT"))?;
        let location = env("NEXBOT_GOOGLE_STT_LOCATION").unwrap_or_else(|| "us".into());
        if !project.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !project
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".:-".contains(&b))
            || !location.starts_with(|c: char| c.is_ascii_lowercase())
            || !location
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return None;
        }
        let host = if location == "global" {
            "speech.googleapis.com".into()
        } else {
            format!("{location}-speech.googleapis.com")
        };
        let endpoint = Endpoint::from_shared(format!("https://{host}"))
            .ok()?
            .tls_config(
                ClientTlsConfig::new()
                    .with_webpki_roots()
                    .domain_name(host.clone()),
            )
            .ok()?
            .connect_timeout(HANDSHAKE)
            .http2_keep_alive_interval(Duration::from_secs(60))
            .keep_alive_while_idle(true);
        let model = env("NEXBOT_GOOGLE_STT_MODEL").unwrap_or_else(|| "chirp_3".into());
        let language = env("NEXBOT_GOOGLE_STT_LANGUAGE").unwrap_or_else(|| "cmn-Hans-CN".into());
        Some(Self {
            host,
            endpoint,
            initial: config(&project, &location, model, language, hotwords),
            channel: Mutex::default(),
            auth: OnceCell::new(),
        })
    }
    async fn connection(&self) -> Result<Arc<Channel>> {
        let mut slot = self.channel.lock().await;
        if let Some(shared) = slot.as_ref() {
            return Ok(shared.clone());
        }
        let connected = if let Some(proxy) =
            core_domain::outbound::grpc_proxy_from_env(&self.host, 443)
        {
            self.endpoint
                .connect_with_connector(HttpConnectProxy { proxy })
                .await
        } else {
            self.endpoint.connect().await
        }
        .map_err(|_| CoreError::Busy)?;
        let channel = Arc::new(connected);
        *slot = Some(channel.clone());
        Ok(channel)
    }
    async fn run(&self, rx: mpsc::Receiver<Input>, events: mpsc::Sender<Event>) -> Result<()> {
        let auth = self.auth.get_or_try_init(GoogleAuth::resolve).await?;
        let token = auth.token().await?;
        let channel = self.connection().await?;
        let result = self
            .stream((*channel).clone(), rx, events, token.as_str())
            .await;
        if result.is_err() {
            let mut slot = self.channel.lock().await;
            if slot.as_ref().is_some_and(|c| Arc::ptr_eq(c, &channel)) {
                *slot = None
            }
        }
        result
    }
    async fn stream(
        &self,
        channel: Channel,
        rx: mpsc::Receiver<Input>,
        events: mpsc::Sender<Event>,
        token: &str,
    ) -> Result<()> {
        let mut client = Grpc::new(channel).max_decoding_message_size(1024 * 1024);
        client.ready().await.map_err(|_| CoreError::Busy)?;
        let mut request = tonic::Request::new(packets(self.initial.clone(), rx, events.clone()));
        let mut auth = tonic::metadata::MetadataValue::try_from(format!("Bearer {token}"))
            .map_err(|_| CoreError::Invalid)?;
        auth.set_sensitive(true);
        request.metadata_mut().insert("authorization", auth);
        let recognizer = format!(
            "recognizer={}",
            self.initial
                .recognizer
                .replace('/', "%2F")
                .replace(':', "%3A")
        );
        request.metadata_mut().insert(
            "x-goog-request-params",
            recognizer.parse().map_err(|_| CoreError::Invalid)?,
        );
        let codec = tonic_prost::ProstCodec::<Recognize, Response>::default();
        let path = PathAndQuery::from_static("/google.cloud.speech.v2.Speech/StreamingRecognize");
        let mut responses = client
            .streaming(request, path, codec)
            .await
            .map_err(|_| CoreError::Busy)?
            .into_inner();
        let mut committed = String::new();
        while let Some(response) = responses.message().await.map_err(|_| CoreError::Busy)? {
            if let Some(text) = merge(&mut committed, response) {
                emit(&events, Event::Transcript { text, last: false }).await?
            }
        }
        // A successful end of tonic's message stream has checked grpc-status.
        emit(
            &events,
            Event::Transcript {
                text: committed,
                last: true,
            },
        )
        .await
    }
}
fn packets(
    initial: Recognize,
    rx: mpsc::Receiver<Input>,
    events: mpsc::Sender<Event>,
) -> impl futures_util::Stream<Item = Recognize> + Send + 'static {
    let mut first = Some((initial, events));
    let deadline = Instant::now() + CUTOFF;
    stream::unfold((rx, Vec::new()), move |(mut rx, mut pending)| {
        let init = first.take();
        async move {
            if let Some((initial, events)) = init {
                events.send(Event::Ready).await.ok()?;
                return Some((initial, (rx, pending)));
            }
            if pending.is_empty() {
                match tokio::time::timeout_at(deadline, rx.recv()).await.ok()?? {
                    Input::Audio(pcm, _permit) => pending = pcm,
                    Input::Finish => return None,
                }
            }
            let n = pending.len().min(PACKET);
            let audio = pending.drain(..n).collect();
            Some((
                Recognize {
                    audio,
                    ..Default::default()
                },
                (rx, pending),
            ))
        }
    })
}
fn merge(committed: &mut String, response: Response) -> Option<String> {
    let mut interim = String::new();
    let mut text = false;
    for segment in response.results {
        if let Some(choice) = segment
            .alternatives
            .first()
            .filter(|a| !a.transcript.is_empty())
        {
            text = true;
            if segment.is_final {
                committed.push_str(&choice.transcript)
            } else {
                interim.push_str(&choice.transcript)
            }
        }
    }
    text.then(|| format!("{committed}{interim}"))
}
impl Provider for Google {
    fn half_close_after(&self) -> Option<Duration> {
        Some(CUTOFF)
    }
    fn recognize<'a>(
        &'a self,
        rx: mpsc::Receiver<Input>,
        events: mpsc::Sender<Event>,
    ) -> Pending<'a, ()> {
        Box::pin(self.run(rx, events))
    }
    fn warmup(&self) -> Pending<'_, ()> {
        Box::pin(async move { self.connection().await.map(|_| ()) })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn config_first_then_audio_and_clean_half_close() {
        let initial = config(
            "test",
            "us",
            "chirp_3".into(),
            "cmn-Hans-CN".into(),
            vec!["NexBot".into()],
        );
        let (tx, rx) = mpsc::channel(3);
        let (events, mut outputs) = mpsc::channel(4);
        let mut requests = Box::pin(packets(initial.clone(), rx, events));
        assert_eq!(requests.next().await, Some(initial));
        assert_eq!(outputs.recv().await, Some(Event::Ready));
        let capacity = Arc::new(tokio::sync::Semaphore::new(128000));
        tx.send(core_domain::domains::dictation::queued(vec![1; PACKET + 2], &capacity).unwrap())
            .await
            .unwrap();
        tx.send(Input::Finish).await.unwrap();
        for n in [PACKET, 2] {
            let frame = requests.next().await.unwrap();
            assert!(frame.recognizer.is_empty() && frame.streaming_config.is_none());
            assert_eq!(frame.audio.len(), n)
        }
        assert!(requests.next().await.is_none());
        let segment = |s: &str, is_final| Segment {
            alternatives: vec![Alternative {
                transcript: s.into(),
            }],
            is_final,
        };
        let mut committed = String::new();
        let line = merge(
            &mut committed,
            Response {
                results: vec![segment("听", true), segment("写中", false)],
            },
        );
        assert_eq!(line.as_deref(), Some("听写中"));
        let line = merge(
            &mut committed,
            Response {
                results: vec![segment("写。 ", true), segment("A", false)],
            },
        );
        assert_eq!(line.as_deref(), Some("听写。 A"));
        assert_eq!(committed, "听写。 ");
    }

    #[tokio::test]
    async fn grpc_connect_tunnel_sends_connect_with_auth_without_overread_and_hides_secrets() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            // 1. Accepted CONNECT with immediately coalesced tunneled payload.
            let (mut s1, _) = listener.accept().await.unwrap();
            let mut req = Vec::new();
            let mut b = [0u8; 1];
            while !req.ends_with(b"\r\n\r\n") {
                assert_eq!(s1.read(&mut b).await.unwrap(), 1);
                req.push(b[0]);
            }
            let text = String::from_utf8(req).unwrap();
            assert!(text.starts_with("CONNECT us-speech.googleapis.com:443 HTTP/1.1\r\n"));
            assert!(text.contains("Host: us-speech.googleapis.com:443\r\n"));
            let expected_auth = format!(
                "Proxy-Authorization: Basic {}\r\n",
                STANDARD.encode("proxy-user:proxy-secret-val")
            );
            assert!(text.contains(&expected_auth), "missing auth header: {text}");
            s1.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\nTUNNELED-HELLO")
                .await
                .unwrap();
            let mut reply = [0u8; 4];
            s1.read_exact(&mut reply).await.unwrap();
            assert_eq!(&reply, b"PING");

            // 2. Rejected CONNECT (407).
            let (mut s2, _) = listener.accept().await.unwrap();
            let mut req2 = Vec::new();
            while !req2.ends_with(b"\r\n\r\n") {
                assert_eq!(s2.read(&mut b).await.unwrap(), 1);
                req2.push(b[0]);
            }
            s2.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n")
                .await
                .unwrap();
        });

        let proxy_url = Url::parse(&format!(
            "http://proxy-user:proxy-secret-val@{addr}"
        ))
        .unwrap();
        let dst: Uri = "https://us-speech.googleapis.com:443".parse().unwrap();
        let io = open_connect_tunnel(proxy_url.clone(), dst.clone())
            .await
            .unwrap();
        let mut inner = io.into_inner();
        let mut greeting = [0u8; 14];
        inner.read_exact(&mut greeting).await.unwrap();
        assert_eq!(&greeting, b"TUNNELED-HELLO");
        inner.write_all(b"PING").await.unwrap();
        drop(inner);

        let err = open_connect_tunnel(proxy_url, dst)
            .await
            .err()
            .expect("407 must fail");
        assert!(!err.to_string().contains("proxy-secret-val"));
        assert!(!err.to_string().contains("proxy-user"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn tonic_endpoint_connects_h2_over_http_connect_proxy() {
        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();
        let h2_seen = Arc::new(AtomicUsize::new(0));
        let seen = h2_seen.clone();
        let proxy_task = tokio::spawn(async move {
            let (mut client, _) = proxy_listener.accept().await.unwrap();
            let mut header = Vec::new();
            let mut b = [0u8; 1];
            while !header.ends_with(b"\r\n\r\n") {
                assert_eq!(client.read(&mut b).await.unwrap(), 1);
                header.push(b[0]);
            }
            let text = String::from_utf8(header).unwrap();
            assert!(
                text.starts_with("CONNECT speech-fixture.example.test:443 HTTP/1.1\r\n"),
                "unexpected connect line: {text}"
            );
            client
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
            // Verify tonic starts HTTP/2 client preface on the tunneled stream.
            let mut preface = [0u8; 24];
            client.read_exact(&mut preface).await.unwrap();
            assert_eq!(&preface, b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
            // Send empty server HTTP/2 SETTINGS frame so handshake completes cleanly.
            client
                .write_all(&[0, 0, 0, 4, 0, 0, 0, 0, 0])
                .await
                .unwrap();
            seen.fetch_add(1, Ordering::SeqCst);
            // Keep socket open briefly while tonic confirms readiness.
            let mut scratch = [0u8; 64];
            let _ = tokio::time::timeout(Duration::from_millis(200), client.read(&mut scratch))
                .await;
        });

        let endpoint = Endpoint::from_shared("http://speech-fixture.example.test:443")
            .unwrap()
            .connect_timeout(Duration::from_secs(5));
        let proxy = Url::parse(&format!("http://{proxy_addr}")).unwrap();
        let channel = endpoint
            .connect_with_connector(HttpConnectProxy { proxy })
            .await
            .unwrap();
        let mut grpc = Grpc::new(channel);
        grpc.ready().await.unwrap();
        proxy_task.await.unwrap();
        assert_eq!(h2_seen.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn google_credential_token_fetch_routes_through_outbound_proxy_and_caches() {
        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let seen = hits.clone();
        let proxy_task = tokio::spawn(async move {
            let (mut stream, _) = proxy_listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(
                req.starts_with("POST http://oauth-fixture.example.test/token HTTP/1.1"),
                "token exchange must route via proxy: {req}"
            );
            assert!(req.contains("\"grant_type\":\"refresh_token\""));
            assert!(req.contains("\"refresh_token\":\"synthetic-refresh\""));
            seen.fetch_add(1, Ordering::SeqCst);
            let body = r#"{"access_token":"synthetic-access-token","expires_in":3600}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).await.unwrap();
        });

        let adc = std::env::temp_dir().join(format!("nex-adc-{}.json", uuid::Uuid::new_v4()));
        std::fs::write(
            &adc,
            json!({
                "type": "authorized_user",
                "client_id": "synthetic-client",
                "client_secret": "synthetic-secret",
                "refresh_token": "synthetic-refresh",
                "token_uri": "http://oauth-fixture.example.test/token",
            })
            .to_string(),
        )
        .unwrap();

        let proxy_cfg = core_domain::outbound::ProxyConfig::from_parts(
            Some(&format!("http://{proxy_addr}")),
            Some(&format!("http://{proxy_addr}")),
            None,
        );
        // Non-HTTPS token URI must be rejected in production mode (allow_http=false).
        assert!(ProxiedGoogleAuth::from_file(&adc, &proxy_cfg, false).is_err());

        let auth = ProxiedGoogleAuth::from_file(&adc, &proxy_cfg, true)
            .unwrap()
            .unwrap();
        let first = auth.token().await.unwrap();
        assert_eq!(first.as_str(), "synthetic-access-token");
        // Second call hits cache without another proxy request.
        let second = auth.token().await.unwrap();
        assert_eq!(second.as_str(), "synthetic-access-token");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Malformed service_account PEM is rejected cleanly.
        assert!(
            parse_credential_json(
                br#"{"type":"service_account","client_email":"sa@example.test","private_key":"not-a-pem"}"#,
                false
            )
            .is_err()
        );

        let _ = std::fs::remove_file(&adc);
        proxy_task.await.unwrap();
    }
}
