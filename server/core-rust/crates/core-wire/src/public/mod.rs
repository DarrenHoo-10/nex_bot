use serde::Serialize;

mod cli;
mod stream;
pub use cli::CliErrorCode;
pub use stream::*;

/// A registered template, never an untrusted URL or query.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct RouteId(pub &'static str);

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
