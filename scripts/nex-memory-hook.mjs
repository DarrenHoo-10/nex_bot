#!/usr/bin/env node
// Lightweight NexBot memory hook adapter for standalone coding-agent sessions
// (Claude Code / Codex / Antigravity) running outside NexAgent terminals.
// Replaces the external `hindsight-coding-agents` hook plugin by talking directly
// to NexBot Core's unified memory endpoints (`/api/memory/auto-context` and
// `/api/memory/items/create`), sharing the exact same store, embeddings & rerank.
//
// Usage:
//   node scripts/nex-memory-hook.mjs start --cwd <dir> [--mode index|recall] [--prompt <text>]
//   node scripts/nex-memory-hook.mjs capture --cwd <dir> --text <decision> [--kind decision|rule|fact|lesson]
//
// Environment:
//   NEX_CORE_URL   Core base URL (default: http://127.0.0.1:8799)
//   NEX_CORE_TOKEN Owner bearer token

function argValue(argv, name) {
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === `--${name}` && argv[i + 1]) return argv[i + 1];
    if (a.startsWith(`--${name}=`)) return a.slice(name.length + 3);
  }
  return undefined;
}

async function main() {
  const [cmd, ...rest] = process.argv.slice(2);
  const baseUrl = (process.env.NEX_CORE_URL || "http://127.0.0.1:8799").replace(/\/+$/, "");
  const token = process.env.NEX_CORE_TOKEN?.trim() || "";
  if (!token) {
    process.stderr.write("缺少 NEX_CORE_TOKEN，已跳过 NexBot 自动记忆钩子。\n");
    process.exit(0);
  }
  const cwd = argValue(rest, "cwd") || process.cwd();
  const headers = {
    Authorization: `Bearer ${token}`,
    "Content-Type": "application/json",
  };

  if (cmd === "start") {
    const mode = argValue(rest, "mode") || "index";
    const prompt = argValue(rest, "prompt");
    const res = await fetch(`${baseUrl}/api/memory/auto-context`, {
      method: "POST",
      headers,
      body: JSON.stringify({ cwd, mode, ...(prompt ? { prompt } : {}) }),
      signal: AbortSignal.timeout(6000),
    });
    if (!res.ok) process.exit(0);
    const body = await res.json();
    if (typeof body?.text === "string" && body.text.trim()) {
      process.stdout.write(body.text.trim() + "\n");
    }
    return;
  }

  if (cmd === "capture") {
    const content = argValue(rest, "text")?.trim();
    if (!content) process.exit(0);
    const kind = argValue(rest, "kind") || "decision";
    const res = await fetch(`${baseUrl}/api/memory/items/create`, {
      method: "POST",
      headers,
      body: JSON.stringify({ cwd, kind, content, sourceKind: "session_auto" }),
      signal: AbortSignal.timeout(8000),
    });
    if (!res.ok) {
      process.stderr.write(`NexBot 自动记忆写入失败 (${res.status})\n`);
      process.exit(1);
    }
    return;
  }

  process.stderr.write("用法: node scripts/nex-memory-hook.mjs <start|capture> --cwd <dir> [--mode index|recall] [--prompt <text>] [--text <content>]\n");
  process.exit(1);
}

main().catch((err) => {
  process.stderr.write(`${err instanceof Error ? err.message : String(err)}\n`);
  process.exit(0);
});
