/** Keep device IDs, typed text and captured screen contents out of step summaries. */
const operationLabels: Record<string, string> = {
  list_apps: "查看已授权应用", open_app: "打开应用", get_state: "读取页面", tap: "点击", long_press: "长按",
  input_text: "输入文字", scroll: "滚动", swipe: "滑动", back: "返回", home: "回到桌面", screenshot: "截取窗口",
};

export function phoneOperationLabel(operation: unknown) {
  return typeof operation === "string" && Object.hasOwn(operationLabels, operation) ? operationLabels[operation] : "操作安卓手机";
}
