use core_wire::public::{CliErrorCode, NicknameQuota, PublicError};
use std::borrow::Cow;
use time::{OffsetDateTime, UtcOffset};

mod wording;
pub use wording::{task_failure, tool_failure};

/// Shared publicFailureText for failure fields. Do not pass successful model output here.
pub fn public_failure_text<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    wording::public_text(value, fallback)
}
pub type Result<T> = std::result::Result<T, CoreError>;

/// Dynamic diagnostics, parser messages and database errors do not belong here.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CoreError {
    Unauthorized,
    Forbidden,
    NotFound,
    /// Reusing a receipt key with a different digest is a bad request.
    InputMismatch,
    Conflict,
    Invalid,
    MalformedBody,
    RateLimited,
    StaleFence,
    /// The owning service explicitly stopped its work before commit.
    ServiceStopping,
    Busy,
    UnknownEffect,
    Internal,
    MissingService,
    Timeout,
    TooLarge,
    Identity {
        status: u16,
        message: Cow<'static, str>,
        code: Option<&'static str>,
    },
    Vault {
        status: u16,
        message: Cow<'static, str>,
        code: Option<&'static str>,
    },
    TodoConflict(Cow<'static, str>),
    NicknameRateLimited(NicknameQuota),
    Cli {
        code: CliErrorCode,
        message: Cow<'static, str>,
    },
    /// Explicit, reviewed product copy for route-specific status codes.
    Legacy {
        status: u16,
        message: Cow<'static, str>,
        code: Option<&'static str>,
    },
}

impl CoreError {
    // Explicit CLI responses outside the CliOpError table.
    pub const CLI_TRANSLATION_FAILED: Self = Self::Legacy {
        status: 422,
        message: Cow::Borrowed("翻译失败"),
        code: None,
    };
    pub const CLI_INVALID_RANGE: Self = Self::Legacy {
        status: 400,
        message: Cow::Borrowed("时间范围无效"),
        code: None,
    };
    pub const CLI_TOPIC_FAILED: Self = Self::Legacy {
        status: 400,
        message: Cow::Borrowed("无法创建话题"),
        code: Some("invalid"),
    };
    pub const CLI_OPEN_LOCAL_REMOVED: Self = Self::Legacy {
        status: 410,
        message: Cow::Borrowed("「在电脑上打开」已下线，请使用远程终端并更新客户端"),
        code: Some("unsupported"),
    };

    /// Exhaustive, desensitized error category for operational logs (never falls back to "other").
    pub fn diagnostic_category(&self) -> &'static str {
        match self {
            Self::Unauthorized => "unauthorized",
            Self::Forbidden => "forbidden",
            Self::NotFound => "not_found",
            Self::InputMismatch => "input_mismatch",
            Self::Conflict => "conflict",
            Self::Invalid => "invalid",
            Self::MalformedBody => "malformed_body",
            Self::RateLimited => "rate_limited",
            Self::StaleFence => "stale_fence",
            Self::ServiceStopping => "service_stopping",
            Self::Busy => "busy",
            Self::UnknownEffect => "unknown_effect",
            Self::Internal => "internal",
            Self::MissingService => "missing_service",
            Self::Timeout => "timeout",
            Self::TooLarge => "too_large",
            Self::Identity { .. } => "identity",
            Self::Vault { .. } => "vault",
            Self::TodoConflict(_) => "todo_conflict",
            Self::NicknameRateLimited(_) => "nickname_rate_limited",
            Self::Cli { .. } => "cli",
            Self::Legacy { status, .. } => match *status {
                400..=499 => "legacy_client_error",
                500..=599 => "legacy_server_error",
                _ => "legacy_status",
            },
        }
    }

    pub fn public(&self) -> PublicError {
        match self {
            Self::Unauthorized => failure(401, "Unauthorized", None),
            Self::Forbidden => failure(403, "", None),
            Self::NotFound => failure(404, "Not found", None),
            Self::InputMismatch => failure(400, "同一消息 ID 的内容不同", None),
            Self::Conflict => failure(409, "", None),
            Self::Invalid | Self::MalformedBody => failure(400, "Invalid request", None),
            Self::RateLimited => failure(429, "", None),
            Self::StaleFence | Self::ServiceStopping => {
                failure(503, "服务正在重启，请稍后重试", None)
            }
            Self::Busy => failure(503, "", None),
            Self::UnknownEffect | Self::Internal => failure(400, "请求失败", None),
            // A port that is not connected here. Clients may try again later.
            Self::MissingService => failure(503, "", None),
            Self::Timeout => failure(408, "", None),
            Self::TooLarge => failure(400, "请求过大", None),
            Self::Identity {
                status,
                message,
                code,
            } => failure(
                *status,
                message,
                code.or((*status == 503).then_some("identity_unavailable")),
            ),
            Self::Vault {
                status,
                message,
                code,
            }
            | Self::Legacy {
                status,
                message,
                code,
            } => failure(*status, message, *code),
            Self::TodoConflict(message) => failure(409, message, None),
            Self::NicknameRateLimited(quota) => {
                let mut message = format!("每月最多修改 {} 次昵称，本月次数已用完", quota.limit);
                // The existing Core formats the reset date in local (China) time.
                if let Some(ms) = quota.reset_at.filter(|ms| *ms > 0)
                    && let Ok(at) =
                        OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
                    && let Ok(zone) = UtcOffset::from_hms(8, 0, 0)
                    && let Some(local) = at.checked_to_offset(zone)
                {
                    message.push_str(&format!(
                        "，可在 {}月{}日 后再试",
                        local.month() as u8,
                        local.day()
                    ));
                }
                PublicError {
                    status: 429,
                    message,
                    code: Some("nickname_rate_limited"),
                    quota: Some(quota.clone()),
                }
            }
            Self::Cli { code, message } => cli_error(*code, message),
        }
    }
}

fn failure(status: u16, message: &str, code: Option<&'static str>) -> PublicError {
    let status = if (400..600).contains(&status) {
        status
    } else {
        400
    };
    PublicError {
        status,
        message: wording::public_text(message, wording::http_text(status)).into(),
        code: code.filter(|code| !code.is_empty()),
        quota: None,
    }
}

/// The device message has already been cleaned by the hub. Only allow the two
/// busy signals to bypass the normal Chinese product-copy filter.
pub fn cli_error(code: CliErrorCode, device_message: &str) -> PublicError {
    let (status, name, fallback) = code.details();
    let units: Vec<_> = device_message.trim().encode_utf16().take(200).collect();
    let own = String::from_utf16_lossy(&units);
    if code == CliErrorCode::Busy && wording::switch_signal(&own) {
        return PublicError {
            status,
            message: own,
            code: Some(name),
            quota: None,
        };
    }
    failure(status, wording::public_text(&own, fallback), Some(name))
}
