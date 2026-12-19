import { createHash, createHmac } from 'node:crypto';
import { readBoundedBody } from "./cli-oss.ts";
import { CHAT_ARCHIVE_MAX_BYTES } from '../../shared/chat-attachments.ts';

export interface AttachmentDirectUpload {
  readonly origin: string;
  form(key: string, bytes: number, expiresAt: number): Record<string, string>;
  prefix(key: string, bytes: number, total: number): Promise<{ data: Buffer; etag: string }>;
  write(key: string, data: Buffer): Promise<string>;
  signedGet(key: string): string;
  read(key: string, maxBytes: number, etag: string): Promise<Buffer>;
}

export interface AttachmentObjects {
  readonly directUpload?: AttachmentDirectUpload;
  put(key: string, ciphertext: string): Promise<void>;
  get(key: string): Promise<string>;
  digest?(key: string): Promise<string>;
  delete?(key: string): Promise<void>;
}
// The store encrypts a base64 payload and base64-encodes the authenticated ciphertext.
const limit = Math.ceil((Math.ceil(CHAT_ARCHIVE_MAX_BYTES / 3) * 4 + 28) / 3) * 4;

const objectPath = /^nexbot\/attachments\/v1\/[a-f0-9]{64}\/[a-f0-9-]+\.enc$/;

/** Private encrypted objects. The upload policy and the device read URL each bind one key. */
export class OssAttachmentObjects implements AttachmentObjects {
  readonly origin: string;
  readonly directUpload?: AttachmentDirectUpload;
  constructor(readonly config: { endpoint: string; bucket: string; accessKeyId: string; accessKeySecret: string }, readonly transport: typeof fetch = fetch) {
    const endpoint = new URL(config.endpoint.includes('://') ? config.endpoint : `https://${config.endpoint}`);
    if (!/^[a-z0-9][a-z0-9-]{1,61}[a-z0-9]$/.test(config.bucket) || endpoint.protocol !== 'https:' || endpoint.username || endpoint.password || endpoint.port || endpoint.search || endpoint.hash || endpoint.pathname !== '/' || !/^(?:[a-z0-9-]+\.)?oss-[a-z0-9-]+\.aliyuncs\.com$/.test(endpoint.hostname)) throw new Error('OSS 配置无效');
    const host = endpoint.hostname.startsWith(config.bucket + '.') ? endpoint.hostname : `${config.bucket}.${endpoint.hostname}`;
    this.origin = `https://${host}`;
    if (!config.accessKeyId || !config.accessKeySecret) throw new Error('OSS 凭据缺失');
    const region = host.slice(config.bucket.length + 1).match(/^oss-([a-z]{2}-[a-z0-9-]+)\.aliyuncs\.com$/)?.[1]?.replace(/-internal$/, "");
    if (!region) return;
    const publicOrigin = this.origin.replace("-internal.aliyuncs.com", ".aliyuncs.com");
    this.directUpload = {
      origin: publicOrigin,
      form: (key, bytes, expiresAt) => this.uploadForm(region, key, bytes, expiresAt),
      signedGet: key => {
        if (!objectPath.test(key)) throw new Error("OSS 对象路径无效");
        const expires = Math.floor(Date.now() / 1000) + 300;
        const signature = createHmac("sha1", config.accessKeySecret)
          .update(`GET\n\n\n${expires}\n/${config.bucket}/${key}`).digest("base64");
        const query = new URLSearchParams({ OSSAccessKeyId: config.accessKeyId, Expires: String(expires), Signature: signature });
        return publicOrigin + "/" + key + "?" + query;
      },
      prefix: async (key, bytes, total) => {
        const range = "bytes=0-" + (bytes - 1);
        const response = await this.request("GET", key, undefined, { Range: range });
        const etag = response.headers.get("etag");
        if (!etag || !/^"[a-zA-Z0-9_-]{1,128}"$/.test(etag) || response.status !== 206 ||
            response.headers.get("content-range") !== "bytes 0-" + (bytes - 1) + "/" + total) {
          await response.body?.cancel();
          throw new Error("附件对象大小或版本不符");
        }
        return { data: await readBoundedBody(response, bytes), etag };
      },
      write: async (key, data) => {
        const response = await this.request("PUT", key, data);
        await response.body?.cancel();
        const etag = response.headers.get("etag");
        if (!response.ok || !etag || !/^"[a-zA-Z0-9_-]{1,128}"$/.test(etag)) throw new Error("附件上传校验失败");
        return etag;
      },
      read: async (key, maxBytes, etag) => {
        const response = await this.request("GET", key, undefined, { "If-Match": etag });
        if (response.headers.get("etag") !== etag) {
          await response.body?.cancel();
          throw new Error("附件对象版本不符");
        }
        return readBoundedBody(response, Math.min(limit, maxBytes));
      },
    };
  }
  /** OSS PostObject V4. Exact key and encrypted length, file must be the last multipart field. */
  private uploadForm(region: string, key: string, bytes: number, expiresAt: number) {
    if (!objectPath.test(key) || !Number.isSafeInteger(bytes) || bytes < 1 || bytes > limit) throw new Error("附件参数无效");
    const timestamp = new Date().toISOString().replace(/[:-]|\.\d{3}/g, "");
    const date = timestamp.slice(0, 8);
    const fields = {
      key,
      "x-oss-signature-version": "OSS4-HMAC-SHA256",
      "x-oss-credential": `${this.config.accessKeyId}/${date}/${region}/oss/aliyun_v4_request`,
      "x-oss-date": timestamp,
      "x-oss-object-acl": "private",
      "x-oss-forbid-overwrite": "true",
      success_action_status: "204",
    };
    const policy = Buffer.from(JSON.stringify({
      expiration: new Date(expiresAt).toISOString(),
      conditions: [
        { bucket: this.config.bucket },
        ...Object.entries(fields).map(([field, value]) => ({ [field]: value })),
        ["content-length-range", bytes, bytes],
      ],
    })).toString("base64");
    const hmac = (secret: string | Buffer, value: string) => createHmac("sha256", secret).update(value).digest();
    const dated = hmac("aliyun_v4" + this.config.accessKeySecret, date);
    const signingKey = hmac(hmac(hmac(dated, region), "oss"), "aliyun_v4_request");
    return { ...fields, policy, "x-oss-signature": hmac(signingKey, policy).toString("hex") };
  }
  static fromEnvironment(env: NodeJS.ProcessEnv = process.env) {
    if (env.NEX_ATTACHMENT_STORAGE !== 'oss') return undefined;
    return new OssAttachmentObjects({ endpoint: env.OSS_ENDPOINT ?? '', bucket: env.OSS_BUCKET ?? '', accessKeyId: env.OSS_ACCESS_KEY_ID ?? '', accessKeySecret: env.OSS_ACCESS_KEY_SECRET ?? '' });
  }
  async request(method: 'PUT' | 'GET' | 'DELETE', key: string, body?: string | Buffer, extra?: { Range: string } | { "If-Match": string }) {
    if (!objectPath.test(key)) throw new Error('OSS 对象路径无效');
    if (body !== undefined && Buffer.byteLength(body) > limit) throw new Error('附件对象过大');
    const date = new Date().toUTCString(), mime = body === undefined ? '' : 'application/octet-stream';
    const md5 = body === undefined ? '' : createHash('md5').update(body).digest('base64');
    const ossHeaders = method === 'PUT' ? { 'x-oss-forbid-overwrite': 'true', 'x-oss-object-acl': 'private' } : {};
    const canonicalHeaders = Object.entries(ossHeaders).sort(([a], [b]) => a.localeCompare(b)).map(([key, value]) => `${key}:${value}\n`).join('');
    const signature = createHmac('sha1', this.config.accessKeySecret).update(`${method}\n${md5}\n${mime}\n${date}\n${canonicalHeaders}/${this.config.bucket}/${key}`).digest('base64');
    let response: Response;
    try {
      response = await this.transport(`${this.origin}/${key}`, { method, headers: { Date: date, Authorization: `OSS ${this.config.accessKeyId}:${signature}`, ...extra, ...ossHeaders, ...(body === undefined ? {} : { 'Content-Type': mime, 'Content-MD5': md5 }) }, body: Buffer.isBuffer(body) ? new Uint8Array(body) : body, redirect: 'error', signal: AbortSignal.timeout(60000) });
    } catch { throw new Error('无法连接附件存储'); }
    if (!response.ok && !(method === 'PUT' && response.status === 409)) { await response.body?.cancel(); throw new Error(`附件存储返回 HTTP ${response.status}`); }
    return response;
  }
  async put(key: string, ciphertext: string) { const response = await this.request('PUT', key, ciphertext); await response.body?.cancel(); }
  private async *read(key: string, maxBytes = limit): AsyncGenerator<Uint8Array> {
    const response = await this.request('GET', key), reader = response.body?.getReader();
    if (!reader) throw new Error('附件存储响应为空');
    let size = 0;
    try {
      for (;;) {
        const { done, value } = await reader.read(); if (done) break;
        size += value.byteLength; if (size > Math.min(limit, maxBytes)) { await reader.cancel(); throw new Error('附件对象过大'); }
        yield value;
      }
    } finally { reader.releaseLock(); }
  }
  async get(key: string) {
    const chunks: Uint8Array[] = [];
    for await (const chunk of this.read(key)) chunks.push(chunk);
    return Buffer.concat(chunks).toString('utf8');
  }
  async digest(key: string) {
    const digest = createHash('sha256');
    for await (const chunk of this.read(key)) digest.update(chunk);
    return digest.digest('hex');
  }
  async delete(key: string) {
    const response = await this.request('DELETE', key);
    await response.body?.cancel();
  }
}
