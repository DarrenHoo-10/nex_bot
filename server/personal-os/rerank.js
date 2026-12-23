import { boundedJson, joinUrl, withTimeout } from './embeddings.ts';
import { assertPublicUrlSync, createPublicFetch } from './net-guard.ts';
/** A score per input document, in input order; undefined where the service returned none. */
export async function rerankDocuments(settings, query, documents, signal, fetcher) {
    if (!documents.length)
        return { scores: [], tokens: 0 };
    const url = joinUrl(settings.baseUrl, '/rerank');
    if (settings.restrictPrivateNetwork)
        assertPublicUrlSync(url, { allowHttp: false });
    const requestFetch = fetcher ?? (settings.restrictPrivateNetwork ? createPublicFetch({ allowHttp: false }) : fetch);
    const response = await requestFetch(url, {
        method: 'POST', redirect: 'error', signal: withTimeout(signal),
        headers: { 'Content-Type': 'application/json', ...(settings.apiKey ? { Authorization: `Bearer ${settings.apiKey}` } : {}) },
        body: JSON.stringify(settings.format === 'tei' ? { query, texts: documents } : { model: settings.model, query, documents, top_n: documents.length }),
    });
    const body = await boundedJson(response, '重排服务');
    const list = Array.isArray(body) ? body : body?.results;
    if (!Array.isArray(list))
        throw new Error('重排服务响应无效');
    const scores = Array.from({ length: documents.length });
    for (const item of list) {
        const score = settings.format === 'tei' ? item?.score : item?.relevance_score;
        if (!Number.isSafeInteger(item?.index) || Number(item.index) < 0 || Number(item.index) >= documents.length || typeof score !== 'number' || !Number.isFinite(score))
            throw new Error('重排服务返回的结果无效');
        scores[Number(item.index)] = score;
    }
    // Services report billed input differently; none of this is required.
    const usage = body;
    const used = usage?.tokens?.input_tokens ?? usage?.meta?.tokens?.input_tokens ?? usage?.usage?.total_tokens;
    return { scores, tokens: Number.isSafeInteger(used) && Number(used) >= 0 ? Number(used) : null };
}
