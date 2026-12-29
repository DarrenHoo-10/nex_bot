//! One directory per authenticated group read. Reuse the D06, D15 and
//! D22 queries and the caller's transaction for all membership decisions.
use core_domain::{
    CoreError,
    domains::{groups, models, todos::Pending},
};
use core_store::postgres::PgRead;
use std::collections::HashSet;
use tokio::sync::OnceCell;

#[derive(Default)]
pub(super) struct Directory(OnceCell<HashSet<String>>);
impl groups::Reader<PgRead> for Directory {
    fn bot<'a>(&'a self, tx: &'a mut PgRead, id: &'a str) -> Pending<'a, groups::Bot> {
        Box::pin(async move {
            let external = self
                .0
                .get_or_try_init(|| async {
                    tx.external_list()
                        .await?
                        .into_iter()
                        .map(|v| {
                            v["botId"]
                                .as_str()
                                .map(str::to_owned)
                                .ok_or(CoreError::Internal)
                        })
                        .collect::<Result<HashSet<_>, _>>()
                })
                .await?
                .contains(id);
            let profile = tx.bot_profile(id).await?;
            let bot = models::Bot {
                id,
                connection: profile.connection.as_deref(),
                external,
            };
            let ready =
                !external && tx.selection_book(Some(id)).await?.status(&bot)["ready"] == true;
            Ok(groups::Bot {
                name: profile.name,
                external,
                ready,
            })
        })
    }
    fn joined<'a>(&'a self, tx: &'a mut PgRead, group: &'a str, bot: &'a str) -> Pending<'a, i64> {
        Box::pin(tx.external_joined(group, bot))
    }
}
