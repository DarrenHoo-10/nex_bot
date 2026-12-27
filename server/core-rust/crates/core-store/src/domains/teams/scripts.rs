use super::*;
use core_domain::legacy_digest::hash;

fn block(script: &str) -> String {
    format!(
        "## 用户协作配置脚本\n以下由用户在「设置 → 协作」中配置，开启协作模式时优先遵守；若与下方默认角色边界或示例冲突，以此为准（不得绕过系统安全上限及高风险操作须经用户确认的要求）：\n\n{}",
        script.trim()
    )
}
// Read-only DCP commands have no writer grant. Remember just their digests
// within this process boot. A start is still marked in its business transaction.
fn observed(wid: Uuid, boot: Uuid, lead: &str, digest: &str, record: bool) -> Result<bool> {
    use std::{collections::VecDeque, sync::Mutex};
    type Script = (Uuid, Uuid, String, String);
    static SEEN: Mutex<VecDeque<Script>> = Mutex::new(VecDeque::new());
    let mut entries = SEEN.lock().map_err(|_| CoreError::Internal)?;
    let pos = entries
        .iter()
        .position(|(w, b, k, _)| *w == wid && *b == boot && k == lead);
    let same = pos.is_some_and(|i| entries[i].3 == digest);
    if record {
        if let Some(i) = pos {
            entries.remove(i);
        }
        entries.push_front((wid, boot, lead.into(), digest.into()));
        entries.truncate(500);
    }
    Ok(same)
}
fn render(script: &str, cmd: &str, result: &mut V, changed: bool) {
    if cmd == "guide" {
        let prefix = if changed {
            result["data"]["script"] = script.into();
            block(script)
        } else {
            "## 用户协作配置脚本\n（已在本会话注入且未变更，请继续沿用。）".into()
        };
        result["text"] = format!("{prefix}\n\n{}", s(result, "text").trim_start()).into();
    } else if changed {
        result["text"] = format!("{}\n\n{}", s(result, "text"), block(script)).into()
    }
}
impl PgRead {
    pub(super) async fn team_read_script(
        &mut self,
        boot: Uuid,
        lead: &str,
        cmd: &str,
        result: &mut V,
    ) -> Result<()> {
        let cfg = self.team_settings().await?;
        let script = s(&cfg, "script").trim();
        if script.is_empty() || lead.is_empty() {
            return Ok(());
        }
        let digest = hash(script);
        let persisted = one!(
            self,
            "SELECT to_jsonb(true) FROM app.cli_team_scripts WHERE wid=app.current_wid() AND lead_key=$1 AND boot=$2 AND script_hash=$3",
            lead,
            boot,
            &digest
        );
        let seen = observed(self.context().wid(), boot, lead, &digest, true)?;
        render(script, cmd, result, !seen && persisted != true);
        Ok(())
    }
}
impl PgWrite {
    // Only a digest leaves settings. Bind it to the writer boot just like the
    // previous scheduler's in-memory map, so the first post-restart call reinjects.
    pub(super) async fn team_script(
        &mut self,
        lead: &str,
        cmd: &str,
        result: &mut V,
        now: i64,
    ) -> Result<()> {
        let cfg = self.team_settings().await?;
        let script = s(&cfg, "script").trim();
        if script.is_empty() || lead.is_empty() {
            return Ok(());
        }
        let boot = self.fence().owner_boot();
        let changed=exec!(self,"INSERT INTO app.cli_team_scripts(wid,lead_key,boot,script_hash,seen_at)
 VALUES(app.current_wid(),$1,$2,$3,$4)
 ON CONFLICT(wid,lead_key) DO UPDATE SET boot=excluded.boot,script_hash=excluded.script_hash,seen_at=excluded.seen_at
 WHERE (cli_team_scripts.boot,cli_team_scripts.script_hash) IS DISTINCT FROM (excluded.boot,excluded.script_hash)",lead,boot,hash(script),now)>0;
        if changed {
            exec!(self,"DELETE FROM app.cli_team_scripts WHERE wid=app.current_wid() AND lead_key IN
 (SELECT lead_key FROM app.cli_team_scripts WHERE wid=app.current_wid() ORDER BY seen_at DESC,lead_key DESC LIMIT 1 OFFSET 500)");
        }
        let seen = observed(self.context().wid(), boot, lead, &hash(script), false)?;
        render(script, cmd, result, changed && !seen);
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_script_format() {
        assert_eq!(block("  test  "), legacy_cases()["script"])
    }
}
