import { createServer, type Server } from "node:http";
import type { RegisterAppOptions } from "../feishu/transport.ts";

export interface FakeTransportEntry { handlers: { onMessage(event: unknown): void; onCardAction(event: unknown): Promise<unknown> } }

export function messageEvent(input: { appId?: string; messageId: string; chatId: string; chatType?: "p2p" | "group"; senderOpenId: string; senderType?: string; messageType?: string; content: string; mentions?: unknown[]; parentId?: string; rootId?: string; threadId?: string; createTime?: string }) {
  return {
    schema: "2.0",
    header: { event_id: `evt_${input.messageId}`, event_type: "im.message.receive_v1", create_time: input.createTime ?? String(Date.now()), tenant_key: "fake", app_id: input.appId ?? "cli_fake" },
    event: {
      sender: { sender_id: { union_id: "un_x", user_id: "u_x", open_id: input.senderOpenId }, sender_type: input.senderType ?? "user", tenant_key: "fake" },
      message: { message_id: input.messageId, root_id: input.rootId ?? input.parentId ?? "", parent_id: input.parentId ?? "", create_time: input.createTime ?? String(Date.now()), chat_id: input.chatId, chat_type: input.chatType ?? "p2p", ...(input.threadId ? { thread_id: input.threadId } : {}), message_type: input.messageType ?? "text", content: input.content, ...(input.mentions ? { mentions: input.mentions } : {}) },
    },
  };
}

export function cardActionEvent(input: { openId: string; value: Record<string, unknown> }) {
  return {
    schema: "2.0",
    header: { event_id: `evt_card_${Math.random().toString(36).slice(2)}`, event_type: "card.action.trigger", create_time: String(Date.now()), tenant_key: "fake", app_id: "cli_fake" },
    event: { operator: { tenant_key: "fake", user_id: "u_x", open_id: input.openId }, token: "fake", host: "", action: { tag: "button", value: input.value } },
  };
}

export interface FakeFeishu {
  origin: string;
  close(): Promise<void>;
  registerApp(options: RegisterAppOptions): Promise<{ client_id: string; client_secret: string; user_info?: { open_id?: string; tenant_brand?: string } }>;
  createTransport(app: { appId: string }, handlers: FakeTransportEntry["handlers"]): Promise<{ close(): Promise<void> }>;
  deliver(appId: string, event: unknown): void;
  card(appId: string, event: unknown): Promise<unknown>;
  sent: Array<{ path: string; targetId?: string; body: Record<string, unknown> }>;
  registrationRequests: Array<Pick<RegisterAppOptions, "appPreset" | "addons">>;
  /** 通用工具打到的 OpenAPI 调用（bot/user 身份都会记录）。 */
  apiCalls: Array<{ method: string; path: string; authorization: string; body: Record<string, unknown> }>;
  setOnlineInstances(count: number): void;
  failRegister(message: string): void;
  /** user_info 返回的 open_id（默认 ou_owner；可改成不匹配的值测试校验）。 */
  setUserOpenId(openId: string): void;
  /** 设备码轮询在前 N 次返回 authorization_pending。 */
  setPendingPolls(count: number): void;
  /** Groups the bot is in, served by the chat list and chat info endpoints. */
  setChats(chats: Array<{ chatId: string; name: string; mode?: "group" | "topic"; members?: number; avatar?: string }>): void;
  /** Messages served by GET /open-apis/im/v1/messages/:message_id. */
  setMessages(items: Array<Record<string, unknown>>): void;
  /** Binary resources served by GET /open-apis/im/v1/messages/:message_id/resources/:file_key. */
  setResource(messageId: string, fileKey: string, bytes: Buffer, mime?: string): void;
  /** App id returned by the next scan registrations, in order. */
  queueAppIds(...ids: string[]): void;
}

/** 假飞书：OpenAPI 子集 + 可注入的长连接传输。只监听 127.0.0.1。 */
export async function startFakeFeishu(): Promise<FakeFeishu> {
  const sent: FakeFeishu["sent"] = [];
  const apiCalls: FakeFeishu["apiCalls"] = [];
  const registrationRequests: FakeFeishu["registrationRequests"] = [];
  const transports = new Map<string, FakeTransportEntry>();
  let online = 0, tokenRequests = 0, userAccess = 0, polls = 0, pendingPolls = 0;
  let registerFailure = "";
  let userOpenId = "ou_owner";
  let chats: Parameters<FakeFeishu["setChats"]>[0] = [];
  const messages = new Map<string, Record<string, unknown>>();
  const resources = new Map<string, { bytes: Buffer; mime: string }>();
  const appIds: string[] = [];
  const server: Server = createServer((request, response) => { void (async () => {
    const url = new URL(request.url ?? "/", "http://fixture");
    let body = "";
    for await (const chunk of request) body += chunk;
    // 设备码授权是表单编码，其余是 JSON；解析失败时保留原文供调试。
    let payload: Record<string, unknown> = {};
    if (body) { try { payload = JSON.parse(body) as Record<string, unknown>; } catch { payload = { raw: body }; } }
    const json = (value: unknown) => { response.writeHead(200, { "Content-Type": "application/json" }); response.end(JSON.stringify(value)); };
    if (url.pathname === "/oauth/v1/device_authorization") {
      json({ device_code: "dc_1", user_code: "123456", verification_uri: `${origin}/fake-auth`, verification_uri_complete: `${origin}/fake-auth?code=123456`, expires_in: 300, interval: 1 });
      return;
    }
    if (url.pathname === "/open-apis/authen/v2/oauth/token") {
      if (payload.grant_type === "urn:ietf:params:oauth:grant-type:device_code") {
        polls += 1;
        if (polls <= pendingPolls) { json({ error: "authorization_pending" }); return; }
        userAccess += 1;
        json({ access_token: `user-access-${userAccess}`, refresh_token: `user-refresh-${userAccess}`, expires_in: 7200, refresh_token_expires_in: 604800, scope: "docx:document offline_access" });
        return;
      }
      if (payload.grant_type === "refresh_token") {
        userAccess += 1;
        json({ access_token: `user-access-${userAccess}`, refresh_token: `user-refresh-${userAccess}`, expires_in: 7200, refresh_token_expires_in: 604800, scope: "docx:document offline_access" });
        return;
      }
      json({ error: "unsupported_grant_type" });
      return;
    }
    if (url.pathname === "/open-apis/authen/v1/user_info") { json({ code: 0, data: { open_id: userOpenId, name: "主人" } }); return; }
    if (url.pathname === "/open-apis/auth/v3/tenant_access_token/internal") { tokenRequests += 1; json({ code: 0, msg: "ok", tenant_access_token: `tenant-${tokenRequests}`, expire: 7200 }); return; }
    if (url.pathname === "/open-apis/event/v1/connection") { json({ code: 0, msg: "ok", online_instance_cnt: online }); return; }
    if (url.pathname === "/open-apis/bot/v3/info") { json({ code: 0, msg: "ok", bot: { open_id: "ou_fake_bot", app_name: "假机器人", avatar_url: "https://example.invalid/bot.png", activate_status: 2 } }); return; }
    if (url.pathname === "/open-apis/im/v1/chats") {
      apiCalls.push({ method: "GET", path: url.pathname, authorization: request.headers.authorization ?? "", body: {} });
      json({ code: 0, data: { items: chats.map((c) => ({ chat_id: c.chatId, name: c.name, avatar: c.avatar })), has_more: false } });
      return;
    }
    if (/^\/fixture-avatar\/[a-z]+\.png$/.test(url.pathname)) {
      apiCalls.push({ method: "GET", path: url.pathname, authorization: request.headers.authorization ?? "", body: {} });
      const bytes = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aVm0AAAAASUVORK5CYII=", "base64");
      response.writeHead(200, { "Content-Type": "image/png", "Content-Length": bytes.length });
      response.end(bytes);
      return;
    }
    const chatInfo = /^\/open-apis\/im\/v1\/chats\/([^/]+)$/.exec(url.pathname);
    if (chatInfo && request.method === "GET") {
      const chat = chats.find((c) => c.chatId === decodeURIComponent(chatInfo[1]));
      if (!chat) { json({ code: 232011, msg: "bot not in chat" }); return; }
      json({ code: 0, data: { name: chat.name, chat_mode: chat.mode === "topic" ? "topic" : "group", group_message_type: chat.mode === "topic" ? "thread" : "chat", user_count: String(chat.members ?? 3) } });
      return;
    }
    const chatMembers = /^\/open-apis\/im\/v1\/chats\/([^/]+)\/members$/.exec(url.pathname);
    if (chatMembers && request.method === "GET") {
      json({ code: 0, data: { items: [], has_more: false } });
      return;
    }
    if (url.pathname === "/open-apis/im/v1/images" && request.method === "POST") {
      sent.push({ path: "image_upload", body: payload });
      json({ code: 0, msg: "success", data: { image_key: `img_fake_${sent.length}` } });
      return;
    }
    const reactMatch = request.method === "POST" ? /^\/open-apis\/im\/v1\/messages\/([^/]+)\/reactions$/.exec(url.pathname) : null;
    if (reactMatch) {
      const targetId = decodeURIComponent(reactMatch[1]);
      sent.push({ path: "react", targetId, body: payload });
      json({ code: 0, msg: "success", data: { reaction_id: `react_${sent.length}` } });
      return;
    }
    if (url.pathname === "/open-apis/im/v1/messages" && url.searchParams.get("receive_id_type") === "chat_id") {
      sent.push({ path: "send", body: payload });
      json({ code: 0, msg: "success", data: { message_id: `om_out_${sent.length}` } });
      return;
    }
    const replyMatch = /^\/open-apis\/im\/v1\/messages\/([^/]+)\/reply$/.exec(url.pathname);
    if (replyMatch) {
      const targetId = decodeURIComponent(replyMatch[1]);
      sent.push({ path: "reply", targetId, body: payload });
      json({ code: 0, msg: "success", data: { message_id: `om_out_${sent.length}`, ...(payload.reply_in_thread === true ? { thread_id: `omt_${targetId}` } : {}) } });
      return;
    }
    const patchMatch = request.method === "PATCH" ? /^\/open-apis\/im\/v1\/messages\/([^/]+)$/.exec(url.pathname) : null;
    if (patchMatch) {
      sent.push({ path: "patch", targetId: decodeURIComponent(patchMatch[1]), body: payload }); json({ code: 0, data: {} }); return;
    }
    const resourceMatch = request.method === "GET" ? /^\/open-apis\/im\/v1\/messages\/([^/]+)\/resources\/([^/]+)$/.exec(url.pathname) : null;
    if (resourceMatch) {
      const resourceKey = `${decodeURIComponent(resourceMatch[1])}:${decodeURIComponent(resourceMatch[2])}`;
      const media = resources.get(resourceKey);
      if (media) {
        apiCalls.push({ method: "GET", path: url.pathname, authorization: String(request.headers.authorization ?? ""), body: {} });
        response.writeHead(200, { "Content-Type": media.mime, "Content-Length": media.bytes.length });
        response.end(media.bytes);
        return;
      }
    }
    const msgMatch = request.method === "GET" ? /^\/open-apis\/im\/v1\/messages\/([^/]+)$/.exec(url.pathname) : null;
    if (msgMatch && messages.has(decodeURIComponent(msgMatch[1]))) {
      apiCalls.push({ method: "GET", path: url.pathname, authorization: String(request.headers.authorization ?? ""), body: {} });
      json({ code: 0, msg: "success", data: { items: [messages.get(decodeURIComponent(msgMatch[1]))] } });
      return;
    }
    if (url.pathname === "/open-apis/application/v7/app_avatar/upload") {
      apiCalls.push({ method: request.method!, path: url.pathname, authorization: request.headers.authorization ?? "", body: payload });
      json({ url: "https://s1-imfile.feishucdn.com/fixture-avatar.png" });
      return;
    }
    if (url.pathname.startsWith("/open-apis/")) {
      apiCalls.push({ method: request.method ?? "GET", path: url.pathname, authorization: String(request.headers.authorization ?? ""), body: payload });
      json({ code: 0, msg: "success", data: { path: url.pathname, method: request.method, ...(payload && Object.keys(payload).length ? { body: payload } : {}) } });
      return;
    }
    json({ code: 99991672, msg: "fake fixture: endpoint not implemented" });
  })().catch(() => { response.writeHead(500); response.end(); }); });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  const origin = `http://127.0.0.1:${(address as { port: number }).port}`;
  return {
    origin, sent, apiCalls,
    close: () => new Promise<void>((resolve) => server.close(() => resolve())),
    registrationRequests,
    async registerApp(options) {
      registrationRequests.push({ appPreset: options.appPreset, addons: options.addons });
      options.onQRCodeReady({ url: `${origin}/fake-qr?scan=1`, expireIn: 300 });
      if (registerFailure) throw new Error(registerFailure);
      return { client_id: appIds.shift() ?? "cli_fake", client_secret: "fake-secret", user_info: { open_id: "ou_owner", tenant_brand: "feishu" } };
    },
    async createTransport(app, handlers) {
      transports.set(app.appId, { handlers });
      return { close: async () => { transports.delete(app.appId); } };
    },
    deliver(appId, event) { transports.get(appId)?.handlers.onMessage(event); },
    card(appId, event) { return transports.get(appId)?.handlers.onCardAction(event) ?? Promise.resolve(undefined); },
    setOnlineInstances(count: number) { online = count; },
    failRegister(message: string) { registerFailure = message; },
    setUserOpenId(openId: string) { userOpenId = openId; },
    setPendingPolls(count: number) { pendingPolls = count; polls = 0; },
    setChats(next) { chats = next; },
    setMessages(items) { messages.clear(); for (const item of items) if (typeof item.message_id === "string") messages.set(item.message_id, item); },
    setResource(messageId: string, fileKey: string, bytes: Buffer, mime = "image/png") { resources.set(`${messageId}:${fileKey}`, { bytes, mime }); },
    queueAppIds(...ids) { appIds.push(...ids); },
  };
}
