use serde::Serialize;

mod cli;
mod stream;
pub use cli::CliErrorCode;
pub use stream::*;

/// A registered template, never an untrusted URL or query.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct RouteId(pub &'static str);

impl RouteId {
    pub const UNKNOWN: Self = Self("");
    pub const CLI_ATTACH: Self = Self("/api/cli-agents/attach");
    pub const CLI_IMAGES: Self = Self("/api/cli-agents/images");

    pub fn is_cli(self) -> bool {
        self.0 == "/api/cli-agents" || self.0.starts_with("/api/cli-agents/")
    }

    pub fn is_vault(self) -> bool {
        self.0.starts_with("/api/secrets") || self.0.starts_with("/api/secret-requests/")
    }

    // http-body.ts and the separate raw readers in personal-os/index.ts.
    pub fn body_limit(self) -> usize {
        match self {
            Self::CLI_ATTACH => 8 * 1024 * 1024,
            Self::CLI_IMAGES => 25 * 1024 * 1024,
            _ if self.is_vault() => 64_000,
            Self("/api/attachments/archive") => 8 * 1024 * 1024 + 2048,
            Self("/api/groups/upload" | "/api/attachments" | "/api/feishu/stickers/import") => {
                36_000_000
            }
            Self("/api/bots/avatars" | "/api/feishu/stickers/create") => 15_000_000,
            _ => 256_000,
        }
    }
}

pub struct LegacyResponse<T> {
    pub status: u16,
    pub body: T,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NicknameQuota {
    pub used: u32,
    pub limit: u32,
    pub remaining: u32,
    pub reset_at: Option<i64>,
    pub window: QuotaWindow,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum QuotaWindow {
    Month,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PublicError {
    #[serde(skip)]
    pub status: u16,
    #[serde(rename = "error")]
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota: Option<NicknameQuota>,
}

impl From<PublicError> for LegacyResponse<PublicError> {
    fn from(body: PublicError) -> Self {
        Self {
            status: body.status,
            body,
        }
    }
}
