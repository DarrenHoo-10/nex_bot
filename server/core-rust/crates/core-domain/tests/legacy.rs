use core_domain::{CoreError, error::cli_error};
use core_wire::public::{CliErrorCode, NicknameQuota, QuotaWindow, RouteId};
use serde_json::{json, to_value};

#[test]
fn all_cli_codes_have_legacy_status_and_text() -> serde_json::Result<()> {
    for (name, status, message) in [
        ("disabled", 409, "Agent 会话已关闭"),
        ("paused", 409, "本机控制已暂停"),
        ("hc_unavailable", 409, "终端组件不可用"),
        ("hc_version", 409, "终端组件版本不符"),
        ("cli_missing", 409, "找不到所选运行工具"),
        ("cwd_missing", 400, "工作目录不存在"),
        ("not_found", 404, "会话不存在"),
        (
            "not_in_terminal",
            409,
            "会话正在电脑其他窗口打开，关闭后可继续",
        ),
        ("stopped", 409, "会话已停止"),
        ("open_elsewhere", 409, "这个会话正在电脑上运行"),
        ("read_only", 409, "只看，不能输入"),
        ("too_large", 413, "内容太长"),
        ("invalid", 400, "参数不合法"),
        ("busy", 409, "上一个操作还没完成"),
        ("turn_changed", 409, "目标轮次已经结束"),
        ("conflict", 409, "内容已被另一端修改，请刷新后重试"),
        ("device_offline", 409, "电脑离线"),
        ("unknown", 409, "结果未知"),
    ] {
        let code: CliErrorCode = serde_json::from_value(json!(name))?;
        let error = cli_error(code, name);
        assert_eq!(error.status, status);
        assert_eq!(to_value(error)?, json!({"error": message, "code": name}));
    }
    Ok(())
}

#[test]
fn device_copy_is_filtered_and_only_busy_can_carry_switch_signals() {
    use CliErrorCode::{Busy, Invalid};
    assert_eq!(
        cli_error(Busy, "handoff_start_unknown:a-7").message,
        "handoff_start_unknown:a-7"
    );
    assert_eq!(cli_error(Invalid, "session_busy").message, "参数不合法");
    assert_eq!(
        cli_error(Busy, "handoff_start_unknown:/etc/a").message,
        "上一个操作还没完成"
    );
    assert_eq!(cli_error(Invalid, "  目录无效 ").message, "目录无效");
    for message in [
        "拒绝 Bearer x",
        "请求失败 SELECT x FROM y",
        "异常 /home/a",
        "请求失败 token: value",
    ] {
        assert_eq!(cli_error(Invalid, message).message, "参数不合法");
    }
    assert_eq!(
        cli_error(Invalid, "gateway timeout").message,
        "服务响应超时，请稍后重试"
    );
    assert_eq!(
        cli_error(Invalid, &"字".repeat(210))
            .message
            .chars()
            .count(),
        200
    );
}

#[test]
fn json_failure_paths_match_final_response_not_throw_site() -> serde_json::Result<()> {
    let route = RouteId::UNKNOWN;
    let cases = [
        (
            CoreError::Unauthorized,
            401,
            json!({"error":"登录已过期，请重新登录"}),
        ),
        (
            CoreError::Forbidden,
            403,
            json!({"error":"没有权限执行这个操作"}),
        ),
        (
            CoreError::NotFound,
            404,
            json!({"error":"当前服务版本不支持这个功能"}),
        ),
        (
            CoreError::Invalid,
            400,
            json!({"error":"请求失败，请稍后重试"}),
        ),
        (CoreError::Internal, 400, json!({"error":"请求失败"})),
        (
            CoreError::TodoConflict("待办已变化，请刷新"),
            409,
            json!({"error":"待办已变化，请刷新"}),
        ),
        (
            CoreError::Vault {
                status: 404,
                message: "密钥不存在",
                code: None,
            },
            404,
            json!({"error":"密钥不存在"}),
        ),
        (
            CoreError::Vault {
                status: 409,
                message: "密钥已变化",
                code: Some("conflict"),
            },
            409,
            json!({"error":"密钥已变化","code":"conflict"}),
        ),
        (
            CoreError::Identity {
                status: 503,
                message: "邮件暂时无法发送，请稍后重试",
                code: None,
            },
            503,
            json!({"error":"邮件暂时无法发送，请稍后重试","code":"identity_unavailable"}),
        ),
        (
            CoreError::Identity {
                status: 503,
                message: "服务正在重启",
                code: Some("restart"),
            },
            503,
            json!({"error":"服务正在重启","code":"restart"}),
        ),
        (
            CoreError::Identity {
                status: 401,
                message: "登录已失效",
                code: None,
            },
            401,
            json!({"error":"登录已失效"}),
        ),
        (
            CoreError::Legacy {
                status: 410,
                message: "「在电脑上打开」已下线，请使用远程终端并更新客户端",
                code: Some("unsupported"),
            },
            410,
            json!({"error":"「在电脑上打开」已下线，请使用远程终端并更新客户端","code":"unsupported"}),
        ),
        (
            CoreError::NicknameRateLimited(NicknameQuota {
                used: 3,
                remaining: 0,
                limit: 3,
                reset_at: None,
                window: QuotaWindow::Month,
            }),
            429,
            json!({"error":"每月最多修改 3 次昵称，本月次数已用完","code":"nickname_rate_limited","quota":{"used":3,"remaining":0,"limit":3,"resetAt":null,"window":"month"}}),
        ),
    ];
    for (error, status, body) in cases {
        let public = error.public(route);
        assert_eq!(public.status, status);
        assert_eq!(to_value(public)?, body);
    }
    Ok(())
}

#[test]
fn route_specific_overflow_errors() {
    for (route, limit, status, message, code) in [
        ("/api/attachments/archive", 8_390_656, 400, "请求过大", None),
        (
            "/api/feishu/stickers/create",
            15_000_000,
            400,
            "图片不能超过 10 MB",
            None,
        ),
        (
            "/api/bots/avatars",
            15_000_000,
            400,
            "图片不能超过 10 MB",
            None,
        ),
        ("/api/groups/upload", 36_000_000, 400, "请求过大", None),
        ("/api/attachments", 36_000_000, 400, "请求过大", None),
        (
            "/api/feishu/stickers/import",
            36_000_000,
            400,
            "请求过大",
            None,
        ),
        ("/api/secrets", 64_000, 413, "请求体过大", None),
        ("/api/secret-requests/{id}", 64_000, 413, "请求体过大", None),
        (
            "/api/cli-agents/images",
            26_214_400,
            413,
            "视频不能超过 25 MB",
            Some("too_large"),
        ),
        (
            "/api/cli-agents/attach",
            8_388_608,
            413,
            "附件不能超过 8 MB",
            Some("too_large"),
        ),
        ("/api/agents/input", 256_000, 400, "请求过大", None),
    ] {
        let id = RouteId(route);
        let public = CoreError::TooLarge.public(id);
        assert_eq!(id.body_limit(), limit);
        assert_eq!(
            (public.status, public.message.as_str(), public.code),
            (status, message, code)
        );
    }
}
