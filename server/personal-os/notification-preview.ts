import type { CliRequestView } from "../../shared/cli-agents.ts";
import { hasSecretMatch, looksSecret } from "../../shared/secrets.ts";
import type { Vault } from "./vault.ts";

export function clipPreview(text: string, limit: number) {
  const chars = Array.from(text.slice(0, 2 * limit + 2));
  return chars.length > limit ? chars.slice(0, limit - 1).join("") + "…" : text;
}

/** Strips the generated first-line heading from `job-report` / `routine-report` messages so previews don't repeat titles. */
export function stripReportHeading(value: string) {
  return value.replace(/^(?:后台任务|定时任务)「[^」\n]*」\r?\n/, "");
}

// Extract only the final answer's prose. Never turn tool input, terminal output
// or a URL target into a lock-screen preview. Redact before cutting a line.
export function notificationText(vault: Pick<Vault, "allMaskEntries">, value: string, question = false) {
  if (!value) return "";
  try {
    const entries = vault.allMaskEntries();
    const sensitive = (text: string) => hasSecretMatch(text, entries) || looksSecret(text) ||
      /(?:验证码|校验码|动态口令)\D{0,8}\d{4,8}/.test(text) ||
      /(?:bearer\s+\S+|(?:token|secret|验证码|口令|密码|密钥|passw(?:or)?d|api[_ -]?key)\s*[:=：]\s*\S+|\b(?:gh[pousr]_|github_pat_|AKIA|xox[baprs]-)\w+)/i.test(text);
    if (sensitive(value)) return "";
    const lines = value.replace(/(```|~~~)[\s\S]*?(?:\1|$)/g, " ")
      .replace(/!?\[([^\]\n]*)\]\([^\n)]*\)/g, "$1")
      .replace(/`[^`\n]*`/g, " ").replace(/https?:\/\/\S+/gi, " ")
      .split(/\r?\n/).filter(line => !/^(?: {4}|\t|\s*(?:\$ |>|\{|\[\{|at \S+\s*\())/.test(line))
      .map(line => line.replace(/^\s*(?:#{1,6}\s+|[-*+]\s+|\d+\.\s+)/, "")
        .replace(/\*\*|__|[\u200b-\u200f\u202a-\u202e\u2066-\u2069]/g, "")
        .replace(/(?:\/(?:Users|home|private|var|tmp)\/|[A-Za-z]:\\)\S+/g, "…")
        .replace(/\s+/g, " ").trim()).filter(Boolean);
    if (!lines.length) return "";
    const last = lines[lines.length - 1];
    const conclusion = lines.findIndex(s => /^(?:结论|最终结果|处理结果|总结|结果|summary|result|conclusion)(?:[：:]|$)/i.test(s));
    const selected = question ? last : conclusion >= 0 ? lines.slice(conclusion).join(" ") : lines.join(" ");
    // Removing Markdown or invisible characters can reassemble a secret that didn't match in the source.
    if (selected !== value && sensitive(selected)) return "";
    return clipPreview(selected, 140);
  } catch { return ""; }
}

export function mobileSessionTitle(title: string, clean: (value: string) => string) {
  return clipPreview(clean(title) || "Agent 会话", 48);
}

export const approvalLabels = new Map([
  ["bash", "执行终端命令"], ["shell", "执行终端命令"], ["device.exec", "执行终端命令"],
  ["apply_patch", "修改文件"], ["edit", "编辑文件"], ["write", "写入文件"], ["read", "读取文件"],
  ["permissions", "额外权限"], ["device.read", "读取设备文件"], ["device.list", "查看设备目录"],
  ["device.computer", "操作电脑界面"], ["device.phone", "操作安卓手机"],
  ["connector.call", "调用连接器"], ["plan.propose", "确认方案"],
  ["agent.delegate", "联系其他 Agent"], ["agent.create", "创建新的 Agent"], ["agent.update", "修改助手资料"],
  ["memory.write", "写入长期记忆"], ["memory.forget", "清理相关记忆"],
  ["secret.delete", "删除密钥"], ["user.avatar", "修改账号头像"],
]);

const ERROR_REASON_CUE = /^(?:出错|错误|失败|异常)[：:]|(?:未完成|未能|出错|失败|异常|中断|超时|不足|无效|拒绝|断开|过期|受限|无法)/;

export function formatApprovalLine(toolName: string, summary = "", allowRawTool = true) {
  const key = toolName.toLowerCase();
  if (key === "plan.propose") return clipPreview(summary ? `确认方案：${summary}` : "方案已整理好，可以开始吗？", 140);
  const label = approvalLabels.get(key);
  if (label) {
    return clipPreview(summary ? `允许${label}：${summary}` : `需要${label}，允许吗？`, 140);
  }
  if (allowRawTool && toolName) {
    return clipPreview(summary ? `允许使用 ${toolName}：${summary}` : `需要使用 ${toolName}，允许吗？`, 140);
  }
  return clipPreview(summary ? `需要你确认：${summary}` : "有一项操作待你批准", 140);
}

export function formatErrorLine(preview: string | undefined, fallback = "运行出错") {
  if (!preview) return fallback;
  return ERROR_REASON_CUE.test(preview) ? preview : clipPreview(`出错：${preview}`, 140);
}

export function requestPreview(card: CliRequestView, clean: (s: string) => string) {
  if (card.secret || card.kind.startsWith("secret-")) return card.kind === "secret-fill" ? "请填写密钥" : "允许使用密钥吗？";
  if (card.kind === "question") return clean(card.questions?.[0]?.question || card.summary) || "有个问题等你确认";
  const label = approvalLabels.get(card.tool.toLowerCase());
  const tool = label ? card.tool : (/^[\w.-]{1,36}$/.test(card.tool) ? clean(card.tool) : "");
  // Never copy shell snippets or arguments out of an approval card.
  const shell = /^(?:bash|shell|exec_command|terminal|powershell|command|device\.exec)$/i.test(card.tool);
  const reason = card.tool === "shell" ? card.detail?.match(/(?:^|\n)原因：([^\n]+)$/)?.[1] : undefined;
  const description = shell ? reason ?? "" : card.summary;
  const summary = /(?:[|;&`]|^\s*(?:sudo|git|ssh|curl|rm|npm|python\d*)\s)/i.test(description) ? "" : clean(description);
  return formatApprovalLine(tool, summary);
}
