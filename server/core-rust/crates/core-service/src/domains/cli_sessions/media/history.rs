use super::*;
use std::{collections::BTreeSet, sync::LazyLock};

static LOCATOR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^history:[0-9]{1,16}:[0-9a-f]{64}$").unwrap());
static LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(!\[[^\]\n]*\]\()(history:[0-9]{1,16}:[0-9a-f]{64})\)").unwrap());

pub(in super::super) fn private_links(s: &str) -> String {
    static PUBLIC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"https?://[^/\s()"'<>]+(/api/cli-agents/images/[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})\?ticket=[0-9]+\.[0-9a-f]{64}"#).unwrap()
    });
    PUBLIC.replace_all(s, "$1").into_owned()
}

fn rewrite(item: &mut Value, mut resolve: impl FnMut(&str) -> String) {
    for path in ["/turnInfo/preview", "/text", "/input", "/output"] {
        if let Some(Value::String(text)) = item.pointer_mut(path)
            && text.contains("?ticket=")
        {
            *text = private_links(text);
        }
    }
    if !matches!(item["kind"].as_str(), Some("user" | "assistant")) {
        return;
    }
    if let Some(Value::String(text)) = item.get_mut("text")
        && text.contains("history:")
    {
        *text = LINK
            .replace_all(text, |m: &regex::Captures<'_>| {
                format!("{}{})", &m[1], resolve(&m[2]))
            })
            .into_owned();
    }
    if item["kind"] == "user"
        && let Some(images) = item.get_mut("images").and_then(Value::as_array_mut)
    {
        for v in images {
            if let Value::String(s) = v
                && LOCATOR.is_match(s)
            {
                *s = resolve(s);
            }
        }
    }
}

enum HistoryTx<'a> {
    Page(&'a mut core_store::postgres::PgRead),
    Sync(&'a mut PgWrite),
}

impl Hub {
    /// Called after socket validation, before paste binding, caching and broadcast.
    /// The same transaction owns both the locator and its transcript item.
    pub async fn resolve_history_images(
        tx: &mut PgWrite,
        key: &str,
        frame: &mut Value,
    ) -> Result<()> {
        Self::map_images(HistoryTx::Sync(tx), key, frame).await
    }
    /// A GET can use an existing mapping but never creates a locator or
    /// claims the workflow lock. The device sync owns new mappings.
    pub async fn resolve_page_images(
        &self,
        ctx: &WorkspaceContext,
        key: &str,
        frame: &mut Value,
    ) -> Result<()> {
        self.check(ctx)?;
        let mut tx = self.0.store.read(ctx).await?;
        Self::map_images(HistoryTx::Page(&mut tx), key, frame).await
    }
    async fn map_images(mut tx: HistoryTx<'_>, key: &str, frame: &mut Value) -> Result<()> {
        split(key)?;
        let items = frame
            .get_mut("items")
            .and_then(Value::as_array_mut)
            .filter(|a| a.len() <= 20000)
            .ok_or(CoreError::Invalid)?;
        let mut entries = BTreeSet::new();
        for item in &mut *items {
            let id = string(item, "id")?.to_owned();
            if id.encode_utf16().count() > 200 {
                return Err(CoreError::Invalid);
            }
            rewrite(item, |s| {
                entries.insert((id.clone(), s.to_owned()));
                s.to_owned()
            });
        }
        if entries.is_empty() {
            return Ok(());
        }
        let mut paths = HashMap::<String, HashMap<String, String>>::new();
        for batch in entries.into_iter().collect::<Vec<_>>().chunks(200) {
            let resolved = match &mut tx {
                HistoryTx::Page(tx) => tx.cli_existing_locators(key, batch).await?,
                HistoryTx::Sync(tx) => tx.cli_locators(key, batch).await?,
            };
            for (item, locator, id) in resolved {
                paths
                    .entry(item)
                    .or_default()
                    .insert(locator, format!("/api/cli-agents/images/{id}"));
            }
        }
        for item in items {
            if let Some(row) = paths.get(string(item, "id")?) {
                rewrite(item, |s| {
                    row.get(s).cloned().unwrap_or_else(|| s.to_owned())
                });
            }
        }
        Ok(())
    }
}

pub(super) fn valid(locator: &str) -> bool {
    LOCATOR.is_match(locator)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_links_only() {
        let locator = format!("history:1:{}", "f".repeat(64));
        let id = "550e8400-e29b-41d4-a716-446655440000";
        let path = format!("/api/cli-agents/images/{id}");
        let public = format!("https://example.test{path}?ticket=123.{}", "0".repeat(64));
        let mut item = json!({"kind":"user","text":format!("![a]({locator}) {locator} {public}"),"images":[locator,"history:3:foo"],"turnInfo":{"preview":public}});
        rewrite(&mut item, |_| "private".to_string());
        assert_eq!(item["text"], format!("![a](private) {locator} {path}"));
        assert_eq!(item["images"], json!(["private", "history:3:foo"]));
        assert_eq!(item["turnInfo"]["preview"], path);
    }
}
