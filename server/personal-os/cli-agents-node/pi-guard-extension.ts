import { mkdir, rename, rm, writeFile } from "node:fs/promises";
import { randomUUID } from "node:crypto";
import path from "node:path";

export const PI_READ_ONLY_TOOLS = ["read", "grep", "find", "ls"] as const;
export const PI_PERMISSION_PREFIX = "__nexbot_perm__:";
export const PI_GUARD_READY = "__nexbot_ready__:";
// Standalone JS is loaded by the user's Pi installation, including packaged desktop builds.
export const PI_GUARD_SOURCE = `export default function guard(pi) {
  const readOnly = new Set(${JSON.stringify(PI_READ_ONLY_TOOLS)});
  const token = process.env.NEXBOT_PI_GUARD_TOKEN;
  const mode = process.env.NEXBOT_PI_PERMISSION_MODE;
  delete process.env.NEXBOT_PI_GUARD_TOKEN;
  pi.on("session_start", (_event, ctx) => {
    if (token) ctx.ui.notify("${PI_GUARD_READY}" + token, "info");
  });
  pi.on("tool_call", async (event, ctx) => {
    const tool = event.toolName;
    if (readOnly.has(tool) || (mode === "edits" && (tool === "write" || tool === "edit"))) return;
    let reason = "用户拒绝了该操作";
    try {
      if (token) {
        const payload = JSON.stringify({ tool, toolCallId: event.toolCallId, input: event.input });
        const answer = JSON.parse(await ctx.ui.input("${PI_PERMISSION_PREFIX}" + token, payload));
        if (answer.decision === "allow") return;
        if (typeof answer.message === "string" && answer.message) reason = answer.message;
      }
    } catch { /* fail closed on cancellation, timeout and invalid responses */ }
    return { block: true, reason };
  });
}
`;

export async function installPiGuard(bin: string): Promise<string> {
  await mkdir(bin, { recursive: true, mode: 0o700 });
  const file = path.join(bin, "pi-nexbot-guard.js");
  const tmp = file + "." + randomUUID();
  try {
    await writeFile(tmp, PI_GUARD_SOURCE, { flag: "wx", mode: 0o600 });
    await rename(tmp, file);
  } finally { await rm(tmp, { force: true }); }
  return file;
}
