import { CHAT_ARCHIVE_PART_BYTES } from "../../shared/chat-attachments.ts";
const bodies = new WeakMap();
/** The hosted dispatcher and selected Core consume exactly the same bounded body. */
export function requestBody(request) {
    let pending = bodies.get(request);
    if (!pending) {
        pending = (async () => {
            let size = 0;
            const buffers = [];
            for await (const raw of request) {
                const buffer = Buffer.from(raw);
                size += buffer.length;
                const route = request.url?.split("?")[0];
                const limit = route === "/api/attachments/archive"
                    ? Math.ceil(CHAT_ARCHIVE_PART_BYTES / 3) * 4 + 2048
                    : route === "/api/groups/upload" || route === "/api/attachments" || route === "/api/feishu/stickers/import"
                        ? 36_000_000
                        : route === "/api/bots/avatars" || route === "/api/feishu/stickers/create"
                            ? 15_000_000
                            : 256_000;
                if (size > limit)
                    throw new Error(route === "/api/bots/avatars" || route === "/api/feishu/stickers/create" ? "图片不能超过 10 MB" : "请求过大");
                buffers.push(buffer);
            }
            const parsed = JSON.parse(Buffer.concat(buffers).toString("utf8"));
            if (!parsed || typeof parsed !== "object" || Array.isArray(parsed))
                throw new Error("Invalid request");
            return parsed;
        })();
        bodies.set(request, pending);
    }
    return pending;
}
