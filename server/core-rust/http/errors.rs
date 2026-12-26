//! Route renderers receive only classified failures. Handlers returning a
//! response directly keep their own status, headers and bytes.
use super::{legacy, public_error};
use axum::response::Response;
use core_domain::{CoreError, error::cli_error};
use core_wire::public::{CliErrorCode, LegacyResponse};

pub fn api(error: CoreError) -> Response {
    public_error(error.public())
}

fn message(status: u16, message: &'static str, code: Option<&'static str>) -> Response {
    api(CoreError::Legacy {
        status,
        message: message.into(),
        code,
    })
}

pub fn cli(error: CoreError) -> Response {
    use CliErrorCode as Cli;
    let code = match error {
        CoreError::Forbidden => return message(403, "此账号没有使用 Agent 会话的权限", None),
        CoreError::NotFound => Cli::NotFound,
        CoreError::Conflict => Cli::Conflict,
        CoreError::Invalid => Cli::Invalid,
        CoreError::UnknownEffect | CoreError::Timeout => Cli::Unknown,
        // Device contention arrives as CoreError::Cli { code: Cli::Busy, .. } (409).
        // Store pressure must retain the generic service-unavailable response.
        other => return api(other),
    };
    public_error(cli_error(code, ""))
}

pub fn cli_image(error: CoreError) -> Response {
    match error {
        CoreError::NotFound => message(404, "图片不存在", None),
        other => api(other),
    }
}

pub fn cli_media_upload(error: CoreError) -> Response {
    match error {
        CoreError::TooLarge => message(413, "视频不能超过 25 MB", Some("too_large")),
        other => cli(other),
    }
}

pub fn cli_attachment(error: CoreError) -> Response {
    match error {
        CoreError::TooLarge => message(413, "附件不能超过 8 MB", Some("too_large")),
        other => cli(other),
    }
}

pub fn image_upload(error: CoreError) -> Response {
    match error {
        CoreError::TooLarge => message(400, "图片不能超过 10 MB", None),
        other => api(other),
    }
}

pub fn vault(error: CoreError) -> Response {
    match error {
        CoreError::TooLarge => message(413, "请求体过大", None),
        CoreError::Invalid | CoreError::MalformedBody => message(400, "请求格式无效", None),
        CoreError::Internal => message(400, "密钥操作失败", None),
        other => api(other),
    }
}

pub fn conversation_input(error: CoreError) -> Response {
    match error {
        CoreError::InputMismatch => message(400, "消息标识已用于不同内容", None),
        other => api(other),
    }
}

pub fn topic_input(error: CoreError) -> Response {
    match error {
        CoreError::InputMismatch => message(400, "同一消息 ID 的请求不同", None),
        other => api(other),
    }
}

pub fn github(error: CoreError) -> Response {
    let (status, reason) = match error {
        CoreError::NotFound => (404, "unknown monitor"),
        CoreError::TooLarge => (413, "payload too large"),
        CoreError::Unauthorized => (401, "missing signature"),
        CoreError::Forbidden => (401, "bad signature"),
        CoreError::Invalid | CoreError::MalformedBody => (400, "bad payload"),
        _ => (400, "webhook failure"),
    };
    legacy(LegacyResponse {
        status,
        body: serde_json::json!({"accepted":false, "reason":reason}),
    })
}
