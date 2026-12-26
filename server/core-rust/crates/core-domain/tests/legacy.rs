use core_domain::{CoreError, error::cli_error};
use core_wire::public::{CliErrorCode, NicknameQuota, QuotaWindow};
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
            CoreError::TodoConflict("待办已变化，请刷新".into()),
            409,
            json!({"error":"待办已变化，请刷新"}),
        ),
        (
            CoreError::Vault {
                status: 404,
                message: "密钥不存在".into(),
                code: None,
            },
            404,
            json!({"error":"密钥不存在"}),
        ),
        (
            CoreError::Vault {
                status: 409,
                message: "密钥已变化".into(),
                code: Some("conflict"),
            },
            409,
            json!({"error":"密钥已变化","code":"conflict"}),
        ),
        (
            CoreError::Identity {
                status: 503,
                message: "邮件暂时无法发送，请稍后重试".into(),
                code: None,
            },
            503,
            json!({"error":"邮件暂时无法发送，请稍后重试","code":"identity_unavailable"}),
        ),
        (
            CoreError::Identity {
                status: 503,
                message: "服务正在重启".into(),
                code: Some("restart"),
            },
            503,
            json!({"error":"服务正在重启","code":"restart"}),
        ),
        (
            CoreError::Identity {
                status: 401,
                message: "登录已失效".into(),
                code: None,
            },
            401,
            json!({"error":"登录已失效"}),
        ),
        (
            CoreError::Legacy {
                status: 410,
                message: "「在电脑上打开」已下线，请使用远程终端并更新客户端".into(),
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
        let public = error.public();
        assert_eq!(public.status, status);
        assert_eq!(to_value(public)?, body);
    }
    Ok(())
}

#[test]
fn dynamic_copy_is_filtered_and_keeps_control_signals() {
    let id = String::from("a-7");
    for (error, status, message) in [
        (
            CoreError::Cli {
                code: CliErrorCode::Busy,
                message: format!("handoff_start_unknown:{id}").into(),
            },
            409,
            "handoff_start_unknown:a-7",
        ),
        (
            CoreError::Cli {
                code: CliErrorCode::Invalid,
                message: "模型或推理强度不可用".into(),
            },
            400,
            "模型或推理强度不可用",
        ),
        (
            CoreError::Vault {
                status: 409,
                code: Some("duplicate_scene"),
                message: format!("已有同名场景 {id}").into(),
            },
            409,
            "已有同名场景 a-7",
        ),
        (
            CoreError::Legacy {
                status: 400,
                code: None,
                message: format!("异常 token: {id}").into(),
            },
            400,
            "请求失败，请稍后重试",
        ),
        (CoreError::InputMismatch, 400, "同一消息 ID 的内容不同"),
        (CoreError::Conflict, 409, "请求失败，请稍后重试"),
    ] {
        let public = error.public();
        assert_eq!((public.status, public.message.as_str()), (status, message));
    }
}
