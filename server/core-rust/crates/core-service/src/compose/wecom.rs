//! D20 WeCom workspace composition installer.
use super::{WorkspaceAuth, http::AppState, wecom_live};
use core_domain::{Result as CoreResult, domains::vault::VaultKey, legacy_crypto::WorkspaceCipher};
use std::sync::Arc;

pub(super) fn install(
    state: AppState,
    auth: Arc<WorkspaceAuth>,
    key: WorkspaceCipher,
    vault: VaultKey,
) -> CoreResult<AppState> {
    wecom_live::install(state, auth, key, vault)
}
