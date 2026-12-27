use super::*;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use core_domain::legacy_digest::hash;

pub struct GeneratedImage {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    pub model_id: String,
    pub model: String,
    pub stamp: ImageStamp,
}
#[derive(Clone, PartialEq, Eq)]
pub struct ImageStamp {
    connection: String,
    revision: i64,
    digest: String,
}
#[cfg(feature = "local-compose")]
pub(crate) struct PreparedImage {
    url: Url,
    secret: zeroize::Zeroizing<String>,
    body: String,
    network: Network,
    pub model_id: String,
    pub model: String,
    pub stamp: ImageStamp,
}
#[cfg(feature = "local-compose")]
impl PreparedImage {
    pub(crate) fn prepare(
        book: &Book,
        cipher: &WorkspaceCipher,
        network: Network,
        args: &Value,
    ) -> Result<Self> {
        let (c, model_id, model) = select(book, args.get("modelId"))?;
        let prompt = text(&args["prompt"], 16000)?;
        let size = match args.get("size") {
            None => "1024x1024",
            Some(s) => text(s, 30)?,
        };
        if !matches!(size, "1024x1024" | "1536x1024" | "1024x1536" | "auto") {
            return Err(fail("不支持的图片尺寸"));
        }
        let mut body = json!({"model":model,"prompt":prompt,"size":size,"n":1});
        if model != "gpt-image" && !model.starts_with("gpt-image-") {
            body["response_format"] = json!("b64_json");
        }
        let url = generation_url(&c.endpoint, &network)?;
        let secret = c.key(cipher)?;
        Ok(Self {
            url,
            secret,
            body: body.to_string(),
            network,
            model_id,
            model,
            stamp: stamp(c),
        })
    }
    pub(crate) fn matches_stamp(book: &Book, model_id: &str, expected: &ImageStamp) -> bool {
        select(book, Some(&json!(model_id))).is_ok_and(|(c, _, _)| stamp(c) == *expected)
    }
    pub(crate) async fn send(
        self,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> std::result::Result<(Vec<u8>, &'static str), (CoreError, Outcome<'static>)> {
        let client = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err((CoreError::Busy, Outcome::RetryNotExecuted)),
            res = provider::client(&self.network, &self.url, network::Purpose::Image) => {
                res.map_err(|e| (e, Outcome::RetryNotExecuted))?
            }
        };
        let prepared = client
            .post(self.url)
            .bearer_auth(self.secret.as_str())
            .header("Content-Type", "application/json")
            .body(self.body)
            .build()
            .map_err(|_| (fail("无法连接生图服务"), Outcome::RetryNotExecuted))?;
        drop(self.secret);
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err((fail("生图请求已取消"), Outcome::Unknown)),
            res = tokio::time::timeout(Duration::from_secs(180), fetch(client, prepared)) => {
                res.unwrap_or_else(|_| Err((fail("生图请求超时"), Outcome::Unknown)))
            }
        }
    }
}
fn stamp(c: &Connection) -> ImageStamp {
    ImageStamp{connection:c.id.clone(),revision:c.image_version,digest:hash(&json!({"provider_id":c.provider_id,"endpoint":c.endpoint,"display_name":c.display_name,"ciphertext":c.ciphertext}).to_string())}
}
fn select<'a>(book: &'a Book, id: Option<&Value>) -> Result<(&'a Connection, String, String)> {
    let wanted = id.map(|v| text(v, 200)).transpose()?;
    let selected = book
        .images()
        .into_iter()
        .find(|m| wanted.is_none_or(|w| m["id"] == w))
        .ok_or_else(|| {
            fail(if wanted.is_some() {
                "此模型未被选为生图模型，请重新读取模型列表"
            } else {
                "请先在设置的模型页选择生图模型"
            })
        })?;
    Ok((
        book.require(text(&selected["connectionId"], 100)?)?,
        selected["id"].as_str().ok_or(CoreError::Internal)?.into(),
        text(&selected["model"], 200)?.into(),
    ))
}

impl Models {
    /// D08 supplies a stable authorized tool call id. Keep the DAL intent
    /// independent of the HTTP request id so replay cannot charge twice.
    pub async fn generate(
        &self,
        store: &PgStore,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        operation: &str,
        args: &Value,
    ) -> Result<GeneratedImage> {
        let request = Request {
            store,
            ctx,
            authority: Authority::Granted(fence),
            models: self,
        };
        let mut tx = store.read(ctx).await?;
        let account = self.links.authorize_read(&mut tx, None).await?;
        let book = tx.selection_book(None).await?;
        let (c, id, model) = select(&book, args.get("modelId"))?;
        let before = stamp(c);
        let prompt = text(&args["prompt"], 16000)?;
        let size = match args.get("size") {
            None => "1024x1024",
            Some(s) => text(s, 30)?,
        };
        if !matches!(size, "1024x1024" | "1536x1024" | "1024x1536" | "auto") {
            return Err(fail("不支持的图片尺寸"));
        }
        let mut body = json!({"model":model,"prompt":prompt,"size":size,"n":1});
        if model != "gpt-image" && !model.starts_with("gpt-image-") {
            body["response_format"] = json!("b64_json")
        }
        let url = generation_url(&c.endpoint, &account.network)?;
        let secret = c.key(&self.cipher)?;
        drop(tx);
        // URL validation, DNS and request construction can fail without ever
        // reaching the provider. Do all three before reserving an attempt.
        let client = request
            .active(provider::client(
                &account.network,
                &url,
                network::Purpose::Image,
            ))
            .await??;
        let prepared = client
            .post(url)
            .bearer_auth(secret.as_str())
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .build()
            .map_err(|_| fail("无法连接生图服务"))?;
        drop(secret);
        request.recheck().await?;
        let mut tx = request.write().await?;
        tx.lock_workflow().await?;
        let task = self.links.image_task(&mut tx, operation).await?;
        let target = tx.image_target(task).await?;
        if self.links.authorize(&mut tx, Some(&target.bot)).await? != account {
            return Err(CoreError::Conflict);
        }
        let current = tx.selection_book(None).await?;
        if stamp(select(&current, Some(&json!(id)))?.0) != before {
            return Err(fail("模型连接或生图选择已变化，请重新生成"));
        }
        let attempt = request.begin(tx, "models.image", operation, 200).await?;
        let result = request
            .active(tokio::time::timeout(
                Duration::from_secs(180),
                fetch(client, prepared),
            ))
            .await?
            .unwrap_or_else(|_| Err((fail("生图请求超时"), Outcome::Unknown)));
        let (bytes, mime) = match result {
            Ok(image) => image,
            Err((error, outcome)) => {
                if matches!(outcome, Outcome::RetryNotExecuted) {
                    // Connection refused before dispatch. Requeueing is a
                    // local decision, not a terminal provider receipt.
                    let mut tx = request.write().await?;
                    tx.finish(&attempt, outcome).await?;
                    tx.commit().await?;
                } else {
                    request.register(&OutboxResult::Unknown(&attempt)).await?;
                }
                return Err(error);
            }
        };
        let image = GeneratedImage {
            bytes,
            mime,
            model_id: id,
            model,
            stamp: before,
        };
        // Reuse the paid bytes across fenced writes. Only a separate,
        // short reconciliation may mark a failed save unknown.
        let result = ImageResult {
            attempt: &attempt,
            links: self.links.as_ref(),
            target: &target,
            model_id: &image.model_id,
            mime: image.mime,
            bytes: &image.bytes,
        };
        if let Err(error) = request.recheck().await {
            match error {
                CoreError::Unauthorized | CoreError::Forbidden => {
                    request
                        .register(&core_store::domains::models::RevokedImage(&result))
                        .await?;
                }
                CoreError::StaleFence => {}
                _ => {
                    request.mark_unsaved(&result).await?;
                }
            }
            return Err(error);
        }
        let receipt = match request.register(&result).await {
            Ok(receipt) => receipt,
            Err(CoreError::StaleFence) => return Err(CoreError::StaleFence),
            Err(_) => match request.mark_unsaved(&result).await {
                Ok(Some(receipt)) => receipt,
                Err(CoreError::StaleFence) => return Err(CoreError::StaleFence),
                _ => return Err(error(503, "图片可能已生成并计费，没有保存成功")),
            },
        };
        if receipt == ImageResult::DISCARDED {
            return Err(error(409, "任务已停止或已切换，生成的图片已丢弃"));
        }
        Ok(image)
    }
}
impl Request<'_> {
    async fn mark_unsaved(&self, result: &ImageResult<'_>) -> Result<Option<String>> {
        let mut tx = self.write().await?;
        let receipt = result.mark_unsaved(&mut tx).await?;
        tx.commit().await?;
        Ok(receipt)
    }
}
fn generation_url(endpoint: &str, network: &Network) -> Result<Url> {
    let base = network::endpoint(&json!(endpoint), network, network::Purpose::Image)?;
    Url::parse(&format!(
        "{}/images/generations",
        base.strip_suffix("/images/generations").unwrap_or(&base)
    ))
    .map_err(|_| CoreError::Invalid)
}

#[cfg(test)]
#[test]
fn image_addresses_block_zero_and_link_local_before_starting_io() {
    for policy in [Network::Local, Network::Public { exceptions: vec![] }] {
        for host in [
            "[::]",
            "[fe80::1]",
            "[febf::1]",
            "[64:ff9b::10.20.30.40]",
            "[64:ff9b::a9fe:a9fe]",
            "169.254.169.254",
            "169.254.0.1",
            "0.0.0.0",
            "0.99.1.2",
            "[::ffff:169.254.0.1]",
            "[::ffff:0.1.2.3]",
            "0xa9fe0001",
            "169.254.1.2..",
        ] {
            assert!(
                generation_url(&format!("https://{host}"), &policy).is_err(),
                "{host}"
            );
        }
    }
    for url in [
        "https://10.0.0.1",
        "https://169.253.0.1",
        "http://127.0.0.1:3000",
    ] {
        assert!(generation_url(url, &Network::Local).is_ok());
    }
}

async fn fetch(
    http: reqwest::Client,
    request: reqwest::Request,
) -> std::result::Result<(Vec<u8>, &'static str), (CoreError, Outcome<'static>)> {
    let response = http.execute(request).await.map_err(|error| {
        // With redirects, proxies and retries disabled, a connector failure
        // precedes the only HTTP POST. Never infer this from a body error.
        let outcome = if error.is_connect() && !error.is_timeout() {
            Outcome::RetryNotExecuted
        } else {
            Outcome::Unknown
        };
        (fail("无法连接生图服务"), outcome)
    })?;
    decode(response)
        .await
        .map_err(|error| (error, Outcome::Unknown))
}

async fn decode(response: reqwest::Response) -> Result<(Vec<u8>, &'static str)> {
    if !response.status().is_success() {
        return Err(fail(format!(
            "生图服务返回 HTTP {}",
            response.status().as_u16()
        )));
    }
    const CAP: usize = 5 * 1024 * 1024;
    let data = provider::read(
        response,
        CAP.div_ceil(3) * 4 + 65536,
        "生成的图片超过 5 MB",
        "读取生图结果失败",
    )
    .await?;
    let json: Value = serde_json::from_slice(&data).map_err(|_| fail("生图服务返回了无效响应"))?;
    let raw = json["data"][0]["b64_json"]
        .as_str()
        .ok_or_else(|| fail("生图服务须返回 b64_json 图片数据"))?
        .trim();
    let raw = raw
        .strip_prefix("data:")
        .and_then(|s| s.split_once(','))
        .map_or(raw, |(_, v)| v);
    let compact: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = STANDARD
        .decode(&compact)
        .or_else(|_| STANDARD_NO_PAD.decode(&compact))
        .map_err(|_| fail("生图服务返回了无效图片"))?;
    let mime = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(&[255, 216, 255]) {
        "image/jpeg"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Err(fail("生图服务须返回 PNG、JPEG 或 WebP 图片"));
    } else {
        return Err(fail("生图服务返回了无效图片"));
    };
    if bytes.len() > CAP {
        return Err(fail("生成的图片超过 5 MB"));
    }
    Ok((bytes, mime))
}

#[cfg(test)]
#[tokio::test]
async fn connection_refused_is_definitely_before_dispatch() {
    // Bound, intentionally not listening. No live service is contacted.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let url = Url::parse(&format!(
        "http://{}/images/generations",
        socket.local_addr().unwrap()
    ))
    .unwrap();
    let client = provider::client(&Network::Local, &url, network::Purpose::Image)
        .await
        .unwrap();
    let prepared = client.post(url).build().unwrap();
    assert!(matches!(
        fetch(client, prepared).await,
        Err((_, Outcome::RetryNotExecuted))
    ));
}
