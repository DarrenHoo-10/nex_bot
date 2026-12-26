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
    Page(&'a PgStore, &'a WorkspaceContext, &'a Call),
    Sync(&'a Hub, Uuid),
}

impl Hub {
    /// Each locator batch is idempotent and committed before the item can
    /// reference it. Revalidate the generation on each short transaction.
    pub(in super::super) async fn resolve_history_images(
        &self,
        key: &str,
        socket: Uuid,
        frame: &mut Value,
    ) -> Result<()> {
        Self::map_images(HistoryTx::Sync(self, socket), key, frame).await
    }
    /// Older pages can contain locators absent from the latest device sync.
    /// Read first and take a short write transaction only on a miss.
    pub async fn resolve_page_images(
        &self,
        ctx: &WorkspaceContext,
        key: &str,
        frame: &mut Value,
    ) -> Result<()> {
        self.check(ctx)?;
        Self::map_images(
            HistoryTx::Page(&self.0.store, ctx, &self.call()),
            key,
            frame,
        )
        .await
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
                HistoryTx::Page(store, ctx, call) => {
                    let cached = store
                        .read(ctx)
                        .await?
                        .cli_existing_locators(key, batch)
                        .await?;
                    if cached.len() == batch.len() {
                        cached
                    } else {
                        let fence = ctx.claim(*store, call).await?;
                        let mut tx = store.write(ctx, &fence).await?;
                        let rows = tx.cli_locators(key, batch).await?;
                        tx.commit().await?;
                        rows
                    }
                }
                HistoryTx::Sync(hub, socket) => {
                    let (device, _) = split(key)?;
                    let mut tx = hub.write(&hub.0.job, &hub.call()).await?;
                    tx.cli_connected(device, *socket).await?;
                    let rows = tx.cli_locators(key, batch).await?;
                    if !hub.current(device, *socket) {
                        return Err(CoreError::Busy);
                    }
                    tx.commit().await?;
                    rows
                }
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
    #[tokio::test]
    async fn paging_registers_only_missing_locators_across_concurrent_requests() {
        use core_store::{
            postgres::fixture::{call, isolated},
            test_support::workspace,
        };
        isolated(|db|async move{
            let store=db.store().await;
            let (ctx,_)=workspace(db.wid,1);
            let c=call();
            let f=ctx.claim(&store,&c).await.unwrap();
            db.seed(&store,&ctx,&f,"INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
              INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at)
              VALUES(app.current_wid(),'d:pi:s','d','pi','s','','/demo','idle',1,1,1)").await;
            let locator=format!("history:1:{}","a".repeat(64));
            let frame=json!({"items":[{"id":"older","kind":"user","images":[locator]}]});
            let page=||async {
                let mut v=frame.clone();
                Hub::map_images(HistoryTx::Page(&store,&ctx,&c),"d:pi:s",&mut v).await.unwrap();
                v
            };
            let (a,b)=tokio::join!(page(),page());
            assert_eq!(a,b);
            assert_eq!(a,page().await);
            let id=a["items"][0]["images"][0].as_str().unwrap().strip_prefix("/api/cli-agents/images/").unwrap();
            assert_eq!(store.read(&ctx).await.unwrap().cli_history_image(id).await.unwrap(),Some(("d:pi:s".into(),"older".into(),locator,None)));
        }).await
    }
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
