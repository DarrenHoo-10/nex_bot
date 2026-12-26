// Asking the owner from a reply (docs/plans/2026-12-16-tone-ui-redesign.md §11.11–11.12).
// ask.choice offers a recommendation with alternatives (the first option is the recommendation);
// ask.connect asks for a missing connection and cites why. Both return at once: the card shows under the
// reply and the owner's answer arrives as their next message, so nothing waits inside the task.
// Like plan.*, they are only for the owner's private chat in the NexBot app, where the card can be seen.
import { text } from "./store.ts";
import type { TaskAsk } from "../../shared/task-asks.ts";

export type { TaskAsk } from "../../shared/task-asks.ts";

const LIMITS = { title: 120, label: 40, detail: 160, note: 300, tool: 40, source: 200 };

export function validateAskChoice(args: Record<string, unknown>) {
  text(args.title, LIMITS.title);
  askOptions(args.fields, "fields");
  if (args.note !== undefined) text(args.note, LIMITS.note);
}

export function askOptions(fields: unknown, field = "options") {
  if (!Array.isArray(fields) || fields.length < 2 || fields.length > 4) throw new Error(`${field} 需要 2–4 个选项 [{label, detail}]，第一个是你的推荐`);
  const labels = new Set<string>();
  return (fields as unknown[]).map(option => {
    if (!option || typeof option !== "object" || Array.isArray(option)) throw new Error("每个选项须为 {label, detail}");
    const { label, detail } = option as Record<string, unknown>;
    const name = text(label, LIMITS.label);
    if (labels.has(name)) throw new Error("选项的 label 不能重复");
    labels.add(name);
    return { label: name, ...(detail !== undefined && { detail: text(detail, LIMITS.detail) }) };
  });
}

export function validateAskConnect(args: Record<string, unknown>) {
  text(args.tool, LIMITS.tool);
  text(args.note, LIMITS.note);
  if (args.sources !== undefined) {
    if (!Array.isArray(args.sources) || args.sources.length > 4) throw new Error("sources 最多 4 条依据");
    for (const source of args.sources) text(source, LIMITS.source);
  }
}

export const ASK_SHOWN = { shown: true, next: "卡片已显示给用户。用一两句话说明在等什么，然后结束本轮；用户的回答会作为下一条消息到达，不要重复追问。" };

const clip = (value: unknown, max: number) => typeof value === "string" && value.trim() ? value.trim().slice(0, max) : undefined;

/** The card a succeeded ask.* call shows; undefined for anything else or malformed arguments. */
export function askFromCall(call: { id: unknown; tool_name: unknown; arguments_json: unknown }): TaskAsk | undefined {
  let args: Record<string, unknown>;
  try { args = JSON.parse(String(call.arguments_json)) as Record<string, unknown>; } catch { return undefined; }
  if (call.tool_name === "ask.choice") {
    const title = clip(args.title, LIMITS.title);
    const options = (Array.isArray(args.fields) ? args.fields : []).flatMap((option: unknown) => {
      const label = option && typeof option === "object" ? clip((option as Record<string, unknown>).label, LIMITS.label) : undefined;
      const detail = label ? clip((option as Record<string, unknown>).detail, LIMITS.detail) : undefined;
      return label ? [{ label, ...(detail ? { detail } : {}) }] : [];
    }).slice(0, 4);
    const note = clip(args.note, LIMITS.note);
    return title && options.length >= 2 ? { id: String(call.id), kind: "choice", title, options, ...(note ? { note } : {}) } : undefined;
  }
  if (call.tool_name === "ask.connect") {
    const tool = clip(args.tool, LIMITS.tool), note = clip(args.note, LIMITS.note);
    const sources = (Array.isArray(args.sources) ? args.sources : []).map((source) => clip(source, LIMITS.source)).filter((source): source is string => !!source).slice(0, 4);
    return tool && note ? { id: String(call.id), kind: "connect", tool, note, sources } : undefined;
  }
  return undefined;
}
