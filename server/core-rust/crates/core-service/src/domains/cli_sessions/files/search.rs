use super::*;
use futures_util::{StreamExt, stream};
use std::collections::HashSet;

type Hits = Vec<(String, String)>;

fn parse(device: &str, answer: Value) -> Result<Hits> {
    let hits = answer["hits"]
        .as_array()
        .filter(|a| a.len() <= 100)
        .ok_or(CoreError::Invalid)?;
    hits.iter()
        .map(|hit| {
            let r = string(hit, "ref")?;
            session_ref(r).ok_or(CoreError::Invalid)?;
            let snippet = hit["snippet"]
                .as_str()
                .filter(|s| s.encode_utf16().count() <= 240)
                .ok_or(CoreError::Invalid)?;
            Ok((format!("{device}:{r}"), media::private_links(snippet)))
        })
        .collect()
}

// Ordered buffering preserves tie order even if a slow device answers last.
async fn collect<F: std::future::Future<Output = Result<Hits>>>(
    requests: impl IntoIterator<Item = F>,
) -> Hits {
    let mut answers = stream::iter(requests).buffered(32);
    let mut seen = HashSet::new();
    let mut results = vec![];
    while let Some(answer) = answers.next().await {
        if let Ok(hits) = answer {
            results.extend(hits.into_iter().filter(|(key, _)| seen.insert(key.clone())));
        }
    }
    results
}

fn rank(mut hits: Hits, latest: HashMap<String, i64>) -> Value {
    hits.retain(|(k, _)| latest.contains_key(k));
    hits.sort_by_key(|(k, _)| std::cmp::Reverse(latest[k]));
    json!({"hits":hits.into_iter().map(|(key,snippet)| json!({"key":key,"snippet":snippet})).collect::<Vec<_>>()})
}

impl Hub {
    pub(in super::super) async fn search_all(
        &self,
        ctx: &WorkspaceContext,
        q: &Value,
        call: &Call,
    ) -> Result<Value> {
        // HTTP ownership was checked by query() before entering this module.
        self.check(ctx)?;
        call.check()?;
        let query = string(q, "q")?;
        if query.trim().is_empty() || query.encode_utf16().count() > 200 {
            return Err(CoreError::Invalid);
        }
        let mut devices = self
            .links()?
            .iter()
            .filter(|(_, l)| l.ready && l.cap.has("search"))
            .map(|(d, _)| d.clone())
            .collect::<Vec<_>>();
        devices.sort();
        let hits = collect(devices.into_iter().map(|d| async move {
            let answer = self
                .op(
                    ctx,
                    &format!("{}:{d}", ctx.request_id()),
                    &d,
                    "search",
                    json!({"query":query}),
                    call,
                )
                .await?;
            parse(&d, answer)
        }))
        .await;
        if call.cancel.is_cancelled() {
            return Err(CoreError::Busy);
        }
        let mut latest = HashMap::new();
        let mut tx = self.0.store.read(ctx).await?;
        for part in hits.chunks(100) {
            let keys = part.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>();
            latest.extend(tx.cli_search_times(&keys).await?);
        }
        Ok(rank(hits, latest))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn concurrent_failed_device_dedup_and_stable_ties() {
        let ready = &tokio::sync::Barrier::new(3);
        let hits=tokio::time::timeout(Duration::from_secs(2),collect(["d","e","f"].into_iter().map(|d| async move {
            ready.wait().await;
            if d=="e" { return Err(CoreError::Timeout) }
            parse(d,json!({"hits":[{"ref":"codex:a","snippet":"one"},{"ref":"codex:a","snippet":"duplicate"},{"ref":"codex:b","snippet":"two"}]}))
        }))).await.unwrap();
        let latest = HashMap::from([
            ("d:codex:a".into(), 2),
            ("f:codex:a".into(), 2),
            ("f:codex:b".into(), 4),
        ]);
        assert_eq!(
            rank(hits, latest),
            json!({"hits":[{"key":"f:codex:b","snippet":"two"},{"key":"d:codex:a","snippet":"one"},{"key":"f:codex:a","snippet":"one"}]})
        );
        assert!(parse("f", json!({"hits":[{"ref":"bad","snippet":"x"}]})).is_err());
    }
}
