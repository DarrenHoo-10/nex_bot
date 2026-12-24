// The material a reply drew on (docs/plans/2026-12-16-tone-ui-redesign.md §9.6), folded from the
// task's stored lookups: memory.search (memories, knowledge documents, archives, earlier messages),
// memory.read, attachment.read and web.fetch. Nothing new is stored; a forgotten or purged call
// simply has nothing to show.
import { TASK_REFERENCE_LIMITS as LIMITS, type TaskReference, type TaskReferenceKind, type TaskReferences } from "../../shared/task-references.ts";
import type { Row } from "./store.ts";

type Bag = Record<string, unknown>;

const parse = (value: unknown): Bag | undefined => {
  try {
    const parsed: unknown = JSON.parse(String(value ?? ""));
    return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed as Bag : undefined;
  } catch { return undefined; }
};
const list = (value: unknown): Bag[] => Array.isArray(value) ? value.filter((entry): entry is Bag => !!entry && typeof entry === "object") : [];
const words = (value: unknown) => typeof value === "string" ? value : "";
const num = (value: unknown) => typeof value === "number" && Number.isFinite(value) && value > 0 ? value : undefined;
const clip = (value: string, max: number) => value.length > max ? `${value.slice(0, max - 1).trimEnd()}…` : value;

/** Card text: markdown markers dropped, whitespace folded to single spaces. */
export function plainText(value: unknown): string {
  return words(value).replace(/^\s{0,3}#{1,6}\s+/gm, "").replace(/\*\*|__|`+/g, "").replace(/\s+/g, " ").trim();
}

/** The first sentence, for pieces with no title of their own. */
function opening(text: string) {
  return text.split(/(?<=[。！？!?；;])|\n/u)[0]?.trim() ?? "";
}

const host = (url: string) => {
  try { return new URL(url).hostname.replace(/^www\./, ""); } catch { return ""; }
};

function card(kind: TaskReferenceKind, title: unknown, body: unknown, source: string, target?: string, at?: number): TaskReference | undefined {
  const raw = words(body), text = plainText(raw);
  if (!text) return undefined;
  return {
    kind,
    title: clip(plainText(title) || opening(text) || text, LIMITS.title),
    excerpt: clip(text, LIMITS.excerpt),
    chars: raw.length,
    source,
    ...(target ? { target } : {}),
    ...(at ? { at } : {}),
  };
}

/** A personal memory's recall ref (`personal:<id>`) names the library item `memory:<id>`. */
const memoryItem = (ref: unknown) => typeof ref === "string" && ref.startsWith("personal:") ? `memory:${ref.slice(9)}` : undefined;

function parseDateMs(value: unknown): number | undefined {
  const raw = words(value).trim();
  if (!/^\d{4}-\d{2}-\d{2}$/.test(raw)) return undefined;
  const parsed = Date.parse(`${raw}T00:00:00+08:00`);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : undefined;
}

function fromSearchHit(hit: Bag): TaskReference | undefined {
  const ref = words(hit.ref), source = words(hit.source);
  const body = words(hit.conclusion) || words(hit.title);
  const at = num(hit.updatedAt) ?? parseDateMs(hit.date);
  if (ref.startsWith("episode:") || source === "对话档案") {
    return card("episode", hit.title, body, source || "对话档案", undefined, at);
  }
  if (source === "笔记") {
    return card("memory", hit.title, body, "笔记", undefined, at);
  }
  if (source.endsWith("的记忆")) {
    return card("memory", hit.title, body, source, ref.startsWith("memory:") ? ref : undefined, at);
  }
  const docTarget = ref.startsWith("memory:") ? `document:${ref.slice(7)}` : undefined;
  return card("document", hit.title, body, source || "知识库", docTarget, at);
}

function fromCall(call: Row, since: number): (TaskReference | undefined)[] {
  if (call.status !== "succeeded") return [];
  const result = parse(call.result_json), args = parse(call.arguments_json) ?? {};
  if (!result) return [];
  switch (call.tool_name) {
    case "memory.search": {
      const semantic = result.semantic && typeof result.semantic === "object" ? result.semantic as Bag : {};
      return [
        ...list(result.hits).map(fromSearchHit),
        ...list(semantic.facts).map(fact => card("memory", "", fact.text, "长期记忆", memoryItem(fact.ref), num(fact.updatedAt))),
        ...list(result.documents).map(doc => {
          const docSource = words(doc.source);
          if (docSource === "笔记") return card("memory", doc.title, doc.content, "笔记");
          return card("document", doc.title, doc.content, docSource || "知识库", doc.id ? `document:${String(doc.id)}` : undefined);
        }),
        ...list(result.episodes).map(episode => card("episode", episode.title, episode.content, "会话归档", undefined, num(episode.endedAt))),
        // What was said in this very turn is the question, not material.
        ...list(result.messages).filter(message => (num(message.created_at) ?? 0) < since)
          .map(message => card("message", message.role === "user" ? "你说过" : "之前的回复", message.content, "聊天记录", undefined, num(message.created_at))),
      ];
    }
    case "memory.read": {
      const documentId = words(result.id) || words(args.documentId);
      const ref = words(result.ref), source = words(result.source);
      if (ref.startsWith("episode:") || source === "对话档案") {
        return [card("episode", result.title, result.content, source || "对话档案", undefined, num(result.endedAt))];
      }
      if (source === "笔记") {
        return [card("memory", result.title, result.content, "笔记", undefined, num(result.updatedAt))];
      }
      if (source.endsWith("的记忆")) {
        return [card("memory", result.title, result.content, source, documentId ? `memory:${documentId}` : undefined, num(result.updatedAt))];
      }
      return [card("document", result.title, result.content, "知识库", documentId ? `document:${documentId}` : undefined)];
    }
    case "attachment.read": {
      const name = words(result.name) || "附件", attachmentId = words(args.attachmentId);
      return [card("attachment", name, result.text, name, attachmentId ? `attachment:${attachmentId}` : undefined)];
    }
    case "web.fetch": {
      if (result.ok === false) return [];
      const url = words(result.url) || words(args.url), site = host(url);
      const heading = /^\s{0,3}#{1,2}\s+(.+)$/m.exec(words(result.text))?.[1];
      return [card("web", heading || site, result.text, site || "网页", /^https?:\/\//.test(url) ? url : undefined)];
    }
    default: return [];
  }
}

/** Distinct pieces from the task's calls, first lookups first. Messages from `since` on (the turn that
 * started the task) are left out. */
export function taskReferences(calls: readonly Row[], since = Infinity): TaskReferences | undefined {
  const seen = new Set<string>(), items: TaskReference[] = [];
  for (const call of calls) for (const item of fromCall(call, since)) {
    if (!item) continue;
    const key = `${item.kind}|${item.target ?? `${item.title}|${item.excerpt}`}`;
    if (seen.has(key)) continue;
    seen.add(key);
    items.push(item);
  }
  return items.length ? { items: items.slice(0, LIMITS.cards), total: items.length } : undefined;
}
