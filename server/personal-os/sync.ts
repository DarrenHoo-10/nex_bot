import { randomUUID } from "node:crypto";
import { pruneCoreCalls } from "./call-retention.ts";
import type { CoreStore } from "./store.ts";

// Clients that have been away longer simply reload what they show.
const REMOVED_AGE_MS = 10 * 60_000, REMOVED_LIMIT = 50;
// Temporary triggers see every removal on this connection, whichever module makes it. Only IDs are kept.
const removedSchema = `
  CREATE TEMP TABLE IF NOT EXISTS removed_messages (id TEXT PRIMARY KEY) WITHOUT ROWID;
  CREATE TEMP TRIGGER IF NOT EXISTS removed_agent_update AFTER UPDATE OF content,deleted_at ON main.agent_messages
    WHEN (OLD.deleted_at IS NULL AND NEW.deleted_at IS NOT NULL)
      OR (OLD.content IS NOT NEW.content AND NEW.content IN ('[已遗忘]','[已替换]'))
    BEGIN INSERT OR IGNORE INTO removed_messages VALUES(OLD.id); END;
  CREATE TEMP TRIGGER IF NOT EXISTS removed_agent_delete AFTER DELETE ON main.agent_messages
    BEGIN INSERT OR IGNORE INTO removed_messages VALUES(OLD.id); END;
  CREATE TEMP TRIGGER IF NOT EXISTS removed_group_update AFTER UPDATE OF deleted_at ON main.group_messages
    WHEN OLD.deleted_at IS NULL AND NEW.deleted_at IS NOT NULL
    BEGIN INSERT OR IGNORE INTO removed_messages VALUES(OLD.id); END;
  CREATE TEMP TRIGGER IF NOT EXISTS removed_group_delete AFTER DELETE ON main.group_messages
    BEGIN INSERT OR IGNORE INTO removed_messages VALUES(OLD.id); END;
`;

export class ClientSync {
  readonly bootId = randomUUID();
  revision = 0;
  private retention?: { epoch: number; since: number; tasks: string[] };
  private removed: { epoch: number; ids: string[]; at: number }[] = [];
  constructor(readonly store: CoreStore, readonly publicCoreId?: string) { store.db.exec(removedSchema); }
  pruneCalls(at = Date.now()) {
    const batch = pruneCoreCalls(this.store, at);
    if (!batch) return false;
    // Only contiguous retention transactions can vouch for earlier epochs. The task list covers the last batch only.
    const previous = batch.epoch - 1;
    this.retention = { ...batch, since: this.retention?.epoch === previous ? this.retention.since : previous };
    return true;
  }
  /** Messages withdrawn lately, each under the first epoch announced after it went, so clients can hide them at once. */
  private recentRemovals(epoch: number) {
    const at = Date.now(), ids = this.store.all("SELECT id FROM removed_messages").map(row => String(row.id));
    if (ids.length) {
      this.store.run("DELETE FROM removed_messages");
      this.removed.push({ epoch, ids: ids.slice(0, REMOVED_LIMIT), at });
    }
    this.removed = this.removed.filter(entry => entry.at > at - REMOVED_AGE_MS);
    while (this.removed.reduce((sum, entry) => sum + entry.ids.length, 0) > REMOVED_LIMIT) this.removed.shift();
    return this.removed.map(entry => ({ epoch: entry.epoch, ids: entry.ids }));
  }
  snapshot() {
    const privacyEpoch = Number(this.store.get("SELECT privacy_epoch FROM sync_state WHERE id=1")!.privacy_epoch);
    const batch = this.retention, removed = this.recentRemovals(privacyEpoch);
    const workspaceCoreId = String(this.store.get("SELECT core_id FROM workspaces WHERE id=?", this.store.workspace)!.core_id);
    const coreId = this.publicCoreId ?? workspaceCoreId;
    return {
      cursor: Number(this.store.get("SELECT COALESCE(MAX(seq),0) seq FROM sync_events")!.seq), privacyEpoch,
      coreId,
      ...(workspaceCoreId !== coreId ? { workspaceCoreId } : {}),
      bootId: this.bootId, revision: this.revision, at: Date.now(),
      ...(batch?.epoch === privacyEpoch ? { callRetention: { since: batch.since, tasks: batch.tasks } } : {}),
      ...(removed.length ? { removed } : {}),
    };
  }
  event(after: number) {
    const state = this.snapshot(), min = Number(this.store.get("SELECT COALESCE(MIN(seq),0) seq FROM sync_events")!.seq);
    return { ...state, reset: !Number.isSafeInteger(after) || after < min - 1 || after > state.cursor };
  }
  prune() { const { cursor } = this.snapshot(); if (cursor > 10_000) this.store.run("DELETE FROM sync_events WHERE seq<?", cursor - 10_000); }
}
