use super::*;

pub struct Unread {
    pub count: i64,
    pub seq: i64,
}
#[derive(serde::Serialize)]
pub struct DmFile {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub size: i64,
}
#[derive(serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DmRole {
    Assistant,
    System,
    User,
}
pub struct DmMessage {
    pub bot_id: String,
    pub topic: Option<String>,
    pub seq: i64,
    pub role: DmRole,
    pub id: String,
    pub content: String,
    pub created_at: i64,
    pub source_key: Option<String>,
    pub sender_bot_id: Option<String>,
    pub files: Vec<DmFile>,
}
pub struct Publish<'a> {
    pub role: DmRole,
    pub source: &'a str,
    pub content: &'a str,
    pub sender: Option<&'a str>,
    pub files: &'a [String],
    pub session: Option<&'a str>,
}
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Published {
    pub message_id: String,
    pub conversation_id: String,
    pub seq: i64,
    pub duplicate: bool,
}
pub struct ReturnMail<'a> {
    pub conversation: &'a str,
    pub session: &'a str,
    pub source: &'a str,
    pub content: &'a str,
    pub notice: bool,
}
pub struct Started {
    pub task_id: String,
    pub conversation_id: String,
    pub message_id: String,
}

/// D07 returns only visible, non-topic DM rows. D15 provides the organization
/// chat separately. Both use the current workspace and snapshot, including PgRead.
pub trait MailReader<T>: Send + Sync {
    fn unread<'a>(&'a self, tx: &'a mut T, bot: &'a str, after: i64) -> Pending<'a, Unread>;
    fn organization_task<'a>(&'a self, tx: &'a mut T, bot: &'a str) -> Pending<'a, Option<String>>;
}
/// D07 authenticates the actor as ExternalBot, never as owner. All operations
/// share the caller's transaction. No HTTP or other external I/O inside it.
pub trait Mail<T>: MailReader<T> {
    fn read<'a>(
        &'a self,
        tx: &'a mut T,
        bot: &'a str,
        after: i64,
        limit: i64,
    ) -> Pending<'a, Vec<DmMessage>>;
    fn visible<'a>(
        &'a self,
        tx: &'a mut T,
        bot: &'a str,
        id: &'a str,
    ) -> Pending<'a, Option<String>>;
    fn intervening<'a>(&'a self, tx: &'a mut T, bot: &'a str, after: i64) -> Pending<'a, bool>;
    fn published<'a>(
        &'a self,
        tx: &'a mut T,
        bot: &'a str,
        source: &'a str,
    ) -> Pending<'a, Option<Published>>;
    /// Lock only unbound files matching bot and ext-bot:<bot> session, or return None.
    fn attachment_name<'a>(
        &'a self,
        tx: &'a mut T,
        bot: &'a str,
        session: &'a str,
        id: &'a str,
    ) -> Pending<'a, Option<String>>;
    /// Deduplicate source before binding. Atomically verify and bind every file
    /// to the new message. Content already includes missing Markdown links.
    fn publish<'a>(
        &'a self,
        tx: &'a mut T,
        bot: &'a str,
        mail: Publish<'a>,
    ) -> Pending<'a, Published>;
    /// True on committed delivery OR an existing matching source. False defers.
    fn return_mail<'a>(
        &'a self,
        tx: &'a mut T,
        bot: &'a str,
        mail: ReturnMail<'a>,
    ) -> Pending<'a, bool>;
    fn start_mail<'a>(
        &'a self,
        tx: &'a mut T,
        bot: &'a str,
        client: &'a str,
        content: &'a str,
    ) -> Pending<'a, Started>;
}
