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
pub mod auto_context;
pub mod supervision;
pub mod sync;

/// The CLI reporting calendar defaults to Shanghai, independently of the host.
pub static REPORTING_ZONE: std::sync::LazyLock<crate::zone::Zone> =
    std::sync::LazyLock::new(|| {
        crate::zone::Zone::parse("Asia/Shanghai").expect("bundled reporting zone")
    });

/// Match questions only in the last prose paragraph, never in code examples.
pub fn reply_question(text: &str) -> bool {
    let mut paragraph = Vec::new();
    let mut fence = "";
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    for line in normalized.trim_end().lines() {
        let body = line.trim_start_matches(' ');
        let count = body
            .chars()
            .take_while(|c| matches!(c, '`' | '~') && body.starts_with(*c))
            .count();
        let marker = if line.len() - body.len() <= 3 && count >= 3 {
            &body[..count]
        } else {
            ""
        };
        if !fence.is_empty() {
            if marker.starts_with(fence) && line.trim() == marker {
                fence = ""
            }
        } else if !marker.is_empty() || line.trim().is_empty() {
            fence = marker;
            paragraph.clear()
        } else {
            paragraph.push(line)
        }
    }
    if paragraph
        .iter()
        .all(|l| l.starts_with("    ") || l.starts_with('\t'))
    {
        return false;
    }
    let tail = paragraph
        .join("\n")
        .trim()
        .chars()
        .rev()
        .take(400)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<String>()
        .to_lowercase();
    tail.ends_with(['?', '？'])
        || [
            "要不要",
            "是否需要",
            "需要你",
            "请确认",
            "请你确认",
            "你希望",
            "你想要",
            "选哪",
            "哪个方案",
            "可以吗",
            "行吗",
            "好吗",
            "should i",
            "do you want",
            "would you like",
            "which one",
            "which option",
            "let me know",
        ]
        .iter()
        .any(|s| tail.contains(s))
}

#[test]
fn question_only_in_last_paragraph() {
    assert!(reply_question("请确认下一步"));
    assert!(!reply_question("可以吗？\n\n已经完成"));
    assert!(!reply_question("~~~\nlet me know?\n~~~"));
}

pub fn canonical_turn(id: &str) -> Option<&str> {
    let raw = id.trim();
    let id = [":started", ":ended", ":aborted"]
        .iter()
        .find_map(|suffix| raw.strip_suffix(suffix))
        .unwrap_or(raw);
    (!id.is_empty() && id.encode_utf16().count() <= 200).then_some(id)
}

pub fn latest_turn<'a>(session: &'a Value, items: &'a [Value]) -> Option<&'a str> {
    let ledger = &session["ledger"];
    let newest = items.iter().rev().find_map(|item| {
        let id = item["turnId"].as_str().or_else(|| {
            (item["kind"] == "turn")
                .then(|| item["id"].as_str())
                .flatten()
        })?;
        Some((canonical_turn(id)?, item["ts"].as_i64().unwrap_or(0)))
    });
    if let Some((id, at)) = newest
        && at >= ledger["at"].as_i64().unwrap_or(0)
    {
        return Some(id);
    }
    ledger["id"].as_str().and_then(canonical_turn)
}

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
