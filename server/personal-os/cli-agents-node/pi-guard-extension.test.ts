import { afterEach, expect, it, vi } from "vitest";
import { PI_GUARD_SOURCE, PI_PERMISSION_PREFIX } from "./pi-guard-extension.ts";

afterEach(() => vi.unstubAllEnvs());

it.each(["ask", "edits"])("intercepts non-whitelisted calls in %s and fails closed", async mode => {
  vi.stubEnv("NEXBOT_PI_GUARD_TOKEN", "nonce");
  vi.stubEnv("NEXBOT_PI_PERMISSION_MODE", mode);
  const handlers = new Map<string, (event: object, ctx: object) => Promise<unknown>>();
  const moduleUrl = "data:text/javascript;base64," + Buffer.from(PI_GUARD_SOURCE).toString("base64");
  const guard = await import(/* @vite-ignore */ moduleUrl);
  guard.default({ on: handlers.set.bind(handlers) });
  const input = vi.fn(async (): Promise<string | undefined> => undefined);
  const call = (toolName: string) => handlers.get("tool_call")!({ toolName, toolCallId: "t", input: { path: "x" } }, { ui: { input } });
  for (const tool of ["read", "grep", "find", "ls"]) expect(await call(tool)).toBeUndefined();
  expect(input).not.toHaveBeenCalled();
  for (const tool of ["write", "edit"]) expect(Boolean(await call(tool))).toBe(mode === "ask");
  expect(await call("mcp")).toMatchObject({ block: true });
  expect(input).toHaveBeenLastCalledWith(PI_PERMISSION_PREFIX + "nonce", JSON.stringify({ tool: "mcp", toolCallId: "t", input: { path: "x" } }));
  input.mockResolvedValueOnce(JSON.stringify({ decision: "allow" }));
  expect(await call("bash")).toBeUndefined();
  input.mockResolvedValueOnce(JSON.stringify({ decision: "deny", message: "stop" }));
  expect(await call("bash")).toEqual({ block: true, reason: "stop" });
  input.mockResolvedValueOnce("invalid");
  expect(await call("bash")).toEqual({ block: true, reason: "用户拒绝了该操作" });
});
