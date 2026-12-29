use crate::{
    CoreError, Result,
    access::{Principal, WorkspaceContext},
};
use serde_json::Value;
use std::pin::Pin;
mod review;
mod sensitivity;
pub use review::*;
pub use sensitivity::{app_only, excerpt, sensitive};
pub type Pending<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;
pub fn problem(status: u16, s: &'static str) -> CoreError {
    CoreError::Legacy {
        status,
        message: s.into(),
        code: None,
    }
}
pub fn invalid(s: &'static str) -> CoreError {
    problem(400, s)
}
pub fn owner(ctx: &WorkspaceContext) -> Result<&str> {
    if !matches!(ctx.principal(),Principal::User(id) if id=="local-owner") {
        return Err(CoreError::Forbidden);
    }
    ctx.session()
        .map(|s| s.id.as_str())
        .ok_or(CoreError::Unauthorized)
}
pub fn text(v: &Value, max: usize) -> Result<&str> {
    v.as_str()
        .filter(|s| !s.trim().is_empty() && s.encode_utf16().count() <= max)
        .map(str::trim)
        .ok_or_else(|| invalid("请输入有效内容（长度超出限制或为空）"))
}
pub struct Decision<'a> {
    pub id: &'a str,
    pub hash: &'a str,
    pub allow: bool,
    pub remember: bool,
    pub discuss: bool,
    pub session: &'a str,
    pub via: Via<'a>,
}
#[derive(Clone, Copy)]
pub enum Via<'a> {
    Owner,
    Channel,
    Automatic { version: i64, reason: &'a str },
}
impl<'a> Decision<'a> {
    pub fn parse(body: &'a Value, session: &'a str) -> Result<Self> {
        let bad = || invalid("审批选项无效");
        let allow = body["allow"].as_bool().ok_or_else(bad)?;
        let remember = body
            .get("remember")
            .unwrap_or(&Value::Bool(false))
            .as_bool()
            .ok_or_else(bad)?;
        if body.get("action").is_some_and(|a| a != "discuss") {
            return Err(bad());
        }
        Ok(Self {
            id: text(&body["id"], 100)?,
            hash: text(&body["hash"], 100)?,
            allow,
            remember,
            discuss: body["action"] == "discuss",
            session,
            via: Via::Owner,
        })
    }
    pub fn validate(&self) -> Result<()> {
        if matches!(self.via, Via::Automatic { .. }) && (self.remember || self.discuss) {
            return Err(invalid("自动审批只适用于本次操作"));
        }
        if self.discuss && self.allow {
            return Err(invalid("先聊两句不能同时授权"));
        }
        if self.remember && !self.allow {
            return Err(invalid("只有允许操作时才能记住授权"));
        }
        if self.session.is_empty() {
            return Err(CoreError::Unauthorized);
        }
        Ok(())
    }
    pub fn rejection(&self) -> Option<String> {
        if self.allow {
            None
        } else if self.discuss {
            Some("用户想先讨论，暂不执行，请等待用户的下一条消息。".into())
        } else if let Via::Automatic { reason, .. } = self.via {
            Some(format!("自动审批拒绝：{reason}"))
        } else {
            Some("用户拒绝".into())
        }
    }
}

pub struct Scope<'a> {
    pub action: &'a str,
    pub target: &'a str,
    pub operation: String,
}
pub fn scope(args: &Value) -> Result<Scope<'_>> {
    let action = text(&args["action"], 40)?;
    // Old approval rules use the normalized name. Keep the submitted
    // envelope intact, and never reuse an ordinary deletion rule for purge.
    let action = if action == "memory.delete" && args["purge"] == true {
        "memory.forget"
    } else {
        action
    };
    let default = |s: &Value| s.as_str().is_none_or(|s| s.trim().is_empty());
    let target = match action {
        s if s.starts_with("device.") => text(&args["deviceId"], 100)?,
        "skill.delete" => text(&args["skillId"], 80)?,
        "cli.start" => {
            if default(&args["deviceId"]) {
                "default"
            } else {
                text(&args["deviceId"], 128)?
            }
        }
        s if s.starts_with("cli.") => text(&args["key"], 400)?,
        "connector.call" => text(&args["connectorId"], 100)?,
        "agent.update" => text(&args["botId"], 100)?,
        _ => "",
    };
    let operation = match action {
        "device.computer" => text(&args["operation"], 80)?.to_string(),
        "cli.start" => format!(
            "{} {}",
            if default(&args["engine"]) {
                "default"
            } else {
                text(&args["engine"], 20)?
            },
            text(&args["cwd"], 1000)?
        ),
        "connector.call" => text(&args["tool"], 200)?.to_string(),
        _ => String::new(),
    };
    Ok(Scope {
        action,
        target,
        operation,
    })
}
pub fn rememberable(action: &str, mismatch: bool) -> Result<()> {
    match action {
        "plan.propose" => Err(invalid("计划每次单独确认，不能记住授权")),
        "user.avatar" => Err(invalid("头像修改仅可单次批准")),
        "memory.access" => Err(invalid("开放文档每次单独确认，不能记住授权")),
        _ if mismatch => Err(invalid("目标域名与密钥不符的审批不能记住")),
        _ => Ok(()),
    }
}

/// Facts locked by D08 and D04 in the caller's transaction. A missing grant is never permission.
pub struct Call {
    pub bot: String,
    pub tool: String,
    pub args: Value,
    pub argument_hash: String,
    pub policy: i64,
    pub resource: i64,
    pub live: bool,
    pub device: bool,
    pub local_snapshot: Option<i64>,
    pub local_active: Option<i64>,
    pub mismatch: bool,
    pub remember_disabled: bool,
}
impl Call {
    pub fn check(&self, choice: &Decision<'_>, policy: i64, expired: bool) -> Result<()> {
        if matches!(choice.via, Via::Automatic { .. })
            && (self.tool.starts_with("ask.") || self.tool == "memory.access")
        {
            return Err(CoreError::Forbidden);
        }
        if choice.remember && self.tool == "plan.propose" {
            return rememberable(&self.tool, false);
        }
        if self.device
            && !self.tool.starts_with("cli.")
            && (self.local_active.is_none() || self.local_active != self.local_snapshot)
        {
            return Err(invalid("设备授权已变化，请发送新的要求重新审批"));
        }
        if !self.live
            || self.argument_hash != choice.hash
            || self.policy != policy
            || expired
            || self.args["action"] != self.tool
        {
            return Err(invalid("任务、权限或审批已变化"));
        }
        if !matches!(choice.via, Via::Owner)
            && app_only(
                &self.tool,
                &self.args.to_string(),
                self.mismatch || self.remember_disabled,
            )
        {
            return Err(CoreError::Forbidden);
        }
        if choice.remember {
            rememberable(&self.tool, self.mismatch)?;
            if self.remember_disabled {
                return Err(CoreError::Forbidden);
            }
        }
        Ok(())
    }
}
/// All methods are local database operations. D08 changes tool/task state and records audit in apply.
/// The executor must consume the matching approval before dispatch, including after a restart.
pub trait Runtime<T>: Send + Sync {
    fn lock_call<'a>(&'a self, tx: &'a mut T, call: &'a str, remember: bool) -> Pending<'a, Call>;
    fn apply<'a>(&'a self, tx: &'a mut T, call: &'a str, d: &'a Decision<'a>) -> Pending<'a, ()>;
    fn expired<'a>(&'a self, tx: &'a mut T, call: &'a str) -> Pending<'a, ()>;
    fn audit<'a>(
        &'a self,
        tx: &'a mut T,
        action: &'static str,
        id: &'a str,
        details: Value,
    ) -> Pending<'a, ()>;
}
