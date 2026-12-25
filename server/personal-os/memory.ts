import { CoreStore, hash, id, now, text, type Row } from "./store.ts";
import { policyTools } from "./policy.ts";
import { MemoryPrivacy, type ForgetPlan } from "./memory-privacy.ts";
import { AssistantMemory } from './assistant-memory.ts';
import { reviewDeletionSources } from './deleted-message-sources.ts';
import { documentVisibleSql, dropVectors, lexicalHits, sourceRow } from './retrieval-index.ts';
import { dropDocumentChunksTx, syncDocumentChunksTx } from './document-chunks.ts';
import { defaultAccessLevelForDocument, parseDocumentAccessLevel } from './document-access.ts';
import { CoreMemory } from './core-memory.ts';
import { invalidateTaskRecalls } from './recall-schema.ts';
import type { Retrieval, RetrievalResult } from './retrieval.ts';
import type { Audience } from './memory-scope.ts';
import { looksSecret } from '../../shared/secrets.ts';
import { UnifiedMemoryService, findDocMirrorMemoryIds, retractWorkspaceMemoriesTx } from './unified-memory.ts';
import { MEMORY_DOC_MAX_CHARS, WikiKnowledgeService } from './wiki-kb.ts';

export class MemoryModule {
  readonly personal: AssistantMemory;
  /** The always-loaded core memory (an assistant's and the workspace's). */
  readonly core: CoreMemory;
  /** Hybrid retrieval over memories, episode archives and documents (and its embedding / rerank settings). */
  get retrieval(): Retrieval { return this.personal.retrieval; }
  readonly unified: UnifiedMemoryService;
  readonly kb: WikiKnowledgeService;
  readonly privacy: MemoryPrivacy;
  constructor(readonly store: CoreStore, changed: () => void = () => {}, readonly fence: (plan: ForgetPlan) => void = () => {}) {
    this.personal=new AssistantMemory(store,changed);
    this.core=new CoreMemory(store);
    this.unified = new UnifiedMemoryService(store, this.personal.retrieval.config);
    this.privacy = new MemoryPrivacy(store);
    this.privacy.replay(fence);
    this.kb = new WikiKnowledgeService(store, this.personal.retrieval.config);
    this.personal.reviewDeletionSources = (job,signal) => reviewDeletionSources(this,job,signal);
  }
  list(_botId: string): Row[] {
    return this.store.all(`SELECT d.id,d.title,d.scope,d.bot_id,d.version,d.access_level,c.content FROM memory_documents d JOIN memory_content c ON c.document_id=d.id WHERE d.workspace_id=? AND d.owner_user_id=? AND d.status='active' AND ${documentVisibleSql('d')} ORDER BY d.updated_at DESC LIMIT 50`, this.store.workspace, this.store.owner);
  }
  read(_botId: string, documentId: string) {
    const row = this.store.get(`SELECT d.id,d.title,d.scope,d.bot_id,d.version,d.access_level,c.content FROM memory_documents d JOIN memory_content c ON c.document_id=d.id WHERE d.id=? AND d.workspace_id=? AND d.owner_user_id=? AND d.status='active' AND ${documentVisibleSql('d')}`, documentId, this.store.workspace, this.store.owner);
    if (!row) throw new Error("记忆不存在");
    return row;
  }
  /** Full document plus the previous stored version so the UI can show what changed in an update. */
  detail(documentId: string, fromVersion?: number) {
    const docId = text(documentId, 100);
    if (!docId) return null;
    const row = this.store.get(
      `SELECT d.id,d.title,d.scope,d.bot_id,d.version,d.updated_at,c.content
       FROM memory_documents d
       JOIN memory_content c ON c.document_id=d.id
       WHERE d.id=? AND d.workspace_id=? AND d.owner_user_id=? AND d.status='active'
         AND (d.scope='workspace' OR d.bot_id NOT IN (SELECT id FROM bots WHERE status='deleted'))`,
      docId,
      this.store.workspace,
      this.store.owner,
    );
    if (!row) return null;
    const version = Number(row.version ?? 1);
    let previous: Row | undefined;
    if (fromVersion !== 0 && typeof fromVersion === "number" && Number.isSafeInteger(fromVersion) && fromVersion >= 1 && fromVersion < version) {
      previous = this.store.get(
        "SELECT version,title,content FROM memory_document_versions WHERE document_id=? AND version=?",
        docId,
        fromVersion,
      );
    }
    if (!previous && fromVersion !== 0 && version > 1) {
      previous = this.store.get(
        "SELECT version,title,content FROM memory_document_versions WHERE document_id=? AND version<? ORDER BY version DESC LIMIT 1",
        docId,
        version,
      );
    }
    return {
      id: String(row.id),
      title: String(row.title ?? ""),
      scope: row.scope === "workspace" ? "workspace" : "bot",
      botId: row.bot_id ? String(row.bot_id) : null,
      version,
      updatedAt: Number(row.updated_at ?? 0),
      content: String(row.content ?? ""),
      previous: previous
        ? { version: Number(previous.version), title: String(previous.title ?? ""), content: String(previous.content ?? "") }
        : null,
    };
  }
  /** Documents matching a query, best first: those of a hybrid retrieval the caller already made, else BM25. */
  search(botId: string, query: string, found?: RetrievalResult): Row[] {
    const needle = text(query, 200);
    const rows = found
      ? found.candidates
          .filter((item) => {
            if (item.kind !== 'document') return false;
            const live = sourceRow(this.store, 'document', botId, item.refId);
            return Boolean(live && Number(live.version ?? 0) === Number(item.row.version ?? 0));
          })
          .map((item) => item.row)
      : lexicalHits(this.store, botId, needle, ['document']).map((hit) => hit.row);
    return rows.slice(0, 10).map((row) => ({ id: row.id, title: row.title, scope: row.scope, bot_id: row.bot_id, version: row.version, content: row.content }));
  }
  prompt(botId: string, audience: Audience = 'private') {
    if(this.personal.settings(botId).version && !this.personal.enabled(botId)) return '长期记忆已关闭；连续对话和原文历史检索仍可使用。';
    const policy = this.store.get("SELECT * FROM bot_policies WHERE bot_id=?", botId);
    if (!policy || !policyTools(policy).includes("memory.search")) return "长期记忆检索已禁用";
    // Only the small core memory is always loaded; its text changes only when a line does, so the prompt prefix
    // stays cacheable. Documents, facts and archives are recalled per task or searched on demand. A group chat
    // (public audience) gets only the lines of topics that rest on what was said in public (memory-scope.ts).
    return audience === 'public' ? this.core.renderPublic(botId) : this.core.render(botId);
  }
  /** Whether a topic reference names a memory, document or archive this assistant can open. */
  refExists(botId: string, ref: string): boolean {
    const [kind, ident] = ref.split(':');
    if (kind === 'episode') return !!sourceRow(this.store, 'episode', botId, ident);
    return !!sourceRow(this.store, 'memory', botId, ident) || !!sourceRow(this.store, 'document', botId, ident);
  }
  write(botId: string, data: Record<string, unknown>, callId?: string, generatedBy?: "nexagent-decisions") {
    if (!this.store.get("SELECT id FROM bots WHERE id=? AND status!='deleted'",botId)) throw new Error("助手不存在");
    const scope = data.scope === "workspace" ? "workspace" : "bot";
    const documentId = typeof data.documentId === "string" ? text(data.documentId, 100) : id();
    const title = text(data.title, 200), content = text(data.content, MEMORY_DOC_MAX_CHARS);
    if (looksSecret(title) || looksSecret(content)) throw new Error("记忆内容包含疑似密钥或凭据，已拒绝写入；请使用 nex secret 管理凭据");
    const expectedVersion = Number(data.expectedVersion ?? 0);
    if (!Number.isSafeInteger(expectedVersion) || expectedVersion < 0) throw new Error("记忆版本无效");
    return this.store.transaction(() => {
      if (callId) {
        const receipt = this.store.get("SELECT * FROM memory_write_receipts WHERE tool_call_id=?", callId);
        if (receipt) return { documentId: receipt.memory_document_id, version: receipt.committed_version, saved: true };
      }
      const old = this.store.get("SELECT * FROM memory_documents WHERE id=?", documentId);
      if (old && old.status !== "active") throw new Error("记忆已删除");
      if (Number(old?.version ?? 0) !== expectedVersion) throw new Error("记忆已被更新，请重新读取后提交");
      const contentHash = hash(content), storageKey = `memory/${documentId}`;
      let origin: "nexagent-decisions" | undefined = generatedBy;
      if (!origin && old?.source_json) {
        try {
          const parsed = JSON.parse(String(old.source_json));
          if (
            parsed &&
            typeof parsed === "object" &&
            ((parsed as Record<string, unknown>).generatedBy === "nexagent-decisions" ||
              (parsed as Record<string, unknown>).origin === "nexagent-decisions")
          ) {
            origin = "nexagent-decisions";
          }
        } catch { /* ignore */ }
      }
      // Keep `generatedBy` strictly for trusted generator writes (controls SQLite privacy_epoch exemption);
      // preserve `origin` across manual edits so project-scoped provenance is never lost.
      const source = JSON.stringify({
        actor: callId ? "agent" : "owner",
        callId: callId ?? null,
        ...(generatedBy ? { generatedBy } : {}),
        ...(origin ? { origin } : {}),
      });
      const explicitLevel = data.accessLevel !== undefined ? parseDocumentAccessLevel(data.accessLevel) : undefined;
      if (data.accessLevel !== undefined && !explicitLevel) throw new Error("权限级别无效，请使用 L1、L2 或 L3");
      const accessLevel = explicitLevel ?? defaultAccessLevelForDocument({
        id: documentId,
        title,
        content,
        isDecisionDoc: origin === "nexagent-decisions",
        sourceJson: source,
      });
      if (!old) this.store.insert("memory_documents", { id: documentId, ...this.store.scope(), scope, bot_id: scope === "bot" ? botId : null, title, storage_key: storageKey, content_hash: contentHash, source_json: source, access_level: accessLevel, status: "active", created_at: now(), updated_at: now() });
      else this.store.run("UPDATE memory_documents SET title=?,content_hash=?,source_json=?,updated_at=?,version=version+1 WHERE id=? AND version=?", title, contentHash, source, now(), documentId, expectedVersion);
      this.store.run("INSERT INTO memory_content VALUES(?,?) ON CONFLICT(document_id) DO UPDATE SET content=excluded.content", documentId, content);
      this.store.run("DELETE FROM memory_search WHERE document_id=?", documentId);
      this.store.run("INSERT INTO memory_search(document_id,title,content) VALUES(?,?,?)", documentId, title, content);
      dropVectors(this.store, "document", documentId);
      syncDocumentChunksTx(this.store, documentId, content);
      const result = { documentId, version: expectedVersion + 1, saved: true };
      this.store.insert("memory_document_versions", { document_id: documentId, version: result.version, title, content, content_hash: contentHash });
      if (old?.book_id) this.kb.syncBookAfterDocumentChange(String(old.book_id), documentId, false);
      if (callId) {
        this.store.insert("memory_write_receipts", { tool_call_id: callId, ...this.store.scope(), bot_id: botId, target_kind: "memory", memory_document_id: documentId, expected_version: expectedVersion, committed_version: expectedVersion + 1, content_hash: contentHash, storage_key: storageKey, result_hash: hash(JSON.stringify(result)), committed_at: now() });
        this.store.run("UPDATE tool_calls SET status='succeeded',result_json=?,result_hash=?,version=version+1 WHERE id=?", JSON.stringify(result), hash(JSON.stringify(result)), callId);
      }
      this.store.audit("memory.write", "memory", documentId, { scope, botId, version: result.version, callId: callId ?? null });
      return result;
    });
  }
  remove(documentId: string, expectedVersion: number) {
    this.store.transaction(() => {
      const existing = this.store.get("SELECT book_id FROM memory_documents WHERE id=? AND status='active'", documentId);
      if (this.store.run("UPDATE memory_documents SET status='deleted',version=version+1,updated_at=? WHERE id=? AND version=? AND status='active'", now(), documentId, expectedVersion).changes !== 1) throw new Error("记忆版本已变化");
      this.store.run("DELETE FROM memory_search WHERE document_id=?", documentId);
      dropVectors(this.store, "document", documentId);
      dropDocumentChunksTx(this.store, documentId);
      this.store.run("DELETE FROM assistant_topic_members WHERE kind='document' AND ref_id=?", documentId);
      this.store.run("DELETE FROM assistant_topic_member_scan WHERE kind='document' AND ref_id=?", documentId);
      if (existing?.book_id) this.kb.syncBookAfterDocumentChange(String(existing.book_id), documentId, true);
      // Retract any workspace_memories mirrored from this document (and their full supersede chains)
      retractWorkspaceMemoriesTx(this.store, findDocMirrorMemoryIds(this.store, documentId), "delete");
      invalidateTaskRecalls(this.store, [`memory:${documentId}`]);
      this.store.audit("memory.delete", "memory", documentId, { expectedVersion });
    });
  }
  forget(botId: string, selector: Record<string, unknown>, revision: string) {
    let plan!: ForgetPlan;
    let record!: { id: string; plan: ForgetPlan };
    this.store.transaction(() => {
      // Acquire SQLite IMMEDIATE write lock first, verify revision under lock, persist journal ONLY after acceptance
      // (still before any SQLite mutation), then fence & redact under the same write lock so no concurrent mutation
      // can race between preview, journal persistence, and redaction.
      const livePlan = this.privacy.preview(botId, selector);
      if (livePlan.revision !== revision) throw new Error("清理范围已变化，请重新预览");
      plan = livePlan;
      record = this.privacy.persist(plan);
      this.store.insert("memory_forget_rules", { id: record.id, selector_hash: plan.selectorHash, plan_json: JSON.stringify(plan), status: "pending", created_at: now() });
      this.fence(plan);
      this.privacy.redact(plan, record.id);
    });
    return {
      id: record.id,
      status: "completed",
      documents: plan.documents.length,
      messages: plan.messages.length,
      workspaceMemories: plan.workspaceMemories?.length ?? 0,
      kbBooks: plan.kbBooks?.length ?? 0,
    };
  }
  /** Notes what a task may have seen of its assistant's history, for the privacy closure of a later forget (memory-privacy.ts). */
  consume(taskId: string, documents: readonly string[] = []) {
    const bot = this.store.get("SELECT bot_id FROM tasks WHERE id=?", taskId)?.bot_id;
    if (!bot) return;
    for (const doc of documents) this.store.run("INSERT OR IGNORE INTO assistant_memory_uses VALUES(?,?)", taskId, "document:" + doc);
    const history = this.store.all("SELECT id,task_id FROM visible_agent_messages WHERE bot_id=? AND (task_id IS NULL OR task_id!=?) ORDER BY seq DESC", bot, taskId);
    for(const message of history)this.store.run('INSERT OR IGNORE INTO assistant_memory_uses VALUES(?,?)',taskId,message.id);
    for (const row of [...history, ...this.store.all("SELECT task_id FROM agent_journal WHERE bot_id=? AND task_id!=? ORDER BY created_at DESC LIMIT 3", bot, taskId)]) if (row.task_id && row.task_id !== taskId) this.store.run("INSERT OR IGNORE INTO memory_task_dependencies VALUES(?,?)", taskId, row.task_id);
  }
  expand(botId: string, ref: string) {
    if(ref.startsWith('message:')) {
      if (!this.store.get("SELECT id FROM visible_agent_messages WHERE bot_id=? AND id=?",botId,ref.slice(8))) throw new Error('消息已删除');
      return {ref,sourceClass:'original',content:this.personal.source(botId,ref.slice(8)).content};
    }
    if(ref.startsWith('episode:')) return {ref,sourceClass:'synthesized',content:this.personal.source(botId,ref).content};
    throw new Error("来源已撤回或不可见");
  }
  async recall(botId: string, query: string, taskId?: string, found?: RetrievalResult) {
    if(this.personal.settings(botId).version){
      if(!this.personal.enabled(botId))return {status:'disabled',facts:[]};
      return {status:'available',facts:await this.personal.recall(botId,query,Math.min(2000,Math.floor(this.store.modelConfig(botId).contextWindow*.05)),taskId,found)};
    }
    return {status:'disabled',facts:[]};
  }
  async reflect(botId: string, query: string, taskId?: string) {
    query = text(query, 1000);
    const policy = this.store.get("SELECT * FROM bot_policies WHERE bot_id=?", botId);
    if (!policy || !policyTools(policy).includes("memory.search") || (taskId && this.store.get("SELECT bot_id FROM tasks WHERE id=? AND ended_at IS NULL", taskId)?.bot_id !== botId)) throw new Error("该助手无权综合记忆");
    if(this.personal.settings(botId).version) return this.personal.reflect(botId,query,taskId);
    return {status:'disabled',answers:[]};
  }
}
