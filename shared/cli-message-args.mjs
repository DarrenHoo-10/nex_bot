// Both functions are embedded verbatim into the standalone nex scripts. Keep them self-contained.
export function parseNexMessageArgs(argv) {
  const json = argv.at(-1) === "--json";
  const parts = json ? argv.slice(0, -1) : argv;
  if (parts.length === 1 && parts[0] === "--id") return { json, self: true };

  const [target, option, value] = parts;
  if (!target || target.startsWith("-") || /\s/.test(target) || !option) return null;
  const eq = option.indexOf("=");
  const flag = eq < 0 ? option : option.slice(0, eq);
  if (flag !== "--text" && flag !== "--file") return null;
  if (eq < 0 ? parts.length !== 3 || value.startsWith("--") : parts.length !== 2) return null;
  const body = eq < 0 ? value : option.slice(eq + 1);
  if (!body.trim()) return null;
  return flag === "--file" ? { json, target, file: body } : { json, target, text: body };
}

export function nexMessageArgsError(args) {
  const invalid = "仅支持查询本会话通信 ID，或指定目标和正文";
  if (!args || typeof args !== "object" || Array.isArray(args)) return invalid;
  const keys = Object.keys(args);
  if (keys.length === 1 && keys[0] === "self" && args.self === true) return null;
  if (keys.length !== 2 || !keys.includes("target") || !keys.includes("text")) return invalid;
  const { target, text } = args;
  // Core resolves opaque workbench IDs exactly within the workspace. Never expand a native ID locally.
  if (typeof target !== "string" || !(
    /^[A-Za-z0-9._-]{1,128}$/.test(target) ||
    /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}:(?:claude|codex|agy|pi|zcode):[A-Za-z0-9][A-Za-z0-9._=-]{0,199}$/.test(target)
  )) return "请指定通信 ID 或完整会话键";
  if (typeof text !== "string" || !text.trim() || text.length > 2000 || /[\p{Cc}\p{Cs}]/u.test(text.replace(/\r\n|[\n\t]/g, ""))) {
    return "正文须为非空纯文本，最多 2000 个 UTF-16 单位";
  }
  return null;
}
