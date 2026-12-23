import { CUSTOM_AVATAR_MAX_BYTES, userPortraits } from "../../shared/personal-appearance.ts";
import { ChatFiles, withoutAttachmentReference } from "./chat-files.ts";
import { text } from "./store.ts";
export function avatarRequest(args) {
    if (args.on !== undefined || args.animated !== undefined)
        throw new Error("头像动效自动播放，无需设置");
    if (args.name !== undefined && args.attachmentId !== undefined)
        throw new Error("请选择一种头像来源");
    if (args.name !== undefined) {
        const preset = userPortraits.find(item => args.name === item.id || args.name === item.name);
        if (!preset)
            throw new Error("请选择有效的内置头像");
        return { preset };
    }
    if (args.attachmentId !== undefined)
        return { attachmentId: text(args.attachmentId, 100) };
    throw new Error("请指定头像");
}
// Only copy an image visible in the originating chat. A URL or an avatar storage ID is never a source.
export async function prepareUserAvatar(store, taskId, botId, conversationId, args) {
    const { preset, attachmentId } = avatarRequest(args);
    const files = new ChatFiles(store);
    const request = store.get(`SELECT id,content FROM visible_agent_messages WHERE task_id=? AND bot_id=? AND conversation_id=?
    AND role='user' AND kind='message' AND source_key LIKE 'agent-input:%' ORDER BY seq DESC LIMIT 1`, taskId, botId, conversationId);
    const instruction = request && store.all("SELECT id FROM chat_attachments WHERE message_id=?", request.id)
        .reduce((content, file) => withoutAttachmentReference(content, String(file.id)), String(request.content)).trim();
    if (!instruction)
        throw new Error("请在私聊中明确说明要修改头像");
    function checkSource(id) {
        const file = files.authorize(id, botId);
        if (!store.get(`SELECT 1 FROM visible_agent_messages WHERE id=? AND bot_id=? AND conversation_id=?
        AND ((role='user' AND kind='message' AND source_key LIKE 'agent-input:%') OR (role='assistant' AND source_key LIKE 'image:%'))`, file.message_id, botId, conversationId))
            throw new Error("请选择本次对话中上传或生成的图片");
        if (Number(file.size) > CUSTOM_AVATAR_MAX_BYTES)
            throw new Error("图片不能超过 10 MB");
    }
    if (attachmentId)
        checkSource(attachmentId);
    const file = attachmentId ? await files.file(attachmentId, botId) : undefined;
    // The runtime re-checks the session and commits this change and the tool receipt together.
    return (version) => {
        let appearance;
        if (attachmentId && file) {
            checkSource(attachmentId);
            appearance = { kind: "custom", id: store.saveCustomAvatar({ data: file.bytes.toString("base64") }).id };
        }
        else if (preset)
            appearance = { kind: "preset", id: preset.id };
        else
            throw new Error("请指定头像");
        store.updateUserAvatar({ version, appearance }, botId);
        return { ok: true, name: preset?.name ?? "自定义头像" };
    };
}
