// Only these fixed, pre-write diagnostics may travel from the device to the
// outbox. Never persist a terminal frame, draft, CLI output or arbitrary error.
export const CODEX_INPUT_HINTS = {
  unrecognized: "未识别到 Codex 空输入框",
  footer: "Codex 输入区布局无法确认，未发送",
  unstable: "Codex 终端仍在刷新，未发送",
  unavailable: "Codex 终端尚未就绪，未发送",
  draft: "Codex 输入框可能有草稿",
  dialog: "请先处理 Codex 终端提示",
  selection: "请先退出 Codex 文本选择模式",
  working: "Codex 仍在运行",
  receipt: "无法读取 Codex 会话记录",
  queuePending: "中断后 Codex 仍有消息排队，请勿重发",
  queueUnknown: "无法确认中断后的 Codex 队列是否为空",
  unsafe: "此输入不适合粘贴到 Codex 终端",
} as const;

export type CodexInputBlock = keyof typeof CODEX_INPUT_HINTS;

const queueable = new Set<string>([CODEX_INPUT_HINTS.unrecognized, CODEX_INPUT_HINTS.footer, CODEX_INPUT_HINTS.unstable, CODEX_INPUT_HINTS.unavailable]);

/** Only an asynchronous card reply may fall back after these definite pre-write failures. */
export function canQueueCodexAnswer(message: string): boolean {
  return queueable.has(message);
}

const allowed = new Set<string>(Object.values(CODEX_INPUT_HINTS));
export function isCodexInputHint(value: unknown): value is string {
  return typeof value === "string" && allowed.has(value);
}
