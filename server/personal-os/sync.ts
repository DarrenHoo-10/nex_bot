import { randomUUID } from "node:crypto";
import { pruneCoreCalls } from "./call-retention.ts";
import type { CoreStore } from "./store.ts";

export class ClientSync {
  readonly bootId = randomUUID();
  revision = 0;
  private retention?: { epoch: number; since: number; tasks: string[] };
  constructor(readonly store: CoreStore) {}
  pruneCalls(at = Date.now()) {
    const batch = pruneCoreCalls(this.store, at);
    if (!batch) return false;
    // Only contiguous retention transactions can vouch for earlier epochs. The task list covers the last batch only.
    const previous = batch.epoch - 1;
    this.retention = { ...batch, since: this.retention?.epoch === previous ? this.retention.since : previous };
    return true;
  }
  snapshot() {
    const privacyEpoch = Number(this.store.get("SELECT privacy_epoch FROM sync_state WHERE id=1")!.privacy_epoch);
    const batch = this.retention;
    return {
      cursor: Number(this.store.get("SELECT COALESCE(MAX(seq),0) seq FROM sync_events")!.seq), privacyEpoch,
      coreId: String(this.store.get("SELECT core_id FROM workspaces WHERE id=?", this.store.workspace)!.core_id),
      bootId: this.bootId, revision: this.revision, at: Date.now(),
      ...(batch?.epoch === privacyEpoch ? { callRetention: { since: batch.since, tasks: batch.tasks } } : {}),
    };
  }
  event(after: number) {
    const state = this.snapshot(), min = Number(this.store.get("SELECT COALESCE(MIN(seq),0) seq FROM sync_events")!.seq);
    return { ...state, reset: !Number.isSafeInteger(after) || after < min - 1 || after > state.cursor };
  }
  prune() { const { cursor } = this.snapshot(); if (cursor > 10_000) this.store.run("DELETE FROM sync_events WHERE seq<?", cursor - 10_000); }
}
