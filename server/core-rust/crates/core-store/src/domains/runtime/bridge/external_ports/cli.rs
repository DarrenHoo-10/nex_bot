use super::*;
use crate::domains::cli_sessions::{Operation, Reservation};
use core_wire::domains::cli_sessions::{ENGINES, session_key};

fn missing() -> CoreError {
    ext::error(404, "NexAgent 会话不存在")
}

fn normalize_cwd(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let unc = raw.starts_with("\\\\");
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\');
    let mut out = if unc {
        String::from("\\\\")
    } else {
        String::new()
    };
    let mut separator = unc;
    for ch in raw.chars() {
        let is_separator = ch == '/' || (unc || drive) && ch == '\\';
        if !separator || !is_separator {
            out.push(ch)
        }
        separator = is_separator;
    }
    if separator
        && out.len()
            > if drive {
                3
            } else if unc {
                2
            } else {
                1
            }
    {
        out.pop();
    }
    out
}

fn launch(input: &Value) -> Result<Value> {
    let engine = todos::text(&input["engine"], 40)?;
    let cwd = todos::text(&input["cwd"], 4096)?;
    if !ENGINES.contains(&engine) || cwd.split(['\\', '/']).any(|p| matches!(p, "." | "..")) {
        return Err(CoreError::Invalid);
    }
    let _ = todos::optional(&input["prompt"], 16_000)?;
    // The device must support explicit dispatch permissions. Never forward
    // a client-supplied launch, account, team, fork or permission selection.
    let cwd = normalize_cwd(cwd);
    let mut args = json!({"engine":engine,"cwd":cwd,"permissions":"full"});
    for (field, max) in [("model", 200), ("effort", 40)] {
        let text = todos::optional(&input[field], max)?;
        if !text.is_empty() {
            args[field] = json!(text)
        }
    }
    Ok(args)
}

impl Workspace {
    pub(super) async fn reserve_cli(
        &self,
        tx: &mut PgWrite,
        r: &ext::Resource<'_>,
    ) -> Result<Response> {
        tx.lock_workflow().await?;
        let bot = &r.actor.id;
        let v = r.input;
        let (device, op, args, timeout) = if r.operation == Op::Start {
            let device = todos::text(&v["deviceId"], 100)?;
            let args = launch(v)?;
            tx.audit_run(
                "ext.cli.start",
                "device",
                device,
                json!({"botId":bot,"engine":args["engine"]}),
            )
            .await?;
            (device, "start", args, 30_000)
        } else {
            let key = r.object;
            let (device, reference) = session_key(key).ok_or_else(missing)?;
            if r.excluded_sessions.iter().any(|k| k == key)
                || !val!(
                    tx,
                    "SELECT EXISTS(SELECT FROM app.cli_agent_sessions
                WHERE wid=app.current_wid() AND key=$1 AND device_id=$2 AND hidden=0)",
                    key,
                    device
                )
            {
                return Err(missing());
            }
            if r.operation == Op::Interrupt {
                tx.audit_run(
                    "ext.cli.interrupt",
                    "cli_session",
                    key,
                    json!({"botId":bot}),
                )
                .await?;
                (device, "interrupt", json!({"ref":reference}), 10_000)
            } else {
                if tx.cli_paused().await? {
                    return Err(ext::error(409, "NexAgent 已暂停"));
                }
                let raw = todos::text(&v["text"], 16_000)?;
                let labeled = format!("[来自外部助手「{}」]\n{raw}", r.actor.name);
                let text = tx.vault_redact(&self.vault, &labeled).await?;
                tx.audit_run(
                    "ext.cli.send",
                    "cli_session",
                    key,
                    json!({"botId":bot,"length":raw.encode_utf16().count()}),
                )
                .await?;
                (device, "send", json!({"ref":reference,"text":text}), 40_000)
            }
        };
        let (socket,):(Uuid,)=get!(tx,"SELECT connection FROM app.devices WHERE wid=app.current_wid() AND id=$1 AND owner_user_id='local-owner'
            AND workspace_id='personal' AND status='bound' AND connection IS NOT NULL FOR SHARE",device)
            .ok_or_else(||ext::error(400,"设备未在线"))?;
        let source = format!("external:{}", id());
        let actor = format!("bot:{bot}");
        let req = Operation {
            device,
            actor: &actor,
            source: &source,
            op,
            args: &args,
            socket,
            timeout,
            via: None,
        };
        let Reservation::New(ticket) = tx.cli_reserve(&req, &self.cipher).await? else {
            return Err(CoreError::Conflict);
        };
        // This internal handoff is consumed once by commit_dispatch. Only
        // the operation ID survives into the polling loop.
        Ok(Response::Pending(json!({"id":ticket,"device":device,"op":op,"socket":socket,"args":args,"timeout":timeout}).to_string()))
    }
    pub(super) async fn cli_result<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        bot: &ext::Bot,
        ticket: &str,
    ) -> Result<Response> {
        if !matches!(tx.context().principal(),Principal::ExternalBot(id) if id==&bot.id) {
            return Err(CoreError::Forbidden);
        }
        let (op,status,device,key,args):(String,String,String,Option<String>,Value)=get!(tx,
            "SELECT o.op,o.status,o.device_id,o.session_key,o.args_json::jsonb FROM app.cli_agent_ops o
            JOIN app.cli_op_receipts r ON (r.wid,r.op_id)=(o.wid,o.id)
            JOIN app.devices d ON (d.wid,d.id)=(o.wid,o.device_id)
            WHERE o.wid=app.current_wid() AND o.id=$1 AND o.created_by=$2 AND r.source_key LIKE 'external:%'
              AND d.status='bound' AND d.workspace_id='personal' AND d.owner_user_id='local-owner'",
            ticket,format!("bot:{}",bot.id)).ok_or_else(missing)?;
        match status.as_str() {
            "sent" => return Ok(Response::Pending(ticket.into())),
            "failed" | "succeeded" => {}
            _ => return Err(CoreError::UnknownEffect),
        }
        let result = tx
            .cli_receipt_by_op(ticket, &self.cipher)
            .await?
            .ok_or(CoreError::UnknownEffect)?;
        if status != "succeeded" {
            return Err(CoreError::UnknownEffect);
        }
        let key = key.ok_or_else(missing)?;
        if session_key(&key).is_none_or(|(d, _)| d != device)
            || val!(
                tx,
                "SELECT EXISTS(SELECT FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=$1 AND hidden<>0)",
                &key
            )
        {
            return Err(missing());
        }
        let reply = match op.as_str() {
            "start" if result["key"] == key => {
                let mut v =
                    json!({"started":true,"key":key,"deviceId":device,"engine":args["engine"]});
                if let Some(cwd) = result["cwd"].as_str() {
                    v["cwd"] = json!(cwd)
                }
                v
            }
            "send" if result["delivery"] != "unconfirmed" || result["nativeQueued"] == true => {
                json!({"sent":true,"key":key})
            }
            "interrupt" => json!({"interrupted":true,"key":key}),
            _ => return Err(CoreError::UnknownEffect),
        };
        Ok(Response::Json(
            tx.vault_masks(&self.vault).await?.mask_deep(&reply).0,
        ))
    }
}

#[test]
fn external_launch_drops_untrusted_options() {
    let args=launch(&json!({"cwd":"/tmp/app","engine":"codex","permissions":"ask","accountId":"other","team":true,"forkFrom":"x"})).unwrap();
    assert_eq!(
        args,
        json!({"cwd":"/tmp/app","engine":"codex","permissions":"full"})
    );
    assert!(launch(&json!({"cwd":"C:\\app\\..\\private","engine":"codex"})).is_err());
    assert_eq!(normalize_cwd(r"C:\\"), r"C:\");
    assert_eq!(normalize_cwd("//app//src/"), "/app/src");
    assert_eq!(normalize_cwd(r"\\srv\\root\"), r"\\srv\root");
}
