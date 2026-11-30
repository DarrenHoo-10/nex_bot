// Shared zero-dependency parser for `nex secret` CLI arguments.
// Used directly by ask-mode auto-approval (`shared/cli-team.ts`) and embedded verbatim
// into `nex.mjs` (`server/personal-os/cli-agents-node/team-cli.ts`) so both sides
// agree identically on `--form`, `--fields`, `=` syntax, and unknown flags.
// IMPORTANT: keep `parseNexSecretArgs` strictly self-contained (no outer closures or imports)
// because `team-cli.ts` embeds `parseNexSecretArgs.toString()` directly into `nex.mjs`.

export function parseNexSecretArgs(rawArgv) {
  const allowedSubs = new Set(["list", "show", "request", "reveal", "put", "rename", "delete"]);
  const valueFlags = new Set(["scene", "form", "fields", "update", "version", "query", "timeout"]);
  const fileFlags = new Set(["form", "fields"]);
  const sub = Array.isArray(rawArgv) ? rawArgv[0] : undefined;

  if (!sub || sub === "--help" || sub === "-h") {
    return {
      ok: true,
      sub: null,
      help: true,
      json: false,
      wait: false,
      positional: [],
      flags: Object.create(null),
      fileArgs: [],
    };
  }
  if (typeof sub !== "string" || !allowedSubs.has(sub)) {
    return { ok: false, error: `未知或不支持自动放行的密钥子命令: ${String(sub)}` };
  }

  let json = false;
  let wait = false;
  let help = false;
  const positional = [];
  const flags = Object.create(null);
  const fileArgs = [];

  for (let i = 1; i < rawArgv.length; i++) {
    const arg = rawArgv[i];
    if (typeof arg !== "string") return { ok: false, error: "参数无效" };
    if (arg === "--json") {
      json = true;
      continue;
    }
    if (arg === "--wait") {
      wait = true;
      continue;
    }
    if (arg === "--help" || arg === "-h") {
      help = true;
      continue;
    }
    if (arg.startsWith("--")) {
      const eq = arg.indexOf("=");
      const name = eq > 2 ? arg.slice(2, eq) : arg.slice(2);
      if (valueFlags.has(name)) {
        const value = eq > 2 ? arg.slice(eq + 1) : rawArgv[++i];
        if (typeof value !== "string" || value.length === 0) {
          return { ok: false, error: `选项 --${name} 缺少参数值` };
        }
        flags[name] = value;
        if (fileFlags.has(name)) {
          const trimmed = value.trim();
          if (!trimmed.startsWith("{") && !trimmed.startsWith("[")) {
            // Approval checks this exact string and nex.mjs opens it as is: padding could make the two name different files.
            if (trimmed !== value) return { ok: false, error: `选项 --${name} 的文件路径不能以空白开头或结尾` };
            fileArgs.push(value);
          }
        }
        continue;
      }
      return { ok: false, error: `未知选项: --${name}` };
    }
    positional.push(arg);
  }

  return { ok: true, sub, help, json, wait, positional, flags, fileArgs };
}
