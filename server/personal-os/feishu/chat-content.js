import { fromMarkdown } from "mdast-util-from-markdown";
import { gfmFromMarkdown } from "mdast-util-gfm";
import { gfm } from "micromark-extension-gfm";
const markdownOptions = { extensions: [gfm()], mdastExtensions: [gfmFromMarkdown()] };
const maxReplyLength = 5 * 3500;
const truncated = "\n（内容过长已截断，请在 NexBot 查看完整回复）";
/** Detect actual formatting, leaving e.g. file_names, arithmetic and escaped markers alone. */
export function chatFormat(text, requested) {
    if (requested === "card" || requested === "post" || requested === "text")
        return requested;
    const source = text.slice(0, maxReplyLength);
    let document;
    try {
        document = fromMarkdown(source, markdownOptions);
    }
    catch {
        return "text";
    } // A parser failure must not block the reply queue.
    const formatted = document.children.some((block) => {
        switch (block.type) {
            case "heading": return source[block.position?.start.offset ?? 0] === "#";
            case "code": return /^(?:`{3,}|~{3,})/.test(source.slice(block.position?.start.offset ?? 0));
            case "blockquote":
            case "list":
            case "table":
            case "thematicBreak": return true;
            case "paragraph": return block.children.some((node) => node.type !== "text" && node.type !== "html");
            default: return false;
        }
    });
    return formatted ? "post" : "text";
}
export function chatPayload(text, format) {
    // Feishu requires md to occupy a paragraph of its own. Keep internal newlines
    // and inline <at> markup in the same node for lists, tables and fenced code.
    const body = format === "post" ? { zh_cn: { content: [[{ tag: "md", text }]] } } : { text };
    return { msgType: format, content: JSON.stringify(body) };
}
function safeBoundary(text, end) {
    return /[\uD800-\uDBFF]/.test(text[end - 1]) ? end - 1 : end;
}
/** Reserve room for the request envelope inside Feishu's 30 KB rich text limit. */
export function postFits(content) {
    return Buffer.byteLength(JSON.stringify(content)) <= 28_000;
}
/** Prefer one post, so blocks spanning the old plain text boundary stay intact. */
export function markdownParts(text) {
    let rest = text.length > maxReplyLength ? text.slice(0, safeBoundary(text, maxReplyLength)) + truncated : text;
    const parts = [];
    let fence = "";
    let prefix = "";
    while (!postFits(chatPayload(prefix + rest, "post").content)) {
        const newline = rest.lastIndexOf("\n", 3799);
        const end = newline >= 3499 ? newline + 1 : safeBoundary(rest, 3800);
        const part = rest.slice(0, end);
        for (const match of part.matchAll(/^ {0,3}(`{3,}|~{3,})([^\r\n]*)/gm)) {
            const [, marker, info] = match;
            if (fence) {
                if (marker.startsWith(fence) && !info.trim())
                    fence = "";
            }
            else if (marker.length <= 64)
                fence = marker;
        }
        parts.push(prefix + part + (fence ? "\n" + fence : ""));
        prefix = fence ? fence + "\n" : "";
        rest = rest.slice(end);
    }
    parts.push(prefix + rest);
    return parts;
}
