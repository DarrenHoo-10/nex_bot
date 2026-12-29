//! Keep one-use installation commands out of durable tool and history bodies.
use super::*;

pub(super) fn install_result(v: &Value) -> bool {
    v["command"].as_str().is_some_and(|s| {
        s.starts_with("curl -fsSL ")
            && s.contains("/api/client/linux/install.sh' | sh -s -- --code ")
    })
}

pub(super) fn hide_install_result(r: &mut ToolResult) {
    if install_result(&r.result) {
        r.result["command"] = json!("[一次性安装命令已隐藏]");
    }
}

impl Workspace {
    pub(super) async fn seal_install_result(
        &self,
        tx: &mut PgWrite,
        r: &mut ToolResult,
    ) -> Result<()> {
        let (task,run,generation):(String,String,i64)=get!(tx,
            "SELECT c.task_id,c.delivery_run,l.generation FROM app.tool_calls c JOIN app.run_lease l
               ON (l.wid,l.task_id,l.run_id)=(c.wid,c.task_id,c.delivery_run)
             WHERE c.wid=app.current_wid() AND c.id=$1 AND c.tool_name='device.linux_command' AND c.status='executing'",
            &r.call_id).ok_or(CoreError::Forbidden)?;
        let body = json!([
            "device.linux_command",
            tx.context().wid(),
            task,
            run,
            generation,
            r.call_id,
            r.result["expiresAt"],
            r.result["command"]
        ]);
        let sealed = self.cipher.encrypt(&body.to_string())?;
        r.result["command"] = json!({"sealedLinuxInstallation":sealed});
        Ok(())
    }
    pub(super) fn open_install_result(
        &self,
        wid: Uuid,
        run: &Run,
        call: &str,
        sealed: &str,
    ) -> Result<String> {
        let plain = self.cipher.decrypt(sealed)?;
        let value: Value = serde_json::from_str(&plain).map_err(|_| CoreError::Forbidden)?;
        if value[0] != "device.linux_command"
            || value[1] != wid.to_string()
            || value[2] != run.task.as_deref().ok_or(CoreError::Forbidden)?
            || value[3] != run.id
            || value[4] != run.generation
            || value[5] != call
            || value[6].as_i64().is_none_or(|e| e <= now())
        {
            return Err(CoreError::Forbidden);
        }
        value[7]
            .as_str()
            .map(str::to_owned)
            .ok_or(CoreError::Forbidden)
    }
}
