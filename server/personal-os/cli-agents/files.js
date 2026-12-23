// NexAgent file viewer and HTML page previews. Files live on the computer that
// runs the session; every read goes to its executor through the `file` op.
//
// A page preview is served from Core's origin under a capability path
// `/api/cli-agents/site/<token>/…`. The response carries a CSP `sandbox` without
// `allow-same-origin`, so the page (and anything it loads) runs as an opaque
// origin: it cannot read Core's cookies, storage or APIs even when opened on its
// own. Its own subresources carry no cookie (the login cookie is SameSite=Strict),
// so the token alone authorizes them; it is bound to the login session, the
// Agent session and one folder, and expires.
import { randomBytes } from "node:crypto";
import { statSync } from "node:fs";
import { CLI_FILE_MAX_BYTES, parseCliKey } from "../../../shared/cli-agents.ts";
import { chatFileFormat } from "../../../shared/chat-file-formats.ts";
import { CLI_FILE_HIGHLIGHT_CHARS, CLI_FILE_VIEW_BYTES, fileFolder, fileKind, fileMime, fileName, hasRenderedSource, relativeInside, } from "../../../shared/cli-files.ts";
import { decodeText } from "../file-preview.ts";
import { highlightFileSource } from "../file-syntax.ts";
import { CliOpError } from "./hub.ts";
const SITE_IDLE_MS = 20 * 60_000;
const SITE_MAX_AGE_MS = 2 * 60 * 60_000;
const SITES_PER_SESSION = 40;
export const SITE_PREFIX = "/api/cli-agents/site/";
/** Headers of every page-preview response: an opaque-origin sandbox that may load CDN resources. */
export const SITE_CSP = [
    "sandbox allow-scripts allow-forms allow-modals",
    "default-src 'self' https: data: blob:",
    "script-src 'self' 'unsafe-inline' 'unsafe-eval' https: data: blob:",
    "style-src 'self' 'unsafe-inline' https: data:",
    "img-src 'self' https: data: blob:",
    "font-src 'self' https: data:",
    "media-src 'self' https: data: blob:",
    "connect-src 'self' https: data: blob:",
    "worker-src 'self' blob:",
    "frame-src 'self' https: data: blob:",
    "form-action 'none'",
    "base-uri 'self'",
    "frame-ancestors 'self'",
].join("; ");
/** Raw downloads and images: never run as a page on Core's origin (an SVG could carry script). */
const RAW_CSP = "sandbox; default-src 'none'; img-src 'self' data:; media-src 'self'; style-src 'unsafe-inline'";
function errorBody(error) {
    if (error instanceof CliOpError) {
        const status = error.code === "not_found" ? 404 : error.code === "invalid" ? 400 : error.code === "too_large" ? 413 : 409;
        const message = error.message && error.message !== error.code ? error.message : status === 404 ? "文件不存在" : "无法读取文件";
        return { status, headers: { "Content-Type": "text/plain; charset=utf-8" }, body: message };
    }
    throw error;
}
export class CliFiles {
    hub;
    store;
    clock;
    hostDeviceId;
    sites = new Map();
    constructor(hub, store, clock = Date.now, hostDeviceId) {
        this.hub = hub;
        this.store = store;
        this.clock = clock;
        this.hostDeviceId = hostDeviceId;
    }
    isLocalHost(key) {
        const hostId = this.hostDeviceId?.();
        return !!hostId && parseCliKey(key)?.deviceId === hostId;
    }
    /** `GET /api/cli-agents/file`: the file for the viewer. Text up to CLI_FILE_VIEW_BYTES. */
    async view(owner, key, path) {
        const kind = fileKind(path);
        const textual = kind === "text" || hasRenderedSource(kind, path);
        this.store.audit("cli.file", "cli_session", key, { sessionId: owner });
        const read = await this.hub.file(owner, key, path, { maxBytes: textual ? CLI_FILE_VIEW_BYTES : 1 });
        const name = fileName(read.path);
        const streamable = (kind === "video" || kind === "audio") && this.isLocalHost(key);
        const view = { path: read.path, name, kind, size: read.size, updatedAt: read.mtime, truncated: textual && read.truncated, ...(streamable ? { streamable: true } : {}) };
        if (!textual)
            return view;
        const bytes = Buffer.from(read.data, "base64");
        const content = decodeText(bytes, read.truncated);
        if (content.includes("\0"))
            return { ...view, kind: "binary", truncated: false };
        const format = chatFileFormat(name);
        return {
            ...view,
            content,
            ...(format ? { format: format.label } : {}),
            ...(format && content.length <= CLI_FILE_HIGHLIGHT_CHARS ? { highlights: highlightFileSource(format.syntax, content) } : {}),
        };
    }
    /** Resolves a local video/audio file on Core's own host for Range streaming without the 8 MB RPC cap. */
    async localMedia(owner, key, path) {
        if (!this.isLocalHost(key))
            return null;
        const kind = fileKind(path);
        if (kind !== "video" && kind !== "audio")
            return null;
        const read = await this.hub.file(owner, key, path, { maxBytes: 1 });
        const stat = statSync(read.path);
        if (!stat.isFile())
            return null;
        const name = fileName(read.path);
        const actualKind = fileKind(name);
        if (actualKind !== "video" && actualKind !== "audio")
            return null;
        return { name, origin: read.path, size: stat.size, mime: fileMime(name) };
    }
    /** `GET /api/cli-agents/file/raw`: the bytes, for images, video and downloads. */
    async raw(owner, key, path, download) {
        try {
            const read = await this.hub.file(owner, key, path, { maxBytes: CLI_FILE_MAX_BYTES });
            if (read.truncated)
                return { status: 413, headers: { "Content-Type": "text/plain; charset=utf-8" }, body: "文件超过 8 MB，请在电脑上打开" };
            const name = fileName(read.path);
            const headers = {
                "Content-Type": download ? "application/octet-stream" : fileMime(name),
                "Content-Security-Policy": RAW_CSP,
                "Cache-Control": "private, no-store",
            };
            headers["Content-Disposition"] = `${download ? "attachment" : "inline"}; filename*=UTF-8''${encodeURIComponent(name)}`;
            return { status: 200, headers, body: Buffer.from(read.data, "base64") };
        }
        catch (error) {
            return errorBody(error);
        }
    }
    /** `POST /api/cli-agents/file/site`: a page preview address for an HTML file. Its folder is the
     * session's folder when the page lies inside it, so `../assets/x.css` still loads; otherwise
     * the page's own folder. */
    async site(owner, key, path) {
        if (fileKind(path) !== "html")
            throw new CliOpError("invalid", "只能预览 HTML 文件");
        this.store.audit("cli.file.site", "cli_session", key, { sessionId: owner });
        const read = await this.hub.file(owner, key, path, { maxBytes: 1 });
        const cwd = this.hub.session(key)?.cwd ?? "";
        const inCwd = cwd ? relativeInside(cwd, read.path) : undefined;
        const root = inCwd !== undefined && inCwd !== "" ? cwd : fileFolder(read.path);
        const relative = relativeInside(root, read.path);
        if (!root || !relative)
            throw new CliOpError("invalid", "无法预览这个文件");
        this.prune();
        const mine = [...this.sites.entries()].filter(([, site]) => site.owner === owner).sort((a, b) => a[1].used - b[1].used);
        for (const [token] of mine.slice(0, Math.max(0, mine.length - SITES_PER_SESSION + 1)))
            this.sites.delete(token);
        const token = randomBytes(32).toString("base64url");
        const now = this.clock();
        this.sites.set(token, { owner, key, root, created: now, used: now });
        return { url: SITE_PREFIX + token + "/" + relative.split("/").map(encodeURIComponent).join("/"), path: read.path };
    }
    /** True when this workspace issued the active capability token in a site preview path. */
    ownsSite(pathname) {
        if (!pathname.startsWith(SITE_PREFIX))
            return false;
        const rest = pathname.slice(SITE_PREFIX.length);
        const slash = rest.indexOf("/");
        const token = slash < 0 ? rest : rest.slice(0, slash);
        if (!token)
            return false;
        this.prune();
        return this.sites.has(token);
    }
    /** `GET /api/cli-agents/site/<token>/<path>`: a file of a previewed page. No cookie; the token is the credential. */
    async serveSite(pathname) {
        const notFound = { status: 404, headers: { "Content-Type": "text/plain; charset=utf-8", "Cache-Control": "no-store" }, body: "Not found" };
        if (!pathname.startsWith(SITE_PREFIX))
            return notFound;
        const rest = pathname.slice(SITE_PREFIX.length);
        const slash = rest.indexOf("/");
        const token = slash < 0 ? rest : rest.slice(0, slash);
        this.prune();
        const site = this.sites.get(token);
        if (!site || slash < 0)
            return notFound;
        let segments;
        try {
            segments = rest.slice(slash + 1).split("/").map((segment) => decodeURIComponent(segment));
        }
        catch {
            return notFound;
        }
        if (segments.at(-1) === "")
            segments[segments.length - 1] = "index.html";
        if (segments.some((segment) => !segment || segment === "." || segment === ".." || /[\\/\0:]/.test(segment)))
            return notFound;
        site.used = this.clock();
        const windows = /^[A-Za-z]:/.test(site.root) || site.root.includes("\\");
        const separator = windows ? "\\" : "/";
        const target = site.root.replace(/[\\/]+$/, "") + separator + segments.join(separator);
        try {
            const read = await this.hub.file(site.owner, site.key, target, { root: site.root, maxBytes: CLI_FILE_MAX_BYTES });
            if (read.truncated)
                return { status: 413, headers: { "Content-Type": "text/plain; charset=utf-8" }, body: "File too large" };
            return {
                status: 200,
                headers: {
                    "Content-Type": fileMime(read.path),
                    "Content-Security-Policy": SITE_CSP,
                    "Access-Control-Allow-Origin": "*",
                    "Cross-Origin-Resource-Policy": "cross-origin",
                    "Cache-Control": "no-store",
                    "Referrer-Policy": "no-referrer",
                },
                body: Buffer.from(read.data, "base64"),
            };
        }
        catch (error) {
            const failed = errorBody(error);
            return { ...failed, headers: { ...failed.headers, "Cache-Control": "no-store" } };
        }
    }
    /** Logging out or revoking a client ends its page previews. */
    closeSession(owner) {
        for (const [token, site] of this.sites)
            if (site.owner === owner)
                this.sites.delete(token);
    }
    prune() {
        const now = this.clock();
        for (const [token, site] of this.sites) {
            if (now - site.used > SITE_IDLE_MS || now - site.created > SITE_MAX_AGE_MS)
                this.sites.delete(token);
        }
    }
}
/** The session key a file request names, or undefined. */
export function fileSessionKey(value) {
    return value && parseCliKey(value) ? value : undefined;
}
