use crate::zone::Zone;
use crate::{
    CoreError, Result,
    access::{Principal, WorkspaceContext},
};
use std::sync::LazyLock;
use std::time::SystemTime;

pub fn owner(ctx: &WorkspaceContext) -> Result<&str> {
    match ctx.principal() {
        Principal::User(id) if id == "local-owner" => Ok(id),
        _ => Err(CoreError::Legacy {
            status: 403,
            message: "此账号没有管理待办的权限".into(),
            code: None,
        }),
    }
}

pub fn today(now: SystemTime) -> Result<String> {
    // Match the workspace calendar in todos.ts even on a different Core host.
    static CALENDAR: LazyLock<Result<Zone>> = LazyLock::new(|| Zone::parse("Asia/Shanghai"));
    let ms = time::OffsetDateTime::from(now)
        .unix_timestamp_nanos()
        .div_euclid(1_000_000);
    Ok(CALENDAR
        .as_ref()
        .map_err(|_| CoreError::Internal)?
        .local_date(i64::try_from(ms).map_err(|_| CoreError::Invalid)?)?
        .to_string())
}
#[test]
fn workspace_date_tracks_shanghai_midnight_including_historical_dst() {
    use std::time::{Duration, UNIX_EPOCH};
    for (start, day) in [(646844400_u64, "1990-07-02"), (1767196800, "2026-01-01")] {
        let midnight = UNIX_EPOCH + Duration::from_secs(start);
        assert_eq!(today(midnight).expect("date"), day);
        assert_ne!(
            today(midnight - Duration::from_millis(1)).expect("date"),
            day
        );
    }
}
mod commands;
pub use commands::*;

pub mod nex;
