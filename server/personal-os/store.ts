import { createCipheriv, createDecipheriv, createHash, randomBytes, randomUUID } from "node:crypto";
import { mkdirSync, readFileSync, realpathSync, writeFileSync, existsSync } from "node:fs";
import path from "node:path";
import { DatabaseSync, type SQLInputValue } from "node:sqlite";
import { callRetentionSchema } from "./call-retention.ts";
import { basicActions, isSkillMutation } from "./policy.ts";
import { isLegacyDefaultTools } from "./policy-defaults.ts";
import type { AttachmentObjects } from './attachment-objects.ts';
import { connectorSchema } from "./connector-schema.ts";
import { feishuSchema } from "./feishu/feishu-schema.ts";
import { appearanceSchema, migratePlushAvatars } from "./appearance-schema.ts";
import { CUSTOM_AVATAR_ID_PATTERN, CUSTOM_AVATAR_MAX_BYTES, customAvatarMime, customAvatarUrl, defaultUserAppearance, parseAppearance, parseUserAppearance, storedUserAppearance, type UserAvatarPreference } from "../../shared/personal-appearance.ts";
import { defaultNicknameFromIdentity, looksLikeEmail, NICKNAME_MONTHLY_LIMIT, NICKNAME_WINDOW_MS, nicknameLimitErrorMessage, parseNicknameInput, sanitizeSuggestedNickname, type UserNicknameQuota, type UserProfile } from "../../shared/user-profile.ts";
import { imageDimensions } from "../../shared/provider-icon.ts";
import { continuitySchema } from "./continuity-schema.ts";
import { episodeSchema } from "./episodes-schema.ts";
import { trigramSchema, vectorSchema } from "./retrieval-schema.ts";
import { recallSchema } from "./recall-schema.ts";
import { LEGACY_NOTE_PREFIX, noteItemsSchema } from "./note-items.ts";
import { handoverSchema, maintenanceRunsV136Schema } from "./handover.ts";
import { routineRetrySchema, routineSchema } from "./routine-schema.ts";
import { adapterActivitySql, dropAdapterSchema, memoryAlertSchema, memoryClassSchema, memoryCleanupSchema, memoryFallbackSchema, nexagentMemorySchema, rebuildMemories, topicSchema } from "./topic-schema.ts";
import { memoryLibrarySchema } from "./memory-library-schema.ts";
import { applyUnifiedMemorySchema, memoryVectorsV96Sql, unifiedMemorySchemaSql } from "./unified-memory-schema.ts";
import { applyTreeSchema, treeMigrationSql } from "./topic-tree-schema.ts";
import { accessMigrationSql, applyAccessSchema, applyResidentSchema, residentMigrationSql } from "./topic-access-schema.ts";
import { clipTokens, tokens } from "./token-estimate.ts";
import { ModelCalibration } from "./calibration.ts";
import { ModelLimits, modelLimitScope, parseModelLimit, validateModelLimits, type ModelCatalogConfig, type ModelLimitOverrides } from "./model-limits.ts";

import { todoAttachmentsSchema, todoInboxSchema, todoSchema } from "./todo-schema.ts";
import { cliAccountApiSchema, cliAccountsAndSegmentsSchema, cliConversationSchema, cliDispatchDefaultsSchema, cliItemsSeqSchema, cliNextStepSchema, cliNextStepUsageSchema, cliSummaryFailureKindsSchema, cliSummaryRetrySchema, cliSummarySchema, cliSpanSchema, cliTeamCallReceiptsSchema, cliTurnSchema, cliAgentNotesSchema, cliAgentRequestSchema, cliAgentSchema, cliAgentSessionsRebuild, cliAgentTeamSchema, cliAgentWorkbenchSchema, cliAgentWorkbenchWorkerRebuild, cliWorktreeAliasesSchema } from "./cli-agents/schema.ts";
import { jobArchiveSchema, jobSchema, jobSplitSchema } from "./job-schema.ts";
import { dispatchShotsSchema } from "./cli-agents/dispatch-shots.ts";
import { botLinkSchema, dispatchChecksSchema } from "./cli-agents/bot-link-schema.ts";
import { cliAttentionSchema } from "./cli-agents/attention-schema.ts";
import { connectionSchema, modelNameSchema } from "./connection-schema.ts";
import { vaultSchema, vaultSchemaV2 } from "./vault-schema.ts";
import { reasoningLevels, parseReasoningChoice, parseReasoningLevels, resolveReasoning, type ReasoningChoice } from "./reasoning.ts";
import { groupDispatchSchema, groupLeadSchema, groupSchema } from "./group-schema.ts";
import { isPrivateHostname } from "./net-guard.ts";
import { externalBotDotPlatformMigration, externalBotSchema, externalBotSignalMigration } from "./external-bot-schema.ts";
import { matterProjectSchema, matterSchema } from "./matter-schema.ts";
import { memorySharesSchema } from "./memory-shares-schema.ts";
import { documentChunksSchema } from "./document-chunks-schema.ts";
import { applyDocumentAccessMigration, documentAccessMigrationSql } from "./document-access.ts";

const NICKNAME_ONBOARDING_PREF = "user.nickname.onboarding";

export type Row = Record<string, string | number | null>;
export class NicknameRateLimitError extends Error {
  readonly status = 429;
  readonly code = "nickname_rate_limited";
  constructor(readonly quota: UserNicknameQuota) {
    super(nicknameLimitErrorMessage(quota));
  }
}
export interface TaskModelSelection {
  connectionId: string;
  provider: string;
  endpoint: string;
  model: string;
  reasoning: ReasoningChoice;
  /** Only explicit per-input overrides propagate to another Bot or a new retry. */
  botDefault?: true;
}
export type ModelStatusReason = "no_provider" | "no_key" | "no_model";
export interface ModelStatus {
  ready: boolean;
  reason?: ModelStatusReason;
  provider?: string;
}
export const id = () => randomUUID();

/** Strictly 2-valued (0/1, never NULL) SQL predicate identifying an external group topic row. */
export function externalGroupTopicSql(alias = "p"): string {
  return `(${alias}.audience='public' OR (CASE WHEN json_valid(${alias}.source_context) THEN COALESCE(json_extract(${alias}.source_context,'$.chatType'),'')='group' ELSE 0 END))`;
}

/** Strictly 2-valued SQL EXISTS predicate matching direct external group topics and any child conversations inherited from them. */
export function isExternalGroupConversationSql(convExpr: string, alias = "p"): string {
  return `EXISTS (SELECT 1 FROM agent_topics ${alias} WHERE (${alias}.conversation_id=${convExpr} OR ${alias}.conversation_id IN (SELECT ch.root_conversation_id FROM agent_topic_children ch WHERE ch.conversation_id=${convExpr})) AND ${externalGroupTopicSql(alias)})`;
}
export const hash = (value: string) => createHash("sha256").update(value).digest("hex");
export const now = () => Date.now();
/** A provider's base URL: HTTPS, or HTTP on this machine for local models; no credentials, query or fragment. */
export function connectionEndpoint(value: unknown, options?: { allowPrivate?: boolean }) {
  const allowPrivate = options?.allowPrivate !== false;
  const endpoint = new URL(text(value, 2048));
  if (!allowPrivate) {
    if (endpoint.username || endpoint.password || endpoint.search || endpoint.hash || endpoint.protocol !== "https:") throw new Error("API 地址须为公网 HTTPS 地址");
    if (isPrivateHostname(endpoint.hostname)) throw new Error("不允许访问本机或私有网络地址");
    return endpoint.toString().replace(/\/+$/, "");
  }
  if (endpoint.username || endpoint.password || endpoint.search || endpoint.hash || (endpoint.protocol !== "https:" && !(endpoint.protocol === "http:" && ["127.0.0.1", "localhost", "[::1]"].includes(endpoint.hostname)))) throw new Error("API 地址须为 HTTPS；本地模型可使用 HTTP localhost");
  return endpoint.toString().replace(/\/+$/, "");
}
export function connectionProvider(value: unknown) {
  const provider = text(value, 30);
  if (!["openai", "anthropic"].includes(provider)) throw new Error("不支持的协议");
  return provider;
}
export function text(value: unknown, max = 32_000): string {
  if (typeof value !== "string" || !value.trim() || value.length > max) throw new Error("请输入有效内容（长度超出限制或为空）");
  return value.trim();
}
export function optionalText(value: unknown, max = 32_000): string {
  if (value === undefined || value === null) return "";
  if (typeof value !== "string" || value.length > max) throw new Error("请输入有效内容（长度超出限制或类型不正确）");
  return value.trim();
}
export function canonical(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(canonical).join(",")}]`;
  if (value && typeof value === "object") return `{${Object.entries(value).sort(([a], [b]) => a.localeCompare(b)).map(([k, v]) => `${JSON.stringify(k)}:${canonical(v)}`).join(",")}}`;
  return JSON.stringify(value);
}

// Business facts use the frozen Core schema. These additive tables hold the
// renderer transcript, adapter projection, content and durable local A2A inbox.
const extension = `
CREATE TABLE secrets(id TEXT PRIMARY KEY, ciphertext TEXT NOT NULL) STRICT;
CREATE TABLE transcript(id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL REFERENCES conversations(id),
 task_id TEXT REFERENCES tasks(id), role TEXT NOT NULL CHECK(role IN ('user','assistant','system','tool')),
 content TEXT NOT NULL, source_key TEXT NOT NULL UNIQUE, created_at INTEGER NOT NULL) STRICT;
CREATE INDEX transcript_order ON transcript(conversation_id,created_at);
CREATE TABLE memory_content(document_id TEXT PRIMARY KEY REFERENCES memory_documents(id), content TEXT NOT NULL) STRICT;
CREATE VIRTUAL TABLE memory_search USING fts5(document_id UNINDEXED,title,content,tokenize='unicode61');
CREATE TABLE a2a_messages(id TEXT PRIMARY KEY, call_id TEXT NOT NULL UNIQUE REFERENCES tool_calls(id),
 parent_task_id TEXT NOT NULL REFERENCES tasks(id), sender_bot_id TEXT NOT NULL REFERENCES bots(id),
 receiver_bot_id TEXT NOT NULL REFERENCES bots(id), child_conversation_id TEXT NOT NULL UNIQUE REFERENCES conversations(id),
 child_task_id TEXT NOT NULL UNIQUE REFERENCES tasks(id), root_task_id TEXT NOT NULL REFERENCES tasks(id),
 depth INTEGER NOT NULL CHECK(depth BETWEEN 1 AND 3), status TEXT NOT NULL CHECK(status IN ('queued','running','succeeded','failed','cancelled')),
 payload TEXT NOT NULL, result TEXT, created_at INTEGER NOT NULL, finished_at INTEGER) STRICT;
`;

export class CoreStore {
  attachmentObjects?: AttachmentObjects;
  /** False only for non-admin hosted tenant workspaces (never inherits server-level paid decision keys). */
  isAdmin = true;
  /** True when the user center marks this account as an internal user (lifts private-network restrictions only). */
  isInternal = false;
  /** True only for non-admin production hosted tenant workspaces (blocks outbound private/loopback endpoints). */
  restrictPrivateNetwork = false;
  /** Exact public DNS hostnames exempted from private-IP DNS rejection for model endpoints only. */
  allowedPrivateModelHosts: string[] = [];
  readonly attachmentJobs = new Map<string, Promise<void>>();
  readonly taskRecallListeners = new Set<(taskIds: readonly string[], refs: ReadonlySet<string>) => void>();
  private commitActions?: (() => void)[];
  readonly db: DatabaseSync;
  readonly dir: string;
  readonly owner = "local-owner";
  readonly workspace = "personal";
  readonly session = "desktop-owner";
  readonly modelLimits: ModelLimits;
  readonly calibration = new ModelCalibration(this);
  constructor(dir: string, readonly key: Buffer, token: string | null, catalog?: ModelCatalogConfig) {
    if (key.length !== 32) throw new Error("Invalid credential vault key");
    mkdirSync(dir, { recursive: true, mode: 0o700 });
    this.dir = realpathSync(dir);
    this.modelLimits = new ModelLimits(this.dir, catalog);
    const legacy = process.env.OMB_DATA_DIR;
    if (legacy && existsSync(legacy) && realpathSync(legacy).toLowerCase() === this.dir.toLowerCase()) throw new Error("Personal OS data must be separate from legacy data");
    const marker = path.join(this.dir, "backend.json");
    if (existsSync(marker) && JSON.parse(readFileSync(marker, "utf8")).backend !== "personal-os") throw new Error("Incompatible data directory");
    writeFileSync(marker, JSON.stringify({ backend: "personal-os", format: 1 }), { mode: 0o600 });
    this.db = new DatabaseSync(path.join(this.dir, "core.db"));
    this.db.exec("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA busy_timeout=5000; PRAGMA cache_size=-32000;");
    this.db.exec("CREATE TABLE IF NOT EXISTS model_limit_overrides (provider TEXT NOT NULL, endpoint TEXT NOT NULL, model TEXT NOT NULL, context_window INTEGER, max_output_tokens INTEGER, PRIMARY KEY(provider,endpoint,model))");
    const sql = readFileSync(new URL("./schema.sql", import.meta.url), "utf8");
    if (!this.get("SELECT name FROM sqlite_master WHERE name='schema_migrations'")) this.db.exec(sql);
    this.db.exec("CREATE TABLE IF NOT EXISTS agent_model_settings (bot_id TEXT NOT NULL REFERENCES bots(id),provider TEXT NOT NULL,endpoint TEXT NOT NULL,model TEXT NOT NULL,version INTEGER NOT NULL DEFAULT 1,PRIMARY KEY(bot_id,provider,endpoint)) STRICT");
    if (!this.get("SELECT version FROM schema_migrations WHERE version=1")) {
      this.transaction(() => {
        this.db.exec(extension);
        this.insert("schema_migrations", { version: 1, checksum: hash(sql + extension), applied_at: now() });
        this.insert("users", { id: this.owner, display_name: "Owner", status: "active", created_at: now() });
        this.insert("workspaces", { id: this.workspace, core_id: id(), owner_user_id: this.owner, name: "Personal", status: "active", created_at: now() });
        this.insert("memberships", { workspace_id: this.workspace, user_id: this.owner, status: "active", created_at: now() });
      });
    }
    if (token !== null) this.run("INSERT INTO user_sessions(id,workspace_id,user_id,token_hash,protocol,revocation_mode,created_at,expires_at) VALUES(?,?,?,?, 'local','local',?,?) ON CONFLICT(id) DO UPDATE SET token_hash=excluded.token_hash,expires_at=excluded.expires_at", this.session, this.workspace, this.owner, hash(token), now(), now() + 365 * 86_400_000);
    if (!this.get("SELECT version FROM schema_migrations WHERE version=2")) {
      const agentSql = readFileSync(new URL("./agent-schema.sql", import.meta.url), "utf8");
      this.transaction(() => {
        this.db.exec(agentSql);
        this.insert("schema_migrations", { version: 2, checksum: hash(agentSql), applied_at: now() });
      });
    }
    if (!this.get("SELECT version FROM schema_migrations WHERE version=3")) {
      const memorySql = readFileSync(new URL("./memory-schema.sql", import.meta.url), "utf8");
      this.transaction(() => {
        this.db.exec(memorySql);
        this.run("INSERT INTO memory_document_versions(document_id,version,content,title,content_hash) SELECT d.id,d.version,c.content,d.title,d.content_hash FROM memory_documents d JOIN memory_content c ON c.document_id=d.id");
        this.run("INSERT INTO bot_public_profiles(bot_id,workspace_id,owner_user_id) SELECT id,workspace_id,owner_user_id FROM bots");
        this.insert("schema_migrations", { version: 3, checksum: hash(memorySql), applied_at: now() });
      });
    }
    if (!this.get("SELECT version FROM schema_migrations WHERE version=4")) {
      const lifecycle = readFileSync(new URL("./memory-lifecycle-schema.sql", import.meta.url), "utf8");
      this.transaction(() => {
        this.db.exec(lifecycle);
        // A reviewed privacy purge may redact payloads while retaining stable
        // identities and original hashes. Ordinary writes remain immutable.
        for (const name of ["tool_call_input_immutable", "conversation_input_immutable", "audit_no_update", "reconciliation_no_update"]) {
          const trigger = this.get("SELECT sql FROM sqlite_master WHERE type='trigger' AND name=?", name);
          if (!trigger) continue;
          this.db.exec(`DROP TRIGGER ${name}`);
          this.db.exec(String(trigger.sql).replace(/SELECT RAISE\((ABORT, '[^']*')\);/g, "SELECT CASE WHEN (SELECT active FROM memory_privacy_maintenance WHERE id=1)=0 THEN RAISE($1) END;"));
        }
        this.insert("schema_migrations", { version: 4, checksum: hash(lifecycle), applied_at: now() });
      });
    }
    // Preserve the policy sets and checksums used by historical migrations (tools added later stay out of them).
    const preDeleteActions = basicActions.filter(action => action !== "routine.delete" && action !== "user.avatar" && action !== "cli.review" && action !== "cli.approve" && !action.startsWith("plan.") && !action.startsWith("ask.") && !action.startsWith("group.") && !isSkillMutation(action));
    if (!this.get("SELECT version FROM schema_migrations WHERE version=5")) {
      const clientSql = readFileSync(new URL("./client-schema.sql", import.meta.url), "utf8");
      this.transaction(() => {
        this.db.exec(clientSql);
        // Body-free durable change markers; SQL triggers also cover mutations
        // committed by recovery/privacy paths which do not call the renderer.
        for (const table of ["bots", "bot_policies", "bot_public_profiles", "agent_messages", "agent_inboxes", "tasks", "approvals", "agent_routines", "routine_occurrences", "memory_documents", "memory_content", "memory_forget_rules", "client_sessions", "user_sessions", "devices", "device_local_grants"]) {
          if (!this.get("SELECT name FROM sqlite_master WHERE type='table' AND name=?", table)) continue;
          for (const operation of ["INSERT", "UPDATE", "DELETE"]) this.db.exec(`CREATE TRIGGER sync_${table}_${operation} AFTER ${operation} ON ${table} BEGIN INSERT INTO sync_events(kind,created_at) VALUES('state',CAST(unixepoch('subsec')*1000 AS INTEGER)); END;`);
        }
        for (const [table, condition] of [["agent_messages", "OLD.content IS NOT NEW.content"], ["memory_content", "OLD.content IS NOT NEW.content"]]) {
          this.db.exec(`CREATE TRIGGER privacy_${table}_update AFTER UPDATE ON ${table} WHEN ${condition} BEGIN UPDATE sync_state SET privacy_epoch=privacy_epoch+1 WHERE id=1; END; CREATE TRIGGER privacy_${table}_delete AFTER DELETE ON ${table} BEGIN UPDATE sync_state SET privacy_epoch=privacy_epoch+1 WHERE id=1; END;`);
        }
        this.db.exec("CREATE TRIGGER privacy_memory_status AFTER UPDATE OF status ON memory_documents WHEN OLD.status IS NOT NEW.status BEGIN UPDATE sync_state SET privacy_epoch=privacy_epoch+1 WHERE id=1; END;");
        // Upgrade only the two former standard policies. Deliberately restricted
        // custom policies retain their exact grants.
        const previous = ["memory.search", "memory.reflect", "memory.read", "memory.write", "memory.delete", "memory.forget", "agent.directory", "agent.delegate"];
        for (const policy of this.all("SELECT * FROM bot_policies")) {
          const tools = (JSON.parse(String(policy.policy_json)) as { tools?: string[] }).tools ?? [];
          const normalized = [...new Set(tools)].sort().join(",");
          if ([previous, [...previous, "device.list", "device.read", "device.exec"]].some((p) => [...p].sort().join(",") === normalized)) this.run("UPDATE bot_policies SET policy_json=?,version=version+1 WHERE bot_id=?", JSON.stringify({ ...JSON.parse(String(policy.policy_json)), tools: [...tools, ...preDeleteActions.filter((a) => a.startsWith("routine."))] }), policy.bot_id);
        }
        this.insert("schema_migrations", { version: 5, checksum: hash(clientSql), applied_at: now() });
      });
    }
    if (!this.get("SELECT version FROM schema_migrations WHERE version=6")) {
      const legacyTools = ["memory.search", "memory.read", "memory.write", "agent.delegate", "device.read", "device.list", "device.exec"].sort();
      this.transaction(() => {
        // The original desktop seeded this exact policy at version 1. A user
        // edit increments the policy version, so even an identical edited set
        // is preserved. New capabilities must not depend on contact names.
        for (const policy of this.all("SELECT * FROM bot_policies WHERE version=1")) {
          const value = JSON.parse(String(policy.policy_json)) as { tools?: string[] };
          if ([...new Set(value.tools ?? [])].sort().join(",") !== legacyTools.join(",")) continue;
          this.run("UPDATE bot_policies SET policy_json=?,version=version+1 WHERE bot_id=?", JSON.stringify({ ...value, tools: [...value.tools!, ...preDeleteActions.filter((action) => action.startsWith("routine."))] }), policy.bot_id);
        }
        this.insert("schema_migrations", { version: 6, checksum: hash(JSON.stringify({ legacyTools, added: preDeleteActions.filter((action) => action.startsWith("routine.")), uneditedVersion: 1 })), applied_at: now() });
      });
    }
    if (!this.get("SELECT version FROM schema_migrations WHERE version=7")) {
      // Freeze the shipped migration; later defaults must not change its hash.
      const version7Actions = preDeleteActions.filter((action) => !["device.exec", "agent.create", "agent.update"].includes(action));
      const oldBasic = ["memory.search", "memory.reflect", "memory.read", "memory.write", "memory.delete", "memory.forget", "agent.directory", "agent.delegate", "routine.list", "routine.save", "routine.toggle", "routine.run"];
      const legacy = ["memory.search", "memory.read", "memory.write", "agent.delegate", "device.read", "device.list", "device.exec", "routine.list", "routine.save", "routine.toggle", "routine.run"];
      const standardSets = [oldBasic, [...oldBasic, "device.list", "device.read", "device.exec"], legacy].map((tools) => [...tools].sort().join(","));
      this.transaction(() => {
        for (const policy of this.all("SELECT * FROM bot_policies")) {
          if (this.get("SELECT id FROM audit_records WHERE action='agent.policy.update' AND entity_id=?", policy.bot_id)) continue;
          const value = JSON.parse(String(policy.policy_json)) as { tools?: string[] };
          if (!standardSets.includes([...new Set(value.tools ?? [])].sort().join(","))) continue;
          this.run("UPDATE bot_policies SET policy_json=?,version=version+1 WHERE bot_id=?", JSON.stringify({ ...value, tools: [...new Set([...value.tools!, ...version7Actions])] }), policy.bot_id);
        }
        this.insert("schema_migrations", { version: 7, checksum: hash(JSON.stringify({ standardSets, basicActions: version7Actions })), applied_at: now() });
      });
    }
    if (!this.get("SELECT version FROM schema_migrations WHERE version=8")) {
      const previous = preDeleteActions.filter((action) => action !== "device.exec").sort().join(",");
      const legacyPrevious = preDeleteActions.filter((action) => !["device.exec", "agent.create", "agent.update"].includes(action)).sort().join(",");
      this.transaction(() => {
        for (const policy of this.all("SELECT * FROM bot_policies")) {
          if (this.get("SELECT id FROM audit_records WHERE action='agent.policy.update' AND entity_id=?", policy.bot_id)) continue;
          const value = JSON.parse(String(policy.policy_json)) as { tools?: string[] };
          if (![previous, legacyPrevious].includes([...new Set(value.tools ?? [])].sort().join(","))) continue;
          this.run("UPDATE bot_policies SET policy_json=?,version=version+1 WHERE bot_id=?", JSON.stringify({ ...value, tools: [...value.tools!, "device.exec"] }), policy.bot_id);
        }
        this.insert("schema_migrations", { version: 8, checksum: hash(JSON.stringify({ previous: legacyPrevious, added: "device.exec", preserveEdited: true })), applied_at: now() });
      });
    }
    if (!this.get("SELECT version FROM schema_migrations WHERE version=9")) {
      const taskControl = readFileSync(new URL("./task-control-schema.sql", import.meta.url), "utf8");
      this.transaction(() => {
        this.db.exec(taskControl);
        this.insert("schema_migrations", { version: 9, checksum: hash(taskControl), applied_at: now() });
      });
    }
    if (!this.get("SELECT version FROM schema_migrations WHERE version=10")) {
      const identitySql = readFileSync(new URL("./identity-schema.sql", import.meta.url), "utf8");
      this.transaction(() => {
        this.db.exec(identitySql);
        this.insert("schema_migrations", { version: 10, checksum: hash(identitySql), applied_at: now() });
      });
    }
    if (!this.get("SELECT version FROM schema_migrations WHERE version=11")) {
      this.transaction(() => {
        this.db.exec(connectorSchema);
        this.insert("schema_migrations", { version: 11, checksum: hash(connectorSchema), applied_at: now() });
      });
    }
    if (!this.get("SELECT version FROM schema_migrations WHERE version=12")) {
      this.transaction(() => {
        this.db.exec(appearanceSchema);
        this.insert("schema_migrations", { version: 12, checksum: hash(appearanceSchema), applied_at: now() });
      });
    }
    if (!this.get("SELECT version FROM schema_migrations WHERE version=13")) this.transaction(() => {
      const schema = `CREATE TABLE agent_approval_settings(bot_id TEXT PRIMARY KEY REFERENCES bots(id),mode TEXT NOT NULL CHECK(mode IN ('standard','full')),version INTEGER NOT NULL DEFAULT 1) STRICT;
        CREATE TABLE chat_attachments(id TEXT PRIMARY KEY,bot_id TEXT NOT NULL REFERENCES bots(id),session_id TEXT NOT NULL,name TEXT NOT NULL,mime TEXT NOT NULL,size INTEGER NOT NULL,ciphertext TEXT NOT NULL,created_at INTEGER NOT NULL,message_id TEXT REFERENCES agent_messages(id)) STRICT;`;
      this.db.exec(schema);
      for (const policy of this.all("SELECT * FROM bot_policies")) {
        const value = JSON.parse(String(policy.policy_json));
        if ([...new Set(value.tools ?? [])].sort().join(",") === preDeleteActions.filter((a) => a !== "attachment.read").sort().join(",")) this.run("UPDATE bot_policies SET policy_json=?,version=version+1 WHERE bot_id=?", JSON.stringify({ ...value, tools: [...value.tools, "attachment.read"] }), policy.bot_id);
      }
      this.insert("schema_migrations", { version: 13, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=14")) this.transaction(() => {
      this.db.exec(continuitySchema);
      this.insert("schema_migrations", { version: 14, checksum: hash(continuitySchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=15")) this.transaction(() => {
      const schema = `CREATE TABLE model_visibility(provider TEXT NOT NULL,endpoint TEXT NOT NULL,models_json TEXT,version INTEGER NOT NULL,PRIMARY KEY(provider,endpoint)) STRICT;`;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 15, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=16")) this.transaction(() => {
      const schema = `CREATE TABLE workspace_memory_settings(id INTEGER PRIMARY KEY CHECK(id=1),enabled INTEGER NOT NULL CHECK(enabled IN (0,1)),version INTEGER NOT NULL DEFAULT 0) STRICT;`;
      this.db.exec(schema);
      // Mixed legacy settings must not silently opt previously disabled assistants in.
      const bots = this.get("SELECT COUNT(*) n,SUM(COALESCE(s.enabled,0)) enabled FROM bots b LEFT JOIN assistant_memory_settings s ON s.bot_id=b.id WHERE b.status='active'")!;
      const enabled = Number(bots.n)>0 && Number(bots.n)===Number(bots.enabled) ? 1 : 0;
      this.run('INSERT INTO workspace_memory_settings(id,enabled) VALUES(1,?)', enabled);
      this.run('UPDATE assistant_memory_settings SET enabled=?,version=version+1', enabled);
      this.insert('schema_migrations', { version: 16, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=17")) this.transaction(() => {
      const schema = "ALTER TABLE workspace_memory_settings ADD COLUMN model TEXT NOT NULL DEFAULT '';";
      this.db.exec(schema);
      const models = this.all("SELECT DISTINCT model FROM assistant_memory_settings WHERE model<>''");
      if (models.length===1) this.run('UPDATE workspace_memory_settings SET model=? WHERE id=1',models[0].model);
      this.insert('schema_migrations', { version: 17, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=18")) this.transaction(() => {
      // A device remembers the client session that paired it, so a message's sender session identifies the sending device.
      const schema = "ALTER TABLE devices ADD COLUMN session_id TEXT;";
      if (!this.all("PRAGMA table_info(devices)").some((column) => column.name === "session_id")) this.db.exec(schema);
      // Devices paired before this version: link only when exactly one live session carries the same client name.
      for (const device of this.all("SELECT id,workspace_id,name FROM devices WHERE status='bound' AND session_id IS NULL")) {
        const sessions = this.all("SELECT s.id FROM client_sessions c JOIN user_sessions s ON s.id=c.session_id WHERE c.name=? AND s.workspace_id=? AND s.revoked_at IS NULL AND s.expires_at>?", device.name as string, device.workspace_id as string, now());
        if (sessions.length === 1) this.run("UPDATE devices SET session_id=? WHERE id=?", sessions[0].id as string, device.id as string);
      }
      this.insert("schema_migrations", { version: 18, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=19")) this.transaction(() => {
      const schema = 'CREATE TABLE image_models(id TEXT PRIMARY KEY,name TEXT NOT NULL,endpoint TEXT NOT NULL,model TEXT NOT NULL,ciphertext TEXT NOT NULL,version INTEGER NOT NULL) STRICT;';
      this.db.exec(schema);
      for (const operation of ['INSERT', 'UPDATE', 'DELETE']) this.db.exec(`CREATE TRIGGER sync_image_models_${operation} AFTER ${operation} ON image_models BEGIN INSERT INTO sync_events(kind,created_at) VALUES('state',CAST(unixepoch('subsec')*1000 AS INTEGER)); END;`);
      const oldDefault = preDeleteActions.filter(action => !action.startsWith('image.')).sort().join(',');
      for (const policy of this.all('SELECT * FROM bot_policies')) {
        const value = JSON.parse(String(policy.policy_json)) as { tools?: string[] };
        if ([...new Set(value.tools ?? [])].sort().join(',') === oldDefault) this.run('UPDATE bot_policies SET policy_json=?,version=version+1 WHERE bot_id=?', JSON.stringify({ ...value, tools: preDeleteActions }), policy.bot_id);
      }
      this.insert('schema_migrations', { version: 19, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get('SELECT version FROM schema_migrations WHERE version=20')) this.transaction(() => {
      const schema = 'CREATE TABLE image_model_selections(provider TEXT NOT NULL,endpoint TEXT NOT NULL,models_json TEXT NOT NULL,version INTEGER NOT NULL,PRIMARY KEY(provider,endpoint)) STRICT;';
      this.db.exec(schema);
      for (const operation of ['INSERT', 'UPDATE', 'DELETE']) this.db.exec(`CREATE TRIGGER sync_image_model_selections_${operation} AFTER ${operation} ON image_model_selections BEGIN INSERT INTO sync_events(kind,created_at) VALUES('state',CAST(unixepoch('subsec')*1000 AS INTEGER)); END;`);
      this.insert('schema_migrations', { version: 20, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get('SELECT version FROM schema_migrations WHERE version=21')) this.transaction(() => {
      const schema = 'CREATE TABLE attachment_objects(attachment_id TEXT PRIMARY KEY REFERENCES chat_attachments(id) ON DELETE CASCADE,object_key TEXT NOT NULL,ciphertext_hash TEXT NOT NULL) STRICT;';
      this.db.exec(schema);
      this.insert('schema_migrations', { version: 21, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get('SELECT version FROM schema_migrations WHERE version=22')) this.transaction(() => {
      for (const policy of this.all('SELECT * FROM bot_policies')) {
        if (this.get("SELECT id FROM audit_records WHERE action='agent.policy.update' AND entity_id=?", policy.bot_id)) continue;
        // A peer created by another Agent may carry that creator's restrictions.
        if (this.get("SELECT id FROM audit_records WHERE action='steward.agent.create' AND json_extract(details_json,'$.botId')=?", policy.bot_id)) continue;
        const value = JSON.parse(String(policy.policy_json));
        if (!isLegacyDefaultTools(value.tools)) continue;
        this.run('UPDATE bot_policies SET policy_json=?,version=version+1 WHERE bot_id=?', JSON.stringify({ ...value, tools: basicActions, inheritDefaults: true }), policy.bot_id);
      }
      this.insert('schema_migrations', { version: 22, checksum: hash('default-capability-inheritance-v1'), applied_at: now() });
    });
    if (!this.get('SELECT version FROM schema_migrations WHERE version=23')) this.transaction(() => {
      const schema = `CREATE TABLE agent_approval_rules(id TEXT PRIMARY KEY,bot_id TEXT NOT NULL REFERENCES bots(id),action TEXT NOT NULL,target_id TEXT NOT NULL,operation TEXT NOT NULL,policy_version INTEGER NOT NULL,resource_version INTEGER NOT NULL,created_at INTEGER NOT NULL,UNIQUE(bot_id,action,target_id,operation)) STRICT;`;
      this.db.exec(schema);
      for (const operation of ['INSERT', 'UPDATE', 'DELETE']) this.db.exec(`CREATE TRIGGER sync_agent_approval_rules_${operation} AFTER ${operation} ON agent_approval_rules BEGIN INSERT INTO sync_events(kind,created_at) VALUES('state',CAST(unixepoch('subsec')*1000 AS INTEGER)); END;`);
      this.insert('schema_migrations', { version: 23, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get('SELECT version FROM schema_migrations WHERE version=24')) this.transaction(() => {
      const schema = `ALTER TABLE personal_connectors ADD COLUMN provider TEXT NOT NULL DEFAULT 'mcp' CHECK(provider IN ('mcp','gmail'));
ALTER TABLE personal_connectors ADD COLUMN account TEXT;
CREATE UNIQUE INDEX personal_connector_account ON personal_connectors(workspace_id,owner_user_id,provider,account) WHERE provider!='mcp';`;
      this.db.exec(schema);
      this.insert('schema_migrations', { version: 24, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=25")) this.transaction(() => {
      this.db.exec(feishuSchema);
      this.insert("schema_migrations", { version: 25, checksum: hash(feishuSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=26")) this.transaction(() => {
      // Per-model ratio of real input tokens to the offline estimate; see calibration.ts.
      const schema = "CREATE TABLE IF NOT EXISTS model_calibration(provider TEXT NOT NULL,endpoint TEXT NOT NULL,model TEXT NOT NULL,ratio REAL NOT NULL,samples INTEGER NOT NULL,updated_at INTEGER NOT NULL,PRIMARY KEY(provider,endpoint,model)) STRICT;";
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 26, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=27")) this.transaction(() => {
      // Working context budget override (nullable: default is min(64k, input budget)); see model-limits.ts.
      const schema = "ALTER TABLE model_limit_overrides ADD COLUMN context_budget INTEGER;";
      if (!this.all("PRAGMA table_info(model_limit_overrides)").some((column) => column.name === "context_budget")) this.db.exec(schema);
      this.insert("schema_migrations", { version: 27, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=28")) this.transaction(() => {
      // Background context maintenance has no task, so it is not a task_run (whose task is required and
      // referenced by tool calls and model invocations): its own run table, one active run per conversation.
      // Maintenance summaries are told apart in assistant_usage by purpose 'maintain' and the conversation.
      const schema = `CREATE TABLE IF NOT EXISTS maintenance_runs(id TEXT PRIMARY KEY,conversation_id TEXT NOT NULL,bot_id TEXT NOT NULL,runtime_session_id TEXT NOT NULL,model_id TEXT NOT NULL,reason TEXT NOT NULL CHECK(reason IN ('digest','budget')),status TEXT NOT NULL CHECK(status IN ('active','ended','failed','interrupted')),estimate INTEGER NOT NULL,error TEXT,started_at INTEGER NOT NULL,ended_at INTEGER,CHECK((status='active')=(ended_at IS NULL))) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS maintenance_one_active ON maintenance_runs(conversation_id) WHERE ended_at IS NULL;
CREATE INDEX IF NOT EXISTS maintenance_runs_conversation ON maintenance_runs(conversation_id,started_at);
ALTER TABLE assistant_usage ADD COLUMN conversation_id TEXT;
CREATE INDEX IF NOT EXISTS assistant_usage_maintain ON assistant_usage(conversation_id,purpose,created_at);`;
      const hasColumn = this.all("PRAGMA table_info(assistant_usage)").some((column) => column.name === "conversation_id");
      this.db.exec(hasColumn ? schema.replace("ALTER TABLE assistant_usage ADD COLUMN conversation_id TEXT;\n", "") : schema);
      this.insert("schema_migrations", { version: 28, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=29")) this.transaction(() => {
      // Episode archives, their index, one-shot new-topic marks and the memory pump's cursor over archives.
      this.db.exec(this.all("PRAGMA table_info(assistant_memory_settings)").some((column) => column.name === "episode_cursor") ? episodeSchema.replace("ALTER TABLE assistant_memory_settings ADD COLUMN episode_cursor INTEGER NOT NULL DEFAULT 0;\n", "") : episodeSchema);
      this.insert("schema_migrations", { version: 29, checksum: hash(episodeSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=30")) this.transaction(() => {
      // Failure/backoff state of the background memory steps (retain, consolidate, understanding): one row per
      // assistant and step, present only while the step's latest attempts failed; a success deletes it.
      const schema = "CREATE TABLE IF NOT EXISTS assistant_memory_steps(bot_id TEXT NOT NULL REFERENCES bots(id),step TEXT NOT NULL,failures INTEGER NOT NULL DEFAULT 0,next_at INTEGER NOT NULL DEFAULT 0,error TEXT,updated_at INTEGER NOT NULL,PRIMARY KEY(bot_id,step)) STRICT;";
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 30, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=31")) this.transaction(() => {
      // Compaction targets (a tool result, or the range of a history batch) whose summary failed, with the retry backoff; see compaction-failures.ts.
      const schema = "CREATE TABLE IF NOT EXISTS compaction_failures(runtime_id TEXT NOT NULL,target TEXT NOT NULL,attempts INTEGER NOT NULL,next_at INTEGER NOT NULL,last_error TEXT NOT NULL,updated_at INTEGER NOT NULL,PRIMARY KEY(runtime_id,target)) STRICT;";
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 31, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=32")) this.transaction(() => {
      // Trigram full-text indexes for memories, episode archives and memory documents; rebuilt from the sources.
      this.db.exec(trigramSchema);
      this.insert("schema_migrations", { version: 32, checksum: hash(trigramSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=33")) this.transaction(() => {
      // Embeddings of the memory pool and the user's embedding/rerank settings; see retrieval.ts.
      this.db.exec(vectorSchema);
      this.insert("schema_migrations", { version: 33, checksum: hash(vectorSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=34")) this.transaction(() => {
      // Core memory, the once-per-task recall cache and per-conversation working notes; see recall-schema.ts.
      this.db.exec(recallSchema);
      // Each assistant's working note moves to its most recently active conversation (a delegated child conversation
      // is not one). The old table stays for rollback. A note over the 1000-token cap cannot be summarized here, so
      // it is cut at the cap and says so; the full text remains in the old table.
      for (const note of this.all("SELECT * FROM assistant_working_notes")) {
        const target = this.get("SELECT c.id FROM conversations c WHERE c.bot_id=? AND c.status='open' AND c.id NOT IN (SELECT child_conversation_id FROM a2a_messages) ORDER BY COALESCE((SELECT MAX(i.created_at) FROM conversation_inputs i WHERE i.conversation_id=c.id),c.created_at) DESC,c.created_at DESC,c.rowid DESC LIMIT 1", note.bot_id);
        if (!target) continue;
        const legacyLimit = 1000;
        const marker = "\n（已截断；完整内容在旧工作笔记表）", content = tokens(note.content) > legacyLimit ? clipTokens(String(note.content), legacyLimit - tokens(marker)).trimEnd() + marker : String(note.content);
        this.run("INSERT OR IGNORE INTO conversation_working_notes(conversation_id,bot_id,content,task_id,version,updated_at) VALUES(?,?,?,?,?,?)", target.id, note.bot_id, content, note.task_id, note.version, note.updated_at);
      }
      this.insert("schema_migrations", { version: 34, checksum: hash(recallSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=35")) this.transaction(() => {
      // Topic entries: the memory table allows the kind 'topic' (rebuilt once, rows and rowids kept), plus the evidence,
      // core-index and migration-marker tables; see topic-schema.ts. Safe to run again.
      if (!String(this.get("SELECT sql FROM sqlite_master WHERE type='table' AND name='assistant_memories'")?.sql).includes("'topic'")) this.db.exec(rebuildMemories);
      this.db.exec(topicSchema);
      this.insert("schema_migrations", { version: 35, checksum: hash(topicSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=36")) this.transaction(() => {
      this.db.exec(routineSchema);
      this.insert("schema_migrations", { version: 36, checksum: hash(routineSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=37")) this.transaction(() => {
      const schema = "ALTER TABLE agent_routines ADD COLUMN deleted_at INTEGER;";
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 37, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=38")) this.transaction(() => {
      this.db.exec(todoSchema);
      this.insert("schema_migrations", { version: 38, checksum: hash(todoSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=39")) this.transaction(() => {
      // The two-level structure of assistant topics (containers), their members and moves; see topic-tree-schema.ts. No data moves.
      applyTreeSchema(this.db);
      this.insert("schema_migrations", { version: 39, checksum: hash(treeMigrationSql), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=40")) this.transaction(() => {
      // User topics and who may see them: access grants, delegations of questions, hints kept with the recall; see topic-access-schema.ts. No data moves.
      applyAccessSchema(this.db);
      this.insert("schema_migrations", { version: 40, checksum: hash(accessMigrationSql), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=41")) this.transaction(() => {
      // A resident topic shown shortened when its overview outgrows a reader's core memory; see topic-access-schema.ts.
      applyResidentSchema(this.db);
      this.insert("schema_migrations", { version: 41, checksum: hash(residentMigrationSql), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=42")) this.transaction(() => {
      const schema = "CREATE TABLE todo_tool_receipts (call_id TEXT PRIMARY KEY REFERENCES tool_calls(id), argument_hash TEXT NOT NULL, todo_id TEXT NOT NULL REFERENCES todos(id));";
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 42, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=43")) this.transaction(() => {
      // Background jobs, their reports and device resource leases; see job-schema.ts. Existing rows are kept unchanged.
      this.db.exec(jobSchema);
      this.insert("schema_migrations", { version: 43, checksum: hash(jobSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=44")) this.transaction(() => {
      // A Feishu reply to a background job's report names the job, so a reply to that message goes to the job.
      const schema = "ALTER TABLE personal_feishu_outbound ADD COLUMN job_id TEXT;";
      if (!this.all("PRAGMA table_info(personal_feishu_outbound)").some((column) => column.name === "job_id")) this.db.exec(schema);
      this.insert("schema_migrations", { version: 44, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=45")) this.transaction(() => {
      // Several model providers; see connection-schema.ts. The existing connection becomes the default provider.
      this.db.exec(connectionSchema);
      this.insert("schema_migrations", { version: 45, checksum: hash(connectionSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=46")) this.transaction(() => {
      // Display names from providers' model lists; see connection-schema.ts. A new, empty table only.
      this.db.exec(modelNameSchema);
      this.insert("schema_migrations", { version: 46, checksum: hash(modelNameSchema), applied_at: now() });
    });
    if (!this.get('SELECT version FROM schema_migrations WHERE version=47')) this.transaction(() => {
    this.db.exec(`CREATE TABLE IF NOT EXISTS agent_topic_edits(bot_id TEXT NOT NULL REFERENCES bots(id),client_id TEXT NOT NULL,request_hash TEXT NOT NULL,PRIMARY KEY(bot_id,client_id)) STRICT;
CREATE TABLE IF NOT EXISTS agent_topic_children(conversation_id TEXT PRIMARY KEY REFERENCES conversations(id),root_conversation_id TEXT NOT NULL REFERENCES conversations(id)) STRICT;
CREATE TABLE IF NOT EXISTS agent_roles(workspace_id TEXT NOT NULL,owner_user_id TEXT NOT NULL,role TEXT NOT NULL,bot_id TEXT NOT NULL REFERENCES bots(id),PRIMARY KEY(workspace_id,owner_user_id,role)) STRICT;
CREATE TABLE IF NOT EXISTS agent_topics(conversation_id TEXT PRIMARY KEY REFERENCES conversations(id),bot_id TEXT NOT NULL REFERENCES bots(id),audience TEXT NOT NULL CHECK(audience IN ('private','public')),source_context TEXT NOT NULL,read_seq INTEGER NOT NULL DEFAULT 0,created_at INTEGER NOT NULL) STRICT;
CREATE TABLE IF NOT EXISTS agent_topic_inputs(position INTEGER PRIMARY KEY AUTOINCREMENT,bot_id TEXT NOT NULL REFERENCES bots(id),client_id TEXT NOT NULL,request_hash TEXT NOT NULL,conversation_id TEXT NOT NULL REFERENCES agent_topics(conversation_id),message_id TEXT NOT NULL,content TEXT NOT NULL,session_id TEXT NOT NULL,task_id TEXT REFERENCES tasks(id),status TEXT NOT NULL CHECK(status IN ('pending','accepted','cancelled')),UNIQUE(bot_id,client_id)) STRICT;`);
    if (!this.all('PRAGMA table_info(agent_messages)').some(c => c.name === 'conversation_id')) this.db.exec('ALTER TABLE agent_messages ADD COLUMN conversation_id TEXT REFERENCES conversations(id)');
    this.run('UPDATE agent_messages SET conversation_id=(SELECT conversation_id FROM tasks WHERE tasks.id=agent_messages.task_id) WHERE conversation_id IS NULL AND task_id IS NOT NULL');
    this.db.exec('CREATE INDEX IF NOT EXISTS agent_messages_conversation ON agent_messages(conversation_id,seq); CREATE INDEX IF NOT EXISTS agent_topic_pending ON agent_topic_inputs(status,conversation_id,position);');
    for(const table of ['agent_topics','agent_topic_inputs']) for(const operation of ['INSERT','UPDATE','DELETE']) this.db.exec(`CREATE TRIGGER IF NOT EXISTS sync_${table}_${operation} AFTER ${operation} ON ${table} BEGIN INSERT INTO sync_events(kind,created_at) VALUES('state',CAST(unixepoch('subsec')*1000 AS INTEGER)); END;`);
      this.insert('schema_migrations',{version:47,checksum:hash('finance-topics-v1'),applied_at:now()});
    });
    if(!this.all('PRAGMA table_info(agent_topic_inputs)').some(column=>column.name==='model_selection_json'))this.db.exec('ALTER TABLE agent_topic_inputs ADD COLUMN model_selection_json TEXT');
    this.db.exec('CREATE TABLE IF NOT EXISTS task_model_selections(task_id TEXT PRIMARY KEY REFERENCES tasks(id),selection_json TEXT NOT NULL) STRICT;');
    if (!this.get("SELECT version FROM schema_migrations WHERE version=48")) this.transaction(() => {
      const schema = `ALTER TABLE bots ADD COLUMN memory_epoch INTEGER NOT NULL DEFAULT 0;
        CREATE TABLE bot_lifecycle_operations(id TEXT PRIMARY KEY,preview_id TEXT NOT NULL UNIQUE,bot_id TEXT NOT NULL REFERENCES bots(id),created_at INTEGER NOT NULL) STRICT;
        CREATE TABLE bot_lifecycle_objects(operation_id TEXT NOT NULL REFERENCES bot_lifecycle_operations(id),object_key TEXT NOT NULL,PRIMARY KEY(operation_id,object_key)) STRICT;
        CREATE TABLE bot_lifecycle_banks(operation_id TEXT NOT NULL REFERENCES bot_lifecycle_operations(id),provider_bank_id TEXT NOT NULL,PRIMARY KEY(operation_id,provider_bank_id)) STRICT;`;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 48, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=49")) this.transaction(() => {
      // Version 48 operations had already committed their local cleanup when they were recorded.
      const schema = `ALTER TABLE bot_lifecycle_operations ADD COLUMN phase TEXT NOT NULL DEFAULT 'done';
        ALTER TABLE bot_lifecycle_operations ADD COLUMN replacement_id TEXT REFERENCES bots(id);
        ALTER TABLE bot_lifecycle_operations ADD COLUMN page_cursor TEXT NOT NULL DEFAULT '';
        ALTER TABLE bot_lifecycle_operations ADD COLUMN retry_at INTEGER NOT NULL DEFAULT 0;
        CREATE INDEX bot_lifecycle_pending ON bot_lifecycle_operations(retry_at,created_at) WHERE phase!='done';
        CREATE UNIQUE INDEX bot_lifecycle_replacement ON bot_lifecycle_operations(replacement_id);
        CREATE INDEX lifecycle_task_page ON tasks(bot_id,id);
        CREATE INDEX lifecycle_attachment_page ON chat_attachments(bot_id);
        CREATE INDEX lifecycle_routine_occurrences ON routine_occurrences(routine_id);
        CREATE INDEX lifecycle_conversations ON conversations(bot_id);
        CREATE INDEX lifecycle_memory_uses ON assistant_memory_uses(message_id);
        CREATE INDEX lifecycle_runtime_sessions ON runtime_sessions(bot_id,id);
        CREATE INDEX lifecycle_attachment_message ON chat_attachments(message_id);
        CREATE INDEX lifecycle_job_message ON agent_job_reports(message_id);
        CREATE INDEX lifecycle_doc_page ON memory_documents(bot_id,scope,id);
        CREATE INDEX lifecycle_busy_tasks ON tasks(bot_id) WHERE ended_at IS NULL;
        CREATE INDEX lifecycle_unknown_calls ON tool_calls(bot_id) WHERE status='unknown';`;
      // A preview is short lived. Track changes to its scope so confirmation never walks the history.
      // A separate revision table keeps ordinary message inserts from firing bot/profile sync triggers.
      const revisions = `CREATE TABLE bot_lifecycle_revisions(bot_id TEXT PRIMARY KEY, revision INTEGER NOT NULL DEFAULT 0) STRICT;`;
      const triggers = ["agent_messages","conversations","memory_documents","assistant_memories","agent_routines","todos","tasks","chat_attachments","memory_bank_bindings","assistant_topics"].flatMap(table =>
        (["INSERT","DELETE","UPDATE"] as const).map(event=>{
          const before = event==="INSERT" ? [] : ["OLD"], after = event==="DELETE" ? [] : ["NEW"];
          const ids = [...before,...after].map(row=>row+".bot_id");
          const sql = `INSERT INTO bot_lifecycle_revisions(bot_id,revision) SELECT id,1 FROM bots WHERE status='active' AND id IN (${ids.join(",")})
            ON CONFLICT(bot_id) DO UPDATE SET revision=revision+1;`;
          return `CREATE TRIGGER lifecycle_scope_${table}_${event} AFTER ${event} ON ${table} BEGIN ${sql} END;`;
        })).join("\n");
      this.db.exec(schema+revisions+triggers);
      this.insert("schema_migrations", { version: 49, checksum: hash(schema+revisions+triggers), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=50")) this.transaction(() => {
      // Agent mode: terminal coding-agent sessions, their cached transcript and device operations; see cli-agents/schema.ts. New tables only.
      this.db.exec(cliAgentSchema);
      this.insert("schema_migrations", { version: 50, checksum: hash(cliAgentSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=51")) this.transaction(() => {
      // Agent mode phase 2: pending requests, supervision settings and action log; see cli-agents/schema.ts. New tables only.
      this.db.exec(cliAgentRequestSchema);
      this.insert("schema_migrations", { version: 51, checksum: hash(cliAgentRequestSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=52")) this.transaction(() => {
      // Per-bot connector grants retired: every enabled connector serves every bot in the workspace.
      const dropGrants = "DROP TABLE IF EXISTS personal_connector_grants";
      this.db.exec(dropGrants);
      this.insert("schema_migrations", { version: 52, checksum: hash(dropGrants), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=53")) this.transaction(() => {
      // GitHub joins Gmail as a first-class provider: rebuild the table without the two-provider CHECK.
      const schema = `CREATE TABLE personal_connectors_v53 (
 id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL,
 name TEXT NOT NULL, url TEXT NOT NULL, transport TEXT NOT NULL CHECK(transport IN ('http','sse')),
 provider TEXT NOT NULL DEFAULT 'mcp' CHECK(provider IN ('mcp','gmail','github')),
 account TEXT, kind TEXT NOT NULL DEFAULT 'mcp',
 enabled INTEGER NOT NULL DEFAULT 1, version INTEGER NOT NULL DEFAULT 1,
 credential TEXT, tools_json TEXT NOT NULL DEFAULT '[]', checked_at INTEGER,
 error TEXT, created_at INTEGER NOT NULL
) STRICT;
INSERT INTO personal_connectors_v53 (id,workspace_id,owner_user_id,name,url,transport,provider,account,kind,enabled,version,credential,tools_json,checked_at,error,created_at)
 SELECT id,workspace_id,owner_user_id,name,url,transport,provider,account,kind,enabled,version,credential,tools_json,checked_at,error,created_at FROM personal_connectors;
DROP TABLE personal_connectors;
ALTER TABLE personal_connectors_v53 RENAME TO personal_connectors;
CREATE UNIQUE INDEX personal_connector_account ON personal_connectors(workspace_id,owner_user_id,provider,account) WHERE provider!='mcp';`;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 53, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=54")) this.transaction(() => {
      // GitHub 监视配置与投递账本（设计 docs/design/github-connector.md 第 7 节）。
      const schema = `CREATE TABLE personal_connector_monitors (
 id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL,
 connector_id TEXT NOT NULL REFERENCES personal_connectors(id) ON DELETE CASCADE,
 bot_id TEXT NOT NULL, name TEXT NOT NULL, repos_json TEXT NOT NULL DEFAULT '[]',
 ci_mode TEXT NOT NULL DEFAULT 'mine' CHECK(ci_mode IN ('default_branch','mine','all','off')),
 muted_repos_json TEXT NOT NULL DEFAULT '[]',
 ignore_branches_json TEXT NOT NULL DEFAULT '[]',
 delivery TEXT NOT NULL DEFAULT 'notify' CHECK(delivery IN ('notify','task')),
 enabled INTEGER NOT NULL DEFAULT 1, interval_seconds INTEGER NOT NULL DEFAULT 300,
 secret_enc TEXT, last_run_at INTEGER, last_error TEXT,
 state_json TEXT NOT NULL DEFAULT '{}', version INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL
) STRICT;
CREATE TABLE personal_connector_deliveries (
 monitor_id TEXT NOT NULL REFERENCES personal_connector_monitors(id) ON DELETE CASCADE,
 fingerprint TEXT NOT NULL, kind TEXT NOT NULL, summary TEXT NOT NULL,
 delivered_at INTEGER NOT NULL, task_id TEXT, PRIMARY KEY(monitor_id, fingerprint)
) STRICT;`;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 54, checksum: hash(schema), applied_at: now() });
    });

    if (!this.get("SELECT version FROM schema_migrations WHERE version=55")) {
      // Agent mode workbench (P1, number 55: 53 and 54 are the connector rebuilds on main): the sessions table loses its fixed engine CHECK so any
      // registered Harness id can be stored, and the workbench gains logical sessions, the
      // outbox queue and per-queue state; see cli-agents/schema.ts. The rebuild copies every
      // row, so the guarded drop must not cascade into the cached items: foreign keys step
      // out for this one migration and the copy is verified before the commit.
      this.db.exec("PRAGMA foreign_keys=OFF");
      try {
        this.transaction(() => {
          const before = Number(this.get("SELECT COUNT(*) n FROM cli_agent_sessions")?.n ?? 0);
          this.db.exec(cliAgentSessionsRebuild);
          const after = Number(this.get("SELECT COUNT(*) n FROM cli_agent_sessions")?.n ?? 0);
          if (before !== after) throw new Error(`cli_agent_sessions rebuild lost rows (${before} -> ${after})`);
          this.db.exec(cliAgentWorkbenchSchema);
          this.insert("schema_migrations", { version: 55, checksum: hash(cliAgentSessionsRebuild + cliAgentWorkbenchSchema), applied_at: now() });
        });
      } finally {
        this.db.exec("PRAGMA foreign_keys=ON");
      }
    }
    if (!this.get("SELECT version FROM schema_migrations WHERE version=56")) this.transaction(() => {
      // Agent mode workbench: persisted message annotations, keyed by logical session; see cli-agents/schema.ts. New table only.
      this.db.exec(cliAgentNotesSchema);
      this.insert("schema_migrations", { version: 56, checksum: hash(cliAgentNotesSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=57")) this.transaction(() => {
      const schema = `CREATE TABLE cli_translation_settings (
        id INTEGER PRIMARY KEY CHECK(id=1),
        connection_id TEXT REFERENCES model_connections(id),
        model TEXT,
        version INTEGER NOT NULL,
        CHECK((connection_id IS NULL) = (model IS NULL))
      ) STRICT;`;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 57, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=58")) this.transaction(() => {
      const schema = `CREATE TABLE cli_agent_images (
        id TEXT PRIMARY KEY, device_id TEXT NOT NULL, origin TEXT NOT NULL, mime TEXT NOT NULL,
        size INTEGER NOT NULL, ciphertext TEXT NOT NULL, object_key TEXT, ciphertext_hash TEXT,
        created_at INTEGER NOT NULL, published INTEGER NOT NULL DEFAULT 0
      ) STRICT;`;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 58, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=59")) this.transaction(() => {
      const schema = `ALTER TABLE client_sessions ADD COLUMN client_instance_hash TEXT;
        CREATE INDEX client_sessions_instance ON client_sessions(client_instance_hash) WHERE client_instance_hash IS NOT NULL;`;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 59, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=60")) this.transaction(() => {
      const schema = `CREATE TABLE cli_history_images (
        id TEXT PRIMARY KEY, session_key TEXT NOT NULL REFERENCES cli_agent_sessions(key) ON DELETE CASCADE,
        item_id TEXT NOT NULL, locator TEXT NOT NULL, file_id TEXT REFERENCES cli_agent_images(id),
        UNIQUE(session_key,item_id,locator)
      ) STRICT;
      CREATE TRIGGER cli_history_image_removed AFTER DELETE ON cli_history_images WHEN OLD.file_id IS NOT NULL BEGIN
        UPDATE cli_agent_images SET published=0 WHERE id=OLD.file_id;
      END;`;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 60, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=61")) this.transaction(() => {
      const schema = "ALTER TABLE transcript ADD COLUMN stream_progress TEXT";
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 61, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=62")) {
      // Multi-agent collaboration ("协作"): widen cli_agent_workbench.kind to include 'worker'
      // and create the collaboration ledger and settings tables.
      this.db.exec("PRAGMA foreign_keys=OFF");
      try {
        this.transaction(() => {
          const before = Number(this.get("SELECT COUNT(*) n FROM cli_agent_workbench")?.n ?? 0);
          this.db.exec(cliAgentWorkbenchWorkerRebuild);
          const after = Number(this.get("SELECT COUNT(*) n FROM cli_agent_workbench")?.n ?? 0);
          if (before !== after) throw new Error(`cli_agent_workbench rebuild lost rows (${before} -> ${after})`);
          this.db.exec(cliAgentTeamSchema);
          this.insert("schema_migrations", { version: 62, checksum: hash(cliAgentWorkbenchWorkerRebuild + cliAgentTeamSchema), applied_at: now() });
        });
      } finally {
        this.db.exec("PRAGMA foreign_keys=ON");
      }
    }
    if (!this.get("SELECT version FROM schema_migrations WHERE version=63")) this.transaction(() => {
      // Encrypted persistent cache of translated NexAgent assistant replies.
      // Cascades when the owning session is deleted; cleared when translation settings change.
      const schema = `CREATE TABLE cli_agent_translations (
        session_key TEXT NOT NULL REFERENCES cli_agent_sessions(key) ON DELETE CASCADE,
        item_id TEXT NOT NULL,
        cache_key TEXT NOT NULL,
        ciphertext TEXT,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (session_key, item_id, cache_key)
      ) STRICT;
      CREATE INDEX cli_agent_translations_recent ON cli_agent_translations(updated_at);`;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 63, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=64")) this.transaction(() => {
      const schema = `CREATE TABLE bot_custom_avatars (
        id TEXT PRIMARY KEY,
        workspace_id TEXT NOT NULL,
        owner_user_id TEXT NOT NULL,
        mime TEXT NOT NULL,
        size INTEGER NOT NULL,
        ciphertext TEXT NOT NULL,
        created_at INTEGER NOT NULL
      ) STRICT;
      CREATE INDEX bot_custom_avatars_created ON bot_custom_avatars(created_at);`;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 64, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=65")) this.transaction(() => {
      // Persisted language/translation verdicts (from Jev or the <50% Chinese fallback rule).
      // Decoupled from translation model settings so switching models preserves message verdicts.
      const schema = `CREATE TABLE cli_agent_translation_verdicts (
        session_key TEXT NOT NULL REFERENCES cli_agent_sessions(key) ON DELETE CASCADE,
        item_id TEXT NOT NULL,
        source_hash TEXT NOT NULL,
        verdict TEXT NOT NULL,
        offer_manual INTEGER NOT NULL,
        decided_by TEXT NOT NULL,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (session_key, item_id, source_hash)
      ) STRICT;
      CREATE INDEX cli_agent_translation_verdicts_recent ON cli_agent_translation_verdicts(updated_at);`;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 65, checksum: hash(schema), applied_at: now() });
    });
    // Personal secret vault (docs/design/nexbot-secrets.md §4). Developed as 65/66, renumbered to 66/67 at merge
    // because main's 0.9.72 release had already shipped 65.
    if (!this.get("SELECT version FROM schema_migrations WHERE version=66")) this.transaction(() => {
      this.db.exec(vaultSchema);
      this.insert("schema_migrations", { version: 66, checksum: hash(vaultSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=67")) this.transaction(() => {
      this.db.exec(vaultSchemaV2);
      this.insert("schema_migrations", { version: 67, checksum: hash(vaultSchemaV2), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=68")) this.transaction(() => {
      this.db.exec(groupSchema);
      for (const table of ["native_groups", "group_messages", "group_deliveries"]) for (const operation of ["INSERT", "UPDATE", "DELETE"]) {
        this.db.exec(`CREATE TRIGGER sync_${table}_${operation} AFTER ${operation} ON ${table} BEGIN INSERT INTO sync_events(kind,created_at) VALUES('state',CAST(unixepoch('subsec')*1000 AS INTEGER)); END;`);
      }
      this.insert("schema_migrations", { version: 68, checksum: hash(groupSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=69")) this.transaction(() => {
      const schema = `CREATE TABLE bot_skills (
        bot_id TEXT NOT NULL REFERENCES bots(id), id TEXT NOT NULL, title TEXT NOT NULL,
        content TEXT NOT NULL, version INTEGER NOT NULL DEFAULT 1, PRIMARY KEY(bot_id,id)
      ) STRICT;`;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 69, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=70")) this.transaction(() => {
      const schema = `CREATE TABLE file_annotations (
        bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE, revision TEXT NOT NULL,
        id TEXT NOT NULL, start INTEGER NOT NULL, end INTEGER NOT NULL, ciphertext TEXT NOT NULL,
        PRIMARY KEY(bot_id,revision,id)
      ) STRICT;
      CREATE TRIGGER delete_bot_file_annotations AFTER UPDATE OF status ON bots WHEN NEW.status='deleted'
        BEGIN DELETE FROM file_annotations WHERE bot_id=NEW.id; END;`;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 70, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=71")) this.transaction(() => {
      const schema = `CREATE TABLE personal_wecom_apps (
        connector_id TEXT PRIMARY KEY REFERENCES personal_connectors(id) ON DELETE CASCADE,
        wecom_bot_id TEXT NOT NULL UNIQUE, bot_secret TEXT NOT NULL, name TEXT, owner_userid TEXT,
        bind_code TEXT, bind_expires_at INTEGER, bind_attempts INTEGER NOT NULL DEFAULT 0,
        bot_id TEXT NOT NULL REFERENCES bots(id), receiver_generation INTEGER NOT NULL DEFAULT 1, verified_at INTEGER,
        connection TEXT NOT NULL CHECK(connection IN ('idle','connected','disabled','error')),
        error TEXT, created_at INTEGER NOT NULL
      ) STRICT;
      CREATE TABLE personal_wecom_messages (
        message_id TEXT NOT NULL, wecom_bot_id TEXT NOT NULL REFERENCES personal_wecom_apps(wecom_bot_id) ON DELETE CASCADE,
        chat_id TEXT NOT NULL, chat_type TEXT NOT NULL CHECK(chat_type IN ('single','group')), req_id TEXT, sender_userid TEXT NOT NULL,
        task_id TEXT REFERENCES tasks(id) ON DELETE SET NULL, input_seq INTEGER, created_at INTEGER NOT NULL,
        state TEXT NOT NULL CHECK(state IN ('processing','completed','failed')), lease_until INTEGER, lease_token TEXT,
        CHECK((state='processing')=(lease_until IS NOT NULL) AND (state='processing')=(lease_token IS NOT NULL)),
        PRIMARY KEY(wecom_bot_id,message_id)
      ) STRICT;
      CREATE INDEX wecom_message_task ON personal_wecom_messages(task_id,input_seq);
      CREATE INDEX wecom_message_age ON personal_wecom_messages(created_at);
      CREATE TABLE personal_wecom_task_origins (
        task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
        connector_id TEXT REFERENCES personal_connectors(id) ON DELETE SET NULL,
        bot_id TEXT NOT NULL REFERENCES bots(id), receiver_generation INTEGER NOT NULL,
        chat_id TEXT, chat_type TEXT, sender_userid TEXT
      ) STRICT;
      CREATE INDEX wecom_private_origin ON personal_wecom_task_origins(connector_id,receiver_generation,chat_type,sender_userid);
      CREATE TRIGGER wecom_config_changed AFTER UPDATE OF bot_id,bot_secret,name ON personal_wecom_apps BEGIN
        UPDATE personal_connectors SET name=COALESCE(NEW.name,'企业微信'),version=version+1 WHERE id=NEW.connector_id;
      END;
      CREATE TRIGGER wecom_receiver_changed AFTER UPDATE OF bot_id ON personal_wecom_apps WHEN OLD.bot_id!=NEW.bot_id BEGIN
        UPDATE personal_wecom_apps SET receiver_generation=OLD.receiver_generation+1 WHERE connector_id=NEW.connector_id;
      END;
      CREATE TRIGGER wecom_immutable_origin BEFORE UPDATE ON personal_wecom_task_origins
        WHEN NEW.connector_id IS NOT NULL OR NEW.task_id!=OLD.task_id OR NEW.bot_id!=OLD.bot_id OR NEW.receiver_generation!=OLD.receiver_generation
        BEGIN SELECT RAISE(ABORT,'immutable WeCom task origin'); END;
      CREATE TRIGGER wecom_forget_destination AFTER UPDATE OF connector_id ON personal_wecom_task_origins
        WHEN NEW.connector_id IS NULL BEGIN
          UPDATE personal_wecom_task_origins SET chat_id=NULL, chat_type=NULL, sender_userid=NULL WHERE task_id=NEW.task_id;
        END;
      CREATE TABLE personal_wecom_outbound (
        source_key TEXT PRIMARY KEY, wecom_bot_id TEXT NOT NULL REFERENCES personal_wecom_apps(wecom_bot_id) ON DELETE CASCADE,
        chat_id TEXT NOT NULL, message_id TEXT, answer_id TEXT, actionable INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL,
        state TEXT NOT NULL DEFAULT 'sending' CHECK(state IN ('sending','sent','retry','unknown')), retry_at INTEGER
      ) STRICT;
      CREATE INDEX wecom_outbound_answer ON personal_wecom_outbound(answer_id,state);`;
      this.db.exec(schema);
      for (const operation of ["INSERT", "UPDATE", "DELETE"]) {
        this.db.exec(`CREATE TRIGGER sync_wecom_apps_${operation} AFTER ${operation} ON personal_wecom_apps
          BEGIN INSERT INTO sync_events(kind,created_at) VALUES('state',CAST(unixepoch('subsec')*1000 AS INTEGER)); END;`);
      }
      this.insert("schema_migrations", { version: 71, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=72")) this.transaction(() => {
      const schema = `ALTER TABLE agent_messages ADD COLUMN deleted_at INTEGER;
        CREATE VIEW visible_agent_messages AS SELECT m.*,m.rowid AS rowid FROM agent_messages m
          WHERE m.deleted_at IS NULL AND NOT EXISTS (SELECT 1 FROM conversations c WHERE c.id=m.conversation_id AND c.status='deleted');
        ALTER TABLE group_messages ADD COLUMN deleted_at INTEGER;
        CREATE TABLE message_deletion_jobs(id TEXT PRIMARY KEY,bot_id TEXT REFERENCES bots(id),group_id TEXT,
          message_ids TEXT NOT NULL CHECK(json_valid(message_ids)),cursor INTEGER NOT NULL DEFAULT 0,
          document_cursor INTEGER NOT NULL DEFAULT 0,ledger_cursor INTEGER NOT NULL DEFAULT 0,
          created_at INTEGER NOT NULL,next_attempt INTEGER NOT NULL DEFAULT 0,attempts INTEGER NOT NULL DEFAULT 0,completed_at INTEGER,
          CHECK((bot_id IS NULL) != (group_id IS NULL))) STRICT;
        CREATE INDEX message_deletion_pending ON message_deletion_jobs(bot_id,created_at) WHERE completed_at IS NULL;
        CREATE TABLE message_forward_receipts(id TEXT PRIMARY KEY,request_hash TEXT NOT NULL) STRICT;`;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 72, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=73")) this.transaction(() => {
      this.db.exec(callRetentionSchema);
      this.insert("schema_migrations", { version: 73, checksum: hash(callRetentionSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=74")) this.transaction(() => {
      this.db.exec(todoInboxSchema);
      this.insert("schema_migrations", { version: 74, checksum: hash(todoInboxSchema), applied_at: now() });
    });
    for (const [version, schema] of [[75, cliSpanSchema], [76, cliTurnSchema], [77, cliSummarySchema], [78, cliSummaryRetrySchema], [79, cliSummaryFailureKindsSchema], [80, cliWorktreeAliasesSchema], [81, memoryClassSchema], [82, memoryCleanupSchema], [83, memoryAlertSchema], [84, nexagentMemorySchema], [85, dropAdapterSchema], [86, memoryFallbackSchema]] as const) {
      if (!this.get("SELECT version FROM schema_migrations WHERE version=?", version)) this.transaction(() => {
        if (version === 85 && this.get(adapterActivitySql)) {
          throw new Error("迁移 85 已停止，检测到外部记忆引擎的活动记录。请先核对外部数据和待清理请求，再迁移。");
        }
        this.db.exec(schema);
        this.insert("schema_migrations", { version, checksum: hash(schema), applied_at: now() });
      });
    }
    if (!this.get("SELECT version FROM schema_migrations WHERE version=87")) this.transaction(() => {
      const schema = `ALTER TABLE devices ADD COLUMN machine_id TEXT;
        CREATE UNIQUE INDEX IF NOT EXISTS devices_machine ON devices(workspace_id, owner_user_id, machine_id) WHERE machine_id IS NOT NULL;`;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 87, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=88")) this.transaction(() => {
      this.db.exec(cliItemsSeqSchema);
      this.insert("schema_migrations", { version: 88, checksum: hash(cliItemsSeqSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=89")) this.transaction(() => {
      // Only the generator's in-progress version may skip invalidation. Once the version row
      // exists, even an in-place redaction of that same document must revoke cached content.
      const schema = `DROP TRIGGER IF EXISTS privacy_memory_content_update;
        CREATE TRIGGER privacy_memory_content_update AFTER UPDATE ON memory_content
        WHEN OLD.content IS NOT NEW.content AND NOT EXISTS (
          SELECT 1 FROM memory_documents d WHERE d.id=NEW.document_id AND d.id GLOB 'nexagent-*'
            AND d.scope='workspace' AND d.status='active'
            AND json_extract(d.source_json,'$.generatedBy')='nexagent-decisions'
            AND NOT EXISTS (SELECT 1 FROM memory_document_versions v WHERE v.document_id=d.id AND v.version=d.version)
            AND (SELECT active FROM memory_privacy_maintenance WHERE id=1)=0
        ) BEGIN UPDATE sync_state SET privacy_epoch=privacy_epoch+1 WHERE id=1; END;`;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 89, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=90")) this.transaction(() => {
      this.db.exec(cliConversationSchema);
      this.insert("schema_migrations", { version: 90, checksum: hash(cliConversationSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=91")) this.transaction(() => {
      const schema = `ALTER TABLE cli_agent_translation_verdicts ADD COLUMN policy_version INTEGER NOT NULL DEFAULT 1;
        ALTER TABLE cli_agent_translation_verdicts ADD COLUMN confidence REAL CHECK(confidence BETWEEN 0 AND 1);
        ALTER TABLE cli_agent_translation_verdicts ADD COLUMN retry_at INTEGER;
        ALTER TABLE cli_agent_translation_verdicts ADD COLUMN selected_parts TEXT NOT NULL DEFAULT '[]';`;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 91, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=92")) this.transaction(() => {
      migratePlushAvatars(this);
      this.insert("schema_migrations", { version: 92, checksum: hash("plush-avatars-v1"), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=93")) this.transaction(() => {
      this.db.exec(memoryLibrarySchema);
      this.insert("schema_migrations", { version: 93, checksum: hash(memoryLibrarySchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=94")) {
      // Expand the platform CHECK while preserving the v18 session, v87 machine identity
      // and the composite key referenced by the grant tables.
      const schema = `CREATE TABLE devices_v94 (
        id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL, name TEXT NOT NULL,
        platform TEXT NOT NULL CHECK (platform IN ('windows','macos','linux','android')),
        protocol_version TEXT NOT NULL, status TEXT NOT NULL CHECK (status IN ('enrolling','bound','revoked')),
        capabilities_json TEXT NOT NULL CHECK (json_valid(capabilities_json)), last_seen_at INTEGER,
        created_at INTEGER NOT NULL, revoked_at INTEGER, version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0),
        session_id TEXT, machine_id TEXT, UNIQUE (id, workspace_id, owner_user_id),
        FOREIGN KEY (workspace_id, owner_user_id) REFERENCES memberships(workspace_id, user_id),
        CHECK ((status = 'revoked') = (revoked_at IS NOT NULL)),
        CHECK (platform != 'android' OR (session_id IS NOT NULL AND machine_id IS NULL))
      ) STRICT;
      INSERT INTO devices_v94 SELECT id,workspace_id,owner_user_id,name,platform,protocol_version,status,
        capabilities_json,last_seen_at,created_at,revoked_at,version,session_id,machine_id FROM devices;
      DROP TABLE devices;
      ALTER TABLE devices_v94 RENAME TO devices;
      CREATE UNIQUE INDEX android_session ON devices(session_id) WHERE platform='android' AND status='bound';`;
      this.db.exec("PRAGMA foreign_keys=OFF");
      try {
        this.transaction(() => {
          const before = this.get("SELECT COUNT(*) n FROM devices")!.n;
          // Dropping the old table also drops its v5 sync triggers and any named indexes.
          const dependents = this.all("SELECT sql FROM sqlite_schema WHERE tbl_name='devices' AND type IN ('index','trigger') AND sql IS NOT NULL");
          this.db.exec(schema);
          for (const { sql } of dependents) this.db.exec(String(sql));
          if (this.get("SELECT COUNT(*) n FROM devices")!.n !== before || this.get("PRAGMA foreign_key_check")) throw new Error("设备表迁移校验失败");
          this.insert("schema_migrations", { version: 94, checksum: hash(schema), applied_at: now() });
        });
      } finally {
        this.db.exec("PRAGMA foreign_keys=ON");
      }
    }
    this.db.exec("PRAGMA secure_delete=ON;");
    if (!this.get("SELECT version FROM schema_migrations WHERE version=95")) this.transaction(() => {
      // Older explicit choices were made against the then-default connection. Empty means follow automatically.
      const schema = `ALTER TABLE workspace_memory_settings ADD COLUMN model_connection_id TEXT;
        ALTER TABLE workspace_memory_settings ADD COLUMN fallback_connection_id TEXT;`;
      const backfill = `UPDATE workspace_memory_settings SET
          model_connection_id=CASE WHEN model<>'' THEN ? END,
          fallback_connection_id=CASE WHEN fallback_model<>'' THEN ? END WHERE id=1;`;
      const connection = this.defaultConnection()?.id ?? null;
      this.db.exec(schema);
      this.run(backfill, connection, connection);
      this.insert("schema_migrations", { version: 95, checksum: hash(schema + backfill), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=96")) {
      this.db.exec("PRAGMA foreign_keys=OFF");
      try {
        this.transaction(() => {
          applyUnifiedMemorySchema(this.db);
          if (this.get("PRAGMA foreign_key_check")) throw new Error("统一记忆与知识库迁移外键校验失败");
          this.insert("schema_migrations", { version: 96, checksum: hash(unifiedMemorySchemaSql + memoryVectorsV96Sql), applied_at: now() });
        });
      } finally {
        this.db.exec("PRAGMA foreign_keys=ON");
      }
    }
    if (!this.get("SELECT version FROM schema_migrations WHERE version=97")) this.transaction(() => {
      this.db.exec(todoAttachmentsSchema);
      this.insert("schema_migrations", { version: 97, checksum: hash(todoAttachmentsSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=98")) this.transaction(() => {
      this.db.exec(botLinkSchema);
      this.insert("schema_migrations", { version: 98, checksum: hash(botLinkSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=99")) this.transaction(() => {
      this.db.exec(cliAttentionSchema);
      this.insert("schema_migrations", { version: 99, checksum: hash(cliAttentionSchema), applied_at: now() });
    });
    // Published 100/101 are session ordering and multi-account handoffs. Some preview
    // databases already recorded those numbers for the PR #33 repair and dispatch
    // checks instead. Preserve their history and fill in missing DDL in 105.
    // Main reserves 102 for APNs, 103 for the PR #33 repair, and 104 for dispatch evidence.
    const sortSchema = `ALTER TABLE cli_agent_sessions ADD COLUMN created_at INTEGER;
        ALTER TABLE cli_agent_sessions ADD COLUMN sort_order REAL;`;
    // These schemas use one ADD COLUMN per line and IF NOT EXISTS on all other
    // objects. SQLite has no ADD COLUMN IF NOT EXISTS. Never rebuild populated tables.
    const applyCliAdditions = (schema: string) => {
      const sql = schema.replace(/^[ \t]*ALTER TABLE (\w+) ADD COLUMN (\w+) [^;\n]+;/gm,
        (statement, table: string, column: string) =>
          this.get("SELECT 1 FROM pragma_table_info(?) WHERE name=?", table, column) ? "" : statement);
      if (sql.trim()) this.db.exec(sql);
    };
    if (!this.get("SELECT version FROM schema_migrations WHERE version=100")) this.transaction(() => {
      applyCliAdditions(sortSchema);
      this.insert("schema_migrations", { version: 100, checksum: hash(sortSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=101")) this.transaction(() => {
      applyCliAdditions(cliAccountsAndSegmentsSchema);
      this.insert("schema_migrations", { version: 101, checksum: hash(cliAccountsAndSegmentsSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=102")) this.transaction(() => {
      const schema = `CREATE TABLE apns_devices (
        token_hash TEXT PRIMARY KEY, token_ciphertext TEXT NOT NULL,
        workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL,
        session_id TEXT NOT NULL REFERENCES user_sessions(id) ON DELETE CASCADE,
        device_id TEXT NOT NULL, platform TEXT NOT NULL CHECK(platform='ios'),
        environment TEXT NOT NULL CHECK(environment IN ('sandbox','production')), bundle_id TEXT NOT NULL,
        cli_enabled INTEGER NOT NULL, reply_bot_ids TEXT NOT NULL CHECK(json_valid(reply_bot_ids)),
        created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, last_error TEXT, retry_after INTEGER NOT NULL DEFAULT 0,
        UNIQUE(workspace_id, owner_user_id, device_id, bundle_id, environment)
      ) STRICT;
      CREATE TRIGGER apns_revoke AFTER UPDATE OF revoked_at ON user_sessions WHEN NEW.revoked_at IS NOT NULL
        BEGIN DELETE FROM apns_devices WHERE session_id=NEW.id; END;`;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 102, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=103")) this.transaction(() => {
      // Compensation migration for databases that ran pre-merge PR #33 (where 97=BotLink, 98=Attention
      // and bot_cli_dispatches lacked prompt_hash/delivery_task_id/delivery_attempts). On normally upgraded
      // databases every object below already exists, so this runs as a no-op.
      const hasObject = (type: "table" | "index" | "trigger", name: string) =>
        Boolean(this.get("SELECT 1 FROM sqlite_master WHERE type=? AND name=?", type, name));
      if (!hasObject("table", "todo_attachments")) {
        this.db.exec(todoAttachmentsSchema);
      } else {
        if (!hasObject("index", "todo_attachments_attachment")) {
          this.db.exec("CREATE INDEX todo_attachments_attachment ON todo_attachments(attachment_id);");
        }
        for (const op of ["INSERT", "UPDATE", "DELETE"]) {
          const trigger = `sync_todo_attachments_${op}`;
          if (!hasObject("trigger", trigger)) {
            this.db.exec(`CREATE TRIGGER ${trigger} AFTER ${op} ON todo_attachments BEGIN INSERT INTO sync_events(kind,created_at) VALUES('state',CAST(unixepoch('subsec')*1000 AS INTEGER)); END;`);
          }
        }
      }
      const botLinkTables = ["bot_projects", "bot_cli_sessions", "bot_cli_dispatches"];
      const botLinkIndexes = [
        "bot_projects_bot",
        "bot_cli_sessions_bot",
        "bot_cli_dispatches_active",
        "bot_cli_dispatches_bot",
        "bot_cli_dispatches_session",
      ];
      if (botLinkTables.some((t) => !hasObject("table", t)) || botLinkIndexes.some((idx) => !hasObject("index", idx))) {
        this.db.exec(botLinkSchema);
      }
      const dispatchCols = new Set(
        this.all("PRAGMA table_info(bot_cli_dispatches)").map((col) => String(col.name)),
      );
      if (!dispatchCols.has("prompt_hash")) {
        this.db.exec("ALTER TABLE bot_cli_dispatches ADD COLUMN prompt_hash TEXT;");
      }
      if (!dispatchCols.has("delivery_task_id")) {
        this.db.exec("ALTER TABLE bot_cli_dispatches ADD COLUMN delivery_task_id TEXT;");
      }
      if (!dispatchCols.has("delivery_attempts")) {
        this.db.exec("ALTER TABLE bot_cli_dispatches ADD COLUMN delivery_attempts INTEGER NOT NULL DEFAULT 0;");
      }
      if (
        !hasObject("table", "cli_session_attention")
        || !hasObject("index", "cli_session_attention_scope")
        || !hasObject("index", "cli_agent_ops_session")
      ) {
        this.db.exec(cliAttentionSchema);
      }
      this.insert("schema_migrations", { version: 103, checksum: hash("v103-reconcile-pr33-migrations"), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=104")) this.transaction(() => {
      const schema = `ALTER TABLE cli_team_dispatches ADD COLUMN followup_spec TEXT;
        ALTER TABLE bot_cli_dispatches ADD COLUMN git_base TEXT;`;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 104, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=105")) this.transaction(() => {
      applyCliAdditions(sortSchema);
      applyCliAdditions(cliAccountsAndSegmentsSchema);
      applyCliAdditions(dispatchChecksSchema);
      this.insert("schema_migrations", {
        version: 105, checksum: hash(sortSchema + cliAccountsAndSegmentsSchema + dispatchChecksSchema), applied_at: now(),
      });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=106")) this.transaction(() => {
      this.db.exec(cliDispatchDefaultsSchema);
      this.insert("schema_migrations", { version: 106, checksum: hash(cliDispatchDefaultsSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=107")) this.transaction(() => {
      this.db.exec(jobArchiveSchema);
      this.insert("schema_migrations", { version: 107, checksum: hash(jobArchiveSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=108")) this.transaction(() => {
      this.db.exec(cliNextStepSchema);
      this.insert("schema_migrations", { version: 108, checksum: hash(cliNextStepSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=109")) this.transaction(() => {
      this.db.exec(cliNextStepUsageSchema);
      this.insert("schema_migrations", { version: 109, checksum: hash(cliNextStepUsageSchema), applied_at: now() });
    });
    const activityTokenSchema = `ALTER TABLE apns_devices ADD COLUMN activity_token TEXT;
        ALTER TABLE apns_devices ADD COLUMN activity_hash TEXT;`;
    const activityBotSchema = "ALTER TABLE apns_devices ADD COLUMN activity_bot_enabled INTEGER NOT NULL DEFAULT 0;";
    // Preview databases used 110/111 for APNs. Only move exact DDL matches, before checking main's migration IDs.
    for (const [preview, version, schema] of [[110, 112, activityTokenSchema], [111, 113, activityBotSchema]] as const) {
      const checksum = hash(schema);
      if (this.get("SELECT 1 FROM schema_migrations WHERE version=? AND checksum=?", preview, checksum)) {
        this.run("UPDATE schema_migrations SET version=? WHERE version=? AND checksum=?", version, preview, checksum);
      }
    }
    if (!this.get("SELECT version FROM schema_migrations WHERE version=111")) this.transaction(() => {
      const schema = `CREATE TABLE cli_agent_pastes (
        op_id TEXT PRIMARY KEY, session_key TEXT NOT NULL, sent_at INTEGER NOT NULL,
        item_id TEXT, layout TEXT NOT NULL, UNIQUE(session_key, item_id)
      ) STRICT;
      CREATE INDEX cli_agent_pending_pastes ON cli_agent_pastes(session_key, sent_at) WHERE item_id IS NULL;`;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 111, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=112")) this.transaction(() => {
      applyCliAdditions(activityTokenSchema);
      this.insert("schema_migrations", { version: 112, checksum: hash(activityTokenSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=113")) this.transaction(() => {
      applyCliAdditions(activityBotSchema);
      this.insert("schema_migrations", { version: 113, checksum: hash(activityBotSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=114")) this.transaction(() => {
      const schema = `
        CREATE TABLE IF NOT EXISTS auto_approval_settings (
          id INTEGER PRIMARY KEY CHECK(id=1), enabled INTEGER NOT NULL CHECK(enabled IN (0,1)),
          connection_id TEXT, model TEXT, script TEXT NOT NULL, version INTEGER NOT NULL
        ) STRICT;
        CREATE TABLE IF NOT EXISTS auto_approval_log (
          id INTEGER PRIMARY KEY, source TEXT NOT NULL, request_id TEXT NOT NULL, created_at INTEGER NOT NULL,
          body TEXT NOT NULL, UNIQUE(source,request_id)
        ) STRICT;
        CREATE TABLE IF NOT EXISTS auto_approval_usage (
          id TEXT PRIMARY KEY, purpose TEXT NOT NULL, model TEXT NOT NULL, status TEXT NOT NULL,
          reserved_tokens INTEGER NOT NULL, input_tokens INTEGER, output_tokens INTEGER,
          cache_read INTEGER, cache_write INTEGER, created_at INTEGER NOT NULL, finished_at INTEGER
        ) STRICT;`;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 114, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=115")) this.transaction(() => {
      // Allow reconciled-unknown device calls to coexist with conflict-free reads (S1.07)
      // and multi-page unknown call reconciliation (S1.16) while enforcing at most one
      // active delivered/running call per device.
      const schema = `
        DROP INDEX IF EXISTS device_calls_one_inflight;
        CREATE UNIQUE INDEX device_calls_one_inflight ON device_calls(device_id) WHERE status IN ('delivered','running');
      `;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 115, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=116")) this.transaction(() => {
      this.db.exec(cliTeamCallReceiptsSchema);
      this.insert("schema_migrations", { version: 116, checksum: hash(cliTeamCallReceiptsSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=117")) this.transaction(() => {
      const schema = `ALTER TABLE users ADD COLUMN nickname TEXT;
        ALTER TABLE users ADD COLUMN email TEXT;
        CREATE TABLE IF NOT EXISTS user_nickname_changes (
          id TEXT PRIMARY KEY,
          user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
          nickname TEXT NOT NULL,
          changed_at INTEGER NOT NULL
        ) STRICT;
        CREATE INDEX IF NOT EXISTS user_nickname_changes_user_time ON user_nickname_changes(user_id, changed_at);
        CREATE TRIGGER IF NOT EXISTS sync_users_UPDATE AFTER UPDATE OF display_name, nickname ON users
        BEGIN INSERT INTO sync_events(kind,created_at) VALUES('state',CAST(unixepoch('subsec')*1000 AS INTEGER)); END;`;
      applyCliAdditions(schema);
      for (const row of this.all("SELECT id, display_name, nickname, email FROM users")) {
        if (typeof row.nickname === "string" && row.nickname.trim()) continue;
        const rawDisplay = typeof row.display_name === "string" ? row.display_name.trim() : "";
        const rawEmail = typeof row.email === "string" && looksLikeEmail(row.email) ? row.email.trim() : undefined;
        const email = rawEmail ?? (looksLikeEmail(rawDisplay) ? rawDisplay : undefined);
        if (looksLikeEmail(rawDisplay)) {
          const derived = defaultNicknameFromIdentity({ displayName: rawDisplay, email });
          this.run("UPDATE users SET display_name=?, email=COALESCE(email, ?), version=version+1 WHERE id=?", derived, email ?? null, row.id);
        } else if (!rawDisplay) {
          const derived = defaultNicknameFromIdentity({ displayName: rawDisplay, email });
          this.run("UPDATE users SET display_name=?, version=version+1 WHERE id=?", derived, row.id);
        }
      }
      this.insert("schema_migrations", { version: 117, checksum: hash(schema), applied_at: now() });
    });
    const apnsPreferenceSchema = `ALTER TABLE apns_devices ADD COLUMN alerts_enabled INTEGER NOT NULL DEFAULT 1;
      ALTER TABLE apns_devices ADD COLUMN reply_all_bots INTEGER NOT NULL DEFAULT 0;
      ALTER TABLE apns_devices ADD COLUMN muted_bot_ids TEXT NOT NULL DEFAULT '[]';
      ALTER TABLE apns_devices ADD COLUMN activity_cli_enabled INTEGER NOT NULL DEFAULT 0;`;
    const apnsPreferenceColumns = ["alerts_enabled", "reply_all_bots", "muted_bot_ids", "activity_cli_enabled"];
    const apnsPreferencesReady = apnsPreferenceColumns.every(column =>
      this.get("SELECT 1 FROM pragma_table_info(?) WHERE name=?", "apns_devices", column));
    if (!this.get("SELECT version FROM schema_migrations WHERE version=118") || !apnsPreferencesReady) this.transaction(() => {
      applyCliAdditions(apnsPreferenceSchema);
      this.run("UPDATE apns_devices SET activity_cli_enabled = cli_enabled");
      if (!this.get("SELECT version FROM schema_migrations WHERE version=118")) {
        this.insert("schema_migrations", { version: 118, checksum: hash(apnsPreferenceSchema), applied_at: now() });
      }
    });
    const mobileSeenSchema = "ALTER TABLE cli_session_attention ADD COLUMN mobile_seen_at INTEGER NOT NULL DEFAULT 0;";
    const mobileSeenReady = Boolean(this.get("SELECT 1 FROM pragma_table_info('cli_session_attention') WHERE name='mobile_seen_at'"));
    if (!this.get("SELECT version FROM schema_migrations WHERE version=119") || !mobileSeenReady) this.transaction(() => {
      if (!mobileSeenReady) {
        applyCliAdditions(mobileSeenSchema);
        // Existing seen sessions must not replay stale mobile notifications after upgrade.
        this.run("UPDATE cli_session_attention SET mobile_seen_at = seen_at");
      }
      if (!this.get("SELECT version FROM schema_migrations WHERE version=119")) {
        this.insert("schema_migrations", { version: 119, checksum: hash(mobileSeenSchema), applied_at: now() });
      }
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=120")) this.transaction(() => {
      this.db.exec(externalBotSchema);
      this.insert("schema_migrations", { version: 120, checksum: hash(externalBotSchema), applied_at: now() });
    });
    const signalReady = Boolean(this.get("SELECT 1 FROM pragma_table_info('external_bots') WHERE name='signal_key_hash'"));
    if (!this.get("SELECT version FROM schema_migrations WHERE version=121") || !signalReady) this.transaction(() => {
      if (!signalReady) this.db.exec(externalBotSignalMigration);
      if (!this.get("SELECT version FROM schema_migrations WHERE version=121")) {
        this.insert("schema_migrations", { version: 121, checksum: hash(externalBotSignalMigration), applied_at: now() });
      }
    });
    const dotPlatformReady = String(this.get("SELECT sql FROM sqlite_schema WHERE type='table' AND name='external_bots'")?.sql ?? "").includes("'dot'");
    if (!this.get("SELECT version FROM schema_migrations WHERE version=122") || !dotPlatformReady) {
      this.db.exec("PRAGMA foreign_keys=OFF");
      try {
        this.transaction(() => {
          if (!dotPlatformReady) {
            const beforeBots = Number(this.get("SELECT COUNT(*) n FROM external_bots")?.n ?? 0);
            const beforeCodes = Number(this.get("SELECT COUNT(*) n FROM external_bot_pairing_codes")?.n ?? 0);
            this.db.exec(externalBotDotPlatformMigration);
            const afterBots = Number(this.get("SELECT COUNT(*) n FROM external_bots")?.n ?? 0);
            const afterCodes = Number(this.get("SELECT COUNT(*) n FROM external_bot_pairing_codes")?.n ?? 0);
            if (beforeBots !== afterBots || beforeCodes !== afterCodes) {
              throw new Error(`external_bots v122 rebuild lost rows (${beforeBots}->${afterBots}, ${beforeCodes}->${afterCodes})`);
            }
            if (this.get("PRAGMA foreign_key_check")) throw new Error("external_bots v122 foreign key check failed");
          }
          if (!this.get("SELECT version FROM schema_migrations WHERE version=122")) {
            this.insert("schema_migrations", { version: 122, checksum: hash(externalBotDotPlatformMigration), applied_at: now() });
          }
        });
      } finally {
        this.db.exec("PRAGMA foreign_keys=ON");
      }
    }
    // Two features merged with the number 122: a database that took it from the platform rebuild above never got the share table.
    // Once migration 138 retires memory_document_shares in favor of access_level, never recreate the legacy table.
    const accessLevelMigrated = Boolean(this.get("SELECT version FROM schema_migrations WHERE version=138"));
    const sharesReady = accessLevelMigrated || Boolean(this.get("SELECT 1 FROM sqlite_schema WHERE type='table' AND name='memory_document_shares'"));
    if (!this.get("SELECT version FROM schema_migrations WHERE version=123") || !sharesReady) this.transaction(() => {
      if (!accessLevelMigrated) this.db.exec(memorySharesSchema);
      if (!this.get("SELECT version FROM schema_migrations WHERE version=123")) {
        this.insert("schema_migrations", { version: 123, checksum: hash(memorySharesSchema), applied_at: now() });
      }
    });
    const routineRetryReady =
      String(this.get("SELECT sql FROM sqlite_schema WHERE type='table' AND name='routine_occurrences'")?.sql ?? "").includes("'retrying'") &&
      Boolean(this.get("SELECT 1 FROM sqlite_schema WHERE type='table' AND name='routine_occurrence_attempts'"));
    if (!this.get("SELECT version FROM schema_migrations WHERE version=124") || !routineRetryReady) {
      this.db.exec("PRAGMA foreign_keys=OFF");
      try {
        this.transaction(() => {
          if (!routineRetryReady) {
            const beforeOccurrences = Number(this.get("SELECT COUNT(*) n FROM routine_occurrences")?.n ?? 0);
            this.db.exec(routineRetrySchema);
            const afterOccurrences = Number(this.get("SELECT COUNT(*) n FROM routine_occurrences")?.n ?? 0);
            if (beforeOccurrences !== afterOccurrences) {
              throw new Error(`routine_occurrences v124 rebuild lost rows (${beforeOccurrences}->${afterOccurrences})`);
            }
            if (this.get("PRAGMA foreign_key_check")) throw new Error("routine_occurrences v124 foreign key check failed");
          }
          if (!this.get("SELECT version FROM schema_migrations WHERE version=124")) {
            this.insert("schema_migrations", { version: 124, checksum: hash(routineRetrySchema), applied_at: now() });
          }
        });
      } finally {
        this.db.exec("PRAGMA foreign_keys=ON");
      }
    }
    // Merged as a second 123, so a database that took 123 from the share table above never got the column.
    const apnsAppearanceSchema = "ALTER TABLE apns_devices ADD COLUMN appearance TEXT NOT NULL DEFAULT 'system' CHECK (appearance IN ('system','light','dark'));";
    const apnsAppearanceReady = Boolean(this.get("SELECT 1 FROM pragma_table_info('apns_devices') WHERE name='appearance'"));
    if (!this.get("SELECT version FROM schema_migrations WHERE version=125") || !apnsAppearanceReady) this.transaction(() => {
      applyCliAdditions(apnsAppearanceSchema);
      if (!this.get("SELECT version FROM schema_migrations WHERE version=125")) {
        this.insert("schema_migrations", { version: 125, checksum: hash(apnsAppearanceSchema), applied_at: now() });
      }
    });
    const mattersReady = Boolean(this.get("SELECT 1 FROM sqlite_schema WHERE type='table' AND name='matter_pages'"));
    if (!this.get("SELECT version FROM schema_migrations WHERE version=126") || !mattersReady) this.transaction(() => {
      this.db.exec(matterSchema);
      if (!this.get("SELECT version FROM schema_migrations WHERE version=126")) {
        this.insert("schema_migrations", { version: 126, checksum: hash(matterSchema), applied_at: now() });
      }
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=127")) this.transaction(() => {
      // Automatic matter upkeep is not a privacy change: raising the epoch makes every open client
      // drop its history and rebuild. As in 89, only the version being written is exempt, so manual
      // edits, redactions and deletions still revoke cached content.
      const schema = `DROP TRIGGER IF EXISTS privacy_memory_content_update;
        CREATE TRIGGER privacy_memory_content_update AFTER UPDATE ON memory_content
        WHEN OLD.content IS NOT NEW.content AND NOT EXISTS (
          SELECT 1 FROM memory_documents d WHERE d.id=NEW.document_id
            AND d.scope='workspace' AND d.status='active'
            AND ((d.id GLOB 'nexagent-*' AND json_extract(d.source_json,'$.generatedBy')='nexagent-decisions')
              OR (json_extract(d.source_json,'$.actor')='nexagent-matters'
                AND EXISTS (SELECT 1 FROM matter_pages p WHERE p.document_id=d.id)))
            AND NOT EXISTS (SELECT 1 FROM memory_document_versions v WHERE v.document_id=d.id AND v.version=d.version)
            AND (SELECT active FROM memory_privacy_maintenance WHERE id=1)=0
        ) BEGIN UPDATE sync_state SET privacy_epoch=privacy_epoch+1 WHERE id=1; END;`;
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 127, checksum: hash(schema), applied_at: now() });
    });
    const groupLeadReady = !!this.get("SELECT 1 FROM pragma_table_info('native_groups') WHERE name='lead_bot_id'");
    if (!this.get("SELECT version FROM schema_migrations WHERE version=128") || !groupLeadReady) {
      // group_roots is referenced by messages, deliveries and task origins. Rebuild it in place.
      this.db.exec("PRAGMA foreign_keys=OFF");
      try {
        this.transaction(() => {
          if (!groupLeadReady) {
            const count = () => ["group_roots", "group_handoffs"].map((table) => Number(this.get(`SELECT COUNT(*) n FROM ${table}`)?.n ?? 0));
            const before = count();
            this.db.exec(groupLeadSchema);
            const after = count();
            if (before.some((n, i) => n !== after[i])) throw new Error(`group v128 rebuild lost rows (${before} -> ${after})`);
            if (this.get("PRAGMA foreign_key_check")) throw new Error("group_roots v128 foreign key check failed");
          }
          if (!this.get("SELECT version FROM schema_migrations WHERE version=128")) {
            this.insert("schema_migrations", { version: 128, checksum: hash(groupLeadSchema), applied_at: now() });
          }
        });
      } finally {
        this.db.exec("PRAGMA foreign_keys=ON");
      }
    }
    if (!this.get("SELECT version FROM schema_migrations WHERE version=129")) this.transaction(() => {
      // Preserve only the counts already sampled on settlement, never filenames or a transcript.
      const schema = `ALTER TABLE bot_cli_dispatches ADD COLUMN git_changes_json TEXT CHECK (git_changes_json IS NULL OR json_valid(git_changes_json));
        ALTER TABLE cli_team_workers ADD COLUMN git_changes_json TEXT CHECK (git_changes_json IS NULL OR json_valid(git_changes_json));
        CREATE INDEX IF NOT EXISTS bot_dispatch_open ON bot_cli_dispatches(updated_at) WHERE status IN ('running','reviewing','needs_user');
        CREATE INDEX IF NOT EXISTS bot_dispatch_ended ON bot_cli_dispatches(updated_at) WHERE status IN ('accepted','cancelled');
        CREATE INDEX IF NOT EXISTS bot_dispatch_bot_ended ON bot_cli_dispatches(bot_id,updated_at) WHERE status IN ('accepted','cancelled');`;
      applyCliAdditions(schema);
      this.insert("schema_migrations", { version: 129, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=130")) this.transaction(() => {
      // The external bot that does the background memory work; empty means the memory model does it.
      const schema = "ALTER TABLE workspace_memory_settings ADD COLUMN organizer_bot_id TEXT;";
      this.db.exec(schema);
      this.insert("schema_migrations", { version: 130, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=131")) this.transaction(() => {
      // No row means the original, ungated acceptance policy, including all in-flight legacy tasks.
      const schema = `CREATE TABLE IF NOT EXISTS cli_team_reviews (
        run_id TEXT NOT NULL REFERENCES cli_team_runs(id),
        implementer TEXT PRIMARY KEY REFERENCES cli_team_workers(id),
        reviewer TEXT NOT NULL UNIQUE REFERENCES cli_team_workers(id),
        phase TEXT NOT NULL CHECK (phase IN ('waiting','implementing','reviewing','fixing','accepted','needs_decision','failed','cancelled')),
        round INTEGER NOT NULL DEFAULT 0,
        max_rounds INTEGER NOT NULL,
        extensions INTEGER NOT NULL DEFAULT 0 CHECK (extensions BETWEEN 0 AND 2),
        action TEXT CHECK (action IN ('baseline','review','recheck','fix')),
        implementer_inputs INTEGER NOT NULL DEFAULT 0,
        decision_id TEXT,
        pending_phase TEXT CHECK (pending_phase IN ('waiting','implementing','fixing')),
        decision_kind TEXT CHECK (decision_kind IN ('fail','error')),
        decision_reason TEXT,
        decision_version_json TEXT,
        version_json TEXT,
        stalled_at INTEGER,
        updated_at INTEGER NOT NULL
      ) STRICT;
      CREATE INDEX IF NOT EXISTS cli_team_reviews_run ON cli_team_reviews(run_id,phase);
      ALTER TABLE cli_team_workers ADD COLUMN review_replaced_by TEXT REFERENCES cli_team_workers(id);
      ALTER TABLE cli_team_dispatches ADD COLUMN review_result TEXT;
      ALTER TABLE cli_team_mail ADD COLUMN delivery_request_id TEXT;
      CREATE INDEX IF NOT EXISTS cli_team_mail_delivery ON cli_team_mail(delivery_request_id) WHERE delivery_request_id IS NOT NULL;`;
      applyCliAdditions(schema);
      this.insert("schema_migrations", { version: 131, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=132")) this.transaction(() => {
      this.db.exec(groupDispatchSchema);
      this.insert("schema_migrations", { version: 132, checksum: hash(groupDispatchSchema), applied_at: now() });
    });
    const accountApiReady = this.get("SELECT COUNT(*) n FROM pragma_table_info('cli_agent_accounts') WHERE name IN ('api_json','team')")?.n === 2;
    if (!this.get("SELECT version FROM schema_migrations WHERE version=133") || !accountApiReady) this.transaction(() => {
      applyCliAdditions(cliAccountApiSchema);
      if (!this.get("SELECT version FROM schema_migrations WHERE version=133")) {
        this.insert("schema_migrations", { version: 133, checksum: hash(cliAccountApiSchema), applied_at: now() });
      }
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=134")) this.transaction(() => {
      applyCliAdditions(matterProjectSchema);
      this.insert("schema_migrations", { version: 134, checksum: hash(matterProjectSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=135")) this.transaction(() => {
      this.db.exec(noteItemsSchema);
      if (this.get("SELECT name FROM sqlite_master WHERE type='table' AND name='conversation_working_notes'")) {
        for (const note of this.all("SELECT * FROM conversation_working_notes")) {
          const raw = String(note.content ?? "").trim();
          if (!raw) continue;
          const ts = Number(note.updated_at) || now();
          this.run(
            "INSERT OR IGNORE INTO conversation_note_items(conversation_id,id,seq,bot_id,kind,text,source,task_id,created_at,updated_at,deleted_at,delete_reason,deleted_by_task_id,delete_source) VALUES(?,?,?,?,?,?,?,?,?,?,NULL,NULL,NULL,NULL)",
            note.conversation_id,
            "f1",
            1,
            note.bot_id,
            "fact",
            `${LEGACY_NOTE_PREFIX}\n${raw}`,
            null,
            note.task_id,
            ts,
            ts,
          );
          this.run(
            "INSERT INTO conversation_note_counters(conversation_id,bot_id,next_seq) VALUES(?,?,2) ON CONFLICT(conversation_id) DO UPDATE SET next_seq=MAX(next_seq,2)",
            note.conversation_id,
            note.bot_id,
          );
        }
        this.db.exec("DROP TABLE IF EXISTS conversation_working_notes;");
      }
      if (!this.get("SELECT 1 FROM pragma_table_info('agent_job_reports') WHERE name='detail'")) this.db.exec("ALTER TABLE agent_job_reports ADD COLUMN detail TEXT;");
      this.insert("schema_migrations", { version: 135, checksum: hash(noteItemsSchema + "agent_job_reports.detail"), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=136")) {
      this.db.exec("PRAGMA foreign_keys=OFF");
      try {
        this.transaction(() => {
          this.db.exec(handoverSchema);
          const sql = String(this.get("SELECT sql FROM sqlite_schema WHERE type='table' AND name='maintenance_runs'")?.sql ?? "");
          if (sql && !sql.includes("'prepare'")) {
            const before = Number(this.get("SELECT COUNT(*) n FROM maintenance_runs")?.n ?? 0);
            this.db.exec(maintenanceRunsV136Schema);
            const after = Number(this.get("SELECT COUNT(*) n FROM maintenance_runs")?.n ?? 0);
            if (before !== after) throw new Error(`maintenance_runs v136 rebuild lost rows (${before}->${after})`);
          }
          if (this.get("PRAGMA foreign_key_check")) throw new Error("交接说明表迁移外键校验失败");
          this.insert("schema_migrations", { version: 136, checksum: hash(handoverSchema + maintenanceRunsV136Schema), applied_at: now() });
        });
      } finally {
        this.db.exec("PRAGMA foreign_keys=ON");
      }
    }
    if (!this.get("SELECT version FROM schema_migrations WHERE version=137")) this.transaction(() => {
      this.db.exec(documentChunksSchema);
      this.insert("schema_migrations", { version: 137, checksum: hash(documentChunksSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=138")) this.transaction(() => {
      applyDocumentAccessMigration(this.db);
      this.insert("schema_migrations", { version: 138, checksum: hash(documentAccessMigrationSql), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=139")) this.transaction(() => {
      const schema = `
        ALTER TABLE bot_cli_dispatches ADD COLUMN question_id TEXT;
        ALTER TABLE bot_cli_dispatches ADD COLUMN options_json TEXT;
        ALTER TABLE bot_cli_dispatches ADD COLUMN answered_id TEXT;
        ALTER TABLE bot_cli_dispatches ADD COLUMN answer_text TEXT;
        ALTER TABLE bot_cli_dispatches ADD COLUMN answer_at INTEGER;
        ALTER TABLE bot_cli_dispatches ADD COLUMN answer_ref TEXT;
        ALTER TABLE bot_cli_dispatches ADD COLUMN relay_json TEXT;
        ALTER TABLE bot_cli_dispatches ADD COLUMN result_at INTEGER;
        ALTER TABLE cli_team_workers ADD COLUMN progress_note TEXT;
        ALTER TABLE cli_team_workers ADD COLUMN progress_at INTEGER;`;
      applyCliAdditions(schema);
      this.insert("schema_migrations", { version: 139, checksum: hash(schema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=140")) this.transaction(() => {
      this.db.exec(jobSplitSchema);
      this.insert("schema_migrations", { version: 140, checksum: hash(jobSplitSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=141")) this.transaction(() => {
      this.db.exec(dispatchShotsSchema);
      this.insert("schema_migrations", { version: 141, checksum: hash(dispatchShotsSchema), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=142")) this.transaction(() => {
      // Move only the old top setting and open runs at that ceiling. Keep
      // historical limits, lower preferences and future explicit choices of 10.
      const upgrade = `
        UPDATE cli_team_settings SET settings_json=json_set(settings_json,'$.maxWorkers',20)
        WHERE json_valid(settings_json) AND json_extract(settings_json,'$.maxWorkers')=10;
        UPDATE cli_team_runs SET limits_json=json_set(limits_json,'$.maxWorkers',20)
        WHERE status IN ('active','paused') AND json_valid(limits_json) AND json_extract(limits_json,'$.maxWorkers')=10;`;
      this.db.exec(upgrade);
      this.insert("schema_migrations", { version: 142, checksum: hash(upgrade), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=143")) this.transaction(() => {
      // Runs snapshot their limits. Keep the message history, including the current hour's usage.
      const upgrade = `
        CREATE INDEX IF NOT EXISTS cli_team_mail_run_time ON cli_team_mail(run_id, created_at);
        UPDATE cli_team_runs SET limits_json=json_set(limits_json,'$.mailPerHour',1000),
          limit_hit=CASE WHEN limit_hit='已达到每小时协作消息上限（60 条）' THEN NULL ELSE limit_hit END
        WHERE status IN ('active','paused') AND json_valid(limits_json)
          AND json_extract(limits_json,'$.mailPerHour')=60;`;
      this.db.exec(upgrade);
      this.insert("schema_migrations", { version: 143, checksum: hash(upgrade), applied_at: now() });
    });
    if (!this.get("SELECT version FROM schema_migrations WHERE version=145")) this.transaction(() => {
      const schema = `
        ALTER TABLE cli_team_workers ADD COLUMN stop_json TEXT CHECK (stop_json IS NULL OR json_valid(stop_json));
        CREATE TABLE IF NOT EXISTS cli_team_handoffs (
          request_id TEXT PRIMARY KEY,
          run_id TEXT NOT NULL REFERENCES cli_team_runs(id),
          old_worker_id TEXT NOT NULL REFERENCES cli_team_workers(id),
          new_worker_id TEXT NOT NULL REFERENCES cli_team_workers(id),
          created_at INTEGER NOT NULL
        ) STRICT;
        CREATE INDEX IF NOT EXISTS cli_team_handoffs_run ON cli_team_handoffs(run_id, created_at);
      `;
      applyCliAdditions(schema);
      this.insert("schema_migrations", { version: 145, checksum: hash(schema), applied_at: now() });
    });
  }
  // In-flight reviews must become visible to the owner again after a Core restart.
  readonly reviewingApprovals = new Set<string>();
  approvalHint(source: string, requestId: string): string | undefined {
    const row = this.get("SELECT body FROM auto_approval_log WHERE source=? AND request_id=?", source, requestId);
    if (!row) return;
    const review = JSON.parse(this.decrypt(String(row.body)));
    return review.decision === "ask" ? review.reason : undefined;

  }
  scope() { return { workspace_id: this.workspace, owner_user_id: this.owner }; }
  get(sql: string, ...args: SQLInputValue[]): Row | undefined { return this.db.prepare(sql).get(...args) as Row | undefined; }
  all(sql: string, ...args: SQLInputValue[]): Row[] { return this.db.prepare(sql).all(...args) as Row[]; }
  run(sql: string, ...args: SQLInputValue[]) { return this.db.prepare(sql).run(...args); }
  private bookkeepingChanges = 0;
  get totalChanges() { return Number(this.get('SELECT total_changes() AS n')!.n); }
  /** Writes on this connection excluding idle background bookkeeping (e.g. next_attempt heartbeats). */
  get contentChanges() { return this.totalChanges - this.bookkeepingChanges; }
  noteBookkeepingChanges(delta: number) { if (delta > 0) this.bookkeepingChanges += delta; }
  insert(table: string, data: Record<string, SQLInputValue>) {
    const fields = Object.keys(data);
    this.run(`INSERT INTO ${table}(${fields.join(",")}) VALUES(${fields.map(() => "?").join(",")})`, ...Object.values(data));
  }
  transaction<T>(fn: () => T): T {
    if (this.commitActions) return fn();
    this.db.exec("BEGIN IMMEDIATE");
    const actions: (() => void)[] = [];
    this.commitActions = actions;
    let result: T;
    try { result = fn(); this.db.exec("COMMIT"); } catch (error) { this.db.exec("ROLLBACK"); throw error; } finally { this.commitActions = undefined; }
    // The write is durable. A notification failure must neither invite a retry
    // of the committed write nor suppress other notifications.
    for (const action of actions) {
      try { action(); }
      catch (error) { console.warn("After-commit notification failed", error instanceof Error ? error.name : "Unknown error"); }
    }
    return result;
  }
  /** Nested writes share the outer commit. A rollback discards their notifications. */
  afterCommit(action: () => void) {
    if (this.commitActions) this.commitActions.push(action);
    else action();
  }
  encrypt(secret: string): string {
    const iv = randomBytes(12), cipher = createCipheriv("aes-256-gcm", this.key, iv);
    return Buffer.concat([iv, cipher.update(secret, "utf8"), cipher.final(), cipher.getAuthTag()]).toString("base64");
  }
  decrypt(value: string): string {
    const buffer = Buffer.from(value, "base64"), decipher = createDecipheriv("aes-256-gcm", this.key, buffer.subarray(0, 12));
    decipher.setAuthTag(buffer.subarray(-16));
    return Buffer.concat([decipher.update(buffer.subarray(12, -16)), decipher.final()]).toString("utf8");
  }
  // ── Model providers ("供应商") ──────────────────────────────────────────────────────────────────────────────
  // Several connections may exist; exactly one is the default. The legacy single-connection API (config, /api/config,
  // modelVisibility without a connection, bots/model without connectionId) keeps working against the default one.
  /** The default provider (any status, like the single row was), or undefined before one is configured. */
  defaultConnection(): Row | undefined {
    return this.get("SELECT * FROM model_connections WHERE is_default=1 AND status!='revoked'") ?? this.get("SELECT * FROM model_connections WHERE id='default' AND status!='revoked'");
  }
  /** A provider that has not been removed. */
  connection(connectionId: string): Row | undefined {
    return this.get("SELECT * FROM model_connections WHERE id=? AND status!='revoked'", connectionId);
  }
  connectionRows(): Row[] {
    return this.all("SELECT * FROM model_connections WHERE status!='revoked' ORDER BY is_default DESC,sort_order,created_at,rowid");
  }
  private connectionFor(input: Record<string, unknown>): Row | undefined {
    if (input.connectionId === undefined) return this.defaultConnection();
    const row = this.connection(text(input.connectionId, 100));
    if (!row) throw new Error("供应商不存在或已删除");
    return row;
  }
  config(): Row | undefined {
    const row = this.defaultConnection();
    if (!row) return;
    return { id: row.id, provider_id: row.provider_id, endpoint: row.endpoint, default_model: row.default_model, configured: row.credential_ref && this.get("SELECT id FROM secrets WHERE id=?", row.credential_ref) ? 1 : 0 };
  }
  /** Models a provider offers in pickers (its 启用 models): null means every model its directory lists. */
  modelVisibility(connectionId?: string) {
    const config = connectionId === undefined ? this.defaultConnection() : this.connection(connectionId);
    const row = config && this.get("SELECT models_json,version FROM model_visibility WHERE provider=? AND endpoint=?", config.provider_id, String(config.endpoint).replace(/\/+$/, ""));
    return { models: row?.models_json ? JSON.parse(String(row.models_json)) as string[] : null, version: Number(row?.version ?? 0) };
  }
  /** A provider's image generation models (the default provider without an id); always a list. */
  imageModelSelection(connectionId?: string) {
    const config = connectionId === undefined ? this.defaultConnection() : this.connection(connectionId);
    const row = config && this.get('SELECT models_json,version FROM image_model_selections WHERE provider=? AND endpoint=?', config.provider_id, String(config.endpoint).replace(/\/+$/, ''));
    return { models: row ? JSON.parse(String(row.models_json)) as string[] : [], version: Number(row?.version ?? 0) };
  }
  saveImageModelSelection(input: Record<string, unknown>) {
    // With connectionId: that provider; otherwise (older clients) the default provider, named by its format and address.
    const config = this.connectionFor(input);
    if (!config || (input.connectionId === undefined && (input.provider !== config.provider_id || input.endpoint !== config.endpoint))) throw new Error('模型连接已变化，请重新选择');
    if (config.provider_id !== 'openai') throw new Error('当前模型连接不支持生图');
    if (!Array.isArray(input.models) || input.models.length > 100 || input.models.some(model => typeof model !== 'string' || !model.trim() || model.length > 200)) throw new Error('生图模型选择无效');
    const models = [...new Set((input.models as string[]).map(model => model.trim()))];
    this.transaction(() => {
      const previous = this.imageModelSelection(String(config.id));
      if (input.version !== previous.version) throw new Error('生图模型选择已变化，请刷新');
      this.run('INSERT INTO image_model_selections VALUES(?,?,?,?) ON CONFLICT(provider,endpoint) DO UPDATE SET models_json=excluded.models_json,version=excluded.version', config.provider_id, String(config.endpoint).replace(/\/+$/, ''), JSON.stringify(models), previous.version + 1);
    });
    return this.imageModelSelection(String(config.id));
  }
  saveModelVisibility(input: Record<string, unknown>) {
    const config = this.connectionFor(input);
    const scope = input.connectionId === undefined ? modelLimitScope({ ...input, model: "visibility" }) : modelLimitScope({ provider: config?.provider_id, endpoint: config?.endpoint, model: "visibility" });
    if (!config || config.provider_id !== scope.provider || String(config.endpoint).replace(/\/+$/, "") !== scope.endpoint) throw new Error("模型连接已变化，请重新打开设置");
    if (input.models !== null && (!Array.isArray(input.models) || input.models.length > 10000 || input.models.some(value => typeof value !== "string" || !value.trim() || value.length > 200))) throw new Error("显示模型列表无效");
    const models = input.models === null ? null : [...new Set((input.models as string[]).map(value => value.trim()))];
    this.transaction(() => {
      const previous = this.modelVisibility(String(config.id));
      if (input.version !== previous.version) throw new Error("显示模型已被修改，请重新打开设置");
      this.run("INSERT INTO model_visibility VALUES(?,?,?,?) ON CONFLICT(provider,endpoint) DO UPDATE SET models_json=excluded.models_json,version=excluded.version", scope.provider, scope.endpoint, models === null ? null : JSON.stringify(models), previous.version + 1);
    });
    return this.modelVisibility(String(config.id));
  }
  modelLimitSettings(input: Record<string, unknown>) {
    const scope = modelLimitScope(input);
    const row = this.get("SELECT * FROM model_limit_overrides WHERE provider=? AND endpoint=? AND model=?", scope.provider, scope.endpoint, scope.model);
    const manual: ModelLimitOverrides = { contextWindow: row?.context_window == null ? null : Number(row.context_window), maxOutputTokens: row?.max_output_tokens == null ? null : Number(row.max_output_tokens), contextBudget: row?.context_budget == null ? null : Number(row.context_budget) };
    return this.modelLimits.resolve(scope, manual);
  }
  /** The legacy single-connection form: provider, endpoint, key, default model and its limits, for the default provider. */
  saveConfig(value: Record<string, unknown>) {
    const endpoint = connectionEndpoint(value.endpoint, { allowPrivate: !this.restrictPrivateNetwork }), provider = connectionProvider(value.provider);
    const model = text(value.model, 200);
    const scope = modelLimitScope({ provider, endpoint, model });
    const previous = this.modelLimitSettings(scope).manual;
    const manual = {
      contextWindow: value.contextWindow === undefined ? previous.contextWindow : parseModelLimit(value.contextWindow, "contextWindow"),
      maxOutputTokens: value.maxOutputTokens === undefined ? previous.maxOutputTokens : parseModelLimit(value.maxOutputTokens, "maxOutputTokens"),
      contextBudget: value.contextBudget === undefined ? previous.contextBudget : parseModelLimit(value.contextBudget, "contextBudget"),
    };
    validateModelLimits(this.modelLimits.resolve(scope, manual));
    const current = this.defaultConnection();
    this.transaction(() => {
      this.run("INSERT INTO model_limit_overrides(provider,endpoint,model,context_window,max_output_tokens,context_budget) VALUES(?,?,?,?,?,?) ON CONFLICT(provider,endpoint,model) DO UPDATE SET context_window=excluded.context_window,max_output_tokens=excluded.max_output_tokens,context_budget=excluded.context_budget", scope.provider, scope.endpoint, scope.model, manual.contextWindow, manual.maxOutputTokens, manual.contextBudget);
      const connectionId = this.writeConnection(current, { name: current ? String(current.display_name) : "Default", provider, endpoint, apiKey: value.apiKey, defaultModel: model, enabled: true });
      this.audit("model.configure", "connection", connectionId, { provider, model });
    });
  }
  /** Adds or edits a provider ("供应商"): name, API format, base URL, key (kept when left empty), default model, 启用. */
  saveConnection(value: Record<string, unknown>) {
    const existing = value.id === undefined || value.id === null || value.id === "" ? undefined : this.connection(text(value.id, 100));
    if (value.id && !existing) throw new Error("供应商不存在或已删除");
    if (existing && value.version !== Number(existing.version)) throw new Error("供应商已在其他设备修改，请刷新后再试");
    if (typeof value.name !== "string" || !value.name.trim()) throw new Error("请填写供应商名称");
    const name = text(value.name, 60);
    const enabled = value.enabled !== false;
    if (existing?.is_default && !enabled) throw new Error("默认供应商不能停用，请先把其他供应商设为默认");
    return this.transaction(() => {
      const connectionId = this.writeConnection(existing, { name, provider: connectionProvider(value.provider), endpoint: connectionEndpoint(value.endpoint, { allowPrivate: !this.restrictPrivateNetwork }), apiKey: value.apiKey, defaultModel: value.defaultModel, enabled });
      this.audit(existing ? "model.connection.update" : "model.connection.create", "connection", connectionId, { provider: value.provider, enabled });
      return connectionId;
    });
  }
  private writeConnection(existing: Row | undefined, value: { name: string; provider: string; endpoint: string; apiKey: unknown; defaultModel: unknown; enabled: boolean }) {
    if (!value.name) throw new Error("请填写供应商名称");
    const duplicate = this.get("SELECT display_name FROM model_connections WHERE provider_id=? AND endpoint=? AND status!='revoked' AND id!=?", value.provider, value.endpoint, existing?.id ?? "");
    if (duplicate) throw new Error(`「${duplicate.display_name}」已使用相同的 API 格式和地址`);
    const secret = typeof value.apiKey === "string" && value.apiKey.trim() ? text(value.apiKey.trim(), 8192) : undefined;
    if (!secret && existing?.credential_ref && existing.endpoint !== value.endpoint) {
      throw new Error("更换服务地址后请重新填写 API Key");
    }
    const fresh = !this.defaultConnection();
    // The first provider keeps the legacy id and key slot, so older clients and code paths still find it.
    const connectionId = existing ? String(existing.id) : fresh ? "default" : id();
    const legacy = !existing && fresh ? this.get("SELECT credential_ref FROM model_connections WHERE id='default'") : undefined;
    const credential = existing?.credential_ref ? String(existing.credential_ref) : legacy?.credential_ref ? String(legacy.credential_ref) : connectionId === "default" ? "model-key" : `model-key:${connectionId}`;
    if (!secret && !this.get("SELECT id FROM secrets WHERE id=?", credential)) throw new Error("请配置 API Key");
    const defaultModel = value.defaultModel === undefined ? String(existing?.default_model ?? "") : value.defaultModel === "" || value.defaultModel === null ? "" : text(value.defaultModel, 200);
    if (secret) this.run("INSERT INTO secrets VALUES(?,?) ON CONFLICT(id) DO UPDATE SET ciphertext=excluded.ciphertext", credential, this.encrypt(secret));
    if (existing) {
      this.run("UPDATE model_connections SET display_name=?,provider_id=?,endpoint=?,default_model=?,enabled=?,version=version+1 WHERE id=?", value.name, value.provider, value.endpoint, defaultModel, value.enabled ? 1 : 0, connectionId);
    } else {
      const order = Number(this.get("SELECT COALESCE(MAX(sort_order),0)+1 next FROM model_connections")?.next ?? 1);
      this.run("INSERT INTO model_connections(id,workspace_id,owner_user_id,display_name,provider_id,endpoint,credential_ref,default_model,status,created_at,enabled,is_default,sort_order) VALUES(?,?,?,?,?,?,?,?,'active',?,?,?,?) ON CONFLICT(id) DO UPDATE SET display_name=excluded.display_name,provider_id=excluded.provider_id,endpoint=excluded.endpoint,credential_ref=excluded.credential_ref,default_model=excluded.default_model,status='active',enabled=excluded.enabled,is_default=excluded.is_default,version=version+1", connectionId, this.workspace, this.owner, value.name, value.provider, value.endpoint, credential, defaultModel, now(), value.enabled ? 1 : 0, fresh ? 1 : 0, order);
    }
    if (fresh) this.run("UPDATE bots SET model_connection_id=? WHERE model_connection_id IS NULL AND status='active' AND id NOT IN (SELECT bot_id FROM external_bots)", connectionId);
    return connectionId;
  }
  /** Makes a provider the default: new assistants and the legacy single-connection API use it. */
  setDefaultConnection(value: Record<string, unknown>) {
    const row = this.connection(text(value.id, 100));
    if (!row) throw new Error("供应商不存在或已删除");
    if (!row.enabled) throw new Error("请先启用这个供应商");
    if (value.version !== undefined && value.version !== Number(row.version)) throw new Error("供应商已在其他设备修改，请刷新后再试");
    const model = value.model === undefined ? String(row.default_model) : text(value.model, 200);
    if (!model) throw new Error("请先为这个供应商选择默认模型");
    if (value.model !== undefined && this.modelVisibility(String(row.id)).models?.includes(model) === false) throw new Error("所选模型未启用");
    this.transaction(() => {
      this.run("UPDATE model_connections SET is_default=0,version=version+1 WHERE is_default=1 AND id<>?", row.id);
      this.run("UPDATE model_connections SET is_default=1,default_model=?,version=version+1 WHERE id=?", model, row.id);
      this.audit("model.connection.default", "connection", String(row.id), { model });
    });
  }
  /** Removes a provider: its key is erased and assistants using it go back to the default provider. */
  removeConnection(value: Record<string, unknown>) {
    const row = this.connection(text(value.id, 100));
    if (!row) throw new Error("供应商不存在或已删除");
    if (value.version !== Number(row.version)) throw new Error("供应商已在其他设备修改，请刷新后再试");
    if (row.is_default) throw new Error("默认供应商不能删除，请先把其他供应商设为默认");
    const fallback = this.defaultConnection();
    this.transaction(() => {
      this.run("UPDATE bots SET model_connection_id=? WHERE model_connection_id=?", fallback?.id ?? null, row.id);
      this.run("DELETE FROM secrets WHERE id=?", row.credential_ref);
      this.run("DELETE FROM model_options WHERE connection_id=?", row.id);
      // task_runs keep a foreign key to the row, so it stays, revoked and without a key.
      this.run("UPDATE model_connections SET status='revoked',enabled=0,version=version+1 WHERE id=?", row.id);
      this.audit("model.connection.remove", "connection", String(row.id), {});
    });
  }
  /** The key of a provider, for listing its models; undefined when none is saved. */
  connectionSecret(connectionId: string) {
    const row = this.connection(connectionId);
    const secret = row?.credential_ref ? this.get("SELECT ciphertext FROM secrets WHERE id=?", row.credential_ref) : undefined;
    return row && secret ? { provider: String(row.provider_id), endpoint: String(row.endpoint), apiKey: this.decrypt(String(secret.ciphertext)) } : undefined;
  }
  /** A model's image input setting and the reasoning levels shared by all models. */
  modelOptions(connectionId: string, model: string) {
    const row = this.get("SELECT image_input,version FROM model_options WHERE connection_id=? AND model=?", connectionId, model);
    return { imageInput: row?.image_input == null ? true : !!row.image_input, reasoning: [...reasoningLevels], version: Number(row?.version ?? 0) };
  }
  saveModelOptions(value: Record<string, unknown>) {
    const row = this.connection(text(value.connectionId, 100));
    if (!row) throw new Error("供应商不存在或已删除");
    const model = text(value.model, 200), previous = this.modelOptions(String(row.id), model);
    if (value.version !== previous.version) throw new Error("模型设置已在其他设备修改，请刷新后再试");
    if (value.reasoning !== undefined) parseReasoningLevels(value.reasoning);
    const reasoning = previous.reasoning;
    const imageInput = value.imageInput === undefined ? previous.imageInput : value.imageInput === null ? null : !!value.imageInput;
    // The model's context window and output ceiling may be set here too (null: automatic); its budget is kept.
    const scope = modelLimitScope({ provider: row.provider_id, endpoint: row.endpoint, model });
    const limits = value.contextWindow === undefined && value.maxOutputTokens === undefined ? undefined : (() => {
      const manual = this.modelLimitSettings(scope).manual;
      const next = { contextWindow: value.contextWindow === undefined ? manual.contextWindow : parseModelLimit(value.contextWindow, "contextWindow"), maxOutputTokens: value.maxOutputTokens === undefined ? manual.maxOutputTokens : parseModelLimit(value.maxOutputTokens, "maxOutputTokens"), contextBudget: manual.contextBudget };
      validateModelLimits(this.modelLimits.resolve(scope, next));
      return next;
    })();
    this.transaction(() => {
      if (limits) this.run("INSERT INTO model_limit_overrides(provider,endpoint,model,context_window,max_output_tokens,context_budget) VALUES(?,?,?,?,?,?) ON CONFLICT(provider,endpoint,model) DO UPDATE SET context_window=excluded.context_window,max_output_tokens=excluded.max_output_tokens,context_budget=excluded.context_budget", scope.provider, scope.endpoint, scope.model, limits.contextWindow, limits.maxOutputTokens, limits.contextBudget);
      this.run("INSERT INTO model_options(connection_id,model,image_input,reasoning_levels_json,version) VALUES(?,?,?,?,1) ON CONFLICT(connection_id,model) DO UPDATE SET image_input=excluded.image_input,reasoning_levels_json=excluded.reasoning_levels_json,version=version+1", row.id, model, imageInput === null ? null : imageInput ? 1 : 0, JSON.stringify(reasoning));
      this.audit("model.options.update", "connection", String(row.id), { model, reasoning, imageInput });
    });
    return this.modelOptions(String(row.id), model);
  }
  /**
   * Remembers the display names a saved provider's model list reported, replacing what that list said before; a list
   * for an address no provider uses is not kept. Partial lists only add names.
   */
  saveModelNames(provider: string, endpoint: string, models: string[], names: Record<string, string>, complete: boolean) {
    const address = endpoint.replace(/\/+$/, "");
    if (!this.get("SELECT id FROM model_connections WHERE provider_id=? AND endpoint=? AND status!='revoked'", provider, address)) return;
    this.transaction(() => {
      if (complete) this.run("DELETE FROM model_display_names WHERE provider=? AND endpoint=?", provider, address);
      else for (const model of models) this.run("DELETE FROM model_display_names WHERE provider=? AND endpoint=? AND model=?", provider, address, model);
      for (const [model, name] of Object.entries(names).slice(0, 10000)) {
        if (model.length <= 200 && typeof name === "string" && name.trim() && name.length <= 200) this.run("INSERT OR REPLACE INTO model_display_names VALUES(?,?,?,?)", provider, address, model, name.trim());
      }
    });
  }
  /** Every provider for /api/state, without keys: its enabled models and the settings of models that have any. */
  connections() {
    return this.connectionRows().map((row) => {
      const visibility = this.modelVisibility(String(row.id));
      const options = Object.fromEntries(this.all("SELECT model,image_input,version FROM model_options WHERE connection_id=?", row.id).map((option) => [String(option.model), { imageInput: option.image_input == null ? null : !!option.image_input, reasoning: reasoningLevels, version: Number(option.version) }]));
      const names = Object.fromEntries(this.all("SELECT model,display_name FROM model_display_names WHERE provider=? AND endpoint=?", row.provider_id, String(row.endpoint).replace(/\/+$/, "")).map((item) => [String(item.model), String(item.display_name)]));
      return { id: String(row.id), name: String(row.display_name), names, ...(row.provider_id === "openai" ? { imageModels: this.imageModelSelection(String(row.id)) } : {}), provider: String(row.provider_id), endpoint: String(row.endpoint), defaultModel: String(row.default_model), enabled: !!row.enabled, isDefault: !!row.is_default, configured: !!(row.credential_ref && this.get("SELECT id FROM secrets WHERE id=?", row.credential_ref)), version: Number(row.version), models: visibility.models, modelsVersion: visibility.version, options };
    });
  }
  /** The provider an assistant uses: its own choice while that one is usable, otherwise the default provider. */
  botConnection(botId: string): Row | undefined {
    if (this.isExternalBot(botId)) return undefined;
    const chosen = this.get("SELECT c.* FROM bots b JOIN model_connections c ON c.id=b.model_connection_id WHERE b.id=? AND c.status='active' AND c.enabled=1", botId);
    return chosen ?? this.defaultConnection();
  }
  botModelSelection(botId: string) {
    const connection = this.botConnection(botId);
    if (!connection) return undefined;
    const row = this.get("SELECT model,reasoning,version FROM agent_model_settings WHERE bot_id=? AND provider=? AND endpoint=?", botId, connection.provider_id, connection.endpoint);
    return { selected_connection: String(connection.id), selected_model: row ? String(row.model) : "", selected_reasoning: row?.reasoning == null ? null : String(row.reasoning), model_selection_version: Number(row?.version ?? 0) };
  }
  /** Chooses an assistant's provider, model and reasoning effort; the version is the one /api/state showed. */
  saveBotModel(botId: string, value: Record<string, unknown>) {
    const current = this.botModelSelection(botId);
    if (!current) throw new Error("请先配置模型连接");
    const connection = value.connectionId === undefined ? this.botConnection(botId)! : this.connection(text(value.connectionId, 100));
    if (!connection || connection.status !== "active") throw new Error("供应商不存在或已删除");
    if (!connection.enabled) throw new Error("这个供应商已停用");
    if (value.connectionId === undefined && (value.provider !== connection.provider_id || value.endpoint !== connection.endpoint)) throw new Error("模型连接已变化，请重新选择");
    if (value.version !== current.model_selection_version) throw new Error("模型已在其他设备更新，请重新选择");
    const model = value.model === "" ? "" : text(value.model, 200), reasoning = parseReasoningChoice(value.reasoning);
    const stored = this.get("SELECT reasoning,version FROM agent_model_settings WHERE bot_id=? AND provider=? AND endpoint=?", botId, connection.provider_id, connection.endpoint);
    // The new row's version moves past the one the client saw, so a write from a client that saw the old provider is refused.
    const version = Math.max(Number(stored?.version ?? 0), current.model_selection_version) + 1;
    this.run("UPDATE bots SET model_connection_id=? WHERE id=?", connection.id, botId);
    this.run("INSERT INTO agent_model_settings(bot_id,provider,endpoint,model,reasoning,version) VALUES(?,?,?,?,?,?) ON CONFLICT(bot_id,provider,endpoint) DO UPDATE SET model=excluded.model,reasoning=excluded.reasoning,version=excluded.version", botId, connection.provider_id, connection.endpoint, model, reasoning ?? (stored?.reasoning == null ? null : String(stored.reasoning)), version);
    return { model, reasoning };
  }
  private resolveModel(botId?: string, use: { connectionId?: string; model?: string } = {}):
    | { ready: false; status: ModelStatus }
    | { ready: true; status: ModelStatus; usable: Row; secret: Row; selection: Row | undefined; model: string } {
    if (botId && use.connectionId && this.isExternalBot(botId)) return { ready: false, status: { ready: false, reason: "no_provider" } };
    const row = use.connectionId ? this.connection(use.connectionId) : botId ? this.botConnection(botId) : this.defaultConnection();
    const usable = row && row.status === "active" ? row : undefined;
    if (!usable) return { ready: false, status: { ready: false, reason: "no_provider" } };
    const provider = String(usable.display_name);
    const secret = usable.credential_ref ? this.get("SELECT ciphertext FROM secrets WHERE id=?", usable.credential_ref) : undefined;
    if (!secret) return { ready: false, status: { ready: false, reason: "no_key", provider } };
    const selection = botId ? this.get("SELECT model,reasoning FROM agent_model_settings WHERE bot_id=? AND provider=? AND endpoint=?", botId, usable.provider_id, usable.endpoint) : undefined;
    const model = String(use.model || selection?.model || usable.default_model);
    if (!model) return { ready: false, status: { ready: false, reason: "no_model", provider } };
    return { ready: true, status: { ready: true, provider }, usable, secret, selection, model };
  }
  /** Model readiness for one assistant (or the default provider when botId is omitted), sharing modelConfig's rules. */
  modelStatus(botId?: string): ModelStatus {
    return this.resolveModel(botId).status;
  }
  /**
   * What a request uses: the assistant's provider, its model there (or the provider's default model) and the reasoning
   * level the model offers nearest to the assistant's choice. Without an assistant: the default provider and model.
   * `use` names another provider and/or model, for work that is not the assistant's chat (memory, tidy-up).
   */
  modelConfig(botId?: string, use: { connectionId?: string; model?: string } = {}) {
    const resolved = this.resolveModel(botId, use);
    if (!resolved.ready) {
      if (resolved.status.reason === "no_model") throw new Error(`请先为「${resolved.status.provider}」选择模型`);
      throw new Error("请先在设置中配置 API Key 和模型");
    }
    const { usable, secret, selection, model } = resolved;
    const scope = modelLimitScope({ provider: usable.provider_id, endpoint: usable.endpoint, model });
    const limits = this.modelLimitSettings(scope);
    validateModelLimits(limits);
    const { imageInput, reasoning: offered } = this.modelOptions(String(usable.id), model);
    const savedReasoning = selection?.reasoning;
    const reasoning = resolveReasoning(savedReasoning == null || savedReasoning === "off" ? null : String(savedReasoning), offered);
    return { ...scope, contextWindow: limits.contextWindow, maxOutputTokens: limits.maxOutputTokens, contextBudget: limits.contextBudget, apiKey: this.decrypt(String(secret.ciphertext)), version: Number(usable.version), connectionId: String(usable.id), reasoning, imageInput };
  }
  botTaskModel(botId: string): TaskModelSelection {
    const { connectionId, model, reasoning, provider, endpoint } = this.modelConfig(botId);
    return { connectionId, model, reasoning, provider, endpoint, botDefault: true };
  }
  resolveInputModel(botId: string, value: unknown): TaskModelSelection {
    const { connectionId, model, reasoning, provider, endpoint } = this.selectionConfig(botId, value, true);
    return { connectionId, model, reasoning, provider, endpoint };
  }
  private selectionConfig(botId: string, value: unknown, checkVisibility: boolean) {
    if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("单轮模型选择无效");
    const input = value as Record<string, unknown>;
    const connectionId = input.connectionId === undefined ? this.botModelSelection(botId)?.selected_connection : text(input.connectionId, 100);
    if (!connectionId) throw new Error("请先配置模型连接");
    const row = this.connection(connectionId);
    if (!row || row.workspace_id !== this.workspace || row.owner_user_id !== this.owner || !row.enabled) throw new Error("单轮模型连接不可用");
    const model = this.modelConfig(botId, { connectionId, model: input.model === undefined || input.model === "" ? undefined : text(input.model, 200) });
    if (checkVisibility && this.modelVisibility(connectionId).models?.includes(model.model) === false) throw new Error("此模型未在本人连接中启用");
    if ((input.provider !== undefined && input.provider !== model.provider) || (input.endpoint !== undefined && input.endpoint !== model.endpoint)) throw new Error("单轮模型连接已变化");
    return { ...model, reasoning: parseReasoningChoice(input.reasoning) ?? model.reasoning };
  }
  private taskSelection(taskId: string): TaskModelSelection | undefined {
    const saved = this.get("SELECT selection_json FROM task_model_selections WHERE task_id=?", taskId);
    return saved ? JSON.parse(String(saved.selection_json)) : undefined;
  }
  taskModelOverride(taskId: string) {
    const selection = this.taskSelection(taskId);
    return selection?.botDefault ? undefined : selection;
  }
  taskModelConfig(taskId: string) {
    const task = this.get("SELECT bot_id FROM tasks WHERE id=?", taskId);
    if (!task) throw new Error("任务不存在");
    const selection = this.taskSelection(taskId);
    if (!selection) return this.modelConfig(String(task.bot_id));
    return this.selectionConfig(String(task.bot_id), selection, !selection.botDefault);
  }
  userNicknameQuota(userId = this.owner, at = now()): UserNicknameQuota {
    const cutoff = at - NICKNAME_WINDOW_MS;
    const rows = this.all(
      "SELECT changed_at FROM user_nickname_changes WHERE user_id=? AND changed_at>? ORDER BY changed_at ASC",
      userId,
      cutoff,
    );
    const used = rows.length;
    const remaining = Math.max(0, NICKNAME_MONTHLY_LIMIT - used);
    const resetAt = used >= NICKNAME_MONTHLY_LIMIT ? Number(rows[0].changed_at) + NICKNAME_WINDOW_MS : null;
    return { used, limit: NICKNAME_MONTHLY_LIMIT, remaining, resetAt, window: "month" };
  }
  markNicknameOnboardingPending(suggestedNickname = "", userId = this.owner) {
    return this.transaction(() => {
      if (userId !== this.owner) return;
      const row = this.get("SELECT nickname FROM users WHERE id=?", userId);
      if (!row) return;
      const hasCustom = typeof row.nickname === "string" && row.nickname.trim().length > 0;
      if (hasCustom) return;
      const cleanSuggested = sanitizeSuggestedNickname(suggestedNickname);
      const value = cleanSuggested ? { pending: true, suggestedNickname: cleanSuggested } : { pending: true };
      this.run(
        `INSERT INTO user_preferences(key,value_json,updated_at) VALUES(?,?,?)
         ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json,version=version+1,updated_at=excluded.updated_at`,
        NICKNAME_ONBOARDING_PREF,
        JSON.stringify(value),
        now(),
      );
    });
  }
  nicknameOnboardingState(userId = this.owner): { pending: boolean; suggestedNickname?: string } {
    if (userId !== this.owner) return { pending: false };
    const row = this.get("SELECT nickname FROM users WHERE id=?", userId);
    const hasCustom = typeof row?.nickname === "string" && row.nickname.trim().length > 0;
    if (hasCustom) return { pending: false };
    const pref = this.get("SELECT value_json FROM user_preferences WHERE key=?", NICKNAME_ONBOARDING_PREF);
    if (!pref?.value_json) return { pending: false };
    try {
      const parsed = JSON.parse(String(pref.value_json)) as { pending?: unknown; suggestedNickname?: unknown };
      if (parsed?.pending !== true) return { pending: false };
      const suggestedNickname = sanitizeSuggestedNickname(
        typeof parsed.suggestedNickname === "string" ? parsed.suggestedNickname : undefined,
      );
      return suggestedNickname ? { pending: true, suggestedNickname } : { pending: true };
    } catch {
      return { pending: false };
    }
  }
  userProfile(userId = this.owner, at = now()): UserProfile {
    const row = this.get("SELECT display_name, nickname, email, version FROM users WHERE id=?", userId);
    const custom = typeof row?.nickname === "string" && row.nickname.trim() ? row.nickname.trim() : "";
    const nickname = custom || defaultNicknameFromIdentity({
      displayName: typeof row?.display_name === "string" ? row.display_name : undefined,
      email: typeof row?.email === "string" ? row.email : undefined,
    });
    const onboarding = userId === this.owner && !custom ? this.nicknameOnboardingState(userId) : { pending: false };
    return {
      nickname,
      isCustom: Boolean(custom),
      version: Number(row?.version ?? 1),
      quota: this.userNicknameQuota(userId, at),
      needsNickname: onboarding.pending,
      ...(onboarding.pending && onboarding.suggestedNickname ? { suggestedNickname: onboarding.suggestedNickname } : {}),
    };
  }
  syncUpstreamUserIdentity(input: { displayName?: string; email?: string }, userId = this.owner) {
    return this.transaction(() => {
      const row = this.get("SELECT display_name, nickname, email FROM users WHERE id=?", userId);
      if (!row) return;
      const incomingEmail = looksLikeEmail(input.email)
        ? input.email!.trim()
        : looksLikeEmail(input.displayName)
          ? input.displayName!.trim()
          : undefined;
      const existingEmail = typeof row.email === "string" && row.email.trim() ? row.email.trim() : undefined;
      const effectiveEmail = incomingEmail ?? existingEmail;
      if (incomingEmail && incomingEmail !== existingEmail) {
        this.run("UPDATE users SET email=? WHERE id=?", incomingEmail, userId);
      }
      const hasCustom = typeof row.nickname === "string" && row.nickname.trim().length > 0;
      if (hasCustom) return;
      const currentDisplay = typeof row.display_name === "string" ? row.display_name : "";
      const nextDisplay = defaultNicknameFromIdentity({
        displayName: input.displayName !== undefined ? input.displayName : currentDisplay,
        email: effectiveEmail,
      });
      if (nextDisplay !== currentDisplay) {
        this.run("UPDATE users SET display_name=?, version=version+1 WHERE id=?", nextDisplay, userId);
      }
    });
  }
  updateUserNickname(data: Record<string, unknown>, userId = this.owner, at = now()): UserProfile {
    const nickname = parseNicknameInput(data.nickname);
    return this.transaction(() => {
      const row = this.get("SELECT id, display_name, nickname, email, version FROM users WHERE id=?", userId);
      if (!row) throw new Error("用户不存在");
      const onboarding = userId === this.owner ? this.nicknameOnboardingState(userId) : { pending: false };
      if (onboarding.pending) {
        this.run("UPDATE users SET nickname=?, display_name=?, version=version+1 WHERE id=?", nickname, nickname, userId);
        this.run(
          `INSERT INTO user_preferences(key,value_json,updated_at) VALUES(?,?,?)
           ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json,version=version+1,updated_at=excluded.updated_at`,
          NICKNAME_ONBOARDING_PREF,
          JSON.stringify({ pending: false }),
          at,
        );
        const updated = this.userProfile(userId, at);
        this.audit("user.nickname.update", "user", userId, {
          version: updated.version,
          used: updated.quota.used,
          limit: updated.quota.limit,
          onboarding: true,
        });
        return updated;
      }
      const current = this.userProfile(userId, at);
      if (nickname === current.nickname) {
        return current;
      }
      if (current.quota.used >= NICKNAME_MONTHLY_LIMIT) {
        throw new NicknameRateLimitError(current.quota);
      }
      this.insert("user_nickname_changes", {
        id: id(),
        user_id: userId,
        nickname,
        changed_at: at,
      });
      this.run("UPDATE users SET nickname=?, display_name=?, version=version+1 WHERE id=?", nickname, nickname, userId);
      const updated = this.userProfile(userId, at);
      this.audit("user.nickname.update", "user", userId, {
        version: updated.version,
        used: updated.quota.used,
        limit: updated.quota.limit,
      });
      return updated;
    });
  }
  userAvatar(): UserAvatarPreference {
    const row = this.get("SELECT version,value_json FROM user_preferences WHERE key='user.avatar'");
    if (row) {
      const value = JSON.parse(String(row.value_json));
      return { appearance: storedUserAppearance(value.appearance), animated: true, version: Number(row.version) };
    }
    const coreId = this.get("SELECT core_id FROM workspaces WHERE id=?", this.workspace)!.core_id;
    return { appearance: defaultUserAppearance(String(coreId)), animated: true, version: 0 };
  }
  updateUserAvatar(data: Record<string, unknown>, byBotId?: string): UserAvatarPreference {
    const appearance = parseUserAppearance(data.appearance);
    // Older clients sent a motion preference. Playback now follows system accessibility.
    if (data.animated !== undefined && typeof data.animated !== "boolean") throw new Error("头像动效设置无效");
    return this.transaction(() => {
      const current = this.userAvatar();
      if (current.version !== data.version) throw new Error("头像已在其他设备更改，请重新打开后再试");
      if (appearance.kind === "custom") {
        const file = this.customAvatar(appearance.id);
        if (!file) throw new Error("自定义头像不存在或已过期，请重新上传");
        const { bytes, mime } = file;
        const size = mime === "image/gif" && bytes.length >= 26 && bytes.includes(0x2c, 13) && bytes.at(-1) === 0x3b
          ? { width: bytes.readUInt16LE(6), height: bytes.readUInt16LE(8) }
          : imageDimensions(bytes, mime);
        if (!size?.width || !size.height) throw new Error("头像图片无效，请重新选择");
        if (size.width * size.height > 40_000_000) throw new Error("图片分辨率过高，请缩小后再试");
      }
      this.run(`INSERT INTO user_preferences(key,value_json,updated_at) VALUES('user.avatar',?,?)
        ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json,version=version+1,updated_at=excluded.updated_at`,
        JSON.stringify({ appearance }), now());
      if (current.appearance.kind === "custom" && current.appearance.id !== appearance.id) {
        this.deleteUnusedCustomAvatar(current.appearance.id);
      }
      const version = current.version + 1;
      this.audit("user.avatar.update", "user", this.owner, { kind: appearance.kind, version, byBotId });
      return { appearance, animated: true, version };
    });
  }
  referencedCustomAvatarIds(): Set<string> {
    const ids = new Set<string>();
    const { appearance } = this.userAvatar();
    if (appearance.kind === "custom") ids.add(appearance.id);
    for (const row of this.all("SELECT appearance_json FROM bot_appearance")) {
      try {
        const parsed = parseAppearance(JSON.parse(String(row.appearance_json)));
        if (parsed.kind === "custom") ids.add(parsed.id);
      } catch { /* ignore invalid historical rows */ }
    }
    return ids;
  }
  hasCustomAvatar(avatarId: string): boolean {
    if (!CUSTOM_AVATAR_ID_PATTERN.test(avatarId)) return false;
    return !!this.get("SELECT 1 FROM bot_custom_avatars WHERE id=? AND workspace_id=? AND owner_user_id=?", avatarId, this.workspace, this.owner);
  }
  customAvatar(avatarId: string): { id: string; mime: string; size: number; bytes: Buffer } | undefined {
    if (!CUSTOM_AVATAR_ID_PATTERN.test(avatarId)) return undefined;
    const row = this.get("SELECT id,mime,size,ciphertext FROM bot_custom_avatars WHERE id=? AND workspace_id=? AND owner_user_id=?", avatarId, this.workspace, this.owner);
    if (!row) return undefined;
    const bytes = Buffer.from(this.decrypt(String(row.ciphertext)), "base64");
    return { id: String(row.id), mime: String(row.mime), size: Number(row.size), bytes };
  }
  deleteUnusedCustomAvatar(avatarId: string) {
    if (!CUSTOM_AVATAR_ID_PATTERN.test(avatarId) || this.referencedCustomAvatarIds().has(avatarId)) return;
    this.run("DELETE FROM bot_custom_avatars WHERE id=? AND workspace_id=? AND owner_user_id=?", avatarId, this.workspace, this.owner);
  }
  pruneUnusedCustomAvatars(maxAgeMs = 86_400_000, keepRecent = 10) {
    const referenced = this.referencedCustomAvatarIds();
    const cutoff = now() - maxAgeMs;
    const rows = this.all("SELECT id,created_at FROM bot_custom_avatars WHERE workspace_id=? AND owner_user_id=? ORDER BY created_at DESC", this.workspace, this.owner);
    let kept = 0;
    for (const row of rows) {
      const avatarId = String(row.id);
      if (referenced.has(avatarId)) continue;
      if (Number(row.created_at) < cutoff || kept >= keepRecent) {
        this.run("DELETE FROM bot_custom_avatars WHERE id=? AND workspace_id=? AND owner_user_id=?", avatarId, this.workspace, this.owner);
      } else {
        kept++;
      }
    }
  }
  saveCustomAvatar(data: Record<string, unknown>) {
    const raw = typeof data.data === "string" ? data.data.trim() : "";
    if (!raw) throw new Error("图片编码无效");
    if (raw.length > Math.ceil(CUSTOM_AVATAR_MAX_BYTES / 3) * 4) throw new Error("图片不能超过 10 MB");
    if (raw.length % 4 !== 0 || !/^[A-Za-z0-9+/]*={0,2}$/.test(raw)) throw new Error("图片编码无效");
    const bytes = Buffer.from(raw, "base64");
    if (!bytes.length) throw new Error("图片内容为空");
    if (bytes.length > CUSTOM_AVATAR_MAX_BYTES) throw new Error("图片不能超过 10 MB");
    const mime = customAvatarMime(bytes);
    if (!mime) throw new Error("仅支持 PNG、JPG、WebP 或 GIF 图片");
    const avatarId = id();
    this.transaction(() => {
      this.pruneUnusedCustomAvatars();
      this.insert("bot_custom_avatars", {
        id: avatarId,
        ...this.scope(),
        mime,
        size: bytes.length,
        ciphertext: this.encrypt(raw),
        created_at: now(),
      });
      this.audit("agent.avatar.upload", "avatar", avatarId, { mime, size: bytes.length });
    });
    return { id: avatarId, mime, size: bytes.length, url: customAvatarUrl(avatarId) };
  }
  isExternalBot(botId: string): boolean {
    return !!this.get("SELECT 1 FROM external_bots WHERE bot_id=?", botId);
  }
  requireLocalBot(botId: string) {
    if (this.isExternalBot(botId)) throw new Error("外部 Bot 不支持此操作");
  }
  createBot(name: string, instructions?: unknown, initialAppearance?: unknown, external = false) {
    const botId = id();
    const appearance = initialAppearance === undefined ? undefined : parseAppearance(initialAppearance);
    if (!external && appearance?.kind === "external") throw new Error("请选择有效的头像");
    this.transaction(() => {
      if (appearance?.kind === "custom" && !this.hasCustomAvatar(appearance.id)) throw new Error("自定义头像不存在或已过期，请重新上传");
      this.insert("bots", { id: botId, ...this.scope(), name: text(name, 80), instructions: optionalText(instructions), model_connection_id: external ? null : this.defaultConnection()?.id ?? null, status: "active", created_at: now() });
      if (appearance) this.insert("bot_appearance", { bot_id: botId, appearance_json: JSON.stringify(appearance), version: 1 });
      this.insert("bot_policies", { bot_id: botId, ...this.scope(), policy_json: JSON.stringify(external ? { tools: [], inheritDefaults: false } : { tools: basicActions, inheritDefaults: true }), approval_mode: external ? "ask" : "allow_scoped" });
      if (!external) this.run("INSERT OR IGNORE INTO agent_approval_settings(bot_id,mode,version) VALUES(?,'full',1)", botId);
      this.run("INSERT INTO agent_inboxes(bot_id,workspace_id,owner_user_id) VALUES(?,?,?)", botId, this.workspace, this.owner);
      this.insert("bot_public_profiles", { bot_id: botId, ...this.scope() });
      if (!external && this.get('SELECT enabled FROM workspace_memory_settings WHERE id=1')?.enabled) {
        this.run('INSERT INTO assistant_memory_settings(bot_id,enabled,updated_at) VALUES(?,1,?)', botId, now());
      }
    });
    return botId;
  }
  createConversation(botId: string, title = "新对话") {
    if (!this.get("SELECT id FROM bots WHERE id=? AND status='active'", botId)) throw new Error("助手不存在");
    const conversationId = id(), runtimeId = id();
    this.transaction(() => {
      this.insert("conversations", { id: conversationId, ...this.scope(), bot_id: botId, title: text(title, 160), status: "open", created_at: now() });
      this.insert("runtime_sessions", { id: runtimeId, ...this.scope(), conversation_id: conversationId, bot_id: botId, storage_key: runtimeId, sdk_version: "1.0.4", format_version: "pi-public-v1", status: "active", created_at: now() });
    });
    return conversationId;
  }
  accept(conversationId: string, content: string, clientId: string, sessionId = this.session, modelUse?: TaskModelSelection, role: "user" | "system" = "user") {
    content = text(content); clientId = text(clientId, 200);
    const requestHash = hash(content);
    const conv = this.get("SELECT * FROM conversations WHERE id=? AND status='open' AND bot_id NOT IN (SELECT id FROM bots WHERE status='deleted')", conversationId);
    if (!conv) throw new Error("对话不存在");
    this.requireLocalBot(String(conv.bot_id));
    const old = this.get("SELECT * FROM conversation_inputs WHERE conversation_id=? AND client_message_id=?", conversationId, clientId);
    if (old) { if (old.request_hash !== requestHash) throw new Error("消息标识已用于不同内容"); return String(old.task_id); }
    return this.transaction(() => {
      let task = this.get("SELECT * FROM tasks WHERE conversation_id=? AND ended_at IS NULL", conversationId);
      let kind = "start";
      if (!task) {
        const taskId = id(), createdAt = now();
        const { connectionId, provider, endpoint, model, reasoning, botDefault } = modelUse ?? this.botTaskModel(String(conv.bot_id));
        // Compatibility fields satisfy the frozen v1 checks only. No effective
        // task limit, deadline or large finite substitute for infinity exists.
        this.insert("tasks", { id: taskId, ...this.scope(), conversation_id: conversationId, bot_id: conv.bot_id, initiated_by_session_id: sessionId, authorized_session_id: sessionId, objective: content, status: "queued", legacy_max_model_calls: 1, legacy_max_tool_calls: 1, legacy_token_budget: 1, legacy_deadline_at: createdAt + 1, created_at: createdAt });
        this.insert("task_model_selections", { task_id: taskId, selection_json: JSON.stringify({ connectionId, provider, endpoint, model, reasoning, botDefault }) });
        task = this.get("SELECT * FROM tasks WHERE id=?", taskId)!;
      } else {
        if (task.status === "needs_reconciliation" || task.status === "cancelling") throw new Error("该任务须先处理不确定结果或取消");
        kind = task.status === "awaiting_approval" ? "supplement" : "steer";
        this.run("UPDATE approvals SET status='cancelled' WHERE tool_call_id IN (SELECT id FROM tool_calls WHERE task_id=?) AND status IN ('pending','approved')", task.id);
        this.run("UPDATE tool_calls SET status='cancelled',result_json=?,result_hash=? WHERE task_id=? AND status IN ('awaiting_approval','ready')", JSON.stringify({ error: "新的用户输入使旧审批失效" }), hash(JSON.stringify({ error: "新的用户输入使旧审批失效" })), task.id);
        this.run("UPDATE tasks SET status=CASE WHEN status IN ('awaiting_approval','paused') THEN 'queued' ELSE status END,version=version+1 WHERE id=?", task.id);
      }
      const inputId = id(), runtime = this.get("SELECT id FROM runtime_sessions WHERE conversation_id=? AND status='active'", conversationId)!;
      const contentPayload = role === "system" ? { text: content, role: "system" } : { text: content };
      this.insert("conversation_inputs", { id: inputId, ...this.scope(), bot_id: conv.bot_id, conversation_id: conversationId, task_id: task.id, sender_session_id: sessionId, client_message_id: clientId, input_seq: conv.next_input_seq, input_kind: kind, content_json: JSON.stringify(contentPayload), request_hash: requestHash, status: "accepted", created_at: now() });
      this.insert("runtime_input_deliveries", { input_id: inputId, ...this.scope(), bot_id: conv.bot_id, conversation_id: conversationId, runtime_session_id: runtime.id, channel: kind === "start" ? "prompt" : "steer", status: "pending", created_at: now() });
      this.run("UPDATE conversations SET next_input_seq=next_input_seq+1,version=version+1,title=CASE WHEN next_input_seq=1 THEN ? ELSE title END WHERE id=?", content.slice(0, 60), conversationId);
      this.message(conversationId, String(task.id), role, content, `input:${inputId}`);
      return String(task.id);
    });
  }
  message(conv: string, task: string | null, role: string, content: string, source: string, progress: string | null = null) {
    this.run("INSERT OR IGNORE INTO transcript(id,conversation_id,task_id,role,content,source_key,created_at,stream_progress) VALUES(?,?,?,?,?,?,?,?)", id(), conv, task, role, content, source, now(), progress);
  }
  pending(taskId: string) {
    return this.all("SELECT i.*,d.runtime_entry_id FROM conversation_inputs i JOIN runtime_input_deliveries d ON d.input_id=i.id WHERE i.task_id=? AND d.status IN ('pending','applied') ORDER BY input_seq", taskId);
  }
  audit(action: string, entityType: string, entityId: string, details: unknown) {
    this.insert("audit_records", { id: id(), workspace_id: this.workspace, actor_user_id: this.owner, action, entity_type: entityType, entity_id: entityId, details_json: JSON.stringify(details), created_at: now() });
  }
  private usageSnapshot?: { at: number; rows: Row[] };
  /** Calls and tokens per Bot, aggregated over the whole invocation history. A phone or browser reads its snapshot after
   * every change, so those reads accept totals up to `maxAge` ms old. */
  private usage(maxAge: number): Row[] {
    if (this.usageSnapshot && maxAge > 0 && Math.abs(Date.now() - this.usageSnapshot.at) < maxAge) return this.usageSnapshot.rows;
    const rows = this.all("SELECT r.bot_id,COUNT(m.id) calls,COALESCE(SUM(m.input_tokens),0) input_tokens,COALESCE(SUM(m.output_tokens),0) output_tokens FROM model_invocations m JOIN task_runs r ON r.id=m.run_id WHERE m.status='succeeded' GROUP BY r.bot_id");
    this.usageSnapshot = { at: Date.now(), rows };
    return rows;
  }
  /** `scoped` serves the workspace view, which has no conversation list and refreshes with every change. */
  state(includeMemoryBodies = true, scoped = false) {
    const bots = this.all("SELECT id,name,instructions,version FROM bots WHERE status='active'");
    const modelStatus: Record<string, ModelStatus> = Object.fromEntries(
      // Chat clients use ready as the send gate. External chats never need a local provider.
      bots.map((bot) => [String(bot.id), this.isExternalBot(String(bot.id)) ? { ready: true } : this.modelStatus(String(bot.id))]),
    );
    return {
      config: this.config(),
      connections: this.connections(),
      modelStatus,
      modelStatusDefault: this.modelStatus(),
      modelVisibility: this.modelVisibility(),
      imageModelSelection: this.imageModelSelection(),
      bots,
      conversations: scoped ? [] : this.all("SELECT c.id,c.bot_id,c.title,c.created_at,t.id task_id,t.status task_status FROM conversations c LEFT JOIN tasks t ON t.conversation_id=c.id AND t.ended_at IS NULL WHERE c.status='open' AND c.bot_id NOT IN (SELECT id FROM bots WHERE status='deleted') AND NOT EXISTS (SELECT 1 FROM tasks g JOIN group_task_origins o ON o.task_id=g.id WHERE g.conversation_id=c.id AND o.execution=1) ORDER BY c.created_at DESC"),
      approvals: this.all(`SELECT a.id,a.argument_hash,a.expires_at,t.tool_name,t.arguments_json,t.authorization_snapshot_json,t.bot_id,t.conversation_id,COALESCE((SELECT ch.root_conversation_id FROM agent_topic_children ch WHERE ch.conversation_id=t.conversation_id),t.conversation_id) root_conversation_id,COALESCE((SELECT p.bot_id FROM agent_topics p WHERE p.conversation_id=COALESCE((SELECT ch.root_conversation_id FROM agent_topic_children ch WHERE ch.conversation_id=t.conversation_id),t.conversation_id)),t.bot_id) root_bot_id,t.task_id,t.id call_id,CASE WHEN ${isExternalGroupConversationSql("t.conversation_id", "gp")} THEN 1 ELSE 0 END external_group FROM approvals a JOIN tool_calls t ON t.id=a.tool_call_id WHERE a.status='pending' AND t.bot_id NOT IN (SELECT id FROM bots WHERE status='deleted') ORDER BY a.created_at`).filter(row => !this.reviewingApprovals.has(String(row.id))),
      delegations: this.all("SELECT * FROM a2a_messages WHERE sender_bot_id NOT IN (SELECT id FROM bots WHERE status='deleted') AND receiver_bot_id NOT IN (SELECT id FROM bots WHERE status='deleted') ORDER BY created_at DESC LIMIT 100"),
      memories: this.all(`SELECT d.id,d.scope,d.bot_id,d.title,d.version,d.updated_at${includeMemoryBodies ? ",c.content" : ""} FROM memory_documents d JOIN memory_content c ON c.document_id=d.id WHERE d.status='active' AND (d.scope='workspace' OR d.bot_id NOT IN (SELECT id FROM bots WHERE status='deleted')) ORDER BY d.updated_at DESC`),
      devices: this.all("SELECT d.id,d.name,d.status,d.capabilities_json,(SELECT dc.id FROM device_credentials dc WHERE dc.device_id=d.id AND dc.status='active' LIMIT 1) AS credential_id FROM devices d"),
      tasks: this.all(`SELECT t.id,t.conversation_id,COALESCE((SELECT ch.root_conversation_id FROM agent_topic_children ch WHERE ch.conversation_id=t.conversation_id),t.conversation_id) root_conversation_id,t.bot_id,t.objective,t.status,t.result_summary,t.created_at,t.ended_at,(SELECT origin FROM agent_task_links WHERE task_id=t.id) origin,(SELECT tool_name FROM tool_calls WHERE task_id=t.id AND status IN ('proposed','awaiting_approval','ready','executing','unknown') ORDER BY created_at DESC LIMIT 1) active_tool,t.computer_device_id,d.name computer_device_name,d.platform computer_device_platform,CASE WHEN ${isExternalGroupConversationSql("t.conversation_id", "gp")} THEN 1 ELSE 0 END external_group FROM (SELECT id,conversation_id,bot_id,objective,status,result_summary,created_at,ended_at,workspace_id,owner_user_id,(SELECT target_id FROM tool_calls WHERE task_id=tasks.id AND tool_name='device.computer' AND status!='rejected' ORDER BY created_at DESC,rowid DESC LIMIT 1) computer_device_id FROM tasks WHERE bot_id NOT IN (SELECT id FROM bots WHERE status='deleted') AND NOT EXISTS (SELECT 1 FROM group_task_origins o WHERE o.task_id=tasks.id AND o.execution=1) ORDER BY ended_at IS NULL DESC,created_at DESC LIMIT 200) t LEFT JOIN devices d ON d.id=t.computer_device_id AND d.workspace_id=t.workspace_id AND d.owner_user_id=t.owner_user_id ORDER BY t.ended_at IS NULL DESC,t.created_at DESC`),
      usage: this.usage(scoped ? 10_000 : 0),
    };
  }
  close() { this.db.close(); }
}
