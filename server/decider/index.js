import { deciderCredential } from "../included-services.ts";
import { jevBackend } from "./jev.ts";
import { DECISION_POLICIES, DecisionService } from "./service.ts";
import { KEY_CHECK_QUESTION, KEY_CHECK_STATE, relayAccepts, relaySeam } from "./relay.ts";
export { DECIDER_JOBS } from "./types.ts";
/** Used when a caller passes no timeout. Room routing passes its own. */
export const DEFAULT_DECIDER_TIMEOUT_MS = DECISION_POLICIES.roomRouting.timeout;
/** The Settings key check is one tiny call a person is waiting on. */
export const KEY_CHECK_TIMEOUT_MS = DECISION_POLICIES.keyCheck.timeout;
/** A request the switches never let through. */
const offBackend = {
    id: "off",
    decide: async () => ({ ok: false, reason: "disabled" }),
};
const BACKENDS = { jev: jevBackend };
export function deciderProvider(cfg) {
    const provider = cfg.decider?.provider ?? "jev";
    return provider in BACKENDS ? provider : "off";
}
/** The key a call uses and the one base URL it goes to: the person's own
 * (a draft being tested, else the config value or the desktop's encrypted
 * store handed over as env) with `decider.baseUrl` or Jev's own, else Cloud
 * Pro's included token with the Admin's relay, but only where the relay
 * accepts that seam: any other job has only an own key. Resolved on every
 * call. */
function deciderAccount(cfg, seam, draft) {
    const account = deciderCredential(draft?.trim() || cfg.decider?.key, cfg.decider?.baseUrl);
    return account?.included && seam && !relaySeam(seam) ? null : account;
}
/** A key is on file, or Cloud Pro includes decisions here. */
export function deciderConfigured(cfg) {
    return Boolean(deciderAccount(cfg));
}
/** Cloud Pro includes decisions on this machine, whatever key is saved:
 * what clearing an own key falls back to. */
export function deciderIncludedHere() {
    return deciderCredential(undefined, undefined)?.included === true;
}
/** The master switch as it takes effect: off while there is no key. With an
 * own key it is on once switched on (saving the key does that); with Cloud
 * Pro's included decisions it is on until someone switches it off. */
export function deciderEnabled(cfg) {
    const account = deciderAccount(cfg);
    if (!account || deciderProvider(cfg) === "off")
        return false;
    return account.included ? cfg.decider?.enabled !== false : cfg.decider?.enabled === true;
}
/** One job's own switch. Absent means on: turning the decider on turns on
 * what it decides unless a job was switched off by hand. */
export function deciderJobOn(cfg, job) {
    return cfg.decider?.jobs?.[job] !== false;
}
/** Whether a job would be asked right now. Callers check this before they
 * spend any effort building a request. */
export function deciderReady(cfg, job) {
    return deciderEnabled(cfg) && deciderJobOn(cfg, job) && Boolean(deciderAccount(cfg, job));
}
/** What Settings needs. Never the key, and not the base URL either: that is
 * an operator setting with no UI. `included`: the decisions are Cloud Pro's,
 * not a saved key. */
export function describeDecider(cfg) {
    const account = deciderAccount(cfg);
    return {
        provider: "jev",
        configured: Boolean(account),
        ...(account?.included ? { included: true } : {}),
        enabled: deciderEnabled(cfg),
        jobs: { roomRouting: deciderJobOn(cfg, "roomRouting") },
    };
}
/** The config write a Settings save becomes.
 *
 * Owner rule: the switch is off while no key is saved, and saving a key is
 * the "turn it on" — it switches the decider and its room job on, with no
 * extra step. Clearing the key switches it off, unless Cloud Pro includes
 * decisions here (`included`): then it falls back to them as it stands.
 * Explicit values in the same patch win. Jobs merge per job, because
 * saveConfig replaces a section's nested objects whole. Returns an error for
 * a switch-on with no key and nothing included. */
export function deciderSavePatch(patch, current, included = false) {
    const next = { ...patch };
    const savingKey = typeof patch.key === "string" && Boolean(patch.key.trim());
    const clearingKey = typeof patch.key === "string" && !patch.key.trim();
    if (typeof patch.key === "string")
        next.key = patch.key.trim();
    if (savingKey) {
        next.enabled = patch.enabled ?? true;
        next.jobs = { ...current?.jobs, roomRouting: true, ...patch.jobs };
    }
    else if (clearingKey) {
        if (!included)
            next.enabled = false;
    }
    else if (patch.jobs) {
        next.jobs = { ...current?.jobs, ...patch.jobs };
    }
    if (next.enabled === true && !savingKey && !current?.key?.trim() && !included) {
        return { ok: false, error: "Save a Jev API key before turning on fast decisions." };
    }
    return { ok: true, patch: next };
}
export function createDecider(deps) {
    const service = new DecisionService(deps);
    function gate(cfg, seam) {
        if (deciderProvider(cfg) === "off")
            return "disabled";
        if (seam === "keyCheck")
            return null;
        if (!deciderConfigured(cfg))
            return cfg.decider?.enabled === true ? "no_key" : "disabled";
        if (!deciderEnabled(cfg))
            return "disabled";
        if (!deciderJobOn(cfg, seam))
            return "job_off";
        // Only the included token, and the relay does not take this job.
        if (!deciderAccount(cfg, seam))
            return "no_key";
        return null;
    }
    async function call(seam, backend, request, options) {
        if (backend.id === "off")
            return { ok: false, reason: "disabled" };
        const { key, baseUrl, state, questions } = request;
        return service.ask(seam, { key, baseUrl }, { state, questions }, options, backend);
    }
    async function ask(seam, state, questions, options = {}) {
        try {
            const cfg = deps.config();
            const refused = gate(cfg, seam);
            if (refused)
                return { ok: false, reason: refused };
            const provider = deciderProvider(cfg);
            const backend = provider === "off" ? offBackend : BACKENDS[provider];
            const account = deciderAccount(cfg, seam);
            // Through the included token, only the exact requests the relay takes.
            if (account.included && !relayAccepts(seam, state, questions))
                return { ok: false, reason: "misconfigured" };
            return await call(seam, backend, { key: account.token, baseUrl: account.api, state, questions }, options);
        }
        catch {
            return { ok: false, reason: "malformed" };
        }
    }
    const single = (result) => result.ok ? { ...result, answers: result.answers.answer } : result;
    return {
        ask,
        async choose(seam, state, question, options) {
            const asked = { answer: { type: "choice", instructions: question.instructions, options: question.options } };
            return single(await ask(seam, state, asked, options));
        },
        async score(seam, state, question, options) {
            return single(await ask(seam, state, { answer: { type: "score", instructions: question.instructions, levels: question.levels } }, options));
        },
        async yesNo(seam, state, instructions, options) {
            return single(await ask(seam, state, { answer: { type: "yesno", instructions } }, options));
        },
        async testKey(input = {}, options = {}) {
            try {
                const cfg = deps.config();
                // A draft or saved own key goes to Jev (or decider.baseUrl); with
                // neither, Cloud Pro's included token goes to its relay.
                const account = deciderAccount(cfg, "keyCheck", input.key);
                if (!account)
                    return { ok: false, reason: "no_key" };
                const provider = deciderProvider(cfg);
                const backend = provider === "off" ? offBackend : BACKENDS[provider];
                const questions = { answer: { type: "yesno", instructions: KEY_CHECK_QUESTION } };
                if (account.included && !relayAccepts("keyCheck", KEY_CHECK_STATE, questions))
                    return { ok: false, reason: "misconfigured" };
                return single(await call("keyCheck", backend, {
                    key: account.token,
                    baseUrl: account.api,
                    state: KEY_CHECK_STATE,
                    questions,
                }, { timeoutMs: KEY_CHECK_TIMEOUT_MS, ...options }));
            }
            catch {
                return { ok: false, reason: "malformed" };
            }
        },
    };
}
