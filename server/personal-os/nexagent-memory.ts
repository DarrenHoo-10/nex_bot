import { MatterBuilder, matterProjects } from './matter-builder.ts';
import { matterBook, projectResolver } from './matter-projects.ts';
import { REFERENCE, type MatterHub } from './matters.ts';
import { DAY_MS } from '../../shared/cli-timeline.ts';
import { looksSecret } from '../../shared/secrets.ts';
import { assistantCompletion } from './assistant-model.ts';
import { now, type CoreStore } from './store.ts';
import type { MemoryModule } from './memory.ts';
import { reconcileNexAgentSummaryDocs } from './unified-memory.ts';

export const NEXAGENT_INTERVAL_MS = 10 * 60_000;

/** What NexAgent coding sessions leave behind: one page per matter in a book per project (matter-builder.ts), and the entry a new session starts with. */
export class NexAgentMemory {
  private checkedAt = 0;
  constructor(
    readonly store: CoreStore,
    readonly memory: MemoryModule,
    private complete: ConstructorParameters<typeof MatterBuilder>[1] = assistantCompletion,
    private hub?: MatterHub,
  ) {}

  private readMemorySettings(): { enabled: boolean; version: number } {
    const row = this.store.get('SELECT enabled, version FROM workspace_memory_settings WHERE id=1');
    return { enabled: Boolean(row?.enabled), version: Number(row?.version ?? 0) };
  }

  /** Reads new turns into the matter pages at most every ten minutes, and gives memories without a vector theirs; returns how many pages changed. */
  async tick(signal?: AbortSignal, at = now()): Promise<number> {
    const { enabled, version } = this.readMemorySettings();
    if (signal?.aborted || !enabled) return 0;
    const current = () => {
      const settings = this.readMemorySettings();
      return !signal?.aborted && !this.memory.personal.closing && settings.enabled && settings.version === version;
    };
    const { personal } = this.memory;
    let changed = 0;
    if (at - this.checkedAt >= NEXAGENT_INTERVAL_MS && !personal.busy('matters')) {
      this.checkedAt = at;
      // The decision documents of the former extraction stay readable: lines whose memory was superseded or deleted leave them.
      try { reconcileNexAgentSummaryDocs(this.store); } catch { /* retried on the next tick */ }
      const build = () => new MatterBuilder(this.memory, this.complete, this.hub).run(matterProjects(this.store), at, current, signal);
      // An external bot takes minutes; new memories must not wait that long for their vectors.
      if (personal.organizer?.ready()) personal.lane('matters', build);
      else changed = await build();
    }
    if (current()) await this.memory.unified.embedPending(32, signal, current).catch(() => {});
    return changed;
  }

  async autoContext(cwd: unknown, initialPrompt?: string, mode: 'index' | 'recall' | 'none' = 'index', signal?: AbortSignal): Promise<string> {
    if (mode === 'none' || signal?.aborted || !this.readMemorySettings().enabled || (initialPrompt && looksSecret(initialPrompt))) return '';
    const key = projectResolver(this.store)(cwd);
    const rules = this.store.all(`SELECT title FROM workspace_memories WHERE workspace_id=? AND owner_user_id=?
      AND kind='rule' AND status='active' AND sensitivity!='restricted' AND (scope='workspace' OR (scope='project' AND project_key=?))
      ORDER BY updated_at DESC,id LIMIT 12`, this.store.workspace, this.store.owner, key);
    const book = key && matterBook(this.store, key);
    const active = book ? this.store.all(`SELECT d.title,p.open FROM matter_pages p JOIN memory_documents d ON d.id=p.document_id
      WHERE d.book_id=? AND d.scope='workspace' AND d.status='active' AND p.project_key=? AND p.ongoing=1 AND p.concluded_at>=?
      ORDER BY p.concluded_at DESC,d.id LIMIT 5`, book.id, key, now() - 21 * DAY_MS) : [];
    const line = (s: unknown) => String(s).replace(/\s+/g, ' ').trim();
    const lines = [REFERENCE];
    if (rules.length) lines.push('## 用户定的长期规则', ...rules.map(r => '- ' + line(r.title)));
    if (active.length) lines.push('## 进行中', ...active.map(r => '- ' + line(r.title) + (r.open ? '：' + line(r.open) : '')));
    lines.push('## 怎么查', '遇到以前可能讨论过、排查过或定过的事，先运行 nex memory recall "<用自己的话描述>"，再用 nex memory show <标识> 看正文。');
    return lines.join('\n');
  }
}
