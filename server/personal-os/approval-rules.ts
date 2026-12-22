import { id, now, text, type CoreStore } from "./store.ts";
import { Vault } from "./vault.ts";
import { opensDocument } from "./memory-shares.ts";

const DISPLAY_REF_RE = /\{\{secret:(sec_[a-z2-7]{12})\.([a-z][a-z0-9_]{0,31})\}\}|(?<![a-z0-9_])(sec_[a-z2-7]{12})\.([a-z][a-z0-9_]{0,31})(?![a-z0-9_])/g;

/** Replaces secret references inside arguments with readable `🔑 场景 · 字段` labels for UI display (metadata only). */
export function formatSecretRefsForDisplay(store: CoreStore, value: unknown): unknown {
  const vault = new Vault(store);
  const walk = (node: unknown, depth: number): unknown => {
    if (depth > 32 || node == null) return node;
    if (typeof node === "string") {
      DISPLAY_REF_RE.lastIndex = 0;
      return node.replace(DISPLAY_REF_RE, (full, tItem?: string, tField?: string, bItem?: string, bField?: string) => {
        const itemId = tItem ?? bItem;
        const fieldKey = tField ?? bField;
        if (!itemId || !fieldKey) return full;
        const info = vault.describeRef(itemId, fieldKey);
        return info ? `🔑 ${info.scene} · ${info.fieldLabel}` : full;
      });
    }
    if (Array.isArray(node)) return node.map((item) => walk(item, depth + 1));
    if (typeof node === "object") {
      const out: Record<string, unknown> = {};
      for (const [k, v] of Object.entries(node as Record<string, unknown>)) out[k] = walk(v, depth + 1);
      return out;
    }
    return node;
  };
  return walk(value, 0);
}

export function secretOriginMismatchLabel(scenes: readonly string[]): string {
  const title = scenes.filter(Boolean).join("、") || "密钥";
  return `使用密钥「${title}」· 目标域名不一致`;
}

export function approvalRuleScope(args: Record<string, unknown>) {
  const action = text(args.action, 40);
  // A session key stands for one session, a device id for starting new ones there.
  const target = action.startsWith("device.") ? text(args.deviceId, 100)
    : action === "skill.delete" ? text(args.skillId, 80)
    : action === "cli.start" ? (typeof args.deviceId === "string" && args.deviceId.trim() ? text(args.deviceId, 128) : "default")
      : action.startsWith("cli.") ? text(args.key, 400)
    : action === "connector.call" ? text(args.connectorId, 100)
      : action === "agent.update" ? text(args.botId, 100) : "";
  const operation = action === "device.computer" ? text(args.operation, 80)
    : action === "cli.start" ? `${typeof args.engine === "string" && args.engine.trim() ? text(args.engine, 20) : "default"} ${text(args.cwd, 1000)}`
    : action === "connector.call" ? text(args.tool, 200) : "";
  return { action, target, operation };
}

export function approvalRuleLabel(store: CoreStore, scope: ReturnType<typeof approvalRuleScope>, options?: { secretOriginMismatch?: boolean; secretMismatchScenes?: readonly string[] }): string {
  if (options?.secretOriginMismatch) return secretOriginMismatchLabel(options.secretMismatchScenes ?? []);
  if (scope.action === "skill.delete") return `删除自定义技能 · ${scope.target}`;
  if (scope.action === "user.avatar") return "修改你的账号头像";
  const labels: Record<string, string> = { "device.exec": "执行终端命令", "device.computer": "操作电脑", "connector.call": "调用连接器", "agent.create": "创建 Agent", "agent.update": "更新 Agent", "memory.delete": "撤回记忆", "memory.forget": "清理记忆", "secret.delete": "删除密钥", "cli.start": "启动 Agent 会话", "cli.send": "给 Agent 会话发消息", "cli.interrupt": "中断 Agent 会话" };
  if (scope.action.startsWith("cli.")) {
    const device = scope.action === "cli.start" ? scope.target : scope.target.split(":")[0];
    const name = device ? store.get("SELECT name FROM devices WHERE id=?", device)?.name ?? device : "";
    return [labels[scope.action] ?? scope.action, name, scope.action === "cli.start" ? scope.operation : ""].filter(Boolean).join(" · ");
  }
  const table = scope.action.startsWith("device.") ? "devices" : scope.action === "connector.call" ? "personal_connectors" : "bots";
  const name = scope.target ? store.get(`SELECT name FROM ${table} WHERE id=?`, scope.target)?.name ?? scope.target : "";
  return [labels[scope.action] ?? scope.action, name, scope.operation].filter(Boolean).join(" · ");
}

export function isApprovalRememberDisabled(action: string, options?: { secretOriginMismatch?: boolean }): boolean {
  return action === "plan.propose" || action === "user.avatar" || options?.secretOriginMismatch === true;
}

export function matchApprovalRule(
  store: CoreStore,
  botId: string,
  args: Record<string, unknown>,
  policyVersion: number,
  resourceVersion: number,
  options?: { secretOriginMismatch?: boolean },
): { id: string; scope: ReturnType<typeof approvalRuleScope> } | undefined {
  const scope = approvalRuleScope(args);
  if (isApprovalRememberDisabled(scope.action, options) || opensDocument(args)) return undefined;
  const row = store.get(
    "SELECT id FROM agent_approval_rules WHERE bot_id=? AND action=? AND target_id=? AND operation=? AND policy_version=? AND resource_version=?",
    botId, scope.action, scope.target, scope.operation, policyVersion, resourceVersion,
  );
  return row ? { id: String(row.id), scope } : undefined;
}

export function rememberApproval(
  store: CoreStore,
  botId: string,
  args: Record<string, unknown>,
  policyVersion: number,
  resourceVersion: number,
  options?: { secretOriginMismatch?: boolean },
) {
  if (options?.secretOriginMismatch) {
    throw new Error("目标域名与密钥不符的审批不能记住");
  }
  const { action, target, operation } = approvalRuleScope(args);
  if (action === "plan.propose") {
    throw new Error("计划每次单独确认，不能记住授权");
  }
  if (opensDocument(args)) throw new Error("开放文档每次单独确认，不能记住授权");
  store.run(`INSERT INTO agent_approval_rules(id,bot_id,action,target_id,operation,policy_version,resource_version,created_at)
    VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(bot_id,action,target_id,operation) DO UPDATE SET
    policy_version=excluded.policy_version,resource_version=excluded.resource_version,created_at=excluded.created_at`,
  id(), botId, action, target, operation, policyVersion, resourceVersion, now());
}

export function approvalRules(store: CoreStore) {
  return store.all("SELECT r.* FROM agent_approval_rules r JOIN bots b ON b.id=r.bot_id WHERE b.workspace_id=? AND b.owner_user_id=? AND b.status='active' ORDER BY r.created_at", store.workspace, store.owner)
    .map((row) => {
      let active = !isApprovalRememberDisabled(String(row.action))
        && store.get("SELECT version FROM bot_policies WHERE bot_id=?", row.bot_id)?.version === row.policy_version;
      if (String(row.action).startsWith("device.")) {
        const grant = store.get("SELECT g.policy_version FROM device_local_grants g JOIN devices d ON d.id=g.device_id WHERE g.device_id=? AND g.local_grant_id='shared' AND g.status='active' AND d.status='bound'", row.target_id);
        active = active && grant?.policy_version === row.resource_version;
      } else if (row.action === "connector.call") {
        // Grants are gone; a remembered rule stays valid while the connector is enabled, unchanged and still lists the tool.
        const connector = store.get("SELECT version,tools_json FROM personal_connectors WHERE id=? AND enabled=1", row.target_id);
        active = active && connector?.version === row.resource_version && JSON.parse(String(connector.tools_json)).includes(row.operation);
      } else if (row.action === "skill.delete") active = active && !!store.get("SELECT 1 FROM bot_skills WHERE bot_id=? AND id=?", row.bot_id, row.target_id);
      else if (row.action === "agent.update") active = active && !!store.get("SELECT id FROM bots WHERE id=? AND status='active'", row.target_id);
      return { ...row, id: String(row.id), bot_id: String(row.bot_id), active, label: approvalRuleLabel(store, { action: String(row.action), target: String(row.target_id), operation: String(row.operation) }) };
    });
}

export function revokeApprovalRule(store: CoreStore, ruleId: string, botId: string) {
  if (!store.get("SELECT id FROM bots WHERE id=? AND workspace_id=? AND owner_user_id=? AND status='active'", botId, store.workspace, store.owner)) throw new Error("Agent 不存在");
  store.transaction(() => {
    if (!store.run("DELETE FROM agent_approval_rules WHERE id=? AND bot_id=?", ruleId, botId).changes) throw new Error("授权已不存在，请刷新");
    store.audit("approval.rule.revoke", "bot", botId, { ruleId });
  });
}
