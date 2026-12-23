import { hash, now, text } from './store.ts';
import { embedTexts } from './embeddings.ts';
import { rerankDocuments } from './rerank.ts';
import { assertPublicUrl, createPublicFetch, isPrivateHostname } from './net-guard.ts';
import { MAX_EMBEDDING_DIMENSIONS, retrievalDefaultsFromEnvironment, } from './retrieval-env.ts';
export { retrievalDefaultsFromEnvironment };
const SECRET = { embedding: 'retrieval-embedding-key', rerank: 'retrieval-rerank-key' };
const MAX_DIMENSIONS = MAX_EMBEDDING_DIMENSIONS;
const TEST_TIMEOUT_MS = 15_000;
export function checkedBaseUrl(value, options) {
    const allowPrivate = options?.allowPrivate !== false;
    if (typeof value !== 'string' || !value.trim() || value.length > 2048)
        throw new Error('请填写服务地址');
    let url;
    try {
        url = new URL(value.trim());
    }
    catch {
        throw new Error('服务地址无效');
    }
    if (!allowPrivate) {
        if (url.username || url.password || url.search || url.hash || url.protocol !== 'https:')
            throw new Error('服务地址须为公网 HTTPS 地址');
        if (isPrivateHostname(url.hostname))
            throw new Error('不允许访问本机或私有网络地址');
        return url.toString().replace(/\/+$/, '');
    }
    if (url.username || url.password || url.search || url.hash || (url.protocol !== 'https:' && !(url.protocol === 'http:' && ['127.0.0.1', 'localhost', '[::1]'].includes(url.hostname))))
        throw new Error('服务地址须为 HTTPS；本地服务可使用 HTTP localhost');
    return url.toString().replace(/\/+$/, '');
}
const origin = (value) => { try {
    return new URL(String(value)).origin;
}
catch {
    return '';
} };
export class RetrievalConfig {
    store;
    /** Server defaults; set once at startup (service.ts reads them from the environment). */
    defaults = {};
    restrictPrivateNetworkOverride;
    constructor(store, options) {
        this.store = store;
        this.restrictPrivateNetworkOverride = options?.restrictPrivateNetwork;
    }
    get restrictPrivateNetwork() {
        return this.restrictPrivateNetworkOverride ?? this.store.restrictPrivateNetwork ?? false;
    }
    custom(kind) { return this.store.get('SELECT * FROM memory_retrieval_settings WHERE kind=?', kind); }
    key(kind) {
        const secret = this.store.get('SELECT ciphertext FROM secrets WHERE id=?', SECRET[kind]);
        return secret ? this.store.decrypt(String(secret.ciphertext)) : undefined;
    }
    /** The embedding model in effect, or undefined when there is none. */
    embedding() {
        const row = this.custom('embedding');
        if (row) {
            if (!row.enabled)
                return;
            const restricted = this.restrictPrivateNetwork;
            return { source: 'custom', baseUrl: String(row.base_url), model: String(row.model), restrictPrivateNetwork: restricted, ...(row.dimensions ? { dimensions: Number(row.dimensions) } : {}), ...(this.key('embedding') ? { apiKey: this.key('embedding') } : {}) };
        }
        return this.defaults.embedding ? { source: 'default', ...this.defaults.embedding, restrictPrivateNetwork: false } : undefined;
    }
    /** Stable generation fingerprint of the effective embedding configuration (source, endpoint, credentials, model, dimensions, custom version/reset). */
    embeddingFingerprint(cfg = this.embedding()) {
        if (!cfg)
            return '';
        const row = this.custom('embedding');
        const customState = row ? `${row.enabled ? 1 : 0}:${Number(row.version ?? 0)}` : 'default';
        return hash(JSON.stringify({
            source: cfg.source,
            baseUrl: cfg.baseUrl,
            model: cfg.model,
            dimensions: cfg.dimensions ?? null,
            apiKeyHash: cfg.apiKey ? hash(cfg.apiKey) : '',
            customState,
        }));
    }
    /** The reranker in effect, or undefined when there is none. */
    rerank() {
        const row = this.custom('rerank');
        if (row) {
            if (!row.enabled)
                return;
            const restricted = this.restrictPrivateNetwork;
            return { source: 'custom', format: row.format === 'tei' ? 'tei' : 'cohere', baseUrl: String(row.base_url), model: String(row.model), restrictPrivateNetwork: restricted, ...(this.key('rerank') ? { apiKey: this.key('rerank') } : {}) };
        }
        return this.defaults.rerank ? { source: 'default', ...this.defaults.rerank, restrictPrivateNetwork: false } : undefined;
    }
    /**
     * What the settings page shows: the effective source and model per item, and the user's own settings. A server
     * default exposes its model name only; no address and no key of any kind is returned.
     */
    view() {
        const item = (kind) => {
            const row = this.custom(kind), fallback = this.defaults[kind];
            const source = row ? (row.enabled ? 'custom' : 'disabled') : fallback ? 'default' : 'disabled';
            const effective = source === 'custom' ? { model: String(row.model), ...(kind === 'rerank' ? { format: row.format === 'tei' ? 'tei' : 'cohere' } : {}) } : source === 'default' ? { model: fallback.model, ...(kind === 'rerank' ? { format: fallback.format } : {}) } : {};
            return {
                source, ...effective, version: Number(row?.version ?? 0),
                default: fallback ? { model: fallback.model, ...(kind === 'rerank' ? { format: fallback.format } : {}) } : null,
                custom: row ? { enabled: !!row.enabled, baseUrl: String(row.base_url), model: String(row.model), ...(kind === 'embedding' ? { dimensions: row.dimensions ? Number(row.dimensions) : null } : { format: row.format === 'tei' ? 'tei' : 'cohere' }), hasKey: !!this.store.get('SELECT id FROM secrets WHERE id=?', SECRET[kind]) } : null,
            };
        };
        return { embedding: item('embedding'), rerank: item('rerank') };
    }
    /**
     * Saves one item's custom settings after a test request (embed one text / rerank two documents) succeeds, or
     * (`reset`) drops them so the server default applies again. A blank key keeps the stored one unless the address
     * moved to another origin, where it would otherwise be sent to a server the user did not give it to.
     */
    async save(data, authorize = async () => { }) {
        const kind = data.kind;
        if (kind !== 'embedding' && kind !== 'rerank')
            throw new Error('检索设置类型无效');
        const old = this.custom(kind), expected = Number(old?.version ?? 0);
        if (!Number.isSafeInteger(Number(data.version)) || Number(data.version) !== expected)
            throw new Error('检索设置已变化，请刷新');
        if (data.reset === true) {
            this.store.transaction(() => { this.store.run('DELETE FROM memory_retrieval_settings WHERE kind=?', kind); this.store.run('DELETE FROM secrets WHERE id=?', SECRET[kind]); this.changed(kind, { reset: true }); });
            return this.view();
        }
        if (typeof data.enabled !== 'boolean')
            throw new Error('启用开关无效');
        const enabled = data.enabled;
        // A switched-off item may be saved half-filled; one that is on must work.
        const blank = !enabled && (typeof data.baseUrl !== 'string' || !data.baseUrl.trim());
        const restricted = this.restrictPrivateNetwork;
        const baseUrl = blank ? '' : checkedBaseUrl(data.baseUrl, { allowPrivate: !restricted });
        if (!blank && restricted) {
            await assertPublicUrl(baseUrl, { allowHttp: false });
        }
        const format = data.format === undefined || data.format === null || data.format === '' ? 'cohere' : data.format;
        if (kind === 'rerank' && format !== 'cohere' && format !== 'tei')
            throw new Error('重排格式无效');
        const model = typeof data.model === 'string' ? data.model.trim() : '';
        if (model.length > 200)
            throw new Error('模型名过长');
        if (enabled && !model && (kind === 'embedding' || format === 'cohere'))
            throw new Error('请填写模型名');
        let dimensions = null;
        if (kind === 'embedding' && data.dimensions !== undefined && data.dimensions !== null && data.dimensions !== '' && Number(data.dimensions) !== 0) {
            dimensions = Number(data.dimensions);
            if (!Number.isSafeInteger(dimensions) || dimensions < 1 || dimensions > MAX_DIMENSIONS)
                throw new Error(`维度须为 1 至 ${MAX_DIMENSIONS}`);
        }
        const supplied = typeof data.apiKey === 'string' && data.apiKey.trim() ? text(data.apiKey, 8192) : undefined;
        const keep = !supplied && data.clearKey !== true && !!old && origin(old.base_url) === origin(baseUrl);
        const apiKey = supplied ?? (keep ? this.key(kind) : undefined);
        if (enabled)
            await this.test(kind, { baseUrl, model, dimensions, format, apiKey });
        // The test request crossed an asynchronous boundary: the session must still be valid when the settings are written.
        await authorize();
        this.store.transaction(() => {
            if (Number(this.custom(kind)?.version ?? 0) !== expected)
                throw new Error('检索设置已变化，请刷新');
            this.store.run('INSERT INTO memory_retrieval_settings(kind,enabled,format,base_url,model,dimensions,version,updated_at) VALUES(?,?,?,?,?,?,1,?) ON CONFLICT(kind) DO UPDATE SET enabled=excluded.enabled,format=excluded.format,base_url=excluded.base_url,model=excluded.model,dimensions=excluded.dimensions,version=version+1,updated_at=excluded.updated_at', kind, enabled ? 1 : 0, kind === 'rerank' ? format : null, baseUrl, model, dimensions, now());
            if (apiKey)
                this.store.run('INSERT INTO secrets VALUES(?,?) ON CONFLICT(id) DO UPDATE SET ciphertext=excluded.ciphertext', SECRET[kind], this.store.encrypt(apiKey));
            else
                this.store.run('DELETE FROM secrets WHERE id=?', SECRET[kind]);
            this.changed(kind, { enabled, model, ...(kind === 'rerank' ? { format } : {}) });
        });
        return this.view();
    }
    changed(kind, details) {
        // A new embedding configuration starts the background vectorization with a clean backoff.
        if (kind === 'embedding')
            this.store.run("DELETE FROM assistant_memory_steps WHERE step='embed'");
        this.store.audit('memory.retrieval.configure', 'retrieval', kind, { kind, ...details });
    }
    async test(kind, settings) {
        const restricted = this.restrictPrivateNetwork;
        const fetcher = restricted ? createPublicFetch({ allowHttp: false }) : fetch;
        const signal = AbortSignal.timeout(TEST_TIMEOUT_MS);
        try {
            if (kind === 'embedding') {
                const result = await embedTexts({ baseUrl: settings.baseUrl, model: settings.model, restrictPrivateNetwork: restricted, ...(settings.dimensions ? { dimensions: settings.dimensions } : {}), ...(settings.apiKey ? { apiKey: settings.apiKey } : {}) }, ['记忆检索连接测试'], signal, fetcher);
                if (settings.dimensions && result.vectors[0].length !== settings.dimensions)
                    throw new Error(`服务返回 ${result.vectors[0].length} 维，与填写的维度不一致`);
            }
            else {
                const result = await rerankDocuments({ format: settings.format, baseUrl: settings.baseUrl, model: settings.model, restrictPrivateNetwork: restricted, ...(settings.apiKey ? { apiKey: settings.apiKey } : {}) }, '连接测试', ['用于测试的文档一', '用于测试的文档二'], signal, fetcher);
                if (result.scores.length !== 2)
                    throw new Error('服务返回的排序结果数量不符');
            }
        }
        catch (error) {
            throw new Error('测试请求失败：' + (signal.aborted ? '连接超时' : error instanceof Error ? error.message : '未知错误'));
        }
    }
}
