//! The signed path is selected from the operation. Neither the body nor
//! an incoming URL can redirect a service proof.
use super::*;
pub const WECOM: &str = "/internal/wecom/registry";
pub const ACTIVE: &str = "/internal/finance/active";
pub const REVOKE: &str = "/internal/finance/revoke";
pub const OWNERSHIP: &str = "/internal/finance/ownership";
pub const TRANSFER: &str = "/internal/finance/transfer";
pub const ACCEPT: &str = "/internal/finance/accept";
pub const VERIFY: &str = "/internal/finance/verify";

pub fn edge_path(path: &str) -> bool {
    matches!(path, WECOM | ACTIVE | REVOKE | OWNERSHIP | TRANSFER)
}
pub fn digest(raw: &[u8]) -> String {
    use crate::domains::identity::{hex, sha};
    hex(&sha(raw))
}
pub fn check_body(ctx: &crate::access::WorkspaceContext, body: &[u8]) -> Result<()> {
    if ctx.capabilities().contains(&digest(body)) {
        Ok(())
    } else {
        Err(CoreError::Forbidden)
    }
}
pub fn callback(salt: &str) -> Result<(&str, u64, &str)> {
    let (_, proof) = salt
        .split_once("~finance-callback~")
        .ok_or(CoreError::Forbidden)?;
    let mut fields = proof.split('~');
    let id = fields
        .next()
        .filter(|id| Uuid::parse_str(id).is_ok())
        .ok_or(CoreError::Forbidden)?;
    let version = fields
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or(CoreError::Forbidden)?;
    let digest = fields
        .next()
        .filter(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or(CoreError::Forbidden)?;
    if fields.next().is_some() {
        return Err(CoreError::Forbidden);
    }
    Ok((id, version, digest))
}
