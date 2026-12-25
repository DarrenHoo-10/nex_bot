import { CoreStore, hash, id, now, type Row } from './store.ts';
import { clipTokens, tokens } from './token-estimate.ts';
import { RetrievalConfig, type EmbeddingSettings } from './retrieval-config.ts';
import { embedRequests, embedTexts } from './embeddings.ts';
import { rerankDocuments } from './rerank.ts';
import { createPublicFetch } from './net-guard.ts';
import { POOL_KINDS, describe, embeddingHash, lexicalHits, pendingEmbeddings, sourceRow, storeVector, type Hit, type PendingEmbedding, type PoolKind } from './retrieval-index.ts';
import { vectorCache } from './vector-cache.ts';
import { publicItem, publicSource, taskAudience, taskGroup, type Audience, type ChatGroup } from './memory-scope.ts';
import { publicMemoryAllowed, publicRestrictedBlocked } from './topic-access.ts';

// Hybrid retrieval over one pool: assistant memories, episode archives and memory documents.
//   BM25 (FTS5 trigram, top 50)  +  vectors (cosine, top 50)  ->  RRF (k=60, top 20)  ->  rerank (>= 0.3)
// Embedding and rerank are optional and independent; every provider failure degrades to what remains and never
// reaches the caller. See docs/plans/memory-recall.md section 4.7.

export const RRF_K = 60;
export const VECTOR_TOP = 50;
export const FUSED_TOP = 20;
/** Reranker score below which a candidate is dropped. */
export const RERANK_THRESHOLD = 0.3;
export const RERANK_DOC_TOKENS = 512;
/** Whole retrieval, embedding and rerank included. */
export const RETRIEVAL_TIMEOUT_MS = 4000;
/**
 * Without a reranker a candidate found only by vectors needs this cosine similarity to be kept: ranks alone cannot
 * tell "closest of an unrelated pool" from "relevant". (Qwen3-Embedding: paraphrases ~0.7, unrelated text ~0.45.)
 */
export const VECTOR_ONLY_MIN_SIMILARITY = 0.6;
const QUERY_CHARS = 2000;
/** Query embeddings and rerank scores are remembered briefly: both are pure functions of their inputs. */
const CACHE_ENTRIES = 64, CACHE_MS = 5 * 60_000;
/** Vectors of texts outside the pool (`similarities`), kept until pushed out. */
const TEXT_VECTORS = 1000;

export type CandidateKind = PoolKind | 'message' | 'entry';
export interface Candidate {
  kind: CandidateKind;
  /** The id of the record within its kind. */
  refId: string;
  /** The reference a model can expand: `memory:<id>`, `episode:<id>`, `message:<id>` or `entry:<id>`. */
  ref: string;
  title: string; text: string; tokens: number;
  /** The reranker's score when `reranked`, else the rank-fusion score. */
  score: number;
  /** Which stages found it: bm25, vector, rerank, or exact for a direct lookup. */
  sources: string[];
  updatedAt: number;
  /** The source row (documents with their content), for callers that format it themselves. */
  row: Row;
}
export interface RetrievalResult {
  candidates: Candidate[];
  /** A reranker scored the candidates; otherwise the order is rank fusion only. */
  reranked: boolean;
  /** Vectors took part. */
  vector: boolean;
  /** Stages ('embedding', 'rerank') that were configured but failed or timed out. */
  degraded: string[];
  /** The containers (topic ids) the query was routed to; absent when it was routed nowhere. */
  routed?: string[];
  /** The user topics the query is about that the assistant may not read, with a steward to ask. */
  blocked?: string[];
}
/** Where a query goes (topic-tree.ts): the containers it names and the items (`kind:refId`) that earn the routing bonus. */
export interface Routing { topics: string[]; boost: ReadonlySet<string>; /** Top-level user topics the query names that the assistant may not read (section 6). */ blocked?: string[] }
export interface RetrieveOptions {
  kinds?: readonly PoolKind[];
  taskId?: string;
  signal?: AbortSignal;
  timeoutMs?: number;
  /** At most this many candidates (default 20). */
  limit?: number;
  /** Who will see the result; by default the audience of `taskId` (memory-scope.ts). A public task only gets what was said in public, and the documents opened to its group. */
  audience?: Audience;
}

export { clipTokens };

export class Retrieval {
  readonly config: RetrievalConfig;
  /** Resolves `entry:<id>` (a run record of the conversation projection); wired by the app, which owns that store. A public audience only resolves entries of public conversations. */
  resolveEntry?: (botId: string, entryId: string, audience: Audience) => { id: string; content: string } | undefined;
  /** Routes a query to assistant topic containers (wired by AssistantMemory); `vector` is the query's embedding when there is one. */
  router?: (botId: string, query: string, vector?: Float32Array) => Routing | undefined;
  /** The row a container is shown as when opened by reference: its overview and its children (wired by AssistantMemory). */
  expand?: (botId: string, row: Row) => Row | undefined;
  private readonly queries = new Map<string, { at: number; vector: Float32Array }>();
  private readonly textVectors = new Map<string, Float32Array>();
  private readonly reranks = new Map<string, { at: number; scores: Array<number | undefined> }>();
  /**
   * `valid` decides whether a memory may be recalled at all (it rests on verifiable sources and is a kind that is
   * recalled). `covered` says a fact is already represented by a topic: ranked retrieval skips such a fact, while
   * naming it with `memory:<id>` still opens it. Both are asked with the audience: in a public task a fact is covered only by a
   * topic that task may see.
   */
  constructor(readonly store: CoreStore, readonly valid: (botId: string, row: Row) => boolean = () => true, readonly covered: (botId: string, row: Row, audience: Audience) => boolean = () => false) { this.config = new RetrievalConfig(store); }

  private candidate(kind: PoolKind, row: Row, score: number, sources: string[]): Candidate {
    const item = describe(kind, row);
    return { kind, refId: String(row.id), ref: item.ref, title: item.title, text: item.text, tokens: tokens(item.text), score, sources, updatedAt: item.updatedAt, row };
  }
  private accept(botId: string, audience: Audience, group?: ChatGroup) {
    const publicBlocked = audience === 'public' ? publicRestrictedBlocked(this.store, botId) : undefined;
    return (kind: PoolKind, row: Row) =>
      (kind !== 'memory' || (this.valid(botId, row) && !this.covered(botId, row, audience) && (!publicBlocked || publicMemoryAllowed(this.store, botId, row, publicBlocked)))) &&
      (audience === 'private' || publicItem(this.store, kind, row, group));
  }

  /** `entry:` / `message:` / `episode:` / `memory:` name one record: no ranking, no models. A public audience opens only what was said in public or what the owner opened to its group. */
  private exact(botId: string, query: string, audience: Audience, group?: ChatGroup): Candidate[] | undefined {
    const match = /^(entry|message|episode|memory):(\S+)$/.exec(query);
    if (!match) return;
    const [, prefix, ident] = match, found: Candidate[] = [];
    const other = (kind: CandidateKind, row: Row, title: string, text: string, ref: string) => found.push({ kind, refId: ident, ref, title, text, tokens: tokens(text), score: 1, sources: ['exact'], updatedAt: Number(row.created_at ?? 0), row });
    if (prefix === 'message') {
      const row = this.store.get("SELECT id,role,content,created_at FROM visible_agent_messages WHERE bot_id=? AND id=? AND content<>'[已遗忘]'", botId, ident);
      if (row && (audience === 'private' || publicSource(this.store, ident))) other('message', row, String(row.role), String(row.content), `message:${ident}`);
    } else if (prefix === 'entry') {
      const entry = this.resolveEntry?.(botId, ident, audience);
      if (entry) other('entry', {}, 'entry', entry.content, `entry:${ident}`);
    } else if (prefix === 'episode') {
      const row = sourceRow(this.store, 'episode', botId, ident);
      if (row && (audience === 'private' || publicItem(this.store, 'episode', row))) found.push(this.candidate('episode', row, 1, ['exact']));
    } else {
      const memory = sourceRow(this.store, 'memory', botId, ident);
      if (memory && this.valid(botId, memory) && (audience === 'private' || (publicItem(this.store, 'memory', memory) && publicMemoryAllowed(this.store, botId, memory)))) {
        found.push(this.candidate('memory', this.expand?.(botId, memory) ?? memory, 1, ['exact']));
      }
      const document = sourceRow(this.store, 'document', botId, ident);
      if (document && (audience === 'private' || publicItem(this.store, 'document', document, group))) found.push(this.candidate('document', document, 1, ['exact']));
    }
    return found;
  }

  /** Runs a model call and records it in assistant_usage (purpose embed / rerank; budgeted separately from memory maintenance). */
  async recorded<T extends { tokens: number | null }>(args: { botId: string; taskId?: string; purpose: 'embed' | 'rerank'; model: string; reserved: number }, run: () => Promise<T>): Promise<T> {
    const usage = id();
    this.store.insert('assistant_usage', { id: usage, bot_id: args.botId, task_id: args.taskId ?? null, purpose: args.purpose, model: args.model || '(default)', status: 'running', reserved_tokens: args.reserved, created_at: now() });
    try {
      const result = await run();
      // A service that reports no usage is billed at the estimate, so the totals stay complete.
      this.store.run("UPDATE assistant_usage SET status='succeeded',input_tokens=?,output_tokens=0,finished_at=? WHERE id=?", result.tokens ?? args.reserved, now(), usage);
      return result;
    } catch (error) {
      try { this.store.run("UPDATE assistant_usage SET status='failed',input_tokens=0,output_tokens=0,finished_at=? WHERE id=?", now(), usage); } catch { /* the database may be closing */ }
      throw error;
    }
  }

  private async queryVector(botId: string, settings: EmbeddingSettings & { source?: 'custom' | 'default' }, query: string, signal: AbortSignal, taskId?: string) {
    const key = JSON.stringify([settings.baseUrl, settings.model, settings.dimensions ?? 0, query]), cached = this.queries.get(key);
    if (cached && now() - cached.at < CACHE_MS) return cached.vector;
    const fetcher = settings.source === 'custom' && this.config.restrictPrivateNetwork ? createPublicFetch({ allowHttp: false }) : fetch;
    const { vectors } = await this.recorded({ botId, taskId, purpose: 'embed', model: settings.model, reserved: tokens(query) }, () => embedTexts(settings, [query], signal, fetcher));
    this.queries.set(key, { at: now(), vector: vectors[0] });
    this.trim(this.queries);
    return vectors[0];
  }
  /**
   * How close a query is to texts that are not in the pool (the entries of one document), in their order. Undefined
   * without an embedding service, or when it fails or is too slow.
   */
  async similarities(botId: string, query: string, texts: string[], options: { taskId?: string; signal?: AbortSignal } = {}): Promise<number[] | undefined> {
    const embedding = this.config.embedding();
    if (!embedding || !texts.length) return;
    const signal = AbortSignal.any([AbortSignal.timeout(RETRIEVAL_TIMEOUT_MS), ...(options.signal ? [options.signal] : [])]);
    const key = (text: string) => hash(JSON.stringify([embedding.baseUrl, embedding.model, embedding.dimensions ?? 0, text]));
    const fetcher = embedding.source === 'custom' && this.config.restrictPrivateNetwork ? createPublicFetch({ allowHttp: false }) : fetch;
    try {
      const vectors = new Map(texts.map((text) => [text, this.textVectors.get(key(text))]));
      for (const batch of embedRequests([...vectors].flatMap(([input, vector]) => vector ? [] : [{ input }]))) {
        const input = batch.map((item) => item.input);
        const made = await this.recorded({ botId, taskId: options.taskId, purpose: 'embed', model: embedding.model, reserved: tokens(input) }, () => embedTexts(embedding, input, signal, fetcher));
        input.forEach((text, index) => { vectors.set(text, made.vectors[index]); this.textVectors.set(key(text), made.vectors[index]); });
      }
      this.trim(this.textVectors, TEXT_VECTORS);
      const wanted = await this.queryVector(botId, embedding, query, signal, options.taskId);
      return texts.map((text) => vectors.get(text)!.reduce((sum, value, index) => sum + value * wanted[index], 0));
    } catch { return; }
  }
  private trim(cache: Map<string, unknown>, size = CACHE_ENTRIES) { while (cache.size > size) cache.delete(cache.keys().next().value!); }

  /** Runs the configured reranker with short-lived caching and assistant_usage billing; returns null when disabled or aborted. */
  async scoreRerank(
    query: string,
    documents: string[],
    options: { botId?: string; taskId?: string; signal?: AbortSignal } = {},
  ): Promise<{ scores: Array<number | undefined> } | null> {
    const reranker = this.config.rerank();
    if (!reranker || !documents.length || options.signal?.aborted) return null;
    const clipped = query.slice(-QUERY_CHARS);
    // Scores are a pure function of the model, query and texts, so a repeat (e.g. the next model request of a task) needs no call.
    const key = hash(JSON.stringify([reranker.baseUrl, reranker.model, reranker.format, clipped, documents])), cached = this.reranks.get(key);
    if (cached && now() - cached.at < CACHE_MS) return { scores: cached.scores };
    const fetcher = reranker.source === 'custom' && this.config.restrictPrivateNetwork ? createPublicFetch({ allowHttp: false }) : fetch;
    const run = () => rerankDocuments(reranker, clipped, documents, options.signal, fetcher);
    const { scores } = options.botId
      ? await this.recorded({ botId: options.botId, taskId: options.taskId, purpose: 'rerank', model: reranker.model, reserved: tokens(clipped) + tokens(documents) }, run)
      : await run();
    this.reranks.set(key, { at: now(), scores }); this.trim(this.reranks);
    return { scores };
  }

  /** The closest vectors, cosine similarity in memory; vectors of changed text and invalid memories are skipped. */
  private vectorHits(botId: string, kinds: readonly PoolKind[], query: Float32Array, model: string, audience: Audience, group?: ChatGroup): Hit[] {
    // Above 2000 vectors the assistant's rows are kept in memory (vector-cache.ts); the scores are the same.
    const scored = vectorCache(this.store).scan(this.store, kinds, botId, model, query);
    const accept = this.accept(botId, audience, group), hits: Hit[] = [];
    for (const item of scored) {
      if (hits.length >= VECTOR_TOP) break;
      const row = sourceRow(this.store, item.kind, botId, item.refId);
      if (!row || embeddingHash(item.kind, row) !== item.hash || !accept(item.kind, row)) continue;
      hits.push({ kind: item.kind, refId: item.refId, row, score: item.similarity });
    }
    return hits;
  }

  async retrieve(botId: string, query: string, options: RetrieveOptions = {}): Promise<RetrievalResult> {
    const text = query.trim(), kinds = options.kinds ?? POOL_KINDS, degraded: string[] = [];
    const audience = options.audience ?? taskAudience(this.store, options.taskId);
    if (!text) return { candidates: [], reranked: false, vector: false, degraded };
    const group = audience === 'public' ? taskGroup(this.store, options.taskId) : undefined;
    const direct = this.exact(botId, text, audience, group);
    if (direct) return { candidates: direct, reranked: false, vector: false, degraded };
    const timeout = options.timeoutMs ?? RETRIEVAL_TIMEOUT_MS;
    const overall = AbortSignal.any([AbortSignal.timeout(timeout), ...(options.signal ? [options.signal] : [])]);
    const lexical = lexicalHits(this.store, botId, text, kinds, { accept: this.accept(botId, audience, group) });

    let vector: Hit[] = [], vectorUsed = false, queryVec: Float32Array | undefined;
    const embedding = this.config.embedding();
    if (embedding && !overall.aborted) {
      try {
        // Half of the time at most: the reranker needs the rest.
        const queryVector = queryVec = await this.queryVector(botId, embedding, text.slice(-QUERY_CHARS), AbortSignal.any([overall, AbortSignal.timeout(Math.max(1, Math.floor(timeout / 2)))]), options.taskId);
        vector = this.vectorHits(botId, kinds, queryVector, embedding.model, audience, group); vectorUsed = true;
      } catch { degraded.push('embedding'); }
    }
    // Routing (topic-tree.ts) reuses the query vector: a container the query names, or is close to, lifts what is already found.
    // A public task is not routed: routing reads all topics and names their stewards.
    let routing: Routing | undefined;
    if (this.router && audience === 'private') { try { routing = this.router(botId, text.slice(-QUERY_CHARS), queryVec); } catch { /* routing is a bonus, never a failure */ } }

    const fused =new Map<string, { kind: PoolKind; refId: string; row: Row; rrf: number; sources: string[]; similarity?: number }>();
    for (const [source, hits] of [['bm25', lexical], ['vector', vector]] as const) hits.forEach((hit, index) => {
      const key = `${hit.kind}:${hit.refId}`, entry = fused.get(key) ?? { kind: hit.kind, refId: hit.refId, row: hit.row, rrf: 0, sources: [] };
      entry.rrf += 1 / (RRF_K + index + 1); entry.sources.push(source);
      if (source === 'vector') entry.similarity = hit.score;
      fused.set(key, entry);
    });
    // The bonus is one more first-place vote, only for what BM25 or the vectors already found: it moves a member into the top 20, the reranker still decides.
    if (routing) for (const [key, entry] of fused) if (routing.boost.has(key)) { entry.rrf += 1 / (RRF_K + 1); entry.sources.push('topic'); }
    let ranked =[...fused.values()].sort((a, b) => b.rrf - a.rrf || describe(b.kind, b.row).updatedAt - describe(a.kind, a.row).updatedAt).slice(0, FUSED_TOP)
      .map((entry) => ({ ...this.candidate(entry.kind, entry.row, entry.rrf, entry.sources), similarity: entry.similarity }));

    const checkAccept = this.accept(botId, audience, group);
    const revalidate = (list: typeof ranked) =>
      list.filter((item) => {
        if (item.kind !== 'memory' && item.kind !== 'document' && item.kind !== 'episode') return true;
        const live = sourceRow(this.store, item.kind, botId, item.refId);
        if (!live || !checkAccept(item.kind, live)) return false;
        if (item.kind === 'document' && Number(live.version ?? 0) !== Number(item.row.version ?? 0)) return false;
        return embeddingHash(item.kind, live) === embeddingHash(item.kind, item.row);
      });

    ranked = revalidate(ranked);
    let reranked = false;
    if (this.config.rerank() && ranked.length && !overall.aborted) {
      try {
        const documents = ranked.map((item) => clipTokens(`${item.title}\n${item.text}`, RERANK_DOC_TOKENS));
        const scored = await this.scoreRerank(text, documents, { botId, taskId: options.taskId, signal: overall });
        if (scored) {
          ranked = revalidate(
            ranked.flatMap((item, index) => scored.scores[index] !== undefined && scored.scores[index]! >= RERANK_THRESHOLD ? [{ ...item, score: scored.scores[index]!, sources: [...item.sources, 'rerank'] }] : []).sort((a, b) => b.score - a.score),
          );
          reranked = true;
        }
      } catch {
        degraded.push('rerank');
        ranked = revalidate(ranked);
      }
    }
    if (!reranked) ranked = ranked.filter((item) => item.sources.includes('bm25') || (item.similarity ?? 0) >= VECTOR_ONLY_MIN_SIMILARITY);
    ranked = revalidate(ranked);
    return { candidates: ranked.slice(0, options.limit ?? FUSED_TOP).map(({ similarity: _similarity, ...item }) => item), reranked, vector: vectorUsed, degraded, ...(routing?.topics.length ? { routed: routing.topics } : {}), ...(routing?.blocked?.length ? { blocked: routing.blocked } : {}) };
  }

  /** Items of an assistant that still need an embedding under the configured model (at most `limit`). */
  pending(botId: string, settings: EmbeddingSettings, limit: number): PendingEmbedding[] {
    return pendingEmbeddings(this.store, botId, settings.model, settings.dimensions, limit);
  }
  /**
   * Embeds up to 32 pending items in one request and stores their vectors. Re-reads live source rows right before
   * sending so edited, deleted, or hidden items never leave Core; an item whose text or embedding config changed
   * while the request was out is skipped; a failed request stores nothing and throws.
   */
  async embed(botId: string, settings: EmbeddingSettings & { source?: 'custom' | 'default' }, items: PendingEmbedding[], signal?: AbortSignal, expectedFingerprint?: string): Promise<number> {
    if (!items.length) return 0;
    if (expectedFingerprint !== undefined && this.config.embeddingFingerprint() !== expectedFingerprint) return 0;
    const fetcher = settings.source === 'custom' && this.config.restrictPrivateNetwork ? createPublicFetch({ allowHttp: false }) : fetch;
    const liveItems = items.filter((item) => {
      const row = sourceRow(this.store, item.kind, botId, item.refId);
      return Boolean(row && embeddingHash(item.kind, row) === item.hash);
    });
    if (!liveItems.length) return 0;
    const { vectors } = await this.recorded({ botId, purpose: 'embed', model: settings.model, reserved: tokens(liveItems.map((item) => item.input)) }, () => embedTexts(settings, liveItems.map((item) => item.input), signal, fetcher));
    return this.store.transaction(() => {
      if (expectedFingerprint !== undefined && this.config.embeddingFingerprint() !== expectedFingerprint) return 0;
      let stored = 0;
      liveItems.forEach((item, index) => {
        const vec = vectors[index];
        if (!vec) return;
        const row = sourceRow(this.store, item.kind, botId, item.refId);
        if (!row || embeddingHash(item.kind, row) !== item.hash) return;
        storeVector(this.store, item, settings.model, vec, now(), botId); stored++;
      });
      return stored;
    });
  }
  /** Tokens spent on embedding by an assistant since local midnight (query and background together). */
  embeddedToday(botId: string): number {
    const start = new Date(); start.setHours(0, 0, 0, 0);
    return Number(this.store.get("SELECT COALESCE(SUM(COALESCE(input_tokens,reserved_tokens)),0) n FROM assistant_usage WHERE bot_id=? AND purpose='embed' AND created_at>=?", botId, start.getTime())!.n);
  }
}
