use crate::{
    CoreError, Result,
    access::{Principal, WorkspaceContext},
};
use std::time::SystemTime;
use time::{OffsetDateTime, UtcOffset};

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
    let offset = UtcOffset::from_hms(8, 0, 0).map_err(|_| CoreError::Internal)?;
    Ok(OffsetDateTime::from(now)
        .to_offset(offset)
        .date()
        .to_string())
}
mod commands;
pub use commands::*;

pub mod nex;
