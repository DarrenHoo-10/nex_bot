//! D23 and D24 call this port after committing their own intent. Use the
//! same source key to recover the receipt after an interrupted call.
use crate::{access::WorkspaceContext, domains::sync_push::Pending, ports::Call};
pub use core_wire::domains::cli_sessions::*;
use serde_json::Value;
use std::sync::Arc;

pub struct SessionPort(pub Arc<dyn Sessions>);

pub trait Sessions: Send + Sync {
    fn perform<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        source_key: &'a str,
        action: Action,
        call: &'a Call,
    ) -> Pending<'a, Value>;
}

#[derive(Clone)]
pub enum Action {
    /// CliOpArgs["start"], including optional worktree/team. Returns {key,terminal?,cwd?}.
    Start {
        device: String,
        args: Value,
    },
    /// Body fields as for /send, with key supplied separately.
    Send {
        key: String,
        body: Value,
    },
    Stop {
        key: String,
        force: bool,
    },
    Interrupt {
        key: String,
    },
    Queue {
        key: String,
    },
    Session {
        key: String,
    },
    Capability {
        device: String,
    },
    /// D24 passes validated CliOpArgs, gets the unwrapped CliOpResult.
    Op {
        device: String,
        op: String,
        args: Value,
    },
    /// Internal D23 receipt. The actor comes from the team intent, never HTTP.
    TeamReceipt {
        key: String,
        actor: String,
    },
    /// Query only, never resubmit.
    Receipt,
}
pub mod supervision;
pub mod sync;

/// The CLI reporting calendar defaults to Shanghai, independently of the host.
pub static REPORTING_ZONE: std::sync::LazyLock<crate::zone::Zone> =
    std::sync::LazyLock::new(|| {
        crate::zone::Zone::parse("Asia/Shanghai").expect("bundled reporting zone")
    });
// D13 and D26 supply authoritative membership and project resolution.
// A failed read must never be interpreted as a personal session.
pub trait NexScope<R>: Send + Sync {
    fn group<'a>(
        &'a self,
        tx: &'a mut R,
        key: &'a str,
    ) -> Pending<'a, crate::domains::cli_environment::calls::GroupScope>;
    fn project<'a>(
        &'a self,
        tx: &'a mut R,
        device: &'a str,
        cwd: &'a str,
        repo_root: Option<&'a str>,
    ) -> Pending<'a, Option<String>>;
}

/// The cleanup callback is local to the sending task. Do not serialize it,
/// put it in a replay cache or execute it after a successful write.
pub type DeliveryFailure = Box<dyn FnOnce() + Send + Sync>;
pub type ExtensionReply = (Value, Option<DeliveryFailure>);
