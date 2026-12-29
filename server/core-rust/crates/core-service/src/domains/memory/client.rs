use super::*;
use core_domain::domains::models::network::{forbidden, private_name};
use reqwest::{Client, Url, redirect::Policy};
use zeroize::Zeroizing;

struct Endpoint {
    base: Url,
    model: String,
    dimensions: Option<usize>,
    secret: Option<Zeroizing<String>>,
    tei: bool,
    private: bool,
}
impl Endpoint {
    fn parse(v: &Value, secret: Option<String>, private: bool, kind: &str) -> Result<Self> {
        Self::parse_with_origin(v, secret, private, kind, false)
    }
    fn parse_with_origin(
        v: &Value,
        secret: Option<String>,
        private: bool,
        kind: &str,
        server_default: bool,
    ) -> Result<Self> {
        let base = Url::parse(required(v, "baseUrl", 2048)?).map_err(|_| error("服务地址无效"))?;
        let local = matches!(base.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
        if !private && base.host_str().is_none_or(private_name) {
            return Err(error("不允许访问本机或私有网络地址"));
        }
        if !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
            || !(base.scheme() == "https"
                || private
                    && (local || server_default && secret.is_none())
                    && base.scheme() == "http")
        {
            return Err(error("服务地址须为公网 HTTPS 地址"));
        }
        let tei = kind == "rerank" && v["format"] == "tei";
        if kind == "rerank" && !tei && v["format"] != "cohere" {
            return Err(error("重排格式无效"));
        }
        let model = string(v, "model").to_owned();
        if (!tei && model.is_empty()) || model.len() > 200 {
            return Err(error("请填写模型名"));
        }
        let dimensions = match v["dimensions"].as_i64() {
            Some(1..=8192) => v["dimensions"].as_u64().map(|d| d as usize),
            Some(0) | None => None,
            _ => return Err(error("维度须为 1 至 8192")),
        };
        Ok(Self {
            base,
            model,
            dimensions,
            secret: secret.map(Zeroizing::new),
            tei,
            private,
        })
    }
    async fn post(&self, route: &str, v: Value) -> Result<Value> {
        // Last gate for both protocols (including D26 adapters and probes).
        validate_outbound(&v)?;
        let mut client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(30));
        if !self.private {
            let host = self
                .base
                .host_str()
                .ok_or(CoreError::Invalid)?
                .trim_matches(['[', ']']);
            let port = self
                .base
                .port_or_known_default()
                .ok_or(CoreError::Invalid)?;
            let addresses: Vec<_> = tokio::time::timeout(
                Duration::from_secs(10),
                tokio::net::lookup_host((host, port)),
            )
            .await
            .map_err(|_| CoreError::Timeout)?
            .map_err(|_| CoreError::Busy)?
            .collect();
            if addresses.is_empty() || addresses.iter().any(|a| forbidden(a.ip())) {
                return Err(error("不允许访问本机或私有网络地址"));
            }
            client = client.resolve_to_addrs(host, &addresses);
        }
        let url = format!("{}/{route}", self.base.as_str().trim_end_matches('/'));
        let mut req = client
            .build()
            .map_err(|_| CoreError::Internal)?
            .post(url)
            .header("Content-Type", "application/json")
            .body(v.to_string());
        if let Some(key) = &self.secret {
            req = req.bearer_auth(key.as_str());
        }
        let mut res = req.send().await.map_err(|_| CoreError::Timeout)?;
        if !res.status().is_success() {
            return Err(error("检索服务请求失败"));
        }
        let mut body = Vec::new();
        while let Some(part) = res.chunk().await.map_err(|_| CoreError::Internal)? {
            if body.len() + part.len() > 32_000_000 {
                return Err(CoreError::TooLarge);
            }
            body.extend_from_slice(&part);
        }
        serde_json::from_slice(&body).map_err(|_| error("检索服务响应无效"))
    }
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vector>> {
        if texts.is_empty() || texts.len() > 32 {
            return Err(CoreError::Invalid);
        }
        let mut body = json!({"input":texts,"encoding_format":"float","model":self.model});
        if let Some(d) = self.dimensions {
            body["dimensions"] = json!(d);
        }
        let v = self.post("embeddings", body).await?;
        let rows = v["data"]
            .as_array()
            .filter(|a| a.len() == texts.len())
            .ok_or(CoreError::Invalid)?;
        let mut ordered = vec![None; texts.len()];
        let mut dims = self.dimensions;
        for (idx, item) in rows.iter().enumerate() {
            let i = item["index"].as_u64().map_or(idx, |x| x as usize);
            let slot = ordered
                .get_mut(i)
                .filter(|v| v.is_none())
                .ok_or(CoreError::Invalid)?;
            let raw: Vec<f32> = serde_json::from_value(item["embedding"].clone())
                .map_err(|_| CoreError::Invalid)?;
            if raw.len() > 8192 || *dims.get_or_insert(raw.len()) != raw.len() {
                return Err(error("向量服务返回的维度不一致"));
            }
            *slot = Some(Vector {
                model: self.model.clone(),
                values: unit(raw).ok_or(CoreError::Invalid)?,
            });
        }
        Ok(ordered.into_iter().flatten().collect())
    }
    async fn rerank(&self, q: &str, texts: &[String]) -> Result<Vec<f64>> {
        let body = if self.tei {
            json!({"query":q,"texts":texts})
        } else {
            json!({"model":self.model,"query":q,"documents":texts,"top_n":texts.len()})
        };
        let v = self.post("rerank", body).await?;
        let rows = v
            .as_array()
            .or_else(|| v["results"].as_array())
            .ok_or(CoreError::Invalid)?;
        let mut scores = vec![f64::NEG_INFINITY; texts.len()];
        for row in rows {
            let i = row["index"].as_u64().ok_or(CoreError::Invalid)? as usize;
            *scores.get_mut(i).ok_or(CoreError::Invalid)? = row
                [if self.tei { "score" } else { "relevance_score" }]
            .as_f64()
            .filter(|s| s.is_finite())
            .ok_or(CoreError::Invalid)?;
        }
        Ok(scores)
    }
}

#[derive(Default)]
pub struct Providers {
    embedding: Option<Endpoint>,
    rerank: Option<Endpoint>,
    view: Value,
}
impl Providers {
    pub fn view(&self) -> &Value {
        &self.view
    }
    pub fn model(&self) -> Option<(&str, usize)> {
        self.embedding
            .as_ref()
            .map(|e| (e.model.as_str(), e.dimensions.unwrap_or_default()))
    }
    pub fn ranked(&self) -> bool {
        self.rerank.is_some()
    }
    pub fn rerank_model(&self) -> Option<&str> {
        self.rerank.as_ref().map(|e| e.model.as_str())
    }
    pub async fn load(tx: &mut PgRead, owner: &str, config: &Config) -> Result<Self> {
        Self::configured(tx, owner, &config.cipher, config.allow_local).await
    }
    pub(crate) async fn configured(
        tx: &mut PgRead,
        owner: &str,
        cipher: &WorkspaceCipher,
        allow_local: bool,
    ) -> Result<Self> {
        let mut out = Self {
            view: json!({}),
            ..Default::default()
        };
        for (kind, prefix) in [("embedding", "NEX_EMBEDDINGS"), ("rerank", "NEX_RERANK")] {
            let env = |s: &str| {
                std::env::var(format!("{prefix}_{s}"))
                    .ok()
                    .map(|v| v.trim().to_owned())
                    .filter(|v| !v.is_empty())
            };
            let default = json!({"baseUrl":env("BASE_URL"),"model":env("MODEL"),"format":env("FORMAT").unwrap_or("cohere".into()),"dimensions":env("DIMENSIONS").and_then(|d|d.parse::<u32>().ok()).filter(|d|(1..=8192).contains(d))});
            let fallback =
                Endpoint::parse_with_origin(&default, env("API_KEY"), true, kind, true).ok();
            let mut view = json!({"source":"disabled","version":0,"custom":null,"default":null});
            if let Some(e) = &fallback {
                view["default"] = json!({"model":e.model});
                if kind == "rerank" {
                    view["default"]["format"] = default["format"].clone();
                }
            }
            let endpoint =
                if let Some((mut v, key)) = tx.memory_config(owner, kind, Some(cipher)).await? {
                    view["version"] = v["version"].take();
                    let endpoint = if v["enabled"] == true {
                        view["source"] = json!("custom");
                        Some(Endpoint::parse(&v, key, allow_local, kind)?)
                    } else {
                        None
                    };
                    if let Some(o) = v.as_object_mut() {
                        o.remove("version");
                        o.remove(if kind == "rerank" {
                            "dimensions"
                        } else {
                            "format"
                        });
                    }
                    view["custom"] = v;
                    endpoint
                } else {
                    if fallback.is_some() {
                        view["source"] = json!("default");
                    }
                    fallback
                };
            if let Some(e) = &endpoint {
                view["model"] = json!(e.model);
                if kind == "rerank" {
                    view["format"] = json!(if e.tei { "tei" } else { "cohere" });
                }
            }
            out.view[kind] = view;
            if kind == "embedding" {
                out.embedding = endpoint;
            } else {
                out.rerank = endpoint;
            }
        }
        Ok(out)
    }
    pub async fn save(
        state: &AppState,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        config: &Config,
        v: &Value,
    ) -> Result<Value> {
        let kind = string(v, "kind");
        if !matches!(kind, "embedding" | "rerank") {
            return Err(error("检索设置类型无效"));
        }
        let store = state.store()?;
        let previous = store
            .read(ctx)
            .await?
            .memory_config(OWNER, kind, Some(&config.cipher))
            .await?;
        let mut key = (!string(v, "apiKey").is_empty()).then(|| string(v, "apiKey").to_owned());
        if let Some((old, secret)) = previous {
            let origin = |s: &str| Url::parse(s).ok().map(|u| u.origin());
            if key.is_none()
                && v["clearKey"] != true
                && origin(string(&old, "baseUrl")) == origin(string(v, "baseUrl"))
            {
                key = secret;
            }
        }
        if v["reset"] != true {
            if !v["enabled"].is_boolean() {
                return Err(error("启用开关无效"));
            }
            if v["enabled"] == true || !string(v, "baseUrl").is_empty() {
                let e = Endpoint::parse(v, key.clone(), config.allow_local, kind)?;
                if v["enabled"] == true {
                    tokio::time::timeout(Duration::from_secs(15), async {
                        if kind == "embedding" {
                            e.embed(&["记忆检索连接测试".into()]).await?;
                        } else {
                            e.rerank(
                                "连接测试",
                                &["用于测试的文档一".into(), "用于测试的文档二".into()],
                            )
                            .await?;
                        }
                        Ok::<_, CoreError>(())
                    })
                    .await
                    .map_err(|_| CoreError::Timeout)??;
                }
            }
        }
        let mut tx = store.write(ctx, fence).await?;
        tx.save_memory_config(OWNER, v, Some(&config.cipher), key.as_deref())
            .await?;
        tx.commit().await?;
        Ok(Self::load(&mut store.read(ctx).await?, OWNER, config)
            .await?
            .view)
    }
}
impl Retrieval for Providers {
    fn embed<'a>(&'a self, texts: &'a [String]) -> Reply<'a, Option<Vec<Vector>>> {
        Box::pin(async move {
            match &self.embedding {
                None => Ok(None),
                Some(e) => e.embed(texts).await.map(Some),
            }
        })
    }
    fn rerank<'a>(&'a self, q: &'a str, texts: &'a [String]) -> Reply<'a, Option<Vec<f64>>> {
        Box::pin(async move {
            match &self.rerank {
                None => Ok(None),
                Some(e) => e.rerank(q, texts).await.map(Some),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn local_retrieval_protocols() {
        use axum::{Json, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let router=Router::new()
       .route("/embeddings",post(|Json(v):Json<Value>|async move{
         assert_eq!(v["encoding_format"],"float");
         Json(json!({"data":[{"index":1,"embedding":[0,2]},{"index":0,"embedding":[3,4]}]}))
       }))
       .route("/rerank",post(|Json(v):Json<Value>|async move{
         Json(if v.get("texts").is_some(){json!([{"index":1,"score":0.6}])}else{json!({"results":[{"index":0,"relevance_score":0.7}]})})
       }));
        let run = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let mut cfg = json!({"model":"fixture","baseUrl":url,"dimensions":2,"format":"cohere"});
        assert!(Endpoint::parse(&cfg, None, false, "embedding").is_err());
        let e = Endpoint::parse(&cfg, None, true, "embedding").unwrap();
        let texts = ["a".to_owned(), "b".to_owned()];
        let got = e.embed(&texts).await.unwrap();
        assert_eq!(got[0].values, [0.6, 0.8]);
        assert_eq!(got[1].values, [0.0, 1.0]);
        let e = Endpoint::parse(&cfg, None, true, "rerank").unwrap();
        assert_eq!(
            e.rerank("q", &texts).await.unwrap(),
            [0.7, f64::NEG_INFINITY]
        );
        cfg["format"] = json!("tei");
        let e = Endpoint::parse(&cfg, None, true, "rerank").unwrap();
        assert_eq!(
            e.rerank("q", &texts).await.unwrap(),
            [f64::NEG_INFINITY, 0.6]
        );
        run.abort();
    }
}

#[cfg(test)]
#[tokio::test]
async fn network_timeout_and_revocation_in_flight() {
    use axum::{Json, Router};
    use core_store::postgres::fixture::{call, isolated};
    use core_store::test_support::workspace;
    use tokio::sync::Notify;
    isolated(|db|async move{
   let store=db.store().await;
   let ctx=workspace(db.wid,1).0;let fence=ctx.claim(&store,&call()).await.unwrap();
   db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
     INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at,access_level)
     VALUES(app.current_wid(),'live','personal','fixture','workspace','周报','k',repeat('a',64),'{}','active',1,1,'L2');
     INSERT INTO app.memory_content VALUES(app.current_wid(),'live','body')").await;
   let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
   let url=format!("http://{}",listener.local_addr().unwrap());
   let sent=Arc::new(Notify::new());let resume=Arc::new(Notify::new());
   let (first,second)=(sent.clone(),resume.clone());
   let app=Router::new().route("/embeddings",post(||async{
       tokio::time::sleep(Duration::from_secs(10)).await;Json(json!({}))
   })).route("/rerank",post(move ||async move{
       first.notify_one();second.notified().await;
       Json(json!({"results":[{"index":0,"relevance_score":0.99}]}))
   }));
   let server=tokio::spawn(async move{axum::serve(listener,app).await.unwrap()});
   let v=json!({"baseUrl":url,"model":"fixture","format":"cohere"});
   let mut providers=Providers{embedding:Some(Endpoint::parse(&v,None,true,"embedding").unwrap()),..Default::default()};
   let reader=Reader{owner:"fixture",bot:"",public:true,search_allowed:true};
   let search=Search{store:&store,ctx:&ctx,reader:reader.clone(),providers:&providers};
   let f=Filter::default();
   let hits=search.retrieve("周报",&[Pool::Document],&f,10).await.unwrap();
   assert_eq!(hits.degraded,["embedding"]);assert_eq!(hits.hits.len(),1);
   providers.embedding=None;providers.rerank=Some(Endpoint::parse(&v,None,true,"rerank").unwrap());
   let search=Search{store:&store,ctx:&ctx,reader,providers:&providers};
   let revoke=async{
     tokio::time::timeout(Duration::from_secs(5),sent.notified()).await.unwrap();
     db.seed(&store,&ctx,&fence,"UPDATE app.memory_documents SET access_level='L3' WHERE id='live'").await;
     resume.notify_one();
   };
   let (result,())=tokio::join!(search.retrieve("周报",&[Pool::Document],&f,10),revoke);
   let result=result.unwrap();
   assert!(result.reranked);assert!(result.hits.is_empty());
   server.abort();
 }).await;
}

impl core_domain::domains::library::Retrieval for Providers {
    fn lexical(&self, q: &str, fields: &[(&str, &str)], weight: u8) -> Vec<usize> {
        Retrieval::lexical(self, q, fields, weight)
    }
    fn similarity(&self, q: &core_domain::domains::library::Vector, bytes: &[u8]) -> Option<f64> {
        if self
            .model()
            .is_none_or(|(name, dims)| name != q.model || (dims > 0 && dims != q.values.len()))
        {
            return None;
        }
        similarity(&q.values, bytes)
    }
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
    ) -> Reply<'a, Option<Vec<core_domain::domains::library::Vector>>> {
        Box::pin(async move {
            if self.embedding.is_none() {
                return Ok(None);
            }
            let mut result = Vec::new();
            for batch in texts.chunks(8) {
                let Some(vectors) = Retrieval::embed(self, batch).await? else {
                    return Ok(None);
                };
                result.extend(
                    vectors
                        .into_iter()
                        .map(|v| core_domain::domains::library::Vector {
                            model: v.model,
                            values: v.values,
                        }),
                );
            }
            Ok(Some(result))
        })
    }
    fn rerank<'a>(&'a self, query: &'a str, texts: &'a [String]) -> Reply<'a, Option<Vec<f64>>> {
        Retrieval::rerank(self, query, texts)
    }
}

#[cfg(test)]
#[tokio::test]
async fn outbound_gate_blocks_secrets_before_connecting() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let v = json!({"baseUrl":format!("http://{}",listener.local_addr().unwrap()),"model":"fixture","format":"cohere"});
    let e = Endpoint::parse(&v, None, true, "embedding").unwrap();
    let secret = "api_key=synthetic-for-test";
    let texts = vec!["clean".to_owned(), secret.to_owned()];
    assert!(e.embed(&texts).await.is_err());
    for tei in [false, true] {
        let mut e = Endpoint::parse(&v, None, true, "rerank").unwrap();
        e.tei = tei;
        assert!(e.rerank(secret, &["clean".into()]).await.is_err());
        assert!(e.rerank("clean", &texts).await.is_err());
        assert!(
            e.post("probe", json!({"deeper":[{"unknown":secret}]}))
                .await
                .is_err()
        );
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(60), listener.accept())
            .await
            .is_err()
    );
}
