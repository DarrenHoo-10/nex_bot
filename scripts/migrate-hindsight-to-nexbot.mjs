#!/usr/bin/env node
// One-time audited migration tool: exports active project memories from Hindsight
// and imports them idempotently into NexBot Core's `workspace_memories` table +
// FTS5 index + local Qwen3-Embedding vectors (`memory_vectors`).
//
// Safety guarantees:
// - Never mutates Hindsight; read-only GET export from Hindsight API (full pagination).
// - Filters out probe/test/empty banks using explicit delimited rules (printed in --list-only / --dry-run).
// - Screens ALL imported fields (title, text, tags, sourceRef) with the full secret matcher
//   (aligned with shared/secrets.ts `looksSecret`) in dry-run, write, and embed paths.
// - Idempotent across ALL statuses (active/superseded/deleted) via persistent `source_ref`
//   mapping (`hindsight:<bank>:<origId>`), so deleted/edited entries are never resurrected.
// - Splits records exceeding 10,000 chars into explicit chunks instead of silent truncation.
// - Respects configured embedding `dimensions` and validates vector count/dims/finiteness.
// - Verifies `PRAGMA integrity_check` and `PRAGMA foreign_key_check` after commit.
// - Always rehearse on a `.backup` copy of `core.db` before running against production.
//
// Usage:
//   node scripts/migrate-hindsight-to-nexbot.mjs --db <core.db> --list-only
//   node scripts/migrate-hindsight-to-nexbot.mjs --db <core.db> --dry-run
//   node scripts/migrate-hindsight-to-nexbot.mjs --db <core.db> [--banks nex_bot,nex_stock] [--embed-url http://127.0.0.1:18080/v1 --embed-model Qwen3-Embedding-0.6B]

import { createHash, randomUUID } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";

const MAX_MEMORY_CHARS = 10_000;
const RESTRICTED_RE = /过敏|病史|诊断|确诊|用药|药物|处方|体检|血压|血糖|怀孕|抑郁|焦虑症|手术|住院|身份证|护照|驾驶证|社保号|证件号|密码|口令|验证码|私钥|助记词|银行卡|卡号|信用卡|账户余额|存款|贷款|工资|薪资|年薪|月薪/;
// Aligned with shared/secrets.ts `looksSecret` plus common cloud/git tokens.
const SECRET_LIKE_RE = /-----BEGIN .*PRIVATE KEY-----|\bsk-[\w-]{16,}|\bghp_[A-Za-z0-9]{20,}|\bAKIA[0-9A-Z]{16}|(?:密码|密钥|password|api[_ -]?key)\s*[:=：]\s*\S{6,}/i;
const EMBED_BATCH = 32;
const EMBED_CHARS_PER_BATCH = 24_000;
const EMBED_ITEM_CHARS = 3000;

const PROBE_BANK_RULES = [
  { name: "exact-probe-name", re: /^(?:test|hi|work|app|repo|new-chat|discovery|Administrator)$/i },
  { name: "known-probe-prefix", re: /^(?:td-line-probe|omb-inbox-probe|nex-zcode-probe-|tools-magpie(?:$|[-_])|https-github-com-)/i },
  { name: "numeric-temp-bank", re: /^\d{10,}-/ },
  { name: "hex16-ephemeral-bank", re: /^[0-9a-f]{16}$/i },
];

function matchProbeRule(bankId) {
  for (const rule of PROBE_BANK_RULES) {
    if (rule.re.test(bankId)) return rule.name;
  }
  return null;
}

function hasSecret(values) {
  for (const v of values) {
    if (typeof v === "string" && v && SECRET_LIKE_RE.test(v)) return true;
  }
  return false;
}

function parseArgs(argv) {
  const out = {
    db: "",
    hindsightUrl: process.env.HINDSIGHT_API_URL || "",
    hindsightToken: process.env.HINDSIGHT_API_TOKEN || "",
    embedUrl: process.env.NEX_EMBED_URL || "",
    embedModel: process.env.NEX_EMBED_MODEL || "",
    embedKey: process.env.NEX_EMBED_KEY || "",
    embedDims: process.env.NEX_EMBED_DIMS ? Number(process.env.NEX_EMBED_DIMS) : null,
    banks: null,
    excludeBanks: new Set(),
    listOnly: false,
    dryRun: false,
    skipEmbed: false,
    minFacts: 1,
    pageLimit: 500,
    workspaceId: "personal",
    ownerUserId: "local-owner",
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => argv[++i];
    if (a === "--db") out.db = next() || "";
    else if (a === "--hindsight-url") out.hindsightUrl = next() || "";
    else if (a === "--hindsight-token") out.hindsightToken = next() || "";
    else if (a === "--embed-url") out.embedUrl = next() || "";
    else if (a === "--embed-model") out.embedModel = next() || "";
    else if (a === "--embed-key") out.embedKey = next() || "";
    else if (a === "--embed-dims") {
      const n = Number(next());
      if (!Number.isSafeInteger(n) || n <= 0) throw new Error("--embed-dims 必须为正整数");
      out.embedDims = n;
    } else if (a === "--banks") out.banks = new Set((next() || "").split(",").map((s) => s.trim()).filter(Boolean));
    else if (a === "--exclude") {
      for (const s of (next() || "").split(",").map((v) => v.trim()).filter(Boolean)) out.excludeBanks.add(s);
    } else if (a === "--list-only") out.listOnly = true;
    else if (a === "--dry-run") out.dryRun = true;
    else if (a === "--skip-embed") out.skipEmbed = true;
    else if (a === "--workspace") out.workspaceId = next() || "personal";
    else if (a === "--owner") out.ownerUserId = next() || "local-owner";
    else if (a === "--help" || a === "-h") {
      console.log(
        "用法: node scripts/migrate-hindsight-to-nexbot.mjs --db <core.db> [--list-only] [--dry-run] [--banks a,b] [--exclude x,y] [--skip-embed] [--embed-url <url> --embed-model <model> --embed-dims <n>]",
      );
      process.exit(0);
    }
  }
  const cfgPath = path.join(os.homedir(), ".hindsight", "coding-agent.json");
  if ((!out.hindsightUrl || !out.hindsightToken) && existsSync(cfgPath)) {
    const cfg = JSON.parse(readFileSync(cfgPath, "utf8"));
    if (!out.hindsightUrl && typeof cfg.apiUrl === "string") out.hindsightUrl = cfg.apiUrl;
    if (!out.hindsightToken && typeof cfg.apiToken === "string") out.hindsightToken = cfg.apiToken;
  }
  out.hindsightUrl = out.hindsightUrl.replace(/\/+$/, "");
  return out;
}

function sha256(str) {
  return createHash("sha256").update(str, "utf8").digest("hex");
}

function mapKind(rawType) {
  const lower = String(rawType || "").toLowerCase();
  if (lower === "observation") return "observation";
  if (lower === "experience") return "lesson";
  if (lower === "decision") return "decision";
  if (lower === "rule") return "rule";
  return "fact";
}

function cleanMemoryText(raw) {
  let ref = "";
  let text = String(raw || "").replace(/\r\n?/g, "\n").trim();
  const refMatch = /^REF-ID:\s*(\S+)\s*/i.exec(text);
  if (refMatch) {
    ref = refMatch[1];
    text = text.slice(refMatch[0].length).trim();
  }
  return { text, ref };
}

function splitLongText(text) {
  if (text.length <= MAX_MEMORY_CHARS) return [text];
  const chunkLimit = MAX_MEMORY_CHARS - 24;
  const parts = [];
  for (let offset = 0; offset < text.length; offset += chunkLimit) {
    parts.push(text.slice(offset, offset + chunkLimit));
  }
  return parts.map((p, idx) => `[part ${idx + 1}/${parts.length}]\n${p}`);
}

function unitVector(values, expectedDims) {
  if (!Array.isArray(values) || values.length === 0) throw new Error("无效的空向量");
  if (expectedDims && values.length !== expectedDims) {
    throw new Error(`向量维度不匹配：期望 ${expectedDims}，实际 ${values.length}`);
  }
  const vec = new Float32Array(values.length);
  let norm = 0;
  for (let i = 0; i < values.length; i++) {
    const v = values[i];
    if (typeof v !== "number" || !Number.isFinite(v)) throw new Error("向量包含非有限数值");
    vec[i] = v;
    norm += v * v;
  }
  norm = Math.sqrt(norm);
  if (!(norm > 0)) throw new Error("零向量");
  for (let i = 0; i < vec.length; i++) vec[i] /= norm;
  return vec;
}

async function hsFetch(baseUrl, token, route) {
  const res = await fetch(`${baseUrl}${route}`, {
    headers: { Authorization: `Bearer ${token}` },
    signal: AbortSignal.timeout(30_000),
  });
  if (!res.ok) throw new Error(`Hindsight ${route} 返回 ${res.status}`);
  return await res.json();
}

async function listAllBanks(baseUrl, token) {
  const all = [];
  const seen = new Set();
  const limit = 100;
  let offset = 0;
  let declaredTotal = null;
  for (;;) {
    const body = await hsFetch(baseUrl, token, `/v1/default/banks?limit=${limit}&offset=${offset}`);
    if (!body || typeof body !== "object" || !Array.isArray(body.banks)) {
      throw new Error("Hindsight /v1/default/banks 返回了未知响应结构");
    }
    const page = body.banks;
    if (typeof body.total === "number" && Number.isFinite(body.total)) declaredTotal = body.total;
    if (page.length === 0) {
      if (declaredTotal !== null && all.length < declaredTotal) {
        throw new Error(`Hindsight 列库提前结束：声明 total=${declaredTotal}，仅获取到 ${all.length}`);
      }
      break;
    }
    let added = 0;
    for (const bank of page) {
      const id = String(bank?.bank_id ?? "");
      if (id && !seen.has(id)) {
        seen.add(id);
        all.push(bank);
        added++;
      }
    }
    if (added === 0) {
      if (declaredTotal !== null && all.length < declaredTotal) {
        throw new Error(`Hindsight 列库分页无进展：offset=${offset}，已获取 ${all.length}/${declaredTotal}`);
      }
      break;
    }
    offset += page.length;
    if (declaredTotal !== null) {
      if (all.length >= declaredTotal) break;
    } else if (page.length < limit) {
      break;
    }
  }
  return all;
}

async function exportBankMemories(baseUrl, token, bankId, pageLimit) {
  const all = [];
  const seenIds = new Set();
  let offset = 0;
  let declaredTotal = null;
  for (;;) {
    const body = await hsFetch(
      baseUrl,
      token,
      `/v1/default/banks/${encodeURIComponent(bankId)}/memories/list?limit=${pageLimit}&offset=${offset}`,
    );
    if (!body || typeof body !== "object") {
      throw new Error(`Hindsight 导出 ${bankId} 返回了无效响应`);
    }
    const items = Array.isArray(body.items)
      ? body.items
      : Array.isArray(body.memories)
        ? body.memories
        : Array.isArray(body.results)
          ? body.results
          : null;
    if (items === null) {
      throw new Error(`Hindsight 导出 ${bankId} 返回了未知字段结构`);
    }
    if (typeof body.total === "number" && Number.isFinite(body.total)) declaredTotal = body.total;
    if (!items.length) {
      if (declaredTotal !== null && all.length < declaredTotal) {
        throw new Error(`Hindsight 导出 ${bankId} 提前结束：声明 total=${declaredTotal}，仅获取到 ${all.length}`);
      }
      break;
    }
    let added = 0;
    for (const item of items) {
      const key = item?.id !== undefined && item?.id !== null ? String(item.id) : null;
      if (key && seenIds.has(key)) continue;
      if (key) seenIds.add(key);
      all.push(item);
      added++;
    }
    if (added === 0) {
      if (declaredTotal !== null && all.length < declaredTotal) {
        throw new Error(`Hindsight 导出 ${bankId} 分页无进展（重复页）：offset=${offset}，已获取 ${all.length}/${declaredTotal}`);
      }
      break;
    }
    offset += items.length;
    if (declaredTotal !== null) {
      if (all.length >= declaredTotal) break;
    } else if (items.length < pageLimit) {
      break;
    }
  }
  return all;
}

async function batchEmbed(db, opts) {
  let embedUrl = opts.embedUrl;
  let embedModel = opts.embedModel;
  let embedKey = opts.embedKey;
  let embedDims = opts.embedDims;
  if (!embedUrl || !embedModel || !embedDims) {
    const row = db
      .prepare("SELECT enabled, base_url, model, dimensions FROM memory_retrieval_settings WHERE kind='embedding'")
      .get();
    if (row && Number(row.enabled) === 1) {
      embedUrl = embedUrl || String(row.base_url);
      embedModel = embedModel || String(row.model);
      if (!embedDims && Number(row.dimensions) > 0) embedDims = Number(row.dimensions);
    }
  }
  if (!embedUrl || !embedModel) {
    console.log("未检测到可用的 Embedding 配置，跳过本机向量化（可在 Core 启动后通过 `nex memory embed` 补齐）。");
    return { embedded: 0, skippedSecret: 0 };
  }
  const pending = db
    .prepare(
      `SELECT r.id, r.version, r.title, r.content, r.tags_json, v.model AS v_model, v.dims AS v_dims, v.content_hash AS v_hash
       FROM workspace_memories r
       LEFT JOIN memory_vectors v ON v.kind='workspace_memory' AND v.ref_id=r.id
       WHERE r.workspace_id=? AND r.owner_user_id=? AND r.status='active'`,
    )
    .all(opts.workspaceId, opts.ownerUserId);

  const queue = [];
  let skippedSecret = 0;
  for (const row of pending) {
    const tags = JSON.parse(String(row.tags_json || "[]"));
    const title = String(row.title || "").trim();
    const content = String(row.content || "").trim();
    if (hasSecret([title, content, ...tags])) {
      skippedSecret++;
      continue;
    }
    const body = [title, content, tags.length ? `tags: ${tags.join(", ")}` : ""]
      .filter(Boolean)
      .join("\n")
      .slice(0, EMBED_ITEM_CHARS);
    if (!body.trim()) continue;
    const digest = sha256(body);
    if (row.v_model === embedModel && (!embedDims || Number(row.v_dims) === embedDims) && row.v_hash === digest) {
      continue;
    }
    queue.push({ id: String(row.id), version: Number(row.version ?? 1), input: body, digest });
  }
  if (!queue.length) return { embedded: 0, skippedSecret };

  const batches = [];
  let cur = [];
  let chars = 0;
  for (const item of queue) {
    if (cur.length && (cur.length >= EMBED_BATCH || chars + item.input.length > EMBED_CHARS_PER_BATCH)) {
      batches.push(cur);
      cur = [];
      chars = 0;
    }
    cur.push(item);
    chars += item.input.length;
  }
  if (cur.length) batches.push(cur);

  let embedded = 0;
  const endpoint = `${embedUrl.replace(/\/+$/, "")}/embeddings`;
  const checkStmt = db.prepare(
    "SELECT status, version, title, content, tags_json FROM workspace_memories WHERE id=? AND workspace_id=? AND owner_user_id=?",
  );
  const isRowUnchanged = (item) => {
    const live = checkStmt.get(item.id, opts.workspaceId, opts.ownerUserId);
    if (!live || live.status !== "active" || Number(live.version ?? 0) !== item.version) return false;
    const liveTags = JSON.parse(String(live.tags_json || "[]"));
    const liveTitle = String(live.title || "").trim();
    const liveContent = String(live.content || "").trim();
    if (hasSecret([liveTitle, liveContent, ...liveTags])) return false;
    const liveBody = [liveTitle, liveContent, liveTags.length ? `tags: ${liveTags.join(", ")}` : ""]
      .filter(Boolean)
      .join("\n")
      .slice(0, EMBED_ITEM_CHARS);
    return sha256(liveBody) === item.digest;
  };
  for (let b = 0; b < batches.length; b++) {
    // Re-read each row RIGHT BEFORE sending to embedding endpoint so rows deleted/forgotten during earlier batches never leave host.
    const liveBatch = batches[b].filter(isRowUnchanged);
    if (!liveBatch.length) continue;
    const reqBody = {
      model: embedModel,
      input: liveBatch.map((x) => x.input),
      encoding_format: "float",
      ...(embedDims ? { dimensions: embedDims } : {}),
    };
    const res = await fetch(endpoint, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        ...(embedKey ? { Authorization: `Bearer ${embedKey}` } : {}),
      },
      body: JSON.stringify(reqBody),
      signal: AbortSignal.timeout(60_000),
    });
    if (!res.ok) throw new Error(`Embedding 批次 ${b + 1}/${batches.length} 失败: HTTP ${res.status}`);
    const payload = await res.json();
    if (!payload || !Array.isArray(payload.data) || payload.data.length !== liveBatch.length) {
      throw new Error(`Embedding 批次 ${b + 1} 返回数量不匹配：期望 ${liveBatch.length}，实际 ${payload?.data?.length ?? 0}`);
    }
    const sorted = [...payload.data].sort((x, y) => Number(x.index ?? 0) - Number(y.index ?? 0));
    const ts = Date.now();
    db.exec("BEGIN IMMEDIATE");
    try {
      const stmt = db.prepare(
        `INSERT INTO memory_vectors(kind, ref_id, model, dims, vector, content_hash, updated_at)
         VALUES ('workspace_memory', ?, ?, ?, ?, ?, ?)
         ON CONFLICT(kind, ref_id) DO UPDATE SET
           model=excluded.model, dims=excluded.dims, vector=excluded.vector,
           content_hash=excluded.content_hash, updated_at=excluded.updated_at`,
      );
      liveBatch.forEach((item, idx) => {
        const vec = unitVector(sorted[idx]?.embedding, embedDims);
        if (!embedDims) embedDims = vec.length;
        if (!isRowUnchanged(item)) return;
        const bytes = new Uint8Array(vec.buffer.slice(vec.byteOffset, vec.byteOffset + vec.byteLength));
        stmt.run(item.id, embedModel, vec.length, bytes, item.digest, ts);
        embedded++;
      });
      db.exec("COMMIT");
    } catch (err) {
      db.exec("ROLLBACK");
      throw err;
    }
    console.log(`向量化进度: ${embedded}/${queue.length}`);
  }
  return { embedded, skippedSecret };
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (!opts.hindsightUrl || !opts.hindsightToken) {
    throw new Error("缺少 Hindsight 地址或令牌，请传入 --hindsight-url / --hindsight-token 或配置 ~/.hindsight/coding-agent.json");
  }
  const allBanks = await listAllBanks(opts.hindsightUrl, opts.hindsightToken);
  const foundBankIds = new Set(allBanks.map((b) => String(b.bank_id || "")));
  if (opts.banks) {
    const missing = [...opts.banks].filter((b) => !foundBankIds.has(b));
    if (missing.length) {
      throw new Error(`--banks 中指定的库不存在于 Hindsight：${missing.join(", ")}`);
    }
  }

  const selected = [];
  const skipped = [];
  for (const bank of allBanks) {
    const bankId = String(bank.bank_id || "");
    const facts = Number(bank.fact_count ?? 0);
    if (opts.banks) {
      if (opts.banks.has(bankId)) selected.push({ bankId, facts });
      else skipped.push({ bankId, facts, reason: "not-in-allowlist" });
      continue;
    }
    if (opts.excludeBanks.has(bankId)) {
      skipped.push({ bankId, facts, reason: "excluded" });
    } else if (facts < opts.minFacts) {
      skipped.push({ bankId, facts, reason: "empty" });
    } else {
      const probeRule = matchProbeRule(bankId);
      if (probeRule) skipped.push({ bankId, facts, reason: `probe:${probeRule}` });
      else selected.push({ bankId, facts });
    }
  }

  console.log(`待迁移库 (${selected.length}):`);
  for (const b of selected) console.log(`  + ${b.bankId} (facts: ${b.facts})`);
  console.log(`跳过库 (${skipped.length}):`);
  for (const b of skipped) console.log(`  - ${b.bankId} (facts: ${b.facts}, reason: ${b.reason})`);

  if (opts.listOnly) return;
  if (!opts.db) throw new Error("请通过 --db <core.db> 指定目标 NexBot Core SQLite 数据库");

  const db = opts.dryRun ? null : new DatabaseSync(opts.db);
  if (db) {
    db.exec("PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;");
    const hasTable = db.prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name='workspace_memories'").get();
    if (!hasTable) throw new Error("目标库尚未应用迁移 96（缺少 workspace_memories 表），请先升级 Core");
  }

  const PROJECT_KEY_RE = /^[\p{L}\p{N}][\p{L}\p{N}._-]{0,63}$/u;
  const RESERVED_SELECTORS = new Set(["all", "global", "workspace", "auto"]);
  const normalizeProjectKey = (raw) => {
    const rawTrimmed = String(raw ?? "").trim();
    if (!rawTrimmed || rawTrimmed === "default" || rawTrimmed === "未知项目") return null;
    const lower = rawTrimmed.toLowerCase();
    if (RESERVED_SELECTORS.has(lower)) return `proj-${lower}-${sha256(rawTrimmed).slice(0, 8)}`;
    const nfkc = rawTrimmed.normalize("NFKC");
    if (rawTrimmed === nfkc && PROJECT_KEY_RE.test(rawTrimmed)) return rawTrimmed;
    const base = nfkc
      .replace(/[^\p{L}\p{N}._-]+/gu, "-")
      .replace(/^[^\p{L}\p{N}]+|[^\p{L}\p{N}]+$/gu, "")
      .slice(0, 48);
    const digest = sha256(rawTrimmed).slice(0, 8);
    const candidate = base ? `${base}-${digest}` : `proj-${digest}`;
    return PROJECT_KEY_RE.test(candidate) ? candidate.slice(0, 64) : null;
  };

  const stats = { imported: 0, deduplicated: 0, skippedSecret: 0, skippedEmpty: 0, splitLongRecords: 0 };
  for (const { bankId } of selected) {
    const records = await exportBankMemories(opts.hindsightUrl, opts.hindsightToken, bankId, opts.pageLimit);
    const scope = bankId === "default" ? "workspace" : "project";
    const projectKey = scope === "project" ? normalizeProjectKey(bankId) : null;
    if (scope === "project" && !projectKey) {
      throw new Error(`无法规范化项目库标识: ${bankId}`);
    }
    console.log(`处理 ${bankId}: 导出 ${records.length} 条`);

    const buildEntries = (rec) => {
      const { text: fullText, ref } = cleanMemoryText(rec.text ?? rec.content ?? "");
      if (!fullText) return { status: "empty", entries: [] };
      const tags = Array.isArray(rec.tags) ? rec.tags.filter((t) => typeof t === "string").slice(0, 12) : [];
      const baseRef = `hindsight:${bankId}:${String(rec.id || ref || `h:${sha256(fullText).slice(0, 24)}`)}`.slice(0, 220);
      if (hasSecret([fullText, ref, baseRef, ...tags])) return { status: "secret", entries: [] };
      const parts = splitLongText(fullText);
      const recordSensitivity = RESTRICTED_RE.test([fullText, ...tags].join("\n")) ? "restricted" : "normal";
      const entries = parts.map((chunk, idx) => {
        const title = chunk.split(/\n/)[0].slice(0, 80);
        const sourceRef = parts.length > 1 ? `${baseRef}#p${idx + 1}` : baseRef;
        return { text: chunk, title, tags, sourceRef, sensitivity: recordSensitivity };
      });
      return { status: "ok", split: parts.length > 1, entries };
    };

    if (opts.dryRun) {
      for (const rec of records) {
        const built = buildEntries(rec);
        if (built.status === "empty") stats.skippedEmpty++;
        else if (built.status === "secret") stats.skippedSecret++;
        else {
          if (built.split) stats.splitLongRecords++;
          stats.imported += built.entries.length;
        }
      }
      continue;
    }

    // Check persistent source_ref AND irreversible forgotten tombstone (`forgotten:<sha256(source_ref)>`) across ALL statuses,
    // plus active/existing content_hash, so forgotten/edited records are never re-imported on re-runs.
    const existsByRefStmt = db.prepare(
      `SELECT 1 FROM workspace_memories
       WHERE workspace_id=? AND owner_user_id=? AND source_kind='hindsight_migration' AND source_ref IN (?, ?) LIMIT 1`,
    );
    const existsByHashStmt = db.prepare(
      `SELECT 1 FROM workspace_memories
       WHERE workspace_id=? AND owner_user_id=? AND scope=? AND COALESCE(project_key,'')=? AND content_hash=? LIMIT 1`,
    );
    const insertMem = db.prepare(
      `INSERT INTO workspace_memories
       (id, workspace_id, owner_user_id, scope, project_key, bot_id, kind, title, content, tags_json, source_kind, source_ref, sensitivity, status, superseded_by, version, content_hash, created_at, updated_at)
       VALUES (?, ?, ?, ?, ?, NULL, ?, ?, ?, ?, 'hindsight_migration', ?, ?, 'active', NULL, 1, ?, ?, ?)`,
    );
    const insertFts = db.prepare(
      "INSERT INTO workspace_memory_search(memory_id, project_key, title, content, tags) VALUES (?, ?, ?, ?, ?)",
    );
    const insertVer = db.prepare(
      "INSERT INTO workspace_memory_versions(memory_id, version, title, content, tags_json, content_hash, actor, created_at) VALUES (?, 1, ?, ?, ?, ?, 'hindsight-migration', ?)",
    );

    let bankImported = 0;
    db.exec("BEGIN IMMEDIATE");
    try {
      for (const rec of records) {
        const built = buildEntries(rec);
        if (built.status === "empty") {
          stats.skippedEmpty++;
          continue;
        }
        if (built.status === "secret") {
          stats.skippedSecret++;
          continue;
        }
        if (built.split) stats.splitLongRecords++;
        const kind = mapKind(rec.fact_type ?? rec.type);
        const parsedTime = Date.parse(String(rec.occurred_start ?? rec.mentioned_at ?? rec.created_at ?? ""));
        const ts = Number.isFinite(parsedTime) ? parsedTime : Date.now();
        for (const entry of built.entries) {
          const contentHash = sha256(entry.text);
          const forgottenRef = `forgotten:${sha256(entry.sourceRef)}`;
          if (
            existsByRefStmt.get(opts.workspaceId, opts.ownerUserId, entry.sourceRef, forgottenRef) ||
            existsByHashStmt.get(opts.workspaceId, opts.ownerUserId, scope, projectKey ?? "", contentHash)
          ) {
            stats.deduplicated++;
            continue;
          }
          const memId = randomUUID();
          const tagsJson = JSON.stringify(entry.tags);
          const sensitivity = entry.sensitivity;
          insertMem.run(
            memId,
            opts.workspaceId,
            opts.ownerUserId,
            scope,
            projectKey,
            kind,
            entry.title,
            entry.text,
            tagsJson,
            entry.sourceRef,
            sensitivity,
            contentHash,
            ts,
            ts,
          );
          insertFts.run(memId, projectKey ?? "", entry.title, entry.text, entry.tags.join(" "));
          insertVer.run(memId, entry.title, entry.text, tagsJson, contentHash, ts);
          stats.imported++;
          bankImported++;
        }
      }
      db.prepare(
        "INSERT INTO audit_records(id, workspace_id, actor_user_id, action, entity_type, entity_id, details_json, created_at) VALUES (?, ?, ?, 'hindsight.migrate', 'workspace_memory', ?, ?, ?)",
      ).run(randomUUID(), opts.workspaceId, opts.ownerUserId, bankId, JSON.stringify({ bankId, imported: bankImported }), Date.now());
      db.exec("COMMIT");
    } catch (err) {
      db.exec("ROLLBACK");
      throw err;
    }
  }

  console.log("迁移统计:", JSON.stringify(stats));
  if (db) {
    if (!opts.skipEmbed) {
      const emb = await batchEmbed(db, opts);
      console.log("向量化结果:", JSON.stringify(emb));
    }
    const integrity = db.prepare("PRAGMA integrity_check").get();
    const fk = db.prepare("PRAGMA foreign_key_check").all();
    console.log("integrity_check:", integrity, "foreign_key_issues:", fk.length);
    if (integrity?.integrity_check !== "ok" || fk.length > 0) {
      throw new Error("数据库一致性检查失败");
    }
    db.close();
  }
}

main().catch((err) => {
  console.error(err instanceof Error ? err.message : String(err));
  process.exit(1);
});
