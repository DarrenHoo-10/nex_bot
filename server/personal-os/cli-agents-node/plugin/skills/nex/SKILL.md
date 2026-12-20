---
name: nex
description: NexAgent 协作与工具（`nex` / `nex_*`）：多 Agent 协作与独立评审（`nex start` / `nex send`）、查看设备与另开独立会话（`nex devices` / `nex open`）、密钥凭据（`nex secret`）、待办（`nex todo`）、记忆（`nex memory`）与知识库（`nex kb`）。
---

# NexAgent Multi-Agent Collaboration (`nex` / `nex_*`)

When the user asks to collaborate with other agents (e.g., Claude, Codex, Antigravity/`agy`), delegate implementation/review/testing, discuss a plan with another agent, or split work across multiple agents:

1. **Never bypass NexAgent collaboration**: in a NexBot-managed session, NEVER invoke `claude`, `codex`, or `agy` directly in Bash/PowerShell/shell for reviews, discussions, or sub-tasks (direct CLI invocations are blocked and break parent-child linking and automatic reporting), and do NOT use `nex open` for collaboration. Always dispatch via `nex start` (or MCP tool `nex_start`).
2. Focus on planning, dispatching work, making decisions, and following review findings through to resolution. Workers usually handle implementation and fixes. You can edit files directly when needed, for example to update a plan, documentation, or memory, or to make a small correction.
3. Run `nex guide` (or `nex_guide`) first to read the exact commands, rules, and current collaboration settings for this session, and `nex agents` (or `nex models <agent>`) to check installed agents (`claude`, `codex`, `agy`) and their exact available model IDs before passing `--model`.
4. Put temporary `--file` specs, fix requests, and summaries under `.nex-team/` inside the workspace (e.g., `.nex-team/plan.md`, `.nex-team/fixes.md`, `.nex-team/summary.md`), then dispatch with `nex start <agent> --title "<title>" --file .nex-team/plan.md [--cwd <absolute dir>]` (or pass `body` inline via MCP `nex_start`). Use `--cwd <absolute dir>` when reviewing or working in another local repo or existing git worktree. All workers launch automatically in full-access mode so users are not interrupted by approval prompts—for code reviews, instruct the worker in the task prompt to inspect only without modifying files.
5. **Reuse existing workers across rounds**: when a reviewer finds an issue, send fixes back with `nex send <implementer> --file .nex-team/fixes.md` and ask the same reviewer to recheck with `nex send <reviewer> --file .nex-team/recheck.md` instead of spawning new workers every round.
6. After dispatching workers or sending messages, end your turn immediately and wait—do not poll `nex status`. Worker reports will be delivered back to you automatically.
7. Do not dispatch workers unless the user asked for collaboration (unless `nex guide` indicates automatic dispatch is enabled in settings). **High-risk actions require explicit user approval**: unless the user explicitly asks, never instruct workers to push (`git push`), merge to main (`gh pr merge`), delete branches, deploy/touch production, publish packages (`npm publish`), make payments, or send external messages—confirm with the user first.

## Standalone Sessions (`nex open` / `nex devices`)

Only when the user **explicitly** requests a separate, unlinked NexAgent session or a session on another computer (NOT for collaboration or review), use `nex open <claude|codex|agy|zcode> [--text "first message" | --file <UTF-8 file>] [--model <id>] [--effort <level>]` (or `nex_open`). The new session has full access even if the caller is read-only or in plan mode. It opens in the current project by default. Use `nex open --list` for local harnesses.

For another computer, run `nex devices` first. Select an online device by ID or unique name, e.g. `nex open codex --device "Mac Air" --cwd "~/Projects/app" --text "Review the changes"`. Quote the target directory so `~` expands on the target. Do not guess a remote path or silently switch devices. `--file` reads a local file and sends its contents. Return the target and session key; do not expect a report or retry an uncertain launch. For collaboration or reviews where results should report back, always use `nex start` instead.

## Secrets (`nex secret`)

- When a task needs API keys, tokens, passwords, SSH keys, or connection strings: check `nex secret list` first; if missing, call `nex secret request --scene "<scene>" --form '<json-or-file>'` to prompt the user in NexBot. Never ask for or echo plaintext credentials in chat, terminal output, or `.env` files.
- Use `nex secret run <id> [--env VAR=field]... -- <command...>` to inject secrets into child process env with automatic stdout/stderr masking (non-TTY; not suitable for interactive prompts).
- When the user wants to inspect a secret, call `nex secret reveal <id>` to send a one-time burn-after-reading card.
- Never pass secret values on command-line arguments; `nex secret put` reads JSON values strictly from stdin (updating or deleting an existing item requires user confirmation in NexBot).

## Todos (`nex todo`)

- Read the user's NexBot todo list with `nex todo list [query] [--status open|all|todo|running|review|done] [--owner me|<bot>] [--date YYYY-MM-DD|today|overdue|undated] [--limit N] [--json]` (defaults to open/incomplete items; MCP tool: `nex_todo_list`).
- Read full details, checklist steps, linked task result, and recent log entries of a single todo with `nex todo show <id> [--json]` (MCP tool: `nex_todo_show`).

## Memory (`nex memory`)

- Hybrid recall (BM25 + local vectors + rerank): `nex memory recall <query> [--project <repo>|auto|all] [--include-kb] [--limit N] [--json]` (MCP: `nex_memory_recall`).
- Write and update (allowed by default; auto-deduplicated and queued for local embedding): `nex memory create --text "<content>" [--kind fact|decision|rule|lesson] [--project <repo>|auto|workspace]` and `nex memory update <id> --text "<content>" [--supersede] [--version N]`.
- Delete requires explicit owner approval via NexBot card: `nex memory delete <id> [--version N]`.
- Inspect health and embeddings: `nex memory list`, `nex memory show <id>`, `nex memory status`, `nex memory embed`.

## Knowledge Base (`nex kb` · LLM Wiki)

- Progressive disclosure: `nex kb list` → `nex kb toc <book>` → `nex kb read <book> [page]` or `nex kb search <query> [--book <book>]`.
- Authoring (allowed by default): `nex kb create-book --title "<title>"`, `nex kb create --book <book> --title "<page>" --file <path> [--slug <slug>] [--index]`, `nex kb update <book> <page> --file <path>`. Prefer splitting large domains into focused 2,000–6,000 char pages linked with `[[page_slug]]` and checking link integrity with `nex kb links <book>`.
- Delete requires explicit owner approval via NexBot card: `nex kb delete <book> [page] [--version N]`.
