//! D26. Ports are scoped to one workspace by the composition root.
use crate::{
    CoreError, Result,
    access::{Principal, WorkspaceContext},
};
use serde_json::Value;
use std::{borrow::Cow, future::Future, pin::Pin};

pub type Reply<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

pub struct Vector {
    pub model: String,
    pub values: Vec<f32>,
}
/// D27 owns tokenization (including Chinese bigrams), weighted BM25, vector
/// decoding and reranking. Input indices always refer to the authorized pool.
pub trait Retrieval: Send + Sync {
    fn lexical(&self, query: &str, fields: &[(&str, &str)], title_weight: u8) -> Vec<usize>;
    fn similarity(&self, query: &Vector, stored: &[u8]) -> Option<f64>;
    /// None means no provider accepted the batch. Report ambiguous transport
    /// outcomes as UnknownEffect, Timeout or Internal. Other errors must be
    /// definite pre-dispatch failures or explicit refusals.
    fn embed<'a>(&'a self, texts: &'a [String]) -> Reply<'a, Option<Vec<Vector>>>;
    /// Indexing and interactive searches share the same provider. Only
    /// query failures count towards the interactive recall alert threshold.
    fn embed_index<'a>(&'a self, texts: &'a [String]) -> Reply<'a, Option<Vec<Vector>>> {
        self.embed(texts)
    }
    fn rerank<'a>(&'a self, query: &'a str, texts: &'a [String]) -> Reply<'a, Option<Vec<f64>>>;
}
/// D27 returns one authorized snapshot including evidence. Apply the workspace,
/// owner, active bot, deletion review, topic and forgotten-source predicates
/// before projecting any text. Writers lock and recheck all affected sources.
#[derive(Default)]
pub struct Snapshot {
    pub workspace: String,
    /// Verified by the source adapter for this workspace, never from the request.
    pub owner_user_id: String,
    pub enabled: bool,
    pub finance_session: bool,
    /// D25 session-folder destinations in observed order. Empty destination
    /// means a loose folder. No entry means the historical target is unknown.
    pub folder_targets: std::collections::HashMap<String, Vec<String>>,
    /// D25's most recently active repositories with no project book (90 days).
    pub repositories: Vec<String>,
    pub legacy_cursor: (i64, String),
    pub compose_bot: Option<String>,
    pub documents: Vec<Document>,
    pub materials: Vec<Value>,
    pub notes: Vec<Value>,
    pub bots: Vec<Value>,
    pub hidden_books: std::collections::HashSet<String>,
    pub merge_history: std::collections::HashMap<String, Value>,
    pub retired_pages: std::collections::HashSet<(String, String)>,
}
pub struct Document {
    pub book_id: Option<String>,
    pub scope: String,
    pub bot_id: Option<String>,
    pub bot_name: Option<String>,
    pub page: wiki::Page,
}
pub trait Policy: Send + Sync {
    fn sensitive_words(&self, text: &str) -> Vec<String>;
    fn looks_secret(&self, text: &str) -> bool;
    fn permission_memory(&self, text: &str) -> bool;
}
/// Only the first line reaches the indexer. Do not put this in the catalog.
pub struct NoteIndexInput {
    pub id: String,
    pub version: i64,
    pub title: String,
    pub first_line: String,
    pub aliases: Vec<String>,
    pub sensitivity: String,
}
/// The catalog query projects authorized headers only. Page bodies, historical
/// versions and document vectors must use the same D27 visibility predicates.
pub trait Sources<T>: Policy {
    /// Ordinary memory access never implies a grant to resolve D22 tasks.
    /// Only the task-specific D27 adapter opts into this capability.
    fn organizer_access(&self) -> bool {
        false
    }
    fn catalog<'a>(&'a self, tx: &'a mut T) -> Reply<'a, Snapshot>;
    /// Fetch one live note under the current workspace, owner, visibility and
    /// forgetting rules. Return None for a retracted, forgotten or hidden ID.
    fn note_index_input<'a>(
        &'a self,
        tx: &'a mut T,
        id: &'a str,
    ) -> Reply<'a, Option<NoteIndexInput>>;
    /// Only the requested live IDs. Readers cap each fetch at 32.
    fn pages<'a>(&'a self, tx: &'a mut T, ids: &'a [String]) -> Reply<'a, Vec<Document>>;
    /// D27's document index, ranked over all visible pages in scope. Apply
    /// 4:1 title/body weight and return at most the first 40 document IDs.
    fn lexical_pages<'a>(
        &'a self,
        tx: &'a mut T,
        query: &'a str,
        allowed: &'a [String],
    ) -> Reply<'a, Vec<String>>;
    /// The memory_vectors rows for this authorized batch, model and dimension.
    fn page_vectors<'a>(
        &'a self,
        tx: &'a mut T,
        ids: &'a [String],
        query: &'a Vector,
    ) -> Reply<'a, Vec<search::PageVector>>;
    /// Also revalidate the user session, reject finance sessions and public CLI
    /// groups and check that this service is bound to the request wid.
    fn snapshot<'a>(&'a self, tx: &'a mut T) -> Reply<'a, Snapshot>;
}
pub enum Change<'a> {
    Put {
        book: &'a wiki::Book,
        page: &'a wiki::Page,
        previous: Option<i64>,
    },
    Delete {
        page: &'a wiki::Page,
        /// Original snapshot membership. None means an unbound legacy page.
        source_book: Option<&'a str>,
    },
    Share {
        page: &'a wiki::Page,
        /// Original snapshot membership. None means an unbound legacy page.
        source_book: Option<&'a str>,
        level: &'a str,
    },
    Move {
        page: &'a wiki::Page,
        /// Original snapshot membership. None means an unbound legacy page.
        source_book: Option<&'a str>,
        book_id: &'a str,
        slug: &'a str,
        order: i64,
    },
}
impl Change<'_> {
    /// D27 checks this on the original Put, before it inserts the new history
    /// row. Never derive an exemption from an earlier version's saved actor.
    pub fn automatic_matter(&self, actor: &str) -> bool {
        matches!(self,Self::Put{book,page,previous:Some(previous)}
            if actor=="nexagent-matters" && page.source["actor"]==actor
            && book.scope=="workspace" && page.matter.is_some()
            && page.version.checked_sub(1)==Some(*previous))
    }
}
pub trait MemoryWrite<T>: Sources<T> {
    /// Scan all authorized active D27 documents with a nonempty body,
    /// including those without a catalog entry or a first chunk. Deleted
    /// documents and missing or cleared bodies never appear in this stream.
    /// Return the first limit IDs in byte order
    /// after the exclusive cursor, fewer only at EOF. Use the source index.
    /// Incomplete reads must fail, as absence authorizes projection cleanup.
    fn document_ids_after<'a>(
        &'a self,
        tx: &'a mut T,
        after: &'a str,
        limit: usize,
    ) -> Reply<'a, Vec<String>>;
    /// Same cursor and completeness requirements for notes. Include notes
    /// that have no projection at all. Do not load the catalog or note bodies.
    fn note_ids_after<'a>(
        &'a self,
        tx: &'a mut T,
        after: &'a str,
        limit: usize,
    ) -> Reply<'a, Vec<String>>;
    /// Serialize D27 membership changes and lock the active documents before
    /// taking the deletion snapshot. Reject any hidden or pending member.
    /// Hold the parent lock through commit for a book. Return all live (id,
    /// version) pairs in bytewise ID order, or one pair for a single page.
    fn lock_delete_target<'a>(
        &'a self,
        tx: &'a mut T,
        id: &'a str,
        whole_book: bool,
    ) -> Reply<'a, Vec<(String, i64)>>;

    /// Whole-book removal. Lock the parent and check the exact set of
    /// active (id,version) pairs, ownership and pending privacy reviews
    /// before a set-based update. No body may be required from a header.
    fn delete_book_pages<'a>(
        &'a self,
        tx: &'a mut T,
        book: &'a str,
        members: &'a [(&'a str, i64)],
        actor: &'a str,
        now: i64,
    ) -> Reply<'a, ()>;

    /// Called only for a live manually edited matter in this write transaction.
    fn automatic_body<'a>(
        &'a self,
        tx: &'a mut T,
        id: &'a str,
        version: i64,
    ) -> Reply<'a, Option<String>>;
    /// D27 owns the document, content, history, recall, embeddings and audit.
    /// Match the old version, withdraw every old projection and update atomically.
    fn change<'a>(
        &'a self,
        tx: &'a mut T,
        change: Change<'a>,
        actor: &'a str,
        now: i64,
    ) -> Reply<'a, ()>;
    fn write_memory<'a>(&'a self, tx: &'a mut T, op: &'a str, input: &'a Value)
    -> Reply<'a, Value>;
}
pub mod edit;
pub mod shelf;
pub fn error(status: u16, message: impl Into<Cow<'static, str>>) -> CoreError {
    CoreError::Legacy {
        status,
        message: message.into(),
        code: None,
    }
}
pub fn owner(ctx: &WorkspaceContext, source: &Snapshot) -> Result<()> {
    match ctx.principal() {
        Principal::User(id)
            if !source.owner_user_id.is_empty()
                && id == &source.owner_user_id
                && !source.finance_session =>
        {
            Ok(())
        }
        _ => Err(error(403, "此账号没有查看知识库的权限")),
    }
}
pub mod chunks;
pub mod content;
pub mod wiki;

pub mod feed;
pub mod insights;
pub mod matters;
pub mod projects;
pub mod prompts;
pub mod reminders;
pub mod search;
#[cfg(test)]
mod tests;
pub mod work;
