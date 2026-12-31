// Shared zero-dependency parser for `nex todo` CLI arguments.
// Used directly by ask-mode auto-approval (`shared/cli-team.ts`) and embedded verbatim
// into `nex.mjs` (`server/personal-os/cli-agents-node/team-cli.ts`) so both sides
// agree identically on subcommands, flags, file paths, and unknown options.
// IMPORTANT: keep `parseNexTodoArgs` strictly self-contained (no outer closures or imports)
// because `team-cli.ts` embeds `parseNexTodoArgs.toString()` directly into `nex.mjs`.

export function parseNexTodoArgs(rawArgv) {
  const allowedSubs = new Set([
    "list",
    "show",
    "get",
    "create",
    "add",
    "update",
    "done",
    "complete",
    "delete",
    "rm",
  ]);
  const subFlags = {
    list: new Set(["status", "owner", "date", "query", "limit"]),
    show: new Set([]),
    create: new Set(["title", "description", "file", "priority", "date", "owner", "status"]),
    update: new Set(["title", "description", "file", "priority", "date", "owner", "status", "version"]),
    done: new Set(["version"]),
    delete: new Set(["version"]),
  };
  const intFlags = new Set(["version"]);
  const sub = Array.isArray(rawArgv) ? rawArgv[0] : undefined;

  if (!sub || sub === "--help" || sub === "-h") {
    return {
      ok: true,
      sub: null,
      help: true,
      json: false,
      positional: [],
      flags: Object.create(null),
      fileArgs: [],
    };
  }
  if (typeof sub !== "string" || !allowedSubs.has(sub)) {
    return { ok: false, error: `未知的待办子命令: ${String(sub)}` };
  }

  const normalizedSub =
    sub === "get"
      ? "show"
      : sub === "add"
        ? "create"
        : sub === "complete"
          ? "done"
          : sub === "rm"
            ? "delete"
            : sub;
  const valueFlags = subFlags[normalizedSub];
  let json = false;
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
    if (arg === "--help" || arg === "-h") {
      help = true;
      continue;
    }
    if (arg.startsWith("--")) {
      const eq = arg.indexOf("=");
      const name = eq > 2 ? arg.slice(2, eq) : arg.slice(2);
      if (valueFlags.has(name)) {
        const value = eq > 2 ? arg.slice(eq + 1) : rawArgv[++i];
        if (typeof value !== "string" || (value.length === 0 && name !== "description")) {
          return { ok: false, error: `选项 --${name} 缺少参数值` };
        }
        if (intFlags.has(name) && !/^\d+$/.test(value)) {
          return { ok: false, error: `选项 --${name} 必须为非负整数` };
        }
        flags[name] = value;
        if (name === "file") fileArgs.push(value);
        continue;
      }
      return { ok: false, error: `未知选项: --${name}` };
    }
    if (arg.startsWith("-") && arg.length > 1) {
      return { ok: false, error: `未知选项: ${arg}` };
    }
    positional.push(arg);
  }

  if (flags.file !== undefined && flags.description !== undefined) {
    return { ok: false, error: "不能同时指定 --description 和 --file" };
  }

  return { ok: true, sub: normalizedSub, help, json, positional, flags, fileArgs };
}
