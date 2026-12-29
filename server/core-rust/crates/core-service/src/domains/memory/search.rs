use super::*;
use std::{collections::BTreeMap, sync::OnceLock};
use tokio::{
    sync::Semaphore,
    time::{Instant, timeout_at},
};

const MAX_INFLIGHT_RECALL_USAGE: usize = 16;

fn recall_usage_limiter() -> &'static Arc<Semaphore> {
    static LIMITER: OnceLock<Arc<Semaphore>> = OnceLock::new();
    LIMITER.get_or_init(|| Arc::new(Semaphore::new(MAX_INFLIGHT_RECALL_USAGE)))
}

pub struct Hit {
    pub row: Row,
    pub score: f64,
    pub stages: Vec<&'static str>,
    similarity: Option<f64>,
}
pub struct Results {
    pub hits: Vec<Hit>,
    pub vector: bool,
    pub reranked: bool,
    pub degraded: Vec<&'static str>,
}
impl Results {
    /// Broker reflection ranks locally so that only evidence recorded by
    /// the locked attempt can leave the workspace for synthesis.
    #[cfg(feature = "site")]
    pub(crate) fn tool_facts(rows: Vec<Row>, query: &str) -> Vec<Value> {
        let mut hits = fuse_routes(vec![rows], query, None, &[], false);
        complete(&mut hits, None);
        Self {
            hits,
            vector: false,
            reranked: false,
            degraded: vec![],
        }
        .facts(6000)
    }

    pub fn value(&self) -> Value {
        let hits: Vec<Value> = self
            .hits
            .iter()
            .map(|h| {
                let row = &h.row;
                let mut hit = row.item();
                hit["source"] = json!(match row.pool {
                    Pool::Note => "memory",
                    Pool::Document => "kb",
                    Pool::Episode => "episode",
                    _ => "assistant",
                });
                hit["ref"] = json!(row.reference());
                hit["snippet"] = json!(clip(&row.content, 360));
                hit["stages"] = json!(h.stages);
                hit["score"] = json!((h.score * 10000.).round() / 10000.);
                hit
            })
            .collect();
        json!({"hits":hits,"vector":self.vector,"reranked":self.reranked,"degraded":self.degraded})
    }
    pub fn facts(&self, budget: usize) -> Vec<Value> {
        let mut used = 0;
        let mut facts = Vec::new();
        for hit in &self.hits {
            let r = &hit.row;
            if r.pool != Pool::Memory {
                continue;
            }
            let size = tokens(&r.content) + 100;
            if used + size > budget {
                continue;
            }
            used += size;
            let refs: Vec<_> = r.extra["refs"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| {
                    let id = string(v, "id");
                    if id.starts_with("episode:") {
                        id.to_owned()
                    } else {
                        format!("message:{id}")
                    }
                })
                .collect();
            let class = if r.extra["kind"] == "topic" {
                "synthesized"
            } else if r.extra["assertedBy"] == "user"
                || r.extra["assertedBy"].is_null() && r.extra["kind"] != "experience"
            {
                "user_stated"
            } else {
                "agent_inferred"
            };
            facts.push(json!({"ref":r.reference(),"refs":refs,"text":r.content,"kind":r.extra["kind"],"scope":"bot","sourceClass":class,"updatedAt":r.updated}));
            if facts.len() == 12 {
                break;
            }
        }
        facts
    }
}
fn topic_vote(all: &[Row], query: &str, vector: Option<&Vector>) -> Vec<String> {
    let normalize = normalize_topic;
    let q = normalize(query);
    let mut named = vec![];
    let mut nearest = vec![];
    for row in all
        .iter()
        .filter(|r| r.pool == Pool::Memory && r.extra["role"] == "container")
    {
        let children = all
            .iter()
            .filter(|c| c.pool == Pool::Memory && c.extra["parent"] == row.id)
            .collect::<Vec<_>>();
        if children.len() < 2 && row.extra["special"].is_null() {
            continue;
        }
        let names = std::iter::once(row.title.as_str())
            .chain(std::iter::once(string(&row.extra, "anchor")))
            .chain(
                row.extra["aliases"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str),
            );
        let size = names
            .map(normalize)
            .filter(|s| s.encode_utf16().count() >= 3 && q.contains(s))
            .map(|s| s.encode_utf16().count())
            .max();
        if let Some(n) = size {
            named.push((n, row.id.clone()));
        }
        if let Some(v) = vector {
            let mut sum = vec![0f32; v.values.len()];
            for child in children {
                if !child.fresh() {
                    continue;
                }
                if let Some(bytes) = &child.vector
                    && similarity(&v.values, bytes).is_some()
                {
                    for (x, y) in sum.iter_mut().zip(bytes.as_chunks::<4>().0) {
                        *x += f32::from_le_bytes(*y);
                    }
                }
            }
            let bytes: Vec<u8> = sum.into_iter().flat_map(f32::to_le_bytes).collect();
            if let Some(score) = similarity(&v.values, &bytes) {
                nearest.push((score, row.id.clone()));
            }
        }
    }
    named.sort_by_key(|a| std::cmp::Reverse(a.0));
    nearest.sort_by(|a, b| b.0.total_cmp(&a.0));
    if named.is_empty()
        && let Some((score, k)) = nearest.first()
        && *score >= 0.6
        && nearest.get(1).is_none_or(|v| score - v.0 >= 0.05)
    {
        return vec![k.clone()];
    }
    named.into_iter().take(2).map(|p| p.1).collect()
}
#[cfg(test)]
fn fuse(pools: Vec<Vec<Row>>, query: &str, vector: Option<&Vector>) -> Vec<Hit> {
    fuse_routes(pools, query, vector, &[], true)
}
fn fuse_routes(
    pools: Vec<Vec<Row>>,
    query: &str,
    vector: Option<&Vector>,
    members: &[(String, String, String)],
    route: bool,
) -> Vec<Hit> {
    let mut lexical_hits = Vec::new();
    let mut vectors = Vec::new();
    let mut all = Vec::new();
    for rows in pools {
        let offset = all.len();
        let joined: Vec<_> = rows.iter().map(Row::text).collect();
        let fields: Vec<_> = rows
            .iter()
            .zip(joined.iter())
            .map(|(r, text)| match r.pool {
                Pool::Document | Pool::Note => (r.title.as_str(), r.content.as_str()),
                _ => ("", text.as_str()),
            })
            .collect();
        let tags: Vec<String> = if rows.first().is_some_and(|r| r.pool == Pool::Note) {
            rows.iter()
                .map(|r| {
                    r.extra["tags"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect()
        } else {
            vec![]
        };
        let weight = if rows
            .first()
            .is_some_and(|r| matches!(r.pool, Pool::Document | Pool::Note))
        {
            4
        } else {
            1
        };
        for (position, (i, score)) in lexical_fields(query, &fields, weight, &tags)
            .into_iter()
            .take(50)
            .enumerate()
        {
            lexical_hits.push((position, score, offset + i));
        }
        if let Some(v) = vector {
            for (idx, row) in rows.iter().enumerate() {
                if row.fresh()
                    && let Some(score) = row
                        .vector
                        .as_deref()
                        .and_then(|bytes| similarity(&v.values, bytes))
                {
                    vectors.push((score, offset + idx));
                }
            }
        }
        all.extend(rows);
    }
    lexical_hits.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.total_cmp(&a.1)));
    vectors.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| all[a.1].id.cmp(&all[b.1].id))
    });
    let mut scores = BTreeMap::new();
    for (rank, (_, _, i)) in lexical_hits.into_iter().take(50).enumerate() {
        scores.insert(i, (1. / (61 + rank) as f64, vec!["bm25"], None));
    }
    for (rank, (cos, i)) in vectors.into_iter().take(50).enumerate() {
        let e = scores.entry(i).or_insert_with(|| (0., Vec::new(), None));
        e.0 += 1. / (61 + rank) as f64;
        e.1.push("vector");
        e.2 = Some(cos);
    }
    let topics = if route {
        topic_vote(&all, query, vector)
    } else {
        vec![]
    };
    for (&i, (score, stages, _)) in &mut scores {
        if (all[i].pool == Pool::Memory
            && topics
                .iter()
                .any(|k| *k == all[i].id || all[i].extra["parent"] == *k))
            || members.iter().any(|(topic, kind, id)| {
                all[i].pool.key() == kind && all[i].id == *id && topics.contains(topic)
            })
        {
            *score += 1. / 61.;
            stages.push("topic");
        }
    }
    let mut hits: Vec<_> = all
        .into_iter()
        .enumerate()
        .filter_map(|(i, row)| {
            scores.remove(&i).map(|(score, stages, similarity)| Hit {
                row,
                score,
                stages,
                similarity,
            })
        })
        .collect();
    hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.row.updated.cmp(&a.row.updated))
            .then_with(|| a.row.id.cmp(&b.row.id))
    });
    hits.truncate(20);
    hits
}
fn complete(hits: &mut Vec<Hit>, scores: Option<Vec<f64>>) {
    if let Some(scores) = scores {
        for (i, h) in hits.iter_mut().enumerate() {
            h.score = scores.get(i).copied().unwrap_or(f64::NEG_INFINITY);
            h.stages.push("rerank");
        }
        hits.retain(|h| h.score.is_finite() && h.score >= 0.3);
        hits.sort_by(|a, b| b.score.total_cmp(&a.score));
    } else {
        hits.retain(|h| h.stages.contains(&"bm25") || h.similarity.is_some_and(|s| s >= 0.6));
    }
}
pub struct Search<'a> {
    pub store: &'a PgStore,
    pub ctx: &'a WorkspaceContext,
    pub reader: Reader<'a>,
    pub providers: &'a Providers,
}
impl Search<'_> {
    async fn refresh(&self, hits: &mut Vec<Hit>, filter: &Filter<'_>) -> Result<()> {
        let mut tx = self.store.read(self.ctx).await?;
        let mut verified = Vec::new();
        for mut hit in hits.drain(..) {
            let ids = std::slice::from_ref(&hit.row.id);
            let f = Filter {
                ids,
                project: filter.project,
                unified: filter.unified,
                kind: filter.kind,
                all: filter.all,
                project_only: filter.project_only,
                ..Default::default()
            };
            if let Some(row) = tx
                .memory_rows(&self.reader, hit.row.pool, &f, 1)
                .await?
                .pop()
                && row.version == hit.row.version
                && row.content == hit.row.content
                && row.title == hit.row.title
                && row.extra == hit.row.extra
            {
                hit.row = row;
                verified.push(hit);
            }
        }
        *hits = verified;
        Ok(())
    }
    pub async fn retrieve(
        &self,
        query: &str,
        pools: &[Pool],
        filter: &Filter<'_>,
        limit: usize,
    ) -> Result<Results> {
        let q = query.trim();
        let mut out = Results {
            hits: vec![],
            vector: false,
            reranked: false,
            degraded: vec![],
        };
        if q.is_empty() {
            return Ok(out);
        }
        if let Some((prefix, key)) = q.split_once(':')
            && !key.is_empty()
            && !key.contains(char::is_whitespace)
            && matches!(
                prefix,
                "memory" | "personal" | "episode" | "message" | "note"
            )
        {
            let mut tx = self.store.read(self.ctx).await?;
            let f = Filter {
                ids: &[key.to_owned()],
                project: filter.project,
                unified: filter.unified,
                kind: filter.kind,
                all: filter.all,
                project_only: filter.project_only,
                exact: true,
                ..Default::default()
            };
            for &pool in pools {
                if matches!(
                    (prefix, pool),
                    ("memory", Pool::Document | Pool::Memory)
                        | ("personal", Pool::Memory)
                        | ("episode", Pool::Episode)
                        | ("message", Pool::Message)
                        | ("note", Pool::Note)
                ) {
                    for mut row in tx.memory_rows(&self.reader, pool, &f, 1).await? {
                        tx.expand_memory_container(&self.reader, &mut row).await?;
                        out.hits.push(Hit {
                            row,
                            score: 1.,
                            stages: vec!["exact"],
                            similarity: None,
                        });
                    }
                }
            }
            return Ok(out);
        }
        let start = Instant::now();
        let deadline = start + Duration::from_secs(4);
        let utf: Vec<u16> = q.encode_utf16().collect();
        let clipped = String::from_utf16_lossy(&utf[utf.len().saturating_sub(2000)..]);
        let mut vector = None;
        let safe = validate_content("", q).is_ok();
        if safe && let Some((model, _)) = self.providers.model() {
            let status = match timeout_at(
                start + Duration::from_secs(2),
                self.providers.embed(std::slice::from_ref(&clipped)),
            )
            .await
            {
                Ok(Ok(Some(mut vectors))) => {
                    vector = vectors.pop();
                    out.vector = vector.is_some();
                    if out.vector { "succeeded" } else { "failed" }
                }
                _ => {
                    out.degraded.push("embedding");
                    "failed"
                }
            };
            self.record_recall_usage("embed", model, status);
        }
        let mut groups = vec![];
        let mut members = Vec::new();
        let route = !self.reader.public;
        let f = Filter {
            project: filter.project,
            unified: filter.unified,
            kind: filter.kind,
            project_only: filter.project_only,
            all: filter.all,
            query: Some(q),
            model: vector.as_ref().map(|v| (v.model.as_str(), v.values.len())),
            ..Default::default()
        };
        for &pool in pools {
            if pool == Pool::Message {
                continue;
            }
            let ids = if let Some(v) = &vector {
                self.store
                    .read(self.ctx)
                    .await?
                    .memory_vector_ids(&self.reader, pool, &f, v)
                    .await?
            } else {
                Vec::new()
            };
            // PgRead is REPEATABLE READ. Only a new snapshot will see an
            // erasure or permission change committed during ranking.
            let mut tx = self.store.read(self.ctx).await?;
            let mut rows = tx
                .memory_rows(&self.reader, pool, &Filter { model: None, ..f }, 200)
                .await?;
            if !ids.is_empty() {
                let winners = tx
                    .memory_rows(
                        &self.reader,
                        pool,
                        &Filter {
                            ids: &ids,
                            query: None,
                            ..f
                        },
                        50,
                    )
                    .await?;
                for winner in winners.into_iter().filter(Row::fresh) {
                    if let Some(existing) = rows.iter_mut().find(|r| r.id == winner.id) {
                        *existing = winner;
                    } else {
                        rows.push(winner);
                    }
                }
            }
            groups.push(rows);
        }
        if route && pools.contains(&Pool::Memory) && pools.len() > 1 {
            let targets: Vec<_> = groups
                .iter()
                .flatten()
                .filter(|r| matches!(r.pool, Pool::Document | Pool::Episode))
                .map(|r| r.id.clone())
                .collect();
            if !targets.is_empty() {
                members = self
                    .store
                    .read(self.ctx)
                    .await?
                    .routing_members(&self.reader, &targets)
                    .await?;
            }
        }
        let query = q.to_owned();
        out.hits = tokio::task::spawn_blocking(move || {
            fuse_routes(groups, &query, vector.as_ref(), &members, route)
        })
        .await
        .map_err(|_| CoreError::Internal)?;
        let mut scores = None;
        if safe
            && let Some(model) = self.providers.rerank_model()
            && !out.hits.is_empty()
            && Instant::now() < deadline
        {
            self.refresh(&mut out.hits, filter).await?;
            let docs: Vec<_> = out
                .hits
                .iter()
                .map(|h| {
                    if validate_content(&h.row.title, &h.row.text()).is_ok() {
                        limit_tokens(&h.row.text(), 512)
                    } else {
                        String::new()
                    }
                })
                .collect();
            if docs.iter().any(|s| !s.is_empty()) {
                let status =
                    match timeout_at(deadline, self.providers.rerank(&clipped, &docs)).await {
                        Ok(Ok(Some(v))) => {
                            scores = Some(v);
                            out.reranked = true;
                            "succeeded"
                        }
                        _ => {
                            out.degraded.push("rerank");
                            "failed"
                        }
                    };
                self.record_recall_usage("rerank", model, status);
            }
        }
        complete(&mut out.hits, scores);
        self.refresh(&mut out.hits, filter).await?;
        out.hits.truncate(limit);
        Ok(out)
    }

    fn record_recall_usage(&self, purpose: &'static str, model: &str, status: &'static str) {
        let Ok(permit) = recall_usage_limiter().clone().try_acquire_owned() else {
            return;
        };
        let store = self.store.clone();
        let ctx = self.ctx.clone();
        let bot = self.reader.bot.to_owned();
        let model = model.to_owned();
        let at = now();
        tokio::spawn(async move {
            let _permit = permit;
            let call = core_domain::ports::Call {
                deadline: Instant::now() + Duration::from_secs(2),
                cancel: store.revoked(),
            };
            let Ok(fence) = ctx.claim(&store, &call).await else {
                return;
            };
            let Ok(mut tx) = store.write(&ctx, &fence).await else {
                return;
            };
            if tx
                .record_recall_usage(OWNER, &bot, purpose, &model, status, at)
                .await
                .is_ok()
            {
                let _ = tx.commit().await;
            }
        });
    }
    pub async fn embed(&self, fence: &WriteFence, pool: Pool, limit: usize) -> Result<Value> {
        let prepared = self.prepare_embeddings(pool, limit).await?;
        self.register_embeddings(fence, &prepared).await
    }

    pub(super) async fn register_embeddings(
        &self,
        fence: &WriteFence,
        prepared: &PreparedEmbeddings,
    ) -> Result<Value> {
        if prepared.rows.is_empty() {
            return Ok(prepared.result(0));
        }
        let record = core_store::domains::memory::EmbeddingResult::new(
            prepared.attempt,
            &self.reader,
            prepared.version.ok_or(CoreError::Internal)?,
            &prepared.rows,
        )?;
        let count = self.store.register_result(self.ctx, fence, &record).await?;
        Ok(prepared.result(count))
    }
    pub(super) async fn prepare_embeddings(
        &self,
        pool: Pool,
        limit: usize,
    ) -> Result<PreparedEmbeddings> {
        let Some(model) = self.providers.model() else {
            return Ok(PreparedEmbeddings::default());
        };
        // The maintenance loop takes one bounded page. A user-requested
        // run also reports the exact pending count, including stale digests.
        let background = matches!(self.ctx.principal(), Principal::Job(_));
        let filter = Filter {
            all: true,
            missing_vector: true,
            model: Some(model),
            exact: true,
            ..Default::default()
        };
        let config_version = self.providers.view()["embedding"]["version"]
            .as_i64()
            .unwrap_or_default();
        let mut tx = self.store.read(self.ctx).await?;
        let pending = if background {
            0
        } else {
            let counts = tx.memory_counts(&self.reader, pool, &filter).await?;
            (counts["active"].as_u64().unwrap_or_default()
                - counts["embedded"].as_u64().unwrap_or_default()) as usize
        };
        let mut rows = tx
            .memory_rows(&self.reader, pool, &filter, limit.min(512) as i64)
            .await?;
        drop(tx);
        rows.retain(|r| {
            !r.fresh()
                && !r.embedding().trim().is_empty()
                && validate_content(&r.title, &r.text()).is_ok()
        });
        let mut prepared = PreparedEmbeddings {
            attempt: Uuid::new_v4(),
            rows: vec![],
            pending,
            version: Some(config_version),
        };
        for batch in rows.chunks(8) {
            let ids: Vec<_> = batch.iter().map(|r| r.id.clone()).collect();
            let mut tx = self.store.read(self.ctx).await?;
            let live = tx
                .memory_rows(
                    &self.reader,
                    pool,
                    &Filter {
                        ids: &ids,
                        ..filter
                    },
                    8,
                )
                .await?;
            let version = tx
                .memory_config(self.reader.owner, "embedding", None)
                .await?
                .and_then(|(v, _)| v["version"].as_i64())
                .unwrap_or_default();
            drop(tx);
            if version != config_version {
                break;
            }
            if live.is_empty() {
                continue;
            }
            if !live.iter().all(|row| {
                batch.iter().any(|old| {
                    old.id == row.id
                        && old.version == row.version
                        && old.embedding() == row.embedding()
                        && validate_content(&row.title, &row.text()).is_ok()
                })
            }) {
                continue;
            }
            let inputs: Vec<_> = live.iter().map(Row::embedding).collect();
            let Some(vectors) = self.providers.embed(&inputs).await? else {
                break;
            };
            prepared.rows.extend(live.into_iter().zip(vectors));
        }
        Ok(prepared)
    }
    pub async fn status(&self) -> Result<Value> {
        let mut tx = self.store.read(self.ctx).await?;
        let counts = tx
            .memory_counts(
                &self.reader,
                Pool::Note,
                &Filter {
                    all: true,
                    model: self.providers.model(),
                    ..Default::default()
                },
            )
            .await?;
        let projects = &counts["projects"];
        let active = counts["active"].as_i64().unwrap_or_default();
        let embedded = counts["embedded"].as_i64().unwrap_or_default();
        let enabled = self.providers.model().is_some();
        Ok(
            json!({"projects":projects,"totalActive":active,"totalSuperseded":tx.superseded_count(self.reader.owner).await?,"embeddedCount":embedded,
      "pendingEmbedCount":if enabled{active-embedded}else{0},"embeddingEnabled":enabled,"embeddingModel":self.providers.view()["embedding"]["model"],"rerankEnabled":self.providers.ranked(),"rerankModel":self.providers.view()["rerank"]["model"]}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_domain::legacy_digest::hash;
    fn candidate(title: &str, values: [f32; 2]) -> Row {
        Row {
            pool: Pool::Document,
            id: title.into(),
            title: title.into(),
            content: "body".into(),
            extra: json!({}),
            version: 1,
            updated: 10,
            vector: Some(values.into_iter().flat_map(f32::to_le_bytes).collect()),
            vector_hash: Some(hash(&format!("{title}\nbody"))),
        }
    }
    #[test]
    fn container_routing_uses_current_child_centroid() {
        let mut root = candidate("星系漫游", [0., 1.]);
        root.pool = Pool::Memory;
        root.extra = json!({"role":"container"});
        let child = |title: &str| {
            let mut v = candidate(title, [1., 0.]);
            v.pool = Pool::Memory;
            v.extra = json!({"parent":"星系漫游"});
            v
        };
        let mut rows = vec![root, child("行星"), child("恒星")];
        let q = Vector {
            model: "v".into(),
            values: vec![1., 0.],
        };
        assert_eq!(topic_vote(&rows, "轨道", Some(&q)), vec!["星系漫游"]);
        rows[1].title = "已改变".into();
        rows[2].vector_hash = None;
        assert!(topic_vote(&rows, "轨道", Some(&q)).is_empty());
        assert_eq!(topic_vote(&rows, "星系漫游", None), vec!["星系漫游"]);
    }
    #[test]
    fn vector_and_rerank_thresholds() {
        let sample = || {
            let mut stale = candidate("过期", [1., 0.]);
            stale.title = "无效".into();
            let rows = vec![
                candidate("周报", [0., 1.]),
                candidate("项目", [1., 0.]),
                candidate("噪声", [0.1, 1.]),
                stale,
            ];
            fuse(
                vec![rows],
                "周报",
                Some(&Vector {
                    model: "fixture".into(),
                    values: vec![1., 0.],
                }),
            )
        };
        let mut hits = sample();
        assert_eq!(hits.len(), 3);
        complete(&mut hits, None);
        assert_eq!(
            hits.iter().map(|v| v.row.id.as_str()).collect::<Vec<_>>(),
            ["周报", "项目"]
        );
        let mut hits = sample();
        complete(&mut hits, Some(vec![0.3, 0.29, 0.7]));
        assert_eq!(hits.iter().map(|v| v.score).collect::<Vec<_>>(), [0.7, 0.3]);
    }
}

#[cfg(test)]
#[test]
fn legacy_hybrid_goldens() {
    let corpus: Value =
        serde_json::from_str(include_str!("../../../../../fixtures/D27/lexical.json")).unwrap();
    let cases: Value =
        serde_json::from_str(include_str!("../../../../../fixtures/D27/hybrid.json")).unwrap();
    let mut mismatches = Vec::new();
    for case in cases["cases"].as_array().unwrap() {
        let query = case["query"].as_str().unwrap();
        let mut pool = Vec::new();
        for (i, doc) in corpus["docs"].as_array().unwrap().iter().enumerate().rev() {
            let bytes: Vec<f32> = serde_json::from_value(cases["vectors"][i].clone()).unwrap();
            let mut row = Row {
                pool: Pool::Document,
                id: i.to_string(),
                title: doc[0].as_str().unwrap().into(),
                content: doc[1].as_str().unwrap().into(),
                version: 1,
                updated: i as i64,
                extra: json!({}),
                vector: Some(bytes.into_iter().flat_map(f32::to_le_bytes).collect()),
                vector_hash: None,
            };
            if i != 6 {
                row.vector_hash = Some(core_domain::legacy_digest::hash(&row.embedding()));
            }
            pool.push(row);
        }
        let query_vector = Vector {
            model: "fixture".into(),
            values: vec![1., 0.],
        };
        let mut hits = fuse(vec![pool], query, Some(&query_vector));
        complete(
            &mut hits,
            (case["rerank"] == true).then(|| vec![0.1, 0.3, 0.7, 0.99, 0.2, 0.45, 0.9, 0.15]),
        );
        let ids = json!(hits.iter().map(|h| &h.row.id).collect::<Vec<_>>());
        if case["ids"] != ids {
            mismatches.push((case, ids));
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:?}");
}

#[test]
fn legacy_query_matrix() {
    use core_domain::legacy_digest::hash;
    let fixture: Value =
        serde_json::from_str(include_str!("../../../../../fixtures/D27/corpus.json")).unwrap();
    let vectors: Vec<Vec<f32>> = serde_json::from_value(fixture["vectors"].clone()).unwrap();
    let scores: Vec<f64> = serde_json::from_value(fixture["scores"].clone()).unwrap();
    let vector = Vector {
        model: "fixture".into(),
        values: vec![1., 0.],
    };
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    let mut diff = std::collections::BTreeMap::<String, (usize, usize)>::new();
    let start = std::time::Instant::now();
    let ids = |hits: &[Hit]| hits.iter().map(|h| h.row.id.as_str()).collect::<String>();
    for group in fixture["corpus"].as_array().unwrap() {
        let pool: Vec<Row> = group["docs"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .rev()
            .map(|(i, doc)| {
                let mut row = Row {
                    pool: Pool::Document,
                    id: i.to_string(),
                    title: doc[0].as_str().unwrap().into(),
                    content: doc[1].as_str().unwrap().into(),
                    version: 1,
                    updated: i as i64,
                    extra: json!({}),
                    vector: Some(
                        vectors[i]
                            .iter()
                            .copied()
                            .flat_map(f32::to_le_bytes)
                            .collect(),
                    ),
                    vector_hash: None,
                };
                if i != 6 {
                    row.vector_hash = Some(hash(&row.embedding()));
                }
                row
            })
            .collect();
        for case in group["cases"].as_array().unwrap() {
            let kind = case[0].as_str().unwrap();
            let query = case[1].as_str().unwrap();
            *counts.entry(kind.into()).or_default() += 1;
            let mut actual = vec![ids(&fuse(vec![pool.clone()], query, None))];
            for rerank in [false, true] {
                let mut hits = fuse(vec![pool.clone()], query, Some(&vector));
                complete(&mut hits, rerank.then(|| scores.clone()));
                actual.push(ids(&hits));
            }
            for (i, got) in actual.into_iter().enumerate() {
                let expected = case[i + 2].as_str().unwrap();
                if expected != got {
                    let key = format!("{kind}/{}", ["lexical", "vector", "rerank"][i]);
                    let entry = diff.entry(key).or_default();
                    if expected.chars().all(|c| got.contains(c)) && got.len() == expected.len() {
                        entry.1 += 1;
                    } else {
                        entry.0 += 1;
                    }
                }
            }
        }
    }
    eprintln!(
        "D27 oracle: {counts:?}, {} rankings, elapsed {:?}, (set, order) differences: {diff:?}",
        counts.values().sum::<usize>() * 3,
        start.elapsed()
    );
    assert_eq!(counts.len(), 16);
    assert!(counts.values().all(|n| *n > 100));
    assert!(diff.is_empty());
}

#[derive(Default)]
pub(super) struct PreparedEmbeddings {
    attempt: Uuid,
    rows: Vec<(Row, Vector)>,
    pending: usize,
    version: Option<i64>,
}
impl PreparedEmbeddings {
    fn result(&self, n: usize) -> Value {
        json!({"embedded":n,"pending":self.pending.saturating_sub(n),"embeddingEnabled":self.version.is_some()})
    }
    pub(super) async fn save(
        &self,
        tx: &mut core_store::postgres::PgWrite,
        reader: &Reader<'_>,
    ) -> Result<Value> {
        tx.lock_workflow().await?;
        let mut count = 0;
        if let Some(version) = self.version {
            for (row, vector) in &self.rows {
                count += usize::from(tx.store_embedding(reader, row, vector, version).await?);
            }
        }
        Ok(self.result(count))
    }
}
