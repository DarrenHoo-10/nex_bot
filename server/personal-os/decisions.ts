import { DecisionService, type DecisionInput } from "../decider/service.ts";
import type { Answers, AskOptions, DeciderQuestion, DeciderResult, PersonalDecisionScene } from "../decider/types.ts";
import type { CoreStore } from "./store.ts";

const services = new WeakMap<CoreStore, DecisionService>();
function service(store: CoreStore) {
  let current = services.get(store);
  if (!current) {
    current = new DecisionService({ dataDir: store.dir });
    services.set(store, current);
  }
  return current;
}

// The room relay and the group key are not authorization to send a private transcript.
function account(store: CoreStore, scene: PersonalDecisionScene) {
  const primary = process.env.TYPESAFE_API_KEY?.trim();
  const translationProxy = process.env.NEX_TRANSLATION_JEV_PROXY?.trim();
  if (scene === "agentTranslation") {
    const allowed = process.env.NEX_TRANSLATION_JEV_CORE_ID?.trim();
    const coreId = typeof store.get === "function" ? store.get("SELECT core_id FROM workspaces WHERE id=?", store.workspace)?.core_id : undefined;
    if (!primary || !allowed || allowed !== coreId) return;
    return { key: primary, proxy: translationProxy };
  }
  if (store.isAdmin === false) {
    const allowlist = process.env.NEX_JEV_ALLOWED_CORE_IDS?.split(",").map((entry) => entry.trim()).filter(Boolean) ?? [];
    const coreId = typeof store.get === "function" ? String(store.get("SELECT core_id FROM workspaces WHERE id=?", store.workspace)?.core_id ?? "") : "";
    if (!allowlist.length || !coreId || !allowlist.includes(coreId)) return;
  }
  const key = primary || process.env.OMB_JEV_API_KEY?.trim();
  if (key) return { key, proxy: process.env.TYPESAFE_JEV_PROXY?.trim() || translationProxy };
}

export function decisionStatus(store: CoreStore, scene: PersonalDecisionScene) {
  const auth = account(store, scene);
  const resumeAt = auth ? service(store).resumeAt(scene, auth) : 0;
  return { configured: !!auth, available: !!auth && Date.now() >= resumeAt, resumeAt };
}

export async function askDecision<Q extends Record<string, DeciderQuestion>>(
  store: CoreStore, scene: PersonalDecisionScene, input: DecisionInput<Q>, options?: AskOptions,
): Promise<DeciderResult<Answers<Q>>> {
  const auth = account(store, scene);
  if (!auth) return { ok: false, reason: "no_key" };
  return service(store).ask(scene, auth, input, options);
}
