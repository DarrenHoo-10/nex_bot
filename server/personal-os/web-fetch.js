import { text } from "./store.ts";
import { StreamMasker, maskText, replaceSecretTemplates } from "../../shared/secrets.ts";
import { assertPublicUrlSync, createPublicFetch } from "./net-guard.ts";
const ALLOWED_METHODS = new Set(["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"]);
const REDIRECT_STATUSES = new Set([301, 302, 303, 307, 308]);
const CROSS_ORIGIN_SAFE_HEADERS = new Set(["user-agent", "accept", "accept-language"]);
const ENTITY_HEADERS = new Set(["content-type", "content-length", "content-encoding", "content-language", "content-location", "transfer-encoding"]);
const MAX_REDIRECTS = 10;
const MAX_BYTES = 2 * 1024 * 1024;
const DEFAULT_MAX_CHARS = 30_000;
const MAX_CHARS_LIMIT = 100_000;
const TIMEOUT_MS = 30_000;
const ENTITIES = {
    amp: "&", lt: "<", gt: ">", quot: '"', apos: "'", nbsp: " ", mdash: "—", ndash: "–", hellip: "…", copy: "©",
};
function decodeEntities(value) {
    return value.replace(/&(?:#x([0-9a-fA-F]+)|#(\d+)|([a-zA-Z]+));/g, (match, hex, dec, name) => {
        if (hex) {
            const code = Number.parseInt(hex, 16);
            return Number.isFinite(code) ? String.fromCodePoint(code) : match;
        }
        if (dec) {
            const code = Number.parseInt(dec, 10);
            return Number.isFinite(code) ? String.fromCodePoint(code) : match;
        }
        return ENTITIES[String(name).toLowerCase()] ?? match;
    });
}
/** Lightweight readable-text extraction for HTML responses (zero external dependencies). */
export function htmlToReadableText(html) {
    const withoutNoise = html
        .replace(/<!--[\s\S]*?-->/g, " ")
        .replace(/<(script|style|noscript|template|svg|iframe)\b[^>]*>[\s\S]*?<\/\1>/gi, " ")
        .replace(/<(?:br|hr)\s*\/?>/gi, "\n")
        .replace(/<\/(?:p|div|section|article|main|header|footer|aside|nav|li|ul|ol|tr|table|h[1-6]|pre|blockquote|dd|dt)>/gi, "\n")
        .replace(/<(?:h[1-6]|li|tr)\b[^>]*>/gi, "\n")
        .replace(/<[^>]+>/g, " ");
    return decodeEntities(withoutNoise)
        .replace(/\r\n?/g, "\n")
        .replace(/[ \t\f\v]+/g, " ")
        .replace(/ *\n */g, "\n")
        .replace(/\n{3,}/g, "\n\n")
        .trim();
}
export function validateWebFetchArgs(args) {
    const rawUrl = text(args.url, 4096);
    let parsed;
    try {
        parsed = new URL(rawUrl);
    }
    catch {
        throw new Error("url 格式无效，请提供完整的 http:// 或 https:// 地址");
    }
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:")
        throw new Error("仅支持 http:// 或 https:// 协议");
    const method = args.method === undefined ? "GET" : text(args.method, 16).toUpperCase();
    if (!ALLOWED_METHODS.has(method))
        throw new Error(`不支持的 HTTP 方法：${method}`);
    const headers = {};
    if (args.headers !== undefined) {
        if (!args.headers || typeof args.headers !== "object" || Array.isArray(args.headers))
            throw new Error("headers 须为键值对象");
        for (const [key, value] of Object.entries(args.headers)) {
            if (!key || /[\r\n\0:]/.test(key) || typeof value !== "string" || /[\r\n\0]/.test(value))
                throw new Error(`请求头无效：${key}`);
            headers[key] = value;
        }
    }
    const body = args.body === undefined ? undefined : typeof args.body === "string" ? args.body : (() => { throw new Error("body 须为字符串"); })();
    if (body && body.length > 200_000)
        throw new Error("body 超过 200000 字符上限");
    const maxChars = args.maxChars === undefined ? DEFAULT_MAX_CHARS : Number(args.maxChars);
    if (!Number.isSafeInteger(maxChars) || maxChars < 100 || maxChars > MAX_CHARS_LIMIT)
        throw new Error(`maxChars 须为 100 到 ${MAX_CHARS_LIMIT} 之间的整数`);
    return { url: parsed.href, method, headers, body, maxChars };
}
async function readBoundedText(response, maskEntries) {
    const reader = response.body?.getReader();
    if (!reader)
        return { raw: "", byteTruncated: false, maskedCount: 0 };
    const hasMask = Boolean(maskEntries && maskEntries.length > 0);
    if (!hasMask) {
        const chunks = [];
        let size = 0;
        let byteTruncated = false;
        try {
            for (;;) {
                const { value, done } = await reader.read();
                if (done)
                    break;
                if (size + value.length > MAX_BYTES) {
                    const remaining = MAX_BYTES - size;
                    if (remaining > 0)
                        chunks.push(value.subarray(0, remaining));
                    byteTruncated = true;
                    break;
                }
                chunks.push(value);
                size += value.length;
            }
        }
        finally {
            await reader.cancel().catch(() => { });
            reader.releaseLock();
        }
        return { raw: Buffer.concat(chunks).toString("utf8"), byteTruncated, maskedCount: 0 };
    }
    const decoder = new TextDecoder("utf-8");
    const masker = new StreamMasker(maskEntries);
    let safeOut = "";
    let size = 0;
    let byteTruncated = false;
    try {
        for (;;) {
            const { value, done } = await reader.read();
            if (done)
                break;
            if (size + value.length > MAX_BYTES) {
                const remaining = MAX_BYTES - size;
                if (remaining > 0) {
                    safeOut += masker.push(decoder.decode(value.subarray(0, remaining), { stream: true }));
                }
                byteTruncated = true;
                break;
            }
            safeOut += masker.push(decoder.decode(value, { stream: true }));
            size += value.length;
        }
    }
    finally {
        await reader.cancel().catch(() => { });
        reader.releaseLock();
    }
    if (byteTruncated) {
        // Drop any uncertain buffered tail at the hard byte cap so a secret prefix cannot leak.
        masker.discard();
    }
    else {
        const finalPiece = decoder.decode();
        if (finalPiece)
            safeOut += masker.push(finalPiece);
        safeOut += masker.flush();
    }
    return { raw: safeOut, byteTruncated, maskedCount: masker.count };
}
/** Direct HTTP/HTTPS fetch executed by Core so assistants can read public web pages, GitHub Releases and APIs without needing a bound device. */
export async function webFetch(args, signal, secrets, options) {
    const { url, method, headers: rawHeaders, body: rawBody, maxChars } = validateWebFetchArgs(args);
    const allowPrivateNetwork = options?.allowPrivateNetwork === true;
    let headers = rawHeaders;
    let body = rawBody;
    const hasSecretMaterial = Boolean(secrets?.material && secrets.material.size > 0);
    if (hasSecretMaterial) {
        headers = {};
        for (const [key, value] of Object.entries(rawHeaders)) {
            const resolved = replaceSecretTemplates(value, secrets.material);
            if (/[\r\n\0]/.test(resolved))
                throw new Error(`请求头无效：${key}`);
            headers[key] = resolved;
        }
        if (rawBody !== undefined) {
            body = replaceSecretTemplates(rawBody, secrets.material);
        }
    }
    const requestHeaders = {
        "User-Agent": "NexBot/1.0",
        Accept: "text/markdown, text/plain, application/json, text/html;q=0.9, */*;q=0.8",
        ...headers,
    };
    const timeout = AbortSignal.timeout(TIMEOUT_MS);
    const combined = signal ? AbortSignal.any([signal, timeout]) : timeout;
    let response;
    let finalUrl = url;
    try {
        // Handle redirects manually on every request so private/loopback targets can never be
        // reached directly or via 3xx redirects, HTTPS never downgrades to HTTP, and cross-origin
        // redirects never leak credentials or custom headers.
        const hopFetch = options?.fetcher ?? (allowPrivateNetwork ? fetch : createPublicFetch({ allowHttp: true, lookup: options?.lookup }));
        const initialOrigin = new URL(url).origin;
        let currentUrl = url;
        let currentMethod = method;
        let currentBody = body;
        let currentHeaders = { ...requestHeaders };
        let hops = 0;
        for (;;) {
            if (!allowPrivateNetwork) {
                assertPublicUrlSync(currentUrl, { allowHttp: true });
            }
            response = await hopFetch(currentUrl, {
                method: currentMethod,
                headers: currentHeaders,
                ...(currentBody !== undefined && currentMethod !== "GET" && currentMethod !== "HEAD" ? { body: currentBody } : {}),
                redirect: "manual",
                signal: combined,
            });
            const location = response.headers.get("location");
            if (!REDIRECT_STATUSES.has(response.status) || !location) {
                finalUrl = currentUrl;
                break;
            }
            await response.body?.cancel().catch(() => { });
            const currentParsed = new URL(currentUrl);
            let nextUrl;
            try {
                nextUrl = new URL(location, currentUrl);
            }
            catch {
                throw new Error("重定向地址无效");
            }
            if (nextUrl.protocol !== "http:" && nextUrl.protocol !== "https:") {
                throw new Error(hasSecretMaterial ? "带密钥的请求不允许重定向到非 HTTP(S) 协议" : "重定向地址仅支持 http:// 或 https:// 协议");
            }
            if (currentParsed.protocol === "https:" && nextUrl.protocol === "http:") {
                throw new Error("不允许从 HTTPS 降级重定向到 HTTP");
            }
            if (hasSecretMaterial && nextUrl.origin !== initialOrigin) {
                throw new Error("带密钥的请求不允许跨源重定向");
            }
            if (!allowPrivateNetwork) {
                assertPublicUrlSync(nextUrl.href, { allowHttp: true });
            }
            hops += 1;
            if (hops > MAX_REDIRECTS) {
                throw new Error("重定向次数过多");
            }
            const convertToGet = (response.status === 303 && currentMethod !== "GET" && currentMethod !== "HEAD")
                || ((response.status === 301 || response.status === 302) && currentMethod === "POST");
            if (convertToGet) {
                currentMethod = "GET";
                currentBody = undefined;
                for (const k of Object.keys(currentHeaders)) {
                    if (ENTITY_HEADERS.has(k.toLowerCase()))
                        delete currentHeaders[k];
                }
            }
            if (!hasSecretMaterial && nextUrl.origin !== currentParsed.origin) {
                const keepContentType = currentBody !== undefined && currentMethod !== "GET" && currentMethod !== "HEAD";
                const filtered = {};
                for (const [k, v] of Object.entries(currentHeaders)) {
                    const lower = k.toLowerCase();
                    if (CROSS_ORIGIN_SAFE_HEADERS.has(lower) || (keepContentType && lower === "content-type")) {
                        filtered[k] = v;
                    }
                }
                currentHeaders = filtered;
            }
            currentUrl = nextUrl.href;
        }
    }
    catch (error) {
        if (secrets?.mask && secrets.mask.length > 0 && error instanceof Error) {
            throw new Error(maskText(error.message, secrets.mask).text);
        }
        throw error;
    }
    const maskEntries = secrets?.mask && secrets.mask.length > 0 ? secrets.mask : undefined;
    let maskedCount = 0;
    let contentType = response.headers.get("content-type") ?? "";
    let safeUrl = finalUrl;
    if (maskEntries) {
        const mUrl = maskText(safeUrl, maskEntries);
        safeUrl = mUrl.text;
        maskedCount += mUrl.count;
        const mCt = maskText(contentType, maskEntries);
        contentType = mCt.text;
        maskedCount += mCt.count;
    }
    let result;
    if (method === "HEAD") {
        result = { url: safeUrl, status: response.status, ok: response.ok, contentType, truncated: false, totalChars: 0, text: "" };
    }
    else {
        const { raw, byteTruncated, maskedCount: streamMasked } = await readBoundedText(response, maskEntries);
        maskedCount += streamMasked;
        const isHtml = /\b(?:text\/html|application\/xhtml\+xml)\b/i.test(contentType);
        let extracted = isHtml ? htmlToReadableText(raw) : raw;
        if (isHtml && maskEntries) {
            const mHtml = maskText(extracted, maskEntries);
            extracted = mHtml.text;
            maskedCount += mHtml.count;
        }
        const truncated = byteTruncated || extracted.length > maxChars;
        result = {
            url: safeUrl,
            status: response.status,
            ok: response.ok,
            contentType,
            truncated,
            totalChars: extracted.length,
            text: extracted.slice(0, maxChars),
        };
    }
    if (maskedCount > 0)
        result.masked = maskedCount;
    return result;
}
