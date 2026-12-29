use serde::{Deserialize, Serialize};

// shared/cli-agents.ts CLI_ERROR_TEXT and cli-agents/routes.ts STATUS.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliErrorCode {
    Disabled,
    Paused,
    HcUnavailable,
    HcVersion,
    CliMissing,
    CwdMissing,
    NotFound,
    NotInTerminal,
    Stopped,
    OpenElsewhere,
    ReadOnly,
    TooLarge,
    Invalid,
    Busy,
    TurnChanged,
    Conflict,
    DeviceOffline,
    Unknown,
}

impl CliErrorCode {
    pub fn details(self) -> (u16, &'static str, &'static str) {
        match self {
            Self::Disabled => (409, "disabled", "Agent 会话已关闭"),
            Self::Paused => (409, "paused", "本机控制已暂停"),
            Self::HcUnavailable => (409, "hc_unavailable", "终端组件不可用"),
            Self::HcVersion => (409, "hc_version", "终端组件版本不符"),
            Self::CliMissing => (409, "cli_missing", "找不到所选运行工具"),
            Self::CwdMissing => (400, "cwd_missing", "工作目录不存在"),
            Self::NotFound => (404, "not_found", "会话不存在"),
            Self::NotInTerminal => (
                409,
                "not_in_terminal",
                "会话正在电脑其他窗口打开，关闭后可继续",
            ),
            Self::Stopped => (409, "stopped", "会话已停止"),
            Self::OpenElsewhere => (409, "open_elsewhere", "这个会话正在电脑上运行"),
            Self::ReadOnly => (409, "read_only", "只看，不能输入"),
            Self::TooLarge => (413, "too_large", "内容太长"),
            Self::Invalid => (400, "invalid", "参数不合法"),
            Self::Busy => (409, "busy", "上一个操作还没完成"),
            Self::TurnChanged => (409, "turn_changed", "目标轮次已经结束"),
            Self::Conflict => (409, "conflict", "内容已被另一端修改，请刷新后重试"),
            Self::DeviceOffline => (409, "device_offline", "电脑离线"),
            Self::Unknown => (409, "unknown", "结果未知"),
        }
    }
}
