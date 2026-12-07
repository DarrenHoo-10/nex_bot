/** Recognize the formats accepted by the private attachment store before moving any bytes off-device. */
export function cliImageMime(b: Uint8Array): string | undefined {
  if ([137, 80, 78, 71, 13, 10, 26, 10].every((v, i) => b[i] === v)) return "image/png";
  if (b[0] === 255 && b[1] === 216) return "image/jpeg";
  if (b[0] === 82 && b[1] === 73 && b[2] === 70 && b[3] === 70 && b[8] === 87 && b[9] === 69 && b[10] === 66 && b[11] === 80) return "image/webp";
  return undefined;
}

const NON_VIDEO_FTYP_BRANDS = new Set([
  "heic", "heix", "hevc", "hevx", "heim", "heis", "mif1", "msf1",
  "avif", "avis", "M4A ", "M4B ", "M4P ", "mp4a", "jp2 ", "jpx ", "jxl ",
]);
const MP4_VIDEO_FTYP_BRANDS = new Set([
  "isom", "iso2", "iso3", "iso4", "iso5", "iso6", "mp41", "mp42", "mp71",
  "avc1", "hvc1", "hev1", "M4V ", "M4VH", "M4VP", "3gp4", "3gp5", "3gp6",
  "3gp7", "3g2a", "dash", "msnv", "f4v ", "kddi", "mmp4", "ndas", "ndsc",
  "ndsh", "ndsm", "ndsp", "ndss", "ndxc", "ndxh", "ndxm", "ndxp", "ndxs",
]);

function ascii4(b: Uint8Array, offset: number): string {
  return String.fromCharCode(b[offset]!, b[offset + 1]!, b[offset + 2]!, b[offset + 3]!);
}

/** Recognize playable MP4, QuickTime MOV, and WebM videos from their container header bytes. */
export function cliVideoMime(b: Uint8Array): string | undefined {
  if (b.length >= 12 && b[4] === 0x66 && b[5] === 0x74 && b[6] === 0x79 && b[7] === 0x70) {
    const rawSize = ((b[0]! << 24) | (b[1]! << 16) | (b[2]! << 8) | b[3]!) >>> 0;
    const boxSize = rawSize === 0 ? Math.min(b.length, 4096) : rawSize;
    if (boxSize >= 12 && boxSize <= Math.max(b.length, 4096)) {
      const major = ascii4(b, 8);
      if (major === "qt  ") return "video/quicktime";
      if (!NON_VIDEO_FTYP_BRANDS.has(major)) {
        if (MP4_VIDEO_FTYP_BRANDS.has(major)) return "video/mp4";
        const end = Math.min(b.length, boxSize, 4096);
        let hasQuickTime = false;
        for (let offset = 16; offset + 4 <= end; offset += 4) {
          const brand = ascii4(b, offset);
          if (MP4_VIDEO_FTYP_BRANDS.has(brand)) return "video/mp4";
          if (brand === "qt  ") hasQuickTime = true;
        }
        if (hasQuickTime) return "video/quicktime";
      }
    }
  }
  if (b.length >= 12 && b[0] === 0x1a && b[1] === 0x45 && b[2] === 0xdf && b[3] === 0xa3) {
    const end = Math.min(b.length, 128);
    for (let i = 4; i + 6 <= end; i++) {
      if (b[i] === 0x42 && b[i + 1] === 0x82) {
        const searchEnd = Math.min(end, i + 10);
        for (let j = i + 2; j + 4 <= searchEnd; j++) {
          if (b[j] === 0x77 && b[j + 1] === 0x65 && b[j + 2] === 0x62 && b[j + 3] === 0x6d) return "video/webm";
        }
      }
    }
  }
  return undefined;
}

export function cliMediaMime(b: Uint8Array): string | undefined {
  return cliImageMime(b) ?? cliVideoMime(b);
}

export const CLI_IMAGE_MAX_BYTES = 5 * 1024 * 1024;
export const CLI_VIDEO_MAX_BYTES = 25 * 1024 * 1024;
export const VIDEO_EXTENSIONS = new Set(["mp4", "m4v", "webm", "mov"]);
export const PLAYABLE_VIDEO_MIMES = new Set(["video/mp4", "video/webm", "video/quicktime", "video/x-m4v"]);

export function isVideoMime(mime: string): boolean {
  return PLAYABLE_VIDEO_MIMES.has(mime.split(";", 1)[0]!.trim().toLowerCase());
}

export function videoExtension(name: string): string | null {
  const extension = /\.([a-z0-9]+)$/i.exec(name.trim())?.[1]?.toLowerCase();
  return extension && VIDEO_EXTENSIONS.has(extension) ? extension : null;
}

export function isVideoFileName(name: string): boolean {
  return videoExtension(name) !== null;
}

export function videoExtensionForMime(mime: string): string {
  const normalized = mime.split(";", 1)[0]!.trim().toLowerCase();
  if (normalized === "video/webm") return "webm";
  if (normalized === "video/quicktime") return "mov";
  return "mp4";
}

export function imageExtensionForMime(mime: string): string {
  const normalized = mime.split(";", 1)[0]!.trim().toLowerCase();
  if (normalized === "image/jpeg") return "jpg";
  if (normalized === "image/webp") return "webp";
  if (normalized === "image/gif") return "gif";
  return "png";
}

export const CLI_IMAGE_PREFIX = "/api/cli-agents/images/";
const imageId = "[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}";
export const cliImageId = (path: string) => new RegExp(`^${CLI_IMAGE_PREFIX}(${imageId})$`).exec(path)?.[1];

/** Only the exact image links emitted by NexAgent are rewritten. */
export function mapCliImageLinks(text: string, href: (id: string, original: string) => string): string {
  return text.replace(new RegExp(`(!\\[[^\\]\\n]*\\]\\()((?:https?://[^/\\s()]+)?${CLI_IMAGE_PREFIX}(${imageId})(?:\\?ticket=[0-9]+\\.[0-9a-f]{64})?)\\)`, "g"),
    (_, before: string, original: string, id: string) => before + href(id, original) + ")");
}

export function privateCliImageLinks(text: string): string {
  return text.replace(new RegExp(`https?://[^/\\s()"'<>]+${CLI_IMAGE_PREFIX}(${imageId})\\?ticket=[0-9]+\\.[0-9a-f]{64}`, "g"), CLI_IMAGE_PREFIX + "$1");
}

/** Strips signed tickets and appends the device-local media path right under each downloaded NexAgent image/video link,
 * so terminal-based CLIs (Claude Code, Codex) can read the file directly via local file tools without seeing tickets. */
export function localizeCliImageReferences(
  text: string,
  localMedia: (id: string) => { kind: "image" | "video"; path: string } | undefined,
): string {
  return text.replace(
    new RegExp(`(!\\[[^\\]\\n]*\\]\\()((?:https?://[^/\\s()]+)?${CLI_IMAGE_PREFIX}(${imageId})(?:\\?ticket=[0-9]+\\.[0-9a-f]{64})?)\\)`, "g"),
    (match, before: string, _original: string, id: string) => {
      const entry = localMedia(id);
      if (!entry) return match;
      const label = entry.kind === "video" ? "本地视频" : "本地图片";
      return `${before}${CLI_IMAGE_PREFIX}${id})\n${label}：${entry.path}`;
    },
  );
}

const LOCAL_CLI_MEDIA_HINT = new RegExp(
  `(!\\[[^\\]\\n]*\\]\\(${CLI_IMAGE_PREFIX}(${imageId})\\))\\r?\\n本地(?:图片|视频)：[^\\r\\n]*\\2\\.[a-z0-9]+`,
  "gi",
);

/** Removes the device-local path hints added by `localizeCliImageReferences` when reading transcripts back for UI display. */
export function stripLocalCliMediaHints(text: string): string {
  if (!text.includes("本地图片：") && !text.includes("本地视频：")) return text;
  return text.replace(LOCAL_CLI_MEDIA_HINT, "$1");
}

export const cliImageReference = (name: string, path: string) => `![${name.replace(/[\\[\]\\\\\r\n]/g, "_")}](${path})`;
