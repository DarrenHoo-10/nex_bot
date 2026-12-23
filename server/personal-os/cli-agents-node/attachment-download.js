import { CLI_IMAGE_MAX_BYTES, CLI_VIDEO_MAX_BYTES, cliMediaMime, isVideoMime } from "../../../shared/cli-images.ts";
import { CLI_OSS_MEDIA_TYPE, cliOssSize, parseCliOssDownload } from "../../../shared/cli-oss.ts";
import { openCliFile, readBoundedBody } from "../cli-oss.ts";
/** The signed URL and per-file key stay in the transport. Never forward a Core
 * cookie, authorization header, or ticket to the storage endpoint. */
export async function downloadCliFile(input, maxBytes, signal, transport = fetch) {
    const grant = parseCliOssDownload(input, maxBytes);
    if (!grant)
        throw new Error("附件下载凭证无效");
    const response = await transport(grant.url, {
        headers: { "If-Match": grant.etag }, credentials: "omit", redirect: "error", signal,
    });
    if (response.status !== 200 || response.headers.get("etag") !== grant.etag) {
        await response.body?.cancel();
        throw new Error("附件对象版本不符");
    }
    const data = await readBoundedBody(response, cliOssSize(grant.size));
    return openCliFile(data, grant.fileKey, grant.size);
}
/** The caller has verified this is a ticket URL on the paired Core. An older
 * Core or an older, workspace-encrypted object responds with the bytes as usual. */
export async function downloadCliMedia(url, transport = fetch) {
    const signal = AbortSignal.timeout(30_000);
    const response = await transport(url, { headers: { Accept: CLI_OSS_MEDIA_TYPE }, redirect: "error", signal });
    let mimeType = response.headers.get("content-type")?.split(";", 1)[0].trim().toLowerCase() ?? "";
    const direct = mimeType === CLI_OSS_MEDIA_TYPE;
    if (!response.ok || (!direct && !isVideoMime(mimeType) && !["image/png", "image/jpeg", "image/webp", "image/gif"].includes(mimeType))) {
        await response.body?.cancel();
        throw new Error("无法读取媒体文件");
    }
    let bytes;
    if (direct) {
        const grant = JSON.parse((await readBoundedBody(response, 4096)).toString("utf8"));
        bytes = await downloadCliFile(grant, CLI_VIDEO_MAX_BYTES, signal, transport);
        mimeType = cliMediaMime(bytes) ?? "";
    }
    else {
        bytes = await readBoundedBody(response, isVideoMime(mimeType) ? CLI_VIDEO_MAX_BYTES : CLI_IMAGE_MAX_BYTES);
    }
    const isVideo = isVideoMime(mimeType);
    if (!bytes.length || !mimeType || (!isVideo && bytes.length > CLI_IMAGE_MAX_BYTES))
        throw new Error("媒体文件无效");
    return { bytes, mimeType, isVideo };
}
