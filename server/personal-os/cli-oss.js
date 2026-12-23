import { createCipheriv, createDecipheriv, randomBytes } from "node:crypto";
import { CLI_OSS_PREFIX_BYTES, CLI_OSS_RECORD_OVERHEAD, cliOssSize } from "../../shared/cli-oss.ts";
function seal(bytes, key) {
    const nonce = randomBytes(12);
    const cipher = createCipheriv("aes-256-gcm", key, nonce);
    return Buffer.concat([nonce, cipher.update(bytes), cipher.final(), cipher.getAuthTag()]);
}
export function sealCliFile(bytes, key) {
    if (bytes.length <= CLI_OSS_PREFIX_BYTES)
        return seal(bytes, key);
    return Buffer.concat([seal(bytes.subarray(0, CLI_OSS_PREFIX_BYTES), key), seal(bytes.subarray(CLI_OSS_PREFIX_BYTES), key)]);
}
function open(data, key) {
    const decipher = createDecipheriv("aes-256-gcm", key, data.subarray(0, 12));
    decipher.setAuthTag(data.subarray(-16));
    return Buffer.concat([decipher.update(data.subarray(12, -16)), decipher.final()]);
}
export function openCliFile(data, fileKey, size) {
    if (data.length !== cliOssSize(size))
        throw new Error("附件大小不符");
    const key = Buffer.from(fileKey, "base64");
    if (size <= CLI_OSS_PREFIX_BYTES)
        return open(data, key);
    const offset = CLI_OSS_PREFIX_BYTES + CLI_OSS_RECORD_OVERHEAD;
    return Buffer.concat([open(data.subarray(0, offset), key), open(data.subarray(offset), key)]);
}
export async function readBoundedBody(response, limit) {
    const reader = response.body?.getReader();
    if (!reader)
        throw new Error("附件响应为空");
    const chunks = [];
    let size = 0;
    try {
        for (;;) {
            const { done, value } = await reader.read();
            if (done)
                break;
            size += value.byteLength;
            if (size > limit) {
                await reader.cancel();
                throw new Error("附件过大");
            }
            chunks.push(value);
        }
    }
    finally {
        reader.releaseLock();
    }
    return Buffer.concat(chunks, size);
}
