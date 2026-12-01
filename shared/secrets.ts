// Shared types, validation, reference parsing, and masking for NexBot Secrets.
// Pure TypeScript with no Node or DOM APIs so Core, Device Node, and Web UI share it.

export type SecretFieldType = "text" | "email" | "url" | "password" | "multiline";

export const SECRET_FIELD_TYPES: readonly SecretFieldType[] = ["text", "email", "url", "password", "multiline"];

export interface SecretField {
  key: string;
  label: string;
  type: SecretFieldType;
  required?: boolean;
  default?: string;
  placeholder?: string;
}

export interface SecretForm {
  fields: SecretField[];
}

export type SecretRequestKind = "fill" | "reveal";

export type SecretRequestStatus = "pending" | "provided" | "dismissed" | "superseded" | "expired" | "revealed";

export interface SecretCardView {
  requestId: string;
  kind: SecretRequestKind;
  itemId?: string;
  scene: string;
  form: SecretForm;
  status: SecretRequestStatus;
  update: boolean;
  expiresAt: number;
  decidedAt?: number;
  decidedDevice?: string;
}

export interface SecretItemSummary {
  id: string;
  scene: string;
  form: SecretForm;
  createdBy: string;
  version: number;
  createdAt: number;
  updatedAt: number;
  lastUsedAt: number | null;
  deletedAt: number | null;
}

export interface SecretEventView {
  id: string;
  itemId: string;
  actor: string;
  action: "create" | "update" | "rename" | "reveal" | "use" | "delete" | "restore" | "purge";
  toolCallId: string | null;
  sink: string | null;
  channel: string | null;
  createdAt: number;
}

export interface SecretRef {
  itemId: string;
  field: string;
}

export interface MaskEntry {
  value: string;
  label: string;
  replacement?: string;
}

export const SECRET_ID_RE = /^sec_[a-z2-7]{12}$/;
export const SECRET_FIELD_KEY_RE = /^[a-z][a-z0-9_]{0,31}$/;
export const SECRET_REF_RE = /^(sec_[a-z2-7]{12})\.([a-z][a-z0-9_]{0,31})$/;
export const SECRET_TEMPLATE_RE = /\{\{secret:(sec_[a-z2-7]{12})\.([a-z][a-z0-9_]{0,31})\}\}/g;
export const SECRET_EXACT_TEMPLATE_RE = /^\{\{secret:(sec_[a-z2-7]{12})\.([a-z][a-z0-9_]{0,31})\}\}$/;
export const SECRET_ENV_NAME_RE = /^[A-Za-z_][A-Za-z0-9_]{0,63}$/;

export const SECRET_MAX_ITEMS = 500;
export const SECRET_MAX_FIELDS = 8;
export const SECRET_MAX_VALUES_BYTES = 16 * 1024;
export const SECRET_MAX_PENDING_FILL_PER_CONV = 3;
export const SECRET_MAX_REVEALS_PER_HOUR = 20;
export const SECRET_FILL_TTL_MS = 24 * 60 * 60_000;
export const SECRET_REVEAL_TTL_MS = 10 * 60_000;
export const SECRET_REVEAL_DISPLAY_MS = 30_000;
export const SECRET_PURGE_DAYS = 30;
export const SECRET_PURGE_MS = SECRET_PURGE_DAYS * 24 * 60 * 60_000;
export const SECRET_MAX_ENV_BINDINGS = 16;

const SECRET_LIKE_RE = /-----BEGIN .*PRIVATE KEY-----|\bsk-[\w-]{16,}|(?:密码|密钥|password|api[_ -]?key)\s*[:=：]\s*\S{6,}/i;
const ANY_REF_RE = /\{\{secret:(sec_[a-z2-7]{12})\.([a-z][a-z0-9_]{0,31})\}\}|(?<![a-z0-9_])(sec_[a-z2-7]{12})\.([a-z][a-z0-9_]{0,31})(?![a-z0-9_])/g;
const EMAIL_RE = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;

/** Matches text that looks like a raw credential/key (shared with assistant-memory.ts). */
export function looksSecret(text: string): boolean {
  return SECRET_LIKE_RE.test(text);
}

export function validateScene(input: unknown): string {
  if (typeof input !== "string") throw new Error("场景必须为字符串");
  const trimmed = input.trim();
  if (!trimmed) throw new Error("场景不能为空");
  if (/[\r\n\0]/.test(trimmed)) throw new Error("场景不能包含换行或控制字符");
  if (trimmed.length > 60) throw new Error("场景不能超过 60 字");
  if (looksSecret(trimmed)) throw new Error("场景不能包含密钥或密码明文");
  return trimmed;
}

export function validateSecretForm(input: unknown): SecretForm {
  if (!input || typeof input !== "object" || Array.isArray(input)) {
    throw new Error("表单格式无效");
  }
  const rawFields = (input as { fields?: unknown }).fields;
  if (!Array.isArray(rawFields) || rawFields.length < 1 || rawFields.length > SECRET_MAX_FIELDS) {
    throw new Error(`表单必须包含 1 到 ${SECRET_MAX_FIELDS} 个字段`);
  }
  const seen = new Set<string>();
  const fields: SecretField[] = [];
  for (const raw of rawFields) {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
      throw new Error("表单字段格式无效");
    }
    const entry = raw as Record<string, unknown>;
    if (typeof entry.key !== "string" || !SECRET_FIELD_KEY_RE.test(entry.key)) {
      throw new Error("字段 key 必须以小写字母开头，只包含小写字母、数字和下划线（最多 32 字符）");
    }
    if (seen.has(entry.key)) {
      throw new Error(`字段 key 重复：${entry.key}`);
    }
    seen.add(entry.key);

    if (typeof entry.label !== "string") throw new Error("字段名称必须为字符串");
    const label = entry.label.trim();
    if (label.length < 1 || label.length > 20 || /[\r\n\0]/.test(label)) {
      throw new Error("字段名称须为 1 到 20 字且不能换行");
    }
    if (looksSecret(label)) throw new Error("字段名称不能包含密钥明文");

    if (typeof entry.type !== "string" || !(SECRET_FIELD_TYPES as readonly string[]).includes(entry.type)) {
      throw new Error(`字段类型无效：${String(entry.type ?? "")}`);
    }

    const required = entry.required === undefined ? true : entry.required;
    if (typeof required !== "boolean") throw new Error("字段 required 须为布尔值");

    let defaultVal: string | undefined;
    if (entry.default !== undefined && entry.default !== null) {
      if (typeof entry.default !== "string" || entry.default.length > 200 || /[\r\n\0]/.test(entry.default)) {
        throw new Error("字段默认值不能超过 200 字且不能包含换行");
      }
      if (looksSecret(entry.default)) throw new Error("字段默认值只能填写公开信息，不能包含密钥明文");
      if (entry.default.length > 0) defaultVal = entry.default;
    }

    let placeholder: string | undefined;
    if (entry.placeholder !== undefined && entry.placeholder !== null) {
      if (typeof entry.placeholder !== "string" || entry.placeholder.length > 200 || /[\r\n\0]/.test(entry.placeholder)) {
        throw new Error("字段占位提示不能超过 200 字且不能包含换行");
      }
      if (looksSecret(entry.placeholder)) throw new Error("字段占位提示只能填写公开信息，不能包含密钥明文");
      if (entry.placeholder.length > 0) placeholder = entry.placeholder;
    }

    fields.push({
      key: entry.key,
      label,
      type: entry.type as SecretFieldType,
      ...(required === false ? { required: false } : { required: true }),
      ...(defaultVal !== undefined ? { default: defaultVal } : {}),
      ...(placeholder !== undefined ? { placeholder } : {}),
    });
  }
  return { fields };
}

export function utf8ByteLength(text: string): number {
  return new TextEncoder().encode(text).length;
}

export interface ValidateValuesOptions {
  isUpdate?: boolean;
  existing?: Record<string, string>;
  addedKeys?: ReadonlySet<string>;
}

/** Validates and normalizes submitted secret field values. Never includes secret values in error messages. */
export function validateSecretValues(
  form: SecretForm,
  input: unknown,
  options: ValidateValuesOptions = {},
): Record<string, string> {
  if (!input || typeof input !== "object" || Array.isArray(input)) {
    throw new Error("私密信息格式无效");
  }
  const raw = input as Record<string, unknown>;
  const fieldByKey = new Map(form.fields.map((field) => [field.key, field]));
  for (const key of Object.keys(raw)) {
    if (!fieldByKey.has(key)) throw new Error(`存在未知字段：${key}`);
  }
  const out: Record<string, string> = {};
  let totalBytes = 0;

  for (const field of form.fields) {
    const supplied = raw[field.key];
    if (supplied !== undefined && supplied !== null && typeof supplied !== "string") {
      throw new Error(`字段「${field.label}」格式无效`);
    }
    const rawStr = typeof supplied === "string" ? supplied : "";
    const isTrimmedType = field.type === "text" || field.type === "email" || field.type === "url";
    const normalized = isTrimmedType ? rawStr.trim() : rawStr;
    const isEmpty = normalized.length === 0;
    const isRequired = field.required !== false;

    let finalValue: string;
    if (isEmpty && options.isUpdate && !options.addedKeys?.has(field.key)) {
      const prev = options.existing?.[field.key];
      if (typeof prev === "string" && prev.length > 0) {
        finalValue = prev;
      } else if (isRequired) {
        throw new Error(`请填写「${field.label}」`);
      } else {
        finalValue = "";
      }
    } else if (isEmpty) {
      if (isRequired) throw new Error(`请填写「${field.label}」`);
      finalValue = "";
    } else {
      if (field.type === "multiline") {
        if (normalized.includes("\0")) throw new Error(`「${field.label}」包含无效字符`);
      } else {
        if (/[\r\n\0]/.test(normalized)) throw new Error(`「${field.label}」不能包含换行或无效字符`);
      }
      if (field.type === "email" && !EMAIL_RE.test(normalized)) {
        throw new Error(`「${field.label}」不是有效的邮箱地址`);
      }
      if (field.type === "url") {
        let parsed: URL;
        try {
          parsed = new URL(normalized);
        } catch {
          throw new Error(`「${field.label}」须为有效的 http:// 或 https:// 地址`);
        }
        if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
          throw new Error(`「${field.label}」仅支持 http:// 或 https:// 地址`);
        }
      }
      finalValue = normalized;
    }

    if (finalValue.length > 0) {
      totalBytes += utf8ByteLength(finalValue);
      if (totalBytes > SECRET_MAX_VALUES_BYTES) {
        throw new Error("私密信息总长度不能超过 16 KB");
      }
      out[field.key] = finalValue;
    }
  }
  return out;
}

export function parseSecretRef(ref: string): SecretRef {
  if (typeof ref !== "string") throw new Error("密钥引用格式无效");
  const match = SECRET_REF_RE.exec(ref.trim());
  if (!match) throw new Error("密钥引用格式无效，应为 sec_xxxxxxxxxxxx.field");
  return { itemId: match[1]!, field: match[2]! };
}

export function parseExactSecretTemplate(value: string): SecretRef | null {
  const match = SECRET_EXACT_TEMPLATE_RE.exec(value);
  if (!match) return null;
  return { itemId: match[1]!, field: match[2]! };
}

/** Recursively extracts all unique secret references (both `{{secret:sec_x.field}}` and `sec_x.field`) in order. */
export function secretRefsIn(value: unknown): SecretRef[] {
  const refs: SecretRef[] = [];
  const seen = new Set<string>();
  const add = (itemId: string, field: string) => {
    const key = `${itemId}.${field}`;
    if (seen.has(key)) return;
    seen.add(key);
    refs.push({ itemId, field });
  };
  const scanString = (str: string) => {
    ANY_REF_RE.lastIndex = 0;
    let match: RegExpExecArray | null;
    while ((match = ANY_REF_RE.exec(str)) !== null) {
      const itemId = match[1] ?? match[3];
      const field = match[2] ?? match[4];
      if (itemId && field) add(itemId, field);
    }
  };
  const walk = (node: unknown, depth: number) => {
    if (depth > 32) {
      throw new Error("参数嵌套层级超过限制");
    }
    if (node == null) return;
    if (typeof node === "string") {
      scanString(node);
      return;
    }
    if (Array.isArray(node)) {
      for (const item of node) walk(item, depth + 1);
      return;
    }
    if (typeof node === "object") {
      for (const [k, child] of Object.entries(node as Record<string, unknown>)) {
        scanString(k);
        walk(child, depth + 1);
      }
    }
  };
  walk(value, 0);
  return refs;
}

/** Replaces `{{secret:sec_x.field}}` templates inside a string using a resolved material map. */
export function replaceSecretTemplates(text: string, material: ReadonlyMap<string, string>): string {
  SECRET_TEMPLATE_RE.lastIndex = 0;
  return text.replace(SECRET_TEMPLATE_RE, (_full, itemId: string, field: string) => {
    const key = `${itemId}.${field}`;
    const value = material.get(key);
    if (value === undefined) throw new Error("密钥字段不存在");
    return value;
  });
}

const B64_CHARS = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

function utf8ToBase64(input: string): string {
  const bytes = new TextEncoder().encode(input);
  let out = "";
  for (let i = 0; i < bytes.length; i += 3) {
    const a = bytes[i]!;
    const b = i + 1 < bytes.length ? bytes[i + 1]! : 0;
    const c = i + 2 < bytes.length ? bytes[i + 2]! : 0;
    const triple = (a << 16) | (b << 8) | c;
    out += B64_CHARS[(triple >> 18) & 63];
    out += B64_CHARS[(triple >> 12) & 63];
    out += i + 1 < bytes.length ? B64_CHARS[(triple >> 6) & 63] : "=";
    out += i + 2 < bytes.length ? B64_CHARS[triple & 63] : "=";
  }
  return out;
}

function escapeRegExp(literal: string): string {
  return literal.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/** Returns all encoded variants of a secret value (original, base64, base64url, encodeURIComponent, JSON-escaped), longest first. */
export function maskVariants(value: string): string[] {
  if (typeof value !== "string" || value.length < 4) return [];
  const b64 = utf8ToBase64(value);
  const b64url = b64.replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/g, "");
  let uri = value;
  try {
    uri = encodeURIComponent(value);
  } catch {
    uri = value;
  }
  const jsonEscaped = JSON.stringify(value).slice(1, -1);
  const unique = new Set<string>();
  for (const candidate of [value, b64, b64url, uri, jsonEscaped]) {
    if (candidate.length >= 4) unique.add(candidate);
  }
  return [...unique].sort((a, b) => b.length - a.length);
}

interface CompiledMasker {
  regex: RegExp | null;
  replacements: Map<string, string>;
  maxLen: number;
  /** Needles in code-unit order and their first characters, built on first stream use. */
  prefixes?: { sorted: string[]; first: Set<string> };
}

/**
 * Trusted protocol tokens that `maskDeep` keeps verbatim: object keys listed in `keys`, and string values
 * listed under their key in `values`. Only exact matches are kept; all other keys and strings are masked.
 */
export interface MaskKeep {
  keys?: ReadonlySet<string>;
  values?: ReadonlyMap<string, ReadonlySet<string>>;
}

export interface MaskOptions {
  external?: boolean;
  keep?: MaskKeep;
}

/** Nesting depth past which `maskDeep` replaces a whole subtree instead of inspecting it. */
export const MASK_MAX_DEPTH = 48;
/** What `maskDeep` puts in place of a subtree nested deeper than `MASK_MAX_DEPTH`. */
export const MASK_DEPTH_PLACEHOLDER = "[已隐藏：层级过深]";

function replacementFor(entry: MaskEntry, options?: MaskOptions): string {
  if (options?.external) return "[已隐藏]";
  return entry.replacement ?? `[密钥:${entry.label}]`;
}

function buildMasker(entries: readonly MaskEntry[], options?: MaskOptions): CompiledMasker {
  const replacements = new Map<string, string>();
  const needles: string[] = [];
  for (const entry of entries) {
    if (!entry.value || entry.value.length < 4) continue;
    const rep = replacementFor(entry, options);
    for (const variant of maskVariants(entry.value)) {
      if (!replacements.has(variant)) {
        replacements.set(variant, rep);
        needles.push(variant);
      }
    }
  }
  if (needles.length === 0) return { regex: null, replacements, maxLen: 0 };
  needles.sort((a, b) => b.length - a.length);
  const maxLen = needles[0]!.length;
  const regex = new RegExp(needles.map(escapeRegExp).join("|"), "g");
  return { regex, replacements, maxLen };
}

interface CachedMaskers {
  entries: readonly MaskEntry[];
  internal?: CompiledMasker;
  external?: CompiledMasker;
}

/**
 * Compiled matchers keyed by the entry array, so a vault vocabulary is compiled once instead of per string.
 * The snapshot of element identities detects a caller that reuses an array after changing its contents.
 */
const compiledMaskers = new WeakMap<readonly MaskEntry[], CachedMaskers>();

function compileMasker(entries: readonly MaskEntry[], options?: MaskOptions): CompiledMasker {
  let cached = compiledMaskers.get(entries);
  if (!cached || cached.entries.length !== entries.length || cached.entries.some((entry, index) => entry !== entries[index])) {
    cached = { entries: [...entries] };
    compiledMaskers.set(entries, cached);
  }
  const slot = options?.external ? "external" : "internal";
  return (cached[slot] ??= buildMasker(entries, options));
}

function prefixIndex(compiled: CompiledMasker): { sorted: string[]; first: Set<string> } {
  if (!compiled.prefixes) {
    const sorted = [...compiled.replacements.keys()].sort();
    compiled.prefixes = { sorted, first: new Set(sorted.map((needle) => needle[0]!)) };
  }
  return compiled.prefixes;
}

/** True when `tail` is a proper prefix of some needle, i.e. more text could still complete a match. */
function isLivePrefix(sorted: readonly string[], tail: string): boolean {
  let lo = 0;
  let hi = sorted.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (sorted[mid]! < tail) lo = mid + 1;
    else hi = mid;
  }
  if (lo < sorted.length && sorted[lo] === tail) lo += 1;
  return lo < sorted.length && sorted[lo]!.startsWith(tail);
}

function applyCompiled(text: string, compiled: CompiledMasker): { text: string; count: number } {
  if (!compiled.regex || !text) return { text, count: 0 };
  let count = 0;
  compiled.regex.lastIndex = 0;
  const out = text.replace(compiled.regex, (matched) => {
    count += 1;
    return compiled.replacements.get(matched) ?? "[已隐藏]";
  });
  return { text: out, count };
}

export function maskText(text: string, entries: readonly MaskEntry[], options?: MaskOptions): { text: string; count: number } {
  if (!text || entries.length === 0) return { text, count: 0 };
  return applyCompiled(text, compileMasker(entries, options));
}

/** Returns true if `text` contains any secret value or encoded variant in `entries`. */
export function hasSecretMatch(text: string, entries: readonly MaskEntry[]): boolean {
  if (!text || entries.length === 0) return false;
  const compiled = compileMasker(entries);
  if (!compiled.regex) return false;
  compiled.regex.lastIndex = 0;
  return compiled.regex.test(text);
}

/**
 * Returns true if any object key (recursively) inside `value` matches a secret variant.
 * Fails closed (returns true) when nesting exceeds the supported depth limit.
 */
export function hasSecretInObjectKeys(value: unknown, entries: readonly MaskEntry[]): boolean {
  if (entries.length === 0 || value == null || typeof value !== "object") return false;
  const compiled = compileMasker(entries);
  if (!compiled.regex) return false;
  const walk = (node: unknown, depth: number): boolean => {
    if (node == null || typeof node !== "object") return false;
    if (depth > MASK_MAX_DEPTH) return true;
    if (Array.isArray(node)) {
      for (const item of node) {
        if (walk(item, depth + 1)) return true;
      }
      return false;
    }
    for (const [k, v] of Object.entries(node as Record<string, unknown>)) {
      compiled.regex!.lastIndex = 0;
      if (compiled.regex!.test(k)) return true;
      if (walk(v, depth + 1)) return true;
    }
    return false;
  };
  return walk(value, 0);
}

/**
 * Masks every string leaf and every object key (keys are dynamic data too) of a JSON-like value without
 * mutating it. Tokens listed in `options.keep` stay verbatim. A subtree nested deeper than `MASK_MAX_DEPTH`
 * cannot be inspected and is replaced as a whole by `MASK_DEPTH_PLACEHOLDER` (counted as one masked item).
 */
export function maskDeep<T>(value: T, entries: readonly MaskEntry[], options?: MaskOptions): { value: T; count: number } {
  if (entries.length === 0) return { value, count: 0 };
  const compiled = compileMasker(entries, options);
  if (!compiled.regex) return { value, count: 0 };
  const keepKeys = options?.keep?.keys;
  const keepValues = options?.keep?.values;
  let count = 0;
  const walk = (node: unknown, depth: number): unknown => {
    if (node == null) return node;
    if (typeof node === "string") {
      const masked = applyCompiled(node, compiled);
      count += masked.count;
      return masked.text;
    }
    if (typeof node !== "object") return node;
    if (depth > MASK_MAX_DEPTH) {
      count += 1;
      return MASK_DEPTH_PLACEHOLDER;
    }
    if (Array.isArray(node)) {
      return node.map((item) => walk(item, depth + 1));
    }
    const out: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(node as Record<string, unknown>)) {
      let key = k;
      if (!keepKeys?.has(k)) {
        const masked = applyCompiled(k, compiled);
        if (masked.count > 0) {
          count += masked.count;
          key = masked.text;
          if (Object.prototype.hasOwnProperty.call(out, key)) {
            let n = 2;
            while (Object.prototype.hasOwnProperty.call(out, `${key}#${n}`)) n += 1;
            key = `${key}#${n}`;
          }
        }
      }
      const child = typeof v === "string" && keepValues?.get(k)?.has(v) ? v : walk(v, depth + 1);
      if (key === "__proto__") Object.defineProperty(out, key, { value: child, enumerable: true, writable: true, configurable: true });
      else out[key] = child;
    }
    return out;
  };
  return { value: walk(value, 0) as T, count };
}

/**
 * Streaming masker whose concatenated output equals `maskText` of the concatenated input. It holds back only
 * the tail starting where a protected variant could still be completing, so text that cannot be part of a
 * secret is released at once however long the longest protected variant is.
 */
export class StreamMasker {
  private readonly compiled: CompiledMasker;
  private buffer = "";
  count = 0;

  constructor(entries: readonly MaskEntry[], options?: MaskOptions) {
    this.compiled = compileMasker(entries, options);
  }

  push(chunk: string): string {
    if (!chunk) return "";
    const compiled = this.compiled;
    if (!compiled.regex) return chunk;
    const buffer = this.buffer + chunk;
    const { regex, replacements, maxLen } = compiled;
    const { sorted, first } = prefixIndex(compiled);
    // Earliest position at or after `from` whose remaining text is an unfinished variant.
    const liveFrom = (from: number): number => {
      for (let j = Math.max(from, buffer.length - maxLen + 1); j < buffer.length; j++) {
        if (first.has(buffer[j]!) && isLivePrefix(sorted, buffer.slice(j))) return j;
      }
      return buffer.length;
    };
    let out = "";
    let pos = 0;
    let hold = liveFrom(0);
    for (;;) {
      regex.lastIndex = pos;
      const match = regex.exec(buffer);
      // A match at or after an unfinished variant may still be superseded by a longer or earlier one.
      if (!match || match.index >= hold) break;
      out += buffer.slice(pos, match.index);
      out += replacements.get(match[0]) ?? "[已隐藏]";
      this.count += 1;
      pos = match.index + match[0].length;
      if (hold < pos) hold = liveFrom(pos);
    }
    out += buffer.slice(pos, hold);
    this.buffer = buffer.slice(hold);
    return out;
  }

  flush(): string {
    if (!this.buffer) return "";
    const remaining = this.buffer;
    this.buffer = "";
    const masked = applyCompiled(remaining, this.compiled);
    this.count += masked.count;
    return masked.text;
  }

  /** Drops any buffered tail without emitting it (used when a hard read cap is hit mid-stream). */
  discard(): void {
    this.buffer = "";
  }

  /** Detaches and returns the unemitted buffer so it can be re-fed into a newly compiled masker. */
  takeBuffer(): string {
    const remaining = this.buffer;
    this.buffer = "";
    return remaining;
  }
}

export function parseSecretCardView(value: unknown): SecretCardView | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null;
  const row = value as Record<string, unknown>;
  if (typeof row.requestId !== "string" || !row.requestId) return null;
  if (row.kind !== "fill" && row.kind !== "reveal") return null;
  if (typeof row.scene !== "string") return null;
  const status = row.status;
  if (
    status !== "pending" &&
    status !== "provided" &&
    status !== "dismissed" &&
    status !== "superseded" &&
    status !== "expired" &&
    status !== "revealed"
  ) {
    return null;
  }
  let form: SecretForm;
  try {
    form = validateSecretForm(row.form);
  } catch {
    return null;
  }
  return {
    requestId: row.requestId,
    kind: row.kind,
    ...(typeof row.itemId === "string" && row.itemId ? { itemId: row.itemId } : {}),
    scene: row.scene,
    form,
    status,
    update: row.update === true,
    expiresAt: typeof row.expiresAt === "number" && Number.isFinite(row.expiresAt) ? row.expiresAt : 0,
    ...(typeof row.decidedAt === "number" && Number.isFinite(row.decidedAt) ? { decidedAt: row.decidedAt } : {}),
    ...(typeof row.decidedDevice === "string" && row.decidedDevice ? { decidedDevice: row.decidedDevice } : {}),
  };
}
