/** 官方 SDK 的扫码注册。动态加载，避免未使用飞书时载入 SDK。 */
export const sdkRegisterApp = async (options) => {
    const Lark = await import("@larksuiteoapi/node-sdk");
    return Lark.registerApp(options);
};
/** The SDK invokes v2 handlers with the event body; fixture/webhook callers may supply the envelope. */
export function normalizeFeishuEvent(raw) {
    const value = raw && typeof raw === "object" ? raw : {};
    const nested = value.event;
    return nested && typeof nested === "object" ? nested : value;
}
/** 真实传输：官方 SDK 长连接（WSClient）。SDK 自带断线重连；进程内只持有一个连接。 */
export const wsTransportFactory = async (app, handlers) => {
    const Lark = await import("@larksuiteoapi/node-sdk");
    const dispatcher = new Lark.EventDispatcher({}).register({
        "im.message.receive_v1": (data) => handlers.onMessage(normalizeFeishuEvent(data)),
        "card.action.trigger": (data) => handlers.onCardAction(normalizeFeishuEvent(data)),
    });
    const client = new Lark.WSClient({ appId: app.appId, appSecret: app.appSecret, domain: app.brand === "lark" ? Lark.Domain.Lark : Lark.Domain.Feishu, loggerLevel: Lark.LoggerLevel.error });
    await client.start({ eventDispatcher: dispatcher });
    return { close: async () => { client.close(); } };
};
