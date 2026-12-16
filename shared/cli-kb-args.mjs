// Shared zero-dependency parser for `nex kb` CLI arguments.
// Used directly by ask-mode auto-approval (`shared/cli-team.ts`) and embedded verbatim
// into `nex.mjs` (`server/personal-os/cli-agents-node/team-cli.ts`) so both sides
// agree identically on subcommands, flags, and file paths.
// IMPORTANT: keep `parseNexKbArgs` strictly self-contained (no outer closures or imports)
// because `team-cli.ts` embeds `parseNexKbArgs.toString()` directly into `nex.mjs`.

export function parseNexKbArgs(rawArgv) {
  const allowedSubs = new Set([
    "list",
    "toc",
    "read",
    "show",
    "get",
    "search",
    "create-book",
    "create",
    "add",
    "update",
    "delete",
    "rm",
    "link",
    "links",
  ]);
  const valueFlags = new Set([
    "book",
    "page",
    "slug",
    "title",
    "file",
    "content",
    "text",
    "summary",
    "description",
    "scope",
    "cover",
    "order",
    "version",
    "query",
    "limit",
  ]);
  const boolFlags = new Set(["index", "check", "sync", "sync-embed", "wait"]);
  const intFlags = new Set(["order", "version", "limit"]);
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
    return { ok: false, error: `未知的知识库子命令: ${String(sub)}` };
  }

  const normalizedSub =
    sub === "show" || sub === "get"
      ? "read"
      : sub === "add"
        ? "create"
        : sub === "rm"
          ? "delete"
          : sub === "link"
            ? "links"
            : sub;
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
      if (boolFlags.has(name) && eq < 0) {
        flags[name] = true;
        continue;
      }
      if (valueFlags.has(name)) {
        const value = eq > 2 ? arg.slice(eq + 1) : rawArgv[++i];
        if (typeof value !== "string" || value.length === 0) {
          return { ok: false, error: `选项 --${name} 缺少参数值` };
        }
        if (intFlags.has(name) && !/^-?\d+$/.test(value)) {
          return { ok: false, error: `选项 --${name} 必须为整数` };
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

  return { ok: true, sub: normalizedSub, help, json, positional, flags, fileArgs };
}
