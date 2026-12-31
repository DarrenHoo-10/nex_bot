// Isolated local interactive preview for the NexAgent multi-agent collaboration ("协作") UI.
// Serves the NexBot frontend through Vite with an in-memory mock Core HTTP + WS API.
// Does not touch real databases, devices, or production Core.
import { createServer as createHttpServer } from "node:http";
import { createServer as createViteServer } from "vite";
import { WebSocketServer } from "ws";
import { projectConversation } from "../server/personal-os/cli-conversation.ts";
import { parseShellLaunches } from "../server/personal-os/cli-agents-node/shell-accounts.ts";
import { parseCliAccountUpsertInput } from "../shared/cli-accounts.ts";

const PORT = Number(process.env.NEXAGENT_TEAM_PREVIEW_PORT) || 5299;
const DEVICE_ID = "dev-win";
const NOW = Date.now();
const min = (n) => NOW - n * 60_000;
const hour = (n) => NOW - n * 3_600_000;

function teamCardText(meta, body = "") {
  return `<!--nexagent-team:${JSON.stringify(meta)}-->\n${body}`.trim();
}

const LEAD_1 = `${DEVICE_ID}:claude:lead-rate-limit`;
const W_AGY_1 = `${DEVICE_ID}:agy:worker-agy-1`;
const W_CODEX_1 = `${DEVICE_ID}:codex:worker-codex-1`;
const W_CLAUDE_TAKEOVER = `${DEVICE_ID}:claude:worker-claude-2`;
const W_AGY_AUTH = `${DEVICE_ID}:agy:worker-agy-auth`;
const W_CODEX_SILENT = `${DEVICE_ID}:codex:worker-codex-silent`;
const W_CLAUDE_BUSY = `${DEVICE_ID}:claude:worker-claude-busy`;
const W_CLAUDE_TEST = `${DEVICE_ID}:claude:worker-claude-1`;
const W_HIST_1 = `${DEVICE_ID}:codex:hist-research-1`;
const W_HIST_2 = `${DEVICE_ID}:agy:hist-bench-1`;

const QUOTA_RESET_AT = (() => {
  const target = new Date(NOW);
  target.setHours(3, 12, 0, 0);
  if (target.getTime() <= NOW) target.setDate(target.getDate() + 1);
  return target.getTime();
})();

export const PREVIEW_COLLAB_DISPATCH_ID = "collab-a2a-login";
export const PREVIEW_COLLAB_LEAD_KEY = LEAD_1;

const LEAD_2 = `${DEVICE_ID}:claude:lead-cache-compare`;
const W_CMP_A = `${DEVICE_ID}:agy:cmp-agy-1`;
const W_CMP_B = `${DEVICE_ID}:codex:cmp-codex-1`;

// A session mid-turn with the harness's own task list: shows the plan card and task rows.
const TONE = `${DEVICE_ID}:claude:tone-todo`;
const LEAD_3 = `${DEVICE_ID}:codex:lead-payment-idempotent`;
const FORK_3 = `${DEVICE_ID}:codex:fork-payment-edge`;
const W_PAY_FAIL = `${DEVICE_ID}:agy:pay-agy-fail`;

const devices = [
  {
    id: DEVICE_ID,
    name: "办公电脑 (Windows)",
    online: true,
    cliAgents: {
      version: 1,
      engines: ["claude", "codex", "agy"],
      forkEngines: ["claude", "codex"],
      features: ["search", "launchOptions", "attach", "models", "dirs", "permissions", "permissionModes", "skills", "gitBranch", "sessionManage", "accounts", "harnesses", "harnessInstall", "accountApi", "accountShell", "agyPool"],
      terminal: { name: "herdr-core", version: "0.1.21", ready: true },
    },
  },
];

// Accounts of the preview computer. The aliases go through the real parser; every key is synthetic.
let accountCount = 0;
const account = (engine, name, more = {}) => ({
  id: `acc_${++accountCount}`, engine, name, builtIn: false, isDefault: false, sharedHome: engine === "codex",
  continuationKey: `${engine}:home`, dirLabel: "", status: "ok", ...more,
});
let accounts = [
  account("claude", "默认", { builtIn: true, isDefault: true, dirLabel: "~/.claude", weekly: [{ usedPercent: 38, observedAt: NOW }] }),
  account("claude", "GLM", { api: { baseUrl: "https://open.example.com/api/anthropic", keyHint: "7f2c", model: "glm-5" }, team: true }),
  account("codex", "默认", { builtIn: true, isDefault: true, dirLabel: "~/.codex", weekly: [{ usedPercent: 64, observedAt: NOW }] }),
  account("agy", "默认", { id: "default:agy", builtIn: true, isDefault: true, dirLabel: "~/.gemini/antigravity-cli", weekly: [{ provider: "Gemini", usedPercent: 42, observedAt: NOW }] }),
  account("agy", "团队账号池", { agyPool: { gatewayUrl: "https://pool.example.test" }, team: true, status: "ok" }),
  account("agy", "备用账号池", { agyPool: { gatewayUrl: "https://expired-pool.example.test" }, status: "unauth", statusDetail: "账号池令牌已失效，请重新接入" }),
  account("agy", "实验室账号池", { agyPool: { gatewayUrl: "https://offline-pool.example.test" }, status: "unknown", statusDetail: "账号池无法连接" }),
];
devices[0].accounts = accounts;
const setAccounts = (next) => { accounts = devices[0].accounts = next; };
const shellLaunches = parseShellLaunches({
  aliases: `alias cc='ENABLE_TOOL_SEARCH=false CLAUDE_CODE_NO_FLICKER=1 ANTHROPIC_BASE_URL=https://api-1.example.com ANTHROPIC_AUTH_TOKEN=sk-synthetic-0000000000jdEA API_TIMEOUT_MS=3000000 CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1  claude --teammate-mode in-process --dangerously-skip-permissions'
alias ccglm='ANTHROPIC_BASE_URL=https://open.example.com/api/anthropic ANTHROPIC_AUTH_TOKEN=$GLM_KEY claude --model glm-5'
alias gs='git status'
alias cx='OPENAI_API_KEY=sk-synthetic-111111111111b9Qk codex -c openai_base_url="https://relay.example.com/v1" -m gpt-6.2-sol'`,
  functions: `kimi () {
\tlocal key=sk-synthetic-2222222222222m3Zp
\texport ANTHROPIC_BASE_URL=https://api.kimi.example.com/anthropic ANTHROPIC_API_KEY=$key
\tclaude "$@"
}
`,
  env: { GLM_KEY: "sk-synthetic-3333333333337f2c" },
}, "/Users/preview");

function handleAccounts(p, body) {
  if (p === "/api/cli-agents/accounts/probe") return { accounts };
  if (p === "/api/cli-agents/accounts/pool-scan") {
    const gatewayUrl = "https://local-pool.example.test";
    return { available: true, gatewayUrl, added: accounts.some((entry) => entry.agyPool?.gatewayUrl === gatewayUrl) };
  }
  if (p === "/api/cli-agents/accounts/shell-scan") return { imports: shellLaunches.map(({ id, name, engine, baseUrl, key, model }) => ({
    id, name, engine, baseUrl, keyHint: key.slice(-4), ...(model ? { model } : {}),
    added: accounts.some((entry) => entry.api?.baseUrl === baseUrl && entry.api.keyHint === key.slice(-4)),
  })) };
  if (p === "/api/cli-agents/accounts/shell-import") {
    setAccounts([...accounts, ...shellLaunches.filter((entry) => body.ids.includes(entry.id)).map(({ engine, name, baseUrl, key, model }) => (
      account(engine, name, { api: { baseUrl, keyHint: key.slice(-4), ...(model ? { model } : {}) } })))]);
    return { accounts };
  }
  if (p === "/api/cli-agents/accounts/default") {
    const chosen = accounts.find((entry) => entry.id === body.id);
    setAccounts(accounts.map((entry) => entry.engine === chosen?.engine ? { ...entry, isDefault: entry.id === body.id } : entry));
    return { ok: true };
  }
  if (p === "/api/cli-agents/accounts/remove") { setAccounts(accounts.filter((entry) => entry.id !== body.id)); return { ok: true }; }
  const input = parseCliAccountUpsertInput(body);
  if (!input) return null;
  const old = accounts.find((entry) => entry.id === input.id);
  const saved = {
    ...(old ?? account(input.engine, input.name, input.api || input.agyPool ? {} : { status: "unauth" })),
    name: input.name,
    team: input.team === true,
    ...(input.api ? { api: { baseUrl: input.api.baseUrl, keyHint: input.api.key?.slice(-4) ?? old?.api?.keyHint ?? "", ...(input.api.model ? { model: input.api.model } : {}) } } : {}),
    ...(input.agyPool ? { agyPool: { gatewayUrl: input.agyPool.gatewayUrl }, status: "ok", statusDetail: undefined } : {}),
  };
  setAccounts(old ? accounts.map((entry) => entry.id === old.id ? saved : entry) : [...accounts, saved]);
  return { account: saved };
}

let sessions = [
  // Lead 1: active run (3 workers) + 1 historical finished run (2 workers)
  {
    key: LEAD_1,
    deviceId: DEVICE_ID,
    engine: "claude",
    nativeId: "lead-rate-limit",
    configDir: "~/.claude",
    cwd: "D:\\ProgrammingProjects\\nex_bot",
    repoRoot: "D:\\ProgrammingProjects\\nex_bot",
    title: "登录接口限流方案",
    gitBranch: "feat/login-rate-limit",
    state: "idle",
    liveIn: "nexbot",
    terminal: "pane-lead-1",
    sendVia: "terminal",
    model: "opus",
    context: { used: 68_400, window: 200_000 },
    lastActivityAt: min(1),
    hidden: false,
    online: true,
  },
  {
    key: W_AGY_1,
    deviceId: DEVICE_ID,
    engine: "agy",
    nativeId: "worker-agy-1",
    configDir: "~/.gemini",
    cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1",
    repoRoot: "D:\\ProgrammingProjects\\nex_bot",
    title: "实现登录限流中间件",
    gitBranch: "team/login-rate-limit/agy-1",
    state: "idle",
    liveIn: "background",
    sendVia: "acp",
    model: "gemini-4-neon",
    context: { used: 42_000, window: 200_000 },
    lastActivityAt: min(0.5),
    hidden: false,
    online: true,
  },
  {
    key: W_CODEX_1,
    deviceId: DEVICE_ID,
    engine: "codex",
    nativeId: "worker-codex-1",
    configDir: "~/.codex",
    cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1",
    repoRoot: "D:\\ProgrammingProjects\\nex_bot",
    title: "审查登录限流",
    gitBranch: "team/login-rate-limit/agy-1",
    state: "stopped",
    liveIn: "nexbot",
    terminal: "pane-codex-1",
    sendVia: "terminal",
    model: "gpt-6.2-sol",
    context: { used: 31_500, window: 200_000 },
    lastActivityAt: min(2),
    hidden: false,
    online: true,
  },
  {
    key: W_CLAUDE_TAKEOVER,
    deviceId: DEVICE_ID,
    engine: "claude",
    nativeId: "worker-claude-2",
    configDir: "~/.claude",
    cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1",
    repoRoot: "D:\\ProgrammingProjects\\nex_bot",
    title: "审查登录限流（接手）",
    gitBranch: "team/login-rate-limit/agy-1",
    state: "running",
    liveIn: "nexbot",
    terminal: "pane-claude-2",
    sendVia: "terminal",
    model: "opus",
    context: { used: 18_400, window: 200_000 },
    lastActivityAt: min(0.3),
    hidden: false,
    online: true,
  },
  {
    key: W_AGY_AUTH,
    deviceId: DEVICE_ID,
    engine: "agy",
    nativeId: "worker-agy-auth",
    configDir: "~/.gemini",
    cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1",
    repoRoot: "D:\\ProgrammingProjects\\nex_bot",
    title: "验证异常登录响应头",
    gitBranch: "team/login-rate-limit/agy-1",
    state: "stopped",
    liveIn: "background",
    sendVia: "acp",
    model: "gemini-4-neon",
    lastActivityAt: min(3),
    hidden: false,
    online: true,
  },
  {
    key: W_CODEX_SILENT,
    deviceId: DEVICE_ID,
    engine: "codex",
    nativeId: "worker-codex-silent",
    configDir: "~/.codex",
    cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1",
    repoRoot: "D:\\ProgrammingProjects\\nex_bot",
    title: "压测并发登录限流",
    gitBranch: "team/login-rate-limit/agy-1",
    state: "idle",
    liveIn: "nexbot",
    model: "gpt-6.2-sol",
    lastActivityAt: min(4),
    hidden: false,
    online: true,
  },
  {
    key: W_CLAUDE_BUSY,
    deviceId: DEVICE_ID,
    engine: "claude",
    nativeId: "worker-claude-busy",
    configDir: "~/.claude",
    cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1",
    repoRoot: "D:\\ProgrammingProjects\\nex_bot",
    title: "补写限流配置迁移",
    gitBranch: "team/login-rate-limit/agy-1",
    state: "idle",
    liveIn: "nexbot",
    model: "sonnet",
    lastActivityAt: min(1.5),
    hidden: false,
    online: true,
  },
  {
    key: W_CLAUDE_TEST,
    deviceId: DEVICE_ID,
    engine: "claude",
    nativeId: "worker-claude-1",
    configDir: "~/.claude",
    cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1",
    repoRoot: "D:\\ProgrammingProjects\\nex_bot",
    title: "补充 Redis 降级单测",
    gitBranch: "team/login-rate-limit/agy-1",
    state: "waiting",
    waitingFor: "等待批准命令执行",
    liveIn: "nexbot",
    terminal: "pane-claude-test",
    sendVia: "terminal",
    model: "sonnet",
    context: { used: 24_800, window: 200_000 },
    lastActivityAt: min(1.2),
    hidden: false,
    online: true,
  },
  // Historical run workers under Lead 1 (folded under 历史协作 2)
  {
    key: W_HIST_1,
    deviceId: DEVICE_ID,
    engine: "codex",
    nativeId: "hist-research-1",
    configDir: "~/.codex",
    cwd: "D:\\ProgrammingProjects\\nex_bot",
    repoRoot: "D:\\ProgrammingProjects\\nex_bot",
    title: "调研滑动窗口与令牌桶",
    gitBranch: "feat/login-rate-limit",
    state: "stopped",
    liveIn: "nexbot",
    model: "gpt-6.2-astra",
    lastActivityAt: hour(5),
    hidden: false,
    online: true,
  },
  {
    key: W_HIST_2,
    deviceId: DEVICE_ID,
    engine: "agy",
    nativeId: "hist-bench-1",
    configDir: "~/.gemini",
    cwd: "D:\\ProgrammingProjects\\nex_bot",
    repoRoot: "D:\\ProgrammingProjects\\nex_bot",
    title: "编写压测基线脚本",
    gitBranch: "feat/login-rate-limit",
    state: "stopped",
    liveIn: "background",
    sendVia: "acp",
    model: "gemini-4-neon",
    lastActivityAt: hour(4.5),
    hidden: false,
    online: true,
  },
  // Lead 2: recently finished collaboration (kept expanded directly under lead)
  {
    key: LEAD_2,
    deviceId: DEVICE_ID,
    engine: "claude",
    nativeId: "lead-cache-compare",
    configDir: "~/.claude",
    cwd: "D:\\ProgrammingProjects\\nex_bot",
    repoRoot: "D:\\ProgrammingProjects\\nex_bot",
    title: "缓存穿透双方案对比",
    gitBranch: "main",
    state: "idle",
    liveIn: "nexbot",
    terminal: "pane-lead-2",
    sendVia: "terminal",
    model: "opus",
    lastActivityAt: min(25),
    hidden: false,
    online: true,
  },
  {
    key: W_CMP_A,
    deviceId: DEVICE_ID,
    engine: "agy",
    nativeId: "cmp-agy-1",
    configDir: "~/.gemini",
    cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-cache-agy-1",
    repoRoot: "D:\\ProgrammingProjects\\nex_bot",
    title: "布隆过滤器方案实现",
    gitBranch: "team/cache-compare/agy-1",
    state: "idle",
    liveIn: "background",
    sendVia: "acp",
    lastActivityAt: min(28),
    hidden: false,
    online: true,
  },
  {
    key: W_CMP_B,
    deviceId: DEVICE_ID,
    engine: "codex",
    nativeId: "cmp-codex-1",
    configDir: "~/.codex",
    cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-cache-codex-1",
    repoRoot: "D:\\ProgrammingProjects\\nex_bot",
    title: "Singleflight 空值缓存实现",
    gitBranch: "team/cache-compare/codex-1",
    state: "idle",
    liveIn: "nexbot",
    lastActivityAt: min(26),
    hidden: false,
    online: true,
  },
  {
    key: TONE,
    deviceId: DEVICE_ID,
    engine: "claude",
    nativeId: "tone-todo",
    configDir: "~/.claude",
    cwd: "D:\\ProgrammingProjects\\nex_bot",
    repoRoot: "D:\\ProgrammingProjects\\nex_bot",
    title: "设置页改为 Tone 风格",
    gitBranch: "nexagent/UI-UX-opt",
    state: "running",
    liveIn: "nexbot",
    terminal: "pane-tone",
    sendVia: "terminal",
    model: "opus",
    context: { used: 84_200, window: 200_000 },
    lastActivityAt: min(0.2),
    hidden: false,
    online: true,
  },
  // Lead 3: Codex lead in another repo + fork + cross-directory failed worker
  {
    key: LEAD_3,
    deviceId: DEVICE_ID,
    engine: "codex",
    nativeId: "lead-payment-idempotent",
    configDir: "~/.codex",
    cwd: "D:\\ProgrammingProjects\\nex_pay",
    repoRoot: "D:\\ProgrammingProjects\\nex_pay",
    title: "支付回调幂等重构",
    gitBranch: "fix/payment-idempotent",
    state: "idle",
    liveIn: "nexbot",
    terminal: "pane-lead-3",
    sendVia: "terminal",
    model: "gpt-6.2-sol",
    lastActivityAt: hour(2),
    hidden: false,
    online: true,
  },
  {
    key: FORK_3,
    deviceId: DEVICE_ID,
    engine: "codex",
    nativeId: "fork-payment-edge",
    configDir: "~/.codex",
    cwd: "D:\\ProgrammingProjects\\nex_pay",
    repoRoot: "D:\\ProgrammingProjects\\nex_pay",
    title: "排查超时重试边界（fork）",
    forkOf: "lead-payment-idempotent",
    gitBranch: "fix/payment-idempotent",
    state: "idle",
    liveIn: "nexbot",
    lastActivityAt: hour(1.8),
    hidden: false,
    online: true,
  },
  {
    key: W_PAY_FAIL,
    deviceId: DEVICE_ID,
    engine: "agy",
    nativeId: "pay-agy-fail",
    configDir: "~/.gemini",
    cwd: "D:\\Temp\\sandbox-verify",
    title: "回归支付沙箱对账脚本",
    state: "stopped",
    liveIn: "background",
    sendVia: "acp",
    lastActivityAt: hour(1.5),
    hidden: false,
    online: true,
  },
];

let workbench = [
  { id: "wb-lead-1", sessionKey: LEAD_1, deviceId: DEVICE_ID, engine: "claude", cwd: "D:\\ProgrammingProjects\\nex_bot", parentId: null, kind: "main", title: "登录接口限流方案", archived: false, deleted: false, version: 1, createdAt: hour(6), updatedAt: min(1) },
  { id: "wb-w-agy-1", sessionKey: W_AGY_1, deviceId: DEVICE_ID, engine: "agy", cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1", parentId: "wb-lead-1", kind: "worker", title: "实现登录限流中间件", archived: false, deleted: false, version: 1, createdAt: min(15), updatedAt: min(0.5) },
  { id: "wb-w-codex-1", sessionKey: W_CODEX_1, deviceId: DEVICE_ID, engine: "codex", cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1", parentId: "wb-lead-1", kind: "worker", title: "审查登录限流", archived: false, deleted: false, version: 1, createdAt: min(8), updatedAt: min(2) },
  { id: "wb-w-claude-2", sessionKey: W_CLAUDE_TAKEOVER, deviceId: DEVICE_ID, engine: "claude", cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1", parentId: "wb-lead-1", kind: "worker", title: "审查登录限流（接手）", archived: false, deleted: false, version: 1, createdAt: min(2), updatedAt: min(0.3) },
  { id: "wb-w-agy-auth", sessionKey: W_AGY_AUTH, deviceId: DEVICE_ID, engine: "agy", cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1", parentId: "wb-lead-1", kind: "worker", title: "验证异常登录响应头", archived: false, deleted: false, version: 1, createdAt: min(6), updatedAt: min(3) },
  { id: "wb-w-codex-silent", sessionKey: W_CODEX_SILENT, deviceId: DEVICE_ID, engine: "codex", cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1", parentId: "wb-lead-1", kind: "worker", title: "压测并发登录限流", archived: false, deleted: false, version: 1, createdAt: min(7), updatedAt: min(4) },
  { id: "wb-w-claude-busy", sessionKey: W_CLAUDE_BUSY, deviceId: DEVICE_ID, engine: "claude", cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1", parentId: "wb-lead-1", kind: "worker", title: "补写限流配置迁移", archived: false, deleted: false, version: 1, createdAt: min(5), updatedAt: min(1.5) },
  { id: "wb-w-claude-1", sessionKey: W_CLAUDE_TEST, deviceId: DEVICE_ID, engine: "claude", cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1", parentId: "wb-lead-1", kind: "worker", title: "补充 Redis 降级单测", archived: false, deleted: false, version: 1, createdAt: min(5), updatedAt: min(1.2) },
  { id: "wb-hist-1", sessionKey: W_HIST_1, deviceId: DEVICE_ID, engine: "codex", cwd: "D:\\ProgrammingProjects\\nex_bot", parentId: "wb-lead-1", kind: "worker", title: "调研滑动窗口与令牌桶", archived: false, deleted: false, version: 1, createdAt: hour(6), updatedAt: hour(5) },
  { id: "wb-hist-2", sessionKey: W_HIST_2, deviceId: DEVICE_ID, engine: "agy", cwd: "D:\\ProgrammingProjects\\nex_bot", parentId: "wb-lead-1", kind: "worker", title: "编写压测基线脚本", archived: false, deleted: false, version: 1, createdAt: hour(5.5), updatedAt: hour(4.5) },

  { id: "wb-lead-2", sessionKey: LEAD_2, deviceId: DEVICE_ID, engine: "claude", cwd: "D:\\ProgrammingProjects\\nex_bot", parentId: null, kind: "main", title: "缓存穿透双方案对比", archived: false, deleted: false, version: 1, createdAt: hour(1), updatedAt: min(25) },
  { id: "wb-cmp-a", sessionKey: W_CMP_A, deviceId: DEVICE_ID, engine: "agy", cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-cache-agy-1", parentId: "wb-lead-2", kind: "worker", title: "布隆过滤器方案实现", archived: false, deleted: false, version: 1, createdAt: min(45), updatedAt: min(28) },
  { id: "wb-cmp-b", sessionKey: W_CMP_B, deviceId: DEVICE_ID, engine: "codex", cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-cache-codex-1", parentId: "wb-lead-2", kind: "worker", title: "Singleflight 空值缓存实现", archived: false, deleted: false, version: 1, createdAt: min(44), updatedAt: min(26) },

  { id: "wb-tone", sessionKey: TONE, deviceId: DEVICE_ID, engine: "claude", cwd: "D:\\ProgrammingProjects\\nex_bot", parentId: null, kind: "main", title: "设置页改为 Tone 风格", archived: false, deleted: false, version: 1, createdAt: min(50), updatedAt: min(0.2) },
  { id: "wb-lead-3", sessionKey: LEAD_3, deviceId: DEVICE_ID, engine: "codex", cwd: "D:\\ProgrammingProjects\\nex_pay", parentId: null, kind: "main", title: "支付回调幂等重构", archived: false, deleted: false, version: 1, createdAt: hour(3), updatedAt: hour(2) },
  { id: "wb-fork-3", sessionKey: FORK_3, deviceId: DEVICE_ID, engine: "codex", cwd: "D:\\ProgrammingProjects\\nex_pay", parentId: "wb-lead-3", kind: "fork", title: "排查超时重试边界（fork）", archived: false, deleted: false, version: 1, createdAt: hour(2.2), updatedAt: hour(1.8) },
  { id: "wb-pay-fail", sessionKey: W_PAY_FAIL, deviceId: DEVICE_ID, engine: "agy", cwd: "D:\\Temp\\sandbox-verify", parentId: "wb-lead-3", kind: "worker", title: "回归支付沙箱对账脚本", archived: false, deleted: false, version: 1, createdAt: hour(2), updatedAt: hour(1.5) },
];

let teamRuns = [
  {
    id: "team_run_login_2",
    leadKey: LEAD_1,
    title: "登录限流实现与审查",
    status: "active",
    limit: 5,
    createdAt: min(15),
    updatedAt: min(0.5),
    workers: [
      {
        id: "wk-agy-1",
        runId: "team_run_login_2",
        name: "agy-1",
        engine: "agy",
        sessionKey: W_AGY_1,
        cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1",
        role: "实现",
        title: "实现登录限流中间件",
        permissions: "full",
        model: "gemini-4-neon",
        status: "stopped",
        phase: "needs_decision",
        reviewRound: 1,
        reviewRounds: 3,
        stop: { kind: "quota", text: "额度用完", resetsAt: QUOTA_RESET_AT },
        canHandoff: true,
        context: { used: 42_000, window: 200_000 },
        createdAt: min(15),
        updatedAt: min(0.5),
      },
      {
        id: "wk-codex-1",
        runId: "team_run_login_2",
        name: "codex-1",
        engine: "codex",
        sessionKey: W_CODEX_1,
        cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1",
        role: "审查",
        title: "审查登录限流",
        permissions: "readonly",
        model: "gpt-6.2-sol",
        status: "stopped",
        handedTo: "claude-2",
        canHandoff: false,
        findingsCount: 2,
        context: { used: 31_500, window: 200_000 },
        createdAt: min(8),
        updatedAt: min(2),
      },
      {
        id: "wk-claude-2",
        runId: "team_run_login_2",
        name: "claude-2",
        engine: "claude",
        sessionKey: W_CLAUDE_TAKEOVER,
        cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1",
        role: "审查",
        title: "审查登录限流（接手）",
        permissions: "readonly",
        model: "opus",
        status: "running",
        takenFrom: "codex-1",
        canHandoff: true,
        phase: "reviewing",
        reviewRound: 2,
        reviewRounds: 3,
        context: { used: 18_400, window: 200_000 },
        createdAt: min(2),
        updatedAt: min(0.3),
      },
      {
        id: "wk-agy-auth",
        runId: "team_run_login_2",
        name: "agy-auth",
        engine: "agy",
        sessionKey: W_AGY_AUTH,
        cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1",
        role: "测试",
        title: "验证异常登录响应头",
        permissions: "ask",
        model: "gemini-4-neon",
        status: "stopped",
        stop: { kind: "auth", text: "登录已失效，需重新登录或换人" },
        canHandoff: true,
        createdAt: min(6),
        updatedAt: min(3),
      },
      {
        id: "wk-codex-silent",
        runId: "team_run_login_2",
        name: "codex-silent",
        engine: "codex",
        sessionKey: W_CODEX_SILENT,
        cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1",
        role: "压测",
        title: "压测并发登录限流",
        permissions: "full",
        model: "gpt-6.2-sol",
        status: "stopped",
        stop: { kind: "no_report", text: "本轮正常结束但未汇报结果" },
        canHandoff: true,
        createdAt: min(7),
        updatedAt: min(4),
      },
      {
        id: "wk-claude-busy",
        runId: "team_run_login_2",
        name: "claude-busy",
        engine: "claude",
        sessionKey: W_CLAUDE_BUSY,
        cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1",
        role: "迁移",
        title: "补写限流配置迁移",
        permissions: "full",
        model: "sonnet",
        status: "stopped",
        stop: { kind: "network", text: "网络连接中断" },
        canHandoff: true,
        createdAt: min(5),
        updatedAt: min(1.5),
      },
      {
        id: "wk-claude-1",
        runId: "team_run_login_2",
        name: "claude-1",
        engine: "claude",
        sessionKey: W_CLAUDE_TEST,
        cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1",
        role: "测试",
        title: "补充 Redis 降级单测",
        permissions: "ask",
        model: "sonnet",
        status: "waiting",
        canHandoff: true,
        context: { used: 24_800, window: 200_000 },
        createdAt: min(5),
        updatedAt: min(1.2),
      },
    ],
  },
  {
    id: "team_run_login_1",
    leadKey: LEAD_1,
    title: "限流算法预研与压测基线",
    status: "finished",
    limit: 5,
    summary: "已对比固定窗口与滑动日志，基线 QPS 4200，确定采用 Redis ZSET 滑动窗口 + 本地内存降级。",
    createdAt: hour(6),
    updatedAt: hour(4.5),
    finishedAt: hour(4.5),
    workers: [
      {
        id: "wk-hist-1",
        runId: "team_run_login_1",
        name: "codex-1",
        engine: "codex",
        sessionKey: W_HIST_1,
        cwd: "D:\\ProgrammingProjects\\nex_bot",
        role: "调研",
        title: "调研滑动窗口与令牌桶",
        permissions: "readonly",
        status: "reported",
        createdAt: hour(6),
        updatedAt: hour(5),
      },
      {
        id: "wk-hist-2",
        runId: "team_run_login_1",
        name: "agy-1",
        engine: "agy",
        sessionKey: W_HIST_2,
        cwd: "D:\\ProgrammingProjects\\nex_bot",
        role: "压测",
        title: "编写压测基线脚本",
        permissions: "full",
        status: "reported",
        createdAt: hour(5.5),
        updatedAt: hour(4.5),
      },
    ],
  },
  {
    id: "team_run_cache_1",
    leadKey: LEAD_2,
    title: "双方案对比（布隆 vs Singleflight）",
    status: "finished",
    limit: 5,
    summary: "两版均已跑通基准测试，最终推荐 Singleflight + 30s 短空值缓存，无需额外维护布隆过滤器同步。",
    createdAt: min(45),
    updatedAt: min(25),
    finishedAt: min(25),
    workers: [
      {
        id: "wk-cmp-a",
        runId: "team_run_cache_1",
        name: "agy-1",
        engine: "agy",
        sessionKey: W_CMP_A,
        cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-cache-agy-1",
        role: "方案 A",
        title: "布隆过滤器方案实现",
        permissions: "full",
        status: "reported",
        createdAt: min(45),
        updatedAt: min(28),
      },
      {
        id: "wk-cmp-b",
        runId: "team_run_cache_1",
        name: "codex-1",
        engine: "codex",
        sessionKey: W_CMP_B,
        cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-cache-codex-1",
        role: "方案 B",
        title: "Singleflight 空值缓存实现",
        permissions: "full",
        status: "reported",
        createdAt: min(44),
        updatedAt: min(26),
      },
    ],
  },
  {
    id: "team_run_pay_1",
    leadKey: LEAD_3,
    title: "支付沙箱回归验证",
    status: "finished",
    limit: 5,
    summary: "沙箱环境变量缺失导致回归脚本启动失败，待补齐凭据后重跑。",
    createdAt: hour(2),
    updatedAt: hour(1.5),
    finishedAt: hour(1.5),
    workers: [
      {
        id: "wk-pay-fail",
        runId: "team_run_pay_1",
        name: "agy-1",
        engine: "agy",
        sessionKey: W_PAY_FAIL,
        cwd: "D:\\Temp\\sandbox-verify",
        role: "回归",
        title: "回归支付沙箱对账脚本",
        permissions: "ask",
        status: "failed",
        createdAt: hour(2),
        updatedAt: hour(1.5),
      },
    ],
  },
];

// Usage statistics for the settings page, so the model table (sorting, totals) has rows to show.
const metric = (value, extra = {}) => ({ value, coverage: "exact", ...extra });
const usage = (key, totalTokens, requestCount, share, p50, cache, usd) => ({
  key, name: key, totalTokens, inputTokens: Math.round(totalTokens * 0.78), outputTokens: Math.round(totalTokens * 0.22),
  cacheReadTokens: Math.round(totalTokens * cache * 0.7), cacheWriteTokens: 0, reasoningTokens: 0, requestCount, share,
  cacheHitRate: metric(cache), outputTps: metric(p50, { p50, mean: p50 * 1.08, p99: p50 * 1.9 }),
  estimatedCosts: [{ currency: "USD", amount: String(usd), coverage: "complete" }],
});
const STAT_MODELS = [
  usage("claude-opus-4-5", 4_820_000, 612, 0.46, 58, 0.82, 41.2),
  usage("gpt-5.2-codex", 2_910_000, 488, 0.28, 74, 0.67, 18.6),
  usage("gemini-3-pro", 1_640_000, 301, 0.16, 96, 0.41, 7.9),
  usage("claude-sonnet-4-5", 1_050_000, 260, 0.10, 81, 0.74, 5.3),
];
const STAT_AGENTS = [usage("claude", 5_870_000, 872, 0.56, 62, 0.8, 46.5), usage("codex", 2_910_000, 488, 0.28, 74, 0.67, 18.6), usage("agy", 1_640_000, 301, 0.16, 96, 0.41, 7.9)];
function statsResponse(kind) {
  const totalTokens = STAT_MODELS.reduce((sum, item) => sum + item.totalTokens, 0);
  if (kind === "models") return { configured: true, period: "7d", models: STAT_MODELS, agents: STAT_AGENTS, trendMode: "model", seriesKeys: [], trendPoints: [] };
  if (kind === "skills") return { configured: true, period: "7d", items: [] };
  if (kind === "quotas") return { configured: true, devices: [] };
  if (kind === "activity") return { configured: true, supported: false, period: "7d", items: [] };
  // 28 days of usage (two quiet days) and an afternoon peak, for the overview's insight cards (§11.9).
  const today = new Date(Date.now() + 8 * 3_600_000);
  const DAILY = [0.9, 1.4, 0, 1.1, 1.6, 0.7, 1.2, 1.0, 1.3, 0.8, 0, 1.5, 1.7, 1.1, 1.9, 1.4, 2.1, 1.6, 0.9, 1.8, 2.4, 1.7, 2.2, 1.5, 0, 2.0, 2.3, 2.8];
  const calendar = DAILY.map((scale, index) => {
    const date = new Date(today); date.setUTCDate(date.getUTCDate() - (DAILY.length - 1 - index));
    return { date: date.toISOString().slice(0, 10), totalTokens: Math.round(scale * 420_000), activeTimeMs: Math.round(scale * 3_600_000), level: Math.min(4, Math.ceil(scale * 1.6)) };
  });
  const HOURS = [0, 0, 0, 0, 0, 0, 0, 0.1, 0.4, 0.9, 1.2, 1.0, 0.5, 0.8, 1.6, 1.9, 1.4, 1.1, 0.6, 0.4, 0.7, 0.5, 0.2, 0.05];
  const hourlyDistribution = { peakHour: 15, buckets: HOURS.map((scale, hour) => ({ hour, totalTokens: Math.round(scale * 300_000), outputTokens: Math.round(scale * 60_000), requestCount: Math.round(scale * 40), outputTps: metric(scale ? 60 + hour : null) })) };
  return {
    configured: true, period: "7d", calendar, hourlyDistribution, devices: [], availableAgents: ["claude", "codex", "agy"], availableModels: STAT_MODELS.map((item) => item.key),
    trendUnavailable: true, models: STAT_MODELS, agents: STAT_AGENTS,
    summary: {
      totalTokens, inputTokens: Math.round(totalTokens * 0.78), outputTokens: Math.round(totalTokens * 0.22), cacheReadTokens: 0, cacheWriteTokens: 0,
      reasoningTokens: 0, cacheHitRate: metric(0.71), outputTps: metric(68, { p99: 120 }), estimatedCosts: [{ currency: "USD", amount: "73.0", coverage: "complete" }],
      activeTimeMs: 0, activeDays: 5, currentStreakDays: 3, longestStreakDays: 5, sessionCount: 42, childSessionCount: 9,
      modelRequestCount: 1661, toolCallCount: 0, skillUseCount: 0, codeAddedLines: 0, codeRemovedLines: 0, codeFileTouchCount: 0,
    },
  };
}

// The Tone session asks three questions at once (radio, multi-select, radio with descriptions).
// Reloading the page brings it back after it was answered, so the card can be tried again.
const toneQuestion = () => ({
  id: `req-tone-ask-${Date.now().toString(36)}`,
  key: TONE,
  kind: "question",
  tool: "AskUserQuestion",
  summary: "待办页改版的三个决定",
  questions: [
    { question: "待办列表按什么分组？", header: "分组", options: [{ label: "按截止日期" }, { label: "按项目" }, { label: "不分组" }] },
    { question: "每一行要显示哪些信息？", header: "信息", multiSelect: true, options: [{ label: "截止时间" }, { label: "来源会话" }, { label: "负责的 Agent" }] },
    { question: "完成的待办怎么处理？", header: "完成项", options: [
      { label: "折叠到底部", description: "保留当天完成的，第二天自动收起" },
      { label: "直接隐藏", description: "需要时从筛选里找回" },
    ] },
  ],
  createdAt: Date.now(),
  expiresAt: Date.now() + 3_600_000,
});

// A Claude Edit waiting for permission: the card shows the change it would make (§11).
const EDIT_REQUEST = {
  id: "req-claude-edit-1",
  key: W_CLAUDE_TEST,
  kind: "permission",
  tool: "Edit",
  summary: "server/auth/rate-limit.ts",
  detail: JSON.stringify({
    file_path: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1\\server\\auth\\rate-limit.ts",
    old_string: "export function windowStart(now: number, windowMs: number) {\n  return now - windowMs;\n}",
    new_string: "export function windowStart(now: number, windowMs: number) {\n  // align to the window boundary so every node agrees\n  return Math.floor(now / windowMs) * windowMs;\n}",
  }),
  always: true,
  createdAt: min(1.3),
  expiresAt: NOW + 3_600_000,
};

// A Codex command nobody answered in time: the lapsed card offers 让它重试 (§11).
const LAPSED_REQUEST = {
  id: "req-codex-lapsed-1", key: W_CODEX_1, kind: "permission", tool: "shell",
  summary: "pnpm test server/auth --reporter=dot", createdAt: min(40), expiresAt: NOW - 20 * 60_000,
};

let pendingRequests = [
  toneQuestion(),
  EDIT_REQUEST,
  LAPSED_REQUEST,
  {
    id: "req-claude-test-1",
    key: W_CLAUDE_TEST,
    kind: "permission",
    tool: "Bash",
    summary: "pnpm vitest run server/auth/rate-limit.test.ts",
    detail: JSON.stringify({ command: "pnpm vitest run server/auth/rate-limit.test.ts", cwd: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\team-login-agy-1" }, null, 2),
    always: true,
    createdAt: min(1.2),
    expiresAt: NOW + 3_600_000,
  },
];

let teamSettings = {
  dispatchMode: "prompt",
  maxWorkers: 5,
  allowNexInAsk: true,
  enabledEngines: ["claude", "codex", "agy"],
  installedEngines: ["claude", "codex", "agy"],
  defaultPermissions: { claude: "default", codex: "readonly", agy: "full" },
  limits: { mailPerHour: 1000, idlePauseHours: 24, circuitBreakerFailures: 3 },
};

const TONE_BEFORE = ".na-stage .cli-app .cli-row[aria-current=\"true\"] {\n  background: var(--na-selected);\n}\n.na-stage .cli-app .cli-row:hover {\n  background: var(--na-hover);\n}";
const TONE_AFTER = ".na-stage .cli-app .cli-row[aria-current=\"true\"] {\n  background: var(--na-paper);\n  box-shadow: var(--shadow-raised);\n}\n.na-stage .cli-app .cli-row:hover {\n  background: transparent;\n}";
const todos = (rows) => JSON.stringify({ todos: rows.map(([content, status]) => ({ content, status, activeForm: content })) });
const transcripts = {
  [TONE]: [
    { kind: "user", id: "tn-u1", ts: min(42), text: "把会话列表的选中态改成浮起的白纸" },
    { kind: "tool", id: "tn-t1", ts: min(41.5), name: "TodoWrite", status: "ok", output: "Todos updated",
      input: todos([["读取会话列表的样式", "completed"], ["把选中态改成浮起的白纸", "completed"], ["检查深色模式", "completed"]]) },
    { kind: "tool", id: "tn-t2", ts: min(41), name: "Read", input: "src/personal/cli-agents/cli-agents.css", status: "ok", output: "1086 lines" },
    { kind: "tool", id: "tn-t3", ts: min(40), name: "Edit", input: "src/personal/tone.css", status: "ok", output: "Updated",
      edits: [{ path: "src/personal/tone.css", before: TONE_BEFORE, after: TONE_AFTER }] },
    { kind: "assistant", id: "tn-a1", ts: min(38), replyPhase: "final", text: "选中态已经改成浮起的白纸：浅色用白底加 0.5px 发丝环，深色用 `#222220`，悬停不再压暗整行。\n\n```css\n.na-stage .cli-app .cli-row[aria-current=\"true\"] {\n  background: var(--na-paper);\n  box-shadow: var(--shadow-raised); /* 浮起的白纸 */\n}\n```" },
    { kind: "user", id: "tn-u2", ts: min(1.1), text: "把待办页改成 Tone 风格" },
    { kind: "tool", id: "tn-t4", ts: min(1.05), name: "TodoWrite", status: "ok", output: "Todos updated",
      input: todos([["读取待办页的样式和组件", "completed"], ["把写死的颜色换成语义变量", "completed"], ["统一分组卡片和分隔线", "completed"], ["调整计划面板和日历选择器", "in_progress"], ["跑 lint 和 typecheck", "pending"]]) },
    { kind: "tool", id: "tn-t5", ts: min(1), name: "Read", input: "src/personal/todo/todo.css", status: "ok", output: "2480 lines" },
    { kind: "tool", id: "tn-t6", ts: min(0.9), name: "Task", status: "ok", output: "对比度均达到 4.5:1，12 处已调整。",
      input: JSON.stringify({ description: "检查深色模式对比度", prompt: "检查待办页深色模式下的文字对比度" }) },
    { kind: "tool", id: "tn-t7", ts: min(0.6), name: "Bash", status: "ok", output: "Command running in background with ID: bash_3",
      input: JSON.stringify({ command: "corepack pnpm exec vite --port 5173", run_in_background: true }) },
    { kind: "tool", id: "tn-t8", ts: min(0.2), name: "Edit", input: "src/personal/todo/todo.css", status: "running" },
  ],
  [LEAD_1]: [
    { kind: "user", id: "l1-u1", ts: min(18), text: "方案你出，实现交给 agy，做完让 codex 只读审查，再派一个 claude 补 Redis 降级单测，最后给我结果。" },
    {
      kind: "assistant",
      id: "l1-a1",
      ts: min(16),
      replyPhase: "final",
      text: "收到，我已梳理现有登录路由与 Redis 客户端结构，方案写入 `plan.md`：\n\n1. **限流键**：按 `ip` + `account` 双维度计数（IP 30 次/分钟，账号 8 次/5 分钟）。\n2. **滑动窗口**：Redis Lua 脚本原子执行 `ZREMRANGEBYSCORE` + `ZCARD` + `ZADD`，并写入 `Retry-After` 响应头。\n3. **故障降级**：Redis 超时超过 150ms 自动切回进程内 LRU 计数桶，不阻断正常登录。\n\n我现在把实现任务派给 **AGY**。",
    },
    {
      kind: "user",
      id: "l1-card-1",
      ts: min(15),
      text: teamCardText({
        kind: "task",
        heading: "主会话 → AGY · 实现",
        subtitle: "实现登录限流中间件",
        actorEngine: "claude",
        targetSessionKey: W_AGY_1,
        role: "实现",
      }, "按 `plan.md` 在新 worktree `team/login-rate-limit/agy-1` 中实现 `server/auth/rate-limit.ts` 及登录路由接入，并覆盖基础单测。"),
    },
    {
      kind: "user",
      id: "l1-card-2",
      ts: min(9),
      text: teamCardText({
        kind: "report",
        heading: "AGY · 完成报告",
        subtitle: "实现登录限流中间件",
        actorEngine: "agy",
        sourceSessionKey: W_AGY_1,
        role: "实现",
        outcome: "succeeded",
        files: ["server/auth/rate-limit.ts", "server/auth/login-route.ts", "server/auth/rate-limit.test.ts"],
      }, "已完成双维度 Redis 滑动窗口限流与本地降级桶，基础 14 条用例通过；等待主控安排审查。"),
    },
    {
      kind: "user",
      id: "l1-card-3",
      ts: min(2),
      text: teamCardText({
        kind: "review",
        heading: "Codex · 审查：2 个问题",
        subtitle: "只读审查 · agy-1 工作树",
        actorEngine: "codex",
        sourceSessionKey: W_CODEX_1,
        role: "审查",
        outcome: "succeeded",
        findings: [
          { severity: "high", file: "server/auth/rate-limit.ts", line: 84, issue: "X-Forwarded-For 未校验可信代理列表，客户端可伪造 IP 绕过限流。" },
          { severity: "medium", file: "server/auth/rate-limit.ts", line: 129, issue: "Redis 降级切换时未重置本地桶过期计时器，可能造成首分钟放宽 2 倍配额。" },
        ],
      }, "其余 Lua 脚本原子性与响应头处理符合方案要求。"),
    },
    {
      kind: "user",
      id: "l1-card-4",
      ts: min(1),
      text: teamCardText({
        kind: "followup",
        heading: "主会话 → AGY · 修改要求",
        subtitle: "跟进修复 2 项审查问题",
        actorEngine: "claude",
        targetSessionKey: W_AGY_1,
        role: "实现",
      }, "请优先修复 Codex 指出的两处问题：1）从已配置 `trustedProxies` 提取真实 IP；2）降级切入本地桶时严格按窗口截止时间对齐。同时已派 `claude-1` 补充 Redis 降级单测。"),
    },
    {
      kind: "assistant",
      id: "l1-a2",
      ts: min(0.8),
      replyPhase: "final",
      text: "已将 Codex 的 2 条审查意见转给 `agy-1` 修复，并并行派 `claude-1` 补齐 Redis 降级路径单测（当前 `claude-1` 有一条命令审批等待你确认）。修复完成后我会再请 `codex-1` 复审。",
    },
  ],
  [W_AGY_1]: [
    {
      kind: "user",
      id: "w1-card-1",
      ts: min(15),
      text: teamCardText({
        kind: "task",
        heading: "主会话 · 任务派发",
        subtitle: "实现登录限流中间件",
        actorEngine: "claude",
        sourceSessionKey: LEAD_1,
        role: "实现",
      }, "请按 `plan.md` 实现登录限流中间件与路由接入；完成后运行 `nex report` 汇报改动文件与测试结果。"),
    },
    { kind: "tool", id: "w1-t1", ts: min(13), name: "write_file", input: "server/auth/rate-limit.ts", status: "ok", output: "Created 164 lines" },
    { kind: "tool", id: "w1-t2", ts: min(11), name: "Bash", input: "pnpm vitest run server/auth/rate-limit.test.ts", status: "ok", output: "14 passed (14)" },
    {
      kind: "assistant",
      id: "w1-a1",
      ts: min(9),
      replyPhase: "final",
      text: "已完成首版实现并通过 14 条单元测试，已调用 `nex report` 汇报给主会话。",
    },
    {
      kind: "user",
      id: "w1-card-2",
      ts: min(1),
      text: teamCardText({
        kind: "followup",
        heading: "主会话 · 修改要求",
        subtitle: "修复 Codex 审查指出的 2 个问题",
        actorEngine: "claude",
        sourceSessionKey: LEAD_1,
        role: "实现",
      }, "1. `rate-limit.ts:84` 校验 `trustedProxies`；\n2. `rate-limit.ts:129` 对齐降级本地桶过期时间。"),
    },
    { kind: "tool", id: "w1-t3", ts: min(0.5), name: "edit_file", input: "server/auth/rate-limit.ts", status: "running" },
  ],
  [W_CODEX_1]: [
    {
      kind: "user",
      id: "w2-card-1",
      ts: min(8),
      text: teamCardText({
        kind: "task",
        heading: "主会话 · 任务派发",
        subtitle: "只读审查登录限流实现",
        actorEngine: "claude",
        sourceSessionKey: LEAD_1,
        role: "审查",
      }, "在 `agy-1` 的 worktree 中只读审查 `server/auth/rate-limit.ts` 与路由接入，重点核对代理头信任、竞态与降级边界。"),
    },
    { kind: "tool", id: "w2-t1", ts: min(6), name: "Bash", input: "git diff main -- server/auth/", status: "ok", output: "3 files changed, 214 insertions(+)" },
    {
      kind: "user",
      id: "w2-card-2",
      ts: min(2),
      text: teamCardText({
        kind: "review",
        heading: "已汇报审查结果 · 2 个问题",
        actorEngine: "codex",
        outcome: "succeeded",
        findings: [
          { severity: "high", file: "server/auth/rate-limit.ts", line: 84, issue: "X-Forwarded-For 未校验可信代理列表，客户端可伪造 IP 绕过限流。" },
          { severity: "medium", file: "server/auth/rate-limit.ts", line: 129, issue: "Redis 降级切换时未重置本地桶过期计时器，可能造成首分钟放宽 2 倍配额。" },
        ],
      }),
    },
  ],
  [W_CLAUDE_TAKEOVER]: [
    {
      kind: "user",
      id: "wtk-1",
      ts: min(2),
      text: teamCardText({
        kind: "task",
        heading: "主会话 → Claude · 接手审查",
        subtitle: "接手 codex-1 审查登录限流",
        actorEngine: "claude",
        sourceSessionKey: LEAD_1,
        role: "审查",
      }, "已接手 `codex-1` 的第 2 轮审查，继续核对代理头校验与本地降级桶边界。"),
    },
    { kind: "tool", id: "wtk-t1", ts: min(0.5), name: "Read", input: "server/auth/rate-limit.ts", status: "running" },
  ],
  [W_AGY_AUTH]: [
    {
      kind: "user",
      id: "wau-1",
      ts: min(6),
      text: teamCardText({
        kind: "task",
        heading: "主会话 · 任务派发",
        subtitle: "验证异常登录响应头",
        actorEngine: "claude",
        sourceSessionKey: LEAD_1,
        role: "测试",
      }, "校验 429 响应的 Retry-After 和 X-RateLimit-Remaining 响应头。"),
    },
    { kind: "notice", id: "wau-n1", ts: min(3), level: "error", text: "登录已失效，需重新登录或换人" },
  ],
  [W_CODEX_SILENT]: [
    {
      kind: "user",
      id: "wsi-1",
      ts: min(7),
      text: teamCardText({
        kind: "task",
        heading: "主会话 · 任务派发",
        subtitle: "压测并发登录限流",
        actorEngine: "claude",
        sourceSessionKey: LEAD_1,
        role: "压测",
      }, "运行 50 并发压测并汇报 P99 耗时。"),
    },
    { kind: "assistant", id: "wsi-a1", ts: min(4), replyPhase: "final", text: "压测脚本跑完了，P99 在 16ms 左右。" },
  ],
  [W_CLAUDE_BUSY]: [
    {
      kind: "user",
      id: "wbu-1",
      ts: min(5),
      text: teamCardText({
        kind: "task",
        heading: "主会话 · 任务派发",
        subtitle: "补写限流配置迁移",
        actorEngine: "claude",
        sourceSessionKey: LEAD_1,
        role: "迁移",
      }, "补充 trustedProxies 配置项默认值与迁移脚本。"),
    },
    { kind: "tool", id: "wbu-t1", ts: min(1.5), name: "edit_file", input: "server/config/rate-limit.ts", status: "running" },
  ],
  [W_CLAUDE_TEST]: [
    {
      kind: "user",
      id: "w3-card-1",
      ts: min(5),
      text: teamCardText({
        kind: "task",
        heading: "主会话 · 任务派发",
        subtitle: "补充 Redis 降级单测",
        actorEngine: "claude",
        sourceSessionKey: LEAD_1,
        role: "测试",
      }, "针对 Redis 超时、断连恢复、并发降级三个场景补充单元测试，并确认全部通过。"),
    },
    { kind: "tool", id: "w3-t1", ts: min(2.5), name: "edit_file", input: "server/auth/rate-limit.test.ts", status: "ok", output: "Added 6 fallback test cases" },
    {
      kind: "assistant",
      id: "w3-a1",
      ts: min(1.3),
      text: "已新增 6 个 Redis 降级与恢复边界用例，准备运行测试套件验证（等待权限批准）。",
    },
  ],
  [W_HIST_1]: [
    {
      kind: "user",
      id: "wh1-card",
      ts: hour(6),
      text: teamCardText({ kind: "task", heading: "主会话 · 任务派发", subtitle: "调研滑动窗口与令牌桶", actorEngine: "claude", sourceSessionKey: LEAD_1, role: "调研" }, "调研现有基础设施下 Redis 滑动窗口与令牌桶方案的精度与开销。"),
    },
    {
      kind: "user",
      id: "wh1-rep",
      ts: hour(5),
      text: teamCardText({ kind: "report", heading: "Codex · 完成报告", actorEngine: "codex", outcome: "succeeded" }, "登录接口峰值低但突发探测敏感，推荐使用 Redis ZSET 滑动窗口；单次 Lua 脚本耗时 < 0.4ms。"),
    },
  ],
  [W_HIST_2]: [
    {
      kind: "user",
      id: "wh2-card",
      ts: hour(5.5),
      text: teamCardText({ kind: "task", heading: "主会话 · 任务派发", subtitle: "编写压测基线脚本", actorEngine: "claude", sourceSessionKey: LEAD_1, role: "压测" }, "产出本地可复现的登录接口基线压测脚本。"),
    },
    {
      kind: "user",
      id: "wh2-rep",
      ts: hour(4.5),
      text: teamCardText({ kind: "report", heading: "AGY · 完成报告", actorEngine: "agy", outcome: "succeeded", files: ["scripts/bench-login.mjs"] }, "基线无缓存限流吞吐 4200 req/s，P99 18ms。"),
    },
  ],
  [LEAD_2]: [
    { kind: "user", id: "l2-u1", ts: min(46), text: "让 agy 和 codex 各做一版缓存穿透防护，你比较后挑好的。" },
    {
      kind: "user",
      id: "l2-done",
      ts: min(25),
      text: teamCardText({
        kind: "done",
        heading: "协作完成 · 交付摘要",
        actorEngine: "claude",
        outcome: "succeeded",
      }, "已对比 `agy-1`（布隆过滤器）与 `codex-1`（Singleflight + 30s 空值缓存）两个 worktree 的 diff 与基准结果：\n\n- **推荐方案 B（Singleflight）**：改动仅 2 个文件，无过滤表重建运维成本，热点击穿压测下 DB QPS 下降 99.4%。"),
    },
  ],
  [W_CMP_A]: [
    { kind: "user", id: "ca-1", ts: min(45), text: teamCardText({ kind: "task", heading: "主会话 · 任务派发", subtitle: "布隆过滤器方案实现", actorEngine: "claude", sourceSessionKey: LEAD_2, role: "方案 A" }, "在独立 worktree 中实现布隆过滤器防缓存穿透方案。") },
    { kind: "user", id: "ca-2", ts: min(28), text: teamCardText({ kind: "report", heading: "AGY · 完成报告", actorEngine: "agy", outcome: "succeeded", files: ["server/cache/bloom-guard.ts"] }, "已完成布隆过滤器接入与单测，内存占用约 1.2 MB / 100 万 key。") },
  ],
  [W_CMP_B]: [
    { kind: "user", id: "cb-1", ts: min(44), text: teamCardText({ kind: "task", heading: "主会话 · 任务派发", subtitle: "Singleflight 空值缓存实现", actorEngine: "claude", sourceSessionKey: LEAD_2, role: "方案 B" }, "在独立 worktree 中实现 Singleflight + 短空值缓存方案。") },
    { kind: "user", id: "cb-2", ts: min(26), text: teamCardText({ kind: "report", heading: "Codex · 完成报告", actorEngine: "codex", outcome: "succeeded", files: ["server/cache/singleflight.ts", "server/cache/store.ts"] }, "已完成 Singleflight 合并并发回源与 30s 空值哨兵缓存，全部单测通过。") },
  ],
  [LEAD_3]: [
    { kind: "user", id: "l3-u1", ts: hour(2.1), text: "重构完支付回调幂等键之后，让 agy 去沙箱目录跑一下对账回归。" },
    {
      kind: "user",
      id: "l3-esc",
      ts: hour(1.5),
      text: teamCardText({
        kind: "escalation",
        heading: "异常升级 · agy-1 执行失败",
        subtitle: "回归支付沙箱对账脚本",
        actorEngine: "agy",
        sourceSessionKey: W_PAY_FAIL,
        outcome: "failed",
      }, "沙箱目录缺少 `PAY_SANDBOX_SECRET` 环境变量，对账脚本无法鉴权（`outcome=failed`）。请补齐测试凭据后决定是否重派。"),
    },
  ],
  [FORK_3]: [
    { kind: "user", id: "f3-1", ts: hour(1.9), text: "检查下重复回调并发到达时唯一索引冲突码的处理。" },
    { kind: "assistant", id: "f3-2", ts: hour(1.8), replyPhase: "final", text: "SQLite 返回 `SQLITE_CONSTRAINT_UNIQUE` 时已正确转为幂等成功返回，不会触发上游重试风暴。" },
  ],
  [W_PAY_FAIL]: [
    { kind: "user", id: "wf-1", ts: hour(2), text: teamCardText({ kind: "task", heading: "主会话 · 任务派发", subtitle: "回归支付沙箱对账脚本", actorEngine: "codex", sourceSessionKey: LEAD_3, role: "回归" }, "在 `D:\\Temp\\sandbox-verify` 执行对账回归脚本并汇报差异。") },
    { kind: "user", id: "wf-2", ts: hour(1.5), text: teamCardText({ kind: "report", heading: "AGY · 汇报失败", actorEngine: "agy", outcome: "failed" }, "缺少 `PAY_SANDBOX_SECRET`，无法连接沙箱环境。") },
  ],
};

const PREVIEW_ENGINE_SHORT = { claude: "Claude", codex: "Codex", agy: "AGY", pi: "Pi", zcode: "ZCode" };
let previewCollabBotId = "bot-1";
const handoffReceiptByKey = new Map();
let handoffCounter = 3;

const previewCollaboration = {
  id: PREVIEW_COLLAB_DISPATCH_ID,
  botId: previewCollabBotId,
  title: "登录接口限流方案",
  status: "running",
  lead: { type: "session", sessionKey: LEAD_1 },
  members: [
    {
      name: "lead",
      lead: true,
      engine: "claude",
      role: "把关",
      sessionKey: LEAD_1,
      status: "running",
      activity: "盯着限流实现和复查",
      round: 1,
    },
    {
      name: "agy-1",
      lead: false,
      runId: "team_run_login_2",
      engine: "agy",
      role: "实现",
      sessionKey: W_AGY_1,
      status: "stopped",
      phase: "needs_decision",
      reviewRound: 1,
      reviewRounds: 3,
      stop: { kind: "quota", text: "额度用完", resetsAt: QUOTA_RESET_AT },
      canHandoff: true,
      activity: "修代理头校验与本地桶过期对齐",
      round: 2,
    },
    {
      name: "codex-1",
      lead: false,
      runId: "team_run_login_2",
      engine: "codex",
      role: "审查",
      sessionKey: W_CODEX_1,
      status: "stopped",
      handedTo: "claude-2",
      canHandoff: false,
      activity: "提了 2 个问题",
      round: 1,
      findings: 2,
    },
    {
      name: "claude-2",
      lead: false,
      runId: "team_run_login_2",
      engine: "claude",
      role: "审查",
      sessionKey: W_CLAUDE_TAKEOVER,
      status: "running",
      takenFrom: "codex-1",
      canHandoff: true,
      phase: "reviewing",
      reviewRound: 2,
      reviewRounds: 3,
      activity: "在核对降级切换边界",
      round: 2,
    },
    {
      name: "agy-auth",
      lead: false,
      runId: "team_run_login_2",
      engine: "agy",
      role: "测试",
      sessionKey: W_AGY_AUTH,
      status: "stopped",
      stop: { kind: "auth", text: "登录已失效，需重新登录或换人" },
      canHandoff: true,
      activity: "验证异常登录响应头",
      round: 1,
    },
    {
      name: "codex-silent",
      lead: false,
      runId: "team_run_login_2",
      engine: "codex",
      role: "压测",
      sessionKey: W_CODEX_SILENT,
      status: "stopped",
      stop: { kind: "no_report", text: "本轮正常结束但未汇报结果" },
      canHandoff: true,
      activity: "压测并发登录限流",
      round: 1,
    },
    {
      name: "claude-busy",
      lead: false,
      runId: "team_run_login_2",
      engine: "claude",
      role: "迁移",
      sessionKey: W_CLAUDE_BUSY,
      status: "stopped",
      stop: { kind: "network", text: "网络连接中断" },
      canHandoff: true,
      activity: "补写限流配置迁移",
      round: 1,
    },
  ],
  requests: [],
  question: null,
  steps: [
    { id: "st-1", member: "lead", engine: "claude", kind: "lead", state: "done", label: "拆方案", startedAt: min(16), endedAt: min(15) },
    { id: "st-2", member: "agy-1", engine: "agy", kind: "work", state: "stopped", label: "额度用完", startedAt: min(15), endedAt: min(0.5) },
    { id: "st-3", member: "codex-1", engine: "codex", kind: "review", state: "done", label: "提了 2 处", startedAt: min(8), endedAt: min(2) },
    { id: "st-4", member: "claude-2", engine: "claude", kind: "review", state: "active", label: "Codex → Claude 接手", startedAt: min(2), endedAt: null },
  ],
  next: "修完后复查",
  changes: { files: 3, additions: 186, deletions: 14 },
  createdAt: min(18),
  endedAt: null,
};

export function registerPreviewCollaborations(botId) {
  previewCollabBotId = botId;
  previewCollaboration.botId = botId;
}

function handoffSuggestionsFor(worker) {
  const all = [
    { engine: "codex", accountId: "acc_3", accountName: "默认" },
    { engine: "claude", accountId: "acc_1", accountName: "默认" },
    { engine: "claude", accountId: "acc_2", accountName: "GLM" },
    { engine: "agy", accountId: "acc_4", accountName: "默认" },
  ];
  return all.sort((a, b) => Number(a.engine === worker.engine) - Number(b.engine === worker.engine));
}

function handoffBriefFor(worker) {
  return [
    `原任务：${worker.title}`,
    `工作目录：${worker.cwd}`,
    "主控补充：优先校验 trustedProxies 列表，降级本地桶按窗口截止时间对齐。",
    "未解决审查意见：",
    "1. [高] server/auth/rate-limit.ts:84 X-Forwarded-For 未校验可信代理列表。",
    "2. [中] server/auth/rate-limit.ts:129 Redis 降级切换未重置本地桶过期计时器。",
    "旧工人最后进展：已完成 Redis Lua 滑动窗口脚本与 14 条基础单测，正准备修改上述两处。",
    "未提交文件清单（3 个）：",
    "- server/auth/rate-limit.ts",
    "- server/auth/login-route.ts",
    "- server/auth/rate-limit.test.ts",
  ].join("\n");
}

const clients = new Set();

function broadcast(message) {
  const payload = JSON.stringify(message);
  for (const ws of clients) {
    if (ws.readyState === 1) ws.send(payload);
  }
}

function broadcastSnapshot() {
  broadcast({ type: "list", devices, sessions });
  broadcast({ type: "workbench", sessions: workbench });
}

function readBody(req) {
  return new Promise((resolve, reject) => {
    let raw = "";
    req.on("data", (chunk) => { raw += chunk; });
    req.on("end", () => {
      if (!raw) { resolve({}); return; }
      try { resolve(JSON.parse(raw)); } catch (err) { reject(err); }
    });
    req.on("error", reject);
  });
}

function json(res, status, data) {
  res.writeHead(status, { "Content-Type": "application/json; charset=utf-8", "Cache-Control": "no-store" });
  res.end(JSON.stringify(data));
}

function makeState() {
  const waiting = sessions.filter((s) => !s.archived && (s.state === "waiting" || pendingRequests.some((r) => r.key === s.key))).length;
  const running = sessions.filter((s) => !s.archived && s.state === "running").length;
  return {
    sync: { cursor: 1, privacyEpoch: 1, coreId: "local-team-preview", bootId: "boot-1" },
    config: { default_model: "claude-opus-5-5" },
    connections: [],
    bots: [
      { id: "bot-1", name: "个人助手", instructions: "日常协助与代码协作", unread_count: 0, version: 1, policy_version: 1, approval_setting: "full", approval_setting_version: 1 },
    ],
    conversations: [],
    approvals: [],
    memories: [],
    delegations: [],
    devices: [],
    tasks: [],
    onlineDevices: [DEVICE_ID],
    routines: [],
    occurrences: [],
    journal: [],
    cliAgents: { waiting, running },
    node: { status: "online", origin: `http://127.0.0.1:${PORT}`, root: "D:\\ProgrammingProjects\\nex_bot", exec: true, connected: true, unknownCalls: [] },
    dataDir: "preview-memory",
    address: `http://127.0.0.1:${PORT}`,
    lanEnabled: false,
  };
}

async function handleApi(req, res) {
  const url = new URL(req.url, `http://127.0.0.1:${PORT}`);
  const p = url.pathname;

  if (p === "/api/auth/status") {
    json(res, 200, {
      authenticated: true,
      initialized: true,
      canInitialize: false,
      coreId: "local-team-preview",
      sessionId: "preview-session",
      expiresAt: Date.now() + 86_400_000,
      account: { displayName: "演示账号" },
    });
    return true;
  }
  if (p === "/api/state") { json(res, 200, makeState()); return true; }
  if (p === "/api/events") {
    res.writeHead(200, { "Content-Type": "text/event-stream", "Cache-Control": "no-cache", Connection: "keep-alive" });
    res.write(": connected\n\n");
    const timer = setInterval(() => { if (!res.writableEnded) res.write(": ping\n\n"); }, 25_000);
    req.on("close", () => clearInterval(timer));
    return true;
  }
  if (p === "/api/clients") {
    json(res, 200, {
      sessions: [{ session_id: "preview-session", name: "办公电脑 (Windows)", last_seen_at: Date.now(), expires_at: Date.now() + 86_400_000, revoked_at: null }],
      currentSessionId: "preview-session",
    });
    return true;
  }
  if (p === "/api/cli-agents" && req.method === "GET") {
    if (!pendingRequests.some((r) => r.key === TONE)) pendingRequests = [toneQuestion(), ...pendingRequests];
    json(res, 200, { devices, sessions, requests: pendingRequests, workbench, queues: [] });
    return true;
  }
  if (p === "/api/cli-agents/accounts") { json(res, 200, { accounts, api: true, shell: true, pool: true }); return true; }
  if (p.startsWith("/api/cli-agents/accounts/") && req.method === "POST") {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const body = JSON.parse(Buffer.concat(chunks).toString("utf8") || "{}");
    if (p === "/api/cli-agents/accounts/upsert" && body?.agyPool) {
      await new Promise((r) => setTimeout(r, 650));
    } else if (p === "/api/cli-agents/accounts/probe" && body?.id && accounts.some((a) => a.id === body.id && a.agyPool)) {
      await new Promise((r) => setTimeout(r, 500));
    }
    const answer = handleAccounts(p, body);
    json(res, answer ? 200 : 400, answer ?? { error: "输入无效" });
    return true;
  }
  if (p === "/api/cli-agents/harnesses/status" && req.method === "POST") {
    json(res, 200, {
      harnesses: [
        { engine: "claude", installed: true, version: "2.1.0", canUpgrade: false, running: 2 },
        { engine: "codex", installed: true, version: "0.42.0", canUpgrade: false, running: 1 },
        { engine: "agy", installed: true, version: "1.6.6", canUpgrade: false, running: 1 },
      ],
    });
    return true;
  }
  if (p === "/api/cli-agents/teams" && req.method === "GET") {
    const lead = url.searchParams.get("lead");
    const filtered = lead ? teamRuns.filter((run) => run.leadKey === lead) : teamRuns;
    json(res, 200, { runs: filtered });
    return true;
  }
  const teamAction = /^\/api\/cli-agents\/teams\/([^/]+)\/(pause|resume|cancel)$/.exec(p);
  if (teamAction && req.method === "POST") {
    const [, rawId, action] = teamAction;
    const runId = decodeURIComponent(rawId);
    const run = teamRuns.find((entry) => entry.id === runId);
    if (!run) { json(res, 404, { error: "协作不存在" }); return true; }
    if (action === "pause") run.status = "paused";
    else if (action === "resume") run.status = "active";
    else if (action === "cancel") {
      run.status = "cancelled";
      run.finishedAt = Date.now();
      for (const worker of run.workers) {
        if (worker.status === "running" || worker.status === "starting" || worker.status === "waiting") {
          worker.status = "stopped";
          const session = sessions.find((s) => s.key === worker.sessionKey);
          if (session) session.state = "idle";
        }
      }
      pendingRequests = pendingRequests.filter((r) => !run.workers.some((w) => w.sessionKey === r.key));
    }
    run.updatedAt = Date.now();
    broadcastSnapshot();
    json(res, 200, { run });
    return true;
  }
  const workerHandoff = /^\/api\/cli-agents\/teams\/([^/]+)\/workers\/([^/]+)\/handoff$/.exec(p);
  if (workerHandoff) {
    const [, rawId, rawName] = workerHandoff;
    const runId = decodeURIComponent(rawId);
    const workerName = decodeURIComponent(rawName);
    const run = teamRuns.find((entry) => entry.id === runId);
    const worker = run?.workers.find((entry) => entry.name === workerName);
    if (!run || !worker) { json(res, 404, { error: "工人不存在" }); return true; }
    if (req.method === "GET") {
      json(res, 200, {
        brief: handoffBriefFor(worker),
        files: 3,
        suggestions: handoffSuggestionsFor(worker),
      });
      return true;
    }
    if (req.method === "POST") {
      const body = await readBody(req);
      const reqId = typeof body.requestId === "string" ? body.requestId.trim() : "";
      const receiptKey = reqId ? `${runId}:${workerName}:${reqId}` : "";
      if (receiptKey && handoffReceiptByKey.has(receiptKey)) {
        json(res, 200, handoffReceiptByKey.get(receiptKey));
        return true;
      }
      if (workerName === "claude-busy") {
        json(res, 409, { error: "旧会话还在写入，请稍等停稳后再换人接手" });
        return true;
      }
      if (worker.handedTo) {
        json(res, 409, { error: `已经交给 ${worker.handedTo}，不能重复换人` });
        return true;
      }
      if (run.status !== "active" && run.status !== "paused") {
        json(res, 409, { error: "协作已结束，无法换人接手" });
        return true;
      }
      const engine = typeof body.engine === "string" ? body.engine : "";
      if (!["claude", "codex", "agy", "pi"].includes(engine)) {
        json(res, 400, { error: "所选引擎当前不可用" });
        return true;
      }
      const newWorkerName = `${engine}-${handoffCounter++}`;
      const newNativeId = `handoff-${newWorkerName}-${Date.now().toString(36)}`;
      const newKey = `${DEVICE_ID}:${engine}:${newNativeId}`;
      const note = typeof body.note === "string" ? body.note.trim() : "";
      const nowMs = Date.now();
      const oldEngine = worker.engine;

      delete worker.stop;
      worker.handedTo = newWorkerName;
      worker.canHandoff = false;
      worker.status = "stopped";
      worker.updatedAt = nowMs;

      const nextWorker = {
        id: `wk-${newWorkerName}`,
        runId: run.id,
        name: newWorkerName,
        engine,
        sessionKey: newKey,
        cwd: worker.cwd,
        role: worker.role,
        title: worker.title,
        permissions: worker.permissions,
        status: "running",
        takenFrom: worker.name,
        canHandoff: true,
        ...(worker.phase ? { phase: worker.phase === "needs_decision" ? "fixing" : worker.phase } : {}),
        ...(worker.reviewRound !== undefined ? { reviewRound: worker.reviewRound } : {}),
        ...(worker.reviewRounds !== undefined ? { reviewRounds: worker.reviewRounds } : {}),
        createdAt: nowMs,
        updatedAt: nowMs,
      };
      run.workers.push(nextWorker);
      run.updatedAt = nowMs;

      sessions = [
        ...sessions,
        {
          key: newKey,
          deviceId: DEVICE_ID,
          engine,
          nativeId: newNativeId,
          configDir: `~/.${engine}`,
          cwd: worker.cwd,
          repoRoot: "D:\\ProgrammingProjects\\nex_bot",
          title: worker.title,
          gitBranch: "team/login-rate-limit/agy-1",
          state: "running",
          liveIn: "nexbot",
          sendVia: engine === "agy" ? "acp" : "terminal",
          lastActivityAt: nowMs,
          hidden: false,
          online: true,
        },
      ];
      workbench = [
        ...workbench,
        {
          id: `wb-${newWorkerName}`,
          sessionKey: newKey,
          deviceId: DEVICE_ID,
          engine,
          cwd: worker.cwd,
          parentId: "wb-lead-1",
          kind: "worker",
          title: worker.title,
          archived: false,
          deleted: false,
          version: 1,
          createdAt: nowMs,
          updatedAt: nowMs,
        },
      ];
      transcripts[newKey] = [
        {
          kind: "user",
          id: `ho-${nowMs}`,
          ts: nowMs,
          text: teamCardText({
            kind: "task",
            heading: `主会话 → ${PREVIEW_ENGINE_SHORT[engine]} · 接手`,
            subtitle: `接手 ${worker.name}：${worker.title}`,
            actorEngine: "claude",
            sourceSessionKey: LEAD_1,
            role: worker.role,
          }, `${handoffBriefFor(worker)}${note ? `\n\n补充说明：${note}` : ""}`),
        },
        { kind: "assistant", id: `ho-a-${nowMs}`, ts: nowMs + 100, replyPhase: "final", text: `已接手 ${worker.name} 的工作区和未提交改动，正在继续处理。` },
      ];

      if (run.id === "team_run_login_2") {
        const oldMember = previewCollaboration.members.find((entry) => entry.name === worker.name);
        if (oldMember) {
          delete oldMember.stop;
          oldMember.handedTo = newWorkerName;
          oldMember.canHandoff = false;
          oldMember.status = "stopped";
        }
        previewCollaboration.members.push({
          name: newWorkerName,
          lead: false,
          runId: run.id,
          engine,
          role: worker.role ?? "实现",
          sessionKey: newKey,
          status: "running",
          takenFrom: worker.name,
          canHandoff: true,
          activity: note ? `接手继续：${note}` : "正在接手继续推进",
          round: (oldMember?.round ?? 1) + 1,
        });
        previewCollaboration.steps.push({
          id: `st-handoff-${nowMs}`,
          member: newWorkerName,
          engine,
          kind: "work",
          state: "active",
          label: `${PREVIEW_ENGINE_SHORT[oldEngine]} → ${PREVIEW_ENGINE_SHORT[engine]} 接手`,
          startedAt: nowMs,
          endedAt: null,
        });
      }

      const result = { worker: newWorkerName };
      if (receiptKey) handoffReceiptByKey.set(receiptKey, result);
      broadcastSnapshot();
      json(res, 200, result);
      return true;
    }
  }
  const workerStop = /^\/api\/cli-agents\/teams\/([^/]+)\/workers\/([^/]+)\/stop$/.exec(p);
  if (workerStop && req.method === "POST") {
    const [, rawId, rawName] = workerStop;
    const run = teamRuns.find((entry) => entry.id === decodeURIComponent(rawId));
    const worker = run?.workers.find((entry) => entry.name === decodeURIComponent(rawName));
    if (!run || !worker) { json(res, 404, { error: "工人不存在" }); return true; }
    worker.status = "stopped";
    worker.updatedAt = Date.now();
    const session = sessions.find((s) => s.key === worker.sessionKey);
    if (session) session.state = "idle";
    pendingRequests = pendingRequests.filter((r) => r.key !== worker.sessionKey);
    run.updatedAt = Date.now();
    broadcastSnapshot();
    json(res, 200, { run });
    return true;
  }
  if (p === "/api/cli-agents/team-settings") {
    if (req.method === "GET") { json(res, 200, { settings: teamSettings }); return true; }
    if (req.method === "PUT") {
      const body = await readBody(req);
      teamSettings = { ...teamSettings, ...body.settings };
      json(res, 200, { settings: teamSettings });
      return true;
    }
  }
  if (p === "/api/cli-agents/items" && req.method === "GET") {
    const key = url.searchParams.get("key") ?? "";
    const raw = transcripts[key] ?? [];
    const view = url.searchParams.get("view");
    if (view !== "conversation" && view !== "detail") { json(res, 200, { items: raw, more: false, translationEnabled: false }); return true; }
    // Answer like current Core: whole projected turns, with each turn's plan in turnInfo.
    const session = sessions.find((s) => s.key === key);
    const turns = projectConversation(raw, session?.state === "running");
    if (view === "detail") {
      const turnId = url.searchParams.get("turnId") ?? "";
      json(res, 200, { view, key, turnId, epoch: 1, items: turns.find((turn) => turn.turnId === turnId)?.details ?? [], more: false });
      return true;
    }
    json(res, 200, { view, epoch: 1, items: turns.flatMap((turn) => turn.items), more: false, translationEnabled: false });
    return true;
  }
  if (p === "/api/cli-agents/notes") { json(res, 200, { notes: [] }); return true; }
  if (p === "/api/cli-agents/queue") {
    const key = url.searchParams.get("key") ?? "";
    const wb = workbench.find((row) => row.sessionKey === key);
    json(res, 200, { queue: { workbenchId: wb?.id ?? "wb-default", sessionKey: key, paused: false, entries: [] } });
    return true;
  }
  if (p === "/api/cli-agents/sessions/git") {
    const key = url.searchParams.get("key") ?? "";
    const s = sessions.find((row) => row.key === key);
    json(res, 200, {
      source: s?.cwd?.includes("worktrees") ? "worktree" : "folder",
      project: s?.repoRoot ?? s?.cwd ?? "",
      worktree: s?.cwd ?? "",
      branch: s?.gitBranch ?? "main",
      head: "a84c91f",
      files: key === W_AGY_1 || key === W_CODEX_1 || key === W_CLAUDE_TEST
        ? ["server/auth/rate-limit.ts", "server/auth/login-route.ts", "server/auth/rate-limit.test.ts"]
        : ["plan.md"],
      added: 186,
      removed: 14,
    });
    return true;
  }
  if (p === "/api/cli-agents/models") {
    const engine = url.searchParams.get("engine") ?? "claude";
    const accountId = url.searchParams.get("accountId");
    if (engine === "agy" && accountId) await new Promise((r) => setTimeout(r, 500));
    const catalogs = {
      claude: { current: "opus", currentEffort: "high", models: [{ id: "opus", label: "Opus" }, { id: "sonnet", label: "Sonnet" }] },
      codex: { current: "gpt-6.2-sol", currentEffort: "high", models: [{ id: "gpt-6.2-sol", label: "gpt-6.2-sol" }, { id: "gpt-6.2-astra", label: "gpt-6.2-astra" }] },
      agy: {
        current: "gemini-4-neon",
        currentEffort: "high",
        models: [
          { id: "gemini-4-neon", label: "Gemini 4 Neon" },
          { id: "gemini-3-pro", label: "Gemini 3 Pro" },
          { id: "claude-sonnet-4-6", label: "Claude Sonnet 4.6" },
        ],
      },
    };
    json(res, 200, catalogs[engine] ?? { models: [] });
    return true;
  }
  if (p.startsWith("/api/cli-agents/stats/")) { json(res, 200, statsResponse(p.slice("/api/cli-agents/stats/".length))); return true; }
  if (p === "/api/cli-agents/skills") { json(res, 200, { skills: [{ name: "nex", description: "多 Agent 协作命令指南" }] }); return true; }
  if (p === "/api/cli-agents/search") { json(res, 200, { hits: [] }); return true; }
  if (p === "/api/cli-agents/answer" && req.method === "POST") {
    const body = await readBody(req);
    const reqItem = pendingRequests.find((r) => r.id === body.id);
    if (reqItem) {
      pendingRequests = pendingRequests.filter((r) => r.id !== body.id);
      const session = sessions.find((s) => s.key === reqItem.key);
      if (session) { session.state = body.decision === "allow" ? "running" : "idle"; session.lastActivityAt = Date.now(); }
      for (const run of teamRuns) {
        const w = run.workers.find((entry) => entry.sessionKey === reqItem.key);
        if (w) { w.status = body.decision === "allow" ? "running" : "stopped"; w.updatedAt = Date.now(); }
      }
      broadcast({ type: "request.resolved", key: reqItem.key, id: reqItem.id, by: "nexbot" });
      broadcast({ type: "requests", key: reqItem.key, requests: [] });
      broadcastSnapshot();
    }
    json(res, 200, { outcome: "ok" });
    return true;
  }
  if (p === "/api/cli-agents/send" && req.method === "POST") {
    const body = await readBody(req);
    const key = body.key;
    const item = { kind: "user", id: "u-" + Date.now(), ts: Date.now(), text: String(body.text ?? "") };
    (transcripts[key] ??= []).push(item);
    broadcast({ type: "items", key, items: [item] });
    setTimeout(() => {
      const reply = { kind: "assistant", id: "a-" + Date.now(), ts: Date.now(), replyPhase: "final", text: "收到，已按你的最新指示处理（本地界面预览模式）。" };
      transcripts[key].push(reply);
      broadcast({ type: "items", key, items: [reply] });
    }, 500);
    json(res, 200, { turn: 1, started: true, delivery: "confirmed", messageId: item.id, status: "confirmed", version: 1, queued: false });
    return true;
  }
  if ((p === "/api/cli-agents/sessions/archive" || p === "/api/cli-agents/sessions/restore") && req.method === "POST") {
    const body = await readBody(req);
    const archived = p.endsWith("/archive");
    const row = workbench.find((entry) => entry.id === body.id || entry.sessionKey === body.key);
    if (row) { row.archived = archived; row.version++; }
    const session = sessions.find((s) => s.key === (row?.sessionKey ?? body.key));
    if (session) session.archived = archived;
    broadcastSnapshot();
    json(res, 200, { session: row ?? {} });
    return true;
  }
  if (p === "/api/cli-agents/sessions/rename" && req.method === "POST") {
    const body = await readBody(req);
    const row = workbench.find((entry) => entry.id === body.id || entry.sessionKey === body.key);
    if (row) { row.title = String(body.title ?? ""); row.version++; }
    broadcastSnapshot();
    json(res, 200, { session: row ?? {} });
    return true;
  }
  if (p === "/api/cli-agents/sessions/delete" && req.method === "POST") {
    const body = await readBody(req);
    const row = workbench.find((entry) => entry.id === body.id || entry.sessionKey === body.key);
    if (row) {
      workbench = workbench.filter((entry) => entry.id !== row.id);
      sessions = sessions.filter((s) => s.key !== row.sessionKey);
    }
    broadcastSnapshot();
    json(res, 200, { session: row ?? {} });
    return true;
  }
  if (p === "/api/cli-agents/interrupt" && req.method === "POST") {
    const body = await readBody(req);
    const session = sessions.find((s) => s.key === body.key);
    if (session) session.state = "idle";
    broadcastSnapshot();
    json(res, 200, { outcome: "interrupted" });
    return true;
  }
  if (p === "/api/bots/collaborations" && req.method === "GET") {
    const botId = url.searchParams.get("botId");
    const list = !botId || botId === previewCollaboration.botId ? [previewCollaboration] : [];
    json(res, 200, { collaborations: list });
    return true;
  }
  if (p === "/api/bots/collaborations/stop" && req.method === "POST") {
    previewCollaboration.status = "cancelled";
    previewCollaboration.endedAt = Date.now();
    json(res, 200, { stopped: true });
    return true;
  }
  if (p === "/api/agents/messages") { json(res, 200, { messages: [], streaming: [], sync: makeState().sync, hasMore: false }); return true; }
  if (p === "/api/cli-agents/auto-approval/history") { json(res, 200, []); return true; }
  if (p === "/api/cli-agents/auto-approval") {
    json(res, 200, { enabled: false, selection: null, script: "", version: 1, available: true, defaultScript: "只读命令直接放行。\n会删除、覆盖或对外发送内容的操作先问我。", ...body });
    return true;
  }
  if (p.startsWith("/api/")) { json(res, 200, { ok: true }); return true; }
  return false;
}

// The combined design preview uses simulated Agent endpoints and the A2A collaboration card.
export const agentPage = `/personal.html?page=cli&select=${encodeURIComponent(LEAD_1)}`;
export async function handleAgentRequest(req, res) {
  const pathname = req.url.split("?")[0];
  if (
    pathname !== "/api/cli-agents"
    && !pathname.startsWith("/api/cli-agents/")
    && pathname !== "/api/bots/collaborations"
    && !pathname.startsWith("/api/bots/collaborations/")
  ) return false;
  return handleApi(req, res);
}

const wss = new WebSocketServer({ noServer: true });
export function handleAgentUpgrade(req, socket, head) {
  if (req.url.split("?")[0] !== "/api/cli-agents/stream") return false;
  wss.handleUpgrade(req, socket, head, (ws) => {
    clients.add(ws);
    ws.on("message", (raw) => {
      try {
        const msg = JSON.parse(String(raw));
        if (msg.type === "ping") ws.send(JSON.stringify({ type: "pong" }));
        else if (msg.type === "sub.list") {
          ws.send(JSON.stringify({ type: "list", devices, sessions }));
          ws.send(JSON.stringify({ type: "workbench", sessions: workbench }));
        } else if (msg.type === "sub.session") {
          const reqs = pendingRequests.filter((r) => r.key === msg.key);
          ws.send(JSON.stringify({ type: "requests", key: msg.key, requests: reqs }));
        }
      } catch { /* ignore malformed client messages */ }
    });
    ws.on("close", () => clients.delete(ws));
  });
  return true;
}

if (import.meta.main) {
  const vite = await createViteServer({
    configFile: "vite.config.ts",
    server: { middlewareMode: true, hmr: false },
    appType: "spa",
  });
  const server = createHttpServer((req, res) => {
    const url = new URL(req.url || "/", `http://127.0.0.1:${PORT}`);
    if (url.pathname === "/" || url.pathname === "/index.html") {
      res.writeHead(302, { Location: agentPage });
      res.end();
      return;
    }
    if (url.pathname === "/personal.html") req.url = "/index.html" + url.search;
    if (url.pathname.startsWith("/api/")) {
      void handleApi(req, res).catch((err) => {
        res.writeHead(500, { "Content-Type": "application/json" });
        res.end(JSON.stringify({ error: String(err?.message ?? err) }));
      });
      return;
    }
    vite.middlewares(req, res);
  });
  server.on("upgrade", (req, socket, head) => {
    if (!handleAgentUpgrade(req, socket, head)) socket.destroy();
  });
  await new Promise((resolve, reject) => {
    server.once("error", (err) => {
      if (err && err.code === "EADDRINUSE") {
        server.once("error", reject);
        server.listen(0, "127.0.0.1", resolve);
      } else {
        reject(err);
      }
    });
    server.listen(PORT, "127.0.0.1", resolve);
  });
  const actualPort = server.address().port;
  console.log(`PREVIEW_READY http://127.0.0.1:${actualPort}${agentPage}`);
  console.log(`SETTINGS_URL  http://127.0.0.1:${actualPort}/personal.html?settings=team`);
}
