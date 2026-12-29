pub mod computer;
mod protocol;
mod references;
pub use references::device_secret_refs;
pub mod review;
pub mod upgrade_state;
use crate::{access::WorkspaceContext, domains::sync_push::Pending, ports::Call};
pub use protocol::*;
use serde_json::Value;
use uuid::Uuid;

#[derive(Clone)]
pub struct Owner {
    pub workspace: String,
    pub user: String,
    pub core: String,
    pub public_core: String,
    pub nex_user: Option<String>,
    pub host: Option<String>,
}
#[derive(Default)]
pub struct Login {
    /// D02 vouches for an owner login with a verified native Bearer credential.
    /// Never infer this from a forwarded Authorization header.
    pub phone_grant_allowed: bool,
    pub client: Option<String>,
    pub machine: Option<String>,
    pub platform: Option<String>,
    pub local_node: bool,
    /// Active client session ids and their installation hashes from D02.
    pub sessions: Vec<(String, Option<String>)>,
}
/// Match the legacy HTTP handler. Only the boolean true opts in, but
/// either proof field, even a malformed or null one, requires verification.
pub fn is_self_revoke(input: &Value) -> bool {
    input["selfRevoke"].as_bool() == Some(true)
        || input.get("expectedCredentialId").is_some()
        || input.get("deviceToken").is_some()
}

#[derive(Clone)]
pub struct Link {
    pub device: String,
    pub credential: String,
    pub generation: i64,
    pub socket: Uuid,
    pub phone: bool,
    pub session: Option<String>,
}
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
impl Drop for Operation {
    fn drop(&mut self) {
        self.clear_secret();
    }
}

impl Operation {
    /// Erase material on every exit, including abandoned preparation or a
    /// failed admission. The sender can release it earlier after encoding.
    pub fn clear_secret(&mut self) {
        use zeroize::Zeroize;
        if let Some(mut secret) = self.secret.take() {
            let mut todo = vec![&mut secret];
            while let Some(v) = todo.pop() {
                match v {
                    Value::String(s) => s.zeroize(),
                    Value::Object(o) => todo.extend(o.values_mut()),
                    Value::Array(a) => todo.extend(a),
                    _ => {}
                }
            }
        }
    }

    pub fn operation(&self) -> Option<&str> {
        if self.tool == "device.info" {
            Some("info")
        } else {
            self.args["operation"].as_str()
        }
    }
    pub fn read_only(&self) -> bool {
        device_read(&self.tool, self.operation())
    }
}
pub fn device_read(tool: &str, operation: Option<&str>) -> bool {
    match tool {
        "device.info" | "device.list" | "device.read" => true,
        "device.phone" => matches!(operation, Some("list_apps" | "get_state" | "screenshot")),
        "device.computer" => matches!(
            operation,
            Some(
                "tools"
                    | "check_permissions"
                    | "list_apps"
                    | "list_windows"
                    | "get_window_state"
                    | "get_desktop_state"
                    | "get_screen_size"
                    | "get_cursor_position"
                    | "zoom"
                    | "verify_state"
                    | "clipboard_read"
            )
        ),
        _ => false,
    }
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiptReview {
    pub device: String,
    pub call: String,
    pub argument_hash: String,
    pub wire_hash: Option<String>,
    pub source_cut: Uuid,
    pub source_epoch: i64,
    pub recorded_at: i64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    NotExecuted,
    Stopped,
    /// Close without asserting whether the operation took effect. Never retry.
    ClosedUnknown,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiptStatus {
    Settled,
    Duplicate,
}

pub struct ReceiptProof<'a> {
    pub id: &'a str,
    pub device: &'a str,
    pub digest: &'a str,
    pub wire_hash: &'a str,
    pub failed: bool,
}
/// Final D04 encoding and its digest. Borrow both without re-encoding or
/// masking the result again in the tool ledger.
#[derive(Clone, Copy)]
pub struct MaskedResult<'a> {
    pub json: &'a str,
    pub digest: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Settled {
    /// D08 stored the body with the matching tool call.
    InTool,
}

/// D08 supplies verified tool facts and performs tool/task transitions in
/// the same write. Results from devices always pass D16 before storage.
pub trait Runtime<W>: Send + Sync {
    /// A directory-only deployment cannot accept responsibility for receipts.
    fn settlement_available(&self) -> crate::Result<()> {
        Ok(())
    }
    fn task_label<'a>(&'a self, tx: &'a mut W, id: &'a str) -> Pending<'a, String>;
    fn prepare<'a>(&'a self, tx: &'a mut W, id: &'a str) -> Pending<'a, Operation>;
    /// D04 checked the vault revision under the workflow lock in this
    /// transaction. Store masked.json verbatim if a tool owns the result.
    fn settle<'a>(
        &'a self,
        tx: &'a mut W,
        proof: &'a ReceiptProof<'a>,
        masked: MaskedResult<'a>,
    ) -> Pending<'a, Settled>;
    /// D08 closes the corresponding unknown tool without applying its
    /// untrusted response. A reviewed device call can never be reissued.
    fn reviewed<'a>(
        &'a self,
        tx: &'a mut W,
        review: &'a ReceiptReview,
        decision: Resolution,
    ) -> Pending<'a, ()>;
    fn unknown<'a>(&'a self, tx: &'a mut W, ids: &'a [String]) -> Pending<'a, ()>;
    fn retired<'a>(&'a self, tx: &'a mut W, proof: &'a ReceiptProof<'a>) -> Pending<'a, bool>;
}
pub trait FinanceSessions<R>: Send + Sync {
    /// D21 checks the authoritative session binding under the caller's scope.
    fn has_session<'a>(&'a self, tx: &'a mut R, id: &'a str) -> Pending<'a, bool>;
}
/// D02 enforces session/Origin and authenticates local host access before
/// returning facts. No peer-supplied forwarding header conveys a local grant.
pub trait Identity: Send + Sync {
    fn owner<'a>(&'a self, ctx: &'a WorkspaceContext, call: &'a Call) -> Pending<'a, Login>;
    fn phone_active<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        session: &'a str,
        call: &'a Call,
    ) -> Pending<'a, bool>;
}
pub struct Preview {
    pub device: Option<String>,
    pub name: Option<String>,
    pub platform: Option<String>,
    pub calls: Vec<String>,
    pub steps: Vec<Value>,
    pub ended: Option<&'static str>,
}
pub trait Views<R, W = R>: Send + Sync {
    /// D08 must validate the caller, task and original target in a read-only
    /// snapshot before a wake. The eventual dispatch rechecks under lock.
    fn wake_operation<'a>(&'a self, _read: &'a mut R, _id: &'a str) -> Pending<'a, Operation> {
        Box::pin(async {
            Err(crate::CoreError::Legacy {
                status: 503,
                message: "D08 设备调用授权暂不可用".into(),
                code: Some("domain_unavailable"),
            })
        })
    }
    fn preview<'a>(&'a self, read: &'a mut R, task: &'a str) -> Pending<'a, Preview>;
    /// A device heartbeat can acknowledge an issued D22 hold, so it
    /// must share the transaction that rechecks the device credential.
    fn hold<'a>(
        &'a self,
        tx: &'a mut W,
        device: &'a str,
        lease: Option<&'a str>,
        start: f64,
        seq: f64,
    ) -> Pending<'a, Value>;
}

/// D22 resolves active owner links in one scoped read, enforces lease/cooldown
/// policy and sends a single hold request under the supplied outbox key.
/// Never infer liveness from the HTTP acknowledgement. Only DCP proves that.
pub trait WakePort<R>: Send + Sync {
    fn info<'a>(
        &'a self,
        read: &'a mut R,
        devices: &'a [String],
    ) -> Pending<'a, std::collections::HashMap<String, core_wire::domains::devices::WakeInfo>>;
    fn request<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        key: &'a str,
        device: &'a str,
        call: &'a Call,
    ) -> Pending<'a, WakeAck>;
}
pub enum WakeAck {
    Accepted,
    /// A definite negative acknowledgement with public, masked detail.
    Rejected(String),
}
#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum UpdateLookup {
    Cached,
    Refresh,
    Upgrade,
}
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Release {
    pub version: String,
    pub available: bool,
    pub notes: Option<String>,
    pub published: Option<Value>,
}
pub trait Updates: Send + Sync {
    fn offer<'a>(
        &'a self,
        platform: &'a str,
        version: &'a str,
        lookup: UpdateLookup,
        call: &'a Call,
    ) -> Pending<'a, Option<Release>>;
}
/// Stable evidence for a single D04 outbox attempt. Only the digest of the
/// normalized code crosses the signed channel. The operator cannot redeem it.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct PairRegistration {
    pub digest: String,
    pub expires: i64,
    pub attempt: Uuid,
}
impl PairRegistration {
    pub fn locator(digest: &str, expires: i64) -> String {
        format!(
            "pair:{}",
            crate::legacy_digest::hash(&format!("{digest}:{expires}"))
        )
    }
    pub fn receipt(&self, wid: Uuid, key: &str, applied: bool) -> String {
        crate::legacy_digest::hash(
            &serde_json::json!([
                "device_pair",
                wid,
                key,
                self.attempt,
                self.digest,
                self.expires,
                applied
            ])
            .to_string(),
        )
    }
    pub fn matches(&self, wid: Uuid, key: &str, reply: &Value) -> Option<bool> {
        let applied = reply["applied"].as_bool()?;
        (reply["ok"] == true && reply["receipt"] == self.receipt(wid, key, applied))
            .then_some(applied)
    }
}
pub enum Auxiliary {
    Offline,
    PairDirectory {
        registration: PairRegistration,
        probe: bool,
    },
    Rename {
        session: Option<String>,
        machine: Option<String>,
        name: String,
    },
    Revoke {
        session: String,
    },
    Node {
        reconcile: bool,
        input: Value,
    },
    Bootstrap {
        // The link comes from the authenticated socket, never the frame.
        link: Link,
    },
    /// D02 applies this snapshot atomically, keyed by workspace + device.
    /// Ignore older versions even if a delayed registration follows revocation.
    Directory {
        device: String,
        version: i64,
        name: String,
        session: Option<String>,
        machine: Option<String>,
        // None removes the device from the routing index.
        digest: Option<String>,
    },
}
pub trait AuxiliaryPort: Send + Sync {
    /// Reject unavailable capabilities before reserving a delivery key.
    fn available(&self) -> crate::Result<()> {
        Ok(())
    }
    /// A directory can be online before local node services are installed.
    fn available_for(&self, _op: &Auxiliary) -> crate::Result<()> {
        self.available()
    }
    /// Read the directory's durable receipt for this effect key. False requires
    /// proof of non-execution. Inconclusive lookups must return an error.
    fn directory_applied<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        key: &'a str,
        call: &'a Call,
    ) -> Pending<'a, bool>;
    fn perform<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        key: &'a str,
        op: Auxiliary,
        call: &'a Call,
    ) -> Pending<'a, Value>;
}
pub trait Cli: Send + Sync {
    fn online(&self, device: &str, socket: Uuid, capability: Option<&Value>, round: Option<Uuid>);
    fn message(
        &self,
        device: &str,
        socket: Uuid,
        text: Option<Value>,
        binary: Option<&[u8]>,
    ) -> crate::Result<()>;
    fn offline(&self, device: &str, socket: Uuid);
    fn synced(&self, device: &str, round: Uuid);
}
