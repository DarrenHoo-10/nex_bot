import { createHash } from "node:crypto";
import { jevBackend } from "./jev.ts";
import { appendDeciderLog, stateHash } from "./log.ts";
import type {
  Answers, AskOptions, BackendResult, DeciderAnswer, DeciderBackend, DeciderQuestion,
  DeciderResult, DecisionScene, JevAssets,
} from "./types.ts";

export interface DecisionInput<Q extends Record<string, DeciderQuestion>> {
  state: unknown;
  questions: Q;
  assets?: JevAssets;
}

interface Account { key: string; baseUrl?: string; proxy?: string }
interface Dependencies { fetch?: typeof fetch; now?: () => number; dataDir?: string }
type Result = DeciderResult<Record<string, DeciderAnswer>>;
interface Lane {
  account: string;
  failures: number;
  resumeAt: number;
  active: number;
  pending: Map<string, Promise<Result>>;
}

export const DECISION_POLICIES = {
  keyCheck:          { timeout: 10_000, limit: 2, failures: 0, cooldown: 0 },
  roomRouting:       { timeout: 1_500, limit: 8, failures: 3, cooldown: 15_000 },
  groupRouting:      { timeout: 6_000, limit: 8, failures: 1, cooldown: 15_000 },
  feishuInteraction: { timeout: 6_000, limit: 8, failures: 3, cooldown: 30_000 },
  agentTranslation:  { timeout: 5_000, limit: 3, failures: 11, cooldown: 3_600_000 },
} satisfies Record<DecisionScene, { timeout: number; limit: number; failures: number; cooldown: number }>;

function fingerprint(value: unknown): string {
  return createHash("sha256").update(JSON.stringify(value)).digest("hex");
}

/** One instance per workspace. Neither breaker state nor in-flight answers cross a scene or a credential change. */
export class DecisionService {
  private readonly lanes = new Map<DecisionScene, Lane>();

  constructor(private readonly deps: Dependencies = {}) {}

  private lane(scene: DecisionScene, account: Account): Lane {
    const id = fingerprint([account.key, account.baseUrl, account.proxy]);
    const current = this.lanes.get(scene);
    if (current?.account === id) return current;
    const lane: Lane = { account: id, failures: 0, resumeAt: 0, active: 0, pending: new Map() };
    this.lanes.set(scene, lane);
    return lane;
  }

  resumeAt(scene: DecisionScene, account: Account): number {
    return this.lane(scene, account).resumeAt;
  }

  async ask<Q extends Record<string, DeciderQuestion>>(
    scene: DecisionScene, account: Account, input: DecisionInput<Q>, options: AskOptions = {}, backend: DeciderBackend = jevBackend,
  ): Promise<DeciderResult<Answers<Q>>> {
    try {
      if (!account.key) return { ok: false, reason: "no_key" };
      if (options.signal?.aborted) return { ok: false, reason: "cancelled" };
      if (input.assets && scene !== "feishuInteraction") return { ok: false, reason: "misconfigured" };
      const lane = this.lane(scene, account);
      const policy = DECISION_POLICIES[scene];
      if (Date.now() < lane.resumeAt) return { ok: false, reason: "overloaded" };
      const timeout = Math.min(30_000, Math.max(50, options.timeoutMs ?? policy.timeout));
      // A caller with its own Stop signal must never cancel a different caller's work.
      const key = options.signal ? undefined : fingerprint([timeout, input.state, input.questions, input.assets]);
      const shared = key && lane.pending.get(key);
      if (shared) return await shared as DeciderResult<Answers<Q>>;
      if (lane.active >= policy.limit) return { ok: false, reason: "overloaded" };
      lane.active++;
      try {
        const task = this.run(scene, lane, account, input, backend, timeout, options.signal);
        if (key) lane.pending.set(key, task);
        return await task as DeciderResult<Answers<Q>>;
      } finally {
        lane.active--;
        if (key) lane.pending.delete(key);
      }
    } catch {
      return { ok: false, reason: "malformed" };
    }
  }

  private async run(scene: DecisionScene, lane: Lane, account: Account, input: DecisionInput<Record<string, DeciderQuestion>>,
                    backend: DeciderBackend, timeout: number, signal?: AbortSignal): Promise<Result> {
    const now = this.deps.now ?? (() => performance.now());
    const started = now();
    const controller = new AbortController();
    let stop!: (result: BackendResult) => void;
    const interrupted = new Promise<BackendResult>(resolve => { stop = resolve; });
    const cancel = () => { stop({ ok: false, reason: "cancelled" }); controller.abort(); };
    const timer = setTimeout(() => { stop({ ok: false, reason: "timeout" }); controller.abort(); }, timeout);
    signal?.addEventListener("abort", cancel, { once: true });
    const personal = scene !== "keyCheck" && scene !== "roomRouting";
    let outcome: BackendResult;
    try {
      // Aborting fetch alone cannot bound a response body that stalls after the headers.
      const request = backend.decide({ ...account, state: input.state, questions: input.questions, assets: input.assets,
        personal, signal: controller.signal, fetch: this.deps.fetch ?? fetch })
        .catch((): BackendResult => ({ ok: false, reason: "malformed" }));
      outcome = await Promise.race([request, interrupted]);
    } finally {
      clearTimeout(timer);
      signal?.removeEventListener("abort", cancel);
    }
    const latencyMs = Math.max(0, Math.round(now() - started));
    const policy = DECISION_POLICIES[scene];
    if (outcome.ok) {
      if (scene !== "agentTranslation") lane.failures = 0;
    } else if (outcome.reason !== "cancelled" && policy.failures && ++lane.failures >= policy.failures) {
      lane.failures = 0;
      lane.resumeAt = Date.now() + policy.cooldown;
    }
    if (this.deps.dataDir) {
      const first = outcome.ok ? Object.values(outcome.answers)[0] : undefined;
      appendDeciderLog(this.deps.dataDir, {
        at: new Date().toISOString(), seam: scene, provider: backend.id, ok: outcome.ok, latencyMs,
        ...(!outcome.ok ? { reason: outcome.reason, status: outcome.status } : { inputTokens: outcome.inputTokens }),
        ...(!personal && first?.type === "choice" ? { choice: first.choice } : {}),
        pTop: first?.type === "choice" ? first.pTop : null,
        ...(first?.type === "yesno" ? { pYes: first.p } : {}),
        margin: first?.type === "choice" ? first.margin : null,
        stateHash: stateHash(input.state),
      });
    }
    return { ...outcome, provider: backend.id, latencyMs };
  }
}
