import { createHmac } from "node:crypto";
/**
 * Client updates served from the private OSS release mirror. A release script
 * uploads each installer under `nexbot/releases/<tag>/` and rewrites
 * `nexbot/releases/manifest.json`; Core reads that manifest and hands clients
 * short-lived signed download URLs, so installers download quickly in China
 * without GitHub and without exposing OSS credentials.
 */
export const updatePlatforms = ["windows", "android", "mac", "ios"];
/** The headless Linux node (`nexbot-node`). Installed and updated by its install script, never listed on the download page. */
export const linuxNodePlatforms = ["linux-x64", "linux-arm64"];
const manifestPlatforms = [...updatePlatforms, ...linuxNodePlatforms, "windows-setup"];
export const manifestKey = "nexbot/releases/manifest.json";
const releaseKey = /^nexbot\/releases\/[A-Za-z0-9._-]+\/[A-Za-z0-9._-]+$/;
const semver = /^\d+\.\d+\.\d+$/;
const tagPattern = /^[A-Za-z0-9._-]+$/;
/** OSS refuses to serve .apk/.ipa from its default domain (ApkDownloadForbidden), so Core relays these. The Linux
 * node is relayed as well: its install script only ever talks to Core. */
export const relayedPlatforms = new Set(["android", "ios", ...linuxNodePlatforms]);
/** Public download links for these platforms redirect through Core so signed OSS URLs never expire in open pages. */
export const redirectedPlatforms = new Set(["windows", "mac"]);
const installerTypes = { android: "application/vnd.android.package-archive", ios: "application/octet-stream", "linux-x64": "application/gzip", "linux-arm64": "application/gzip" };
const checkPlatforms = [...updatePlatforms, ...linuxNodePlatforms];
/** Numeric x.y.z comparison; anything malformed is never treated as newer. */
export function newerVersion(candidate, current) {
    if (!semver.test(candidate))
        return false;
    if (!semver.test(current))
        return true;
    const a = candidate.split(".").map(Number), b = current.split(".").map(Number);
    for (let index = 0; index < 3; index++)
        if (a[index] !== b[index])
            return a[index] > b[index];
    return false;
}
/** Accepts only well-formed entries, so a bad manifest can never send a client elsewhere. */
export function parseManifest(value) {
    if (!value || typeof value !== "object")
        return undefined;
    const raw = value;
    if (raw.version !== 1 || typeof raw.tag !== "string" || !raw.platforms || typeof raw.platforms !== "object")
        return undefined;
    const platforms = {};
    const notes = typeof raw.notes === "string" ? raw.notes.slice(0, 2000) : "", publishedAt = typeof raw.publishedAt === "string" ? raw.publishedAt : "";
    for (const platform of manifestPlatforms) {
        const entry = raw.platforms[platform];
        if (!entry || typeof entry !== "object")
            continue;
        const { version, file, key, size, sha256 } = entry;
        if (typeof version !== "string" || !semver.test(version) || typeof file !== "string" || typeof key !== "string" || !releaseKey.test(key) || !key.endsWith("/" + file)
            || !Number.isSafeInteger(size) || size < 1 || typeof sha256 !== "string" || !/^[a-f0-9]{64}$/.test(sha256))
            continue;
        // Entries carried over from an earlier release (written before per-entry fields existed) take their tag from the
        // key, and the manifest's notes and date only when they came from the manifest's own release.
        const keyTag = key.split("/")[2];
        const tag = typeof entry.tag === "string" && tagPattern.test(entry.tag) ? entry.tag : keyTag, own = tag === raw.tag;
        platforms[platform] = {
            version, file, key, size: size, sha256, tag,
            ...(platform === "mac" && entry.notarized === true ? { notarized: true } : {}),
            ...(platform === "ios" && typeof entry.testFlightUrl === "string" && /^https:\/\/testflight\.apple\.com\/join\/[A-Za-z0-9]+$/.test(entry.testFlightUrl) ? { testFlightUrl: entry.testFlightUrl } : {}),
            ...(platform === "ios" && typeof entry.appStoreUrl === "string" && /^https:\/\/apps\.apple\.com\/(?:[a-z]{2}\/)?app\/(?:[^/?#]+\/)?id\d+$/.test(entry.appStoreUrl) ? { appStoreUrl: entry.appStoreUrl } : {}),
            notes: typeof entry.notes === "string" ? entry.notes.slice(0, 2000) : own ? notes : "",
            publishedAt: typeof entry.publishedAt === "string" ? entry.publishedAt : own ? publishedAt : "",
        };
    }
    return { version: 1, tag: raw.tag, publishedAt, notes, platforms };
}
export class OssReleaseMirror {
    config;
    transport;
    now;
    origin;
    constructor(config, transport = fetch, now = Date.now) {
        this.config = config;
        this.transport = transport;
        this.now = now;
        const endpoint = new URL(config.endpoint.includes("://") ? config.endpoint : `https://${config.endpoint}`);
        if (!/^[a-z0-9][a-z0-9-]{1,61}[a-z0-9]$/.test(config.bucket) || endpoint.protocol !== "https:" || !/^(?:[a-z0-9-]+\.)?oss-[a-z0-9-]+\.aliyuncs\.com$/.test(endpoint.hostname))
            throw new Error("OSS 配置无效");
        if (!config.accessKeyId || !config.accessKeySecret)
            throw new Error("OSS 凭据缺失");
        this.origin = `https://${endpoint.hostname.startsWith(config.bucket + ".") ? endpoint.hostname : `${config.bucket}.${endpoint.hostname}`}`;
    }
    static fromEnvironment(env = process.env) {
        if (!env.OSS_ENDPOINT || !env.OSS_BUCKET || !env.OSS_ACCESS_KEY_ID || !env.OSS_ACCESS_KEY_SECRET)
            return undefined;
        return new OssReleaseMirror({ endpoint: env.OSS_ENDPOINT, bucket: env.OSS_BUCKET, accessKeyId: env.OSS_ACCESS_KEY_ID, accessKeySecret: env.OSS_ACCESS_KEY_SECRET });
    }
    /** A GET URL valid for `seconds`, signed with OSS query-string authentication. */
    signedUrl(key, seconds = 3600) {
        if (key !== manifestKey && !releaseKey.test(key))
            throw new Error("OSS 对象路径无效");
        const expires = Math.floor(this.now() / 1000) + seconds;
        const signature = createHmac("sha1", this.config.accessKeySecret).update(`GET\n\n\n${expires}\n/${this.config.bucket}/${key}`).digest("base64");
        return `${this.origin}/${key.split("/").map(encodeURIComponent).join("/")}?OSSAccessKeyId=${encodeURIComponent(this.config.accessKeyId)}&Expires=${expires}&Signature=${encodeURIComponent(signature)}`;
    }
    /**
     * Fetches a release object server-side; Core then streams it to the client. Uses header signing:
     * OSS rejects .apk/.ipa through query-signed URLs on its default domain even from the server.
     */
    async download(key) {
        if (!releaseKey.test(key))
            throw new Error("OSS 对象路径无效");
        const date = new Date(this.now()).toUTCString();
        const signature = createHmac("sha1", this.config.accessKeySecret).update(`GET\n\n\n${date}\n/${this.config.bucket}/${key}`).digest("base64");
        const response = await this.transport(`${this.origin}/${key.split("/").map(encodeURIComponent).join("/")}`, {
            headers: { Date: date, Authorization: `OSS ${this.config.accessKeyId}:${signature}` }, redirect: "error", signal: AbortSignal.timeout(300_000),
        });
        if (!response.ok) {
            await response.body?.cancel();
            throw new Error(`安装包返回 HTTP ${response.status}`);
        }
        return response;
    }
    async manifest() {
        const response = await this.transport(this.signedUrl(manifestKey, 120), { redirect: "error", signal: AbortSignal.timeout(8_000) });
        if (response.status === 404) {
            await response.body?.cancel();
            return undefined;
        }
        if (!response.ok) {
            await response.body?.cancel();
            throw new Error(`发布清单返回 HTTP ${response.status}`);
        }
        return parseManifest(await response.json());
    }
}
export class ClientUpdateSource {
    mirror;
    now;
    cached;
    pending;
    constructor(mirror, now = Date.now) {
        this.mirror = mirror;
        this.now = now;
    }
    /** One shared lookup every five minutes; an outage keeps the last good manifest. */
    manifest(options) {
        if (!this.mirror)
            return Promise.resolve(undefined);
        const at = this.now();
        if (!options?.force && this.cached && this.cached.until > at)
            return Promise.resolve(this.cached.value);
        this.pending ??= this.mirror.manifest()
            .then((value) => { this.cached = { value, until: at + 5 * 60_000 }; return value; })
            .catch(() => { const value = this.cached?.value; this.cached = { value, until: at + 60_000 }; return value; })
            .finally(() => { this.pending = undefined; });
        return this.pending;
    }
    /** Non-blocking read of the cached release manifest; kicks off a background refresh when empty or stale. */
    cachedManifest() {
        if (!this.mirror)
            return undefined;
        const at = this.now();
        if (!this.cached || this.cached.until <= at) {
            void this.manifest().catch(() => { });
        }
        return this.cached?.value;
    }
    /** Resolves the newest manifest entry for a device's update platform (preferring NSIS setup on Windows). */
    releaseForPlatform(manifest, platform) {
        if (!manifest || !platform)
            return undefined;
        if (platform === "windows")
            return manifest.platforms["windows-setup"] ?? manifest.platforms.windows;
        if (platform === "mac")
            return manifest.platforms.mac;
        if (platform === "linux-x64")
            return manifest.platforms["linux-x64"];
        if (platform === "linux-arm64")
            return manifest.platforms["linux-arm64"];
        return undefined;
    }
    /** The mirror URL, or a Core path for installers OSS will not serve directly. */
    url(platform, entry, origin) {
        return origin && relayedPlatforms.has(platform) ? `${origin}/api/client/installer/${platform}/${encodeURIComponent(entry.file)}` : this.mirror.signedUrl(entry.key);
    }
    /** The current installer for a relayed platform, streamed from the mirror. Undefined when `file` is not current. */
    async installer(platform, file) {
        if (!relayedPlatforms.has(platform) || !this.mirror?.download)
            return undefined;
        const entry = (await this.manifest())?.platforms[platform];
        if (!entry || entry.file !== file)
            return undefined;
        return { entry, type: installerTypes[platform], response: await this.mirror.download(entry.key) };
    }
    async check(platform, current, origin, format) {
        if (!checkPlatforms.includes(platform))
            throw new Error("不支持的平台");
        const target = platform, version = String(current).slice(0, 40);
        const manifest = await this.manifest();
        // Previously released Windows clients only accept a portable executable.
        const entry = manifest?.platforms[target === "windows" && format === "nsis" ? "windows-setup" : target];
        if (!entry || !newerVersion(entry.version, version))
            return { platform: target, current: version, available: false };
        return { platform: target, current: version, available: true, version: entry.version, file: entry.file, size: entry.size, sha256: entry.sha256, url: this.url(target, entry, origin), notes: entry.notes, tag: entry.tag, publishedAt: entry.publishedAt };
    }
    /** The entry offered on the public download page (prefers Windows Setup over Portable). */
    publicEntry(manifest, platform) {
        return platform === "windows" ? manifest.platforms["windows-setup"] ?? manifest.platforms.windows : manifest.platforms[platform];
    }
    /** A freshly signed mirror URL for a public download redirect. Undefined when the platform is not mirrored. */
    async downloadRedirect(platform) {
        if (!this.mirror || !redirectedPlatforms.has(platform))
            return undefined;
        const manifest = await this.manifest();
        const entry = manifest && this.publicEntry(manifest, platform);
        return entry ? this.mirror.signedUrl(entry.key) : undefined;
    }
    /** The newest mirrored installer per platform, for the public download page. */
    async downloads(origin) {
        const manifest = await this.manifest();
        if (!manifest)
            return undefined;
        const result = {};
        for (const platform of updatePlatforms) {
            const entry = this.publicEntry(manifest, platform);
            if (!entry)
                continue;
            const url = origin && redirectedPlatforms.has(platform) ? `${origin}/api/client/installer/${platform}/latest` : this.url(platform, entry, origin);
            result[platform] = { name: entry.file, url, size: entry.size, version: entry.version, tag: entry.tag, publishedAt: entry.publishedAt, sha256: entry.sha256,
                ...(entry.notarized ? { notarized: true } : {}),
                ...(entry.testFlightUrl ? { testFlightUrl: entry.testFlightUrl } : {}),
                ...(entry.appStoreUrl ? { appStoreUrl: entry.appStoreUrl } : {}),
            };
        }
        return result;
    }
}
