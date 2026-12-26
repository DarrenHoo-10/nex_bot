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
