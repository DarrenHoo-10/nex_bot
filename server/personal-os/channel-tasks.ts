import { secretRefsIn } from "../../shared/secrets.ts";
import type { CoreStore, Row } from "./store.ts";

/** Delegated tasks and background jobs inherit the channel of their initiating task. */
export function channelOrigin(store: CoreStore, taskId: string, lookup: (id: string) => Row | undefined) {
  const pending = [taskId], visited = new Set<string>();
  while (pending.length) {
    const current = pending.shift()!;
    if (!current || visited.has(current)) continue;
    visited.add(current);
    const source = lookup(current);
    if (source) return source;
    const link = store.get("SELECT parent_task_id,root_task_id FROM a2a_messages WHERE child_task_id=? LIMIT 1", current);
    const job = store.get("SELECT j.origin_task_id FROM agent_jobs j JOIN tasks t ON t.conversation_id=j.conversation_id WHERE t.id=? LIMIT 1", current);
    for (const ancestor of [link?.parent_task_id, link?.root_task_id, job?.origin_task_id]) {
      if (typeof ancestor === "string") pending.push(ancestor);
    }
  }
}

/** Only the NexBot app may display or decide approvals involving a vault secret. */
export function appOnlyApproval(tool: unknown, args: unknown, snapshot: unknown) {
  try {
    const policy = JSON.parse(String(snapshot ?? "{}"));
    return String(tool).startsWith("secret.") || String(tool).startsWith("plan.") || policy.secretOriginMismatch === true || policy.rememberDisabled === true
      || String(args).includes("{{secret:") || secretRefsIn(JSON.parse(String(args))).length > 0;
  } catch { return true; }
}
