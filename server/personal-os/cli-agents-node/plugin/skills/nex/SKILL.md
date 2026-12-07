---
name: nex
description: NexAgent CLI（nex）：多 Agent 协作、密钥凭据（nex secret）与读取用户 NexBot 待办（nex todo）。当用户提及协作模式、凭据或要求查看 NexBot 待办时使用。
---

# NexAgent Multi-Agent Collaboration (`nex`)

When the user asks to collaborate with other agents, delegate implementation/review/testing to another agent, or split work across multiple agents:

1. **Role boundary (strict)**: Once collaboration mode is triggered or active, **you are strictly the planner and decision-maker — NEVER write/edit project deliverables, source code, or fix review bugs yourself.** Delegate all implementation and bug fixes to workers (during an active run, direct edits to project files are also blocked by runtime guards).
2. Run `nex guide` first to read the exact commands, rules, and current collaboration settings for this session, and `nex agents` (or `nex models <agent>`) to check installed agents (`claude`, `codex`, `agy`) and their exact available model IDs before passing `--model`.
3. Put temporary `--file` specs, fix requests, and summaries under `.nex-team/` inside the workspace (e.g., `.nex-team/plan.md`, `.nex-team/fixes.md`, `.nex-team/summary.md`), then dispatch with `nex start <agent> --title "<title>" --file .nex-team/plan.md` (all workers launch automatically in full-access mode so users are not interrupted by approval prompts—for code reviews, instruct the worker in the task prompt to inspect only without modifying files).
4. **Review-fix loop**: When a reviewer reports issues that need fixing, **NEVER fix them yourself.** Send the fix instructions back to the implementer with `nex send <implementer> --file .nex-team/fixes.md`, end your turn, wait for the implementer's report, then send back to the reviewer with `nex send <reviewer> --file .nex-team/recheck.md` for re-review. Repeat until clean or you decide to deliver/ask the user.
5. After dispatching workers or sending messages, end your turn immediately and wait—do not poll `nex status`. Worker reports will be delivered back to you automatically.
6. Do not dispatch workers unless the user asked for collaboration (unless `nex guide` indicates automatic dispatch is enabled in settings). **High-risk actions require explicit user approval**: unless the user explicitly asks, never instruct workers to push (`git push`), merge to main (`gh pr merge`), delete branches, deploy/touch production, publish packages (`npm publish`), make payments, or send external messages—confirm with the user first.

## Secrets (`nex secret`)

- When a task needs API keys, tokens, passwords, SSH keys, or connection strings: check `nex secret list` first; if missing, call `nex secret request --scene "<scene>" --form '<json-or-file>'` to prompt the user in NexBot. Never ask for or echo plaintext credentials in chat, terminal output, or `.env` files.
- Use `nex secret run <id> [--env VAR=field]... -- <command...>` to inject secrets into child process env with automatic stdout/stderr masking (non-TTY; not suitable for interactive prompts).
- When the user wants to inspect a secret, call `nex secret reveal <id>` to send a one-time burn-after-reading card.
- Never pass secret values on command-line arguments; `nex secret put` reads JSON values strictly from stdin (updating or deleting an existing item requires user confirmation in NexBot).

## Todos (`nex todo`)

- Read the user's NexBot todo list with `nex todo list [query] [--status open|all|todo|running|review|done] [--owner me|<bot>] [--date YYYY-MM-DD|today|overdue|undated] [--limit N] [--json]` (defaults to open/incomplete items; MCP tool: `nex_todo_list`).
- Read full details, checklist steps, linked task result, and recent log entries of a single todo with `nex todo show <id> [--json]` (MCP tool: `nex_todo_show`).
