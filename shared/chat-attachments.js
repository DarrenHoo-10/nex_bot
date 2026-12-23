export const CHAT_ARCHIVE_MAX_BYTES = 100 * 1024 * 1024;
// Full parts end on a base64 boundary, so they can be joined without re-encoding.
export const CHAT_ARCHIVE_PART_BYTES = 6 * 1024 * 1024;
export function chatAttachmentReference(name, id) {
    const label = name.replace(/[[\]\\]/g, "_");
    return `[${label}](/api/attachments/${id})`;
}
const archiveMimes = {
    zip: "application/zip",
    rar: "application/vnd.rar",
    "7z": "application/x-7z-compressed",
    tar: "application/x-tar",
    gz: "application/gzip",
    tgz: "application/gzip",
    bz2: "application/x-bzip2",
    xz: "application/x-xz",
};
export function chatArchiveMime(name) {
    const ext = /\.([a-z0-9]+)$/i.exec(name.trim())?.[1]?.toLowerCase();
    return ext && Object.hasOwn(archiveMimes, ext) ? archiveMimes[ext] : undefined;
}
export function gifMime(bytes) {
    if (bytes.length < 13)
        return undefined;
    const header = String.fromCharCode(...bytes.subarray(0, 6));
    return header === "GIF87a" || header === "GIF89a" ? "image/gif" : undefined;
}
