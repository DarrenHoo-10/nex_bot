// Regression tests for NexAgent shared team board CLI (`nex board`), MCP (`nex_board`),
// ask-mode auto-approval, native lead exposure, and tool guide synchronization.
import { spawn } from "node:child_process";
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { cliRef } from "../../../shared/cli-agents.ts";
import { HookServer, TurnTracker } from "./hooks.ts";
import {
  isAllowedNativeCommand,
  isNativeMutatingCommand,
  NATIVE_PUBLIC_TEAM_COMMANDS,
} from "./native-identity.ts";
import { renderNativeTeamSkill } from "./native-nex-skill.ts";
import {
  CODEX_NEX_MCP_SERVER,
  codexMcpArgs,
  ensureTeamBin,
  isSafeAutoApproveNexCommand,
  NEX_CLI_SOURCE,
  NEX_MCP_SOURCE,
  NEX_MCP_TOOL_NAMES,
} from "./team-cli.ts";

const cleanups: Array<() => Promise<void> | void> = [];
afterEach(async () => {
  for (const fn of cleanups.splice(0).reverse()) await fn();
});

function runNode(
  scriptPath: string,
  args: string[],
  options: { env: Record<string, string | undefined>; stdin?: string },
): Promise<{ code: number | null; stdout: string; stderr: string }> {
  return new Promise((resolve, reject) => {
    const childEnv: Record<string, string> = {};
    for (const [k, v] of Object.entries({ ...process.env, ...options.env })) {
      if (v !== undefined) childEnv[k] = v;
    }
    const child = spawn(process.execPath, [scriptPath, ...args], {
      env: childEnv,
      stdio: ["pipe", "pipe", "pipe"],
      shell: false,
    });
    let stdout = "";
    let stderr = "";
    child.stdout.setEncoding("utf8");
    child.stderr.setEncoding("utf8");
    child.stdout.on("data", (d) => { stdout += d; });
    child.stderr.on("data", (d) => { stderr += d; });
    child.on("error", reject);
    child.on("close", (code) => resolve({ code, stdout, stderr }));
    if (options.stdin !== undefined) child.stdin.write(options.stdin);
    child.stdin.end();
  });
}

describe("NexAgent shared team board CLI & MCP contract", () => {
  it("exposes nex_board in MCP tool allowlists, Codex ask-mode approvals, native identity, and skill docs", () => {
    expect(NEX_MCP_TOOL_NAMES).toContain("nex_board");
    expect(NEX_MCP_SOURCE).toContain('"nex_board"');
    expect(NEX_CLI_SOURCE).toContain("nex board <子命令>");

    expect(NATIVE_PUBLIC_TEAM_COMMANDS.has("board")).toBe(true);
    expect(isAllowedNativeCommand("cli", "board")).toBe(true);
    expect(isAllowedNativeCommand("codex-mcp", "board")).toBe(true);
    expect(isAllowedNativeCommand("codex-hook", "board")).toBe(false);
    expect(isNativeMutatingCommand("board", { action: "read" })).toBe(false);
    expect(isNativeMutatingCommand("board", { action: "post" })).toBe(true);
    expect(isNativeMutatingCommand("board", { action: "delete" })).toBe(true);

    const args = codexMcpArgs({
      node: "C:\\node\\node.exe",
      mcpScript: "C:\\data\\nex-mcp.mjs",
      pipe: "\\\\.\\pipe\\nexbot-hook-board",
      sessionToken: "tok.codex:1",
      allowInAsk: true,
    });
    expect(args).toContain(`mcp_servers.${CODEX_NEX_MCP_SERVER}.tools.nex_board.approval_mode="approve"`);

    const winSkill = renderNativeTeamSkill("win32");
    const posixSkill = renderNativeTeamSkill("darwin");
    for (const skill of [winSkill, posixSkill]) {
      expect(skill).toContain("`board`");
      expect(skill).toContain("`nex_board`");
      expect(skill).toContain("board read");
      expect(skill).toContain("board post");
    }
  });

  it("enforces workspace file scope for nex board --file in ask-mode auto-approval", () => {
    const root = mkdtempSync(path.join(os.tmpdir(), "nex-board-scope-"));
    const workspace = path.join(root, "repo");
    const outside = path.join(root, "outside.md");
    mkdirSync(path.join(workspace, ".nex-team"), { recursive: true });
    const inside = path.join(workspace, ".nex-team", "finding.md");
    writeFileSync(inside, "根因说明", "utf8");
    writeFileSync(outside, "TOP_SECRET", "utf8");
    cleanups.push(() => rmSync(root, { recursive: true, force: true }));

    expect(isSafeAutoApproveNexCommand("nex board read --after 3", workspace)).toBe(true);
    expect(isSafeAutoApproveNexCommand("nex board post --kind finding --file .nex-team/finding.md", workspace)).toBe(true);
    expect(isSafeAutoApproveNexCommand("nex board post --kind finding --file ../outside.md", workspace)).toBe(false);
    expect(isSafeAutoApproveNexCommand(`nex board update e1 --version 1 --file "${outside}"`, workspace)).toBe(false);
  });

  it("routes nex board CLI and nex_board MCP calls with command='board', clean args, and no scope/clientId leakage", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nex-board-cli-"));
    cleanups.push(() => rmSync(dir, { recursive: true, force: true }));

    const ref = cliRef("claude", "sess_board_1");
    const seen: Array<{ command: string; args: Record<string, unknown>; requestId?: string }> = [];
    const turns = new TurnTracker(() => true);
    const server = new HookServer({
      dir,
      emit: () => true,
      turns,
      active: () => true,
      isLive: (r) => r === ref,
      enableHttpFallback: true,
      teamCall: async (_callerRef, command, args, requestId) => {
        seen.push({ command, args, requestId });
        if (args.action === "delete" && args.entryId === "uncertain-1") {
          return {
            ok: false,
            status: "unknown",
            uncertain: true,
            error: "团队板写入结果未确认，请用 `nex board read` 核对后再操作。",
          };
        }
        return {
          ok: true,
          text: `BOARD_OK:${command}:${String(args.action ?? "")}`,
          data: { boardSeq: seen.length, echo: args },
        };
      },
    });
    await server.start();
    cleanups.push(() => server.close());

    const { binDir, mcpScript } = ensureTeamBin(dir, process.execPath);
    const nexMjs = path.join(binDir, "nex.mjs");
    const baseEnv = {
      NEX_PIPE: server.pipe,
      NEX_HTTP: server.httpUrl ?? undefined,
      NEX_SESSION: server.sessionTokenFor(ref),
    };

    const helpRes = await runNode(nexMjs, ["board", "--help"], { env: baseEnv });
    expect(helpRes.code).toBe(0);
    expect(helpRes.stdout).toContain("nex board <子命令>");

    const readRes = await runNode(nexMjs, ["board", "read", "--after", "4", "--include-closed", "--json"], { env: baseEnv });
    expect(readRes.code).toBe(0);
    expect(JSON.parse(readRes.stdout)).toMatchObject({ ok: true, text: "BOARD_OK:board:read" });

    const noteFile = path.join(dir, "finding.md");
    writeFileSync(noteFile, "来自文件的发现", "utf8");
    const longFile = path.join(dir, "too-long.md");
    writeFileSync(longFile, "长".repeat(301), "utf8");

    const tooLongRes = await runNode(nexMjs, ["board", "post", "--kind", "finding", "--file", longFile], { env: baseEnv });
    expect(tooLongRes.code).toBe(1);
    expect(tooLongRes.stderr).toContain("300");

    const postRes = await runNode(
      nexMjs,
      ["board", "post", "--kind", "finding", "--file", noteFile, "--ref", "entry:e0", "--ref", "url:https://example.com/a"],
      { env: baseEnv },
    );
    expect(postRes.code).toBe(0);
    expect(postRes.stdout.trim()).toBe("BOARD_OK:board:post");

    const updateRes = await runNode(
      nexMjs,
      ["board", "update", "e1", "--version", "2", "--text", "新摘要", "--clear-refs"],
      { env: baseEnv },
    );
    expect(updateRes.code).toBe(0);

    const claimRes = await runNode(nexMjs, ["board", "claim", "e1", "--version", "3", "--lease", "25"], { env: baseEnv });
    expect(claimRes.code).toBe(0);

    const renewRes = await runNode(nexMjs, ["board", "renew", "--entry-id", "e1", "--expected-version", "4", "--lease-minutes", "10"], { env: baseEnv });
    expect(renewRes.code).toBe(0);

    const resolveRes = await runNode(nexMjs, ["board", "resolve", "e1", "--version", "5", "--status", "dismissed"], { env: baseEnv });
    expect(resolveRes.code).toBe(0);

    const uncertainDel = await runNode(nexMjs, ["board", "delete", "uncertain-1", "--version", "6", "--json"], { env: baseEnv });
    expect(uncertainDel.code).toBe(2);
    expect(JSON.parse(uncertainDel.stdout)).toMatchObject({ ok: false, status: "unknown", uncertain: true });

    expect(seen.map((call) => ({ command: call.command, args: call.args }))).toEqual([
      { command: "board", args: { action: "read", afterSeq: 4, includeClosed: true } },
      {
        command: "board",
        args: {
          action: "post",
          kind: "finding",
          summary: "来自文件的发现",
          refs: [{ kind: "entry", id: "e0" }, { kind: "url", id: "https://example.com/a" }],
        },
      },
      { command: "board", args: { action: "update", entryId: "e1", expectedVersion: 2, summary: "新摘要", refs: [] } },
      { command: "board", args: { action: "claim", entryId: "e1", expectedVersion: 3, leaseMinutes: 25 } },
      { command: "board", args: { action: "renew", entryId: "e1", expectedVersion: 4, leaseMinutes: 10 } },
      { command: "board", args: { action: "resolve", entryId: "e1", expectedVersion: 5, status: "dismissed" } },
      { command: "board", args: { action: "delete", entryId: "uncertain-1", expectedVersion: 6 } },
    ]);
    for (const call of seen) {
      expect(call.args).not.toHaveProperty("groupId");
      expect(call.args).not.toHaveProperty("scope");
      expect(call.args).not.toHaveProperty("workId");
      expect(call.args).not.toHaveProperty("runId");
      expect(call.args).not.toHaveProperty("clientId");
    }

    // MCP tools/list exposes nex_board and tools/call validates forbidden fields & translates text -> summary.
    const mcpStdin = [
      JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2024-11-05" } }),
      JSON.stringify({ jsonrpc: "2.0", id: 2, method: "tools/list" }),
      JSON.stringify({ jsonrpc: "2.0", id: 3, method: "tools/call", params: { name: "nex_board", arguments: { action: "post", kind: "task", text: "由 MCP 发布" } } }),
      JSON.stringify({ jsonrpc: "2.0", id: 4, method: "tools/call", params: { name: "nex_board", arguments: { action: "read", groupId: "g1" } } }),
      JSON.stringify({ jsonrpc: "2.0", id: 5, method: "tools/call", params: { name: "nex_board", arguments: { action: "post", kind: "finding", summary: "x", clientId: "c1" } } }),
      JSON.stringify({ jsonrpc: "2.0", id: 6, method: "tools/call", params: { name: "nex_board", arguments: { action: "post", kind: "finding", file: noteFile } } }),
      JSON.stringify({ jsonrpc: "2.0", id: 7, method: "tools/call", params: { name: "nex_board", arguments: { action: "post", kind: "finding", summary: "超".repeat(301) } } }),
      JSON.stringify({ jsonrpc: "2.0", id: 8, method: "tools/call", params: { name: "nex_board", arguments: { action: "claim", entryId: "e1", expectedVersion: 1, leaseMinutes: 31 } } }),
      JSON.stringify({ jsonrpc: "2.0", id: 9, method: "tools/call", params: { name: "nex_board", arguments: { action: "resolve", entryId: "e1" } } }),
    ].join("\n") + "\n";
    const mcpRes = await runNode(mcpScript, [], { env: baseEnv, stdin: mcpStdin });
    expect(mcpRes.code).toBe(0);
    const frames = mcpRes.stdout
      .trim()
      .split("\n")
      .filter(Boolean)
      .map((line) => JSON.parse(line) as { id: number; result?: Record<string, unknown> });

    const listed = (frames.find((f) => f.id === 2)?.result?.tools ?? []) as Array<{ name: string; inputSchema: { properties?: Record<string, Record<string, unknown>> } }>;
    const boardTool = listed.find((t) => t.name === "nex_board");
    expect(boardTool).toBeDefined();
    expect(boardTool?.inputSchema.properties?.summary).toMatchObject({ maxLength: 300 });
    expect(boardTool?.inputSchema.properties?.leaseMinutes).toMatchObject({ minimum: 1, maximum: 30 });
    expect(boardTool?.inputSchema.properties).not.toHaveProperty("groupId");
    expect(boardTool?.inputSchema.properties).not.toHaveProperty("scope");
    expect(boardTool?.inputSchema.properties).not.toHaveProperty("workId");
    expect(boardTool?.inputSchema.properties).not.toHaveProperty("clientId");

    expect(frames.find((f) => f.id === 3)?.result).toMatchObject({ content: [{ type: "text", text: "BOARD_OK:board:post" }] });
    expect(seen.at(-1)).toMatchObject({ command: "board", args: { action: "post", kind: "task", summary: "由 MCP 发布" } });

    expect(frames.find((f) => f.id === 4)?.result).toMatchObject({ isError: true });
    expect(frames.find((f) => f.id === 5)?.result).toMatchObject({ isError: true });
    expect(frames.find((f) => f.id === 6)?.result).toMatchObject({ isError: true });
    expect(frames.find((f) => f.id === 7)?.result).toMatchObject({ isError: true });
    expect(frames.find((f) => f.id === 8)?.result).toMatchObject({ isError: true });
    expect(frames.find((f) => f.id === 9)?.result).toMatchObject({ isError: true });

    // Native MCP mode (`--native-codex`) also exposes nex_board while hiding non-team tools.
    const nativeListRes = await runNode(
      mcpScript,
      ["--native-codex"],
      {
        env: { NEX_PIPE: undefined, NEX_HTTP: undefined, NEX_SESSION: undefined, NEX_TEAM_ROLE: undefined },
        stdin: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/list" }) + "\n",
      },
    );
    expect(nativeListRes.code).toBe(0);
    const nativeTools = (JSON.parse(nativeListRes.stdout.trim()).result.tools as Array<{ name: string }>).map((t) => t.name);
    expect(nativeTools).toContain("nex_board");
    expect(nativeTools).not.toContain("nex_task");
    expect(nativeTools).not.toContain("nex_todo_list");
  });
});
