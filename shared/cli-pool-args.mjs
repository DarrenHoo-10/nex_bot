// Embedded in the zero-dependency CLI and MCP scripts. Keep each function self-contained.
export function nexPoolArgsError(command, args) {
  const { action, worker, area, role, reuse, pool } = args;
  // Match core-domain teams::reuse selectors and slash-separated module labels.
  const workerId = /^W[0-9A-F]{2,16}$/;
  if (command === "status") {
    if (Object.keys(args).some(key => key !== "pool") || (pool !== undefined && typeof pool !== "boolean")) {
      return "用法: nex status [--pool]";
    }
  } else if (command === "park") {
    if (Object.keys(args).length !== 1 || typeof worker !== "string" || !/^[a-z0-9][a-z0-9._-]{0,63}$/.test(worker)) {
      return "用法: nex park <本场工人名>";
    }
  } else if (command === "pool") {
    if (action === "remove") {
      if (Object.keys(args).length !== 2 || typeof worker !== "string" || !workerId.test(worker)) {
        return "用法: nex pool remove W03";
      }
    } else if (action !== "list" || Object.keys(args).some(key => !["action", "area", "role"].includes(key))) {
      return "用法: nex pool list [--area <模块>] [--role <角色>] | nex pool remove W03";
    } else if (role !== undefined && (typeof role !== "string" || !/^[\p{Alphabetic}\p{N} ._()-]{1,64}$/u.test(role.trim()))) {
      return "role 须为有效的角色名，如实现";
    }
  } else if (command === "start" && reuse !== undefined &&
      (typeof reuse !== "string" || (reuse !== "auto" && reuse !== "never" && !workerId.test(reuse)))) {
    return "reuse 须为 auto、never 或候选编号（如 W03）";
  }
  if ((command === "start" || command === "pool") && area !== undefined) {
    if (typeof area !== "string" || [...area].length > 96 || area.split("/").some(part =>
      !/[\p{Alphabetic}\p{N}]/u.test(part) || part.endsWith(".") || /[^\p{Alphabetic}\p{N}._-]/u.test(part))) {
      return "area 须为不超过 96 个字符的模块名，如 groups/api";
    }
  }
  return null;
}

// Parse the three commands with no file or target options. Both ask-mode and the
// CLI validate the resulting wire arguments with nexPoolArgsError, just like MCP.
export function parseNexPoolArgs(command, argv) {
  const args = {};
  const positional = [];
  for (let i = 0; i < argv.length; i++) {
    const token = argv[i];
    if (token === "--json" || token === "--help" || token === "-h") continue;
    if (command === "status" && token === "--pool" && args.pool === undefined) {
      args.pool = true;
    } else if (command === "pool" && /^--(?:area|role)(?:=|$)/.test(token)) {
      const eq = token.indexOf("=");
      const key = eq < 0 ? token.slice(2) : token.slice(2, eq);
      const value = eq < 0 ? argv[++i] : token.slice(eq + 1);
      if (args[key] !== undefined || !value || value.startsWith("--")) return null;
      args[key] = value;
    } else if (token.startsWith("-")) {
      return null;
    } else {
      positional.push(token);
    }
  }
  if (command === "pool") {
    args.action = positional.shift();
    if (args.action === "remove") args.worker = positional.shift();
  } else if (command === "park") {
    args.worker = positional.shift();
  }
  return positional.length ? null : args;
}
