/** Independently authenticated prefix: Core can check the actual file type and
 * object size without downloading the payload. All clients use the same layout. */
export const CLI_OSS_UPLOAD_THRESHOLD = 1024 * 1024;
export const CLI_OSS_PREFIX_BYTES = 4096;
export const CLI_OSS_RECORD_OVERHEAD = 12 + 16; // nonce + AES-GCM tag
export const cliOssSize = (size: number) => size + CLI_OSS_RECORD_OVERHEAD * (size > CLI_OSS_PREFIX_BYTES ? 2 : 1);
export const CLI_OSS_MEDIA_TYPE = "application/vnd.nexbot.oss-download+json";

export interface CliOssDownload {
  url: string;
  size: number;
  fileKey: string;
  etag: string;
}

export function isCliOssObject(value: unknown): value is string {
  return typeof value === "string" && /^https:\/\/[a-z0-9-]+\.oss-[a-z0-9-]+\.aliyuncs\.com\/nexbot\/attachments\/v1\/[a-f0-9]{64}\/[a-f0-9-]+\.enc$/.test(value);
}

export function parseCliOssDownload(value: unknown, limit: number): CliOssDownload | null {
  if (!value || typeof value !== "object") return null;
  const { url, size, fileKey, etag } = value as Partial<CliOssDownload>;
  if (typeof url !== "string" || url.length > 2048 || !isCliOssObject(url.split("?", 1)[0]) ||
      !/^OSSAccessKeyId=[\w%.-]+&Expires=\d+&Signature=[\w%.-]+$/.test(url.slice(url.indexOf("?") + 1)) ||
      typeof size !== "number" || !Number.isSafeInteger(size) || size < 1 || size > limit ||
      typeof fileKey !== "string" || !/^[a-zA-Z0-9+/]{43}=$/.test(fileKey) ||
      typeof etag !== "string" || !/^"[a-zA-Z0-9_-]{1,128}"$/.test(etag)) return null;
  return { url, size, fileKey, etag };
}
