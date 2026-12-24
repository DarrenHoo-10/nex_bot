import { publicGroupSession } from "../group-dispatch.ts";
// NexAgent `nex memory` and `nex kb` Core RPC service.
// Bridges device-forwarded `cli.memory.call` and `cli.kb.call` RPCs from live
// NexBot-launched CLI/MCP sessions to `UnifiedMemoryService` and `WikiKnowledgeService`.
//
// Permission policy (owner decision, 2026-12-16):
// - Read, create, update, create-book, links, embed: allowed directly (backed by
//   version history, audit records, secret checks, and soft-delete rollback).
// - Delete and forget (`nex memory delete|forget`, `nex kb delete`): MUST prompt for explicit owner
//   confirmation via a NexBot approval card (`ConfirmWaiter`) before soft-deleting.
import { shanghaiDate } from "../../../shared/cli-timeline.ts";
import { cliKey, type CliSessionKey, type CliSessionRef } from "../../../shared/cli-agents.ts";
import type { LibraryCover } from "../../../shared/memory-library.ts";
import type { MemoryModule } from "../memory.ts";
import { DAILY, followAlias, matterBook, namedProject, projectResolver } from "../matter-projects.ts";
import { Matters, REFERENCE, RELEASE_NOTE, type MatterScope } from "../matters.ts";
import { now, type CoreStore } from "../store.ts";
import {
  normalizeProjectKey,
  WORKSPACE_MEMORY_KINDS,
  type WorkspaceMemoryKind,
  type WorkspaceMemoryScope,
  type WorkspaceMemoryStatus,
} from "../unified-memory.ts";
import type { CliAgentHub, KbCallHandler, MemoryCallHandler } from "./hub.ts";

const MEMORY_CONFIRM_PREFIX = "nexbot:memory:";
const MEMORY_CONFIRM_TOOL = "nexbot:memory:confirm";
const KB_CONFIRM_PREFIX = "nexbot:kb:";
const KB_CONFIRM_TOOL = "nexbot:kb:confirm";
const DEFAULT_WAIT_MS = 540_000;
const CONFIRM_TTL_MS = 10 * 60_000;

interface ConfirmWaiter {
  deviceId: string;
  sessionKey: CliSessionKey;
  resolve: (allowed: boolean) => void;
  timer: NodeJS.Timeout;
}

const MAX_WIRE_ARRAY = 250;
const MAX_LINK_ARRAY = 80;
const MAX_VERSIONS_WIRE_BYTES = 128 * 1024;

function capArray<T>(list: T[], max = MAX_WIRE_ARRAY): { items: T[]; total: number; truncated: boolean } {
  return {
    items: list.slice(0, max),
    total: list.length,
    truncated: list.length > max,
  };
}

function compactPageForWire<T extends { outLinks: unknown[]; backLinks: unknown[]; brokenLinks: unknown[] }>(page: T) {
  const out = capArray(page.outLinks, MAX_LINK_ARRAY);
  const back = capArray(page.backLinks, MAX_LINK_ARRAY);
  const broken = capArray(page.brokenLinks, MAX_LINK_ARRAY);
  return {
    ...page,
    outLinks: out.items,
    outLinksTotal: out.total,
    backLinks: back.items,
    backLinksTotal: back.total,
    brokenLinks: broken.items,
    brokenLinksTotal: broken.total,
    linksTruncated: out.truncated || back.truncated || broken.truncated,
  };
}

function capVersionsByBytes<T>(versions: T[]): { items: T[]; total: number; truncated: boolean } {
  const items: T[] = [];
  let bytes = 0;
  // `versions` is ordered by `version DESC` (newest first); keep the newest 20 within the UTF-8 byte budget.
  const latest = versions.slice(0, 20);
  for (const v of latest) {
    const size = Buffer.byteLength(JSON.stringify(v), "utf8");
    if (items.length > 0 && bytes + size > MAX_VERSIONS_WIRE_BYTES) break;
    items.push(v);
    bytes += size;
  }
  return {
    items,
    total: versions.length,
    truncated: items.length < versions.length,
  };
}

const MAX_LIST_WIRE_BYTES = 256 * 1024;

function asStrictInt(value: unknown, fieldName: string): number | undefined {
  if (value === undefined || value === null || value === "") return undefined;
  const parsed = typeof value === "number" ? value : typeof value === "string" ? Number(value.trim()) : Number.NaN;
  if (!Number.isSafeInteger(parsed)) throw new Error(`参数 ${fieldName} 必须为整数`);
  return parsed;
}

function formatDate(ts: number): string {
  if (!ts) return "";
  return new Date(ts + 8 * 3_600_000).toISOString().slice(0, 16).replace("T", " ");
}

export class CliMemoryKbService {
  private readonly confirmWaiters = new Map<string, ConfirmWaiter>();
  private readonly unsubMemory: () => void;
  private readonly unsubKb: () => void;
  private readonly unsubMemoryAnswer: () => void;
  private readonly unsubKbAnswer: () => void;
  private readonly unsubDeviceOffline: () => void;
  private readonly unsubRequestClosed: () => void;

  constructor(
    private readonly store: CoreStore,
    private readonly memory: MemoryModule,
    private readonly hub: CliAgentHub,
  ) {
    this.unsubMemory = this.hub.onMemoryCall(this.handleMemory);
    this.unsubKb = this.hub.onKbCall(this.handleKb);
    const onAnswer = async (request: { id: string }, decision: string) => {
      const waiter = this.confirmWaiters.get(request.id);
      if (waiter) {
        this.confirmWaiters.delete(request.id);
        clearTimeout(waiter.timer);
        waiter.resolve(decision === "allow");
      }
      return { outcome: "ok" as const };
    };
    this.unsubMemoryAnswer = this.hub.onCoreAnswer(onAnswer, MEMORY_CONFIRM_PREFIX);
    this.unsubKbAnswer = this.hub.onCoreAnswer(onAnswer, KB_CONFIRM_PREFIX);
    this.unsubDeviceOffline = this.hub.onDeviceOffline((deviceId) => {
      for (const [requestId, waiter] of this.confirmWaiters) {
        if (waiter.deviceId !== deviceId) continue;
        this.confirmWaiters.delete(requestId);
        clearTimeout(waiter.timer);
        waiter.resolve(false);
      }
    });
    this.unsubRequestClosed = this.hub.onRequestClosed((requestId) => {
      const waiter = this.confirmWaiters.get(requestId);
      if (!waiter) return;
      this.confirmWaiters.delete(requestId);
      clearTimeout(waiter.timer);
      waiter.resolve(false);
    });
  }

  close(): void {
    this.unsubMemory();
    this.unsubKb();
    this.unsubMemoryAnswer();
    this.unsubKbAnswer();
    this.unsubDeviceOffline();
    this.unsubRequestClosed();
    for (const [requestId, waiter] of this.confirmWaiters) {
      clearTimeout(waiter.timer);
      this.hub.closeCoreRequest(requestId, "gone");
      waiter.resolve(false);
    }
    this.confirmWaiters.clear();
  }

  /** Null for a session whose folder does not name a project. */
  private sessionProjectKey(deviceId: string, ref: CliSessionRef): string | null {
    const row = this.store.get("SELECT cwd,repo_root FROM cli_agent_sessions WHERE key=?", cliKey(deviceId, ref));
    return row?.cwd ? projectResolver(this.store)(row.cwd, row.repo_root, deviceId) : null;
  }

  /** Where unified memory find searches: everywhere with the session's project first, or in the one project that was named. */
  private matterScope(deviceId: string, ref: CliSessionRef, args: Record<string, unknown>): MatterScope | undefined {
    if (args.kind || args.includeKb) return;
    const all = args.all === true || args.project === "all", named = typeof args.project === "string" && !["", "auto", "all"].includes(args.project.trim());
    const key = all ? null : this.resolveProjectArg(deviceId, ref, args.project, false);
    // `--project workspace` asks for what belongs to no project, and a project without pages only has single memories.
    if (named && !(key && matterBook(this.store, key))) return;
    if (args.projectOnly === true && !key) return;
    const projectOnly = args.projectOnly === true;
    return { key, others: !named && !projectOnly, projectOnly };
  }

  private resolveProjectArg(deviceId: string, ref: CliSessionRef, rawProject: unknown, allFlag: boolean): string | null {
    if (allFlag) return null;
    if (typeof rawProject === "string") {
      const trimmed = rawProject.trim();
      if (!trimmed || trimmed === "auto") return this.sessionProjectKey(deviceId, ref);
      if (trimmed === "all" || trimmed === "global" || trimmed === "workspace") return null;
      const key = normalizeProjectKey(trimmed), named = namedProject(this.store, trimmed);
      return named?.exists ? named.key : key && followAlias(this.store, key);
    }
    return this.sessionProjectKey(deviceId, ref);
  }

  private async requestDeleteConfirmation(
    deviceId: string,
    sessionKey: CliSessionKey,
    tool: typeof MEMORY_CONFIRM_TOOL | typeof KB_CONFIRM_TOOL,
    summary: string,
    detail: string,
  ): Promise<boolean> {
    const requestId = this.hub.addCoreRequest(sessionKey, {
      kind: "permission",
      tool,
      summary,
      detail,
      expiresAt: now() + CONFIRM_TTL_MS,
    });
    if (!requestId) throw new Error("无法发起删除确认卡片，请确认当前会话在线");
    return await new Promise<boolean>((resolve) => {
      const timer = setTimeout(() => {
        if (!this.confirmWaiters.delete(requestId)) return;
        this.hub.closeCoreRequest(requestId, "timeout");
        resolve(false);
      }, DEFAULT_WAIT_MS);
      timer.unref?.();
      this.confirmWaiters.set(requestId, { deviceId, sessionKey, resolve, timer });
    });
  }

  private explainNonNoteTarget(memId: string, rawId: string, command: "update" | "delete" | "forget"): string {
    const isUpdate = command === "update";
    const note = this.store.get(
      "SELECT status, scope FROM workspace_memories WHERE id=? AND workspace_id=? AND owner_user_id=?",
      memId,
      this.store.workspace,
      this.store.owner,
    );
    if (note) {
      if (note.scope === "bot") {
        return isUpdate
          ? "这是助手私有笔记，不能通过 CLI 修改，请到 NexBot 里处理"
          : "这是助手私有笔记，不能通过 CLI 删除，请到 NexBot 里删除";
      }
      if (note.status !== "active") {
        if (isUpdate) return "该记忆已失效或已删除，无法直接更新";
        return command === "forget" ? "该记忆已彻底遗忘" : "该记忆已删除";
      }
    }
    const doc = this.store.get(
      `SELECT d.scope FROM memory_documents d LEFT JOIN kb_books b ON b.id=d.book_id
       WHERE d.workspace_id=? AND d.owner_user_id=? AND d.status='active'
         AND (d.id=? OR d.page_slug IN (?,?) OR (b.slug IS NOT NULL AND b.slug || '/' || d.page_slug IN (?,?)))
       LIMIT 1`,
      this.store.workspace,
      this.store.owner,
      memId,
      memId,
      rawId,
      memId,
      rawId,
    );
    if (doc) {
      if (doc.scope === "bot") {
        return isUpdate
          ? "这是助手的私人记忆文档，不能通过 CLI 修改，请到 NexBot 里处理"
          : "这是助手的私人记忆文档，不能通过 CLI 删除，请到 NexBot 里删除";
      }
      return isUpdate
        ? "这是事项页或知识库页面，请用 nex kb update <知识库> [页标识] 修改"
        : "这是事项页或知识库页面，请用 nex kb delete <知识库> [页标识] 删除";
    }
    const autoMem = this.store.get(
      `SELECT 1 AS ok FROM assistant_memories m JOIN bots b ON b.id=m.bot_id
       WHERE m.id=? AND b.workspace_id=? AND b.owner_user_id=? AND m.status='active'
       LIMIT 1`,
      memId,
      this.store.workspace,
      this.store.owner,
    );
    if (autoMem) {
      return isUpdate
        ? "这是助手的自动记忆，不能通过 CLI 修改；请用 nex memory save --text <内容> 新记一条，或到 NexBot 里处理"
        : "这是助手的自动记忆，不能通过 CLI 删除，请到 NexBot 里删除";
    }
    return "记忆不存在";
  }

  private handleMemory: MemoryCallHandler = async (deviceId, ref, command, args) => {
    const sessionKey = cliKey(deviceId, ref);
    if (publicGroupSession(this.store, sessionKey)) return { ok: false, error: "含外部 Bot 的群协作不能访问私人记忆和知识库" };
    const actor = `cli-session:${sessionKey}`;

    try {
      switch (command) {
        case "recall": {
          const query = typeof args.query === "string" ? args.query.trim() : "";
          if (!query) return { ok: false, error: "用法: nex find <问题>" };
          const allScopes = args.all === true || args.project === "all";
          const projectKey = this.resolveProjectArg(deviceId, ref, args.project, allScopes);
          const kindRaw = typeof args.kind === "string" ? args.kind.trim() : undefined;
          const kinds = kindRaw && WORKSPACE_MEMORY_KINDS.includes(kindRaw as WorkspaceMemoryKind)
            ? [kindRaw as WorkspaceMemoryKind]
            : undefined;
          const requestedLimit = asStrictInt(args.limit, "limit");
          const scope = this.matterScope(deviceId, ref, args);
          if (scope) return await new Matters(this.store, sessionKey, this.hub, this.memory.retrieval, this.memory.personal).find(query, scope, requestedLimit);
          const limit = requestedLimit ?? 8;
          const result = await this.memory.unified.recall(query, {
            projectKey,
            projectOnly: args.projectOnly === true,
            allScopes,
            kinds,
            includeKb: args.includeKb === true,
            limit,
          });
          if (!result.hits.length) {
            return {
              ok: true,
              text: `未召回与「${query}」相关的记忆${projectKey ? `（项目 ${projectKey}）` : ""}。`,
              data: { ...result, projectKey },
            };
          }
          const header = `召回 ${result.hits.length} 条记忆${projectKey ? `（项目 ${projectKey} + 全局）` : allScopes ? "（全库）" : "（工作区全局）"} · ${[
            result.vector ? "向量" : "BM25",
            result.reranked ? "重排" : null,
          ].filter(Boolean).join("+")}（内容冲突时，以日期较新的为准）`;
          const lines = result.hits.map((h, i) => {
            const loc = h.source === "kb"
              ? `[知识库 ${h.bookSlug ?? ""}/${h.pageSlug ?? ""}]`
              : `[${h.kind}${h.projectKey ? ` · ${h.projectKey}` : " · workspace"}]`;
            const date = Number.isFinite(h.updatedAt) && h.updatedAt > 0 ? shanghaiDate(h.updatedAt) : "";
            const meta = [date, `${h.id} v${h.version}`, `分数 ${h.score}`].filter(Boolean).join(", ");
            const cleanTitle = h.title.trim();
            const cleanSnippet = h.snippet.trim();
            if (!cleanTitle || (cleanSnippet && cleanSnippet.replace(/^#+\s*/, "").startsWith(cleanTitle))) {
              return `${i + 1}. ${loc} (${meta})\n   ${cleanSnippet || cleanTitle}`;
            }
            return `${i + 1}. ${loc} ${cleanTitle} (${meta})\n   ${cleanSnippet}`;
          });
          return { ok: true, text: [header, ...lines].join("\n"), data: { ...result, projectKey } };
        }

        case "list": {
          const allScopes = args.all === true || args.project === "all";
          const projectKey = this.resolveProjectArg(deviceId, ref, args.project, allScopes);
          const kindRaw = typeof args.kind === "string" ? args.kind.trim() : undefined;
          const kind = kindRaw && WORKSPACE_MEMORY_KINDS.includes(kindRaw as WorkspaceMemoryKind)
            ? (kindRaw as WorkspaceMemoryKind)
            : undefined;
          const statusRaw = typeof args.status === "string" ? args.status.trim() : "active";
          const status = (["active", "superseded", "deleted", "all"].includes(statusRaw)
            ? statusRaw
            : "active") as WorkspaceMemoryStatus | "all";
          const limit = asStrictInt(args.limit, "limit") ?? 30;
          const { items, total } = this.memory.unified.listWithTotal({
            projectKey,
            projectOnly: args.projectOnly === true,
            allScopes,
            kind,
            status,
            limit,
          });
          if (!items.length) {
            return { ok: true, text: "暂无匹配的记忆。", data: { items: [], total, truncated: false, projectKey } };
          }
          const summaryItems: Array<{
            id: string;
            scope: string;
            projectKey: string | null;
            kind: string;
            title: string;
            snippet: string;
            chars: number;
            tags: string[];
            sourceKind: string;
            status: string;
            version: number;
            updatedAt: number;
          }> = [];
          let wireBytes = 0;
          for (const m of items) {
            const summary = {
              id: m.id,
              scope: m.scope,
              projectKey: m.projectKey,
              kind: m.kind,
              title: m.title,
              snippet: m.content.replace(/\s+/g, " ").trim().slice(0, 200),
              chars: m.content.length,
              tags: m.tags,
              sourceKind: m.sourceKind,
              status: m.status,
              version: m.version,
              updatedAt: m.updatedAt,
            };
            const size = Buffer.byteLength(JSON.stringify(summary), "utf8");
            if (summaryItems.length > 0 && wireBytes + size > MAX_LIST_WIRE_BYTES) break;
            summaryItems.push(summary);
            wireBytes += size;
          }
          const truncated = summaryItems.length < total;
          const lines = summaryItems.map(
            (m) => `${m.id}  v${m.version}  [${m.kind}]  ${m.projectKey ?? "workspace"}  ${m.title} (${formatDate(m.updatedAt)})`,
          );
          if (truncated) lines.push(`... 共 ${total} 条，已截断显示前 ${summaryItems.length} 条`);
          return {
            ok: true,
            text: lines.join("\n"),
            data: { items: summaryItems, total, truncated, projectKey },
          };
        }

        case "show": {
          const memId = typeof args.id === "string" ? args.id.trim() : typeof args.memoryId === "string" ? args.memoryId.trim() : "";
          if (!memId) return { ok: false, error: "用法: nex find --open <标识>" };
          const all = args.all === true || args.project === "all";
          const named = typeof args.project === "string" && !["", "auto", "all"].includes(args.project.trim());
          const showKey = all ? null : this.resolveProjectArg(deviceId, ref, args.project, false);
          const scope: MatterScope = { key: showKey, others: !named && args.projectOnly !== true, projectOnly: args.projectOnly === true };
          const matters = new Matters(this.store, sessionKey, this.hub, this.memory.retrieval, this.memory.personal);
          const started = now();
          if (memId.startsWith("cli:") || memId.startsWith("message:")) {
            return await matters.source(memId, scope);
          }
          const stripped = memId.startsWith("memory:") ? memId.slice("memory:".length) : memId;
          const noteRow = this.store.get(
            "SELECT id, scope FROM workspace_memories WHERE id=? AND workspace_id=? AND owner_user_id=?",
            stripped,
            this.store.workspace,
            this.store.owner,
          );
          if (!noteRow) {
            return matters.open(memId, scope);
          }
          if (noteRow.scope === "bot") {
            matters.record(scope.key, "open", memId, [], started);
            return { ok: false, error: "这条记忆不能在这里看，请到 NexBot 里查看" };
          }
          const detail = this.memory.unified.get(stripped, { excludeBotScope: true });
          matters.record(scope.key, "open", memId, [detail.id], started);
          const cappedVersions = capVersionsByBytes(detail.versions);
          const cappedSupersedes = capArray(detail.supersedesIds, MAX_LINK_ARRAY);
          const lines = [
            `ID: ${detail.id}  v${detail.version}  状态: ${detail.status}`,
            `范围: ${detail.scope}${detail.projectKey ? ` (${detail.projectKey})` : ""}  类型: ${detail.kind}  来源: ${detail.sourceKind}${detail.sourceRef ? ` (${detail.sourceRef})` : ""}`,
            ...(detail.tags.length ? [`标签: ${detail.tags.join(", ")}`] : []),
            ...(detail.supersededBy ? [`已被取代: ${detail.supersededBy}`] : []),
            ...(detail.supersedesIds.length ? [`取代旧记忆: ${detail.supersedesIds.slice(0, 20).join(", ")}`] : []),
            `标题: ${detail.title}`,
            "---",
            REFERENCE,
            detail.content,
            RELEASE_NOTE,
          ];
          return {
            ok: true,
            text: lines.join("\n"),
            data: {
              item: {
                ...detail,
                versions: cappedVersions.items,
                versionsTotal: cappedVersions.total,
                versionsTruncated: cappedVersions.truncated,
                supersedesIds: cappedSupersedes.items,
                supersedesTotal: cappedSupersedes.total,
              },
            },
          };
        }

        case "create": {
          const content =
            typeof args.content === "string"
              ? args.content
              : typeof args.body === "string"
                ? args.body
                : typeof args.text === "string"
                  ? args.text
                  : "";
          if (!content.trim()) return { ok: false, error: "用法: nex memory save --text <内容> 或 --file <路径>" };
          const scopeRaw = typeof args.scope === "string" ? args.scope.trim() : undefined;
          if (scopeRaw === "bot") return { ok: false, error: "CLI 暂不支持 --scope bot，请使用 workspace 或 project" };
          const rawProjectArg = typeof args.project === "string" ? args.project.trim() : "";
          const rawProjectLower = rawProjectArg.toLowerCase();
          if (rawProjectLower === "all") {
            return { ok: false, error: "写入记忆不能使用 --project all，请指定具体项目或使用 --scope workspace" };
          }
          if (scopeRaw === "project" && (rawProjectLower === "workspace" || rawProjectLower === "global")) {
            return { ok: false, error: `参数冲突：--scope project 不能与 --project ${rawProjectArg} 同时使用` };
          }
          if (
            scopeRaw === "workspace" &&
            rawProjectArg &&
            rawProjectLower !== "workspace" &&
            rawProjectLower !== "global" &&
            rawProjectLower !== "auto"
          ) {
            return { ok: false, error: `参数冲突：--scope workspace 不能与 --project ${rawProjectArg} 同时使用` };
          }
          let explicitWorkspace =
            scopeRaw === "workspace" || rawProjectLower === "workspace" || rawProjectLower === "global";
          let projectKey: string | null = null;
          if (!explicitWorkspace) {
            if (rawProjectArg && rawProjectLower !== "auto") {
              projectKey = this.resolveProjectArg(deviceId, ref, rawProjectArg, false);
              if (!projectKey) return { ok: false, error: `无效的项目标识「${rawProjectArg}」` };
            } else {
              projectKey = this.sessionProjectKey(deviceId, ref);
            }
            if (projectKey === DAILY) {
              explicitWorkspace = true;
              projectKey = null;
            } else if (!projectKey) {
              // Never silently expand a project/auto write into global workspace memory when project detection fails.
              return { ok: false, error: "无法从当前会话目录识别项目标识，请显式指定 --project <项目名> 或 --scope workspace" };
            }
          }
          const scope: WorkspaceMemoryScope = explicitWorkspace ? "workspace" : "project";
          const kindRaw = typeof args.kind === "string" ? args.kind.trim() : "fact";
          const kind = WORKSPACE_MEMORY_KINDS.includes(kindRaw as WorkspaceMemoryKind)
            ? (kindRaw as WorkspaceMemoryKind)
            : "fact";
          const tags = Array.isArray(args.tags)
            ? (args.tags as string[])
            : typeof args.tags === "string"
              ? args.tags.split(/[,，\s]+/).filter(Boolean)
              : [];
          const syncEmbed = args.syncEmbed === true || args.sync === true;
          const res = await this.memory.unified.create({
            scope,
            projectKey,
            kind,
            title: typeof args.title === "string" ? args.title : undefined,
            content,
            tags,
            sourceKind: "cli",
            sourceRef: sessionKey,
            actor,
            syncEmbed,
          });
          if (res.created && !syncEmbed) void this.memory.unified.embedOne(res.item).catch(() => {});
          const verb = res.deduplicated ? "已存在相同记忆（自动去重）" : "已写入记忆";
          const suffix = res.stale ? "（同步嵌入期间该记录已变更或已清理）" : res.item.title ? `  ${res.item.title}` : "";
          return {
            ok: true,
            text: `${verb}: ${res.item.id}  v${res.item.version}  [${res.item.kind}]  ${res.item.projectKey ?? "workspace"}${suffix}`,
            data: res,
          };
        }

        case "update": {
          const rawId = typeof args.id === "string" ? args.id.trim() : typeof args.memoryId === "string" ? args.memoryId.trim() : "";
          const memId = rawId.startsWith("memory:") ? rawId.slice("memory:".length) : rawId;
          if (!memId) return { ok: false, error: "用法: nex memory save <标识> --text <新内容> [--supersede]" };
          const noteRow = this.store.get(
            "SELECT status, scope FROM workspace_memories WHERE id=? AND workspace_id=? AND owner_user_id=?",
            memId,
            this.store.workspace,
            this.store.owner,
          );
          if (!noteRow || noteRow.scope === "bot" || noteRow.status !== "active") {
            return { ok: false, error: this.explainNonNoteTarget(memId, rawId, "update") };
          }
          const content =
            typeof args.content === "string"
              ? args.content
              : typeof args.body === "string"
                ? args.body
                : typeof args.text === "string"
                  ? args.text
                  : undefined;
          const kindRaw = typeof args.kind === "string" ? args.kind.trim() : undefined;
          const kind = kindRaw && WORKSPACE_MEMORY_KINDS.includes(kindRaw as WorkspaceMemoryKind)
            ? (kindRaw as WorkspaceMemoryKind)
            : undefined;
          const tags =
            args.tags !== undefined
              ? Array.isArray(args.tags)
                ? (args.tags as string[])
                : typeof args.tags === "string"
                  ? args.tags.split(/[,，\s]+/).filter(Boolean)
                  : undefined
              : undefined;
          const syncEmbed = args.syncEmbed === true || args.sync === true;
          const res = await this.memory.unified.update({
            id: memId,
            title: typeof args.title === "string" ? args.title : undefined,
            content,
            kind,
            tags,
            expectedVersion: asStrictInt(args.expectedVersion ?? args.version, "version"),
            supersede: args.supersede === true,
            actor,
            sourceKind: "cli",
            sourceRef: sessionKey,
            syncEmbed,
            excludeBotScope: true,
          });
          if (!syncEmbed) void this.memory.unified.embedOne(res.item).catch(() => {});
          const titleSuffix = res.stale
            ? "（同步嵌入期间该记录已变更或已清理）"
            : res.item.title
              ? `（${res.item.title}）`
              : "";
          const msg = res.supersededId
            ? `已用新记忆 ${res.item.id} 取代旧记忆 ${res.supersededId}${titleSuffix}`
            : `已更新记忆 ${res.item.id} 至 v${res.item.version}${titleSuffix}`;
          return { ok: true, text: msg, data: res };
        }

        case "delete": {
          const rawId = typeof args.id === "string" ? args.id.trim() : typeof args.memoryId === "string" ? args.memoryId.trim() : "";
          const memId = rawId.startsWith("memory:") ? rawId.slice("memory:".length) : rawId;
          if (!memId) return { ok: false, error: "用法: nex memory delete <标识> [--purge] [--version <v>]" };
          const noteRow = this.store.get(
            "SELECT status, scope FROM workspace_memories WHERE id=? AND workspace_id=? AND owner_user_id=?",
            memId,
            this.store.workspace,
            this.store.owner,
          );
          if (!noteRow || noteRow.scope === "bot" || noteRow.status === "deleted") {
            return { ok: false, error: this.explainNonNoteTarget(memId, rawId, "delete") };
          }
          const preview = this.memory.unified.get(memId, { excludeBotScope: true });
          const expectedVersion = asStrictInt(args.expectedVersion ?? args.version, "version");
          if (expectedVersion !== undefined && expectedVersion !== preview.version) {
            return { ok: false, error: `记忆版本已变化（当前 v${preview.version}）` };
          }
          const connGen = this.hub.linkGen(deviceId);
          const sessionGen = this.hub.sessionLiveGen(deviceId, ref);
          const excerpt = preview.content.replace(/\s+/g, " ").trim().slice(0, 140);
          const approved = await this.requestDeleteConfirmation(
            deviceId,
            sessionKey,
            MEMORY_CONFIRM_TOOL,
            `删除记忆「${preview.title}」`,
            `将删除 ${preview.projectKey ?? "workspace"} 中的记忆 ${preview.id}（v${preview.version}，类型 ${preview.kind}）：${excerpt}${preview.content.length > 140 ? "…" : ""}`,
          );
          if (!approved) return { ok: false, error: "用户拒绝或删除审批超时，未执行删除" };
          if (!this.hub.isCallContextLive(deviceId, ref, connGen, sessionGen)) {
            return { ok: false, error: "会话或设备连接已中断，已取消删除" };
          }
          const deleted = this.memory.unified.delete(memId, expectedVersion ?? preview.version, actor, { excludeBotScope: true });
          return { ok: true, text: `已删除记忆 ${deleted.id}（${deleted.title}）`, data: deleted };
        }

        case "forget": {
          const rawId = typeof args.id === "string" ? args.id.trim() : typeof args.memoryId === "string" ? args.memoryId.trim() : "";
          const memId = rawId.startsWith("memory:") ? rawId.slice("memory:".length) : rawId;
          if (!memId) return { ok: false, error: "用法: nex memory delete <标识> --purge [--version <v>]" };
          const noteRow = this.store.get(
            "SELECT status, scope FROM workspace_memories WHERE id=? AND workspace_id=? AND owner_user_id=?",
            memId,
            this.store.workspace,
            this.store.owner,
          );
          if (!noteRow || noteRow.scope === "bot" || noteRow.status === "deleted") {
            return { ok: false, error: this.explainNonNoteTarget(memId, rawId, "forget") };
          }
          const preview = this.memory.unified.get(memId, { excludeBotScope: true });
          const expectedVersion = asStrictInt(args.expectedVersion ?? args.version, "version");
          if (expectedVersion !== undefined && expectedVersion !== preview.version) {
            return { ok: false, error: `记忆版本已变化（当前 v${preview.version}）` };
          }
          const connGen = this.hub.linkGen(deviceId);
          const sessionGen = this.hub.sessionLiveGen(deviceId, ref);
          const excerpt = preview.content.replace(/\s+/g, " ").trim().slice(0, 140);
          const approved = await this.requestDeleteConfirmation(
            deviceId,
            sessionKey,
            MEMORY_CONFIRM_TOOL,
            `彻底遗忘记忆「${preview.title}」`,
            `将清理 ${preview.projectKey ?? "workspace"} 中的记忆 ${preview.id}（v${preview.version}，类型 ${preview.kind}）及其历史版本和取代链：${excerpt}${preview.content.length > 140 ? "…" : ""}`,
          );
          if (!approved) return { ok: false, error: "用户拒绝或清理审批超时，未执行彻底遗忘" };
          if (!this.hub.isCallContextLive(deviceId, ref, connGen, sessionGen)) {
            return { ok: false, error: "会话或设备连接已中断，已取消彻底遗忘" };
          }
          const forgotten = this.memory.unified.forget(memId, expectedVersion ?? preview.version, actor, { excludeBotScope: true });
          return { ok: true, text: `已彻底遗忘记忆 ${forgotten.id}（${forgotten.title}，共清理 ${forgotten.count} 条记录）`, data: forgotten };
        }

        case "embed": {
          const limit = asStrictInt(args.limit, "limit") ?? 64;
          const res = await this.memory.unified.embedPending(limit);
          if (!res.embeddingEnabled) {
            const text = res.embedded > 0
              ? `向量化已中断：本次已嵌入 ${res.embedded} 条，随后 Embedding 服务被关闭。`
              : "未启用 Embedding 服务，未执行向量化（可在设置中启用后重试）。";
            return { ok: true, text, data: res };
          }
          return {
            ok: true,
            text: `向量化完成：本次嵌入 ${res.embedded} 条，剩余待嵌入 ${res.pending} 条。`,
            data: res,
          };
        }

        case "status": {
          const summary = this.memory.unified.status();
          const coverageLine = summary.embeddingEnabled
            ? `向量覆盖: ${summary.embeddedCount}/${summary.totalActive}（待嵌入 ${summary.pendingEmbedCount} 条）`
            : `向量覆盖: 未启用 Embedding（活跃 ${summary.totalActive} 条）`;
          const lines = [
            `活跃记忆: ${summary.totalActive} 条（历史取代 ${summary.totalSuperseded} 条）`,
            coverageLine,
            `Embedding: ${summary.embeddingEnabled ? summary.embeddingModel : "未启用"} · Rerank: ${summary.rerankEnabled ? summary.rerankModel : "未启用"}`,
            ...summary.projects.slice(0, 12).map((p) => `  - ${p.projectKey}: ${p.active} 条（已向量化 ${p.embedded}）`),
          ];
          return { ok: true, text: lines.join("\n"), data: { status: summary } };
        }

        default:
          return { ok: false, error: `未知的记忆子命令: ${command}` };
      }
    } catch (error) {
      return { ok: false, error: error instanceof Error ? error.message : "记忆命令执行失败" };
    }
  };

  private handleKb: KbCallHandler = async (deviceId, ref, command, args) => {
    const sessionKey = cliKey(deviceId, ref);
    if (publicGroupSession(this.store, sessionKey)) return { ok: false, error: "含外部 Bot 的群协作不能访问私人记忆和知识库" };
    const actor = `cli-session:${sessionKey}`;

    try {
      switch (command) {
        case "list": {
          const query = typeof args.query === "string" ? args.query : undefined;
          const scope = args.scope === "bot" || args.scope === "workspace" ? args.scope : undefined;
          const allBooks = this.memory.kb.listBooks(query, scope);
          const capped = capArray(allBooks);
          if (!allBooks.length) {
            return { ok: true, text: query?.trim() ? `没有匹配「${query.trim()}」的知识库。` : "书架上暂无知识库文档。", data: { books: [] } };
          }
          const lines = capped.items.map(
            (b) => `${b.slug}  「${b.title}」  ${b.pageCount} 页 · ${b.totalChars} 字 · v${b.version} (${formatDate(b.updatedAt)})`,
          );
          if (capped.truncated) lines.push(`（仅显示前 ${capped.items.length} / ${capped.total} 本）`);
          return { ok: true, text: lines.join("\n"), data: { books: capped.items, total: capped.total, truncated: capped.truncated } };
        }

        case "toc": {
          const bookRef = typeof args.book === "string" ? args.book.trim() : "";
          if (!bookRef) return { ok: false, error: "用法: nex kb toc <知识库名或slug>" };
          const toc = this.memory.kb.toc(bookRef);
          const cappedPages = capArray(toc.pages);
          const cappedBroken = capArray(toc.brokenLinks);
          const cappedOrphans = capArray(toc.orphanSlugs);
          const lines = [
            `知识库: 「${toc.book.title}」 (${toc.book.slug}) · ${toc.pages.length} 页 · ${toc.book.totalChars} 字`,
            ...(toc.book.description ? [`简介: ${toc.book.description}`] : []),
            ...cappedPages.items.map(
              (p) => `  - ${p.isIndex ? "[索引] " : ""}${p.slug} · ${p.title} (v${p.version}, ${p.chars}字, 出链${p.outLinkCount}/反链${p.backLinkCount})${p.summary ? ` — ${p.summary}` : ""}`,
            ),
            ...(cappedBroken.total ? [`未解析双链: ${cappedBroken.items.slice(0, 30).map((b) => `${b.fromSlug} -> [[${b.target}]]`).join("；")}${cappedBroken.total > 30 ? ` 等 ${cappedBroken.total} 处` : ""}`] : []),
            ...(cappedOrphans.total ? [`无反向引用的孤立页: ${cappedOrphans.items.slice(0, 30).join("、")}`] : []),
          ];
          return {
            ok: true,
            text: lines.join("\n"),
            data: {
              toc: {
                book: toc.book,
                indexPage: toc.indexPage,
                pages: cappedPages.items,
                pagesTotal: cappedPages.total,
                brokenLinks: cappedBroken.items,
                brokenLinksTotal: cappedBroken.total,
                orphanSlugs: cappedOrphans.items,
                truncated: cappedPages.truncated || cappedBroken.truncated || cappedOrphans.truncated,
              },
            },
          };
        }

        case "read": {
          const bookRef = typeof args.book === "string" ? args.book.trim() : "";
          if (!bookRef) return { ok: false, error: "用法: nex kb read <知识库> [页标识]" };
          const pageRef = typeof args.page === "string" && args.page.trim() ? args.page.trim() : undefined;
          const detail = this.memory.kb.read(bookRef, pageRef);
          const header = [
            `「${detail.bookTitle}」 / ${detail.title} (${detail.bookSlug}/${detail.slug} · v${detail.version} · ${detail.chars}字)`,
            ...(detail.summary ? [`摘要: ${detail.summary}`] : []),
            ...(detail.outLinks.length ? [`关联页: ${detail.outLinks.slice(0, 30).map((l) => `[[${l.pageSlug}|${l.title}]]`).join("、")}`] : []),
            ...(detail.backLinks.length ? [`被引用自: ${detail.backLinks.slice(0, 30).map((l) => `[[${l.pageSlug}|${l.title}]]`).join("、")}`] : []),
            "---",
            detail.content,
          ];
          return {
            ok: true,
            text: header.join("\n"),
            data: { page: compactPageForWire(detail) },
          };
        }

        case "search": {
          const query = typeof args.query === "string" ? args.query.trim() : "";
          if (!query) return { ok: false, error: "用法: nex kb search <查询词> [--book <知识库>]" };
          const bookRef = typeof args.book === "string" && args.book.trim() ? args.book.trim() : undefined;
          const limit = asStrictInt(args.limit, "limit") ?? 8;
          const res = await this.memory.kb.search(query, bookRef, limit, undefined, "workspace");
          if (!res.hits.length) {
            return { ok: true, text: `知识库中未找到与「${query}」相关的内容。`, data: res };
          }
          const lines = res.hits.map(
            (h, i) => `${i + 1}. 「${h.bookTitle}」/${h.pageTitle} (${h.bookSlug}/${h.pageSlug} v${h.version}, 分数 ${h.score})\n   ${h.snippet}`,
          );
          return { ok: true, text: lines.join("\n"), data: res };
        }

        case "create-book": {
          const title = typeof args.title === "string" ? args.title.trim() : "";
          if (!title) return { ok: false, error: "用法: nex kb create-book --title <书名> [--slug <标识>] [--description <简介>] [--file <索引页md>]" };
          if (args.scope === "bot") return { ok: false, error: "CLI 暂不支持 --scope bot，请使用 workspace" };
          const indexContent = typeof args.body === "string" ? args.body : typeof args.content === "string" ? args.content : undefined;
          const syncEmbed = args.syncEmbed === true || args.sync === true;
          const res = await this.memory.kb.createBook({
            title,
            slug: typeof args.slug === "string" ? args.slug : undefined,
            description: typeof args.description === "string" ? args.description : undefined,
            scope: "workspace",
            cover: typeof args.cover === "string" ? (args.cover as LibraryCover) : undefined,
            indexContent,
            actor,
            syncEmbed,
          });
          const lines = [`已创建知识库「${res.book.title}」 (${res.book.slug})`, ...res.warnings.map((w) => `提示: ${w}`)];
          return { ok: true, text: lines.join("\n"), data: { book: res.book, indexPage: compactPageForWire(res.indexPage), warnings: res.warnings } };
        }

        case "create": {
          const bookRef = typeof args.book === "string" ? args.book.trim() : "";
          const title = typeof args.title === "string" ? args.title.trim() : "";
          const content = typeof args.body === "string" ? args.body : typeof args.content === "string" ? args.content : typeof args.text === "string" ? args.text : "";
          if (!bookRef || !title || !content.trim()) {
            return { ok: false, error: "用法: nex kb create --book <知识库> --title <页标题> --file <md路径> [--slug <页标识>] [--index]" };
          }
          if (args.scope === "bot") return { ok: false, error: "CLI 暂不支持 --scope bot，请使用 workspace" };
          const syncEmbed = args.syncEmbed === true || args.sync === true;
          const res = await this.memory.kb.createPage({
            book: bookRef,
            title,
            slug: typeof args.slug === "string" ? args.slug : undefined,
            content,
            summary: typeof args.summary === "string" ? args.summary : undefined,
            order: asStrictInt(args.order, "order"),
            isIndex: args.index === true || args.isIndex === true,
            scope: "workspace",
            requiredScope: "workspace",
            actor,
            syncEmbed,
          });
          const lines = [
            `已在「${res.book.title}」中创建页面「${res.page.title}」 (${res.book.slug}/${res.page.slug} · v${res.page.version} · ${res.page.chars}字)`,
            ...res.warnings.map((w) => `提示: ${w}`),
          ];
          return { ok: true, text: lines.join("\n"), data: { book: res.book, page: compactPageForWire(res.page), warnings: res.warnings } };
        }

        case "update": {
          const bookRef = typeof args.book === "string" ? args.book.trim() : "";
          if (!bookRef) return { ok: false, error: "用法: nex kb update <知识库> [页标识] --file <md路径> [--version <v>]" };
          const pageRef = typeof args.page === "string" && args.page.trim() ? args.page.trim() : undefined;
          const content = typeof args.body === "string" ? args.body : typeof args.content === "string" ? args.content : typeof args.text === "string" ? args.text : undefined;
          const syncEmbed = args.syncEmbed === true || args.sync === true;
          const res = await this.memory.kb.updatePage({
            book: bookRef,
            page: pageRef,
            title: typeof args.title === "string" ? args.title : undefined,
            content,
            summary: typeof args.summary === "string" ? args.summary : undefined,
            order: asStrictInt(args.order, "order"),
            expectedVersion: asStrictInt(args.expectedVersion ?? args.version, "version"),
            requiredScope: "workspace",
            actor,
            syncEmbed,
          });
          const lines = [
            `已更新「${res.page.bookTitle}」/${res.page.title} 至 v${res.page.version}（${res.page.chars}字）`,
            ...res.warnings.map((w) => `提示: ${w}`),
          ];
          return { ok: true, text: lines.join("\n"), data: { page: compactPageForWire(res.page), warnings: res.warnings } };
        }

        case "links": {
          const bookRef = typeof args.book === "string" ? args.book.trim() : "";
          if (!bookRef) return { ok: false, error: "用法: nex kb links <知识库>" };
          const toc = this.memory.kb.toc(bookRef);
          const cappedBroken = capArray(toc.brokenLinks);
          const cappedPages = capArray(toc.pages);
          const cappedOrphans = capArray(toc.orphanSlugs);
          const lines = [
            `知识库「${toc.book.title}」互链体检：共 ${toc.pages.length} 页`,
            `未解析双链: ${toc.brokenLinks.length} 处`,
            ...cappedBroken.items.slice(0, 50).map((b) => `  - ${b.fromSlug} -> [[${b.target}]]`),
            ...(toc.brokenLinks.length > 50 ? [`  … 其余 ${toc.brokenLinks.length - 50} 处已省略`] : []),
            `无反链孤立页: ${toc.orphanSlugs.length} 页${toc.orphanSlugs.length ? `（${toc.orphanSlugs.slice(0, 20).join("、")}）` : ""}`,
          ];
          return {
            ok: true,
            text: lines.join("\n"),
            data: {
              toc: {
                book: toc.book,
                indexPage: toc.indexPage,
                pages: cappedPages.items,
                pagesTotal: cappedPages.total,
                brokenLinks: cappedBroken.items,
                brokenLinksTotal: cappedBroken.total,
                orphanSlugs: cappedOrphans.items,
                truncated: cappedPages.truncated || cappedBroken.truncated || cappedOrphans.truncated,
              },
            },
          };
        }

        case "delete": {
          const bookRef = typeof args.book === "string" ? args.book.trim() : "";
          if (!bookRef) return { ok: false, error: "用法: nex kb delete <知识库> [页标识] [--version <v>]" };
          const pageRef = typeof args.page === "string" && args.page.trim() ? args.page.trim() : undefined;
          const expectedVersion = asStrictInt(args.expectedVersion ?? args.version, "version");
          const preview = this.memory.kb.previewDelete(bookRef, pageRef, undefined, "workspace");
          if (expectedVersion !== undefined && expectedVersion !== preview.version) {
            return { ok: false, error: `目标版本已变化（当前 v${preview.version}）` };
          }
          const connGen = this.hub.linkGen(deviceId);
          const sessionGen = this.hub.sessionLiveGen(deviceId, ref);
          const approved = await this.requestDeleteConfirmation(
            deviceId,
            sessionKey,
            KB_CONFIRM_TOOL,
            preview.kind === "book" ? `删除知识库「${preview.title}」` : `删除知识库页面「${preview.title}」`,
            preview.detail,
          );
          if (!approved) return { ok: false, error: "用户拒绝或删除审批超时，未执行删除" };
          if (!this.hub.isCallContextLive(deviceId, ref, connGen, sessionGen)) {
            return { ok: false, error: "会话或设备连接已中断，已取消删除" };
          }
          const deleted = this.memory.kb.deleteTarget(bookRef, pageRef, expectedVersion ?? preview.version, actor, preview, undefined, "workspace");
          const text = deleted.kind === "book"
            ? `已删除知识库「${deleted.title}」（含 ${deleted.count} 页）`
            : `已删除知识库页面「${deleted.title}」${deleted.bookDeleted ? "（末页已删，知识库已一并移除）" : ""}`;
          return { ok: true, text, data: deleted };
        }

        default:
          return { ok: false, error: `未知的知识库子命令: ${command}` };
      }
    } catch (error) {
      return { ok: false, error: error instanceof Error ? error.message : "知识库命令执行失败" };
    }
  };
}
