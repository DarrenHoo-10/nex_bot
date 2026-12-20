import { randomUUID } from "node:crypto";
import type { BaseMessage, EventMessageWith, TemplateCard, TemplateCardEventData, WsFrame } from "@wecom/aibot-node-sdk";
import { attachmentLimit } from "../chat-files.ts";
import { assertPublicUrlSync, createPublicFetch, type HostLookup } from "../net-guard.ts";

export interface WecomAttachment { url: string; aeskey?: string; kind: "image" | "file" }
export interface WecomMessage {
  messageId: string; wecomBotId: string; chatId: string; chatType: "single" | "group";
  sender: string; reqId: string; text: string; mentioned: boolean; attachments: WecomAttachment[];
}
export type WecomCardEvent = WsFrame<EventMessageWith<TemplateCardEventData>>;
export type WecomPayload = { markdown: string } | { card: TemplateCard };
export interface WecomHandlers {
  status(connection: "idle" | "connected" | "error", error?: string): void;
  message(event: WecomMessage): Promise<void>;
  card(event: WecomCardEvent): Promise<void>;
}
export interface WecomTransport {
  connect(): void;
  close(): void;
  reply(reqId: string, payload: WecomPayload): Promise<string | null>;
  push(chatId: string, payload: WecomPayload): Promise<string | null>;
  update(reqId: string, card: TemplateCard, userid: string): Promise<void>;
  download(file: WecomAttachment): Promise<{ buffer: Buffer; filename?: string }>;
}
export type WecomTransportFactory = (botId: string, secret: string, handlers: WecomHandlers) => Promise<WecomTransport>;

const inFlight = new Map<string, number>();
const waiting: { connector: string; start(): void }[] = [];
let total = 0;

export async function withDownloadSlot<T>(connector: string, work: () => Promise<T>) {
  const acquire = () => { total++; inFlight.set(connector, (inFlight.get(connector) ?? 0) + 1); };
  if (total < 4 && (inFlight.get(connector) ?? 0) < 2) acquire();
  else await new Promise<void>(resolve => waiting.push({ connector, start() { acquire(); resolve(); } }));
  try { return await work(); }
  finally {
    total--;
    const remaining = inFlight.get(connector)! - 1;
    if (remaining) inFlight.set(connector, remaining); else inFlight.delete(connector);
    const index = waiting.findIndex(entry => (inFlight.get(entry.connector) ?? 0) < 2);
    if (index !== -1) waiting.splice(index, 1)[0].start();
  }
}

export async function downloadAttachment(file: WecomAttachment, options?: { fetcher?: typeof fetch; lookup?: HostLookup }) {
  if (!file.aeskey) throw new Error('附件缺少有效的下载信息');
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), 30_000);
  const hopFetch = options?.fetcher ?? createPublicFetch({ allowHttp: false, lookup: options?.lookup });
  try {
    let url = new URL(file.url), response: Response;
    for (let redirects = 0; ; redirects++) {
      if (url.protocol !== 'https:' || url.username || url.password || redirects > 5) throw new Error('附件下载地址无效');
      assertPublicUrlSync(url.href, { allowHttp: false });
      response = await hopFetch(url.href, { signal: controller.signal, redirect: 'manual' });
      if (![301, 302, 303, 307, 308].includes(response.status)) break;
      const location = response.headers.get('location');
      if (!location) throw new Error('附件下载地址无效');
      await response.body?.cancel();
      url = new URL(location, url);
    }
    if (!response.ok || !response.body) throw new Error('附件下载失败');
    const limit = attachmentLimit + 65536;
    if (Number(response.headers.get('content-length')) > limit) throw new Error('附件过大');
    const reader = response.body.getReader(), chunks: Uint8Array[] = [];
    let size = 0;
    try {
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        size += value.byteLength;
        if (size > limit) throw new Error('附件过大');
        chunks.push(value);
      }
    } finally { reader.releaseLock(); }
    const { decryptFile } = await import('@wecom/aibot-node-sdk');
    const buffer = decryptFile(Buffer.concat(chunks, size), file.aeskey);
    if (!buffer.length || buffer.length > attachmentLimit) throw new Error('附件大小无效');
    const disposition = response.headers.get('content-disposition') ?? '';
    const encoded = /filename\*=UTF-8''([^;\s]+)/i.exec(disposition)?.[1];
    const filename = encoded ? decodeURIComponent(encoded) : /filename="?([^";]+)"?/i.exec(disposition)?.[1];
    return { buffer, filename };
  } finally { clearTimeout(timeout); controller.abort(); }
}

export const sdkTransport: WecomTransportFactory = async (botId, secret, handlers) => {
  const { WSClient } = await import("@wecom/aibot-node-sdk");
  // The SDK's default debug logger includes complete callback bodies and attachment keys.
  const quiet = () => {};
  const client = new WSClient({ botId, secret, maxReconnectAttempts: -1, logger: { debug: quiet, info: quiet, warn: quiet, error: quiet } });
  let replaced = false;
  let lastError: string | undefined;
  client.on("authenticated", () => { lastError = undefined; handlers.status("connected"); });
  client.on("event.disconnected_event", () => { replaced = true; lastError = "此机器人已在其他位置连接"; });
  client.on("disconnected", () => {
    if (replaced || lastError) handlers.status("error", lastError ?? "此机器人已在其他位置连接");
    else handlers.status("idle");
  });
  client.on("reconnecting", () => {
    if (replaced || lastError) handlers.status("error", lastError ?? "此机器人已在其他位置连接");
    else handlers.status("idle");
  });
  client.on("error", () => {
    lastError = "企业微信连接失败，请检查 BotID、Secret 和网络";
    handlers.status("error", lastError);
  });
  const receive = (body: BaseMessage, reqId: string, content: string, attachments: WecomAttachment[]) => {
    // WeCom only delivers group message callbacks for interactions addressing this bot.
    void handlers.message({ wecomBotId: body.aibotid, messageId: body.msgid, chatType: body.chattype,
      chatId: body.chattype === "single" ? body.from.userid : body.chatid ?? "", sender: body.from.userid,
      reqId, text: content, mentioned: body.chattype === "group", attachments });
  };
  client.on("message.text", ({ body, headers }) => { if (body) receive(body, headers.req_id, body.text.content, []); });
  client.on("message.image", ({ body, headers }) => { if (body) receive(body, headers.req_id, "", [{ ...body.image, kind: "image" }]); });
  client.on("message.file", ({ body, headers }) => { if (body) receive(body, headers.req_id, "", [{ ...body.file, kind: "file" }]); });
  client.on("message.mixed", ({ body, headers }) => {
    if (!body) return;
    const parts = body.mixed.msg_item;
    receive(body, headers.req_id, parts.flatMap(p => p.msgtype === "text" && p.text ? [p.text.content] : []).join("\n"),
      parts.flatMap(p => p.msgtype === "image" && p.image ? [{ ...p.image, kind: "image" as const }] : []));
  });
  client.on("event.template_card_event", frame => { void handlers.card(frame); });
  const frame = (reqId: string) => ({ headers: { req_id: reqId } });
  // Some successful ACKs contain only headers. Their req_id is not a message ID.
  const receipt = ({ body }: WsFrame<unknown>) => body && typeof body === "object" && "msgid" in body && typeof body.msgid === "string" ? body.msgid : null;
  return {
    connect() { client.connect(); },
    close() { client.disconnect(); client.removeAllListeners(); },
    async reply(reqId, payload) {
      const ack = "card" in payload ? await client.replyTemplateCard(frame(reqId), payload.card)
        : await client.replyStream(frame(reqId), randomUUID(), payload.markdown, true);
      return receipt(ack);
    },
    async push(chatId, payload) {
      return receipt(await client.sendMessage(chatId, "card" in payload ? { msgtype: "template_card", template_card: payload.card }
        : { msgtype: "markdown", markdown: { content: payload.markdown } }));
    },
    async update(reqId, card, userid) { await client.updateTemplateCard(frame(reqId), card, [userid]); },
    download: downloadAttachment,
  };
};
