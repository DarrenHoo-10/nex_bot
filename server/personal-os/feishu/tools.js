/** 内置飞书工具目录：通用只读/写接口，写入一律审批（destructiveHint）。 */
export const feishuTools = [
    {
        name: "feishu_read",
        description: "调用飞书开放平台只读接口（GET）。path 形如 /open-apis/docx/v1/documents/{document_id}/raw_content；params 为查询参数；as=user 表示以主人身份调用（需要主人已完成授权）。读取消息图片时传 path=/open-apis/im/v1/messages/{message_id}/resources/{image_key}、params={type:'image'}，会自动保存为附件并返回 attachmentId、url 与图片内容，可直接用于 todo.save(attachmentIds) 或 cli.send(attachmentIds)。",
        inputSchema: {
            type: "object",
            properties: { path: { type: "string" }, params: { type: "object", additionalProperties: true }, as: { type: "string", enum: ["bot", "user"] } },
            required: ["path"],
        },
        annotations: { readOnlyHint: true },
    },
    {
        name: "feishu_write",
        description: "调用飞书开放平台写入接口（POST/PUT），按当前有效授权执行。path 形如 /open-apis/...；body 为请求体；as=user 表示以主人身份调用。",
        inputSchema: {
            type: "object",
            properties: { path: { type: "string" }, body: { type: "object", additionalProperties: true }, as: { type: "string", enum: ["bot", "user"] } },
            required: ["path"],
        },
        annotations: { readOnlyHint: false, destructiveHint: true },
    },
    {
        name: "feishu_delivery",
        description: "查看、创建、修改或暂停本人的飞书目的地订阅；只投递明确选择的内容类型，不改变普通话题问答。修改已有订阅时先读取 version。",
        inputSchema: { type: "object", properties: { operation: { type: "string", enum: ["list", "upsert"] }, appId: { type: "string" }, chatId: { type: "string" }, instanceId: { type: "string" }, kinds: { type: "array", items: { type: "string" } }, scenarios: { type: "array", items: { type: "string" } }, audience: { type: "string", enum: ["private", "public"] }, enabled: { type: "boolean" }, version: { type: "integer" } }, required: ["operation"] },
        annotations: { readOnlyHint: false },
    },
    {
        name: "feishu_send",
        description: "在当前飞书会话发送消息（限定当前会话，免审批）。普通回复省略 format，自动识别纯文本和 Markdown。format='post' 渲染 Markdown，format='text' 原样发送；复杂分析、汇报、汇总或长结构化内容才用 format='card'。传 reply_to（某条 message_id）可引用回复该消息；不传则直接往群里单独发消息。传 mentions 可 @ 群成员（填姓名或 open_id）。调用后本轮不再自动重发最终文本。",
        inputSchema: {
            type: "object",
            properties: {
                content: { type: "string" },
                format: { type: "string", enum: ["text", "post", "card"] },
                reply_to: { type: "string" },
                mentions: { type: "array", items: { type: "string" } },
                reply_in_thread: { type: "boolean" },
            },
            required: ["content"],
        },
        annotations: { readOnlyHint: false },
    },
    {
        name: "feishu_react",
        description: "给当前飞书会话的某条消息添加表情反应（如 THUMBSUP、ClownFace、JIAYI、LAUGH、HEART、APPLAUSE、OK、DONE）。不传 message_id 时默认对当前触发消息点表情。调用后本轮不再自动重发最终文本。",
        inputSchema: {
            type: "object",
            properties: {
                emoji_type: { type: "string" },
                message_id: { type: "string" },
            },
            required: ["emoji_type"],
        },
        annotations: { readOnlyHint: false },
    },
    {
        name: "feishu_sticker",
        description: "从全局表情包库中按名称或标签挑一张发到当前飞书会话（优先原生表情包，失败自动转图片）。传 reply_to 引用某条消息回复，不传则单独发到群里。调用后本轮不再自动重发最终文本。",
        inputSchema: {
            type: "object",
            properties: {
                query: { type: "string" },
                sticker_id: { type: "string" },
                reply_to: { type: "string" },
            },
        },
        annotations: { readOnlyHint: false },
    },
    {
        name: "feishu_silence",
        description: "显式决定本次在飞书保持沉默、不发任何消息（例如插科打诨触发但觉得没好梗时）。调用后本轮不会向飞书发送任何回复。",
        inputSchema: {
            type: "object",
            properties: {
                reason: { type: "string" },
            },
        },
        annotations: { readOnlyHint: true },
    },
    {
        name: "feishu_sticker_manage",
        description: "管理全局飞书表情包库（查看列表、修改名称/标签/适用场景、删除；仅限主人私聊或 NexBot 内操作）。",
        inputSchema: {
            type: "object",
            properties: {
                operation: { type: "string", enum: ["list", "update", "delete"] },
                sticker_id: { type: "string" },
                name: { type: "string" },
                tags: { type: "array", items: { type: "string" } },
                usage_hint: { type: "string" },
            },
            required: ["operation"],
        },
        annotations: { readOnlyHint: false },
    },
    {
        name: "feishu_group_config",
        description: "动态查看或调整飞书群聊触发规则与 Jev 门禁参数（别名、阈值、上下文条数、停用词、互动风格、观察模式和近期回应记录），修改实时生效无需重启。仅限主人私聊或 NexBot 内操作。",
        inputSchema: {
            type: "object",
            properties: {
                operation: { type: "string", enum: ["get", "update_group", "update_defaults", "decisions"] },
                chat_id: { type: "string" },
                trigger: { type: "string", enum: ["always", "topic", "ambient", "never", "jev"] },
                reply_in_thread: { type: "boolean" },
                context: { type: "string" },
                jev_config: { type: "object", additionalProperties: true, properties: { interactionStyle: { type: "string", enum: ["quiet", "natural", "lively"] }, observeSocial: { type: "boolean", description: "仅记录自动点赞和表情包建议，文字求助照常处理" } } },
                limit: { type: "integer" },
            },
            required: ["operation"],
        },
        annotations: { readOnlyHint: false },
    },
    {
        name: "feishu_group_memory",
        description: "查看、开放或撤回飞书群可以使用的记忆文档：开放后本群的回复立刻能用上，撤回后立刻停用。先用 list 查群和已开放的文档，用 memory.search 查文档标识。开放需要主人点一次确认卡，之后一直有效，直到撤回；仅限主人私聊或 NexBot 内操作。",
        inputSchema: {
            type: "object",
            properties: {
                operation: { type: "string", enum: ["list", "share", "unshare"] },
                document_id: { type: "string" },
                chat_id: { type: "string" },
            },
            required: ["operation"],
        },
        annotations: { readOnlyHint: false },
    },
];
export const feishuToolNames = feishuTools.map((tool) => tool.name);
const pathPattern = /^\/open-apis\/[\w./{}:-]+$/;
const toolMethods = { feishu_read: ["GET"], feishu_write: ["POST", "PUT"] };
/** 校验工具调用参数，返回规范化后的请求。 */
export function parseToolCall(tool, parameters) {
    const methods = toolMethods[tool];
    if (!methods)
        throw new Error("未知工具");
    const rawPath = typeof parameters.path === "string" ? parameters.path.trim() : "";
    if (!rawPath || !pathPattern.test(rawPath))
        throw new Error("path 必须以 /open-apis/ 开头，只能包含字母数字与 ./{}:-");
    if (rawPath.includes("?") || rawPath.includes("#"))
        throw new Error("查询参数请放在 params 里");
    const body = parameters.body;
    if (body !== undefined && (typeof body !== "object" || body === null || Array.isArray(body)))
        throw new Error("body 必须是对象");
    if (body !== undefined && JSON.stringify(body).length > 64_000)
        throw new Error("body 过大（上限 64KB）");
    const query = parameters.params && typeof parameters.params === "object" && !Array.isArray(parameters.params) ? parameters.params : {};
    const as = parameters.as === "user" ? "user" : "bot";
    const method = methods[0];
    return { method, path: rawPath, ...(method === "GET" ? {} : { body: body ?? {} }), query, as };
}
export function queryString(query) {
    const parts = Object.entries(query).filter(([, value]) => value !== undefined && value !== null && value !== "").map(([key, value]) => `${encodeURIComponent(key)}=${encodeURIComponent(String(value))}`);
    return parts.length ? `?${parts.join("&")}` : "";
}
