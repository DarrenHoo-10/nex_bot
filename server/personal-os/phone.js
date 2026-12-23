// The phone enforces the local app selection and verifies the visible snapshot
// again after user confirmation. Never forward arbitrary intents or shell input.
export const phoneReads = ["list_apps", "get_state", "screenshot"];
const fields = {
    list_apps: [], open_app: ["packageName"], get_state: [], screenshot: ["snapshot"],
    tap: ["snapshot", "node"], long_press: ["snapshot", "node"],
    input_text: ["snapshot", "node", "text"], scroll: ["snapshot", "node", "direction"],
    swipe: ["snapshot", "direction"], back: ["snapshot"], home: ["snapshot"],
};
export function validatePhone(args) {
    if (Object.keys(args).some(key => !["action", "deviceId", "operation", "parameters", "risk", "riskReason"].includes(key)))
        throw new Error("手机操作不接受额外参数");
    const op = args.operation;
    if (typeof op !== "string" || !Object.hasOwn(fields, op))
        throw new Error("不支持的手机操作");
    const value = args.parameters === undefined ? {} : args.parameters;
    if (!value || typeof value !== "object" || Array.isArray(value))
        throw new Error("手机操作参数无效");
    const params = value;
    const required = fields[op];
    if (Object.keys(params).some(key => !required.includes(key)) || required.some(key => !Object.hasOwn(params, key))) {
        throw new Error(required.length ? `${op} 的 parameters 需包含且仅包含 ${required.join("、")}` : `${op} 不需要 parameters`);
    }
    if (required.includes("snapshot") && (typeof params.snapshot !== "string" || !/^[0-9a-f]{16}$/.test(params.snapshot)))
        throw new Error("请先用 get_state 获取当前手机页面");
    if (required.includes("node") && (!Number.isSafeInteger(params.node) || Number(params.node) < 1 || Number(params.node) > 150))
        throw new Error("控件编号无效");
    if (op === "open_app" && (typeof params.packageName !== "string" || params.packageName.length > 200 || !/^[a-zA-Z][\w]*(?:\.[a-zA-Z][\w]*)+$/.test(params.packageName)))
        throw new Error("请使用 list_apps 返回的包名");
    if (op === "input_text" && (typeof params.text !== "string" || params.text.length > 500 || /[\p{Cc}\p{Cs}\p{Zl}\p{Zp}‪-‮⁦-⁩]/u.test(params.text)))
        throw new Error("请输入不超过 500 字的单行普通文本");
    if (op === "scroll" && params.direction !== "forward" && params.direction !== "backward")
        throw new Error("滚动方向应为 forward 或 backward");
    if (op === "swipe" && (typeof params.direction !== "string" || !["up", "down", "left", "right"].includes(params.direction)))
        throw new Error("滑动方向应为 up、down、left 或 right");
}
