import type { LibraryCover, MemoryEvidence, MemoryLibraryItem } from "../../shared/memory-library.ts";
import { looksSecret } from "../../shared/secrets.ts";
import type { MemoryModule } from "./memory.ts";
import { sensitivityOf } from "./memory-scope.ts";
import { hash, type Row } from "./store.ts";
import { sourceRefs, type Source } from "./topic-memory.ts";
import { VALID_COVERS } from "./wiki-kb.ts";

export interface LibraryWikiMeta {
  bookId: string;
  bookSlug: string;
  bookTitle: string;
  cover?: LibraryCover;
  documentId: string;
  pageSlug: string;
  pageOrder: number;
  isIndex: boolean;
  summary: string;
}

/** Only `item` goes on the legacy wire. A contributor and a bot allowed to read a topic are different things. */
export interface LibraryMaterial {
  item: MemoryLibraryItem;
  botId: string;
  contributor?: string;
  aboutUser?: boolean;
  profile?: boolean;
  createdAt: number;
  version: number;
  refs: Source[];
  evidence: LibraryMaterial[];
  documentId?: string;
  projectDecision?: boolean;
  summary?: string;
  wiki?: LibraryWikiMeta;
}

function origin(row: Row): MemoryEvidence["origin"] {
  const actor = row.asserted_by;
  return actor === "user" || actor === "assistant" || actor === "tool" ? actor : "conversation";
}

/** Exact short user messages only. An archive, a paraphrase, or a mixed set of references is not a quotation. */
export function libraryQuote({ store }: MemoryModule, material: LibraryMaterial) {
  if (material.item.origin !== "user" || material.refs.length !== 1 || material.item.scope === "restricted") return;
  const [ref] = material.refs;
  const row = store.get(`SELECT content FROM visible_agent_messages WHERE id=? AND bot_id=? AND workspace_id=?
    AND owner_user_id=? AND role='user' AND kind='message' AND length(content)<=320`,
    ref.id, material.botId, store.workspace, store.owner);
  const quote = String(row?.content ?? "");
  if (quote.trim() && hash(quote) === ref.hash && !looksSecret(quote) && sensitivityOf(null, quote) === "normal") return quote;
}

/** Owner view only, never an assistant recall pool. Filter deleted inputs before asynchronous review completes. */
export function libraryMaterials({ store, core, personal }: MemoryModule): LibraryMaterial[] {
  const items: LibraryMaterial[] = [];
  const bots = store.all(`SELECT id,name FROM bots WHERE workspace_id=? AND owner_user_id=? AND status!='deleted'
    ORDER BY created_at,id`, store.workspace, store.owner);
  const names = new Map(bots.map(bot => [String(bot.id), String(bot.name)]));

  for (const botId of ["", ...names.keys()]) {
    const { content, updatedAt, version } = core.read(botId ? "bot" : "workspace", botId);
    const base: Omit<MemoryLibraryItem, "id" | "title" | "content"> = {
      kind: "core", scope: botId ? "bot" : "workspace", assistants: botId ? [names.get(botId)!] : [], updatedAt, origin: "core", evidence: [],
    };
    const key = `core:${botId}`;
    const add = (id: string, title: string, value: string, profile = false) => {
      items.push({ item: { ...base, id, title, content: value }, botId, contributor: names.get(botId), profile, createdAt: 0, version, refs: [], evidence: [] });
    };
    if (content.about.length) add(key, botId ? `关于我 · ${names.get(botId)}` : "关于我", content.about.join("\n"), true);
    // Referenced index lines can outlive the target and are never independent knowledge.
    const occurrences = new Map<string, number>();
    for (const topic of content.topics) {
      if (topic.ref) continue;
      const ordinal = occurrences.get(topic.title) ?? 0;
      occurrences.set(topic.title, ordinal + 1);
      add(`${key}:${hash(topic.title).slice(0, 24)}:${ordinal}`, topic.title, topic.line);
    }
  }

  const documents = store.all(`SELECT d.id,d.title,d.scope,d.bot_id,d.version,d.created_at,d.updated_at,
    d.book_id,d.page_slug,d.page_order,d.summary,
    b.slug AS book_slug,b.title AS book_title,b.cover AS book_cover,b.index_document_id AS book_index_id,b.status AS book_status,
    c.content,t.bot_id AS writer,
    json_extract(d.source_json,'$.actor') actor,json_extract(d.source_json,'$.generatedBy') generator,
    json_extract(d.source_json,'$.origin') original_source
    FROM memory_documents d JOIN memory_content c ON c.document_id=d.id
    LEFT JOIN kb_books b ON b.id=d.book_id
    LEFT JOIN tool_calls t ON t.id=json_extract(d.source_json,'$.callId')
    WHERE d.workspace_id=? AND d.owner_user_id=? AND d.status='active'
    AND (d.book_id IS NULL OR b.status='active')
    AND (t.task_id IS NULL OR NOT EXISTS (SELECT 1 FROM message_deletion_jobs j JOIN json_each(j.message_ids) r
      JOIN agent_messages m ON m.id=r.value WHERE j.completed_at IS NULL AND m.task_id=t.task_id))`, store.workspace, store.owner);
  for (const doc of documents) {
    const botId = String(doc.bot_id ?? ""), name = names.get(botId);
    if (doc.scope === "bot" && !name) continue;
    const content = String(doc.content), decisions = doc.generator === "nexagent-decisions";
    const latest = decisions ? content.lastIndexOf("\n- ") : -1;
    const docId = String(doc.id);
    const item: MemoryLibraryItem = {
      id: `document:${docId}`, kind: "document", title: String(doc.title), content,
      ...(latest >= 0 ? { preview: content.slice(latest + 3).trim() } : {}),
      updatedAt: Number(doc.updated_at), scope: doc.scope === "bot" ? "bot" : "workspace",
      assistants: name ? [name] : [], evidence: [],
      origin: decisions ? "nexagent" : doc.actor === "owner" ? "manual" : "assistant",
    };
    const contributor = decisions ? "NexAgent" : doc.actor === "owner" ? undefined : names.get(String(doc.writer ?? "")) ?? name;
    const wiki: LibraryWikiMeta | undefined = doc.book_id
      ? {
          bookId: String(doc.book_id),
          bookSlug: String(doc.book_slug ?? doc.book_id),
          bookTitle: String(doc.book_title ?? doc.title),
          ...(doc.book_cover && VALID_COVERS.has(String(doc.book_cover) as LibraryCover) ? { cover: String(doc.book_cover) as LibraryCover } : {}),
          documentId: docId,
          pageSlug: String(doc.page_slug ?? docId),
          pageOrder: Number(doc.page_order ?? 0),
          isIndex: String(doc.book_index_id ?? "") === docId,
          summary: String(doc.summary ?? ""),
        }
      : undefined;
    items.push({
      item,
      botId,
      contributor,
      createdAt: Number(doc.created_at),
      version: Number(doc.version),
      refs: [],
      evidence: [],
      documentId: docId,
      // Manual edits clear generatedBy, but the original project boundary still applies.
      projectDecision: decisions || doc.original_source === "nexagent-decisions",
      summary: String(doc.summary ?? ""),
      ...(wiki ? { wiki } : {}),
    });
  }

  const rows = store.all(`SELECT m.*,t.owner AS topic_owner,t.sensitivity AS topic_sensitivity
    FROM assistant_memories m JOIN bots b ON b.id=m.bot_id LEFT JOIN assistant_topics t ON t.topic_id=m.id
    WHERE b.workspace_id=? AND b.owner_user_id=? AND b.status!='deleted' AND m.status='active'
      AND m.kind IN ('topic','fact','experience') AND t.role IS NOT 'container'
      AND NOT EXISTS (SELECT 1 FROM json_each(m.refs_json) r
        LEFT JOIN agent_messages a ON a.id=json_extract(r.value,'$.id')
        LEFT JOIN conversation_episodes e ON e.id=CASE WHEN json_extract(r.value,'$.id') LIKE 'episode:%' THEN substr(json_extract(r.value,'$.id'),9) END
        LEFT JOIN conversations c ON c.id=COALESCE(a.conversation_id,e.conversation_id)
        WHERE a.deleted_at IS NOT NULL OR c.status='deleted')
    ORDER BY m.updated_at DESC,m.id`, store.workspace, store.owner);
  const readableNames = (topicId: string) =>
    personal.access.readableBots(topicId).flatMap(key => names.has(key) ? [names.get(key)!] : []);
  const entries = new Map<string, LibraryMaterial>();
  for (const row of rows) {
    const botId = String(row.bot_id), id = String(row.id);
    if (!personal.rowValid(botId, row)) continue;
    const shared = row.topic_owner === "user";
    const restricted = row.topic_sensitivity === "restricted" || row.sensitivity === "restricted";
    const assistants = !shared ? [names.get(botId)!] : restricted ? readableNames(id) : [];
    const item: MemoryLibraryItem = {
      id: `memory:${id}`, kind: row.kind === "topic" ? "topic" : row.kind === "experience" ? "experience" : "fact",
      title: String(row.title), content: String(row.content), updatedAt: Number(row.updated_at),
      scope: restricted ? "restricted" : shared ? "workspace" : "bot", assistants,
      origin: row.kind === "topic" ? "summary" : origin(row), evidence: [],
    };
    entries.set(id, { item, botId, contributor: names.get(botId), aboutUser: row.about === "user",
      createdAt: Number(row.created_at), version: Number(row.version), refs: sourceRefs(row), evidence: [] });
  }
  const stale = new Set<string>();
  for (const link of store.all(`SELECT e.topic_id,e.memory_id,m.kind FROM assistant_topic_evidence e
    LEFT JOIN assistant_memories m ON m.id=e.memory_id ORDER BY e.added_at DESC,e.rowid DESC`)) {
    const topic = entries.get(String(link.topic_id)), fact = entries.get(String(link.memory_id));
    if (topic?.item.kind !== "topic" || link.kind === "observation") continue;
    // A retired or inaccessible input cannot silently turn a multi-source conclusion into a single-source one.
    if (!fact || fact.item.kind === "topic" || (topic.item.scope === "bot" && topic.botId !== fact.botId) ||
        (fact.item.kind === "experience" && (topic.botId !== fact.botId || topic.item.scope === "workspace"))) {
      stale.add(String(link.topic_id)); continue;
    }
    if (fact.item.scope === "restricted" && topic.item.scope !== "restricted") {
      if (topic.item.scope === "workspace") topic.item.assistants = readableNames(String(link.topic_id));
      topic.item.scope = "restricted";
    }
    topic.evidence.push(fact);
    topic.item.evidence.push({ content: fact.item.content, origin: fact.item.origin as MemoryEvidence["origin"],
      updatedAt: fact.item.updatedAt, assistant: fact.contributor! });
  }
  for (const id of stale) entries.delete(id);
  const covered = new Set([...entries.values()].flatMap(m => m.evidence.map(e => e.item.id)));
  for (const material of entries.values()) if (!covered.has(material.item.id)) items.push(material);
  return items.sort((a, b) => b.item.updatedAt - a.item.updatedAt || a.item.id.localeCompare(b.item.id));
}
