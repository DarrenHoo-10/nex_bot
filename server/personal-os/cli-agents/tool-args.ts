// Argument rules for the cli.* broker tools. Kept free of the hub so the policy
// module can validate a call without pulling the session machinery in.
import { CLI_ENGINES, CLI_LIMITS, MAX_SEND_TEXT, isAbsoluteCwd, isCliBranchName, isCliEffort, isCliModel, isSafeCliArg, parseCliKey, type CliEngine } from "../../../shared/cli-agents.ts";
import { DISPATCH_DONE_WHEN_MAX, DISPATCH_DONE_WHEN_ITEM_MAX, validateDispatchTeam } from "../../../shared/cli-dispatch.ts";

import { askOptions } from "../task-asks.ts";

export const CLI_TOOL_ACTIONS = ["cli.list", "cli.status", "cli.read", "cli.start", "cli.send", "cli.interrupt", "cli.review", "cli.approve"] as const;
export type CliToolAction = (typeof CLI_TOOL_ACTIONS)[number];
export const isCliToolAction = (action: string): action is CliToolAction => (CLI_TOOL_ACTIONS as readonly string[]).includes(action);

/** Limits of a dispatch: the title of a cli.send that hands work to a session, and its completion criteria. */
export const DISPATCH_TITLE_MAX = 40;
export { DISPATCH_DONE_WHEN_MAX, DISPATCH_DONE_WHEN_ITEM_MAX };
export const MAX_CLI_ATTACHMENTS = 5;
export const REVIEW_QUESTION_MAX = 1000;
export const REVIEW_VERDICTS = ["accepted", "rework", "needs_user", "cancelled"] as const;
export type ReviewVerdict = (typeof REVIEW_VERDICTS)[number];
export const APPROVE_VERDICTS = ["allow", "deny", "escalate"] as const;
export type ApproveVerdict = (typeof APPROVE_VERDICTS)[number];

const chars = (value: string) => Array.from(value).length;
const ATTACHMENT_ID_RE = /^[A-Za-z0-9_-]{1,100}$/;
const ATTACHMENT_URL_TAIL_RE = /\/api\/attachments\/([A-Za-z0-9_-]{1,100})(?:[?#].*)?$/;

/** Normalizes a raw attachment id or `/api/attachments/<id>` URL to a plain attachment id. */
export function normalizeCliAttachmentId(value: unknown): string {
  if (typeof value !== "string") throw new Error("attachmentIds 须为附件 ID 数组");
  const raw = value.trim();
  if (!raw || raw.length > 300) throw new Error("附件 ID 无效");
  const match = ATTACHMENT_URL_TAIL_RE.exec(raw);
  const fileId = match ? match[1]! : raw;
  if (!ATTACHMENT_ID_RE.test(fileId)) throw new Error("附件 ID 无效");
  return fileId;
}

/** Validates and deduplicates `attachmentIds` passed to `cli.send` / `cli.review(rework)`. */
export function normalizeCliAttachmentIds(value: unknown): string[] {
  if (!Array.isArray(value)) throw new Error("attachmentIds 须为附件 ID 数组");
  const unique: string[] = [];
  const seen = new Set<string>();
  for (const item of value) {
    const fileId = normalizeCliAttachmentId(item);
    if (!seen.has(fileId)) {
      seen.add(fileId);
      unique.push(fileId);
    }
  }
  if (unique.length > MAX_CLI_ATTACHMENTS) throw new Error(`attachmentIds 最多 ${MAX_CLI_ATTACHMENTS} 个`);
  return unique;
}

/** The device a cli.* call acts on, for the tool-call record and a remembered approval. */
export function cliToolDevice(args: Record<string, unknown>): string {
  if (typeof args.deviceId === "string") return args.deviceId.trim().slice(0, CLI_LIMITS.deviceId);
  return parseCliKey(args.key)?.deviceId ?? "";
}

/** Throws a plain Error (shown to the model) when the arguments cannot be a valid call. */
export function validateCliToolArgs(action: CliToolAction, args: Record<string, unknown>) {
  if (args.options !== undefined) {
    if (action !== "cli.review" || args.verdict !== "needs_user") throw new Error("options 仅适用于 cli.review 的 needs_user");
    askOptions(args.options);
  }
  if (args.team !== undefined && action !== "cli.start" && action !== "cli.send") throw new Error("team 仅适用于 cli.start 和 cli.send");
  const key = () => { if (!parseCliKey(args.key)) throw new Error("会话 key 无效，请用 cli.list 返回的 key"); };
  const device = () => { if (typeof args.deviceId !== "string" || !args.deviceId.trim() || args.deviceId.length > CLI_LIMITS.deviceId) throw new Error("设备无效"); };
  if ((action === "cli.status" || action === "cli.send" || action === "cli.review" || action === "cli.approve") && args.dispatchId !== undefined) {
    if (typeof args.dispatchId !== "string" || !args.dispatchId.trim() || args.dispatchId.length > 128) throw new Error("dispatchId 无效");
    if (action === "cli.send" && args.title !== undefined) throw new Error("新派活不能指定 dispatchId");
  }
  if (action === "cli.list") {
    if (args.deviceId !== undefined) device();
  } else if (action === "cli.status") {
    if (args.key !== undefined) key();
  } else if (action === "cli.read") {
    key();
    if (args.before !== undefined && (typeof args.before !== "string" || !args.before || args.before.length > CLI_LIMITS.itemId)) throw new Error("before 无效");
  } else if (action === "cli.start") {
    if (args.team !== undefined && typeof args.team !== "boolean") throw new Error("team 须为布尔值");
    if (args.deviceId !== undefined) device();
    if (args.engine !== undefined && !CLI_ENGINES.includes(args.engine as CliEngine)) throw new Error(`engine 须为 ${CLI_ENGINES.join(" / ")}`);
    if (!isAbsoluteCwd(args.cwd)) throw new Error("cwd 须为绝对路径");
    if (args.model !== undefined && args.model !== "" && !isCliModel(args.model)) throw new Error("model 格式无效");
    if (args.effort !== undefined && args.effort !== "") {
      if (typeof args.effort !== "string" || args.effort.length > 32) throw new Error("effort 无效");
      if (args.engine !== undefined && !isCliEffort(args.engine as CliEngine, args.effort)) throw new Error(`${String(args.engine)} 不支持思考强度：${args.effort}`);
    }
    if (args.worktree !== undefined && typeof args.worktree !== "boolean") throw new Error("worktree 须为布尔值");
    if (args.branch !== undefined) {
      if (args.worktree !== true) throw new Error("branch 须与 worktree: true 一起传");
      if (!isCliBranchName(args.branch) || !isSafeCliArg(args.branch)) throw new Error("branch 分支名不合法");
    }
    if (args.baseBranch !== undefined) {
      if (args.worktree !== true) throw new Error("baseBranch 须与 worktree: true 一起传");
      if (!isCliBranchName(args.baseBranch) || !isSafeCliArg(args.baseBranch)) throw new Error("baseBranch 基准分支名不合法");
    }
  } else if (action === "cli.review") {
    key();
    if (!REVIEW_VERDICTS.includes(args.verdict as ReviewVerdict)) throw new Error("verdict 须为 accepted、rework、needs_user 或 cancelled");
    if (args.verdict === "rework" || args.verdict === "needs_user") {
      if (typeof args.text !== "string" || !args.text.trim()) throw new Error(args.verdict === "rework" ? "rework 须在 text 写明差距" : "needs_user 须在 text 写一个需要用户决定的问题");
      if (args.text.length > (args.verdict === "rework" ? MAX_SEND_TEXT : REVIEW_QUESTION_MAX)) throw new Error("text 太长");
    } else if (args.text !== undefined && (typeof args.text !== "string" || args.text.length > REVIEW_QUESTION_MAX)) throw new Error("text 无效");
    if (args.attachmentIds !== undefined) {
      if (args.verdict !== "rework") throw new Error("attachmentIds 仅在 verdict=rework 时可用");
      normalizeCliAttachmentIds(args.attachmentIds);
    }
  } else if (action === "cli.approve") {
    key();
    if (typeof args.requestId !== "string" || !args.requestId.trim() || args.requestId.length > 128) throw new Error("requestId 无效");
    if (!APPROVE_VERDICTS.includes(args.verdict as ApproveVerdict)) throw new Error("verdict 须为 allow、deny 或 escalate");
    if (args.verdict === "escalate") {
      if (typeof args.text !== "string" || !args.text.trim()) throw new Error("escalate 须在 text 写明高危风险与需要用户确认的原因");
      if (args.text.length > REVIEW_QUESTION_MAX) throw new Error("text 太长");
    } else if (args.text !== undefined && (typeof args.text !== "string" || args.text.length > REVIEW_QUESTION_MAX)) throw new Error("text 无效");
    if (args.always !== undefined && typeof args.always !== "boolean") throw new Error("always 须为布尔值");
    if (args.always === true && args.verdict !== "allow") throw new Error("always 仅在 verdict=allow 时可用");
  } else {
    key();
    if (action === "cli.send") {
      if (typeof args.text !== "string" || !args.text.trim()) throw new Error("text 不能为空");
      if (args.text.length > MAX_SEND_TEXT) throw new Error("text 太长");
      if (args.title !== undefined && (typeof args.title !== "string" || !args.title.trim() || chars(args.title.trim()) > DISPATCH_TITLE_MAX)) throw new Error(`title 须为不超过 ${DISPATCH_TITLE_MAX} 字的文字`);
      if (args.team !== undefined) {
        if (args.title === undefined) throw new Error("team 须和 title 一起传，用来开一单派活");
        if (args.team !== true) validateDispatchTeam(args.team);
      }
      if (args.doneWhen !== undefined) {
        if (args.title === undefined) throw new Error("doneWhen 须和 title 一起传，用来开一单派活");
        if (!Array.isArray(args.doneWhen) || args.doneWhen.length > DISPATCH_DONE_WHEN_MAX
          || args.doneWhen.some((item) => typeof item !== "string" || !item.trim() || chars(item.trim()) > DISPATCH_DONE_WHEN_ITEM_MAX)) {
          throw new Error(`doneWhen 最多 ${DISPATCH_DONE_WHEN_MAX} 条，每条是不超过 ${DISPATCH_DONE_WHEN_ITEM_MAX} 字的非空文字`);
        }
      }
      if (args.screens !== undefined && (typeof args.screens !== "boolean" || args.title === undefined)) throw new Error("screens 为 true 或 false，须和 title 一起传");
      if (args.attachmentIds !== undefined) normalizeCliAttachmentIds(args.attachmentIds);
    }
  }
}
