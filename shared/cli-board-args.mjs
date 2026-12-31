// Shared zero-dependency parser for `nex board` CLI arguments.
// Used directly by ask-mode auto-approval (`shared/cli-team.ts`) and embedded verbatim
// into `nex.mjs` (`server/personal-os/cli-agents-node/team-cli.ts`) so both sides
// agree identically on subcommands, flags, refs, file paths, and unknown options.
// IMPORTANT: keep `parseNexBoardArgs` strictly self-contained (no outer closures or imports)
// because `team-cli.ts` embeds `parseNexBoardArgs.toString()` directly into `nex.mjs`.

export function parseNexBoardArgs(rawArgv) {
  const allowedSubs = new Set([
    "read",
    "list",
    "post",
    "update",
    "claim",
    "renew",
    "resolve",
    "delete",
    "rm",
  ]);
  const subValueFlags = {
    read: new Set(["after", "after-seq"]),
    post: new Set([
      "kind",
      "text",
      "summary",
      "file",
      "supersedes",
      "supersedes-id",
      "version",
      "expected-version",
      "ref",
      "refs",
    ]),
    update: new Set([
      "id",
      "entry-id",
      "version",
      "expected-version",
      "text",
      "summary",
      "file",
      "ref",
      "refs",
    ]),
    claim: new Set(["id", "entry-id", "version", "expected-version", "lease", "lease-minutes"]),
    renew: new Set(["id", "entry-id", "version", "expected-version", "lease", "lease-minutes"]),
    resolve: new Set(["id", "entry-id", "version", "expected-version", "status"]),
    delete: new Set(["id", "entry-id", "version", "expected-version"]),
  };
  const subBoolFlags = {
    read: new Set(["include-closed", "all"]),
    post: new Set([]),
    update: new Set(["clear-refs"]),
    claim: new Set([]),
    renew: new Set([]),
    resolve: new Set([]),
    delete: new Set([]),
  };
  const canonicalFlag = {
    "after-seq": "after",
    summary: "text",
    "supersedes-id": "supersedes",
    "expected-version": "version",
    "entry-id": "id",
    "lease-minutes": "lease",
    all: "include-closed",
  };
  const validKinds = new Set(["decision", "finding", "task", "blocker"]);
  const validResolveStatuses = new Set(["done", "dismissed"]);
  const validRefKinds = new Set(["entry", "url"]);
  const maxRefs = 5;
  const maxSummaryChars = 300;
  const maxLeaseMinutes = 30;
  const versionRequiredSubs = new Set(["update", "claim", "renew", "resolve", "delete"]);
  // eslint-disable-next-line no-control-regex
  const badIdRe = /[\s\u0000-\u001f\u007f]/;

  const validateRef = (kind, id) => {
    if (typeof kind !== "string" || !validRefKinds.has(kind)) {
      return { ok: false, error: `团队板引用类型仅支持 entry 或 url（收到: ${String(kind)}）` };
    }
    if (typeof id !== "string" || !id || badIdRe.test(id)) {
      return { ok: false, error: `引用目标无效: ${String(id)}` };
    }
    if (kind === "entry") {
      if (id.length > 200) return { ok: false, error: "entry 引用 ID 过长" };
    } else {
      if (id.length > 1024 || !/^https?:\/\/[^/\s]+/i.test(id)) {
        return { ok: false, error: `url 引用必须为有效的 http/https 地址: ${id}` };
      }
    }
    return { ok: true, ref: { kind, id } };
  };

  const sub = Array.isArray(rawArgv) ? rawArgv[0] : undefined;
  if (!sub || sub === "--help" || sub === "-h") {
    return {
      ok: true,
      sub: null,
      help: true,
      json: false,
      positional: [],
      flags: Object.create(null),
      refs: [],
      hasRefs: false,
      fileArgs: [],
    };
  }
  if (typeof sub !== "string" || !allowedSubs.has(sub)) {
    return { ok: false, error: `未知的团队板子命令: ${String(sub)}` };
  }

  const normalizedSub = sub === "list" ? "read" : sub === "rm" ? "delete" : sub;
  const valueFlags = subValueFlags[normalizedSub];
  const boolFlags = subBoolFlags[normalizedSub];
  let json = false;
  let help = false;
  const positional = [];
  const flags = Object.create(null);
  const refs = [];
  const seenRefs = new Set();
  let usedSingleRef = false;
  let usedRefsJson = false;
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
      if (!name) return { ok: false, error: "选项名不能为空" };
      if (boolFlags.has(name)) {
        if (eq >= 0) return { ok: false, error: `选项 --${name} 不接受参数值` };
        const key = canonicalFlag[name] ?? name;
        if (flags[key] !== undefined) return { ok: false, error: `选项 --${name} 不能重复` };
        flags[key] = true;
        continue;
      }
      if (valueFlags.has(name)) {
        const value = eq > 2 ? arg.slice(eq + 1) : rawArgv[++i];
        if (typeof value !== "string" || value.length === 0) {
          return { ok: false, error: `选项 --${name} 缺少参数值` };
        }
        if (name === "ref") {
          if (usedRefsJson) return { ok: false, error: "不能同时使用 --ref 和 --refs" };
          const colon = value.indexOf(":");
          if (colon <= 0) {
            return { ok: false, error: "选项 --ref 格式无效，应为 entry:<id> 或 url:<https://...>" };
          }
          const checked = validateRef(value.slice(0, colon), value.slice(colon + 1));
          if (!checked.ok) return checked;
          const dedupeKey = `${checked.ref.kind}\0${checked.ref.id}`;
          if (seenRefs.has(dedupeKey)) return { ok: false, error: `存在重复引用: ${value}` };
          if (refs.length >= maxRefs) return { ok: false, error: `引用数量不能超过 ${maxRefs} 项` };
          seenRefs.add(dedupeKey);
          refs.push(checked.ref);
          usedSingleRef = true;
          continue;
        }
        if (name === "refs") {
          if (usedSingleRef || usedRefsJson) {
            return { ok: false, error: "选项 --refs 不能重复，也不能与 --ref 同时使用" };
          }
          const trimmed = value.trim();
          if (!trimmed.startsWith("[")) {
            return { ok: false, error: "选项 --refs 须为有效的 JSON 数组（仅支持内联 JSON，不读文件）" };
          }
          let parsedJson;
          try {
            parsedJson = JSON.parse(trimmed);
          } catch {
            return { ok: false, error: "选项 --refs 不是有效的 JSON 数组" };
          }
          if (!Array.isArray(parsedJson)) {
            return { ok: false, error: "选项 --refs 须为 JSON 数组" };
          }
          if (parsedJson.length > maxRefs) {
            return { ok: false, error: `引用数量不能超过 ${maxRefs} 项` };
          }
          for (const item of parsedJson) {
            if (!item || typeof item !== "object" || Array.isArray(item)) {
              return { ok: false, error: "--refs 每项须为 { kind, id } 对象" };
            }
            const keys = Object.keys(item);
            if (keys.length !== 2 || !Object.prototype.hasOwnProperty.call(item, "kind") || !Object.prototype.hasOwnProperty.call(item, "id")) {
              return { ok: false, error: "--refs 每项仅允许包含 kind 和 id 字段" };
            }
            const checked = validateRef(item.kind, item.id);
            if (!checked.ok) return checked;
            const dedupeKey = `${checked.ref.kind}\0${checked.ref.id}`;
            if (seenRefs.has(dedupeKey)) return { ok: false, error: "存在重复引用" };
            seenRefs.add(dedupeKey);
            refs.push(checked.ref);
          }
          usedRefsJson = true;
          continue;
        }

        const key = canonicalFlag[name] ?? name;
        if (flags[key] !== undefined) return { ok: false, error: `选项 --${name} 不能重复` };

        if (key === "after") {
          if (!/^\d+$/.test(value) || !Number.isSafeInteger(Number(value))) {
            return { ok: false, error: `选项 --${name} 必须为非负整数` };
          }
        } else if (key === "version") {
          if (!/^[1-9]\d*$/.test(value) || !Number.isSafeInteger(Number(value))) {
            return { ok: false, error: `选项 --${name} 必须为正整数` };
          }
        } else if (key === "lease") {
          if (!/^[1-9]\d*$/.test(value)) {
            return { ok: false, error: `选项 --${name} 必须为 1–${maxLeaseMinutes} 的整数` };
          }
          const minutes = Number(value);
          if (!Number.isSafeInteger(minutes) || minutes < 1 || minutes > maxLeaseMinutes) {
            return { ok: false, error: `选项 --${name} 必须为 1–${maxLeaseMinutes} 的整数` };
          }
        } else if (key === "kind") {
          if (!validKinds.has(value)) {
            return { ok: false, error: "选项 --kind 须为 decision | finding | task | blocker" };
          }
        } else if (key === "status") {
          if (!validResolveStatuses.has(value)) {
            return { ok: false, error: "选项 --status 须为 done | dismissed" };
          }
        } else if (key === "id" || key === "supersedes") {
          if ((eq < 0 && value.startsWith("--")) || value.length > 200 || badIdRe.test(value)) {
            return { ok: false, error: `选项 --${name} 的 ID 无效` };
          }
        } else if (key === "file") {
          if ((eq < 0 && value.startsWith("--")) || value.trim() !== value) {
            return { ok: false, error: "选项 --file 的文件路径无效（不能以空白开头或结尾）" };
          }
          fileArgs.push(value);
        } else if (key === "text") {
          if (!value.trim() || value.includes("\0")) {
            return { ok: false, error: `选项 --${name} 不能为空` };
          }
          if (Array.from(value.trim()).length > maxSummaryChars) {
            return { ok: false, error: `选项 --${name} 不能超过 ${maxSummaryChars} 字` };
          }
        }

        flags[key] = value;
        continue;
      }
      return { ok: false, error: `未知选项: --${name}` };
    }
    if (arg.startsWith("-") && arg.length > 1) {
      return { ok: false, error: `未知选项: ${arg}` };
    }
    positional.push(arg);
  }

  if (flags.file !== undefined && flags.text !== undefined) {
    return { ok: false, error: "不能同时指定 --text/--summary 和 --file" };
  }
  if (flags["clear-refs"] && (usedSingleRef || usedRefsJson)) {
    return { ok: false, error: "不能同时使用 --clear-refs 和 --ref/--refs" };
  }
  if (!help && normalizedSub === "post") {
    if (flags.version !== undefined && flags.supersedes === undefined) {
      return { ok: false, error: "--version 仅在与 --supersedes 一起使用时传入" };
    }
    if (flags.supersedes !== undefined && flags.version === undefined) {
      return { ok: false, error: "使用 --supersedes 时必须同时传 --version <旧条目版本>" };
    }
  }
  if (!help && versionRequiredSubs.has(normalizedSub) && flags.version === undefined) {
    return { ok: false, error: "缺少版本号，请传 --version <v>" };
  }

  return {
    ok: true,
    sub: normalizedSub,
    help,
    json,
    positional,
    flags,
    refs,
    hasRefs: usedSingleRef || usedRefsJson || Boolean(flags["clear-refs"]),
    fileArgs,
  };
}
