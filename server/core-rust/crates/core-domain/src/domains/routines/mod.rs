pub use crate::zone::{Zone, next_daily};
use crate::{
    CoreError, Result,
    access::{Principal, WorkspaceContext},
    domains::todos::{Pending, invalid},
    error::task_failure,
};
use serde_json::Value;
pub const DUE: &str = "routines.due";
pub const MISSED: &str = "已超过允许迟到时间";
pub const MODIFIED: &str = "例行任务已修改，请刷新";
pub const MISSING: &str = "执行记录不存在或已遗忘";
pub const DAY: i64 = 86_400_000;
pub fn trusted(ctx: &WorkspaceContext) -> Result<()> {
    if matches!(ctx.principal(), Principal::Job(_))
        || matches!(ctx.principal(),Principal::User(id) if id=="local-owner"&&ctx.session().is_some())
    {
        Ok(())
    } else {
        Err(CoreError::Forbidden)
    }
}
pub fn integer(v: &Value) -> Option<i64> {
    let n = match v {
        Value::String(s) => s.trim().parse().ok()?,
        v => v.as_f64()?,
    };
    (n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.).then_some(n as i64)
}
pub fn grace(kind: &str, interval: Option<i64>) -> i64 {
    match kind {
        "reminder" => 300000,
        "monitor" => interval.unwrap_or(900000).min(900000),
        "report" => 43200000,
        _ => 1800000,
    }
}
pub fn minute(local: &str) -> Result<()> {
    let b = local.as_bytes();
    if b.len() == 5
        && b[2] == b':'
        && [0, 1, 3, 4].iter().all(|&i| b[i].is_ascii_digit())
        && &local[..2] <= "23"
        && b[3] < b'6'
    {
        return Ok(());
    }
    Err(invalid("每日时间须为 HH:mm"))
}
pub fn failure(s: &str) -> String {
    if s.contains("fetch failed") {
        "模型连接异常".into()
    } else {
        task_failure(s)
    }
}
pub fn retry_delay(attempt: i64) -> i64 {
    15000 << ((attempt - 1).clamp(0, 4))
}
pub struct Evidence {
    pub has_run: bool,
    pub delegated: bool,
    pub tools: Vec<String>,
}
impl Evidence {
    pub fn retryable(&self, raw: &str) -> bool {
        !self.delegated
            && !raw.trim().is_empty()
            && matches!(
                failure(raw.trim()).as_str(),
                "模型连接异常"
                    | "模型服务暂时繁忙，请稍后再试。"
                    | "服务响应超时，请稍后重试"
                    | "请求太频繁，请稍后再试。"
                    | "网络连接失败，请检查网络后重试"
            )
            && self.tools.iter().all(|t| {
                matches!(
                    t.as_str(),
                    "tool.search"
                        | "memory.search"
                        | "memory.read"
                        | "secret.list"
                        | "agent.directory"
                        | "todo.list"
                        | "routine.list"
                        | "device.inventory"
                        | "device.info"
                        | "device.list"
                        | "device.read"
                        | "skill.list"
                        | "skill.read"
                        | "connector.list"
                        | "connector.tools"
                        | "attachment.read"
                        | "image.models"
                        | "job.list"
                        | "cli.list"
                        | "cli.status"
                        | "cli.read"
                        | "web.fetch"
                )
            })
    }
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
/// D06/D08 read the actual local bot, model availability, task links and worker facts.
/// start registers the stable source and task in this transaction, never starts a process here.
/// report deduplicates routine-report:task and legacy answer/error keys, ignoring forgotten tasks.
pub trait Runtime<T>: Send + Sync {
    fn ensure<'a>(&'a self, tx: &'a mut T, bot: &'a str) -> Pending<'a, ()>;
    fn start<'a>(&'a self, tx: &'a mut T, work: Work<'a>) -> Pending<'a, Admission>;
    fn evidence<'a>(&'a self, tx: &'a mut T, task: &'a str) -> Pending<'a, Evidence>;
    fn cancel<'a>(&'a self, tx: &'a mut T, task: &'a str, reason: &'static str) -> Pending<'a, ()>;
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
pub struct Cursor {
    pub id: String,
    pub version: i64,
    pub due: Option<i64>,
    pub enabled: bool,
}
pub struct Cutover {
    pub wid: uuid::Uuid,
    pub cut_epoch: u64,
    pub authority_epoch: i64,
    pub frozen_at: i64,
    pub unsettled: bool,
    pub skipped: Vec<(String, String, i64)>,
    pub cursors: Vec<Cursor>,
    pub consumed: Vec<(String, i64)>,
    pub manual_ids: Vec<(String, String, i64)>,
}

#[cfg(test)]
mod calendar_tests {
    use super::*;
    #[test]
    fn imported_deadlines_keep_their_calendar_date_when_tzdata_changes() {
        // Old Node/2026b cursors and 2026c wall times differ in opposite directions.
        for (name, after, imported, next) in [
            (
                "Africa/Casablanca",
                1792069200000,
                1792137600000,
                1792141200000,
            ),
            (
                "America/Edmonton",
                1800032400000,
                1800115200000,
                1800111600000,
            ),
        ] {
            let zone = Zone::parse(name).expect("zone");
            assert_eq!(zone.next("09:00", after), Ok(next), "{name}");
            assert_eq!(zone.same_day(imported, next), Ok(true), "{name}");
            assert_eq!(zone.wall(next).expect("scheduled time").hour(), 9);
        }
    }

    #[test]
    fn node_offsets_and_folds() {
        assert_eq!(jiff_tzdb::VERSION, Some("2026c"));
        // Unchanged nextDaily samples from origin/dev routines.ts, Node 24 ICU 78.3.
        for (zone, after, next) in [
            ("America/Havana", 1800032400000, 1800108000000),
            ("asia/shanghai", 1800032400000, 1800061200000),
            ("+08:00", 1800032400000, 1800061200000),
            ("-05:00", 1800032400000, 1800108000000),
            ("Australia/Lord_Howe", 1800032400000, 1800050400000),
            ("Pacific/Chatham", 1800032400000, 1800040500000),
            ("Europe/London", 1800032400000, 1800090000000),
        ] {
            assert_eq!(
                next_daily("09:00", zone, after).expect(zone),
                next,
                "{zone}"
            );
        }
        for bad in [
            "Factory",
            "localtime",
            "right/UTC",
            "posix/UTC",
            "+24:00",
            "UTC+8",
            "-00:60",
        ] {
            assert!(Zone::parse(bad).is_err(), "{bad}");
        }
        for ok in [
            "PST",
            "SystemV/AST4",
            "SystemV/EST5EDT",
            "-05",
            "−0315",
            "+23:59",
            "Asia/Kolkata",
        ] {
            assert!(Zone::parse(ok).is_ok(), "{ok}");
        }
    }
}
