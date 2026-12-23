import { CLI_TRANSLATION_POLICY_VERSION } from "../../../shared/cli-agents.ts";
export function translationTag(sourceHash, selected, confidence, retryAt) {
    const translate = selected.length > 0;
    return { selected, record: {
            sourceHash, policyVersion: CLI_TRANSLATION_POLICY_VERSION,
            decision: translate ? "translate" : "skip", verdict: translate ? "non_chinese" : "chinese",
            offerManual: translate, decidedBy: confidence === undefined ? "rule" : "jev",
            ...(confidence !== undefined ? { confidence } : {}), ...(retryAt !== undefined ? { retryAt } : {}),
        } };
}
export function readTranslationTag(store, key, id, sourceHash) {
    const row = store.get(`SELECT verdict,decided_by,selected_parts,confidence,retry_at FROM cli_agent_translation_verdicts
     WHERE session_key=? AND item_id=? AND source_hash=? AND policy_version=? AND (retry_at IS NULL OR retry_at>?)`, key, id, sourceHash, CLI_TRANSLATION_POLICY_VERSION, Date.now());
    if (!row)
        return;
    try {
        const selected = JSON.parse(String(row.selected_parts));
        if (!Array.isArray(selected) || !selected.every((index, i) => Number.isSafeInteger(index) && index >= 0 && (!i || index > selected[i - 1])))
            return;
        const tag = translationTag(sourceHash, selected, typeof row.confidence === "number" ? row.confidence : undefined, typeof row.retry_at === "number" ? row.retry_at : undefined);
        if (row.verdict === tag.record.verdict && row.decided_by === tag.record.decidedBy)
            return tag;
    }
    catch { /* A malformed selection must never be used to pick text for an external provider. */ }
}
export function writeTranslationTag(store, key, id, { selected, record }) {
    try {
        store.transaction(() => {
            // Transcript paging evicts bodies, not decisions. Bound streaming revisions per message instead.
            store.run("DELETE FROM cli_agent_translation_verdicts WHERE session_key=? AND item_id=? AND source_hash<>?", key, id, record.sourceHash);
            store.run(`INSERT INTO cli_agent_translation_verdicts(session_key,item_id,source_hash,verdict,offer_manual,decided_by,updated_at,policy_version,confidence,retry_at,selected_parts)
         VALUES(?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(session_key,item_id,source_hash) DO UPDATE SET
         verdict=excluded.verdict,offer_manual=excluded.offer_manual,decided_by=excluded.decided_by,updated_at=excluded.updated_at,
         policy_version=excluded.policy_version,confidence=excluded.confidence,retry_at=excluded.retry_at,selected_parts=excluded.selected_parts
         WHERE policy_version<excluded.policy_version OR (policy_version=excluded.policy_version AND (retry_at IS NOT NULL OR excluded.retry_at IS NULL))`, key, id, record.sourceHash, record.verdict, record.offerManual ? 1 : 0, record.decidedBy, Date.now(), CLI_TRANSLATION_POLICY_VERSION, record.confidence ?? null, record.retryAt ?? null, JSON.stringify(selected));
        });
    }
    catch { /* Session deletion or a full disk must not prevent reading the reply. */ }
}
