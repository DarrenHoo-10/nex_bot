//! Interface-only snapshots of the pending G4/G5 domain modules. No policy logic.
pub mod devices {
    use crate::domains::conversations::Pending;
    use serde_json::Value;
    pub struct Operation {
        pub id: String,
        pub device: String,
        pub task: String,
        pub bot: String,
        pub conversation: String,
        pub tool: String,
        pub envelope: String,
        pub digest: String,
        pub policy: i64,
        pub args: Value,
        pub phone_allowed: bool,
        pub running: bool,
        pub secret: Option<Value>,
    }
    pub struct ReceiptProof<'a> {
        pub id: &'a str,
        pub device: &'a str,
        pub digest: &'a str,
        pub wire_hash: &'a str,
        pub failed: bool,
    }
    pub trait Runtime<W>: Send + Sync {
        fn task_label<'a>(&'a self, tx: &'a mut W, id: &'a str) -> Pending<'a, String>;
        fn prepare<'a>(&'a self, tx: &'a mut W, id: &'a str) -> Pending<'a, Operation>;
        fn masked<'a>(&'a self, tx: &'a mut W, id: &'a str, result: Value) -> Pending<'a, Value>;
        fn settle<'a>(
            &'a self,
            tx: &'a mut W,
            proof: &'a ReceiptProof<'a>,
            masked: &'a Value,
        ) -> Pending<'a, bool>;
        fn unknown<'a>(&'a self, tx: &'a mut W, ids: &'a [String]) -> Pending<'a, ()>;
        fn retired<'a>(&'a self, tx: &'a mut W, proof: &'a ReceiptProof<'a>) -> Pending<'a, bool>;
    }
}
pub mod approvals {
    use crate::domains::conversations::Pending;
    use serde_json::Value;
    pub struct Decision<'a> {
        pub id: &'a str,
        pub hash: &'a str,
        pub allow: bool,
        pub remember: bool,
        pub discuss: bool,
        pub session: &'a str,
        pub via: Via<'a>,
    }
    pub enum Via<'a> {
        Owner,
        Channel,
        Automatic { version: i64, reason: &'a str },
    }
    pub struct Call {
        pub bot: String,
        pub tool: String,
        pub args: Value,
        pub argument_hash: String,
        pub policy: i64,
        pub resource: i64,
        pub live: bool,
        pub device: bool,
        pub local_snapshot: Option<i64>,
        pub local_active: Option<i64>,
        pub mismatch: bool,
        pub remember_disabled: bool,
    }
    pub trait Runtime<T>: Send + Sync {
        fn lock_call<'a>(
            &'a self,
            tx: &'a mut T,
            call: &'a str,
            remember: bool,
        ) -> Pending<'a, Call>;
        fn apply<'a>(
            &'a self,
            tx: &'a mut T,
            call: &'a str,
            d: &'a Decision<'a>,
        ) -> Pending<'a, ()>;
        fn expired<'a>(&'a self, tx: &'a mut T, call: &'a str) -> Pending<'a, ()>;
        fn audit<'a>(
            &'a self,
            tx: &'a mut T,
            action: &'static str,
            id: &'a str,
            details: Value,
        ) -> Pending<'a, ()>;
    }
}
pub mod routines {
    use crate::domains::conversations::Pending;
    use serde_json::Value;
    pub struct Evidence {
        pub has_run: bool,
        pub delegated: bool,
        pub tools: Vec<String>,
    }
    pub struct Work<'a> {
        pub bot: &'a str,
        pub name: &'a str,
        pub prompt: &'a str,
        pub source: &'a str,
        pub expires: Option<i64>,
    }
    pub enum Admission {
        Started(String),
        Busy,
        Failed,
    }
    pub struct Detail {
        pub task: Value,
        pub messages: Vec<Value>,
        pub steps: Vec<Value>,
        pub streaming: String,
    }
    pub trait Runtime<T>: Send + Sync {
        fn ensure<'a>(&'a self, tx: &'a mut T, bot: &'a str) -> Pending<'a, ()>;
        fn start<'a>(&'a self, tx: &'a mut T, work: Work<'a>) -> Pending<'a, Admission>;
        fn evidence<'a>(&'a self, tx: &'a mut T, task: &'a str) -> Pending<'a, Evidence>;
        fn cancel<'a>(
            &'a self,
            tx: &'a mut T,
            task: &'a str,
            reason: &'static str,
        ) -> Pending<'a, ()>;
        fn report<'a>(&'a self, tx: &'a mut T, task: &'a str) -> Pending<'a, ()>;
        fn audit<'a>(
            &'a self,
            tx: &'a mut T,
            action: &'static str,
            id: &'a str,
            details: Value,
        ) -> Pending<'a, ()>;
    }
    pub trait Reader<T>: Send + Sync {
        fn detail<'a>(&'a self, tx: &'a mut T, task: &'a str) -> Pending<'a, Detail>;
    }
}
pub mod vault {
    use crate::Result;
    use serde_json::Value;
    use std::future::Future;
    pub enum Delivery {
        Accepted,
        Dead,
        Busy,
        External {
            kind: String,
            destination: String,
            payload_ref: String,
        },
    }
    pub trait Wake<T>: Send + Sync {
        fn route<'a>(
            &'a self,
            tx: &'a mut T,
            row: &'a Value,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<Delivery>> + Send + 'a>>;
    }
}
pub mod jobs {
    use crate::domains::conversations::Pending;
    use serde_json::Value;
    pub struct Facts {
        pub pending: bool,
        pub leased: bool,
        pub worker: bool,
        pub external_group: bool,
        pub visual: Option<String>,
        pub topic: Option<String>,
        pub waits_for_device: bool,
        pub used_tool: bool,
    }
    pub struct Transcript {
        pub tasks: Vec<Value>,
        pub messages: Vec<Value>,
        pub steps: Vec<Value>,
        pub streaming: String,
    }
    pub struct Start<'a> {
        pub id: &'a str,
        pub bot: &'a str,
        pub client: &'a str,
        pub title: &'a str,
        pub prompt: &'a str,
        pub origin: Option<&'a str>,
        pub session: Option<&'a str>,
        pub todo: Option<&'a str>,
    }
    pub struct Input<'a> {
        pub conversation: &'a str,
        pub content: &'a str,
        pub client: &'a str,
        pub session: Option<&'a str>,
        pub system: bool,
    }
    pub struct Message<'a> {
        pub bot: &'a str,
        pub source: &'a str,
        pub task: Option<&'a str>,
        pub role: &'static str,
        pub kind: &'static str,
        pub content: String,
    }
    pub struct ToolContext {
        pub private: bool,
        pub external: bool,
        pub topic: Option<String>,
        pub job: bool,
        pub session: String,
    }
    pub struct Source {
        pub id: String,
        pub content: String,
        pub time: String,
        pub seq: i64,
        pub trigger: bool,
        pub forwarded: bool,
    }
    pub struct Sources {
        pub messages: Vec<Source>,
        pub hint: String,
    }
    pub trait Reader<T>: Send + Sync {
        fn facts<'a>(
            &'a self,
            tx: &'a mut T,
            conversation: &'a str,
            task: Option<&'a str>,
            waiting: Option<&'a str>,
        ) -> Pending<'a, Facts>;
        fn transcript<'a>(
            &'a self,
            tx: &'a mut T,
            conversation: &'a str,
        ) -> Pending<'a, Transcript>;
        fn visual<'a>(
            &'a self,
            tx: &'a mut T,
            entry: &'a str,
        ) -> Pending<'a, Option<(String, Value)>>;
    }
    pub trait Runtime<T>: Reader<T> {
        fn start<'a>(&'a self, tx: &'a mut T, work: Start<'a>) -> Pending<'a, (String, String)>;
        fn prior_input<'a>(
            &'a self,
            tx: &'a mut T,
            input: &'a Input<'a>,
        ) -> Pending<'a, Option<String>>;
        fn accept<'a>(&'a self, tx: &'a mut T, input: Input<'a>) -> Pending<'a, String>;
        fn cancel<'a>(&'a self, tx: &'a mut T, task: &'a str, reason: &'a str) -> Pending<'a, ()>;
        fn publish<'a>(&'a self, tx: &'a mut T, msg: Message<'a>) -> Pending<'a, String>;
        fn split_card<'a>(
            &'a self,
            tx: &'a mut T,
            split: &'a str,
            task: &'a str,
        ) -> Pending<'a, Option<String>>;
        fn merge<'a>(
            &'a self,
            tx: &'a mut T,
            conversation: &'a str,
            source: &'a str,
            prompt: &'a str,
            origin: Option<&'a str>,
        ) -> Pending<'a, bool>;
        fn recruit<'a>(
            &'a self,
            tx: &'a mut T,
            job: &'a Value,
            name: &'a str,
            appearance: &'a Value,
            summary: &'a str,
        ) -> Pending<'a, (String, String)>;
        fn active_name<'a>(&'a self, tx: &'a mut T, bot: &'a str) -> Pending<'a, Option<String>>;
        fn sources<'a>(
            &'a self,
            tx: &'a mut T,
            task: &'a str,
            refs: &'a [String],
            exclude: Option<&'a str>,
            device: &'a str,
        ) -> Pending<'a, Sources>;
        fn context<'a>(&'a self, tx: &'a mut T, task: &'a str) -> Pending<'a, ToolContext>;
        fn release_leases<'a>(&'a self, tx: &'a mut T, task: &'a str) -> Pending<'a, ()>;
        fn free_resource<'a>(
            &'a self,
            tx: &'a mut T,
            resource: &'a str,
        ) -> Pending<'a, Option<String>>;
        fn auto_detail<'a>(
            &'a self,
            tx: &'a mut T,
            task: &'a str,
            failed: Option<&'a str>,
        ) -> Pending<'a, String>;
    }
}
pub mod groups {
    use crate::Result;
    use crate::domains::conversations::Pending;
    use serde_json::Value;
    pub struct Bot {
        pub name: String,
        pub external: bool,
        pub ready: bool,
    }
    pub struct Member {
        pub id: String,
        pub bot: Bot,
        pub manager: bool,
        pub joined: i64,
    }
    pub struct Room {
        pub group: String,
        pub raw: Value,
        pub members: Vec<Member>,
        pub lead: Option<String>,
        pub rules: Value,
    }
    pub struct Delivery<'a> {
        pub room: &'a Room,
        pub bot: &'a str,
        pub root: &'a str,
        pub message: &'a Value,
        pub stage: &'a str,
        pub source: String,
        pub conversation: Option<&'a str>,
        pub session: &'a str,
        pub content: String,
        pub dispatch: Option<&'a str>,
    }
    pub enum Admission {
        Started { conversation: String, task: String },
        Busy,
        Failed,
    }
    pub trait Runtime<T>: Send + Sync {
        fn bot<'a>(&'a self, tx: &'a mut T, bot: &'a str) -> Pending<'a, Bot>;
        fn joined<'a>(&'a self, tx: &'a mut T, group: &'a str, bot: &'a str) -> Pending<'a, i64>;
        fn membership<'a>(
            &'a self,
            tx: &'a mut T,
            group: &'a str,
            bot: &'a str,
            joined: Option<i64>,
        ) -> Pending<'a, ()>;
        fn ancestors<'a>(&'a self, tx: &'a mut T, task: &'a str) -> Pending<'a, Vec<String>>;
        fn start<'a>(&'a self, tx: &'a mut T, work: Delivery<'a>) -> Pending<'a, Admission>;
        fn task<'a>(&'a self, tx: &'a mut T, task: &'a str, op: &'static str) -> Pending<'a, ()>;
        fn dispatch<'a>(
            &'a self,
            tx: &'a mut T,
            group: &'a str,
            op: &'static str,
            info: Value,
        ) -> Pending<'a, bool>;
        fn erase<'a>(
            &'a self,
            tx: &'a mut T,
            group: &'a str,
            deleted: bool,
        ) -> Pending<'a, Vec<String>>;
        fn cleanup<'a>(&'a self, tx: &'a mut T, runtime: &'a str) -> Pending<'a, bool>;
        fn audit<'a>(
            &'a self,
            tx: &'a mut T,
            op: &'static str,
            group: &'a str,
            details: Value,
        ) -> Pending<'a, ()>;
        fn public_prose(&self, content: &str) -> String;
        fn mime(&self, bytes: &[u8]) -> Result<String>;
        fn read_file(&self, name: &str, mime: &str, base64: &str) -> Result<Value>;
    }
}
pub mod todos {
    pub use commands::*;
    mod commands {
        use crate::domains::conversations::Pending;
        use serde_json::Value;
        pub struct Tool<'a> {
            pub id: &'a str,
            pub name: &'a str,
            pub hash: &'a str,
            pub bot: Option<&'a str>,
            pub task: Option<&'a str>,
            pub conversation: Option<&'a str>,
        }
        pub struct Sources {
            pub users: Vec<String>,
            pub transcript: Vec<String>,
            pub quoted_feishu: Vec<String>,
            /// Only for a Feishu conversation, newest first, within five minutes.
            pub recent_feishu: Vec<String>,
        }
        pub struct Run<'a> {
            pub todo_id: &'a str,
            pub bot_id: &'a str,
            pub title: &'a str,
            pub session: &'a str,
            pub prompt: String,
            pub feedback: &'a str,
            pub source_key: String,
            pub client_key: String,
        }
        pub trait Hooks<T>: Send + Sync {
            fn start<'a>(&'a self, tx: &'a mut T, run: Run<'a>) -> Pending<'a, String>;
            fn stop<'a>(
                &'a self,
                tx: &'a mut T,
                task: &'a str,
                reason: &'static str,
            ) -> Pending<'a, ()>;
            fn authorize<'a>(
                &'a self,
                tx: &'a mut T,
                id: &'a str,
                bot: Option<&'a str>,
            ) -> Pending<'a, ()>;
            fn sources<'a>(&'a self, tx: &'a mut T, tool: &'a Tool<'a>) -> Pending<'a, Sources>;
            fn channel<'a>(
                &'a self,
                tx: &'a mut T,
                todo: &'a str,
            ) -> Pending<'a, Option<(Value, String)>>;
            fn propagate<'a>(
                &'a self,
                tx: &'a mut T,
                todo: &'a str,
                tool: Option<&'a Tool<'a>>,
                files: &'a [String],
            ) -> Pending<'a, ()>;
            fn audit<'a>(
                &'a self,
                tx: &'a mut T,
                todo: &'a str,
                action: &'a str,
            ) -> Pending<'a, ()>;
        }
    }
}
pub mod external_bots {
    use crate::domains::conversations::Pending;
    use serde_json::Value;
    pub enum Op {
        Pair,
        Signal,
        Me,
        UpdateMe,
        SetWake,
        Rotate,
        Link,
        Checkin,
        Inbox,
        ReadChat,
        SendChat,
        Upload,
        Download,
        ReadFile,
        GroupUpload,
        GroupDownload,
        GroupRead,
        Mcp,
        Bots,
        Peer,
        Task,
        Groups,
        Recall,
        Memories,
        NewMemory,
        Memory,
        EditMemory,
        Books,
        NewBook,
        Toc,
        NewPage,
        Page,
        EditPage,
        Search,
        Todos,
        NewTodo,
        Todo,
        EditTodo,
        Devices,
        Sessions,
        Start,
        Session,
        SendCli,
        Interrupt,
        Secrets,
        RequestSecret,
        Reveal,
        Rename,
        DeleteSecret,
        Fetch,
        PairStart,
        PairStatus,
        Wake,
        Sleep,
        Remove,
        Find,
        SaveMemory,
        DeviceWake,
    }
    pub struct Bot {
        pub id: String,
        pub name: String,
        pub platform: String,
    }
    pub struct Created {
        pub id: String,
        pub read: i64,
        pub install: Option<(String, String)>,
    }
    pub struct Pairing<'a> {
        pub name: &'a str,
        pub platform: &'a str,
        pub rebind: Option<&'a str>,
        pub origin: &'a str,
    }
    pub enum Directory<'a> {
        Code {
            digest: &'a str,
            expires: i64,
        },
        Bind {
            code: &'a str,
            bot: &'a str,
            token: &'a str,
            signal: Option<&'a str>,
        },
        Revoke(&'a str),
    }
    pub struct Device {
        pub online: bool,
        pub sessions: i64,
        pub running: i64,
        pub calls: i64,
    }
    pub enum Lifecycle<'a> {
        Pair(Pairing<'a>),
        Rename(&'a str, &'a str),
        Remove(&'a str),
    }
    pub enum Mail<'a> {
        Unread {
            after: i64,
        },
        Read {
            after: i64,
            limit: i64,
        },
        Publish {
            role: &'a str,
            source: &'a str,
            content: &'a str,
            sender: Option<&'a str>,
            files: &'a [String],
        },
        Visible(&'a str),
        Intervening(i64),
        Return {
            conversation: &'a str,
            session: &'a str,
            source: &'a str,
            content: &'a str,
            notice: bool,
        },
        Organize {
            chat: &'a str,
            limit: i64,
            answer: Option<&'a Value>,
        },
        Start {
            client: &'a str,
            content: &'a str,
        },
    }
    pub struct File {
        pub name: String,
        pub mime: String,
        pub bytes: Vec<u8>,
    }
    pub enum Response {
        Json(Value),
        File(File),
        Pending(String),
    }
    pub struct Resource<'a> {
        pub actor: &'a Bot,
        pub operation: Op,
        pub object: &'a str,
        pub sub: &'a str,
        pub input: &'a Value,
    }
    pub trait Runtime<T>: Send + Sync {
        fn directory<'a>(&'a self, tx: &'a mut T, change: Directory<'a>) -> Pending<'a, ()>;
        fn lifecycle<'a>(
            &'a self,
            tx: &'a mut T,
            change: Lifecycle<'a>,
        ) -> Pending<'a, Option<Created>>;
        fn machine<'a>(
            &'a self,
            tx: &'a mut T,
            hashed: &'a str,
        ) -> Pending<'a, Option<(String, String)>>;
        fn device<'a>(&'a self, tx: &'a mut T, id: &'a str) -> Pending<'a, Option<Device>>;
        fn mail<'a>(&'a self, tx: &'a mut T, bot: &'a str, op: Mail<'a>) -> Pending<'a, Value>;
        fn resource<'a>(&'a self, tx: &'a mut T, r: Resource<'a>) -> Pending<'a, Response>;
        fn result<'a>(
            &'a self,
            tx: &'a mut T,
            actor: &'a Bot,
            receipt: &'a str,
        ) -> Pending<'a, Response>;
    }
}
pub mod attachments {
    use crate::domains::conversations::Pending;
    pub struct File {
        pub id: String,
        pub bot_id: String,
        pub name: String,
        pub mime: String,
        pub size: i64,
    }
    pub struct Record {
        pub file: File,
        pub session: String,
        pub message: Option<String>,
    }
    pub struct Snapshot {
        pub origin: String,
        pub content: String,
        pub truncated: bool,
        pub size: u64,
        pub updated: i64,
    }
    pub struct Tool {
        pub title: String,
        pub status: String,
        pub arguments: String,
        pub created: i64,
        /// A failed tool's result must already be publicToolFailure text.
        pub result: Option<String>,
    }
    pub trait References<R, W>: Send + Sync {
        fn visible<'a>(
            &'a self,
            tx: &'a mut R,
            record: &'a Record,
            bot: Option<&'a str>,
        ) -> Pending<'a, bool>;
        fn retained<'a>(&'a self, tx: &'a mut W, record: &'a Record) -> Pending<'a, bool>;
        fn cli_bytes<'a>(&'a self, tx: &'a mut W) -> Pending<'a, i64>;
        fn cli_object<'a>(&'a self, tx: &'a mut W, key: &'a str) -> Pending<'a, bool>;
        fn tool<'a>(&'a self, tx: &'a mut R, id: &'a str) -> Pending<'a, Option<Tool>>;
        fn snapshot<'a>(
            &'a self,
            tx: &'a mut R,
            bot: Option<&'a str>,
            path: &'a str,
        ) -> Pending<'a, Option<Snapshot>>;
    }
}
