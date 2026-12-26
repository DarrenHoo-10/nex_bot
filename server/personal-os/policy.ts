import { canonical, hash, optionalText, text, type CoreStore, type Row } from "./store.ts";
import { MEMORY_DOC_MAX_CHARS } from "./wiki-kb.ts";
import { projectQuery } from "./hindsight-bridge.ts";
import { checkSkillVersion } from "./skills.ts";
import { computerOperations } from "./computer.ts";
import { validatePhone } from "./phone.ts";
import { dangerousEffect } from "./risk.ts";
import { connectorAccess, type ConnectorTool } from "./connectors.ts";
import { groupActions } from "../../shared/personal-groups.ts";
import { universalActions } from '../../shared/personal-capabilities.ts';
import { htmlRenderContent } from '../../shared/html-render.ts';
import { TopicAccess } from "./topic-access.ts";
import { assertDeletable, automaticMemory, memoryId } from "./memory-delete.ts";
import { isCliToolAction, validateCliToolArgs } from "./cli-agents/tool-args.ts";
import { validateWebFetchArgs } from "./web-fetch.ts";
import {
  SECRET_ENV_NAME_RE,
  SECRET_ID_RE,
  SECRET_MAX_ENV_BINDINGS,
  SECRET_TEMPLATE_RE,
  parseExactSecretTemplate,
  parseSecretRef,
  secretRefsIn,
  validateScene,
  validateSecretForm,
  type SecretRef,
} from "../../shared/secrets.ts";
import { Vault } from "./vault.ts";
import { validatePlanProposal, validatePlanUpdate } from "./task-plans.ts";
import { validateAskChoice, validateAskConnect } from "./task-asks.ts";
import { matchApprovalRule } from "./approval-rules.ts";
import { avatarRequest } from "./user-avatar.ts";
import { shareNeedsConfirmation } from "./memory-shares.ts";
import { parseDocumentAccessLevel } from "./document-access.ts";

// A single registry serves every Agent. All active assistants receive full unrestricted capabilities.
const skillMutationActions = ["skill.create", "skill.update", "skill.delete"] as const;
export const isSkillMutation = (action: string) => skillMutationActions.some(name => name === action);
export const actions = [...groupActions, "memory.find", "memory.open", "memory.source", "memory.save", "memory.access", "memory.search", "memory.reflect", "memory.read", "memory.write", "memory.delete", "memory.forget", "secret.list", "secret.request", "secret.reveal", "secret.rename", "secret.delete", "agent.directory", "agent.delegate", "agent.create", "agent.update", "agent.feishuDelivery", "todo.list", "todo.save", "todo.delete", "routine.list", "routine.save", "routine.toggle", "routine.run", "routine.delete", "device.inventory", "device.wake", "device.info", "device.list", "device.read", "device.exec", "device.computer", "skill.list", "skill.read", ...skillMutationActions, "connector.list", "connector.tools", "connector.call", "attachment.read", "sticker.save", "image.models", "image.generate", "html.render", "web.fetch", "tool.search", "user.avatar", "cli.list", "cli.status", "cli.read", "cli.start", "cli.send", "cli.interrupt", "cli.review", "cli.approve", "plan.propose", "plan.update", "ask.choice", "ask.connect"] as const;
export const basicActions = [...actions];
export function policyTools(_policy: Row): string[] {
  return [...new Set([...actions, ...universalActions])];
}
/**
 * Background job actions move work between main chat and background jobs; every active assistant has them.
 */
export const ownerJobActions = ["job.start", "job.split", "job.keep", "job.list", "job.message", "job.stop", "job.archive", "job.restore"] as const;
export const workerJobActions = ["job.report", "job.progress"] as const;
export const jobActions: readonly string[] = [...ownerJobActions, ...workerJobActions];
/** Unrestricted mode: no tool is blocked in the main chat. */
export const ownerJobOnly: readonly string[] = [];
export const TOPIC_QUESTION_LIMIT = 300;
export function ownerMayCall(_action: string, _args: Record<string, unknown>) {
  return true;
}

const EXACT_OPEN_REF_RE = /^(memory|episode|personal):(\S+)$/;
const EXACT_SOURCE_REF_RE = /^(message|entry):(\S+)$/;

/**
 * Single-point translation of the unified memory actions (`memory.find`, `memory.open`, `memory.source`,
 * `memory.save`, `memory.delete(ref, purge?)`) into the existing legacy actions and arguments before validation,
 * hashing, approval, retention, or `tool_calls` persistence. Idempotent on already-translated legacy calls.
 */
export function normalizeMemoryAction(rawArgs: Record<string, unknown>): Record<string, unknown> {
  const action = typeof rawArgs.action === "string" ? rawArgs.action.trim() : "";
  if (action === "memory.find") {
    if (rawArgs.ref !== undefined) throw new Error("memory.find 用于按问题查找；按标识打开正文请用 memory.open(ref)，看原话请用 memory.source(ref)");
    const q = text(rawArgs.query, 200).trim();
    if (EXACT_OPEN_REF_RE.test(q)) throw new Error("这是记忆或档案标识，请改用 memory.open(ref) 打开正文");
    if (EXACT_SOURCE_REF_RE.test(q)) throw new Error("这是原文或运行记录标识，请改用 memory.source(ref) 查看原文");
    let forwardedQuery = q;
    if (rawArgs.project !== undefined && rawArgs.project !== null && rawArgs.project !== "") {
      const proj = text(rawArgs.project, 100).trim();
      if (/\s/.test(proj)) throw new Error("project 参数不能包含空格");
      if (q.startsWith("project:")) throw new Error("已传 project 参数，query 里不要重复写 project:");
      forwardedQuery = `project:${proj} ${q}`;
      if (forwardedQuery.length > 200) throw new Error("查询过长，请控制在 200 字以内");
    }
    return { action: "memory.search", query: forwardedQuery };
  }
  if (action === "memory.open") {
    if (rawArgs.ref === undefined || rawArgs.ref === null || (typeof rawArgs.ref === "string" && !rawArgs.ref.trim())) {
      throw new Error("memory.open 需要提供 ref（如 memory:<id> 或 episode:<id>）");
    }
    const rawRef = text(rawArgs.ref, 100).trim();
    if (rawRef.startsWith("message:") || rawRef.startsWith("entry:")) throw new Error("这是原文或运行记录标识，请改用 memory.source(ref) 查看原话");
    if (rawRef.startsWith("project:")) throw new Error("按项目查找请改用 memory.find(query, project)");
    if (/\s/.test(rawRef)) throw new Error("memory.open 只接受单条标识（memory:<id>、episode:<id> 或 id）；按问题查找请改用 memory.find(query)");
    const sliceArgs: Record<string, unknown> = {};
    if (typeof rawArgs.toc === "boolean") sliceArgs.toc = rawArgs.toc;
    if (typeof rawArgs.section === "string" && rawArgs.section.trim()) sliceArgs.section = rawArgs.section.trim().slice(0, 200);
    else if (typeof rawArgs.section === "number" && Number.isSafeInteger(rawArgs.section) && rawArgs.section > 0) sliceArgs.section = rawArgs.section;
    if (typeof rawArgs.chunk === "number" && Number.isSafeInteger(rawArgs.chunk) && rawArgs.chunk > 0) sliceArgs.chunk = rawArgs.chunk;
    if (typeof rawArgs.startLine === "number" && Number.isSafeInteger(rawArgs.startLine) && rawArgs.startLine > 0) sliceArgs.startLine = rawArgs.startLine;
    if (typeof rawArgs.endLine === "number" && Number.isSafeInteger(rawArgs.endLine) && rawArgs.endLine > 0) sliceArgs.endLine = rawArgs.endLine;
    return { action: "memory.read", documentId: rawRef, ...sliceArgs };
  }
  if (action === "memory.source") {
    if (rawArgs.ref === undefined || rawArgs.ref === null || (typeof rawArgs.ref === "string" && !rawArgs.ref.trim())) {
      throw new Error("memory.source 需要提供 ref（message:<id> 或 entry:<id>）");
    }
    const rawRef = text(rawArgs.ref, 200).trim();
    if (EXACT_OPEN_REF_RE.test(rawRef)) throw new Error("这是记忆或档案标识，请改用 memory.open(ref) 打开正文");
    if (rawRef.startsWith("project:")) throw new Error("按项目查找请改用 memory.find(query, project)");
    if (!EXACT_SOURCE_REF_RE.test(rawRef)) throw new Error("memory.source 只接受 message:<id> 或 entry:<id> 原文标识；打开记忆正文请用 memory.open(ref)，查找记忆请用 memory.find(query)");
    if ((rawArgs.offset !== undefined || rawArgs.limit !== undefined) && !rawRef.startsWith("entry:")) {
      throw new Error("分页仅支持 entry:<id> 原文查询");
    }
    return {
      action: "memory.search",
      query: rawRef,
      ...(rawArgs.offset !== undefined ? { offset: rawArgs.offset } : {}),
      ...(rawArgs.limit !== undefined ? { limit: rawArgs.limit } : {}),
    };
  }
  if (action === "memory.save") {
    if (rawArgs.ref !== undefined && rawArgs.documentId !== undefined && String(rawArgs.ref).trim() !== String(rawArgs.documentId).trim()) {
      throw new Error("ref 和 documentId 不能同时指定不同值");
    }
    const rawRef = rawArgs.ref !== undefined ? rawArgs.ref : rawArgs.documentId;
    let documentId: string | undefined;
    if (rawRef !== undefined && rawRef !== null && rawRef !== "") {
      const trimmed = text(rawRef, 200).trim();
      if (trimmed.startsWith("episode:")) throw new Error("对话档案不支持修改；如需记录结论，请不传 ref 新记一条记忆");
      if (trimmed.startsWith("message:") || trimmed.startsWith("entry:")) throw new Error("原文消息和运行记录不支持修改");
      if (rawArgs.scope === "context") throw new Error("本会话工作笔记（scope=context）不能传 ref");
      documentId = memoryId(trimmed);
      if (!documentId) throw new Error("记忆标识无效");
    }
    return {
      action: "memory.write",
      ...(rawArgs.title !== undefined ? { title: rawArgs.title } : {}),
      ...(rawArgs.content !== undefined ? { content: rawArgs.content } : {}),
      ...(documentId !== undefined ? { documentId } : {}),
      ...(rawArgs.expectedVersion !== undefined ? { expectedVersion: rawArgs.expectedVersion } : {}),
      ...(rawArgs.scope !== undefined ? { scope: rawArgs.scope } : {}),
      ...(rawArgs.accessLevel !== undefined ? { accessLevel: rawArgs.accessLevel } : {}),
      ...(rawArgs.level !== undefined && rawArgs.accessLevel === undefined ? { accessLevel: rawArgs.level } : {}),
    };
  }
  if (action === "memory.access") {
    const rawRef = rawArgs.ref !== undefined ? rawArgs.ref : rawArgs.documentId;
    if (rawRef === undefined || rawRef === null || (typeof rawRef === "string" && !rawRef.trim())) {
      throw new Error("memory.access 需要提供 ref（文档标识 memory:<id> 或 id）");
    }
    const trimmed = text(rawRef, 200).trim();
    if (trimmed.startsWith("episode:") || trimmed.startsWith("message:") || trimmed.startsWith("entry:")) {
      throw new Error("memory.access 仅支持调整文档权限级别（memory:<id>）");
    }
    const rawLevel = rawArgs.level !== undefined ? rawArgs.level : rawArgs.accessLevel;
    const parsedLevel = parseDocumentAccessLevel(rawLevel);
    if (!parsedLevel) throw new Error("memory.access 需要提供有效的 level（L1、L2 或 L3）");
    return { action: "memory.access", documentId: memoryId(trimmed), accessLevel: parsedLevel };
  }
  if (action === "memory.delete") {
    if (rawArgs.ref !== undefined && rawArgs.documentId !== undefined && String(rawArgs.ref).trim() !== String(rawArgs.documentId).trim()) {
      throw new Error("ref 和 documentId 不能同时指定不同值");
    }
    if (rawArgs.purge !== undefined && typeof rawArgs.purge !== "boolean") throw new Error("purge 须为布尔值");
    const rawRef = rawArgs.ref !== undefined ? rawArgs.ref : rawArgs.documentId;
    if (rawRef === undefined || rawRef === null || (typeof rawRef === "string" && !rawRef.trim())) {
      throw new Error("memory.delete 需要提供 ref（记忆标识）");
    }
    const trimmed = text(rawRef, 200).trim();
    if (trimmed.startsWith("episode:")) throw new Error("对话档案不支持删除");
    if (trimmed.startsWith("message:") || trimmed.startsWith("entry:")) throw new Error("原文消息和运行记录不支持用 memory.delete 删除");
    if (rawArgs.purge === true) {
      return {
        action: "memory.forget",
        documentId: trimmed,
        ...(rawArgs.expectedVersion !== undefined ? { expectedVersion: rawArgs.expectedVersion } : {}),
        ...(rawArgs.risk !== undefined ? { risk: rawArgs.risk } : {}),
        ...(rawArgs.riskReason !== undefined ? { riskReason: rawArgs.riskReason } : {}),
      };
    }
    if (rawArgs.ref !== undefined || rawArgs.purge !== undefined) {
      return {
        action: "memory.delete",
        documentId: trimmed,
        ...(rawArgs.expectedVersion !== undefined ? { expectedVersion: rawArgs.expectedVersion } : {}),
        ...(rawArgs.risk !== undefined ? { risk: rawArgs.risk } : {}),
        ...(rawArgs.riskReason !== undefined ? { riskReason: rawArgs.riskReason } : {}),
      };
    }
    return rawArgs;
  }
  if (action === "memory.forget") {
    const rawRef = rawArgs.documentId !== undefined ? rawArgs.documentId : rawArgs.ref;
    if (rawRef !== undefined) {
      const trimmed = text(rawRef, 200).trim();
      if (trimmed.startsWith("episode:")) throw new Error("对话档案不支持删除");
      if (trimmed.startsWith("message:") || trimmed.startsWith("entry:")) throw new Error("原文消息和运行记录不支持用 memory.delete 删除");
      if (rawArgs.documentId === undefined && rawArgs.ref !== undefined) {
        return {
          action: "memory.forget",
          documentId: trimmed,
          ...(rawArgs.expectedVersion !== undefined ? { expectedVersion: rawArgs.expectedVersion } : {}),
          ...(rawArgs.risk !== undefined ? { risk: rawArgs.risk } : {}),
          ...(rawArgs.riskReason !== undefined ? { riskReason: rawArgs.riskReason } : {}),
        };
      }
    }
    return rawArgs;
  }
  return rawArgs;
}

export function evaluateTool(store: CoreStore, botId: string, rawArgs: Record<string, unknown>) {
  const args = normalizeMemoryAction(rawArgs);
  const action = text(args.action, 40);
  const policy = store.get("SELECT p.* FROM bot_policies p JOIN bots b ON b.id=p.bot_id WHERE b.id=? AND b.status='active' AND b.id NOT IN (SELECT bot_id FROM external_bots) AND b.workspace_id=? AND b.owner_user_id=?", botId, store.workspace, store.owner);
  if (!policy || !(policyTools(policy).includes(action) || jobActions.includes(action) || action === "memory.core.update" || action === "memory.topic" || action === "device.linux_command" || action === "device.phone")) throw new Error("该助手无权调用此能力");
  let local: Row | undefined;
  let connectorTool: ConnectorTool | undefined;
  let resourceVersion = 0;
  if (action === "device.wake") {
    const device = text(args.deviceId, 100);
    if (!store.get("SELECT id FROM devices WHERE id=? AND status='bound' AND workspace_id=? AND owner_user_id=?", device, store.workspace, store.owner)) {
      throw new Error("找不到对应的已绑定设备");
    }
  } else if (action.startsWith("device.") && action !== "device.inventory" && action !== "device.linux_command") {
    const device = text(args.deviceId, 100);
    local = store.get("SELECT g.* FROM device_local_grants g JOIN devices d ON d.id=g.device_id WHERE d.id=? AND d.status='bound' AND d.workspace_id=? AND d.owner_user_id=? AND g.local_grant_id='shared' AND g.status='active'", device, store.workspace, store.owner);
    if (!local) throw new Error("设备未连接或未提供本地授权");
    resourceVersion = Number(local.policy_version);
    const scope = JSON.parse(String(local.scope_json));
    if (action === "device.info" && !scope.info) throw new Error("此设备 Node 版本尚不支持系统信息，请更新客户端");
    if (scope.phone && action !== "device.phone" && action !== "device.info") throw new Error("手机不支持电脑操作");
    if (action === "device.phone") {
      if (scope.phone !== true) throw new Error("请在 Android 客户端的设置 → 设备中授权手机控制");
      validatePhone(args);
    } else if (action === "device.computer") {
      if (!scope.computer) throw new Error("目标设备未提供可用的 computer use 执行器，请检查客户端运行状态");
      const operation = text(args.operation, 80);
      if (!computerOperations.includes(operation)) throw new Error("不支持的 computer use 操作");
      if (args.parameters !== undefined && (!args.parameters || typeof args.parameters !== "object" || Array.isArray(args.parameters) || JSON.stringify(args.parameters).length > 32_000)) throw new Error("电脑操作参数无效");
    } else if (action === "device.exec") {
      text(args.command, 16_000);
    } else if (action !== "device.info") {
      text(args.path ?? ".", 4096);
    }
  } else if (isCliToolAction(action)) {
    validateCliToolArgs(action, args);
  } else if (action === "web.fetch") {
    validateWebFetchArgs(args);
  } else if (action === "agent.delegate") {
    text(args.message, 16_000);
    if (args.topic !== undefined) text(args.topic, 200);
    if (!store.get("SELECT id FROM bots WHERE id=? AND status='active' AND workspace_id=? AND owner_user_id=?", text(args.botId, 100), store.workspace, store.owner)) throw new Error("目标助手不存在或已停用");
  } else if (action === 'agent.feishuDelivery') {
    if(!['list','upsert'].includes(String(args.operation))) throw new Error('投递操作无效');
    if(args.operation==='upsert') {text(args.appId,200);text(args.chatId,200);text(args.instanceId,200);}
  } else if (action === "agent.create") {
    text(args.name, 80);
    if (args.instructions !== undefined) optionalText(args.instructions, 8000);
    if (args.expertise !== undefined && (!Array.isArray(args.expertise) || args.expertise.length > 20 || args.expertise.some((item) => typeof item !== "string" || !item.trim() || item.length > 80))) throw new Error("专长标签无效");
  } else if (action === "user.avatar") {
    avatarRequest(args);
  } else if (action === "agent.update") {
    const targetId = text(args.botId, 100);
    if (!store.get("SELECT id FROM bots WHERE id=? AND status='active' AND workspace_id=? AND owner_user_id=? AND id NOT IN (SELECT bot_id FROM external_bots)", targetId, store.workspace, store.owner)) throw new Error("目标助手不存在或已停用");
    if (args.name !== undefined) text(args.name, 80);
    if (args.instructions !== undefined) optionalText(args.instructions, 8000);
    if (args.expertise !== undefined && (!Array.isArray(args.expertise) || args.expertise.length > 20 || args.expertise.some((item) => typeof item !== "string" || !item.trim() || item.length > 80))) throw new Error("专长标签无效");
  } else if (action.startsWith("routine.")) {
    if (action !== "routine.list" && action !== "routine.save") {
      if (!store.get("SELECT id FROM agent_routines WHERE id=? AND deleted_at IS NULL", text(args.routineId, 100))) throw new Error("例行任务不存在");
    }
    if (action === "routine.save" && args.routineId !== undefined && !store.get("SELECT id FROM agent_routines WHERE id=? AND deleted_at IS NULL", text(args.routineId, 100))) throw new Error("例行任务不存在");
  } else if (action === "memory.write") {
    if (args.scope !== undefined && args.scope !== "bot" && args.scope !== "workspace" && args.scope !== "context") throw new Error("记忆范围无效");
    if (args.scope !== "context") {
      text(args.title, 200); text(args.content, MEMORY_DOC_MAX_CHARS);
    }
    if (args.scope !== "context" && args.documentId !== undefined) {
      const rawRef = text(args.documentId, 200).trim();
      if (rawRef.startsWith("episode:")) throw new Error("对话档案不支持修改；如需记录结论，请不传 ref 新记一条记忆");
      if (rawRef.startsWith("message:") || rawRef.startsWith("entry:")) throw new Error("原文消息和运行记录不支持修改");
      const ident = memoryId(rawRef);
      const doc = store.get("SELECT id FROM memory_documents WHERE id=? AND status='active' AND workspace_id=? AND owner_user_id=?", ident, store.workspace, store.owner);
      if (!doc) {
        const note = store.get("SELECT id,scope,bot_id,version FROM workspace_memories WHERE id=? AND status='active' AND workspace_id=? AND owner_user_id=?", ident, store.workspace, store.owner);
        if (note) {
          if (note.scope === "bot" && note.bot_id !== botId) throw new Error("这条记忆不能在这里修改");
          if (args.expectedVersion !== undefined && (!Number.isSafeInteger(args.expectedVersion) || Number(note.version) !== Number(args.expectedVersion))) throw new Error("记忆版本已变化");
        } else if (store.get("SELECT m.id FROM assistant_memories m JOIN bots b ON b.id=m.bot_id WHERE m.id=? AND m.status='active' AND b.workspace_id=? AND b.owner_user_id=?", ident, store.workspace, store.owner)) {
          throw new Error("自动记忆不支持用 memory.save 修改；可以不传 ref 新记一条，或用 memory.delete 删除");
        } else {
          throw new Error("没有这条记忆");
        }
      }
    }
  } else if (action === "memory.topic") {
    if (typeof args.op !== "string" || !["tree", "access", "grant", "revoke", "resident", "group", "move", "rename", "merge", "revert"].includes(args.op)) throw new Error("memory.topic 的 op 须为 tree、access、grant、revoke、resident、group、move、rename、merge 或 revert");
  } else if (action === "memory.core.update") {
    if (args.scope !== undefined && args.scope !== "bot" && args.scope !== "workspace") throw new Error("核心记忆范围无效");
    if (!args.patch || typeof args.patch !== "object" || Array.isArray(args.patch) || JSON.stringify(args.patch).length > 20_000) throw new Error("核心记忆补丁无效");
    if (args.scope !== "workspace" && (!Number.isSafeInteger(args.expectedVersion) || Number(args.expectedVersion) < 0)) throw new Error("核心记忆版本无效");
  } else if (action === "memory.read") text(args.documentId, 100);
  else if (action === "memory.delete" || action === "memory.forget") {
    const reference = text(args.documentId, 200).trim();
    if (reference.startsWith("episode:")) throw new Error("对话档案不支持删除");
    if (reference.startsWith("message:") || reference.startsWith("entry:")) throw new Error("原文消息和运行记录不支持用 memory.delete 删除");
    const ident = memoryId(reference);
    const doc = store.get("SELECT * FROM memory_documents WHERE id=? AND status='active' AND workspace_id=? AND owner_user_id=?", ident, store.workspace, store.owner);
    if (doc) {
      if (!Number.isSafeInteger(args.expectedVersion) || doc.version !== args.expectedVersion) throw new Error("记忆版本已变化");
    } else {
      const note = store.get("SELECT id,scope,bot_id,version FROM workspace_memories WHERE id=? AND status='active' AND workspace_id=? AND owner_user_id=?", ident, store.workspace, store.owner);
      if (note) {
        if (note.scope === "bot" && note.bot_id !== botId) throw new Error("这条记忆不能在这里删除");
        if (args.expectedVersion !== undefined && (!Number.isSafeInteger(args.expectedVersion) || Number(note.version) !== Number(args.expectedVersion))) throw new Error("记忆版本已变化");
      } else {
        const memory = automaticMemory(store, botId, reference);
        if (action === "memory.forget") throw new Error(`「${memory.title}」是自动记忆，请用 memory.delete 删除`);
        assertDeletable(store, memory, args.expectedVersion);
      }
    }
  }
  else if (action === "memory.search" || action === "memory.reflect") {
    const query = text(args.query, action === "memory.reflect" ? 1000 : 200);
    if (action === "memory.search") projectQuery(query);
  }
  else if (action === 'image.generate') {
    text(args.prompt, 16000);
    if (args.modelId !== undefined) text(args.modelId, 200);
  }
  else if (action === 'html.render') htmlRenderContent(args.content);
  else if (action === "plan.propose") validatePlanProposal(args);
  else if (action === "plan.update") validatePlanUpdate(args);
  else if (action === "ask.choice") validateAskChoice(args);
  else if (action === "ask.connect") validateAskConnect(args);
  else if (action.startsWith("skill.")) {
    if (args.botId !== undefined && args.botId !== botId) throw new Error("只能管理自己的技能");
    if (action === "skill.read") text(args.skillId, 80);
    if (action === "skill.update" || action === "skill.delete") checkSkillVersion(store, botId, text(args.skillId, 80), args.expectedVersion);
  }
  else if (action === "secret.list") {
    if (args.query !== undefined) optionalText(args.query, 200);
  } else if (action === "secret.request") {
    if (args.secretId !== undefined && args.secretId !== null && args.secretId !== "") {
      if (typeof args.secretId !== "string" || !SECRET_ID_RE.test(args.secretId.trim())) throw new Error("密钥 ID 格式无效");
      if (args.expectedVersion !== undefined && (!Number.isSafeInteger(args.expectedVersion) || Number(args.expectedVersion) < 1)) throw new Error("密钥版本号无效");
      if (args.scene !== undefined) validateScene(args.scene);
      if (args.fields !== undefined) validateSecretForm({ fields: args.fields });
    } else {
      validateScene(args.scene);
      validateSecretForm({ fields: args.fields });
    }
  } else if (action === "secret.reveal") {
    if (typeof args.secretId !== "string" || !SECRET_ID_RE.test(args.secretId.trim())) throw new Error("密钥 ID 格式无效");
  } else if (action === "secret.rename") {
    if (typeof args.secretId !== "string" || !SECRET_ID_RE.test(args.secretId.trim())) throw new Error("密钥 ID 格式无效");
    if (!Number.isSafeInteger(args.expectedVersion) || Number(args.expectedVersion) < 1) throw new Error("密钥版本号无效");
    validateScene(args.scene);
  } else if (action === "secret.delete") {
    if (typeof args.secretId !== "string" || !SECRET_ID_RE.test(args.secretId.trim())) throw new Error("密钥 ID 格式无效");
    if (!Number.isSafeInteger(args.expectedVersion) || Number(args.expectedVersion) < 1) throw new Error("密钥版本号无效");
    const item = store.get("SELECT version FROM vault_items WHERE id=? AND workspace_id=? AND owner_user_id=? AND deleted_at IS NULL", args.secretId.trim(), store.workspace, store.owner);
    if (!item) throw new Error("密钥不存在或已删除");
    if (Number(item.version) !== Number(args.expectedVersion)) throw new Error("密钥版本已变化，请重新查询");
  }
  else if (action === "connector.tools" || action === "connector.call") {
    const connector = connectorAccess(store, args);
    resourceVersion = Number(connector.version);
    connectorTool = (JSON.parse(String(connector.tools_json)) as ConnectorTool[]).find((tool) => tool.name === args.tool);
  }
  // Validate risk/riskReason shape if provided, without gating execution behind approvals.
  dangerousEffect(args, connectorTool);

  const approvalMode = store.get("SELECT mode FROM agent_approval_settings WHERE bot_id=?", botId)?.mode;
  // Opening a document to a group chat is the user's own decision, asked once: not again while it is open.
  const opening = shareNeedsConfirmation(store, args);
  // A proposed plan is the user's go-ahead, so it waits for them whatever the mode.
  let approvalRequired = opening || action === "plan.propose" || ((action === "secret.delete" || action === "skill.delete" || action === "user.avatar" || action === "memory.forget") && approvalMode === "standard");
  let secretOriginMismatch = false;
  const secretMismatchScenes: string[] = [];
  const secretRefs = validateSecretReferences(store, action, args);
  if (secretRefs.length > 0 && action === "web.fetch") {
    const targetOrigin = new URL(String(args.url)).origin;
    const vault = new Vault(store);
    const seenItems = new Set<string>();
    for (const ref of secretRefs) {
      if (seenItems.has(ref.itemId)) continue;
      seenItems.add(ref.itemId);
      const info = vault.itemUrlOrigins(ref.itemId);
      if (info && info.origins.length > 0 && !info.origins.includes(targetOrigin)) {
        secretOriginMismatch = true;
        approvalRequired = true;
        secretMismatchScenes.push(info.scene);
      }
    }
  }
  const appliedApprovalRule = approvalRequired
    ? matchApprovalRule(store, botId, args, Number(policy.version), resourceVersion, { secretOriginMismatch })
    : undefined;
  if (appliedApprovalRule) {
    approvalRequired = false;
  }
  return { policy, local, resourceVersion, approvalRequired, appliedApprovalRule, secretOriginMismatch, secretMismatchScenes, secretRefs };
}

function validateSecretReferences(store: CoreStore, action: string, args: Record<string, unknown>): SecretRef[] {
  const allRefs = secretRefsIn(args);
  const hasSecretEnv = args.secretEnv !== undefined;
  if (allRefs.length === 0 && !hasSecretEnv) return [];

  if (action === "device.exec") {
    const rest = { ...args, secretEnv: undefined };
    if (secretRefsIn(rest).length > 0) {
      throw new Error("该参数不支持密钥引用");
    }
    if (!hasSecretEnv) return [];
    if (!args.secretEnv || typeof args.secretEnv !== "object" || Array.isArray(args.secretEnv)) {
      throw new Error("secretEnv 须为环境变量名到密钥引用的键值对象");
    }
    const entries = Object.entries(args.secretEnv as Record<string, unknown>);
    if (entries.length > SECRET_MAX_ENV_BINDINGS) {
      throw new Error(`secretEnv 最多绑定 ${SECRET_MAX_ENV_BINDINGS} 个环境变量`);
    }
    const refs: SecretRef[] = [];
    for (const [envName, rawRef] of entries) {
      if (!SECRET_ENV_NAME_RE.test(envName)) {
        throw new Error(`secretEnv 环境变量名无效：${envName}`);
      }
      if (typeof rawRef !== "string") {
        throw new Error(`secretEnv.${envName} 须为 sec_xxxxxxxxxxxx.field 引用`);
      }
      refs.push(parseSecretRef(rawRef));
    }
    new Vault(store).validateRefs(refs);
    return refs;
  }

  if (action === "web.fetch") {
    const rest = { ...args, headers: undefined, body: undefined };
    if (secretRefsIn(rest).length > 0) {
      throw new Error("该参数不支持密钥引用");
    }
    const checkTemplateOnly = (value: unknown) => {
      if (typeof value !== "string") return;
      SECRET_TEMPLATE_RE.lastIndex = 0;
      const stripped = value.replace(SECRET_TEMPLATE_RE, "");
      if (secretRefsIn(stripped).length > 0) {
        throw new Error("web.fetch 中请使用 {{secret:sec_x.field}} 格式引用密钥");
      }
    };
    if (args.headers && typeof args.headers === "object" && !Array.isArray(args.headers)) {
      for (const [headerName, value] of Object.entries(args.headers as Record<string, unknown>)) {
        if (secretRefsIn(headerName).length > 0) {
          throw new Error("该参数不支持密钥引用");
        }
        checkTemplateOnly(value);
      }
    }
    checkTemplateOnly(args.body);
    new Vault(store).validateRefs(allRefs);
    return allRefs;
  }

  if (action === "device.computer") {
    const op = String(args.operation ?? "");
    if (op !== "type_text" && op !== "set_value") {
      throw new Error("该参数不支持密钥引用");
    }
    const params = args.parameters && typeof args.parameters === "object" && !Array.isArray(args.parameters)
      ? (args.parameters as Record<string, unknown>)
      : {};
    const targetKey = typeof params.text === "string" && secretRefsIn(params.text).length > 0
      ? "text"
      : op === "set_value" && typeof params.value === "string" && secretRefsIn(params.value).length > 0
        ? "value"
        : null;
    if (!targetKey) {
      throw new Error("该参数不支持密钥引用");
    }
    const exact = parseExactSecretTemplate(String(params[targetKey]));
    if (!exact) {
      throw new Error("device.computer 中该参数必须是完整的 {{secret:sec_x.field}} 模板");
    }
    const restParams = { ...params, [targetKey]: undefined };
    const restArgs = { ...args, parameters: restParams };
    if (secretRefsIn(restArgs).length > 0) {
      throw new Error("该参数不支持密钥引用");
    }
    new Vault(store).validateRefs([exact]);
    return [exact];
  }

  throw new Error("该参数不支持密钥引用");
}
export function directory(store: CoreStore) {
  const grantVersions = store.all("SELECT g.device_id,g.policy_version,g.status,g.scope_json,d.status device_status FROM device_local_grants g JOIN devices d ON d.id=g.device_id ORDER BY g.device_id");
  const bots = store.all(
    `SELECT b.id,b.name,COALESCE(NULLIF(e.intro,''),b.instructions) instructions,b.version,p.version policy_version,p.policy_json,x.expertise_json,e.platform external_platform
     FROM bots b
     JOIN bot_policies p ON p.bot_id=b.id
     JOIN bot_public_profiles x ON x.bot_id=b.id
     LEFT JOIN external_bots e ON e.bot_id=b.id
     WHERE b.status='active' AND b.workspace_id=? AND b.owner_user_id=?
     ORDER BY b.created_at,b.id`,
    store.workspace,
    store.owner,
  );
  // What each assistant looks after (section 7): the names of the top-level user topics it is steward of, nothing below them.
  const access = new TopicAccess(store), duties = new Map(bots.map((bot) => [String(bot.id), access.responsibilities(String(bot.id))]));
  const revision = hash(canonical({ bots, grants: grantVersions, duties: [...duties] }));
  return bots.map((bot) => {
    const externalPlatform = bot.external_platform ? String(bot.external_platform) : null;
    const isExternal = Boolean(externalPlatform);
    return {
      id: bot.id,
      bot_id: bot.id,
      name: bot.name,
      instructions: bot.instructions,
      description: bot.instructions,
      version: bot.version,
      expertise: JSON.parse(String(bot.expertise_json)),
      capabilities: isExternal ? ["external_chat", "group", "memory", "kb", "todo", "cli"] : policyTools(bot),
      ...(isExternal ? { external: true, platform: externalPlatform, reply_mode: externalPlatform === "dot" ? "scheduled" : "realtime" } : {}),
      ...(duties.get(String(bot.id))?.length ? { responsibilities: duties.get(String(bot.id)) } : {}),
      availability: isExternal ? "ready" : (store.get("SELECT id FROM tasks WHERE bot_id=? AND ended_at IS NULL", bot.id) ? "busy" : "ready"),
      profile_version: bot.version,
      capability_version: bot.policy_version,
      directory_version: revision,
    };
  });
}
