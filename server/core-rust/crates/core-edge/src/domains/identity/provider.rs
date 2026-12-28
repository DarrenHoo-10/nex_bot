//! First-party user center. No redirects, browser-supplied origins, raw
//! diagnostics, credentials or provider error bodies are exposed.
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use core_wire::domains::identity::Choice;
use reqwest::{
    Client,
    header::{HeaderMap, SET_COOKIE},
};
use ring::hmac;
use std::{
    net::IpAddr,
    time::{Duration, SystemTime},
};
use url::Url;
pub const ISSUER: &str = "https://user.nexorai.com.cn";
pub const EMAIL_CONTINUE: &str = "/v1/nexbot/email/continue";
pub const CODE: &str = "/v1/nexbot/register/code";
pub const REGISTER: &str = core_store::domains::identity::SIGNUP_REGISTER_KIND;
pub const SMS: &str = "/v1/nexbot/sms/code";
pub const SMS_LOGIN: &str = "/v1/nexbot/login/sms";
pub const APPLE: &str = "/v1/nexbot/login/apple";
pub const CHOICE: &str = "/v1/nexbot/login/choice";
pub const EXCHANGE: &str = "/v1/nexbot/token";
pub const DELETE: &str = "/v1/nexbot/account/delete";
pub const PASSWORD: &str = "/v1/nexbot/login";
const OFFERS: &str = "/v1/nexbot/providers";
const ACCOUNT: &str = "/v1/nexbot/account/";
pub fn word(s: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
pub(super) fn scoped(s: &str) -> bool {
    s.strip_prefix("nexbot_").is_some_and(|x| {
        x.len() == 64
            && x.bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    })
}
pub(super) fn registration_uncertain() -> CoreError {
    error(502, "未收到注册确认，账号可能已注册，请直接尝试登录")
}
fn bad() -> CoreError {
    error(502, "用户中心返回了无效的身份结果")
}
pub(super) fn unreachable() -> CoreError {
    error(503, "用户中心暂时无法连接，请稍后重试")
}
fn failure(path: &str, s: u16, code: &str) -> CoreError {
    let unavailable = error(503, "用户中心暂时不可用，请稍后重试");
    if matches!(path, "/v1/nexbot/session" | "/v1/session") && s != 401 {
        return unavailable;
    }
    if path == EMAIL_CONTINUE {
        return match s {
            400 => error(400, "请输入有效的邮箱地址"),
            429 => error(429, "验证码发送太频繁，请稍后再试"),
            404 => CoreError::Identity {
                status: 503,
                message: "邮箱注册暂未开放".into(),
                code: Some("email_continue_unavailable"),
            },
            403 if matches!(
                code,
                "client_attestation_required" | "invalid_invite" | "invite_required"
            ) =>
            {
                CoreError::Identity {
                    status: 503,
                    message: "邮箱注册暂未开放".into(),
                    code: Some("email_continue_unavailable"),
                }
            }
            409 if code == "invite_required" => CoreError::Identity {
                status: 503,
                message: "邮箱注册暂未开放".into(),
                code: Some("email_continue_unavailable"),
            },
            503 if code == "registration_unavailable" => CoreError::Identity {
                status: 503,
                message: "邮箱注册暂未开放".into(),
                code: Some("email_continue_unavailable"),
            },
            503 if code == "email_unavailable" => error(503, "邮件暂时无法发送，请稍后重试"),
            503 => unavailable,
            _ => error(502, "用户中心服务异常，请稍后重试"),
        };
    }
    if matches!(path, CODE | REGISTER) {
        if matches!(
            code,
            "invalid_invite" | "invite_required" | "registration_unavailable"
        ) {
            return error(503, "邮箱注册暂未开放");
        }
        return match s {
            409 => error(409, "该邮箱已注册，请直接登录"),
            400 => error(
                400,
                if path == CODE {
                    "请输入有效的邮箱地址"
                } else {
                    "请检查填写的注册信息，密码至少 8 个字符"
                },
            ),
            401 if path == REGISTER => error(401, "邮箱验证码错误或已过期"),
            429 => error(
                429,
                if path == CODE {
                    "验证码发送太频繁，请稍后再试"
                } else {
                    "注册尝试过多，请稍后重试"
                },
            ),
            503 if code == "email_unavailable" => error(503, "邮件暂时无法发送，请稍后重试"),
            403 | 404 => error(503, "邮箱注册暂未开放"),
            503 => unavailable,
            _ => error(502, "用户中心服务异常，请稍后重试"),
        };
    }
    if matches!(path, SMS | SMS_LOGIN) {
        return match s {
            400 => error(
                400,
                if code == "unsupported_phone_region" {
                    "目前仅支持中国大陆手机号"
                } else {
                    "请输入有效的手机号"
                },
            ),
            401 => error(401, "验证码错误或已过期"),
            429 => error(
                429,
                if path == SMS {
                    "验证码发送太频繁，请稍后再试"
                } else {
                    "尝试次数过多，请稍后重试"
                },
            ),
            503 if code == "sms_unavailable" => error(503, "短信暂时无法发送，请稍后重试"),
            _ if s == 403 || s == 404 || code == "phone_login_unavailable" => {
                error(503, "手机号登录暂未开放")
            }
            _ => unavailable,
        };
    }
    if matches!(path, EXCHANGE | APPLE) {
        return match s {
            400 | 401 if path == APPLE => error(401, "Apple 登录失败，请重试"),
            400 | 401 => expired(),
            409 if path == APPLE => error(409, "该邮箱已注册，请先用原来的方式登录"),
            429 => error(429, "尝试次数过多，请稍后重试"),
            403 | 404 if path == EXCHANGE => error(503, "该登录方式暂未开放"),
            _ if path == APPLE && (s == 403 || s == 404 || code == "apple_login_unavailable") => {
                error(503, "Apple 登录暂未开放")
            }
            _ => unavailable,
        };
    }
    if path == DELETE {
        return match s {
            400 => error(400, "注销请求无效"),
            403 if code == "admin_cannot_delete" => error(403, "管理员账号不能注销"),
            401 => expired(),
            429 => error(429, "请求过于频繁，请稍后重试"),
            403 | 404 => error(503, "暂时无法注销账号，请稍后重试"),
            _ => unavailable,
        };
    }
    if path == CHOICE || path.starts_with(ACCOUNT) {
        if s == 410 || code == "invalid_grant" {
            return error(
                410,
                if code == "authorization_cancelled" {
                    "已取消授权"
                } else {
                    "验证已过期，请重试"
                },
            );
        }
        match s {
            409 => {
                return error(
                    409,
                    if code == "email_in_use" {
                        "该邮箱已关联其他账号"
                    } else {
                        "该登录方式已绑定，不能重复绑定或合并账号"
                    },
                );
            }
            401 if path == CHOICE => return error(400, "原邮箱或密码不正确"),
            400 | 401 => {
                return match code {
                    "wrong_password" => error(400, "当前账号密码不正确"),
                    "wrong_code" => error(400, "验证码错误或已过期"),
                    _ if s == 401 => expired(),
                    "unsupported_phone_region" => error(400, "目前仅支持中国大陆手机号"),
                    _ => error(400, "请检查填写的信息"),
                };
            }
            403 | 404 if path == CHOICE => {
                return error(503, "当前暂不支持完成账号注册或绑定，请稍后重试");
            }
            403 if code == "client_attestation_required" => {
                return error(503, "服务认证配置异常，请稍后重试");
            }
            403 | 404 => return error(503, "账号绑定暂未开放"),
            _ => {}
        }
    }
    match s {
        404 if path == PASSWORD => error(404, "用户中心尚未支持 NexBot 独立登录"),
        401 | 403 => error(401, "邮箱或密码不正确，或登录已失效"),
        429 => error(429, "登录尝试过多，请稍后重试"),
        _ => unavailable,
    }
}
fn field(v: &Value, max: usize) -> Result<String> {
    v.as_str()
        .filter(|s| {
            !s.trim().is_empty()
                && s.encode_utf16().count() <= max
                && !s.contains(['\r', '\n', '\0'])
        })
        .map(str::to_owned)
        .ok_or_else(bad)
}
fn cookie(headers: &HeaderMap, new: bool) -> Result<(String, i64)> {
    let prefix = if new {
        "nexbot_session="
    } else {
        "user_session="
    };
    let mut found = None;
    for s in headers
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .filter_map(|s| s.strip_prefix(prefix))
    {
        let mut parts = s.split(';');
        let value = parts.next().unwrap_or_default();
        if scoped(value) != new || !word(value, 20, 256) {
            continue;
        }
        let mut http = false;
        let mut age = None;
        let mut date = None;
        for part in parts.map(str::trim) {
            if part.eq_ignore_ascii_case("httponly") {
                http = true
            }
            if let Some((name, s)) = part.split_once('=') {
                if name.eq_ignore_ascii_case("max-age") {
                    age = s
                        .parse::<i64>()
                        .ok()
                        .and_then(|x| x.checked_mul(1000))
                        .and_then(|x| now().checked_add(x))
                }
                if name.eq_ignore_ascii_case("expires") {
                    date = httpdate::parse_http_date(s)
                        .ok()
                        .and_then(|d| d.duration_since(SystemTime::UNIX_EPOCH).ok())
                        .map(|d| d.as_millis() as i64)
                }
            }
        }
        if http
            && let Some(exp) = age
                .or(date)
                .filter(|t| *t > now() && *t <= 9_007_199_254_740_991)
        {
            if found.is_some() {
                return Err(bad());
            }
            found = Some((value.to_owned(), exp))
        }
    }
    found.ok_or(error(502, "用户中心没有返回有效的登录会话"))
}
pub struct User {
    pub subject: String,
    pub display: String,
    pub email: Option<String>,
    pub is_internal: bool,
}
fn user(v: &Value) -> Result<User> {
    let u = &v["user"];
    Ok(User {
        subject: field(&u["userId"], 200)?,
        display: field(&u["displayName"], 160)?,
        email: u["email"]
            .as_str()
            .filter(|s| email(s))
            .map(|s| s.trim().into()),
        is_internal: u["isInternal"] == true,
    })
}
struct Attestation {
    ip: String,
    timestamp: String,
    signature: String,
    body: Option<(String, String)>,
}

fn client_attestation(
    key: &hmac::Key,
    method: &str,
    route: &str,
    ip: IpAddr,
    at_ms: i64,
) -> Attestation {
    let ip = ip.to_canonical().to_string();
    let timestamp = at_ms.div_euclid(1000).to_string();
    let msg = format!("nexbot-client-v1\n{method}\n{route}\n{ip}\n{timestamp}");
    let signature = URL_SAFE_NO_PAD.encode(hmac::sign(key, msg.as_bytes()));
    Attestation {
        ip,
        timestamp,
        signature,
        body: None,
    }
}

fn client_body_attestation(
    key: &hmac::Key,
    method: &str,
    route: &str,
    ip: IpAddr,
    body: &[u8],
    at_ms: i64,
    nonce: &str,
) -> Attestation {
    let mut base = client_attestation(key, method, route, ip, at_ms);
    let body_hash = hex(&sha(body));
    let body_msg = format!(
        "nexbot-body-v1\n{method}\n{route}\n{}\n{}\n{nonce}\n{body_hash}",
        base.ip, base.timestamp
    );
    let body_signature = URL_SAFE_NO_PAD.encode(hmac::sign(key, body_msg.as_bytes()));
    base.body = Some((nonce.to_owned(), body_signature));
    base
}

fn resend_after(v: &Value) -> i64 {
    match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| {
                n.as_f64()
                    .filter(|f| f.is_finite() && f.fract() == 0.0 && (1.0..=600.0).contains(f))
                    .map(|f| f as i64)
            })
            .filter(|n| (1..=600).contains(n))
            .unwrap_or(60),
        _ => 60,
    }
}

pub enum Verified {
    Session(Upstream),
    Choice(Choice),
}
/// Parses `NEX_CORE_USER_SERVICE_SECRET` matching legacy `service.ts`:
/// unset/blank returns `Ok(None)`; otherwise requires at least 32 bytes
/// (64+ even ASCII hex chars). Never echoes the secret in errors or logs.
pub fn parse_user_service_secret(raw: Option<&str>) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if raw.len() < 64 || !raw.len().is_multiple_of(2) || !raw.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(error(
            500,
            "NEX_CORE_USER_SERVICE_SECRET 必须是至少 32 字节的十六进制密钥",
        ));
    }
    let mut out = zeroize::Zeroizing::new(Vec::with_capacity(raw.len() / 2));
    for pair in raw.as_bytes().as_chunks::<2>().0 {
        let s = std::str::from_utf8(pair).map_err(|_| CoreError::Invalid)?;
        let byte = u8::from_str_radix(s, 16).map_err(|_| CoreError::Invalid)?;
        out.push(byte);
    }
    Ok(Some(out))
}

pub fn user_service_secret_from_env() -> Result<Option<zeroize::Zeroizing<Vec<u8>>>> {
    let raw = std::env::var("NEX_CORE_USER_SERVICE_SECRET")
        .ok()
        .map(zeroize::Zeroizing::new);
    parse_user_service_secret(raw.as_deref().map(String::as_str)).inspect_err(|_| {
        eprintln!("D02 invalid NEX_CORE_USER_SERVICE_SECRET: expected at least 32-byte hex");
    })
}

pub struct ProviderClient {
    pub(super) base: String,
    client: Client,
    secret: Option<hmac::Key>,
    offers: tokio::sync::Mutex<(i64, Value)>,
}
impl ProviderClient {
    pub fn new(secret: Option<&[u8]>) -> Result<Self> {
        Self::with_client(
            ISSUER.into(),
            core_domain::outbound::client_builder()
                .timeout(Duration::from_secs(5))
                .build()
                .map_err(|_| CoreError::Internal)?,
            secret,
        )
    }
    fn with_client(base: String, client: Client, secret: Option<&[u8]>) -> Result<Self> {
        Ok(Self {
            base,
            client,
            secret: secret
                .filter(|s| !s.is_empty())
                .map(|s| hmac::Key::new(hmac::HMAC_SHA256, s)),
            offers: tokio::sync::Mutex::new((0, json!({}))),
        })
    }
    pub fn from_env() -> Result<Self> {
        let secret = user_service_secret_from_env()?;
        Self::new(secret.as_deref().map(Vec::as_slice))
    }
    /// Only tests and the explicit isolated deployment can substitute a local issuer.
    #[cfg(any(test, feature = "site"))]
    pub(crate) fn loopback(addr: std::net::SocketAddr, secret: Option<&[u8]>) -> Result<Self> {
        if !addr.ip().is_loopback() || addr.port() == 0 {
            return Err(CoreError::Invalid);
        }
        Self::with_client(
            format!("http://{addr}"),
            core_domain::outbound::direct_client_builder()
                .timeout(Duration::from_secs(5))
                .build()
                .map_err(|_| CoreError::Internal)?,
            secret,
        )
    }
    pub fn attested(&self) -> bool {
        self.secret.is_some()
    }
    async fn request(
        &self,
        path: &str,
        data: Option<&Value>,
        s: Option<&Upstream>,
        ip: Option<IpAddr>,
    ) -> Result<(u16, HeaderMap, Value)> {
        self.request_classified(path, data, s, ip, &mut false).await
    }
    pub(super) async fn delete(&self, s: &Upstream, ip: Option<IpAddr>) -> (Result<Value>, bool) {
        let mut rejected = false;
        let result = match self
            .request_classified(DELETE, Some(&json!({})), Some(s), ip, &mut rejected)
            .await
        {
            Ok((202, _, _)) => Ok(json!({"status":"deleting"})),
            Ok(_) => Err(error(502, "用户中心未确认注销结果")),
            Err(e) => Err(e),
        };
        (result, rejected)
    }
    async fn request_classified(
        &self,
        path: &str,
        data: Option<&Value>,
        s: Option<&Upstream>,
        ip: Option<IpAddr>,
        rejected: &mut bool,
    ) -> Result<(u16, HeaderMap, Value)> {
        let url = format!("{}{path}", self.base);
        let mut r = if let Some(data) = data {
            let body = serde_json::to_vec(data).map_err(|_| {
                *rejected = true;
                CoreError::Invalid
            })?;
            let mut r = self
                .client
                .post(url)
                .header("origin", &self.base)
                .header("content-type", "application/json");
            if let (Some(key), Some(ip)) = (&self.secret, ip) {
                let att = if path == EMAIL_CONTINUE {
                    let nonce = hex(&random::<16>().inspect_err(|_| *rejected = true)?);
                    client_body_attestation(key, "POST", path, ip, &body, now(), &nonce)
                } else {
                    client_attestation(key, "POST", path, ip, now())
                };
                r = r
                    .header("X-NexBot-Client-IP", att.ip)
                    .header("X-NexBot-Client-Timestamp", att.timestamp)
                    .header("X-NexBot-Client-Signature", att.signature);
                if let Some((nonce, body_sig)) = att.body {
                    r = r
                        .header("X-NexBot-Client-Nonce", nonce)
                        .header("X-NexBot-Client-Body-Signature", body_sig);
                }
            }
            r.body(body)
        } else {
            self.client.get(url)
        };
        if let Some(s) = s {
            let name = if scoped(&s.cookie) {
                "nexbot_session"
            } else {
                "user_session"
            };
            if !word(&s.cookie, 20, 256) {
                return Err(bad());
            }
            r = r
                .header("cookie", format!("{name}={}", s.cookie))
                .header("X-CSRF-Token", &s.csrf);
        }
        let mut res = r
            .header("accept", "application/json")
            .send()
            .await
            .map_err(|e| {
                // Builder/connection failures precede transmission. A read
                // timeout or broken response is deliberately inconclusive.
                *rejected = e.is_builder() || e.is_connect();
                if *rejected
                    && matches!(
                        path,
                        SMS | SMS_LOGIN
                            | CHOICE
                            | EXCHANGE
                            | PASSWORD
                            | APPLE
                            | EMAIL_CONTINUE
                            | REGISTER
                            | CODE
                            | "/v1/login"
                            | "/v1/nexbot/account/link/start"
                            | "/v1/nexbot/account/link/confirm"
                    )
                {
                    return CoreError::Identity {
                        status: 503,
                        message: "用户中心暂时无法连接，请稍后重试".into(),
                        code: Some("not_dispatched"),
                    };
                }
                if path == REGISTER {
                    registration_uncertain()
                } else {
                    unreachable()
                }
            })?;
        let status = res.status().as_u16();
        let ok = res.status().is_success();
        *rejected = matches!(status, 400 | 401 | 403 | 404 | 429);
        if ok && path.ends_with("/logout") {
            return Ok((status, HeaderMap::new(), json!({})));
        }
        let malformed = || {
            if ok && path == REGISTER {
                registration_uncertain()
            } else {
                bad()
            }
        };
        let mut bytes = zeroize::Zeroizing::new(Vec::new());
        if res
            .headers()
            .get("content-type")
            .and_then(|h| h.to_str().ok())
            .is_some_and(|s| s.contains("application/json"))
        {
            while let Some(chunk) = res.chunk().await.map_err(|_| malformed())? {
                if bytes.len() + chunk.len() > if ok { 64_000 } else { 4096 } {
                    if ok {
                        return Err(malformed());
                    }
                    bytes.clear();
                    break;
                }
                bytes.extend_from_slice(&chunk);
            }
        }
        let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        if !ok {
            return Err(failure(
                path,
                status,
                v["error"].as_str().unwrap_or_default(),
            ));
        }
        if !v.is_object() {
            return Err(malformed());
        }
        Ok((status, res.headers().clone(), v))
    }
    pub async fn status(&self, s: &Upstream) -> Result<User> {
        if s.expires_at <= now() {
            return Err(error(401, "登录已过期，请重新登录"));
        }
        user(
            &self
                .request(
                    if scoped(&s.cookie) {
                        "/v1/nexbot/session"
                    } else {
                        "/v1/session"
                    },
                    None,
                    Some(s),
                    None,
                )
                .await?
                .2,
        )
    }
    pub async fn revoke(&self, s: &Upstream) -> Result<()> {
        if s.expires_at > now() {
            self.request(
                if scoped(&s.cookie) {
                    "/v1/nexbot/logout"
                } else {
                    "/v1/logout"
                },
                Some(&json!({})),
                Some(s),
                None,
            )
            .await?;
        }
        Ok(())
    }
    pub async fn offers(&self) -> Value {
        if !self.attested() {
            return json!({});
        }
        let mut cache = self.offers.lock().await;
        if cache.0 <= now() {
            match self.request(OFFERS, None, None, None).await {
                Ok((_, _, v)) => *cache = (now() + 300_000, v),
                Err(_) => cache.0 = now() + 30_000,
            }
        }
        cache.1.clone()
    }
    /// Exchange the single-use credential before any status probe. The
    /// caller must persist the session and validate it before issuing it.
    pub(super) async fn exchange(
        &self,
        path: &str,
        payload: &Value,
        ip: Option<IpAddr>,
    ) -> Result<Verified> {
        let mut acquired = None;
        match self
            .exchange_captured(path, payload, ip, &mut acquired)
            .await
        {
            Ok(verified) => Ok(verified),
            Err(e) => {
                if let Some(u) = acquired {
                    let _ = tokio::time::timeout(Duration::from_secs(5), self.revoke(&u)).await;
                }
                Err(e)
            }
        }
    }
    /// Expose a cookie even if verification of the returned subject fails.
    /// The caller owns cleanup and must never repeat a failed exchange.
    pub(super) async fn login_captured(
        &self,
        path: &str,
        payload: &Value,
        ip: Option<IpAddr>,
        acquired: &mut Option<Upstream>,
        verified_email: &mut Option<String>,
    ) -> Result<Verified> {
        let verified = self.exchange_captured(path, payload, ip, acquired).await?;
        let Verified::Session(mut s) = verified else {
            return Ok(verified);
        };
        let checked = self.status(&s).await?;
        if checked.subject != s.subject {
            return Err(error(502, "用户中心身份不一致"));
        }
        *verified_email = checked.email.clone();
        s.display_name = checked.display;
        s.email = checked.email.or(s.email);
        s.is_internal = checked.is_internal;
        Ok(Verified::Session(s))
    }
    async fn exchange_captured(
        &self,
        path: &str,
        payload: &Value,
        ip: Option<IpAddr>,
        acquired: &mut Option<Upstream>,
    ) -> Result<Verified> {
        let mut new = true;
        let (status, h, v) = match self.request(path, Some(payload), None, ip).await {
            Err(CoreError::Identity { status: 404, .. }) if path == PASSWORD => {
                new = false;
                self.request("/v1/login", Some(payload), None, ip).await?
            }
            other => other?,
        };
        if status == 202 && matches!(path, EXCHANGE | SMS_LOGIN | APPLE) {
            let c: Choice = serde_json::from_value(v.clone())
                .map_err(|_| error(502, "用户中心返回了无效的验证结果"))?;
            if v["status"] != "choose_account"
                || !word(&c.ticket, 43, 43)
                || !matches!(c.provider.as_str(), "google" | "apple" | "phone")
            {
                return Err(error(502, "用户中心返回了无效的验证结果"));
            }
            return Ok(Verified::Choice(c));
        }
        let (cookie, expires_at) = cookie(&h, new)?;
        let mut s = Upstream {
            cookie,
            expires_at,
            csrf: v["csrfToken"].as_str().unwrap_or_default().to_owned(),
            subject: String::new(),
            display_name: String::new(),
            email: None,
            is_internal: false,
        };
        *acquired = Some(s.clone());
        let u = user(&v)?;
        field(&v["csrfToken"], 256)?;
        s.subject = u.subject;
        s.email = u.email;
        s.display_name = u.display;
        s.is_internal = u.is_internal;
        *acquired = Some(s.clone());
        Ok(Verified::Session(s))
    }
    pub async fn action(
        &self,
        path: &str,
        data: &Value,
        session: Option<&Upstream>,
        ip: Option<IpAddr>,
    ) -> Result<Value> {
        if path.starts_with(ACCOUNT) {
            if !self.attested() {
                return Err(error(404, "账号绑定暂未开放"));
            }
            if !session.is_some_and(|s| scoped(&s.cookie)) {
                return Err(if path == DELETE {
                    error(403, "请重新登录后再注销账号")
                } else {
                    error(404, "请重新登录后再绑定账号")
                });
            }
        }
        let (status, _, v) = self.request(path, Some(data), session, ip).await?;
        let resend = resend_after(&v["resendAfterSeconds"]);
        match path {
            EMAIL_CONTINUE if v["status"] == "login" => Ok(json!({"status":"login"})),
            EMAIL_CONTINUE if v["status"] == "register" => {
                Ok(json!({"status":"register","resendAfterSeconds":resend}))
            }
            EMAIL_CONTINUE => Err(error(502, "用户中心返回了无效的邮箱验证结果")),
            CODE if v["status"] == "accepted" => Ok(json!({"status":"accepted"})),
            REGISTER if v["status"] == "registered" => Ok(json!({"status":"registered"})),
            REGISTER => Err(registration_uncertain()),
            CODE => Err(error(502, "用户中心返回了无效的注册结果")),
            SMS => Ok(json!({"resendAfterSeconds":resend})),
            DELETE if status == 202 => Ok(json!({"status":"deleting"})),
            DELETE => Err(error(502, "用户中心未确认注销结果")),
            "/v1/nexbot/account/methods" => Ok(
                json!({"email":v["email"].as_str().unwrap_or_default(),"phone":v["phone"].as_str().unwrap_or_default(),
 "google":v["google"]==true,"apple":v["apple"]==true,"canBind":v["canBind"]==true,
 "available":v["available"].as_array().into_iter().flatten().filter(|n|matches!(n.as_str(),Some("phone"|"google"|"apple"))).collect::<Vec<_>>()}),
            ),
            "/v1/nexbot/account/link/start" => {
                let t = field(&v["ticket"], 200)?;
                if !word(&t, 43, 43) || !v["expiresAt"].is_i64() {
                    return Err(error(502, "无效的绑定事务"));
                }
                let mut out = json!({"ticket":t,"expiresAt":v["expiresAt"]});
                if let Some(s) = v["authorizeUrl"].as_str() {
                    let u = Url::parse(s).map_err(|_| error(502, "无效的授权地址"))?;
                    if u.origin().ascii_serialization() != self.base
                        || u.path() != "/nexbot/authorize"
                        || !u.username().is_empty()
                        || u.password().is_some()
                        || u.query_pairs()
                            .find(|(k, _)| k == "intent")
                            .is_none_or(|(_, v)| v != "bind")
                    {
                        return Err(error(502, "无效的授权地址"));
                    }
                    out["authorizeUrl"] = json!(u.as_str())
                } else {
                    out["resendAfterSeconds"] = json!(resend)
                }
                Ok(out)
            }
            "/v1/nexbot/account/link/poll" if v["status"] == "ready" => {
                Ok(json!({"status":"ready","label":field(&v["label"],320)?}))
            }
            "/v1/nexbot/account/link/poll" if v["status"] == "pending" => {
                Ok(json!({"status":"pending"}))
            }
            "/v1/nexbot/account/link/confirm" if v["status"] == "linked" => {
                Ok(json!({"status":"linked"}))
            }
            _ => Err(error(502, "无效的绑定结果")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_failure_codes_and_public_wording() {
        for (path, status, code, expected, wording) in [
            (CODE, 400, "", 400, "请输入有效的邮箱地址"),
            (
                REGISTER,
                400,
                "",
                400,
                "请检查填写的注册信息，密码至少 8 个字符",
            ),
            (REGISTER, 401, "", 401, "邮箱验证码错误或已过期"),
            (REGISTER, 409, "", 409, "该邮箱已注册，请直接登录"),
            (REGISTER, 403, "invalid_invite", 503, "邮箱注册暂未开放"),
            (CODE, 409, "invite_required", 503, "邮箱注册暂未开放"),
            (CODE, 500, "", 502, "用户中心服务异常，请稍后重试"),
            (REGISTER, 503, "", 503, "用户中心暂时不可用，请稍后重试"),
            (
                CODE,
                400,
                "registration_unavailable",
                503,
                "邮箱注册暂未开放",
            ),
            (
                REGISTER,
                409,
                "registration_unavailable",
                503,
                "邮箱注册暂未开放",
            ),
            (CODE, 429, "", 429, "验证码发送太频繁，请稍后再试"),
            (
                CODE,
                503,
                "email_unavailable",
                503,
                "邮件暂时无法发送，请稍后重试",
            ),
            (
                SMS,
                400,
                "unsupported_phone_region",
                400,
                "目前仅支持中国大陆手机号",
            ),
            (SMS_LOGIN, 401, "", 401, "验证码错误或已过期"),
            (
                SMS,
                503,
                "sms_unavailable",
                503,
                "短信暂时无法发送，请稍后重试",
            ),
            (EXCHANGE, 401, "", 401, "登录已失效，请重新登录"),
            (EXCHANGE, 403, "", 503, "该登录方式暂未开放"),
            (APPLE, 400, "", 401, "Apple 登录失败，请重试"),
            (APPLE, 409, "", 409, "该邮箱已注册，请先用原来的方式登录"),
            (
                APPLE,
                503,
                "apple_login_unavailable",
                503,
                "Apple 登录暂未开放",
            ),
            (CHOICE, 401, "", 400, "原邮箱或密码不正确"),
            (CHOICE, 410, "authorization_cancelled", 410, "已取消授权"),
            (
                "/v1/nexbot/account/link/start",
                401,
                "wrong_password",
                400,
                "当前账号密码不正确",
            ),
            (
                "/v1/nexbot/account/link/poll",
                410,
                "",
                410,
                "验证已过期，请重试",
            ),
            (
                "/v1/nexbot/account/link/confirm",
                401,
                "wrong_code",
                400,
                "验证码错误或已过期",
            ),
            (
                "/v1/nexbot/account/methods",
                403,
                "client_attestation_required",
                503,
                "服务认证配置异常，请稍后重试",
            ),
            (
                DELETE,
                403,
                "admin_cannot_delete",
                403,
                "管理员账号不能注销",
            ),
            (DELETE, 429, "", 429, "请求过于频繁，请稍后重试"),
            (PASSWORD, 401, "", 401, "邮箱或密码不正确，或登录已失效"),
            (PASSWORD, 429, "", 429, "登录尝试过多，请稍后重试"),
        ] {
            let response = failure(path, status, code).public();
            assert_eq!(response.status, expected);
            assert_eq!(response.message, wording);
            if expected == 503 {
                assert_eq!(response.code, Some("identity_unavailable"))
            }
        }
    }

    #[test]
    fn email_continue_failure_codes_and_public_wording() {
        for (status, code, expected, wording, expected_code) in [
            (400, "", 400, "请输入有效的邮箱地址", None),
            (400, "invalid_request", 400, "请输入有效的邮箱地址", None),
            (429, "", 429, "验证码发送太频繁，请稍后再试", None),
            (
                429,
                "registration_unavailable",
                429,
                "验证码发送太频繁，请稍后再试",
                None,
            ),
            (
                404,
                "",
                503,
                "邮箱注册暂未开放",
                Some("email_continue_unavailable"),
            ),
            (
                403,
                "client_attestation_required",
                503,
                "邮箱注册暂未开放",
                Some("email_continue_unavailable"),
            ),
            (
                403,
                "invalid_invite",
                503,
                "邮箱注册暂未开放",
                Some("email_continue_unavailable"),
            ),
            (
                403,
                "invite_required",
                503,
                "邮箱注册暂未开放",
                Some("email_continue_unavailable"),
            ),
            (
                409,
                "invite_required",
                503,
                "邮箱注册暂未开放",
                Some("email_continue_unavailable"),
            ),
            (
                503,
                "registration_unavailable",
                503,
                "邮箱注册暂未开放",
                Some("email_continue_unavailable"),
            ),
            (
                503,
                "email_unavailable",
                503,
                "邮件暂时无法发送，请稍后重试",
                Some("identity_unavailable"),
            ),
            (
                503,
                "service_busy",
                503,
                "用户中心暂时不可用，请稍后重试",
                Some("identity_unavailable"),
            ),
            (
                503,
                "",
                503,
                "用户中心暂时不可用，请稍后重试",
                Some("identity_unavailable"),
            ),
            (
                403,
                "origin_rejected",
                502,
                "用户中心服务异常，请稍后重试",
                None,
            ),
            (403, "", 502, "用户中心服务异常，请稍后重试", None),
            (409, "exists", 502, "用户中心服务异常，请稍后重试", None),
            (
                500,
                "internal_error",
                502,
                "用户中心服务异常，请稍后重试",
                None,
            ),
            (
                500,
                "registration_unavailable",
                502,
                "用户中心服务异常，请稍后重试",
                None,
            ),
            (
                502,
                "bad_gateway",
                502,
                "用户中心服务异常，请稍后重试",
                None,
            ),
            (
                504,
                "gateway_timeout",
                502,
                "用户中心服务异常，请稍后重试",
                None,
            ),
        ] {
            let response = failure(EMAIL_CONTINUE, status, code).public();
            assert_eq!(response.status, expected, "status={status} code={code}");
            assert_eq!(response.message, wording, "status={status} code={code}");
            assert_eq!(response.code, expected_code, "status={status} code={code}");
        }
    }

    #[test]
    fn client_body_attestation_matches_legacy_vectors() {
        let key = hmac::Key::new(hmac::HMAC_SHA256, b"0123456789abcdef0123456789abcdef");
        let at_ms = 1_766_800_000_987;
        let nonce = "00112233445566778899aabbccddeeff";
        let ipv4_body = br#"{"email":"freshuser@example.test"}"#;

        for raw_ip in ["10.0.40.2", "::ffff:10.0.40.2"] {
            let ip: IpAddr = raw_ip.parse().unwrap();
            let base = client_attestation(&key, "POST", EMAIL_CONTINUE, ip, at_ms);
            assert_eq!(base.ip, "10.0.40.2");
            assert_eq!(base.timestamp, "1766800000");
            assert_eq!(
                base.signature,
                "2JvUQl5ccXz9lLqXEHeRb_JtqoXfpohkfGD3TLPnTHA"
            );
            assert!(base.body.is_none());

            let att =
                client_body_attestation(&key, "POST", EMAIL_CONTINUE, ip, ipv4_body, at_ms, nonce);
            assert_eq!(att.ip, "10.0.40.2");
            assert_eq!(att.timestamp, "1766800000");
            assert_eq!(att.signature, "2JvUQl5ccXz9lLqXEHeRb_JtqoXfpohkfGD3TLPnTHA");
            assert_eq!(
                att.body,
                Some((
                    nonce.to_owned(),
                    "0GB2t9zxydzic_53RFduMnqGBBBBuMJMXlSD85W2LEk".to_owned(),
                ))
            );
        }

        let ipv6: IpAddr = "2001:0db8:0000:0000:0000:0000:0000:0001".parse().unwrap();
        let utf8_body = "{\"email\":\"user@example.test\",\"note\":\"中文\"}".as_bytes();
        let att6 =
            client_body_attestation(&key, "POST", EMAIL_CONTINUE, ipv6, utf8_body, at_ms, nonce);
        assert_eq!(att6.ip, "2001:db8::1");
        assert_eq!(att6.timestamp, "1766800000");
        assert_eq!(
            att6.signature,
            "1JFq3QsfhZQ5GtBP666DDJfk9vBed9TWBxUIe5bCYVI"
        );
        assert_eq!(
            att6.body,
            Some((
                nonce.to_owned(),
                "73h1CfcT9zDWmn_85e9sEFDFhos3qRAVXAPhpnsmDVI".to_owned(),
            ))
        );
    }

    #[test]
    fn resend_after_clamps_to_safe_integer_bounds() {
        for (input, expected) in [
            (json!(1), 1),
            (json!(120), 120),
            (json!(600), 600),
            (json!(120.0), 120),
            (json!(0), 60),
            (json!(-5), 60),
            (json!(601), 60),
            (json!(120.5), 60),
            (json!("invalid"), 60),
            (json!(null), 60),
            (json!(true), 60),
            (json!({}), 60),
        ] {
            assert_eq!(resend_after(&input), expected, "input={input}");
        }
    }

    #[test]
    fn user_service_secret_parser_matches_legacy_and_never_echoes_secret() {
        assert!(parse_user_service_secret(None).unwrap().is_none());
        assert!(parse_user_service_secret(Some("")).unwrap().is_none());
        assert!(
            parse_user_service_secret(Some("  \t\n "))
                .unwrap()
                .is_none()
        );

        let hex32 = "0123456789abcdefABCDEF0123456789".repeat(2);
        let parsed = parse_user_service_secret(Some(&format!("  {hex32}\n")))
            .unwrap()
            .unwrap();
        assert_eq!(parsed.len(), 32);
        assert_eq!(parsed[0], 0x01);
        assert_eq!(parsed[8], 0xab);
        assert!(ProviderClient::new(Some(&parsed)).unwrap().attested());
        assert!(!ProviderClient::new(None).unwrap().attested());

        let hex48 = "ab".repeat(48);
        assert_eq!(
            parse_user_service_secret(Some(&hex48))
                .unwrap()
                .unwrap()
                .len(),
            48
        );

        let too_short = "ab".repeat(31);
        let odd_len = format!("{}a", "ab".repeat(32));
        let non_hex = format!("zz{}", "ab".repeat(31));
        for bad in [&too_short, &odd_len, &non_hex] {
            let err = parse_user_service_secret(Some(bad)).unwrap_err();
            assert!(!err.public().message.contains(bad.as_str()));
        }
    }

    #[tokio::test]
    async fn provider_client_signs_post_when_secret_is_configured_and_omits_when_unset() {
        use axum::{Json, Router, routing::post};
        let secret = parse_user_service_secret(Some(&"42".repeat(32)))
            .unwrap()
            .unwrap();
        let captured = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::<(
            Option<String>,
            Option<String>,
            Option<String>,
        )>::new()));
        let seen = captured.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let app = Router::new().route(
                PASSWORD,
                post(move |headers: HeaderMap| {
                    let seen = seen.clone();
                    async move {
                        let get = |k: &str| {
                            headers
                                .get(k)
                                .and_then(|v| v.to_str().ok())
                                .map(str::to_owned)
                        };
                        seen.lock().await.push((
                            get("x-nexbot-client-ip"),
                            get("x-nexbot-client-timestamp"),
                            get("x-nexbot-client-signature"),
                        ));
                        Json(json!({"ok": true}))
                    }
                }),
            );
            axum::serve(listener, app).await.unwrap();
        });

        let client_ip: IpAddr = "198.51.100.7".parse().unwrap();
        let mut attested = ProviderClient::new(Some(&secret)).unwrap();
        attested.base = format!("http://{addr}");
        assert!(attested.attested());
        attested
            .request(PASSWORD, Some(&json!({})), None, Some(client_ip))
            .await
            .unwrap();

        let mut plain = ProviderClient::new(None).unwrap();
        plain.base = format!("http://{addr}");
        assert!(!plain.attested());
        plain
            .request(PASSWORD, Some(&json!({})), None, Some(client_ip))
            .await
            .unwrap();

        let rows = captured.lock().await;
        assert_eq!(rows.len(), 2);
        let (ip, ts, sig) = &rows[0];
        assert_eq!(ip.as_deref(), Some("198.51.100.7"));
        let ts = ts.as_deref().unwrap();
        let expected_msg = format!("nexbot-client-v1\nPOST\n{PASSWORD}\n198.51.100.7\n{ts}");
        let expected_sig = URL_SAFE_NO_PAD.encode(hmac::sign(
            &hmac::Key::new(hmac::HMAC_SHA256, &secret),
            expected_msg.as_bytes(),
        ));
        assert_eq!(sig.as_deref(), Some(expected_sig.as_str()));
        assert_eq!(rows[1], (None, None, None));
        server.abort();
    }
}
