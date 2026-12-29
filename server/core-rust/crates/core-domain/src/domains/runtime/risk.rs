//! Effect classifier ported from `server/personal-os/risk.ts`.
//! Classifies shell commands, connector calls, and destructive actions so
//! `standard` approval mode enforces the same fine-grained risk gates as Node.
use crate::{Result, domains::conversations::invalid};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

const ORDINARY_COMMANDS: &[&str] = &[
    "get-location",
    "get-date",
    "get-childitem",
    "get-content",
    "get-item",
    "get-computerinfo",
    "get-process",
    "get-service",
    "get-volume",
    "test-path",
    "resolve-path",
    "convert-path",
    "select-string",
    "measure-object",
    "write-output",
    "echo",
    "pwd",
    "ls",
    "dir",
    "cat",
    "whoami",
    "hostname",
    "uname",
    "head",
    "tail",
    "wc",
    "stat",
    "select-object",
    "where-object",
    "sort-object",
    "format-list",
    "format-table",
    "printf",
    "rg",
    "grep",
    "findstr",
    "set-content",
    "add-content",
    "out-file",
    "mkdir",
    "touch",
    "start-sleep",
    "sleep",
];

static MASK_QUOTES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"'[^']*'|"[^"$`]*""#).expect("constant"));
static DYNAMIC_SOURCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[$`&]|(?-u:\b)(?:python[0-9]*|node|powershell|pwsh|cmd|sh|bash|eval|invoke-expression|iex)(?-u:\b)")
        .expect("constant")
});
static DANGEROUS_WORDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[^A-Za-z0-9_-])(?:remove-item|clear-content|clear-item|rm|rmdir|rd|del|erase|unlink|truncate|shred|format-volume|format|diskpart|mkfs|shutdown|restart-computer|stop-computer|send-mailmessage|sendmail|chmod|chown|set-acl|set-executionpolicy|set-mppreference|disable-netfirewallrule|reg\s+(?:add|delete)|git\s+(?:push|clean|reset\s+--hard)|(?:npm|pnpm|yarn|pip|pip3|brew|apt|apt-get|winget|choco)\s+(?:install|add|remove|uninstall)|(?:os|fs|shutil)\.(?:remove|unlink|rmdir|rmtree|rmSync|unlinkSync))(?:$|[^A-Za-z0-9_-])",
    )
    .expect("constant")
});
static HTTP_CLIENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?-u:\b)(?:curl|wget|invoke-restmethod|invoke-webrequest)(?-u:\b)")
        .expect("constant")
});
static HTTP_MUTATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:--data(?:-[A-Za-z0-9_]+)?(?-u:\b)|--upload-file(?-u:\b)|\s-d(?:\s|=)|\s-T\s|(?:-X\s*|--request[=\s]+|-method\s+)(?:POST|PUT|PATCH|DELETE)(?-u:\b))",
    )
    .expect("constant")
});
static WRITES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:>|(?-u:\b)(?:set-content|add-content|out-file|new-item|tee|cp|copy|copy-item|mv|move-item|writefile|writefilesync|write_text|write_bytes)(?-u:\b))",
    )
    .expect("constant")
});
static IMPORTANT_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:\.env(?:(?-u:\b)|\.)|\.ssh(?-u:\b)|\.aws(?-u:\b)|\.git[\\/]|id_rsa(?-u:\b)|id_ed25519(?-u:\b)|credentials(?-u:\b)|[\\/]etc[\\/]|[\\/]windows[\\/]|(?-u:\b)(?:package(?:-lock)?\.json|pnpm-lock\.yaml|core\.db|backend\.json|authorized_keys|config\.(?:json|ya?ml|toml))(?-u:\b))",
    )
    .expect("constant")
});
static PART_SPLIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[;|&\r\n]+").expect("constant"));
static NEW_ITEM_TYPE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)-itemtype\s+(?:file|directory)(?-u:\b)").expect("constant"));
static REGISTRY_HIVE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?-u:\b)hklm:|(?-u:\b)hkcu:").expect("constant"));
static CAMEL_SPLIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([a-z])([A-Z])").expect("constant"));
static DANGEROUS_VERB: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[^a-z])(?:delete|remove|drop|truncate|destroy|send|publish|post|pay|payment|purchase|transfer|checkout|charge|refund|install|uninstall)(?:$|[^a-z])",
    )
    .expect("constant")
});
static READ_VERB: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[^a-z])(?:get|read|list|search|fetch|query|lookup|count|describe)(?:$|[^a-z])",
    )
    .expect("constant")
});
static DANGEROUS_SQL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|;)\s*(?:delete\s+from|drop\s+(?:table|database)|truncate\s+table|update\s+\S+\s+set)(?-u:\b)",
    )
    .expect("constant")
});

/// Returns `true` if a shell command requires approval in `standard` mode.
/// `assessed_ordinary` mirrors `args.risk === "standard"` and never overrides
/// recognized dangerous commands, mutating HTTP requests, or writes to
/// important paths.
pub fn command_needs_approval(command: &str, assessed_ordinary: bool) -> bool {
    if command.trim().is_empty() || command.contains('\0') {
        return true;
    }
    let masked = MASK_QUOTES.replace_all(command, " VALUE ");
    // Don't confuse quoted document text / search terms with executed commands.
    // Keep embedded interpreter source, substitutions and indirect invocations.
    let source: &str = if DYNAMIC_SOURCE.is_match(&masked) {
        command
    } else {
        &masked
    };
    if DANGEROUS_WORDS.is_match(source) {
        return true;
    }
    if HTTP_CLIENT.is_match(source) && HTTP_MUTATION.is_match(command) {
        return true;
    }
    if WRITES.is_match(command) && IMPORTANT_PATH.is_match(command) {
        return true;
    }
    // Complex ordinary scripts can be assessed without asking the user. The
    // standard flag does not override recognized dangerous effects above.
    if assessed_ordinary {
        return false;
    }
    if masked
        .chars()
        .any(|c| matches!(c, '"' | '\'' | '`' | '$' | '(' | ')' | '{' | '}'))
    {
        return true;
    }
    PART_SPLIT.split(&masked).any(|part| {
        let mut words = part.split_whitespace();
        let Some(first) = words.next() else {
            return false;
        };
        let name = first.to_ascii_lowercase();
        if name == "git" {
            let sub = words.next().unwrap_or("");
            return !matches!(
                sub,
                "status" | "diff" | "log" | "show" | "ls-files" | "rev-parse"
            );
        }
        if name == "new-item" {
            return !NEW_ITEM_TYPE.is_match(part) || REGISTRY_HIVE.is_match(command);
        }
        !ORDINARY_COMMANDS.contains(&name.as_str())
    })
}

/// Returns `true` if a `connector.call` requires approval in `standard` mode.
/// Catalog annotations (`destructiveHint` / `readOnlyHint`) come from the
/// stored connector tool metadata, never from caller-supplied `args`.
pub fn connector_needs_approval(args: &Value, tool: Option<&Value>) -> bool {
    let parameters = args.get("parameters").and_then(Value::as_object);
    let raw_name = args["tool"].as_str().unwrap_or_default();
    let name = CAMEL_SPLIT.replace_all(raw_name, "$1 $2");
    let read = READ_VERB.find(&name);
    let danger = DANGEROUS_VERB.find(&name);
    // Catalog annotations are hints, not authority; conflicting effects win.
    if let Some(d) = danger
        && read.is_none_or(|r| d.start() < r.start())
    {
        return true;
    }
    if let Some(params) = parameters {
        if ["action", "operation", "method"].iter().any(|k| {
            params
                .get(*k)
                .and_then(Value::as_str)
                .is_some_and(|v| DANGEROUS_VERB.is_match(v))
        }) {
            return true;
        }
        if ["sql", "query"].iter().any(|k| {
            params
                .get(*k)
                .and_then(Value::as_str)
                .is_some_and(|v| DANGEROUS_SQL.is_match(v))
        }) {
            return true;
        }
        if let Some(command) = params.get("command").and_then(Value::as_str)
            && command_needs_approval(command, args["risk"] == "standard")
        {
            return true;
        }
    }
    if let Some(annotations) = tool.and_then(|t| t.get("annotations")) {
        if annotations["destructiveHint"] == true {
            return true;
        }
        if annotations["readOnlyHint"] == true {
            return false;
        }
    }
    args["risk"] != "standard"
}

/// Validates optional `risk` / `riskReason` markers and classifies whether an
/// action has a dangerous effect under `server/personal-os/risk.ts`.
pub fn dangerous_effect(args: &Value, connector_tool: Option<&Value>) -> Result<bool> {
    if let Some(risk) = args.get("risk").filter(|v| !v.is_null())
        && !matches!(risk.as_str(), Some("standard" | "dangerous"))
    {
        return Err(invalid("操作风险标记无效"));
    }
    if let Some(reason) = args.get("riskReason").filter(|v| !v.is_null())
        && reason
            .as_str()
            .is_none_or(|s| s.encode_utf16().count() > 500)
    {
        return Err(invalid("操作风险说明无效"));
    }
    let action = args["action"].as_str().unwrap_or_default();
    if args["risk"] == "dangerous"
        && matches!(action, "device.exec" | "device.computer" | "connector.call")
    {
        return Ok(true);
    }
    // Driving a coding CLI on the user's computer is always the user's call, whatever the assistant marks the risk as.
    if matches!(action, "cli.start" | "cli.send" | "cli.interrupt") {
        return Ok(true);
    }
    if action == "connector.call" {
        return Ok(connector_needs_approval(args, connector_tool));
    }
    if action == "device.exec" {
        return Ok(command_needs_approval(
            args["command"].as_str().unwrap_or_default(),
            args["risk"] == "standard",
        ));
    }
    // Creating or rewriting an Agent changes who can act and what they are told, so the user confirms it.
    Ok(matches!(
        action,
        "skill.delete"
            | "memory.delete"
            | "memory.forget"
            | "secret.delete"
            | "agent.create"
            | "agent.update"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn all_regex_constants_compile_without_panic() {
        for re in [
            &*MASK_QUOTES,
            &*DYNAMIC_SOURCE,
            &*DANGEROUS_WORDS,
            &*HTTP_CLIENT,
            &*HTTP_MUTATION,
            &*WRITES,
            &*IMPORTANT_PATH,
            &*PART_SPLIT,
            &*NEW_ITEM_TYPE,
            &*REGISTRY_HIVE,
            &*CAMEL_SPLIT,
            &*DANGEROUS_VERB,
            &*READ_VERB,
            &*DANGEROUS_SQL,
        ] {
            assert!(!re.as_str().is_empty());
        }
        assert!(DANGEROUS_WORDS.is_match("中文 rm -rf tmp"));
        assert!(DANGEROUS_SQL.is_match("UPDATE 用户表 SET name='x'"));
        assert!(HTTP_CLIENT.is_match("中文curl https://example.test"));
        assert!(DANGEROUS_VERB.is_match("中文delete_file"));
        assert!(READ_VERB.is_match("中文get_item"));
    }

    #[test]
    fn literal_device_observations_and_ordinary_scripts_bypass_blanket_approval() {
        for command in [
            "Get-Location",
            r"Get-ChildItem -LiteralPath 'C:\My Files'",
            "Get-Content -LiteralPath paper.txt",
            "whoami",
            "ls -la",
            "echo synthetic",
            "Set-Content report.md updated",
            "echo ok > marker.txt",
            "Add-Content notes.md more; Get-Content notes.md",
            "Get-Content paper.txt | Select-Object -First 10",
            "git status --short",
            "rg -n hello src",
            "rg 'Remove-Item' src",
            "Set-Content report.md 'How to remove old files'",
            "New-Item -ItemType Directory drafts",
            "Get-Content paper.txt -OutVariable result",
        ] {
            assert!(!command_needs_approval(command, false), "{command}");
        }
        assert!(
            !dangerous_effect(
                &json!({"action": "device.exec", "command": "python make_report.py", "risk": "standard"}),
                None
            )
            .unwrap()
        );
        assert!(command_needs_approval("python unknown.py", false));
        assert!(command_needs_approval("Get-Content 'unterminated", false));
    }

    #[test]
    fn destructive_commands_and_important_writes_stay_gated_even_with_standard() {
        for command in [
            "Get-Location; Remove-Item important.txt",
            "echo $(Remove-Item important.txt)",
            "cat paper.txt | rm -rf backups",
            "Get-Content paper.txt\nRemove-Item important.txt",
            "Set-Content .env replaced",
            "echo replaced > config.json",
            "git push origin main",
            "Send-MailMessage -To test@example.test",
            "curl -X POST https://example.test/messages -d message",
            "python -c 'import os; os.remove(123)'",
        ] {
            assert!(
                dangerous_effect(
                    &json!({"action": "device.exec", "command": command, "risk": "standard"}),
                    None
                )
                .unwrap(),
                "{command}"
            );
        }
        assert!(
            dangerous_effect(
                &json!({"action": "device.exec", "command": "Set-Content unique-original.md replaced", "risk": "dangerous"}),
                None
            )
            .unwrap()
        );
    }

    #[test]
    fn connector_annotations_never_override_dangerous_effects() {
        let read_tool = json!({"name": "search", "annotations": {"readOnlyHint": true}});
        assert!(
            !dangerous_effect(
                &json!({"action": "connector.call", "tool": "search"}),
                Some(&read_tool)
            )
            .unwrap()
        );
        assert!(
            !dangerous_effect(
                &json!({"action": "connector.call", "tool": "search", "parameters": {"query": "how to delete a file"}}),
                Some(&read_tool)
            )
            .unwrap()
        );
        assert!(
            !dangerous_effect(
                &json!({"action": "connector.call", "tool": "get_payment"}),
                Some(&read_tool)
            )
            .unwrap()
        );
        assert!(
            !dangerous_effect(
                &json!({"action": "connector.call", "tool": "execute_query", "parameters": {"sql": "SELECT * FROM notes"}}),
                Some(&read_tool)
            )
            .unwrap()
        );
        assert!(
            dangerous_effect(
                &json!({"action": "connector.call", "tool": "execute_query", "parameters": {"sql": "DELETE FROM notes"}, "risk": "standard"}),
                Some(&read_tool)
            )
            .unwrap()
        );
        assert!(
            dangerous_effect(
                &json!({"action": "connector.call", "tool": "shell", "parameters": {"command": "rm document.md"}, "risk": "standard"}),
                Some(&read_tool)
            )
            .unwrap()
        );
        assert!(
            dangerous_effect(
                &json!({"action": "connector.call", "tool": "search", "risk": "dangerous"}),
                Some(&read_tool)
            )
            .unwrap()
        );
        for name in [
            "delete_file",
            "send_message",
            "sendEmail",
            "make_payment",
            "publish_post",
        ] {
            let mut t = read_tool.clone();
            t["name"] = json!(name);
            assert!(
                dangerous_effect(
                    &json!({"action": "connector.call", "tool": name, "risk": "standard"}),
                    Some(&t)
                )
                .unwrap(),
                "{name}"
            );
        }
        assert!(
            dangerous_effect(
                &json!({"action": "connector.call", "tool": "search", "parameters": {"operation": "delete"}}),
                Some(&read_tool)
            )
            .unwrap()
        );
        let destructive = json!({"name": "search", "annotations": {"readOnlyHint": true, "destructiveHint": true}});
        assert!(
            dangerous_effect(
                &json!({"action": "connector.call", "tool": "search"}),
                Some(&destructive)
            )
            .unwrap()
        );
        assert!(
            dangerous_effect(
                &json!({"action": "connector.call", "tool": "unknown", "annotations": {"readOnlyHint": true}}),
                None
            )
            .unwrap()
        );
        assert!(
            !dangerous_effect(
                &json!({"action": "connector.call", "tool": "search", "risk": "standard"}),
                None
            )
            .unwrap()
        );
        assert!(
            !dangerous_effect(
                &json!({"action": "connector.call", "tool": "save_document", "risk": "standard"}),
                None
            )
            .unwrap()
        );
        assert!(
            dangerous_effect(
                &json!({"action": "connector.call", "risk": "invalid"}),
                None
            )
            .is_err()
        );
    }

    #[test]
    fn cli_agent_memory_and_computer_risk_classification() {
        for action in [
            "cli.start",
            "cli.send",
            "cli.interrupt",
            "agent.create",
            "agent.update",
            "memory.delete",
            "memory.forget",
            "skill.delete",
            "secret.delete",
        ] {
            assert!(
                dangerous_effect(&json!({"action": action, "risk": "standard"}), None).unwrap(),
                "{action}"
            );
        }
        assert!(
            !dangerous_effect(
                &json!({"action": "device.computer", "operation": "click"}),
                None
            )
            .unwrap()
        );
        assert!(
            dangerous_effect(
                &json!({"action": "device.computer", "operation": "click", "risk": "dangerous", "riskReason": "确认付款"}),
                None
            )
            .unwrap()
        );
        assert!(
            !dangerous_effect(
                &json!({"action": "agent.delegate", "risk": "dangerous"}),
                None
            )
            .unwrap()
        );
        assert!(
            dangerous_effect(
                &json!({"action": "device.computer", "risk": "auto-approve"}),
                None
            )
            .is_err()
        );
    }
}
