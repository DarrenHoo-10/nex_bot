import path from "node:path";
import { promisify } from "node:util";
import { brotliCompress, constants, gzip, gzipSync } from "node:zlib";

/** Core sits behind a tunnel and a relay that pass bodies through unchanged, so a phone downloads exactly what is sent here. */
export type ContentCoding = "br" | "gzip";

const TEXT_ASSETS = new Set([".html", ".js", ".mjs", ".css", ".svg", ".txt", ".json"]);
/** Below this a compressed body saves no packet. */
const MIN_BYTES = 1_400;
/** JSON is compressed on the event loop, right after it was built there; a larger body is a download, not a screen. */
const MAX_JSON_BYTES = 4_000_000;
const MAX_CACHED_BYTES = 24_000_000;

const brotli = promisify(brotliCompress), zip = promisify(gzip);

/** The codings a client accepts out of those Core produces. */
export function acceptedCodings(header: string | string[] | undefined): Set<ContentCoding> {
  const accepted = new Set<ContentCoding>();
  for (const item of String(header ?? "").toLowerCase().split(",")) {
    const [name, ...parameters] = item.split(";").map((part) => part.trim());
    const quality = parameters.find((part) => part.startsWith("q="));
    if ((name === "br" || name === "gzip") && !(quality && Number(quality.slice(2)) === 0)) accepted.add(name);
  }
  return accepted;
}

export function isCompressibleAsset(file: string, bytes: number) {
  return bytes >= MIN_BYTES && TEXT_ASSETS.has(path.extname(file).toLowerCase());
}

/** Compressed copies of the UI bundle. A release replaces the files, so size and time identify a version. */
export class AssetEncodings {
  private readonly entries = new Map<string, { body: Promise<Buffer>; bytes: number }>();
  private total = 0;

  async encode(file: string, version: string, coding: ContentCoding, body: Buffer): Promise<Buffer> {
    const key = `${coding}\0${file}\0${version}`, hit = this.entries.get(key);
    if (hit) {
      // Re-insertion keeps the map ordered by last use.
      this.entries.delete(key); this.entries.set(key, hit);
      return hit.body;
    }
    // Runs in zlib's thread pool. Concurrent first requests share one result.
    const encoded = coding === "br"
      ? brotli(body, { params: { [constants.BROTLI_PARAM_QUALITY]: 6, [constants.BROTLI_PARAM_SIZE_HINT]: body.length } })
      : zip(body, { level: 7 });
    const entry = { body: encoded, bytes: 0 };
    this.entries.set(key, entry);
    try {
      const result = await encoded;
      if (this.entries.get(key) === entry) { entry.bytes = result.length; this.total += result.length; this.trim(); }
      return result;
    } catch (error) {
      if (this.entries.get(key) === entry) this.entries.delete(key);
      throw error;
    }
  }

  private trim() {
    for (const [key, entry] of this.entries) {
      if (this.total <= MAX_CACHED_BYTES || this.entries.size <= 1) return;
      this.entries.delete(key); this.total -= entry.bytes;
    }
  }
}

/** Body and headers of a JSON answer. Level 1 already shrinks repetitive rows several times and costs less than building them. */
export function encodeJson(text: string, header: string | string[] | undefined): { body: string | Buffer; headers: Record<string, string | number> } {
  const bytes = Buffer.byteLength(text);
  if (bytes < MIN_BYTES || bytes > MAX_JSON_BYTES || !acceptedCodings(header).has("gzip")) return { body: text, headers: { "Content-Length": bytes } };
  const body = gzipSync(text, { level: 1 });
  return { body, headers: { "Content-Length": body.length, "Content-Encoding": "gzip" } };
}
