import { CONVERSATION_TURNS, type CliItem, type CliOpResult } from "../../../shared/cli-agents.ts";
import { conversationPage, type ProjectedTurn } from "../cli-conversation.ts";
import type { CoreStore } from "../store.ts";

type ReadPage = CliOpResult["read"];
const RETAIN_TURNS = 100;
const DETAIL_PAGES = 12;

/** Body retention is by whole turns. Only logs explicitly opened by a viewer
 * enter the separate, bounded memory cache; they are never stored as replies. */
export class ConversationCache {
  private readonly details = new Map<string, { key: string; page: ReadPage }>();
  private readonly fragments = new Map<string, { epoch: number; items: CliItem[]; more: boolean; bytes: number }>();
  private readonly revisions = new Map<string, number>();
  private serial = 0;

  constructor(private readonly store: CoreStore) {}

  revision(key: string) { return this.revisions.get(key); }

  stop(key: string) {
    this.fragments.delete(key);
    this.revisions.delete(key);
  }

  forget(key: string) {
    this.stop(key);
    for (const [id, entry] of this.details) if (entry.key === key) this.details.delete(id);
  }

  close() {
    this.fragments.clear();
    this.revisions.clear();
    this.details.clear();
  }

  reset(key: string) {
    this.forget(key);
    this.store.run("DELETE FROM cli_agent_conversation WHERE session_key=?", key);
  }

  detail(key: string, turnId: string, epoch: number, before?: string): ReadPage | undefined {
    return this.details.get(JSON.stringify([key, turnId, epoch, before]))?.page;
  }

  rememberDetail(key: string, turnId: string, before: string | undefined, page: ReadPage) {
    const id = JSON.stringify([key, turnId, page.epoch, before]);
    this.details.delete(id);
    this.details.set(id, { key, page });
    if (this.details.size > DETAIL_PAGES) this.details.delete(this.details.keys().next().value!);
  }

  push(key: string, items: CliItem[], epoch: number, frame: { reset?: boolean; continues?: boolean; more?: boolean; removeIds?: string[] }) {
    this.revisions.set(key, ++this.serial);
    if (frame.reset) this.fragments.delete(key);
    const pending = this.fragments.get(key);
    if (pending || frame.continues) {
      // A disconnect between frames must not truncate the last usable offline page.
      const snapshot = pending ?? { epoch, items: [], more: !!frame.more, bytes: 0 };
      if (frame.continues) this.fragments.set(key, snapshot);
      else this.fragments.delete(key);
      snapshot.bytes += Buffer.byteLength(JSON.stringify(items));
      if (snapshot.epoch !== epoch || snapshot.bytes > 16 * 1024 * 1024) {
        snapshot.items.length = 0;
        return;
      }
      snapshot.items.push(...items);
      if (!frame.continues) this.write(key, snapshot.items, epoch, true, !snapshot.more);
      return;
    }
    this.write(key, items, epoch, !!frame.reset, frame.reset && !frame.more, frame.removeIds);
  }

  /** Only the leading item has turnInfo, including in a split reset. A delta
   * updating just that item's live status must not delete its siblings. */
  write(key: string, items: CliItem[], epoch: number, replaceTurns: boolean, replaceAll = false, removeIds?: string[]) {
    this.store.transaction(() => {
      if (replaceAll) {
        this.store.run("DELETE FROM cli_agent_conversation WHERE session_key=?", key);
      } else if (replaceTurns) {
        for (const item of items) if (item.turnId && item.turnInfo) {
          this.store.run("DELETE FROM cli_agent_conversation WHERE session_key=? AND turn_id=?", key, item.turnId);
        }
      }
      for (const id of removeIds ?? []) this.store.run("DELETE FROM cli_agent_conversation WHERE session_key=? AND item_id=?", key, id);
      for (const item of items) {
        if (!item.turnId) continue;
        this.store.run(`INSERT INTO cli_agent_conversation(session_key,item_id,turn_id,seq,ts,epoch,body) VALUES(?,?,?,?,?,?,?)
          ON CONFLICT(session_key,item_id) DO UPDATE SET turn_id=excluded.turn_id,seq=excluded.seq,ts=excluded.ts,epoch=excluded.epoch,body=excluded.body`,
        key, item.id, item.turnId, item.seq ?? 0, item.ts, epoch, this.store.encrypt(JSON.stringify(item)));
      }
      if (items.some(item => item.turnInfo)) {
        this.store.run(`DELETE FROM cli_agent_conversation WHERE session_key=? AND turn_id IN (
          SELECT turn_id FROM cli_agent_conversation WHERE session_key=? GROUP BY turn_id
          ORDER BY max(seq) DESC,max(ts) DESC,max(rowid) DESC LIMIT -1 OFFSET ?)`, key, key, RETAIN_TURNS);
      }
    });
  }

  hasEnd(key: string, endedAt: number): boolean {
    const row = this.store.get(`SELECT body FROM cli_agent_conversation WHERE session_key=? AND turn_id=(
      SELECT turn_id FROM cli_agent_conversation WHERE session_key=? ORDER BY seq DESC,ts DESC,rowid DESC LIMIT 1
    ) ORDER BY seq,ts,rowid LIMIT 1`, key, key);
    if (!row) return false;
    const head = JSON.parse(this.store.decrypt(String(row.body))) as CliItem;
    return (head.turnInfo?.endedAt ?? 0) >= endedAt;
  }

  /** Walk the small index first; do not decrypt older pages to find a cursor. */
  page(key: string, epoch: number, before?: string): ReadPage | undefined {
    const ids = this.store.all(`SELECT turn_id FROM cli_agent_conversation WHERE session_key=? AND epoch=?
      GROUP BY turn_id ORDER BY max(seq) DESC,max(ts) DESC,max(rowid) DESC`, key, epoch).map(row => String(row.turn_id));
    if (!ids.length) return;
    const cursor = before ? ids.indexOf(before) : -1;
    if (before && cursor < 0) return;
    const start = cursor + 1;
    const turns: ProjectedTurn[] = [];
    for (const turnId of ids.slice(start, start + CONVERSATION_TURNS).reverse()) {
      const rows = this.store.all("SELECT body FROM cli_agent_conversation WHERE session_key=? AND turn_id=? AND epoch=? ORDER BY seq,ts,rowid", key, turnId, epoch);
      const items = rows.map(row => JSON.parse(this.store.decrypt(String(row.body))) as CliItem);
      turns.push({ turnId, items, details: [] });
    }
    const page = conversationPage(turns, { view: "conversation" });
    return { ...page, view: "conversation", more: page.more || start + turns.length < ids.length, epoch };
  }
}
