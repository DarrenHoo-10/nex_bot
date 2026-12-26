import { randomBytes } from "node:crypto";
import {
  SECRET_FILL_TTL_MS,
  SECRET_ID_RE,
  SECRET_MAX_ITEMS,
  SECRET_MAX_PENDING_FILL_PER_CONV,
  SECRET_MAX_REVEALS_PER_HOUR,
  SECRET_PURGE_MS,
  SECRET_REVEAL_DISPLAY_MS,
  SECRET_REVEAL_TTL_MS,
  validateScene,
  validateSecretForm,
  validateSecretValues,
  type MaskEntry,
  type SecretCardView,
  type SecretEventView,
  type SecretForm,
  type SecretItemSummary,
  type SecretRef,
  type SecretRequestKind,
  type SecretRequestStatus,
} from "../../shared/secrets.ts";
import { CoreStore, id as randomId, type Row } from "./store.ts";

const BASE32_ALPHABET = "abcdefghijklmnopqrstuvwxyz234567";
const MASK_CACHE_TTL_MS = 60_000;
const WAKEUP_RETENTION_MS = 7 * 24 * 60 * 60_000;

export class VaultError extends Error {
  constructor(readonly status: number, message: string, readonly code?: string) {
    super(message);
    this.name = "VaultError";
  }
}

export type VaultAuditAction = "create" | "update" | "rename" | "reveal" | "use" | "delete" | "restore" | "purge";

export interface VaultSession {
  sessionId: string;
  deviceName?: string;
}

export interface CreateFillInput {
  requester: string;
  scene?: unknown;
  form?: unknown;
  itemId?: unknown;
  expectedVersion?: unknown;
  conversationId?: string | null;
  toolCallId?: string | null;
  cliRequestId?: string | null;
}

export interface CreateRevealInput {
  requester: string;
  itemId: unknown;
  conversationId?: string | null;
  toolCallId?: string | null;
  cliRequestId?: string | null;
}

export interface PutDirectInput {
  requester?: string;
  actor: string;
  scene?: unknown;
  form?: unknown;
  values: unknown;
  itemId?: unknown;
  expectedVersion?: unknown;
}

export interface PatchItemInput {
  expectedVersion: unknown;
  scene?: unknown;
  form?: unknown;
  values?: unknown;
}

export interface SubmitResult {
  requestId: string;
  itemId: string;
  scene: string;
  form: SecretForm;
  version: number;
  requester: string;
  conversationId: string | null;
  cliRequestId: string | null;
  update: boolean;
}

export interface DismissResult {
  requestId: string;
  kind: SecretRequestKind;
  scene: string;
  requester: string;
  conversationId: string | null;
  cliRequestId: string | null;
}

export interface RevealResult {
  itemId: string;
  scene: string;
  form: SecretForm;
  values: Record<string, string>;
  revealedAt: number;
  ttlMs: number;
}

interface EncryptedEnvelope {
  v: 1;
  item: string;
  values: Record<string, string>;
}

function generateSecretId(): string {
  const bytes = randomBytes(12);
  let out = "sec_";
  for (let i = 0; i < 12; i++) {
    out += BASE32_ALPHABET[bytes[i]! & 31];
  }
  return out;
}

function parseItemId(raw: unknown): string {
  if (typeof raw !== "string" || !SECRET_ID_RE.test(raw.trim())) {
    throw new VaultError(400, "密钥 ID 格式无效");
  }
  return raw.trim();
}

function parseVersion(raw: unknown): number {
  if (typeof raw !== "number" || !Number.isSafeInteger(raw) || raw < 1) {
    throw new VaultError(400, "密钥版本号无效");
  }
  return raw;
}

function wrapValidation<T>(fn: () => T): T {
  try {
    return fn();
  } catch (error) {
    if (error instanceof VaultError) throw error;
    throw new VaultError(400, error instanceof Error ? error.message : "参数无效");
  }
}

export class Vault {
  private maskCache: { entries: MaskEntry[]; expiresAt: number } | null = null;

  constructor(
    readonly store: CoreStore,
    readonly changed: () => void = () => {},
    readonly now: () => number = () => Date.now(),
  ) {}

  invalidateMaskCache() {
    this.maskCache = null;
  }

  private secretRef(itemId: string): string {
    return `vault:${itemId}`;
  }

  private encryptValues(itemId: string, values: Record<string, string>): string {
    const payload: EncryptedEnvelope = { v: 1, item: itemId, values };
    return this.store.encrypt(JSON.stringify(payload));
  }

  private decryptValues(itemId: string, secretRef: string): Record<string, string> {
    const row = this.store.get("SELECT ciphertext FROM secrets WHERE id=?", secretRef);
    if (!row || typeof row.ciphertext !== "string") {
      throw new VaultError(500, "密钥密文缺失");
    }
    let parsed: unknown;
    try {
      parsed = JSON.parse(this.store.decrypt(row.ciphertext));
    } catch {
      throw new VaultError(500, "密钥密文解密失败");
    }
    if (
      !parsed ||
      typeof parsed !== "object" ||
      Array.isArray(parsed) ||
      (parsed as Record<string, unknown>).v !== 1 ||
      (parsed as Record<string, unknown>).item !== itemId ||
      typeof (parsed as Record<string, unknown>).values !== "object" ||
      (parsed as Record<string, unknown>).values === null ||
      Array.isArray((parsed as Record<string, unknown>).values)
    ) {
      throw new VaultError(500, "密钥密文校验失败");
    }
    const rawValues = (parsed as Record<string, unknown>).values as Record<string, unknown>;
    const values: Record<string, string> = {};
    for (const [key, value] of Object.entries(rawValues)) {
      if (typeof value === "string") values[key] = value;
    }
    return values;
  }

  private rowToSummary(row: Row): SecretItemSummary {
    return {
      id: String(row.id),
      scene: String(row.scene),
      form: JSON.parse(String(row.form_json)) as SecretForm,
      createdBy: String(row.created_by),
      version: Number(row.version),
      createdAt: Number(row.created_at),
      updatedAt: Number(row.updated_at),
      lastUsedAt: row.last_used_at == null ? null : Number(row.last_used_at),
      deletedAt: row.deleted_at == null ? null : Number(row.deleted_at),
    };
  }

  private rowToEvent(row: Row): SecretEventView {
    return {
      id: String(row.id),
      itemId: String(row.item_id),
      actor: String(row.actor),
      action: String(row.action) as SecretEventView["action"],
      toolCallId: row.tool_call_id == null ? null : String(row.tool_call_id),
      sink: row.sink == null ? null : String(row.sink),
      channel: row.channel == null ? null : String(row.channel),
      createdAt: Number(row.created_at),
    };
  }

  private rowToCard(row: Row): SecretCardView {
    const ts = this.now();
    const rawStatus = String(row.status) as SecretRequestStatus;
    const status: SecretRequestStatus = rawStatus === "pending" && Number(row.expires_at) <= ts ? "expired" : rawStatus;
    let scene = String(row.scene ?? "");
    let form: SecretForm = row.form_json ? (JSON.parse(String(row.form_json)) as SecretForm) : { fields: [] };
    if ((!scene || form.fields.length === 0) && row.item_id) {
      const item = this.store.get("SELECT scene,form_json FROM vault_items WHERE id=?", row.item_id);
      if (item) {
        if (!scene) scene = String(item.scene);
        if (form.fields.length === 0) form = JSON.parse(String(item.form_json)) as SecretForm;
      }
    }
    const kind = String(row.kind) as SecretRequestKind;
    const hasItem = typeof row.item_id === "string" && row.item_id.length > 0;
    const update = kind === "fill" && hasItem && status !== "provided"
      ? true
      : kind === "fill" && hasItem && this.isUpdateRequest(row);
    return {
      requestId: String(row.id),
      kind,
      ...(hasItem ? { itemId: String(row.item_id) } : {}),
      scene,
      form,
      status,
      update,
      expiresAt: Number(row.expires_at),
      ...(row.decided_at != null ? { decidedAt: Number(row.decided_at) } : {}),
      ...(typeof row.decided_device === "string" && row.decided_device ? { decidedDevice: row.decided_device } : {}),
    };
  }

  private isUpdateRequest(row: Row): boolean {
    if (row.kind !== "fill" || !row.item_id) return false;
    const item = this.store.get("SELECT created_at FROM vault_items WHERE id=?", row.item_id);
    return !!item && Number(item.created_at) < Number(row.created_at);
  }

  private liveItem(itemId: string): Row | undefined {
    return this.store.get(
      "SELECT * FROM vault_items WHERE id=? AND workspace_id=? AND owner_user_id=? AND deleted_at IS NULL",
      itemId,
      this.store.workspace,
      this.store.owner,
    );
  }

  private anyItem(itemId: string): Row | undefined {
    return this.store.get(
      "SELECT * FROM vault_items WHERE id=? AND workspace_id=? AND owner_user_id=?",
      itemId,
      this.store.workspace,
      this.store.owner,
    );
  }

  private liveCount(): number {
    return Number(
      this.store.get(
        "SELECT COUNT(*) n FROM vault_items WHERE workspace_id=? AND owner_user_id=? AND deleted_at IS NULL",
        this.store.workspace,
        this.store.owner,
      )?.n ?? 0,
    );
  }

  private findDuplicateScene(scene: string, excludeId?: string): Row | undefined {
    return this.store.get(
      "SELECT id FROM vault_items WHERE workspace_id=? AND owner_user_id=? AND deleted_at IS NULL AND lower(scene)=lower(?) AND id!=?",
      this.store.workspace,
      this.store.owner,
      scene,
      excludeId ?? "",
    );
  }

  private isBotCardRow(row: { message_id?: unknown; requester?: unknown } | undefined | null): boolean {
    if (!row) return false;
    return Boolean(row.message_id || String(row.requester ?? "").startsWith("bot:"));
  }

  private bumpSecretCardHistory(ts = this.now()) {
    this.store.run("UPDATE sync_state SET privacy_epoch=privacy_epoch+1 WHERE id=1");
    this.store.run("INSERT INTO sync_events(kind,created_at) VALUES('state',?)", ts);
  }

  private expirePending(ts: number) {
    const hasBotPending = Boolean(
      this.store.get(
        "SELECT 1 FROM vault_requests WHERE status='pending' AND expires_at<=? AND (message_id IS NOT NULL OR requester LIKE 'bot:%') LIMIT 1",
        ts,
      ),
    );
    const updated = this.store.run("UPDATE vault_requests SET status='expired' WHERE status='pending' AND expires_at<=?", ts);
    if (hasBotPending && updated.changes > 0) this.bumpSecretCardHistory(ts);
  }

  audit(
    itemId: string,
    actor: string,
    action: VaultAuditAction,
    extra: { toolCallId?: string | null; sink?: string | null; channel?: string | null } = {},
  ) {
    this.store.insert("vault_events", {
      id: randomId(),
      item_id: itemId,
      actor: actor.slice(0, 200),
      action,
      tool_call_id: extra.toolCallId ?? null,
      sink: extra.sink ?? null,
      channel: extra.channel ?? null,
      created_at: this.now(),
    });
  }

  list(query?: string): SecretItemSummary[] {
    const rows = this.store.all(
      "SELECT * FROM vault_items WHERE workspace_id=? AND owner_user_id=? AND deleted_at IS NULL ORDER BY COALESCE(last_used_at, updated_at) DESC, updated_at DESC",
      this.store.workspace,
      this.store.owner,
    );
    const items = rows.map((row) => this.rowToSummary(row));
    const q = typeof query === "string" ? query.trim().toLowerCase() : "";
    if (!q) return items;
    return items.filter(
      (item) =>
        item.scene.toLowerCase().includes(q) ||
        item.form.fields.some((field) => field.key.toLowerCase().includes(q) || field.label.toLowerCase().includes(q)),
    );
  }

  listDeleted(): SecretItemSummary[] {
    return this.store
      .all(
        "SELECT * FROM vault_items WHERE workspace_id=? AND owner_user_id=? AND deleted_at IS NOT NULL ORDER BY deleted_at DESC",
        this.store.workspace,
        this.store.owner,
      )
      .map((row) => this.rowToSummary(row));
  }

  get(rawItemId: string): SecretItemSummary & { events: SecretEventView[] } {
    const itemId = parseItemId(rawItemId);
    const row = this.anyItem(itemId);
    if (!row) throw new VaultError(404, "密钥不存在");
    const events = this.store
      .all("SELECT * FROM vault_events WHERE item_id=? ORDER BY created_at DESC, rowid DESC LIMIT 20", itemId)
      .map((entry) => this.rowToEvent(entry));
    return { ...this.rowToSummary(row), events };
  }

  getRequest(requestId: string): SecretCardView | undefined {
    const row = this.store.get("SELECT * FROM vault_requests WHERE id=?", requestId);
    return row ? this.rowToCard(row) : undefined;
  }

  cardViewForMessage(messageId: string): SecretCardView | undefined {
    const row = this.store.get("SELECT * FROM vault_requests WHERE message_id=? ORDER BY created_at DESC LIMIT 1", messageId);
    return row ? this.rowToCard(row) : undefined;
  }

  cardViewForCliRequest(cliRequestId: string): SecretCardView | undefined {
    const row = this.store.get("SELECT * FROM vault_requests WHERE cli_request_id=? ORDER BY created_at DESC LIMIT 1", cliRequestId);
    return row ? this.rowToCard(row) : undefined;
  }

  attachMessage(requestId: string, messageId: string) {
    this.store.run("UPDATE vault_requests SET message_id=? WHERE id=?", messageId, requestId);
  }

  attachCliRequest(requestId: string, cliRequestId: string) {
    this.store.run("UPDATE vault_requests SET cli_request_id=? WHERE id=?", cliRequestId, requestId);
  }

  createFill(input: CreateFillInput): { requestId: string; status: "pending"; card: SecretCardView } {
    const requester = String(input.requester || "").trim();
    if (!requester) throw new VaultError(400, "缺少发起方标识");
    const ts = this.now();
    const requestId = randomId();

    const card = this.store.transaction(() => {
      this.expirePending(ts);
      let itemId: string | null = null;
      let expectedVersion: number | null = null;
      let scene: string;
      let form: SecretForm;

      if (input.itemId !== undefined && input.itemId !== null && input.itemId !== "") {
        itemId = parseItemId(input.itemId);
        const existing = this.liveItem(itemId);
        if (!existing) throw new VaultError(404, "密钥不存在或已删除");
        if (input.expectedVersion !== undefined) {
          const expected = parseVersion(input.expectedVersion);
          if (Number(existing.version) !== expected) {
            throw new VaultError(409, "密钥版本已变化，请重新查询");
          }
        }
        expectedVersion = Number(existing.version);
        scene = input.scene !== undefined && input.scene !== null ? wrapValidation(() => validateScene(input.scene)) : String(existing.scene);
        const dup = this.findDuplicateScene(scene, itemId);
        if (dup) throw new VaultError(409, `已有同名场景 ${String(dup.id)}`, "duplicate_scene");
        form = input.form !== undefined && input.form !== null
          ? wrapValidation(() => validateSecretForm(input.form))
          : (JSON.parse(String(existing.form_json)) as SecretForm);
      } else {
        if (this.liveCount() >= SECRET_MAX_ITEMS) {
          throw new VaultError(400, `密钥数量已达上限（${SECRET_MAX_ITEMS} 条）`);
        }
        scene = wrapValidation(() => validateScene(input.scene));
        form = wrapValidation(() => validateSecretForm(input.form));
        const dup = this.findDuplicateScene(scene);
        if (dup) {
          throw new VaultError(409, `已有同名场景 ${String(dup.id)}，如需更新请传 secretId`, "duplicate_scene");
        }
      }

      // Supersede older pending fill cards from the same requester for the same scene or item.
      const superseded = this.store.run(
        "UPDATE vault_requests SET status='superseded', decided_at=? WHERE kind='fill' AND status='pending' AND requester=? AND (lower(scene)=lower(?) OR (? IS NOT NULL AND item_id=?))",
        ts,
        requester,
        scene,
        itemId,
        itemId,
      );
      if (superseded.changes > 0 && requester.startsWith("bot:")) {
        this.bumpSecretCardHistory(ts);
      }

      if (input.conversationId) {
        const pendingCount = Number(
          this.store.get(
            "SELECT COUNT(*) n FROM vault_requests WHERE kind='fill' AND status='pending' AND conversation_id=? AND expires_at>?",
            input.conversationId,
            ts,
          )?.n ?? 0,
        );
        if (pendingCount >= SECRET_MAX_PENDING_FILL_PER_CONV) {
          throw new VaultError(429, `当前对话待填写的密钥卡片已达上限（${SECRET_MAX_PENDING_FILL_PER_CONV} 张）`);
        }
      } else if (requester.startsWith("cli:")) {
        const pendingCount = Number(
          this.store.get(
            "SELECT COUNT(*) n FROM vault_requests WHERE kind='fill' AND status='pending' AND requester=? AND expires_at>?",
            requester,
            ts,
          )?.n ?? 0,
        );
        if (pendingCount >= SECRET_MAX_PENDING_FILL_PER_CONV) {
          throw new VaultError(429, `当前会话待填写的密钥卡片已达上限（${SECRET_MAX_PENDING_FILL_PER_CONV} 张）`);
        }
      }

      this.store.insert("vault_requests", {
        id: requestId,
        kind: "fill",
        item_id: itemId,
        expected_version: expectedVersion,
        scene,
        form_json: JSON.stringify(form),
        requester,
        conversation_id: input.conversationId ?? null,
        message_id: null,
        cli_request_id: input.cliRequestId ?? null,
        tool_call_id: input.toolCallId ?? null,
        status: "pending",
        decided_by_session_id: null,
        decided_device: null,
        created_at: ts,
        expires_at: ts + SECRET_FILL_TTL_MS,
        decided_at: null,
      });
      return this.rowToCard(this.store.get("SELECT * FROM vault_requests WHERE id=?", requestId)!);
    });

    this.changed();
    return { requestId, status: "pending", card };
  }

  createReveal(input: CreateRevealInput): { requestId: string; status: "pending"; card: SecretCardView } {
    const requester = String(input.requester || "").trim();
    if (!requester) throw new VaultError(400, "缺少发起方标识");
    const itemId = parseItemId(input.itemId);
    const ts = this.now();
    const requestId = randomId();

    const card = this.store.transaction(() => {
      this.expirePending(ts);
      const item = this.liveItem(itemId);
      if (!item) throw new VaultError(404, "密钥不存在或已删除");

      this.store.insert("vault_requests", {
        id: requestId,
        kind: "reveal",
        item_id: itemId,
        scene: String(item.scene),
        form_json: String(item.form_json),
        requester,
        conversation_id: input.conversationId ?? null,
        message_id: null,
        cli_request_id: input.cliRequestId ?? null,
        tool_call_id: input.toolCallId ?? null,
        status: "pending",
        decided_by_session_id: null,
        decided_device: null,
        created_at: ts,
        expires_at: ts + SECRET_REVEAL_TTL_MS,
        decided_at: null,
      });
      return this.rowToCard(this.store.get("SELECT * FROM vault_requests WHERE id=?", requestId)!);
    });

    this.changed();
    return { requestId, status: "pending", card };
  }

  ticket(rawItemId: string, _session: VaultSession): { requestId: string; card: SecretCardView } {
    const created = this.createReveal({ requester: "user", itemId: rawItemId });
    return { requestId: created.requestId, card: created.card };
  }

  submit(requestId: string, rawValues: unknown, session: VaultSession): SubmitResult {
    const ts = this.now();
    let unversionedUpdate = false;
    const result = this.store.transaction((): SubmitResult | null => {
      const req = this.store.get("SELECT * FROM vault_requests WHERE id=? AND kind='fill'", requestId);
      if (!req) throw new VaultError(404, "填写卡片不存在");
      if (req.status !== "pending") throw new VaultError(409, "该填写卡片已处理或已失效");
      if (Number(req.expires_at) <= ts) {
        this.store.run("UPDATE vault_requests SET status='expired' WHERE id=? AND status='pending'", requestId);
        throw new VaultError(409, "填写卡片已过期");
      }

      const form = JSON.parse(String(req.form_json)) as SecretForm;
      const scene = String(req.scene ?? "");
      const actor = `user:${session.sessionId}`;
      const isUpdate = typeof req.item_id === "string" && req.item_id.length > 0;

      let itemId: string;
      let version: number;

      if (isUpdate) {
        // An update card without a recorded base version (created before expected_version existed) cannot prove it is current.
        if (req.expected_version == null) {
          unversionedUpdate = true;
          return null;
        }
        itemId = String(req.item_id);
        const existing = this.liveItem(itemId);
        if (!existing) throw new VaultError(404, "密钥不存在或已删除");
        const expectedVersion = Number(req.expected_version);
        if (Number(existing.version) !== expectedVersion) {
          throw new VaultError(409, "密钥版本已变化，请重新发起填写");
        }
        const existingForm = JSON.parse(String(existing.form_json)) as SecretForm;
        const existingKeys = new Set(existingForm.fields.map((field) => field.key));
        const addedKeys = new Set(form.fields.filter((field) => !existingKeys.has(field.key)).map((field) => field.key));
        const existingValues = this.decryptValues(itemId, String(existing.secret_ref));
        const merged = wrapValidation(() =>
          validateSecretValues(form, rawValues, { isUpdate: true, existing: existingValues, addedKeys }),
        );
        const ciphertext = this.encryptValues(itemId, merged);
        version = expectedVersion + 1;
        const itemUpdated = this.store.run(
          "UPDATE vault_items SET scene=?, form_json=?, version=version+1, updated_at=? WHERE id=? AND version=? AND deleted_at IS NULL",
          scene,
          JSON.stringify(form),
          ts,
          itemId,
          expectedVersion,
        );
        if (itemUpdated.changes !== 1) {
          throw new VaultError(409, "密钥版本已变化，请重新发起填写");
        }
        this.store.run("UPDATE secrets SET ciphertext=? WHERE id=?", ciphertext, existing.secret_ref);
        this.audit(itemId, actor, "update", { toolCallId: req.tool_call_id ? String(req.tool_call_id) : null, channel: "app" });
      } else {
        if (this.liveCount() >= SECRET_MAX_ITEMS) {
          throw new VaultError(400, `密钥数量已达上限（${SECRET_MAX_ITEMS} 条）`);
        }
        const dup = this.findDuplicateScene(scene);
        if (dup) throw new VaultError(409, `已有同名场景 ${String(dup.id)}，请刷新后更新`, "duplicate_scene");
        const values = wrapValidation(() => validateSecretValues(form, rawValues, { isUpdate: false }));
        itemId = generateSecretId();
        const ref = this.secretRef(itemId);
        const ciphertext = this.encryptValues(itemId, values);
        this.store.insert("secrets", { id: ref, ciphertext });
        this.store.insert("vault_items", {
          id: itemId,
          ...this.store.scope(),
          scene,
          form_json: JSON.stringify(form),
          secret_ref: ref,
          created_by: String(req.requester),
          version: 1,
          created_at: ts,
          updated_at: ts,
          last_used_at: null,
          deleted_at: null,
        });
        version = 1;
        this.audit(itemId, actor, "create", { toolCallId: req.tool_call_id ? String(req.tool_call_id) : null, channel: "app" });
      }

      const updated = this.store.run(
        "UPDATE vault_requests SET status='provided', item_id=?, decided_by_session_id=?, decided_device=?, decided_at=? WHERE id=? AND status='pending' AND expires_at>?",
        itemId,
        session.sessionId,
        session.deviceName ?? null,
        ts,
        requestId,
        ts,
      );
      if (updated.changes !== 1) throw new VaultError(409, "该填写卡片已处理或已失效");
      if (this.isBotCardRow(req)) this.bumpSecretCardHistory(ts);

      const requester = String(req.requester);
      const conversationId = req.conversation_id ? String(req.conversation_id) : null;
      if (requester.startsWith("bot:")) {
        const fieldKeys = form.fields.map((f) => f.key).join(", ");
        this.enqueueWakeupInTx(
          requestId,
          "bot",
          requester.slice(4),
          conversationId,
          `[密钥已保存] 「${scene}」${itemId} 字段：${fieldKeys}`,
          session.sessionId,
          `secret-submit:${requestId}`,
          ts,
        );
      } else if (requester.startsWith("cli:")) {
        this.enqueueWakeupInTx(
          requestId,
          "cli",
          requester.slice(4),
          null,
          `[NexBot] 密钥「${scene}」已保存（${itemId}），用 nex secret run 使用`,
          session.sessionId,
          `secret-submit:${requestId}`,
          ts,
        );
      }

      return {
        requestId,
        itemId,
        scene,
        form,
        version,
        requester,
        conversationId,
        cliRequestId: req.cli_request_id ? String(req.cli_request_id) : null,
        update: isUpdate,
      };
    });

    if (unversionedUpdate || !result) {
      const expired = this.store.run("UPDATE vault_requests SET status='expired' WHERE id=? AND status='pending'", requestId);
      if (expired.changes > 0 && this.isBotCardRow(this.store.get("SELECT message_id, requester FROM vault_requests WHERE id=?", requestId))) {
        this.bumpSecretCardHistory(ts);
      }
      this.changed();
      throw new VaultError(409, "密钥版本已变化，请重新发起填写");
    }
    this.invalidateMaskCache();
    this.changed();
    return result;
  }

  dismiss(requestId: string, session: VaultSession): DismissResult {
    const ts = this.now();
    let expiredPending = false;
    const result = this.store.transaction(() => {
      const req = this.store.get("SELECT * FROM vault_requests WHERE id=?", requestId);
      if (!req) throw new VaultError(404, "请求卡片不存在");
      const updated = this.store.run(
        "UPDATE vault_requests SET status='dismissed', decided_by_session_id=?, decided_device=?, decided_at=? WHERE id=? AND status='pending' AND expires_at>?",
        session.sessionId,
        session.deviceName ?? null,
        ts,
        requestId,
        ts,
      );
      if (updated.changes !== 1) {
        if (req.status === "pending" && Number(req.expires_at) <= ts) {
          expiredPending = true;
          return null;
        }
        throw new VaultError(409, "该卡片已处理或已失效");
      }
      if (this.isBotCardRow(req)) this.bumpSecretCardHistory(ts);
      const kind = String(req.kind) as SecretRequestKind;
      const scene = String(req.scene ?? "");
      const requester = String(req.requester);
      const conversationId = req.conversation_id ? String(req.conversation_id) : null;
      if (kind === "fill") {
        if (requester.startsWith("bot:")) {
          this.enqueueWakeupInTx(
            requestId,
            "bot",
            requester.slice(4),
            conversationId,
            `[用户取消了密钥填写] 「${scene}」`,
            session.sessionId,
            `secret-dismiss:${requestId}`,
            ts,
          );
        } else if (requester.startsWith("cli:")) {
          this.enqueueWakeupInTx(
            requestId,
            "cli",
            requester.slice(4),
            null,
            `[NexBot] 用户取消了密钥「${scene}」的填写`,
            session.sessionId,
            `secret-dismiss:${requestId}`,
            ts,
          );
        }
      }
      return {
        requestId,
        kind,
        scene,
        requester,
        conversationId,
        cliRequestId: req.cli_request_id ? String(req.cli_request_id) : null,
      };
    });
    if (expiredPending || !result) {
      const expired = this.store.run("UPDATE vault_requests SET status='expired' WHERE id=? AND status='pending' AND expires_at<=?", requestId, ts);
      if (expired.changes > 0 && this.isBotCardRow(this.store.get("SELECT message_id, requester FROM vault_requests WHERE id=?", requestId))) {
        this.bumpSecretCardHistory(ts);
      }
      this.changed();
      throw new VaultError(409, "该卡片已过期");
    }
    this.changed();
    return result;
  }

  private enqueueWakeupInTx(
    requestId: string,
    targetKind: "bot" | "cli",
    targetId: string,
    conversationId: string | null,
    content: string,
    sessionId: string,
    sourceKey: string,
    ts: number,
  ): void {
    this.store.run(
      "INSERT OR IGNORE INTO vault_wakeups(request_id,target_kind,target_id,conversation_id,content,session_id,source_key,status,attempts,next_at,created_at,delivered_at) VALUES(?,?,?,?,?,?,?,'pending',0,?,?,NULL)",
      requestId,
      targetKind,
      targetId,
      conversationId,
      content,
      sessionId,
      sourceKey,
      ts,
      ts,
    );
  }

  /** Due wakeups, earliest `next_at` first, so rows postponed for a busy session queue behind every other due row. */
  pendingWakeups(limit = 50, ts = this.now()): Row[] {
    return this.store.all(
      "SELECT * FROM vault_wakeups WHERE status='pending' AND next_at<=? ORDER BY next_at ASC, created_at ASC, request_id ASC LIMIT ?",
      ts,
      limit,
    );
  }

  /** Makes postponed assistant wakeups due again, e.g. when a task ends and a busy conversation may have become idle. */
  expediteBotWakeups(): void {
    const ts = this.now();
    this.store.run("UPDATE vault_wakeups SET next_at=? WHERE status='pending' AND target_kind='bot' AND next_at>?", ts, ts);
  }

  hasPendingWakeups(): boolean {
    return Boolean(this.store.get("SELECT 1 FROM vault_wakeups WHERE status='pending' LIMIT 1"));
  }

  markWakeupDelivered(requestId: string): void {
    this.store.run(
      "UPDATE vault_wakeups SET status='delivered', delivered_at=? WHERE request_id=? AND status='pending'",
      this.now(),
      requestId,
    );
  }

  markWakeupDead(requestId: string): void {
    this.store.run(
      "UPDATE vault_wakeups SET status='dead' WHERE request_id=? AND status='pending'",
      requestId,
    );
  }

  rescheduleWakeup(requestId: string, currentAttempts: number): void {
    const nextAttempts = currentAttempts + 1;
    const delayMs = Math.min(30_000, 1_000 * 2 ** Math.min(currentAttempts, 5));
    this.store.run(
      "UPDATE vault_wakeups SET attempts=?, next_at=? WHERE request_id=? AND status='pending'",
      nextAttempts,
      this.now() + delayMs,
      requestId,
    );
  }

  revealOnce(requestId: string, session: VaultSession): RevealResult {
    const ts = this.now();
    const result = this.store.transaction(() => {
      const recentReveals = Number(
        this.store.get(
          "SELECT COUNT(*) n FROM vault_events WHERE action='reveal' AND created_at>?",
          ts - 3_600_000,
        )?.n ?? 0,
      );
      if (recentReveals >= SECRET_MAX_REVEALS_PER_HOUR) {
        throw new VaultError(429, "查看次数已达每小时上限，请稍后再试");
      }

      const req = this.store.get("SELECT * FROM vault_requests WHERE id=? AND kind='reveal'", requestId);
      if (!req) throw new VaultError(404, "查看卡片不存在");

      const claimed = this.store.run(
        "UPDATE vault_requests SET status='revealed', decided_by_session_id=?, decided_device=?, decided_at=? WHERE id=? AND kind='reveal' AND status='pending' AND expires_at>?",
        session.sessionId,
        session.deviceName ?? null,
        ts,
        requestId,
        ts,
      );
      if (claimed.changes !== 1) {
        if (req.status === "pending" && Number(req.expires_at) <= ts) {
          this.store.run("UPDATE vault_requests SET status='expired' WHERE id=? AND status='pending'", requestId);
          throw new VaultError(409, "查看卡片已过期");
        }
        const where = typeof req.decided_device === "string" && req.decided_device ? `已在 ${req.decided_device} 查看` : "该查看卡片已使用或已失效";
        throw new VaultError(409, where);
      }

      const itemId = String(req.item_id);
      const item = this.liveItem(itemId);
      if (!item) throw new VaultError(404, "密钥不存在或已删除");
      if (this.isBotCardRow(req)) this.bumpSecretCardHistory(ts);

      const values = this.decryptValues(itemId, String(item.secret_ref));
      const form = JSON.parse(String(item.form_json)) as SecretForm;
      this.audit(itemId, `user:${session.sessionId}`, "reveal", {
        toolCallId: req.tool_call_id ? String(req.tool_call_id) : null,
        channel: "app",
      });
      return {
        itemId,
        scene: String(item.scene),
        form,
        values,
        revealedAt: ts,
        ttlMs: SECRET_REVEAL_DISPLAY_MS,
      };
    });

    this.changed();
    return result;
  }

  /** Used by `nex secret put` when the agent already holds values (via stdin) and does not need a fill card. */
  putDirect(input: PutDirectInput): SecretItemSummary {
    const ts = this.now();
    const item = this.store.transaction(() => {
      if (input.itemId !== undefined && input.itemId !== null && input.itemId !== "") {
        const itemId = parseItemId(input.itemId);
        const existing = this.liveItem(itemId);
        if (!existing) throw new VaultError(404, "密钥不存在或已删除");
        if (input.expectedVersion !== undefined) {
          const expected = parseVersion(input.expectedVersion);
          if (Number(existing.version) !== expected) throw new VaultError(409, "密钥版本已变化，请刷新后重试");
        }
        const existingForm = JSON.parse(String(existing.form_json)) as SecretForm;
        const form = input.form !== undefined && input.form !== null
          ? wrapValidation(() => validateSecretForm(input.form))
          : existingForm;
        const scene = input.scene !== undefined && input.scene !== null
          ? wrapValidation(() => validateScene(input.scene))
          : String(existing.scene);
        const dup = this.findDuplicateScene(scene, itemId);
        if (dup) throw new VaultError(409, `已有同名场景 ${String(dup.id)}`, "duplicate_scene");
        const existingKeys = new Set(existingForm.fields.map((field) => field.key));
        const addedKeys = new Set(form.fields.filter((field) => !existingKeys.has(field.key)).map((field) => field.key));
        const existingValues = this.decryptValues(itemId, String(existing.secret_ref));
        const merged = wrapValidation(() =>
          validateSecretValues(form, input.values, { isUpdate: true, existing: existingValues, addedKeys }),
        );
        this.store.run("UPDATE secrets SET ciphertext=? WHERE id=?", this.encryptValues(itemId, merged), existing.secret_ref);
        this.store.run(
          "UPDATE vault_items SET scene=?, form_json=?, version=version+1, updated_at=? WHERE id=?",
          scene,
          JSON.stringify(form),
          ts,
          itemId,
        );
        this.audit(itemId, input.actor, "update", { channel: "app" });
        return this.rowToSummary(this.liveItem(itemId)!);
      }

      if (this.liveCount() >= SECRET_MAX_ITEMS) {
        throw new VaultError(400, `密钥数量已达上限（${SECRET_MAX_ITEMS} 条）`);
      }
      const scene = wrapValidation(() => validateScene(input.scene));
      const form = wrapValidation(() => validateSecretForm(input.form));
      const dup = this.findDuplicateScene(scene);
      if (dup) throw new VaultError(409, `已有同名场景 ${String(dup.id)}，如需更新请传 --update`, "duplicate_scene");
      const values = wrapValidation(() => validateSecretValues(form, input.values, { isUpdate: false }));
      const itemId = generateSecretId();
      const ref = this.secretRef(itemId);
      this.store.insert("secrets", { id: ref, ciphertext: this.encryptValues(itemId, values) });
      this.store.insert("vault_items", {
        id: itemId,
        ...this.store.scope(),
        scene,
        form_json: JSON.stringify(form),
        secret_ref: ref,
        created_by: input.requester ?? input.actor,
        version: 1,
        created_at: ts,
        updated_at: ts,
        last_used_at: null,
        deleted_at: null,
      });
      this.audit(itemId, input.actor, "create", { channel: "app" });
      return this.rowToSummary(this.liveItem(itemId)!);
    });

    this.invalidateMaskCache();
    this.changed();
    return item;
  }

  patch(rawItemId: string, input: PatchItemInput, actor: string): SecretItemSummary {
    const itemId = parseItemId(rawItemId);
    const expectedVersion = parseVersion(input.expectedVersion);
    const ts = this.now();
    const summary = this.store.transaction(() => {
      const existing = this.liveItem(itemId);
      if (!existing) throw new VaultError(404, "密钥不存在或已删除");
      if (Number(existing.version) !== expectedVersion) throw new VaultError(409, "密钥已在其他设备修改，请刷新后重试");

      const existingForm = JSON.parse(String(existing.form_json)) as SecretForm;
      const nextScene = input.scene !== undefined ? wrapValidation(() => validateScene(input.scene)) : String(existing.scene);
      const dup = this.findDuplicateScene(nextScene, itemId);
      if (dup) throw new VaultError(409, `已有同名场景 ${String(dup.id)}`, "duplicate_scene");
      const nextForm = input.form !== undefined ? wrapValidation(() => validateSecretForm(input.form)) : existingForm;

      const existingValues = this.decryptValues(itemId, String(existing.secret_ref));
      const existingKeys = new Set(existingForm.fields.map((field) => field.key));
      const addedKeys = new Set(nextForm.fields.filter((field) => !existingKeys.has(field.key)).map((field) => field.key));
      const suppliedValues = input.values !== undefined ? input.values : {};
      const nextValues = wrapValidation(() =>
        validateSecretValues(nextForm, suppliedValues, { isUpdate: true, existing: existingValues, addedKeys }),
      );

      this.store.run("UPDATE secrets SET ciphertext=? WHERE id=?", this.encryptValues(itemId, nextValues), existing.secret_ref);
      this.store.run(
        "UPDATE vault_items SET scene=?, form_json=?, version=version+1, updated_at=? WHERE id=? AND version=?",
        nextScene,
        JSON.stringify(nextForm),
        ts,
        itemId,
        expectedVersion,
      );
      this.audit(itemId, actor, "update", { channel: "app" });
      return this.rowToSummary(this.liveItem(itemId)!);
    });

    this.invalidateMaskCache();
    this.changed();
    return summary;
  }

  rename(rawItemId: string, expectedVersionRaw: unknown, rawScene: unknown, actor: string, toolCallId?: string | null): SecretItemSummary {
    const itemId = parseItemId(rawItemId);
    const expectedVersion = parseVersion(expectedVersionRaw);
    const scene = wrapValidation(() => validateScene(rawScene));
    const ts = this.now();
    const summary = this.store.transaction(() => {
      const existing = this.liveItem(itemId);
      if (!existing) throw new VaultError(404, "密钥不存在或已删除");
      if (Number(existing.version) !== expectedVersion) throw new VaultError(409, "密钥版本已变化，请重新查询");
      const dup = this.findDuplicateScene(scene, itemId);
      if (dup) throw new VaultError(409, `已有同名场景 ${String(dup.id)}`, "duplicate_scene");
      const updated = this.store.run(
        "UPDATE vault_items SET scene=?, version=version+1, updated_at=? WHERE id=? AND version=? AND deleted_at IS NULL",
        scene,
        ts,
        itemId,
        expectedVersion,
      );
      if (updated.changes !== 1) throw new VaultError(409, "密钥版本已变化，请重新查询");
      this.audit(itemId, actor, "rename", { toolCallId: toolCallId ?? null, channel: "app" });
      return this.rowToSummary(this.liveItem(itemId)!);
    });
    this.invalidateMaskCache();
    this.changed();
    return summary;
  }

  softDelete(rawItemId: string, expectedVersionRaw: unknown, actor: string, toolCallId?: string | null): SecretItemSummary {
    const itemId = parseItemId(rawItemId);
    const expectedVersion = expectedVersionRaw === undefined ? undefined : parseVersion(expectedVersionRaw);
    const ts = this.now();
    const summary = this.store.transaction(() => {
      const existing = this.liveItem(itemId);
      if (!existing) throw new VaultError(404, "密钥不存在或已删除");
      if (expectedVersion !== undefined && Number(existing.version) !== expectedVersion) {
        throw new VaultError(409, "密钥版本已变化，请重新查询");
      }
      const version = Number(existing.version);
      const updated = this.store.run(
        "UPDATE vault_items SET deleted_at=?, version=version+1, updated_at=? WHERE id=? AND version=? AND deleted_at IS NULL",
        ts,
        ts,
        itemId,
        version,
      );
      if (updated.changes !== 1) throw new VaultError(409, "密钥版本已变化，请重新查询");
      const hasBotPending = Boolean(
        this.store.get(
          "SELECT 1 FROM vault_requests WHERE item_id=? AND status='pending' AND (message_id IS NOT NULL OR requester LIKE 'bot:%') LIMIT 1",
          itemId,
        ),
      );
      const expiredReqs = this.store.run("UPDATE vault_requests SET status='expired' WHERE item_id=? AND status='pending'", itemId);
      if (hasBotPending && expiredReqs.changes > 0) this.bumpSecretCardHistory(ts);
      this.audit(itemId, actor, "delete", { toolCallId: toolCallId ?? null, channel: "app" });
      return this.rowToSummary(this.anyItem(itemId)!);
    });
    this.invalidateMaskCache();
    this.changed();
    return summary;
  }

  restore(rawItemId: string, expectedVersionRaw: unknown, actor: string): SecretItemSummary {
    const itemId = parseItemId(rawItemId);
    const expectedVersion = parseVersion(expectedVersionRaw);
    const ts = this.now();
    const summary = this.store.transaction(() => {
      const existing = this.anyItem(itemId);
      if (!existing) throw new VaultError(404, "密钥不存在");
      if (existing.deleted_at === null) throw new VaultError(409, "该密钥未删除");
      if (Number(existing.version) !== expectedVersion) {
        throw new VaultError(409, "密钥版本已变化，请刷新后重试");
      }
      if (this.liveCount() >= SECRET_MAX_ITEMS) {
        throw new VaultError(400, `密钥数量已达上限（${SECRET_MAX_ITEMS} 条）`);
      }
      const dup = this.findDuplicateScene(String(existing.scene), itemId);
      if (dup) throw new VaultError(409, `已有同名场景 ${String(dup.id)}，请先修改现有场景名`, "duplicate_scene");
      const updated = this.store.run(
        "UPDATE vault_items SET deleted_at=NULL, version=version+1, updated_at=? WHERE id=? AND version=? AND deleted_at IS NOT NULL",
        ts,
        itemId,
        expectedVersion,
      );
      if (updated.changes !== 1) {
        throw new VaultError(409, "密钥版本已变化，请刷新后重试");
      }
      this.audit(itemId, actor, "restore", { channel: "app" });
      return this.rowToSummary(this.liveItem(itemId)!);
    });
    this.invalidateMaskCache();
    this.changed();
    return summary;
  }

  purge(currentTime = this.now()): { expiredRequests: number; purgedItems: number } {
    const cutoff = currentTime - SECRET_PURGE_MS;
    const outcome = this.store.transaction(() => {
      const hasBotPending = Boolean(
        this.store.get(
          "SELECT 1 FROM vault_requests WHERE status='pending' AND expires_at<=? AND (message_id IS NOT NULL OR requester LIKE 'bot:%') LIMIT 1",
          currentTime,
        ),
      );
      const expired = this.store.run(
        "UPDATE vault_requests SET status='expired' WHERE status='pending' AND expires_at<=?",
        currentTime,
      ).changes;
      if (hasBotPending && expired > 0) this.bumpSecretCardHistory(currentTime);
      const stale = this.store.all(
        "SELECT id, secret_ref FROM vault_items WHERE workspace_id=? AND owner_user_id=? AND deleted_at IS NOT NULL AND deleted_at<=?",
        this.store.workspace,
        this.store.owner,
        cutoff,
      );
      // Finished wakeups carry scene names and session ids; keep them only briefly. Pending ones still need delivery.
      this.store.run(
        "DELETE FROM vault_wakeups WHERE status IN ('delivered','dead') AND COALESCE(delivered_at, created_at)<=?",
        currentTime - WAKEUP_RETENTION_MS,
      );
      for (const row of stale) {
        const itemId = String(row.id);
        this.store.run("DELETE FROM vault_wakeups WHERE request_id IN (SELECT id FROM vault_requests WHERE item_id=?)", itemId);
        this.store.run("DELETE FROM vault_requests WHERE item_id=?", itemId);
        this.store.run("DELETE FROM vault_items WHERE id=?", itemId);
        this.store.run("DELETE FROM secrets WHERE id=?", row.secret_ref);
        this.audit(itemId, "system", "purge", { channel: "app" });
      }
      return { expiredRequests: Number(expired), purgedItems: stale.length };
    });
    if (outcome.purgedItems > 0) this.invalidateMaskCache();
    if (outcome.expiredRequests > 0 || outcome.purgedItems > 0) this.changed();
    return outcome;
  }

  /** Checks that every referenced item exists, is not deleted, and declares the requested field (without decrypting). */
  validateRefs(refs: readonly SecretRef[]): void {
    const checkedItems = new Map<string, SecretForm>();
    for (const ref of refs) {
      let form = checkedItems.get(ref.itemId);
      if (!form) {
        const row = this.anyItem(ref.itemId);
        if (!row) throw new VaultError(404, "密钥不存在");
        if (row.deleted_at !== null) throw new VaultError(400, "密钥已删除");
        form = JSON.parse(String(row.form_json)) as SecretForm;
        checkedItems.set(ref.itemId, form);
      }
      if (!form.fields.some((field) => field.key === ref.field)) {
        throw new VaultError(400, "密钥字段不存在");
      }
    }
  }

  /** Returns the origin(s) of any `url`-typed field(s) stored on an item, for web.fetch domain binding. */
  itemUrlOrigins(rawItemId: string): { scene: string; origins: string[] } | null {
    const itemId = parseItemId(rawItemId);
    const row = this.liveItem(itemId);
    if (!row) return null;
    const form = JSON.parse(String(row.form_json)) as SecretForm;
    const urlFields = form.fields.filter((field) => field.type === "url");
    if (urlFields.length === 0) return { scene: String(row.scene), origins: [] };
    const values = this.decryptValues(itemId, String(row.secret_ref));
    const origins: string[] = [];
    for (const field of urlFields) {
      const value = values[field.key];
      if (!value) continue;
      try {
        origins.push(new URL(value).origin);
      } catch {
        /* ignore malformed stored url */
      }
    }
    return { scene: String(row.scene), origins: [...new Set(origins)] };
  }

  /** Metadata-only display helper for approvals and tool steps (never decrypts values). */
  describeRef(itemId: string, fieldKey: string): { scene: string; fieldLabel: string } | null {
    if (!SECRET_ID_RE.test(itemId)) return null;
    const row = this.anyItem(itemId);
    if (!row) return null;
    const form = JSON.parse(String(row.form_json)) as SecretForm;
    const field = form.fields.find((entry) => entry.key === fieldKey);
    return { scene: String(row.scene), fieldLabel: field?.label ?? fieldKey };
  }

  /** Read-only mask entries for refs (used for post-execution redaction without writing duplicate audit events). */
  maskEntriesForRefs(refs: readonly SecretRef[]): MaskEntry[] {
    const mask: MaskEntry[] = [];
    const seen = new Set<string>();
    const loaded = new Map<string, { scene: string; form: SecretForm; values: Record<string, string> }>();
    for (const ref of refs) {
      let item = loaded.get(ref.itemId);
      if (!item) {
        const row = this.anyItem(ref.itemId);
        if (!row) continue;
        try {
          const form = JSON.parse(String(row.form_json)) as SecretForm;
          const values = this.decryptValues(ref.itemId, String(row.secret_ref));
          item = { scene: String(row.scene), form, values };
          loaded.set(ref.itemId, item);
        } catch {
          continue;
        }
      }
      const fieldDef = item.form.fields.find((field) => field.key === ref.field);
      const value = item.values[ref.field];
      if (!fieldDef || typeof value !== "string" || value.length < 4) continue;
      const key = `${ref.itemId}.${ref.field}`;
      if (seen.has(key)) continue;
      seen.add(key);
      mask.push({ value, label: `${item.scene}·${fieldDef.label}` });
    }
    return mask;
  }

  /**
   * Resolves secret references into in-memory plaintext right before execution, records `use` audit events,
   * and returns the corresponding mask entries for output redaction.
   */
  resolve(
    refs: readonly SecretRef[],
    actor: string,
    sink: "exec" | "fetch" | "type" | "cli-run",
    channel: "app" | "feishu" | "wecom",
    toolCallId?: string | null,
    options?: { skipEmpty?: boolean },
  ): { material: Map<string, string>; mask: MaskEntry[]; scenes: string[] } {
    const material = new Map<string, string>();
    const mask: MaskEntry[] = [];
    const seenMask = new Set<string>();
    const loaded = new Map<string, { scene: string; form: SecretForm; values: Record<string, string> }>();

    for (const ref of refs) {
      let item = loaded.get(ref.itemId);
      if (!item) {
        const row = this.anyItem(ref.itemId);
        if (!row) throw new VaultError(404, "密钥不存在");
        if (row.deleted_at !== null) throw new VaultError(400, "密钥已删除");
        const form = JSON.parse(String(row.form_json)) as SecretForm;
        const values = this.decryptValues(ref.itemId, String(row.secret_ref));
        item = { scene: String(row.scene), form, values };
        loaded.set(ref.itemId, item);
      }
      const fieldDef = item.form.fields.find((field) => field.key === ref.field);
      if (!fieldDef) throw new VaultError(400, `密钥字段「${ref.field}」不存在`);
      const value = item.values[ref.field];
      if (typeof value !== "string" || value.length === 0) {
        if (options?.skipEmpty) continue;
        throw new VaultError(400, `密钥字段「${ref.field}」为空或不存在`);
      }
      const key = `${ref.itemId}.${ref.field}`;
      material.set(key, value);
      const label = `${item.scene}·${fieldDef.label}`;
      if (!seenMask.has(`${key}\0${label}`)) {
        seenMask.add(`${key}\0${label}`);
        mask.push({ value, label });
      }
    }

    const ts = this.now();
    const itemIds = [...loaded.keys()];
    if (itemIds.length > 0) {
      this.store.transaction(() => {
        for (const itemId of itemIds) {
          this.store.run("UPDATE vault_items SET last_used_at=? WHERE id=?", ts, itemId);
          this.audit(itemId, actor, "use", { toolCallId: toolCallId ?? null, sink, channel });
        }
      });
      this.changed();
    }

    return { material, mask, scenes: [...loaded.values()].map((item) => item.scene) };
  }

  /** All live secret values for outbound external-channel redaction, cached in memory for up to 60 seconds. */
  allMaskEntries(): MaskEntry[] {
    const ts = this.now();
    if (this.maskCache && this.maskCache.expiresAt > ts) {
      return this.maskCache.entries;
    }
    const rows = this.store.all(
      "SELECT id, scene, form_json, secret_ref FROM vault_items WHERE workspace_id=? AND owner_user_id=? AND deleted_at IS NULL",
      this.store.workspace,
      this.store.owner,
    );
    const entries: MaskEntry[] = [];
    for (const row of rows) {
      const itemId = String(row.id);
      const scene = String(row.scene);
      const form = JSON.parse(String(row.form_json)) as SecretForm;
      let values: Record<string, string>;
      try {
        values = this.decryptValues(itemId, String(row.secret_ref));
      } catch {
        continue;
      }
      for (const field of form.fields) {
        const value = values[field.key];
        if (typeof value === "string" && value.length >= 4) {
          entries.push({ value, label: `${scene}·${field.label}`, replacement: "[已隐藏]" });
        }
      }
    }
    this.maskCache = { entries, expiresAt: ts + MASK_CACHE_TTL_MS };
    return entries;
  }
}
