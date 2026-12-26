//! G4/G5 adapters implement the domain traits directly. D22 still has no
//! declaration on this baseline. Its interface stays local until integration.
pub use crate::domains::{approvals, attachments, devices, groups, jobs, routines, todos, vault};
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
