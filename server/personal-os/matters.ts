import { stripLeadingMemoryContext, type CliItem } from '../../shared/cli-agents.ts';
import { type TurnDigest } from '../../shared/cli-timeline.ts';
import { looksSecret } from '../../shared/secrets.ts';
import type { AssistantMemory } from './assistant-memory.ts';
import { promptSpeaker } from './cli-agents/sender-label.ts';
import type { CliAgentHub } from './cli-agents/hub.ts';
import { embedRequests } from './embeddings.ts';
import { isPermissionMemory } from './memory-scope.ts';
import {
  FIND_HINT,
  REFERENCE,
  RELEASE_NOTE,
  denseRanks,
  embedQueryVectors,
  findMemories,
  matterBot,
  matterCandidate,
  matterEmbedCandidates,
  matterPages,
  matterPieces,
  openForAgent,
  openMessageForAgent,
  recordMemoryLookup,
  scoreCandidates,
  withDeadline,
  type FindCandidate,
  type MatterPage,
  type MatterScope,
  type MatterTurn,
  type MemoryFindOptions,
  type SavedMatter,
} from './memory-find.ts';
import { Retrieval } from './retrieval.ts';
import { embedPendingChunkLines, pendingChunkLineEmbeddings } from './document-chunks.ts';
import { documentVisibleSql, packVector } from './retrieval-index.ts';
import { hash, now, type CoreStore, type Row } from './store.ts';
import { createMatterBook, matterBook } from './matter-projects.ts';
import { normalizeProjectKey } from './unified-memory.ts';
import { slugify, WikiKnowledgeService } from './wiki-kb.ts';

export { FIND_HINT, REFERENCE, RELEASE_NOTE, matterBot, matterPages };
export type { MatterPage, MatterScope, MatterTurn, SavedMatter };
export const unsafeMatter = (s: string) => looksSecret(s) || isPermissionMemory(s);

export function writeMatter(kb: WikiKnowledgeService, key: string, book: string, page: MatterPage, old?: SavedMatter, edits: SavedMatter['edits'] = {}, actor: 'nexagent-matters' | 'owner' = 'nexagent-matters') {
  const { store } = kb;
  const { slug, title, aliases, conclusion, open, ongoing, concludedAt, body, turns, absorbed } = page;
  if (!slug || slug === 'index' || slug !== slugify(slug) || !title.trim() || !conclusion.trim() || !body.trim() ||
    title.length > 40 || conclusion.length > 120 || body.length > 3000 || aliases.length > 8 ||
    !Number.isSafeInteger(concludedAt) || concludedAt < 0 || concludedAt > 8.63e15 ||
    [slug, title, conclusion, open, ...aliases].some(s => /[\r\n]/.test(s) || unsafeMatter(s)) ||
    body.split('\n').some(unsafeMatter) || looksSecret(JSON.stringify([turns, absorbed]))) throw new Error('事项内容无效或含敏感信息');
  // What the owner deleted is not written again, except by the owner.
  if (store.get('SELECT 1 FROM memory_documents WHERE book_id=? AND page_slug=? AND id<>?', book, slug, old?.id ?? '') || (actor !== 'owner' &&
    store.get(`SELECT 1 FROM memory_documents d WHERE status!='active' AND title=? AND (book_id=? OR EXISTS (SELECT 1 FROM matter_pages p WHERE p.document_id=d.id AND p.project_key=''))`, title, book))) {
    throw new Error('事项已存在或被删除');
  }
  const input = { book, targetKind: 'book' as const, requiredScope: 'workspace' as const, title, summary: conclusion, content: body, actor };
  const { page: doc } = old
    ? kb.updatePageSync({ ...input, page: old.id, expectedVersion: old.version, preserveWhitespace: true })
    : kb.createPageSync({ ...input, slug, accessLevel: 'L3' });
  store.run(`INSERT INTO matter_pages(document_id,project_key,aliases_json,open,ongoing,concluded_at,turns_json,absorbed_json,auto_version,edits_json,updated_at)
    VALUES(?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(document_id) DO UPDATE SET aliases_json=excluded.aliases_json,open=excluded.open,
    ongoing=excluded.ongoing,concluded_at=excluded.concluded_at,turns_json=excluded.turns_json,absorbed_json=excluded.absorbed_json,
    auto_version=excluded.auto_version,edits_json=excluded.edits_json,updated_at=excluded.updated_at`,
    doc.id, key, JSON.stringify(aliases), open, Number(ongoing), concludedAt, JSON.stringify(turns), JSON.stringify(absorbed), doc.version, JSON.stringify(edits), now());
  return doc.id;
}

export function importMatters(store: CoreStore, input: { projectKey: string; pages: unknown; coveredUntil: number }) {
  const key = normalizeProjectKey(input.projectKey, { fromPath: true });
  const { pages, coveredUntil } = input;
  if (!key || looksSecret(input.projectKey) || !Array.isArray(pages) || !Number.isSafeInteger(coveredUntil) || coveredUntil < 0) {
    throw new Error('导入参数无效');
  }
  return store.transaction(() => {
    const kb = new WikiKnowledgeService(store);
    const book = matterBook(store, key) ?? createMatterBook(kb, key, input.projectKey);
    const documents = pages.map(page => {
      if (!page || typeof page.slug !== 'string' || !page.slug.trim() || ['title', 'conclusion', 'open', 'body'].some(k => typeof page[k] !== 'string') ||
          typeof page.ongoing !== 'boolean' || ![page.aliases, page.absorbed].every(a => Array.isArray(a) && a.every(v => typeof v === 'string')) ||
          !Array.isArray(page.turns) || looksSecret(JSON.stringify(page))) throw new Error('导入事项格式无效或含敏感信息');
      const turns = page.turns.map((t: string | { ref?: string; sessionKey?: string; turnId?: string; at?: number; endedAt?: number }) => {
        const ref = typeof t === 'string' ? t : t.ref ?? (t.sessionKey && t.turnId ? `cli:${t.sessionKey}:${t.turnId}` : '');
        const at = typeof t === 'string' ? page.concludedAt : t.at ?? t.endedAt ?? page.concludedAt;
        if (typeof ref !== 'string' || !ref || /[\r\n]/.test(ref) || !Number.isSafeInteger(at) || at < 0 || at > 8.63e15) throw new Error('来源轮次无效');
        return { ref: ref.startsWith('cli:') ? ref : 'cli:' + ref, at };
      });
      return writeMatter(kb, key, String(book.id), { ...page, slug: slugify(page.slug), turns });
    });
    store.run(`INSERT INTO matter_state(project_key,covered_until,covered_turn) VALUES(?,?,?)
      ON CONFLICT(project_key) DO UPDATE SET covered_until=excluded.covered_until,covered_turn=excluded.covered_turn,
      next_at=0,failures=0,retry_until=0,retry_turn='',last_error=NULL`, key, coveredUntil, '\u{10ffff}');
    return { projectKey: key, book: book.slug, imported: documents.length, documents, coveredUntil };
  });
}

export type MatterHub = Pick<CliAgentHub, 'items' | 'recentItems'>;
export const visibleTurn = `s.hidden=0 AND t.ended_at IS NOT NULL
  AND NOT EXISTS (SELECT 1 FROM group_cli_scope g WHERE g.session_key=t.session_key)
  AND NOT EXISTS (SELECT 1 FROM cli_team_workers w WHERE w.session_key=t.session_key)`;

function exchange(items: CliItem[], turnId: string, detail = false) {
  let matches = items.filter(i => i.turnId === turnId || i.turnId === turnId + ':started' || (detail && !i.turnId));
  if (!matches.length && !detail) {
    // Raw caches on older devices have no turnId. Never use another turn's answer.
    const start = items.findIndex(i => i.id === turnId || i.id === turnId + ':started');
    if (start >= 0) {
      const marked = items[start].kind === 'turn';
      let end = start + 1;
      while (end < items.length) {
        const next = items[end];
        if (next.kind === 'turn' || (!marked && next.kind === 'user' && !next.queued)) break;
        end++;
      }
      matches = items.slice(start, end);
    }
  }
  const prompts = matches.flatMap(i => i.kind === 'user' && !i.queued ? [stripLeadingMemoryContext(i.text)] : []);
  // Steering can mix real user messages and automated dispatches in one native turn.
  const human = prompts.filter(p => promptSpeaker(p) === 'user');
  const answers = matches.flatMap(i => i.kind === 'assistant' && (!i.replyPhase || i.replyPhase === 'final') ? [i] : []);
  const reply = answers.findLast(i => i.replyPhase === 'final') ?? (prompts.length ? answers.at(-1) : undefined);
  return { prompt: (human.length ? human : prompts).join('\n'), reply: reply?.text };
}

export async function readMatterTurn(store: CoreStore, hub: MatterHub | undefined, row: Row, failures = new Map<string, number>()) {
  const key = String(row.session_key), turnId = String(row.turn_id), device = String(row.device_id ?? key.split(':')[0]);
  let digest: Partial<TurnDigest> = {};
  try { digest = JSON.parse(store.decrypt(String(row.digest_json))) ?? {}; } catch { /* try the transcript */ }
  if (digest.prompt && looksSecret(digest.prompt)) return;
  let prompt = '', reply: string | undefined;
  if (hub && (failures.get(device) ?? 0) < 2) {
    try {
      const detailId = row.engine === 'codex' ? turnId + ':started' : turnId;
      const detail = await withDeadline(hub.items(store.owner, key, undefined, { view: 'detail', turnId: detailId }), 2500);
      ({ prompt, reply } = exchange(detail.items, turnId, true));
      if (!prompt || !reply) {
        // Newer devices keep the actual user and final messages in the conversation projection only.
        const next = store.get('SELECT turn_id FROM cli_agent_turns WHERE session_key=? AND started_at>? ORDER BY started_at LIMIT 1', key, row.started_at);
        const before = next ? String(next.turn_id) + (row.engine === 'codex' ? ':started' : '') : undefined;
        const live = await withDeadline(hub.items(store.owner, key, before, { view: 'conversation' }), 2500);
        const pair = exchange(live.items, turnId);
        prompt ||= pair.prompt;
        reply ||= pair.reply;
      }
      if (prompt && reply) failures.delete(device);
      else failures.set(device, (failures.get(device) ?? 0) + 1);
    } catch { failures.set(device, (failures.get(device) ?? 0) + 1); }
  }
  if (!prompt || !reply) {
    try {
      const cached = store.all(`SELECT body FROM cli_agent_conversation WHERE session_key=? AND turn_id IN (?,?) ORDER BY seq,ts,rowid`, key, turnId, turnId + ':started');
      const pair = exchange(cached.length ? cached.map(r => JSON.parse(store.decrypt(String(r.body)))) : hub?.recentItems(key, 300).reverse() ?? [], turnId);
      prompt ||= pair.prompt;
      reply ||= pair.reply;
    } catch { /* digest is the final fallback */ }
  }
  const digestOnly = !prompt;
  prompt ||= typeof digest.prompt === 'string' ? digest.prompt : '';
  reply ||= typeof digest.reply === 'string' ? digest.reply : '';
  if ((!prompt.trim() && !reply.trim()) || looksSecret(prompt) || looksSecret(key) || looksSecret(turnId)) return;
  const speaker = promptSpeaker(prompt, digestOnly);
  return { ref: 'cli:' + key + ':' + turnId, at: Number(row.ended_at), speaker, digestOnly, prompt: prompt.slice(0, 3000), reply: looksSecret(reply) ? '' : reply.slice(0, 3000) };
}

/** Gives every page, and what is searched along with them, the vectors it still lacks. */
export async function embedMatterPages(retrieval: Retrieval, current: () => boolean, signal?: AbortSignal) {
  const { store, config } = retrieval, cfg = config.embedding();
  if (!cfg || !current()) return;
  const fingerprint = config.embeddingFingerprint(cfg);
  const docs = matterEmbedCandidates(store);
  const saved = new Map(store.all('SELECT document_id,piece,dims,content_hash FROM matter_vectors WHERE model=?', cfg.model)
    .filter(r => !cfg.dimensions || r.dims === cfg.dimensions).map(r => [r.document_id + ':' + r.piece, r.content_hash]));
  const pending = docs.flatMap(doc => matterPieces(doc).flatMap((input, piece) => {
    const digest = hash(input);
    if (unsafeMatter(input) || saved.get(doc.id + ':' + piece) === digest) return [];
    return [{ input, piece, digest, doc }];
  }));
  const valid = () => !signal?.aborted && current() && config.embeddingFingerprint() === fingerprint;
  const live = (doc: FindCandidate) => doc.kind === 'note'
    ? store.get("SELECT 1 FROM workspace_memories WHERE id=? AND version=? AND status='active' AND sensitivity='normal'", doc.id, doc.version)
    : store.get(`SELECT 1 FROM memory_documents d WHERE d.id=? AND d.version=? AND d.status='active' AND ${documentVisibleSql('d')}`, doc.id, doc.version);
  const bot = matterBot(store);
  for (const request of embedRequests(pending)) {
    if (!valid()) return;
    const batch = request.filter(item => live(item.doc));
    if (!batch.length) continue;
    const { vectors } = await embedQueryVectors(retrieval, cfg, batch.map(p => p.input), { botId: bot ? String(bot) : undefined, signal });
    store.transaction(() => {
      if (!valid()) return;
      batch.forEach(({ doc, piece, digest }, i) => {
        if (!live(doc)) return;
        const vector = vectors[i];
        store.run('INSERT OR REPLACE INTO matter_vectors(document_id,piece,model,dims,vector,content_hash) VALUES(?,?,?,?,?,?)',
          doc.id, piece, cfg.model, vector.length, packVector(vector), digest);
      });
    });
  }
  if (valid()) {
    const chunkPending = pendingChunkLineEmbeddings(store, cfg.model, cfg.dimensions, 512);
    if (chunkPending.length) {
      await embedPendingChunkLines(retrieval, cfg, chunkPending, {
        botId: bot ? String(bot) : undefined,
        signal,
        expectedFingerprint: fingerprint,
        shouldContinue: current,
      });
    }
  }
}

/** The pages turns may be about: of their project, or of all when it is not known. */
export async function relatedMatters(retrieval: Retrieval, key: string | null, turns: { prompt: string; reply: string }[], signal?: AbortSignal) {
  const { store, config } = retrieval;
  const read = () => matterPages(store, key === null ? undefined : key);
  if (!read().length) return { pages: [], related: [] };
  const queries = turns.map(t => [t.prompt.slice(0, 600), t.reply.slice(0, 300)].filter(Boolean).join('\n'));
  const limit = 30_000, timeout = AbortSignal.timeout(limit);
  let dense: { model: string; vectors: Float32Array[] } | undefined;
  try {
    const cfg = config.embedding();
    if (cfg && queries.length && !queries.some(looksSecret)) {
      const bot = matterBot(store);
      const { vectors } = await withDeadline(
        embedQueryVectors(retrieval, cfg, queries, {
          botId: bot ? String(bot) : undefined,
          signal: signal ? AbortSignal.any([timeout, signal]) : timeout,
        }),
        limit,
      );
      dense = { model: cfg.model, vectors };
    }
  } catch { /* degrade to BM25 */ }
  // Resolve visibility and versions after the network wait.
  const pages = read();
  const docs = pages.map(page => matterCandidate(page));
  const scores = dense ? denseRanks(store, docs, dense.model, dense.vectors) : [];
  const rankings = queries.map((query, i) => scoreCandidates(store, docs, key, query, scores[i]));
  // All first choices precede all second choices. The first occurrence is a page's best rank.
  const ids = new Set<string>();
  for (let rank = 0; rank < 3; rank++) {
    for (const hits of rankings) {
      const hit = hits[rank];
      if (hit) ids.add(hit.doc.id);
    }
  }
  const byId = new Map(pages.map(page => [page.id, page]));
  return { pages, related: [...ids].slice(0, 12).map(id => byId.get(id)!) };
}

export class Matters {
  constructor(
    readonly store: CoreStore,
    readonly sessionKey: string,
    private hub?: MatterHub,
    private retrieval = new Retrieval(store),
    private personal?: AssistantMemory,
  ) {}

  record(key: string | null, kind: 'find' | 'open' | 'source', query: string, results: string[], at: number) {
    recordMemoryLookup(this.store, this.sessionKey, key, kind, query, results, at);
  }

  async find(query: string, scope: MatterScope, limit = 5, options: Omit<MemoryFindOptions, 'limit'> = {}) {
    const result = await findMemories(
      { store: this.store, retrieval: this.retrieval, personal: this.personal },
      { kind: 'agent', scope, sessionKey: this.sessionKey },
      query,
      { ...options, limit },
    );
    return {
      ok: true,
      text: result.agentText,
      data: { hits: result.agentHits, vector: result.vector, reranked: result.reranked, degraded: result.degraded, projectKey: scope.key },
    };
  }

  /** The project's own pages first: an address can exist in several. */
  private pages({ key, others }: MatterScope) {
    const own = matterPages(this.store, key ?? '');
    return others ? [...own, ...matterPages(this.store).filter(page => page.projectKey !== key)] : own;
  }

  open(ref: string, scope: MatterScope) {
    return openForAgent({ store: this.store, personal: this.personal }, { scope, sessionKey: this.sessionKey }, ref);
  }

  source(ref: `cli:${string}`, scope: MatterScope): Promise<{
    ok: true;
    text: string;
    data: { item: NonNullable<Awaited<ReturnType<typeof readMatterTurn>>>; projectKey: string };
  }>;
  source(ref: `message:${string}`, scope: MatterScope): Promise<ReturnType<typeof openMessageForAgent>>;
  source(ref: string, scope: MatterScope): Promise<
    | { ok: true; text: string; data: { item: NonNullable<Awaited<ReturnType<typeof readMatterTurn>>>; projectKey: string } }
    | ReturnType<typeof openMessageForAgent>
  >;
  async source(ref: string, scope: MatterScope) {
    if (ref.trim().startsWith('message:')) {
      return openMessageForAgent({ store: this.store, personal: this.personal }, { scope, sessionKey: this.sessionKey }, ref);
    }
    const at = now();
    const cited = () => this.pages(scope).filter(page => page.turns.some(t => t.ref === ref));
    const visible = () => this.store.get(`SELECT t.*,s.device_id,s.engine FROM cli_agent_turns t
      JOIN cli_agent_sessions s ON s.key=t.session_key WHERE ${visibleTurn} AND 'cli:'||t.session_key||':'||t.turn_id=?`, ref);
    const row = cited().length ? visible() : undefined;
    const turn = row ? await readMatterTurn(this.store, this.hub, row) : undefined;
    // The device may have taken seconds: the page and the session must still be there.
    const live = turn && visible() ? cited() : [];
    this.record(scope.key, 'source', ref, live.map(p => p.id), at);
    if (!turn || !live.length) {
      const exists = this.store.get("SELECT 1 AS ok FROM cli_agent_turns WHERE 'cli:'||session_key||':'||turn_id=?", ref);
      throw new Error(exists ? '这条来源轮次不能在这里看' : '没有这条来源轮次');
    }
    const sender = { user: '用户', bot: 'Bot', team: '协作', system: '系统' }[turn.speaker];
    return { ok: true, text: [REFERENCE, sender + '：' + turn.prompt, '回复：' + turn.reply].join('\n'), data: { item: turn, projectKey: live[0].projectKey } };
  }
}
