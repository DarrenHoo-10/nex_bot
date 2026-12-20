import { userErrorText } from "../../lib/http-errors";
import { type PreviewItem } from "../api";
import { phoneOperationLabel } from "../../../shared/phone-control";

export interface ToolStepBlock { label: string; text: string; mono?: boolean }

const parseArguments = (item: PreviewItem): unknown => {
  try { return JSON.parse(String(item.arguments ?? "")) as unknown; } catch { return undefined; }
};

const textOf = (value: unknown): string => typeof value === "string" ? value.trim() : value === undefined || value === null ? "" : String(value).trim();

const RESULT_FIELDS = ["content", "text", "output", "stdout", "value", "message", "result", "error"];
/** Results read as their text payload when there is one; otherwise the JSON itself. */
const resultOf = (item: PreviewItem): { text: string; mono: boolean } => {
  const raw = String(item.content ?? "").trim();
  try {
    const parsed = JSON.parse(raw) as unknown;
    if (typeof parsed === "string") return { text: parsed, mono: false };
    if (parsed && typeof parsed === "object") for (const field of RESULT_FIELDS) {
      const value = (parsed as Record<string, unknown>)[field];
      if (typeof value === "string" && value.trim()) return { text: value, mono: false };
    }
  } catch { /* result is plain text */ }
  return { text: raw, mono: true };
};

/** memory.core.update patches read as plain edit lines instead of nested JSON. */
function corePatchLines(patch: unknown): string {
  const source = patch && typeof patch === "object" ? patch as Record<string, unknown> : {};
  const entries = (value: unknown): unknown[] => Array.isArray(value) ? value : [];
  const row = (entry: unknown) => entry && typeof entry === "object" ? entry as Record<string, unknown> : {};
  const lines: string[] = [];
  const about = (source.about ?? {}) as Record<string, unknown>, topics = (source.topics ?? {}) as Record<string, unknown>;
  for (const line of entries(about.add)) lines.push(`新增：${textOf(line)}`);
  for (const entry of entries(about.update)) lines.push(`更新第 ${textOf(row(entry).index) || "…"} 条：${textOf(row(entry).text)}`);
  for (const index of entries(about.remove)) lines.push(`移除第 ${textOf(index)} 条`);
  for (const entry of entries(topics.add)) lines.push(`新增主题「${textOf(row(entry).title)}」：${textOf(row(entry).line)}`);
  for (const entry of entries(topics.update)) lines.push(`更新主题「${textOf(row(entry).title) || textOf(row(entry).ref) || textOf(row(entry).index)}」：${textOf(row(entry).line) || textOf(row(entry).newRef)}`);
  for (const entry of entries(topics.remove)) lines.push(`移除主题「${textOf(row(entry).title) || textOf(row(entry).ref) || textOf(row(entry).index) || textOf(typeof entry === "object" ? "" : entry)}」`);
  return lines.filter(Boolean).join("\n");
}

// Saved-acknowledgement results ({saved:true,version:N}) say nothing the status dot does not, so succeeded memory writes hide them.
const quietResults = new Set(["memory.write", "memory.core.update"]);
const resultLabels: Record<string, string> = { "device.exec": "执行输出", "device.read": "文件内容", "device.computer": "界面反馈", "device.phone": "手机反馈", "memory.search": "检索结果", "memory.read": "记忆内容", "memory.reflect": "综合结果", "attachment.read": "附件内容", "skill.read": "技能说明", "connector.call": "连接器返回" };
const computerOps: Record<string, string> = {
  tools: "查询界面能力", check_permissions: "检查系统权限", list_apps: "列出应用", list_windows: "列出窗口", launch_app: "启动应用",
  get_window_state: "观察窗口", get_desktop_state: "观察桌面", get_screen_size: "读取屏幕尺寸", get_cursor_position: "读取鼠标位置",
  zoom: "放大观察区域", verify_state: "验证界面状态", bring_to_front: "恢复窗口", set_window_frame: "调整窗口位置",
  click: "点击", double_click: "双击", right_click: "右键点击", move_cursor: "移动鼠标", type_text: "输入文本", set_value: "设置控件值",
  press_key: "按键", hotkey: "快捷键", scroll: "滚动", drag: "拖拽", invoke_menu: "调用菜单",
  clipboard_read: "读取剪贴板", clipboard_write: "写入剪贴板", run_steps: "批量操作",
};

function computerBlocks(fields: Record<string, unknown>, push: (label: string, text: string, mono?: boolean) => void) {
  const op = textOf(fields.operation);
  const p = (fields.parameters && typeof fields.parameters === "object" && !Array.isArray(fields.parameters) ? fields.parameters : {}) as Record<string, unknown>;
  push("界面操作", computerOps[op] ? `${computerOps[op]} (${op})` : op);
  const target = p.target && typeof p.target === "object" && !Array.isArray(p.target) ? p.target as Record<string, unknown> : undefined;
  if (p.scope === "desktop" || target?.kind === "desktop") {
    push("操作范围", `整个桌面${target?.display_id ? ` (${textOf(target.display_id)})` : ""}`);
  } else {
    const pid = textOf(target?.pid ?? p.pid), win = textOf(target?.window_id ?? p.window_id);
    if (pid || win) push("目标窗口", [pid ? `PID ${pid}` : "", win ? `窗口 ${win}` : ""].filter(Boolean).join(" · "), true);
  }
  if (p.element_token) push("目标元素", textOf(p.element_token), true);
  if (typeof p.x === "number" && typeof p.y === "number") push("坐标", `(${Math.round(p.x)}, ${Math.round(p.y)})`, true);
  if (typeof p.from_x === "number" && typeof p.to_x === "number") push("拖拽轨迹", `(${Math.round(p.from_x)}, ${Math.round(Number(p.from_y ?? 0))}) → (${Math.round(p.to_x)}, ${Math.round(Number(p.to_y ?? 0))})`, true);
  if (p.query) push("过滤条件", textOf(p.query));
  if (op === "launch_app") push("目标应用", [textOf(p.name), textOf(p.bundle_id), textOf(p.aumid), textOf(p.path), Array.isArray(p.urls) ? p.urls.map(textOf).join(" ") : ""].filter(Boolean).join(" · "));
  if (p.text !== undefined) push("输入内容", textOf(p.text));
  if (p.value !== undefined) push("设定值", textOf(p.value));
  if (p.key) push("按键", textOf(p.key), true);
  if (Array.isArray(p.keys)) push("快捷键", p.keys.map(textOf).join(" + "), true);
  if (Array.isArray(p.path)) push("菜单路径", p.path.map(textOf).join(" > "));
  if (op === "run_steps" && Array.isArray(p.steps)) {
    const lines = p.steps.map((step, i) => {
      const s = step && typeof step === "object" ? step as Record<string, unknown> : {};
      const toolName = textOf(s.tool) || "check";
      return `${i + 1}. ${computerOps[toolName] ?? toolName}`;
    });
    push(`批量步骤 (${p.steps.length})`, lines.join("\n"));
  }
}

/** A tool call reads best in the language of what it did, not its raw JSON. */
export function toolStepBlocks(tool: string, item: PreviewItem): ToolStepBlock[] {
  const args = parseArguments(item), fields = args && typeof args === "object" && !Array.isArray(args) ? args as Record<string, unknown> : {};
  const blocks: ToolStepBlock[] = [];
  const push = (label: string, text: string, mono = false) => { if (text.trim()) blocks.push({ label, text: text.trim(), mono }); };
  const value = (key: string) => textOf(fields[key]);
  if (tool === "memory.write") { push("记忆标题", value("title")); push("写入内容", value("content")); }
  else if (tool === "memory.core.update") { push("记忆变更", corePatchLines(fields.patch)); push("用户原话", value("quote")); }
  else if (tool === "memory.search") push("检索内容", value("query") || value("text"));
  else if (tool === "device.exec") push("执行命令", value("command"), true);
  else if (tool === "device.read") push("读取路径", value("path"), true);
  else if (tool === "device.computer") computerBlocks(fields, push);
  else if (tool === "device.phone") push("手机操作", phoneOperationLabel(fields.operation));
  else if (tool === "image.generate") push("生图提示词", value("prompt"));
  if (!blocks.length) {
    const pretty = typeof args === "string" ? args.trim() : args !== undefined && args !== null ? JSON.stringify(args, null, 2) : "";
    if (pretty && pretty !== "{}" && pretty !== "[]") push("调用参数", pretty, true);
    else if (String(item.arguments ?? "").trim() && args === undefined) push("调用参数", String(item.arguments), true);
  }
  if (item.status === "failed") {
    push("执行失败", userErrorText(item.content));
  } else if (String(item.content ?? "").trim()) {
    const result = resultOf(item);
    if (!(result.mono && quietResults.has(tool))) push(resultLabels[tool] ?? "执行结果", result.text, result.mono || tool === "device.exec");
  }
  return blocks;
}

export function ToolStepDetail({ tool, item, loading, error, fallback }: { tool: string; item?: PreviewItem; loading?: boolean; error?: string; fallback?: string }) {
  if (loading) return <p className="step-detail-empty" role="status">正在加载…</p>;
  const blocks = item ? toolStepBlocks(tool, item) : [];
  const images = (item?.images ?? []).filter((img) => img.mimeType && img.data);
  if (!blocks.length && !images.length) return <div className="step-detail-empty">{error ? <p role="alert">{error}</p> : null}<p>{fallback?.trim() || "暂无输出内容"}</p></div>;
  return <div className="step-blocks">
    {error ? <p role="alert">{error}</p> : null}
    {blocks.map((block, index) => <div className="step-block" key={index}><span className="step-block-label">{block.label}</span>{block.mono ? <pre>{block.text}</pre> : <p>{block.text}</p>}</div>)}
    {images.map((img, index) => <div className="step-block" key={`img-${index}`}><span className="step-block-label">观测画面</span><img className="step-block-image" src={`data:${img.mimeType};base64,${img.data}`} alt="电脑观测截图" loading="lazy" /></div>)}
  </div>;
}
