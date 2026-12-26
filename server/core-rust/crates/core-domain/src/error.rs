use core_wire::public::{CliErrorCode, NicknameQuota, PublicError, RouteId};
use time::{OffsetDateTime, UtcOffset};

mod wording;
pub use wording::task_failure;
pub type Result<T> = std::result::Result<T, CoreError>;

/// Dynamic diagnostics, parser messages and database errors do not belong here.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CoreError {
    Unauthorized,
    Forbidden,
    NotFound,
    Conflict,
    Invalid,
    RateLimited,
    StaleFence,
    Busy,
    UnknownEffect,
    Internal,
    Timeout,
    TooLarge,
    Identity {
        status: u16,
        message: &'static str,
        code: Option<&'static str>,
    },
    Vault {
        status: u16,
        message: &'static str,
        code: Option<&'static str>,
    },
    TodoConflict(&'static str),
    NicknameRateLimited(NicknameQuota),
    Cli(CliErrorCode),
    /// Explicit, reviewed product copy for route-specific status codes.
    Legacy {
        status: u16,
        message: &'static str,
        code: Option<&'static str>,
    },
}

impl CoreError {
    // Explicit CLI responses outside the CliOpError table.
    pub const CLI_TRANSLATION_FAILED: Self = Self::Legacy {
        status: 422,
        message: "翻译失败",
        code: None,
    };
    pub const CLI_INVALID_RANGE: Self = Self::Legacy {
        status: 400,
        message: "时间范围无效",
        code: None,
    };
    pub const CLI_TOPIC_FAILED: Self = Self::Legacy {
        status: 400,
        message: "无法创建话题",
        code: Some("invalid"),
    };
    pub const CLI_OPEN_LOCAL_REMOVED: Self = Self::Legacy {
        status: 410,
        message: "「在电脑上打开」已下线，请使用远程终端并更新客户端",
        code: Some("unsupported"),
    };

    pub fn public(&self, route: RouteId) -> PublicError {
        use CliErrorCode as Cli;
        match self {
            Self::Unauthorized => failure(401, "Unauthorized", None),
            Self::Forbidden if route.is_cli() => {
                failure(403, "此账号没有使用 Agent 会话的权限", None)
            }
            Self::Forbidden => failure(403, "", None),
            Self::NotFound if route.is_cli() => cli_error(Cli::NotFound, ""),
            Self::NotFound => failure(404, "Not found", None),
            Self::Conflict if route.is_cli() => cli_error(Cli::Conflict, ""),
            Self::Conflict if route.0 == "/api/agents/input" => {
                failure(400, "同一消息 ID 的内容不同", None)
            }
            Self::Conflict => failure(409, "", None),
            Self::Invalid if route.is_cli() => cli_error(Cli::Invalid, ""),
            Self::Invalid if route.is_vault() => failure(400, "请求格式无效", None),
            Self::Invalid => failure(400, "Invalid request", None),
            Self::RateLimited => failure(429, "", None),
            Self::StaleFence => failure(503, "服务正在重启，请稍后重试", None),
            Self::Busy if route.is_cli() => cli_error(Cli::Busy, ""),
            Self::Busy => failure(503, "", None),
            Self::UnknownEffect if route.is_cli() => cli_error(Cli::Unknown, ""),
            Self::UnknownEffect => failure(400, "请求失败", None),
            Self::Internal if route.is_vault() => failure(400, "密钥操作失败", None),
            Self::Internal => failure(400, "请求失败", None),
            Self::Timeout => failure(408, "", None),
            Self::TooLarge => match route {
                RouteId::CLI_ATTACH => failure(413, "附件不能超过 8 MB", Some("too_large")),
                RouteId::CLI_IMAGES => failure(413, "视频不能超过 25 MB", Some("too_large")),
                _ if route.is_vault() => failure(413, "请求体过大", None),
                RouteId("/api/bots/avatars" | "/api/feishu/stickers/create") => {
                    failure(400, "图片不能超过 10 MB", None)
                }
                _ => failure(400, "请求过大", None),
            },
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
            Self::Cli(code) => cli_error(*code, ""),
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
