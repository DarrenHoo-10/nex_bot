mod upload;
use super::sync_push::{Pending, error};
use crate::{Result, access::WorkspaceContext, ports::Call};
use core_wire::domains::attachments::File;
use serde_json::Value;
pub use upload::*;
pub const MB: usize = 1024 * 1024;
pub const PART: usize = 6 * MB;
pub const VIEW: usize = 2 * MB;
pub const RAW: usize = 8 * MB;
pub const MAX_ARCHIVE: usize = 100 * MB;
pub const MAX_OBJECT: usize = (MAX_ARCHIVE.div_ceil(3) * 4 + 28).div_ceil(3) * 4;
pub fn bad(message: &'static str) -> crate::CoreError {
    error(400, message)
}
pub fn text(value: Option<&str>, max: usize) -> Result<String> {
    value
        .filter(|s| !s.trim().is_empty() && s.encode_utf16().count() <= max)
        .map(|s| s.trim().to_owned())
        .ok_or(bad("请输入有效内容（长度超出限制或为空）"))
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
/// D07, D10 and D27 supply only visible (not forgotten) message/transcript
/// proofs or active owner todo assignments. The same scope is checked after I/O.
pub trait References<R, W>: Send + Sync {
    fn visible<'a>(
        &'a self,
        tx: &'a mut R,
        record: &'a Record,
        bot: Option<&'a str>,
    ) -> Pending<'a, bool>;
    /// D14 only. An adapter without read-side retention proofs must fail closed.
    /// D06 still needs retained() to see its own uncommitted cleanup changes.
    fn sweep_retained<'a>(&'a self, _tx: &'a mut R, _record: &'a Record) -> Pending<'a, bool> {
        Box::pin(async { Ok(true) })
    }
    fn retained<'a>(&'a self, tx: &'a mut W, record: &'a Record) -> Pending<'a, bool>;
    fn cli_object<'a>(&'a self, tx: &'a mut W, key: &'a str) -> Pending<'a, bool>;
    fn tool<'a>(&'a self, tx: &'a mut R, id: &'a str) -> Pending<'a, Option<Tool>>;
    fn snapshot<'a>(
        &'a self,
        tx: &'a mut R,
        bot: Option<&'a str>,
        path: &'a str,
    ) -> Pending<'a, Option<Snapshot>>;
}
pub trait Authorization: Send + Sync {
    fn recheck<'a>(&'a self, ctx: &'a WorkspaceContext, call: &'a Call) -> Pending<'a, ()>;
}

#[derive(PartialEq, Debug)]
pub enum Range {
    Full,
    Invalid,
    Part(u64, u64),
}
pub fn byte_range(header: Option<&str>, len: u64) -> Range {
    let Some(spec) = header
        .and_then(|s| s.trim().strip_prefix("bytes="))
        .map(str::trim)
    else {
        return Range::Full;
    };
    if spec.contains(',') {
        return Range::Full;
    }
    let Some((a, b)) = spec.split_once('-') else {
        return Range::Invalid;
    };
    if len == 0 || !a.bytes().chain(b.bytes()).all(|c| c.is_ascii_digit()) {
        return Range::Invalid;
    }
    if a.is_empty() {
        return match b.parse::<u64>() {
            Ok(n @ 1..=9007199254740991) => Range::Part(len.saturating_sub(n), len - 1),
            _ => Range::Invalid,
        };
    }
    let Ok(start) = a.parse::<u64>() else {
        return Range::Invalid;
    };
    let end = b.parse::<u64>().unwrap_or(len - 1).min(len - 1);
    if start > end || start > 9007199254740991 {
        Range::Invalid
    } else {
        Range::Part(start, end)
    }
}
pub fn required(v: &Value, field: &str, max: usize) -> Result<String> {
    text(v[field].as_str(), max)
}
