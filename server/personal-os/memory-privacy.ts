import { existsSync, readFileSync, writeFileSync, renameSync } from "node:fs";
import path from "node:path";
import { CoreStore, canonical, hash, id, now, text, type Row } from "./store.ts";
import { withdrawShots } from "./cli-agents/dispatch-shots.ts";
import { Episodes } from "./episodes.ts";
import { CoreMemory } from "./core-memory.ts";
import { invalidateTaskRecalls } from "./recall-schema.ts";
import { deleteNotesForBot, deleteNotesForTask } from "./note-items.ts";
import { deleteHandoverForConversation, deleteHandoversForBot, deleteHandoversForTask } from "./handover.ts";
import { dropVectors } from "./retrieval-index.ts";
import { dropDocumentChunksTx } from "./document-chunks.ts";
import { memoryId } from "./memory-delete.ts";
import { forgetBotAccess, forgetBotTree, forgetTopic } from "./topic-tree.ts";
import { expandSupersedeChain, findDocMirrorMemoryIds, retractWorkspaceMemoriesTx } from "./unified-memory.ts";
import { refreshBookLinksTx } from "./wiki-kb.ts";

/**
 * `memories`: topic entries whose own text matches the selector (a plan journaled before topics existed has none).
 * `sources`, `banks` and `hashes` belonged to the external memory engine, removed in memory v2 (decision 5): plans journaled
 * before still carry them, and nothing reads them.
 */
export interface ForgetPlan { documents: string[]; messages: string[]; tasks: string[]; bots: string[]; memories?: string[]; workspaceMemories?: string[]; kbBooks?: string[]; matchedKbBooks?: string[]; selectorHash: string; revision: string; sources?: string[]; banks?: string[]; hashes?: string[] }
const redacted = "[已遗忘]";
export class MemoryPrivacy {
  readonly episodes: Episodes;
  constructor(readonly store: CoreStore) { this.episodes = new Episodes(store); }
  preview(botId: string, selector: Record<string, unknown>): ForgetPlan {
    if (!this.store.get("SELECT id FROM bots WHERE id=?", botId)) throw new Error("助手不存在");
    const document = typeof selector.documentId === "string" ? memoryId(text(selector.documentId, 100)) : undefined;
    const query = document ? "" : text(selector.query, 200).normalize("NFKC").toLocaleLowerCase();
    const docs = document
      ? this.store.all("SELECT d.*,c.content FROM memory_documents d JOIN memory_content c ON c.document_id=d.id WHERE d.workspace_id=? AND d.owner_user_id=?", this.store.workspace, this.store.owner)
      : this.store.all("SELECT d.*,c.content FROM memory_documents d JOIN memory_content c ON c.document_id=d.id WHERE d.bot_id=? OR d.scope='workspace'", botId);
    if (document && !docs.some((d) => d.id === document)) throw new Error("记忆不存在");
    const messages = this.store.all("SELECT * FROM agent_messages WHERE bot_id=?", botId);
    const matchesText = (value: unknown) => String(value ?? "").normalize("NFKC").toLocaleLowerCase().includes(query);
    const matchesTags = (rawTagsJson: unknown) => {
      try {
        const parsed = JSON.parse(String(rawTagsJson ?? "[]"));
        return Array.isArray(parsed) && parsed.some((tag) => typeof tag === "string" && matchesText(tag));
      } catch {
        return false;
      }
    };
    const matches = (row: Row) => matchesText(row.content) || matchesText(row.title) || matchesText(row.summary) || matchesText(row.page_slug);
    const documents = new Set(docs.filter((d) => document ? d.id === document : matches(d)).map((d) => String(d.id)));
    if (!document) for (const version of this.store.all("SELECT v.* FROM memory_document_versions v JOIN memory_documents d ON d.id=v.document_id WHERE d.bot_id=? OR d.scope='workspace'", botId)) if (matches(version)) documents.add(String(version.document_id));
    const matchedBooks = new Set<string>();
    if (!document) {
      for (const b of this.store.all("SELECT id, slug, title, description FROM kb_books WHERE workspace_id=? AND owner_user_id=? AND (bot_id=? OR scope='workspace')", this.store.workspace, this.store.owner, botId)) {
        if (matchesText(b.title) || matchesText(b.description) || matchesText(b.slug)) {
          matchedBooks.add(String(b.id));
        }
      }
    }
    const workspaceMemorySeeds = new Set<string>();
    if (!document) {
      for (const wm of this.store.all("SELECT id, title, content, tags_json FROM workspace_memories WHERE workspace_id=? AND owner_user_id=? AND (scope!='bot' OR bot_id=?)", this.store.workspace, this.store.owner, botId)) {
        if (matchesText(wm.title) || matchesText(wm.content) || matchesTags(wm.tags_json)) {
          workspaceMemorySeeds.add(String(wm.id));
        }
      }
      for (const wv of this.store.all("SELECT v.memory_id, v.title, v.content, v.tags_json FROM workspace_memory_versions v JOIN workspace_memories m ON m.id=v.memory_id WHERE m.workspace_id=? AND m.owner_user_id=? AND (m.scope!='bot' OR m.bot_id=?)", this.store.workspace, this.store.owner, botId)) {
        if (matchesText(wv.title) || matchesText(wv.content) || matchesTags(wv.tags_json)) {
          workspaceMemorySeeds.add(String(wv.memory_id));
        }
      }
    }
    const messageIds = new Set(document ? [] : messages.filter(matches).map((m) => String(m.id)));
    // Archives of closed episodes are derived from the conversation. One that matches, or that a matching memory
    // rests on, is forgotten with the assistant's other derived data (redact removes every archive of a reached assistant).
    const hitEpisodes = new Set<string>();
    if (!document) for (const episode of this.store.all("SELECT title,summary,open_items,id FROM conversation_episodes WHERE bot_id=?", botId)) if (matches({ title: episode.title, content: `${episode.summary}\n${episode.open_items}` })) hitEpisodes.add(`episode:${episode.id}`);
    // A matching fact or experience takes the originals it rests on with it. A matching topic is dropped by itself: it
    // is a digest of many facts, and the originals of the unrelated ones must not go because one detail did (a topic
    // that cites a forgotten original is dropped with it anyway, below).
    const topics = new Set<string>();
    if(!document)for(const memory of this.store.all('SELECT * FROM assistant_memories WHERE bot_id=?',botId))if(matches(memory)){
      if(memory.kind==='topic'){topics.add(String(memory.id));continue;}
      for(const ref of JSON.parse(String(memory.refs_json)))(String(ref.id).startsWith('episode:')?hitEpisodes:messageIds).add(String(ref.id));
    }
    // A document is forgotten with what derives from it in memory (redact); the conversations that read it are the
    // user's history and stay. Matching messages take every task that may have seen them along (causal closure).
    const tasks = new Set<string>(), bots = new Set<string>();
    if (messageIds.size || hitEpisodes.size) bots.add(botId);
    // Explicit document removal keeps readers. A keyword purge also reaches
    // those readers and documents written by downstream tasks, including edits.
    const readers = new Map<string, string[]>(), messageReaders = new Map<string, string[]>();
    const writes = document ? [] : this.store.all(`SELECT r.memory_document_id AS document_id, t.task_id
      FROM memory_write_receipts r JOIN tool_calls t ON t.id=r.tool_call_id`);
    if (!document) for (const use of this.store.all("SELECT task_id,message_id FROM assistant_memory_uses")) {
      const ref = String(use.message_id), task = String(use.task_id);
      if (messageIds.has(ref) || hitEpisodes.has(ref)) tasks.add(task);
      const seenBy = messageReaders.get(ref);
      if (seenBy) seenBy.push(task);
      else messageReaders.set(ref, [task]);
      if (ref.startsWith("document:")) {
        const key = ref.slice("document:".length);
        const list = readers.get(key);
        if (list) list.push(task);
        else readers.set(key, [task]);
      }
    }
    const allTasks = this.store.all("SELECT id,bot_id,ended_at FROM tasks"), dependencies = this.store.all("SELECT * FROM memory_task_dependencies");
    const jobs = this.store.all("SELECT id,origin_task_id,conversation_id,kept_bot_id FROM agent_jobs").map((job) => ({ origin_task_id: job.origin_task_id, kept: job.kept_bot_id,
      // The turn that kept the helper may have said what the user likes about it.
      keptIn: job.kept_bot_id ? this.store.get("SELECT task_id FROM agent_messages WHERE source_key=?", `job-keep:${job.kept_bot_id}`)?.task_id : undefined, tasks: this.store.all("SELECT id FROM tasks WHERE conversation_id=?", job.conversation_id).map((task) => String(task.id)) }));
    for (const message of messages) if (messageIds.has(String(message.id)) && message.task_id) tasks.add(String(message.task_id));
    // Conservative causal closure: a mixed-source answer is removed whole.
    let changed = true;
    while (changed) {
      const before = tasks.size + documents.size;
      for (const write of writes) if (tasks.has(String(write.task_id))) documents.add(String(write.document_id));
      for (const doc of documents) for (const task of readers.get(doc) ?? []) tasks.add(task);
      for (const dependency of dependencies) if (tasks.has(String(dependency.parent_task_id))) tasks.add(String(dependency.task_id));
      for (const origin of this.store.all("SELECT o.task_id parent_task_id,c.task_id FROM routine_origins o JOIN routine_occurrences c ON c.routine_id=o.routine_id WHERE c.task_id IS NOT NULL")) if (tasks.has(String(origin.parent_task_id))) tasks.add(String(origin.task_id));
      for (const attempt of this.store.all("SELECT o.task_id parent_task_id,a.task_id FROM routine_origins o JOIN routine_occurrences c ON c.routine_id=o.routine_id JOIN routine_occurrence_attempts a ON a.occurrence_id=c.id")) if (tasks.has(String(attempt.parent_task_id))) tasks.add(String(attempt.task_id));
      // A background job is one context over its rounds, and it was dispatched with the dispatching turn's words.
      for (const job of jobs) if ((job.origin_task_id && tasks.has(String(job.origin_task_id))) || job.tasks.some((task) => tasks.has(task))) for (const task of job.tasks) tasks.add(task);
      // A helper the user kept opened its chat with that job's result; whoever read it there saw it too.
      for (const job of jobs) if (job.kept && (tasks.has(String(job.keptIn)) || job.tasks.some((task) => tasks.has(task)))) {
        for (const message of this.store.all("SELECT id FROM agent_messages WHERE source_key IN (?,?)", `job-kept:${job.kept}`, `job-kept-page:${job.kept}`)) {
          messageIds.add(String(message.id));
          for (const task of messageReaders.get(String(message.id)) ?? []) tasks.add(task);
        }
        bots.add(String(job.kept));
      }
      for (const link of this.store.all("SELECT parent_task_id,child_task_id,root_task_id FROM a2a_messages")) if ([link.parent_task_id, link.child_task_id, link.root_task_id].some((t) => tasks.has(String(t)))) for (const t of [link.parent_task_id, link.child_task_id, link.root_task_id]) tasks.add(String(t));
      for (const task of allTasks) if (tasks.has(String(task.id))) bots.add(String(task.bot_id));
      for (const task of allTasks) if (task.ended_at === null && bots.has(String(task.bot_id))) tasks.add(String(task.id));
      changed = before !== tasks.size + documents.size;
    }
    for (const message of this.store.all("SELECT id,bot_id,task_id FROM agent_messages")) if (tasks.has(String(message.task_id))) { messageIds.add(String(message.id)); bots.add(String(message.bot_id)); }
    for (const task of allTasks) if (tasks.has(String(task.id))) bots.add(String(task.bot_id));
    // Stop current work of affected contacts: its live Pi context may contain
    // raw history even if it hasn't reached a model-request boundary yet.
    for (const task of this.store.all("SELECT id,bot_id FROM tasks WHERE ended_at IS NULL")) if (bots.has(String(task.bot_id))) tasks.add(String(task.id));
    for (const docId of documents) {
      for (const mirrorId of findDocMirrorMemoryIds(this.store, docId)) workspaceMemorySeeds.add(mirrorId);
    }
    const workspaceMemories = expandSupersedeChain(this.store, workspaceMemorySeeds).sort();
    // Derive books that will have zero active pages left once `documents` are forgotten (including books
    // that were already soft-deleted earlier and still hold plaintext title/description/slug),
    // distinguishing them from books that keep surviving pages and only swap index_document_id.
    const docList = [...documents];
    const touchedBookIds = new Set<string>();
    if (docList.length) {
      const ph = docList.map(() => "?").join(",");
      for (const row of this.store.all(`SELECT DISTINCT book_id FROM memory_documents WHERE id IN (${ph}) AND book_id IS NOT NULL`, ...docList)) {
        touchedBookIds.add(String(row.book_id));
      }
    }
    const emptiedBooks = new Set<string>();
    for (const bid of touchedBookIds) {
      const remainingActive = this.store
        .all("SELECT id FROM memory_documents WHERE book_id=? AND status='active'", bid)
        .filter((r) => !documents.has(String(r.id)));
      if (remainingActive.length === 0) {
        emptiedBooks.add(bid);
      }
    }
    const matchedKbBooks = [...matchedBooks].sort();
    const kbBooks = [...new Set([...matchedBooks, ...emptiedBooks])].sort();
    const result = {
      documents: [...documents].sort(),
      messages: [...messageIds].sort(),
      tasks: [...tasks].sort(),
      bots: [...bots].sort(),
      memories: [...topics].sort(),
      ...(workspaceMemories.length ? { workspaceMemories } : {}),
      ...(kbBooks.length ? { kbBooks, matchedKbBooks } : {}),
      selectorHash: hash(canonical({ botId, document, query })),
    };
    const wmSnapshot = workspaceMemories.length
      ? this.store.all(
          `SELECT id, status, version, content_hash FROM workspace_memories
           WHERE id IN (${workspaceMemories.map(() => "?").join(",")}) ORDER BY id`,
          ...workspaceMemories,
        )
      : [];
    const kbSnapshot = kbBooks.length
      ? this.store.all(
          `SELECT id, status, version, slug, title FROM kb_books
           WHERE id IN (${kbBooks.map(() => "?").join(",")}) ORDER BY id`,
          ...kbBooks,
        )
      : [];
    const revision = hash(
      canonical({
        ...result,
        docs: this.store.all("SELECT id,version,content_hash FROM memory_documents"),
        seqs: this.store.all("SELECT bot_id,next_seq FROM agent_inboxes"),
        wmSnapshot,
        kbSnapshot,
      }),
    );
    return { ...result, revision };
  }
  persist(plan: ForgetPlan) {
    const file = path.join(this.store.dir, "forget-journal.json"), records = existsSync(file) ? JSON.parse(this.store.decrypt(readFileSync(file, "utf8"))) as Array<{ id: string; plan: ForgetPlan }> : [];
    const record = { id: id(), plan }; records.push(record);
    // Write before SQLite mutation, so a crash or an older Core DB restored
    // into this profile must replay its identity-only tombstones before reads.
    const temporary = file + ".tmp"; writeFileSync(temporary, this.store.encrypt(JSON.stringify(records)), { mode: 0o600 }); renameSync(temporary, file);
    return record;
  }
  replay(apply: (plan: ForgetPlan) => void) {
    const file = path.join(this.store.dir, "forget-journal.json");
    if (!existsSync(file)) return;
    for (const record of JSON.parse(this.store.decrypt(readFileSync(file, "utf8"))) as Array<{ id: string; plan: ForgetPlan }>) if ([undefined, "pending"].includes(this.store.get("SELECT status FROM memory_forget_rules WHERE id=?", record.id)?.status as string | undefined)) {
      this.redact(record.plan, record.id); apply(record.plan);
    }
  }
  /**
   * Removes one memory with everything derived from it: its versions, index row, vector, evidence links and topic
   * summary, and notes its index line for removal. The facts a deleted topic rested on that survive have no topic
   * any more, and are merged afresh, into new topics, by the next pass (topic-memory.ts).
   */
  private dropMemory(key: string, forgotten: Set<string>) {
    const kind=this.store.get('SELECT kind FROM assistant_memories WHERE id=?',key)?.kind;
    if(!kind)return;
    forgotten.add('memory:'+key);
    // A topic leaves its container (which is to be rewritten, or dissolved); a container is taken down whole.
    if(kind==='topic')forgetTopic(this.store,key,forgotten);
    this.store.run('DELETE FROM assistant_memory_versions WHERE id=?',key);
    this.store.run('DELETE FROM assistant_memory_search WHERE memory_id=?',key);
    dropVectors(this.store,'memory',key);
    this.store.run('DELETE FROM assistant_topic_evidence WHERE topic_id=? OR memory_id=?',key,key);
    this.store.run('DELETE FROM assistant_topics WHERE topic_id=?',key);
    this.store.run('DELETE FROM assistant_memories WHERE id=?',key);
  }
  /** Allocates a conflict-free, replay-idempotent redacted slug inside the write lock so UNIQUE(workspace_id, owner_user_id, slug) WHERE status='active' can never fail. */
  private allocateRedactedBookSlug(bookId: string): string {
    const existing = this.store.get("SELECT slug, workspace_id, owner_user_id FROM kb_books WHERE id=?", bookId);
    const ws = String(existing?.workspace_id ?? this.store.workspace);
    const owner = String(existing?.owner_user_id ?? this.store.owner);
    const base = `redacted-${hash(bookId).slice(0, 16)}`;
    if (existing && String(existing.slug ?? "").startsWith(base)) return String(existing.slug);
    let candidate = base;
    let suffix = 2;
    while (
      this.store.get(
        "SELECT 1 FROM kb_books WHERE workspace_id=? AND owner_user_id=? AND slug=? AND status='active' AND id!=?",
        ws,
        owner,
        candidate,
        bookId,
      )
    ) {
      candidate = `${base}-${suffix++}`;
    }
    return candidate;
  }

  redact(plan: ForgetPlan, ruleId: string, assistantLifecycle = false) {
    this.store.transaction(() => {
      this.store.run("UPDATE memory_privacy_maintenance SET active=1 WHERE id=1");
      const affectedWorkspaceMemories = new Set<string>(plan.workspaceMemories ?? []);
      const affectedBooks = new Set<string>(plan.kbBooks ?? []);
      const metadataMatchedBooks = new Set<string>(plan.matchedKbBooks !== undefined ? plan.matchedKbBooks : (plan.kbBooks ?? []));
      const survivingBooks = new Set<string>();
      const emptiedBooks = new Set<string>();
      for (const document of plan.documents) {
        const docBook = this.store.get("SELECT book_id FROM memory_documents WHERE id=?", document);
        this.store.run("UPDATE memory_documents SET version=version+CASE WHEN status='active' THEN 1 ELSE 0 END,status='deleted',title=?,summary='',page_slug=NULL,updated_at=? WHERE id=?", redacted, now(), document);
        this.store.run("UPDATE memory_content SET content='' WHERE document_id=?", document);
        this.store.run("UPDATE memory_document_versions SET content='',title=? WHERE document_id=?", redacted, document);
        this.store.run("DELETE FROM memory_search WHERE document_id=?", document);
        dropVectors(this.store, "document", document);
        dropDocumentChunksTx(this.store, document);
        this.store.run("DELETE FROM assistant_topic_members WHERE kind='document' AND ref_id=?", document);
        this.store.run("DELETE FROM assistant_topic_member_scan WHERE kind='document' AND ref_id=?", document);
        this.store.run("DELETE FROM kb_links WHERE from_document_id=? OR to_document_id=?", document, document);
        if (docBook?.book_id) {
          const bid = String(docBook.book_id);
          const remaining = this.store.all("SELECT id FROM memory_documents WHERE book_id=? AND status='active' ORDER BY page_order ASC, created_at ASC", bid);
          if (!remaining.length) {
            affectedBooks.add(bid);
            emptiedBooks.add(bid);
            survivingBooks.delete(bid);
            this.store.run("UPDATE kb_books SET status='deleted', title=?, description='', slug=?, index_document_id=NULL, updated_at=?, version=version+1 WHERE id=?", redacted, this.allocateRedactedBookSlug(bid), now(), bid);
          } else {
            survivingBooks.add(bid);
            this.store.run("UPDATE kb_books SET index_document_id=CASE WHEN index_document_id=? THEN ? ELSE index_document_id END, updated_at=?, version=version+1 WHERE id=?", document, remaining[0]!.id, now(), bid);
          }
        }
        for (const mirrorId of findDocMirrorMemoryIds(this.store, document)) affectedWorkspaceMemories.add(mirrorId);
      }
      // Refresh kb_links on surviving Wiki books so replacement index links become kind='index' and resolved titles rebuild edges.
      for (const bid of survivingBooks) {
        if (!emptiedBooks.has(bid)) refreshBookLinksTx(this.store, bid);
      }
      for (const bookId of metadataMatchedBooks) {
        if (emptiedBooks.has(bookId)) continue;
        this.store.run("UPDATE kb_books SET title=?, description='', slug=?, updated_at=?, version=version+1 WHERE id=?", redacted, this.allocateRedactedBookSlug(bookId), now(), bookId);
      }
      const retractedWorkspaceMemoryIds = expandSupersedeChain(this.store, affectedWorkspaceMemories);
      retractWorkspaceMemoriesTx(this.store, retractedWorkspaceMemoryIds, "redact");
      // Scrub details_json of existing memory/KB audit_records scoped strictly by workspace_id, entity_type, entity_id, and action
      // so unrelated entities (such as bots or devices sharing an ID with a custom documentId) are never touched.
      for (const docId of plan.documents) {
        this.store.run(
          "UPDATE audit_records SET details_json='{}' WHERE workspace_id=? AND entity_type='memory' AND entity_id=? AND action IN ('memory.write','memory.delete','kb.page.create','kb.page.update','kb.page.delete')",
          this.store.workspace,
          docId,
        );
      }
      for (const bookId of affectedBooks) {
        this.store.run(
          "UPDATE audit_records SET details_json='{}' WHERE workspace_id=? AND entity_type='kb_book' AND entity_id=? AND action IN ('kb.book.create','kb.book.delete')",
          this.store.workspace,
          bookId,
        );
        this.store.run(
          "UPDATE audit_records SET details_json='{}' WHERE workspace_id=? AND entity_type='memory' AND action IN ('kb.page.create','kb.page.update','kb.page.delete') AND json_extract(details_json, '$.bookId')=?",
          this.store.workspace,
          bookId,
        );
      }
      for (const memId of retractedWorkspaceMemoryIds) {
        this.store.run(
          "UPDATE audit_records SET details_json='{}' WHERE workspace_id=? AND entity_type='workspace_memory' AND entity_id=? AND action IN ('workspace_memory.create','workspace_memory.update','workspace_memory.supersede','workspace_memory.delete')",
          this.store.workspace,
          memId,
        );
      }
      for (const message of plan.messages) {
        const row = this.store.get("SELECT conversation_id,source_key FROM agent_messages WHERE id=?", message);
        const opened = /^job-kept:(.+)$/.exec(String(row?.source_key ?? ""))?.[1];
        if (opened) this.store.run("UPDATE agent_jobs SET brief_json=json_remove(brief_json,'$.kept','$.keptReport') WHERE kept_bot_id=?", opened);
        const dispatched = /^cli-dispatch-start:(.+)$/.exec(String(row?.source_key ?? ""))?.[1];
        if (dispatched) withdrawShots(this.store, "id=?", dispatched);
        if (row?.conversation_id) deleteHandoverForConversation(this.store, String(row.conversation_id));
        this.store.run("UPDATE agent_messages SET content=? WHERE id=?", redacted, message);
      }
      for (const task of plan.tasks) {
        if (!this.store.get("SELECT id FROM tasks WHERE id=?", task)) continue;
        this.store.run("INSERT OR IGNORE INTO memory_forgotten_tasks VALUES(?)", task);
        // The task's recalled memories, prepared handover, and the note items (plus pre-edit history) it wrote are deleted permanently.
        deleteNotesForTask(this.store, task);
        deleteHandoversForTask(this.store, task);
        this.store.run("DELETE FROM task_recall WHERE task_id=?", task);
        this.store.run("UPDATE tasks SET objective=?,result_summary=? WHERE id=?", redacted, redacted, task);
        this.store.run("UPDATE conversation_inputs SET content_json=? WHERE task_id=?", JSON.stringify({ text: redacted }), task);
        this.store.run("UPDATE transcript SET content=? WHERE task_id=?", redacted, task);
        if (!assistantLifecycle) this.store.run("UPDATE agent_messages SET content=? WHERE task_id=?", redacted, task);
        this.store.run("UPDATE agent_journal SET objective=?,result=? WHERE task_id=?", redacted, redacted, task);
        // The pictures of work this task handed out go too; the trigger drops the files.
        withdrawShots(this.store, "id IN (SELECT json_extract(result_json,'$.dispatchId') FROM tool_calls WHERE task_id=? AND tool_name='cli.send' AND json_valid(result_json))", task);
        this.store.run("UPDATE tool_calls SET arguments_json='{}',canonical_envelope='{}',result_json=? WHERE task_id=?", JSON.stringify({ forgotten: true }), task);
        this.store.run("UPDATE routine_tool_receipts SET result_json=? WHERE call_id IN (SELECT id FROM tool_calls WHERE task_id=?)", JSON.stringify({ forgotten: true }), task);
        if (!assistantLifecycle) for (const origin of this.store.all("SELECT routine_id FROM routine_origins WHERE task_id=?", task)) {
          this.store.run("UPDATE agent_routines SET name=?,prompt=?,enabled=0,next_due_at=NULL,version=version+1 WHERE id=?", redacted, redacted, origin.routine_id);
          this.store.run("UPDATE routine_occurrences SET name=?,prompt=?,reason=NULL WHERE routine_id=?", redacted, redacted, origin.routine_id);
          this.store.run("UPDATE routine_occurrences SET status='cancelled',retry_at=NULL WHERE routine_id=? AND status IN ('pending','retrying')", origin.routine_id);
          this.store.run("UPDATE routine_occurrence_attempts SET error=NULL WHERE occurrence_id IN (SELECT id FROM routine_occurrences WHERE routine_id=?)", origin.routine_id);
          this.store.run("UPDATE routine_tool_receipts SET result_json=? WHERE call_id IN (SELECT id FROM tool_calls WHERE tool_name='routine.save' AND (target_id=? OR id=?))", JSON.stringify({ forgotten: true }), origin.routine_id, String(origin.routine_id).replace(/^tool:/, ""));
        }
        this.store.run("UPDATE call_reconciliations SET evidence_json='{}' WHERE tool_call_id IN (SELECT id FROM tool_calls WHERE task_id=?)", task);
        this.store.run("UPDATE audit_records SET details_json='{}' WHERE entity_id=? OR entity_id IN (SELECT id FROM tool_calls WHERE task_id=?)", task, task);
        this.store.run("UPDATE a2a_messages SET payload=?,result=? WHERE parent_task_id=? OR child_task_id=?", redacted, JSON.stringify({ result: redacted }), task, task);
        this.store.run("UPDATE conversations SET title=? WHERE id=(SELECT conversation_id FROM tasks WHERE id=?)", redacted, task);
        this.store.run("UPDATE routine_occurrences SET name=?,prompt=?,reason=NULL WHERE task_id=?", redacted, redacted, task);
        this.store.run("UPDATE routine_occurrences SET status='cancelled',retry_at=NULL WHERE task_id=? AND status IN ('pending','running','retrying')", task);
        this.store.run("UPDATE routine_occurrence_attempts SET error=NULL WHERE task_id=?", task);
        // A background job of a forgotten round keeps no title, brief, progress or report, and takes no more input.
        const job = this.store.get("SELECT j.id FROM agent_jobs j JOIN tasks t ON t.conversation_id=j.conversation_id WHERE t.id=?", task);
        if (job) {
          this.store.run("UPDATE agent_jobs SET title=?,brief_json='{}',progress=NULL,stopped_at=COALESCE(stopped_at,?) WHERE id=?", redacted, now(), job.id);
          this.store.run("UPDATE agent_messages SET content=? WHERE source_key=?", redacted, `job-start:${job.id}`);
        }
        for (const split of this.store.all("SELECT id FROM job_splits WHERE origin_task_id=? OR id=(SELECT split_id FROM agent_jobs WHERE id=?)", task, String(job?.id ?? ""))) {
          this.store.run("UPDATE job_splits SET title=?,stopped_at=COALESCE(stopped_at,?) WHERE id=?", redacted, now(), split.id);
          this.store.run("UPDATE agent_messages SET content=? WHERE source_key=?", redacted, `job-split:${split.id}`);
        }
        this.store.run("UPDATE agent_job_reports SET summary=?,question=CASE WHEN question IS NULL THEN NULL ELSE ? END,detail=NULL WHERE task_id=?", redacted, redacted, task);
        this.store.run("UPDATE job_tool_receipts SET result_json=? WHERE call_id IN (SELECT id FROM tool_calls WHERE task_id=?)", JSON.stringify({ forgotten: true }), task);
      }
      // Topic lines of core memory and stored task recalls that point at something forgotten go with it.
      const forgotten = new Set<string>([
        ...plan.documents.map((document) => `memory:${document}`),
        ...retractedWorkspaceMemoryIds.map((memId) => `memory:${memId}`),
      ]), erased = new Set<string>(plan.messages);
      for (const bot of plan.bots) {
        this.store.run('DELETE FROM context_checkpoints WHERE bot_id=?',bot);
        this.store.run('DELETE FROM assistant_working_notes WHERE bot_id=?',bot);
        deleteNotesForBot(this.store, bot);
        deleteHandoversForBot(this.store, bot);
        this.store.run('DELETE FROM task_recall WHERE bot_id=?',bot);
        // Compaction failure records name entries of this assistant's runtimes.
        this.store.run('DELETE FROM compaction_failures WHERE runtime_id IN (SELECT id FROM runtime_sessions WHERE bot_id=?)',bot);
        // Episode archives and their index are derived data like checkpoints: all of the reached assistant's go,
        // and with them every memory that rests on one.
        const archives=this.episodes.forgetBot(bot);
        for(const ref of archives){forgotten.add(ref);erased.add(ref);}
        // Remove complete mixed-source records (including prior versions),
        // while retaining unrelated facts in this assistant's bank.
        for(const memory of this.store.all('SELECT * FROM assistant_memories WHERE bot_id=?',bot)){
          if (assistantLifecycle && this.store.get("SELECT 1 FROM assistant_topics WHERE topic_id=? AND owner='user'", memory.id)) continue;
          const versions=[memory,...this.store.all('SELECT refs_json FROM assistant_memory_versions WHERE id=?',memory.id)];
          // A topic is the union of its evidence's sources, so one forgotten fact takes every topic that cites it along.
          if(versions.some(version=>(JSON.parse(String(version.refs_json)) as Array<{id:string}>).some(ref=>plan.messages.includes(ref.id)||archives.has(ref.id)))) this.dropMemory(String(memory.id),forgotten);
        }
        // Containers, members, moves and cached vectors of the assistant go with the rest of what was derived from its conversations.
        if (!assistantLifecycle) forgetBotTree(this.store,bot,forgotten);
        this.store.run('DELETE FROM assistant_memory_imports WHERE bot_id=?',bot);
        this.store.run('DELETE FROM assistant_memory_steps WHERE bot_id=?',bot);
        this.store.run('UPDATE assistant_memory_settings SET version=version+1,consolidated_at=0,profile_at=0 WHERE bot_id=?',bot);
      }
      // User topics of other assistants rest on facts of several of them: one that cites anything forgotten goes, and its remaining facts are merged afresh.
      if (!assistantLifecycle) for(const memory of this.store.all("SELECT m.* FROM assistant_memories m JOIN assistant_topics t ON t.topic_id=m.id WHERE t.owner='user'")){
        const versions=[memory,...this.store.all('SELECT refs_json FROM assistant_memory_versions WHERE id=?',memory.id)];
        if(versions.some(version=>(JSON.parse(String(version.refs_json)) as Array<{id:string}>).some(ref=>erased.has(ref.id))))this.dropMemory(String(memory.id),forgotten);
      }
      // Topics whose own text matched, whether or not anything they cite was forgotten.
      for(const key of plan.memories??[])this.dropMemory(key,forgotten);
      // Its grants go and the user topics it looked after pass to another steward; they are the user's, not the assistant's.
      if (!assistantLifecycle) for(const bot of plan.bots)forgetBotAccess(this.store,bot);
      new CoreMemory(this.store).dropRefs(forgotten);
      invalidateTaskRecalls(this.store, forgotten);
      if (!assistantLifecycle) this.store.run("INSERT INTO memory_forget_rules VALUES(?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET status=excluded.status,completed_at=excluded.completed_at", ruleId, plan.selectorHash, JSON.stringify(plan), "completed", now(), now());
      this.store.run("UPDATE memory_privacy_maintenance SET active=0 WHERE id=1");
      if (!assistantLifecycle) {
        this.store.audit("memory.forget", "forget", ruleId, {
          documents: plan.documents.length,
          messages: plan.messages.length,
          tasks: plan.tasks.length,
          workspaceMemories: plan.workspaceMemories?.length ?? 0,
          kbBooks: plan.kbBooks?.length ?? 0,
        });
      }
    });
  }
}
