//! Bind each D22 source to exactly one workspace and one domain. The owner
//! remains responsible for live selection, access and forgetting checks.
use super::*;
use contracts::external_bots::{
    self as external,
    organizer::{Check, Domain, Material, Source, Sources},
};

type Owner = dyn Sources<PgWrite>;

/// Both resolvers are required. They must be independent of the external
/// queue so the registered service does not hold a reference to itself.
pub struct OrganizerSources {
    pub library: Arc<Owner>,
    pub memory: Arc<Owner>,
}
struct Bound {
    wid: Uuid,
    domain: Domain,
    owner: Arc<Owner>,
}
impl Bound {
    async fn request(
        &self,
        tx: &mut PgWrite,
        bot: &str,
        source: &Source,
    ) -> Result<Option<String>> {
        if self.wid != tx.context().wid() || source.domain != self.domain {
            return Err(CoreError::Forbidden);
        }
        match tx.context().principal() {
            Principal::ExternalBot(id) if id == bot => (),
            _ => core_domain::domains::routines::trusted(tx.context())?,
        }
        // D22 already owns this workflow. Hold the request throughout the
        // owner's recheck so a release cannot race a read or submission.
        tx.lock_workflow().await?;
        sqlx::query_scalar(
            "SELECT material_hash FROM app.organizer_requests
            WHERE wid=$1 AND bot_id=$2 AND domain=$3 AND source_id=$4 AND version=$5
            AND status IN ('open','waiting') FOR SHARE",
        )
        .bind(self.wid)
        .bind(bot)
        .bind(self.domain.name())
        .bind(&source.id)
        .bind(source.version)
        .fetch_optional(tx.connection())
        .await
        .map_err(db_error)
    }
}
impl Sources<PgWrite> for Bound {
    fn current<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        source: &'a Source,
        digest: &'a str,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            if self.request(tx, bot, source).await?.as_deref() != Some(digest) {
                return Ok(false);
            }
            // Never reconstruct a document or prompt during queue scans.
            self.owner.current(tx, bot, source, digest).await
        })
    }
    fn material<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        source: &'a Source,
    ) -> Pending<'a, Option<Material>> {
        Box::pin(async move {
            let Some(hash) = self.request(tx, bot, source).await? else {
                return Ok(None);
            };
            if !self.owner.current(tx, bot, source, &hash).await? {
                return Ok(None);
            }
            Ok(self
                .owner
                .material(tx, bot, source)
                .await?
                .filter(|m| m.digest() == hash))
        })
    }
    fn apply<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        source: &'a Source,
        answer: &'a Value,
    ) -> Pending<'a, Check> {
        Box::pin(async move {
            let Some(hash) = self.request(tx, bot, source).await? else {
                return Ok(Check::Dropped);
            };
            if !self.owner.current(tx, bot, source, &hash).await? {
                return Ok(Check::Dropped);
            }
            self.owner.apply(tx, bot, source, answer).await
        })
    }
}

pub struct BoundMail<A> {
    inner: Arc<A>,
    library: Bound,
    memory: Bound,
}
impl<A: MailServices + MailQueries<PgRead> + 'static> Bridge<A> {
    /// The query port and the writer share the owner's existing mail services.
    pub fn with_organizers(
        self,
        wid: Uuid,
        sources: OrganizerSources,
    ) -> (Bridge<BoundMail<A>>, Bridge<BoundMail<A>>) {
        let inner = Arc::new(self.adjacent);
        let bind = || Bridge {
            chat: self.chat.clone(),
            ports: self.ports.clone(),
            adjacent: BoundMail {
                inner: inner.clone(),
                library: Bound {
                    wid,
                    domain: Domain::Library,
                    owner: sources.library.clone(),
                },
                memory: Bound {
                    wid,
                    domain: Domain::Memory,
                    owner: sources.memory.clone(),
                },
            },
        };
        (bind(), bind())
    }
}

impl<T, A: MailQueries<T>> MailQueries<T> for BoundMail<A> {
    fn device<'a>(&'a self, tx: &'a mut T, id: &'a str) -> Pending<'a, Option<external::Device>> {
        self.inner.device(tx, id)
    }
    fn resource<'a>(
        &'a self,
        tx: &'a mut T,
        r: external::Resource<'a>,
    ) -> Pending<'a, external::Response> {
        self.inner.resource(tx, r)
    }
    fn result<'a>(
        &'a self,
        tx: &'a mut T,
        actor: &'a external::Bot,
        id: &'a str,
    ) -> Pending<'a, external::Response> {
        self.inner.result(tx, actor, id)
    }
}
impl<A: MailServices> MailServices for BoundMail<A> {
    fn directory<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        change: external::Directory<'a>,
    ) -> Pending<'a, ()> {
        self.inner.directory(tx, change)
    }
    fn lifecycle<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        change: external::Lifecycle<'a>,
    ) -> Pending<'a, Option<external::Created>> {
        self.inner.lifecycle(tx, change)
    }
    fn machine<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        hashed: &'a str,
    ) -> Pending<'a, Option<(String, String)>> {
        self.inner.machine(tx, hashed)
    }
    fn organizer(&self, domain: Domain) -> Option<&dyn Sources<PgWrite>> {
        Some(match domain {
            Domain::Library => &self.library,
            Domain::Memory => &self.memory,
        })
    }
}
