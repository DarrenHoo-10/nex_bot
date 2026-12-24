import { CoreStore, hash, id, now, type Row } from './store.ts';
import { tokens } from './token-estimate.ts';
import { invalidateTaskRecalls } from './recall-schema.ts';
import { BRIEF_TOKENS, clipTokens, type HandoverEpisodeArchive } from './handover-format.ts';
import { dropVectors, indexBody, lexicalHits } from './retrieval-index.ts';
import type { RetrievalResult } from './retrieval.ts';

// An episode is a stretch of one conversation about one thing. A conversation is continuous for the user, so
// episodes are cut by time (a long gap since the previous user input) or by the user starting a new topic.
// When a handover note is activated, Core saves a structured episode archive derived from its sections so
// search and long-term memory keep reading decisions, operations, open items, and entry references unchanged.

/** A user input this long after the previous one opens a new episode. */
export const EPISODE_GAP_MS = 6 * 60 * 60_000;
export { BRIEF_TOKENS };

export type EpisodeArchive = HandoverEpisodeArchive;

const outcomeLabel = { success: '成功', failure: '失败', unknown: '结果未知' };
/** The archive as readable text: what search shows, what the memory pump reads and what the index covers. */
export function archiveText(archive: EpisodeArchive): string {
  const lines = [`标题：${archive.title}`, `要点：${archive.brief}`];
  if (archive.topics.length) lines.push(`主题：${archive.topics.join('；')}`);
  if (archive.decisions.length) lines.push('决定：', ...archive.decisions.map((item) => `- ${item.decision}${item.reason ? `（原因：${item.reason}）` : ''}`));
  if (archive.operations.length) lines.push('工具操作：', ...archive.operations.map((item) => `- [${outcomeLabel[item.outcome]}] ${item.operation}${item.identifiers.length ? `（标识：${item.identifiers.join('、')}）` : ''}${item.detail ? ` ${item.detail}` : ''}`));
  if (archive.openItems.length) lines.push('未完成：', ...archive.openItems.map((item) => `- ${item}`));
  if (archive.refs.length) lines.push(`原文引用：${archive.refs.join(' ')}`);
  return lines.join('\n');
}

/** Everything of an archive that a long-term memory may rest on, as one text. Its sha-256 is the source hash. */
export const episodeText = (row: Row) => [row.title, row.summary, row.open_items, row.refs_json, row.detail_json].map(String).join('\n');
export const episodeHash = (row: Row) => hash(episodeText(row));

export class Episodes {
  constructor(readonly store: CoreStore) {}

  /**
   * Gap and explicit "new topic" state for the fresh input opening a run.
   * Undefined for a first input or when resuming already-applied inputs (steering never triggers a swap).
   */
  openingGap(taskId: string): { inputId: string; gapMs: number; topic: boolean } | undefined {
    const task = this.store.get('SELECT conversation_id FROM tasks WHERE id=?', taskId);
    const opening = this.store.pending(taskId).find((row) => row.runtime_entry_id == null);
    if (!task || !opening) return;
    const conversation = String(task.conversation_id);
    let mark = this.store.get('SELECT input_seq FROM conversation_topic_marks WHERE conversation_id=?', conversation);
    // A mark that an input has already passed can no longer open an episode.
    if (mark && Number(mark.input_seq) < Number(opening.input_seq)) { this.store.run('DELETE FROM conversation_topic_marks WHERE conversation_id=?', conversation); mark = undefined; }
    const previous = this.store.get('SELECT created_at FROM conversation_inputs WHERE conversation_id=? AND input_seq<? ORDER BY input_seq DESC LIMIT 1', conversation, opening.input_seq);
    if (!previous) return;
    return {
      inputId: String(opening.id),
      gapMs: Math.max(0, Number(opening.created_at) - Number(previous.created_at)),
      topic: Boolean(mark && Number(mark.input_seq) === Number(opening.input_seq)),
    };
  }

  /**
   * Whether the fresh input that starts a run opens a new episode: the user said "new topic" before it (a
   * one-shot mark on exactly that input), or it comes 6 h or more after the conversation's previous input.
   * Undefined for a first input and for runs resuming already-applied inputs (steering never opens one).
   */
  boundary(taskId: string): { reason: 'gap' | 'topic'; inputId: string } | undefined {
    const gap = this.openingGap(taskId);
    if (!gap) return;
    if (gap.topic) return { reason: 'topic', inputId: gap.inputId };
    if (gap.gapMs >= EPISODE_GAP_MS) return { reason: 'gap', inputId: gap.inputId };
  }

  /** Marks the conversation so that its next input opens a new episode. False when there is nothing to separate yet. */
  markTopic(conversationId: string): boolean {
    const conversation = this.store.get('SELECT next_input_seq FROM conversations WHERE id=? AND status=\'open\'', conversationId);
    if (!conversation || Number(conversation.next_input_seq) <= 1) return false;
    this.store.run('INSERT INTO conversation_topic_marks(conversation_id,input_seq,created_at) VALUES(?,?,?) ON CONFLICT(conversation_id) DO UPDATE SET input_seq=excluded.input_seq,created_at=excluded.created_at', conversationId, conversation.next_input_seq, now());
    return true;
  }

  /** Stores the archive of a closed episode, replacing an earlier attempt for the same range, and optionally consumes the topic mark. */
  save(args: { botId: string; conversationId: string; firstEntry: string; lastEntry: string; startedAt: number; endedAt: number; archive: EpisodeArchive; consumeTopicMark?: boolean }): string {
    const { archive } = args, summary = archiveText(archive);
    return this.store.transaction(() => {
      const earlier = this.store.get('SELECT id FROM conversation_episodes WHERE conversation_id=? AND last_entry=?', args.conversationId, args.lastEntry);
      if (earlier) this.remove(String(earlier.id));
      const key = id(), created = Math.max(now(), Number(this.store.get('SELECT COALESCE(MAX(created_at),0) n FROM conversation_episodes WHERE bot_id=?', args.botId)!.n) + 1);
      this.store.insert('conversation_episodes', {
        id: key, bot_id: args.botId, conversation_id: args.conversationId, first_entry: args.firstEntry, last_entry: args.lastEntry,
        started_at: args.startedAt, ended_at: Math.max(args.endedAt, args.startedAt), title: archive.title, summary,
        open_items: JSON.stringify(archive.openItems), refs_json: JSON.stringify(archive.refs), tokens: tokens(summary), created_at: created,
        brief: archive.brief, detail_json: JSON.stringify({ topics: archive.topics, decisions: archive.decisions, operations: archive.operations }),
      });
      this.store.run('INSERT INTO conversation_episode_search(episode_id,body) VALUES(?,?)', key, indexBody(archive.title, summary));
      if (args.consumeTopicMark !== false) {
        this.store.run('DELETE FROM conversation_topic_marks WHERE conversation_id=?', args.conversationId);
      }
      return key;
    });
  }
  remove(episodeId: string) {
    this.store.run('DELETE FROM conversation_episode_search WHERE episode_id=?', episodeId);
    dropVectors(this.store, 'episode', episodeId);
    this.store.run("DELETE FROM assistant_topic_members WHERE kind='episode' AND ref_id=?", episodeId);
    this.store.run("DELETE FROM assistant_topic_member_scan WHERE kind='episode' AND ref_id=?", episodeId);
    this.store.run('DELETE FROM conversation_episodes WHERE id=?', episodeId);
    invalidateTaskRecalls(this.store, [`episode:${episodeId}`]);
  }

  get(botId: string, episodeId: string): Row | undefined {
    return this.store.get('SELECT * FROM conversation_episodes WHERE id=? AND bot_id=?', episodeId, botId);
  }
  /** The archive as search returns it. */
  view(row: Row) {
    return {
      id: row.id, ref: `episode:${row.id}`, title: row.title, content: row.summary, openItems: JSON.parse(String(row.open_items)) as string[],
      refs: JSON.parse(String(row.refs_json)) as string[], ...(JSON.parse(String(row.detail_json)) as object),
      startedAt: row.started_at, endedAt: row.ended_at, conversationId: row.conversation_id, firstEntry: row.first_entry, lastEntry: row.last_entry,
    };
  }

  /**
   * Archives of one assistant matching a query, best first: the archives of a hybrid retrieval the caller already
   * made (`found`), else BM25 over the archive index (no network; callers here are synchronous).
   */
  private ranked(botId: string, query: string, found?: RetrievalResult) {
    if (found) return found.candidates.filter((item) => item.kind === 'episode').map((item) => item.row);
    return lexicalHits(this.store, botId, query, ['episode']).map((hit) => hit.row);
  }
  /** Text search for memory.search: ranked archives, each clipped, within a token budget. */
  search(botId: string, query: string, limit = 5, budget = 3000, retrieved?: RetrievalResult) {
    const found: Array<ReturnType<Episodes['summary']>> = [];
    let remaining = budget;
    for (const row of this.ranked(botId, query, retrieved)) {
      if (found.length >= limit || remaining < 150) break;
      const item = this.summary(row, Math.min(remaining, 800));
      found.push(item); remaining -= tokens(item);
    }
    return found;
  }
  private summary(row: Row, limit: number) {
    return { ref: `episode:${row.id}`, title: row.title, endedAt: row.ended_at, summary: clipTokens(String(row.summary), Math.max(100, limit - 100)), openItems: JSON.parse(String(row.open_items)) as string[] };
  }

  /** Removes every archive of an assistant (a forget plan reached it); returns their ids as memory source ids. */
  forgetBot(botId: string): Set<string> {
    const ids = new Set<string>();
    for (const row of this.store.all('SELECT id FROM conversation_episodes WHERE bot_id=?', botId)) { ids.add('episode:' + row.id); this.remove(String(row.id)); }
    this.store.run('DELETE FROM conversation_topic_marks WHERE conversation_id IN (SELECT id FROM conversations WHERE bot_id=?)', botId);
    return ids;
  }
}
