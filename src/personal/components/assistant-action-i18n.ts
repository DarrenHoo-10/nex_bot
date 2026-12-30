// Personal Web, Windows and Android follow the page language (default zh-CN).
const zh = {
  locale: "zh",
  actions: (name: string) => name + "的操作",
  reset: "重置记忆",
  remove: "删除助手",
  resetTitle: (name: string) => "重置『" + name + "』的记忆？",
  removeTitle: (name: string) => "永久删除『" + name + "』？",
  resetMessage: "将清空聊天记录和私有记忆，共享记忆保留。",
  removeMessage: "将删除该助手及其会话和定时规则，解除待办指派。此操作无法撤销。",
  blocked: "请先核对该助手的未结束工作。",
  separator: "；",
  stop: "停止未结束工作",
  stopping: "停止中…",
  stopFailed: "停止失败",
  failed: "操作失败",
  cancel: "取消",
  close: "关闭",
};

const en: typeof zh = {
  locale: "en",
  actions: name => "Actions for " + name,
  reset: "Reset memory",
  remove: "Delete assistant",
  resetTitle: name => "Reset memory for “" + name + "”?",
  removeTitle: name => "Permanently delete “" + name + "”?",
  resetMessage: "This clears chat history and private memories. Shared memories are kept.",
  removeMessage: "This deletes the assistant, its conversations and scheduled rules, and unassigns its to-dos. This cannot be undone.",
  blocked: "Review this assistant’s unfinished work first.",
  separator: " · ",
  stop: "Stop unfinished work",
  stopping: "Stopping…",
  stopFailed: "Could not stop work",
  failed: "Action failed",
  cancel: "Cancel",
  close: "Close",
};

export function assistantLabels(lang = typeof document === "undefined" ? "" : document.documentElement.lang) {
  return /^en(?:-|$)/i.test(lang) ? en : zh;
}
