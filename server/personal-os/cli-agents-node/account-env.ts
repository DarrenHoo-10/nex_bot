// Shared environment helpers and host-auth strip list for isolated CLI accounts.
// Kept dependency-free so `accounts.ts` and `agy-profile.ts` avoid circular imports.

/** Host auth override env vars stripped when running a non-built-in isolated account. */
export const HOST_AUTH_STRIP_ENV_VARS = [
  "ANTHROPIC_API_KEY",
  "ANTHROPIC_AUTH_TOKEN",
  "CLAUDE_CODE_OAUTH_TOKEN",
  "OPENAI_API_KEY",
  "OPENAI_BASE_URL",
  "CODEX_API_KEY",
  "GEMINI_API_KEY",
  "GOOGLE_API_KEY",
  "GOOGLE_APPLICATION_CREDENTIALS",
  "CLAUDE_CONFIG_DIR",
  "CODEX_HOME",
  "ANTIGRAVITY_CLI_CONFIG_DIR",
  "GEMINI_HOME",
  "AGY_CLI_FORCE_FILE_TOKEN_STORAGE",
  "AGY_ACP_FORCE_FILE_STORAGE",
  "ANTIGRAVITY_GEMINI_DIR",
  "ANTIGRAVITY_APP_DATA_DIR",
  "ANTIGRAVITY_CREDENTIAL_SCOPE",
  "AGY_ACP_CCPA_PROJECT",
  "AGY_ACP_ENABLE_OAUTH",
] as const;

/** Host Claude Code session env vars that must not leak into spawned Claude accounts. */
export const CLAUDE_STRIP_ENV_VARS = [
  "CLAUDECODE",
  "CLAUDE_CODE_SESSION_ID",
  "CLAUDE_CODE_HOST_SESSION_ID",
  "CLAUDE_CODE_CHILD_SESSION",
  "CLAUDE_CODE_SESSION_ATTENDED",
  "CLAUDE_CODE_MESSAGING_SOCKET",
  "CLAUDE_CODE_MESSAGING_TOKEN",
  "CLAUDE_CODE_EXECPATH",
  "CLAUDE_CODE_DESKTOP_APP_VERSION",
  "CLAUDE_EFFORT",
  "CLAUDE_PID",
  "CLAUDE_AGENT_SDK_VERSION",
  "ELECTRON_RUN_AS_NODE",
] as const;

/** Reads an env var value (case-insensitively on Windows). */
export function getEnvVar(env: NodeJS.ProcessEnv, name: string, platform: NodeJS.Platform): string | undefined {
  if (Object.prototype.hasOwnProperty.call(env, name) && env[name] !== undefined) return env[name];
  if (platform !== "win32") return undefined;
  const lower = name.toLowerCase();
  for (const [key, value] of Object.entries(env)) {
    if (key.toLowerCase() === lower && value !== undefined) return value;
  }
  return undefined;
}

/** Deletes matching env var names (case-insensitively on Windows). */
export function stripEnvVars(env: NodeJS.ProcessEnv, names: readonly string[], platform: NodeJS.Platform): void {
  if (platform === "win32") {
    const lower = new Set(names.map((n) => n.toLowerCase()));
    for (const key of Object.keys(env)) {
      if (lower.has(key.toLowerCase())) delete env[key];
    }
    return;
  }
  for (const key of names) delete env[key];
}

/** Assigns `overrides` into `env`, removing any differently-cased collisions on Windows first. */
export function assignEnvVars(env: Record<string, string | undefined>, overrides: Record<string, string>, platform: NodeJS.Platform): void {
  const keys = Object.keys(overrides);
  if (platform === "win32" && keys.length > 0) {
    stripEnvVars(env, keys, platform);
  }
  Object.assign(env, overrides);
}

/** Merges proxy env vars while preserving intentional dual-case keys (`HTTP_PROXY`/`http_proxy`, etc.). */
export function mergeProxyEnv(
  env: NodeJS.ProcessEnv,
  proxyEnv: Record<string, string> | undefined,
  platform: NodeJS.Platform,
): void {
  if (!proxyEnv) return;
  const keys = Object.keys(proxyEnv);
  if (keys.length === 0) return;
  // Strip stale differently-cased entries from `env` in one pass first, then assign all
  // proxy entries together so upper- and lower-case pairs never overwrite each other.
  if (platform === "win32") stripEnvVars(env, keys, platform);
  Object.assign(env, proxyEnv);
}
