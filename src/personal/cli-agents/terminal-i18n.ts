// The personal Web UI uses the document language (zh-CN by default).
const zh = {
  sessionView: "会话视图",
  chat: "对话",
  terminal: "终端",
  open: "打开远程终端",
  offline: "电脑离线",
  stopped: "会话已停止",
  unmanaged: "这个会话不在 NexBot 管理的终端里运行",
  scrollHint: "左右滑动查看完整画面",
  waiting: (seconds: number) => `电脑还没响应 · 已等 ${seconds} 秒`,
  timeout: "连接超时：电脑可能离线或休眠",
  retry: "重试",
};

const en: typeof zh = {
  sessionView: "Session view",
  chat: "Chat",
  terminal: "Terminal",
  open: "Open remote terminal",
  offline: "Computer offline",
  stopped: "Session stopped",
  unmanaged: "This session isn’t running in a terminal managed by NexBot",
  scrollHint: "Swipe sideways to see the full screen",
  waiting: (seconds) => `No response from the computer · Waited ${seconds}s`,
  timeout: "Connection timed out. The computer may be offline or asleep.",
  retry: "Retry",
};

export function terminalLabels(lang = typeof document === "undefined" ? "" : document.documentElement.lang) {
  return /^en(?:-|$)/i.test(lang) ? en : zh;
}
