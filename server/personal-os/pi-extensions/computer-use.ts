import { Type } from "typebox";
import { Check, Errors } from "typebox/value";
import type { ExtensionAPI, ExtensionFactory } from "@earendil-works/pi-coding-agent";
import { computerOperations } from "../computer.ts";
import { COMPUTER_USE_TOOL_NAME, type NexBotCoreToolBridge } from "./core-bridge.ts";

const operationSchema = Type.Union(
  computerOperations.map((operation) => Type.Literal(operation)) as [
    ReturnType<typeof Type.Literal>,
    ...Array<ReturnType<typeof Type.Literal>>,
  ],
  {
    description:
      "电脑操作名（macOS 默认 NexComputer，其他平台 cua-driver，操作名一致）。常用：tools、check_permissions、list_apps、list_windows、launch_app、get_window_state、get_desktop_state、click、double_click、right_click、type_text、set_value、press_key、hotkey、scroll、drag、invoke_menu、run_steps、verify_state、zoom、bring_to_front、set_window_frame、clipboard_read、clipboard_write。",
  },
);

export const computerUseParameters = Type.Object({
  deviceId: Type.String({
    description: "目标设备 ID（从 broker(action='device.inventory') 获取；未指定设备时优先用 currentClient.deviceId）。",
  }),
  operation: operationSchema,
  parameters: Type.Optional(
    Type.Record(Type.String(), Type.Unknown(), {
      description:
        "操作参数对象。窗口观测：{ pid, window_id, query }；元素交互：{ pid, window_id, element_token }；像素交互：macOS NexComputer 用 { pid, window_id, x, y, screenshot_id }（附对应截图的 screenshot_id），Windows/Linux cua-driver 用 { pid, window_id, x, y }（不假设返回归一化 pointer）；批量：{ pid, window_id, steps: [...], observe: {} }；桌面：{ target: { kind: 'desktop', display_id: 'primary' } }。",
    }),
  ),
  risk: Type.Optional(Type.Union([Type.Literal("standard"), Type.Literal("dangerous")])),
  riskReason: Type.Optional(Type.String()),
});

export const computerUseDescription =
  "在已授权的 Windows / macOS / Linux 设备上（macOS 默认 NexComputer，其他平台 cua-driver）观察、操控并验证桌面应用界面（Computer Use）。先用 device.inventory 确认目标设备 computer=true；优先 list_windows/launch_app 定位窗口，用 get_window_state(query) 获取无障碍树与截图，再用 element_token 或 run_steps(steps, observe:{}) 执行后台输入并验证结果。";

export const computerUsePromptSnippet =
  "操控已授权 Windows/macOS/Linux 电脑的桌面界面（观察窗口/桌面、点击、输入、快捷键、菜单、剪贴板、run_steps 批量执行）。";

export const computerUsePromptGuidelines = [
  "操作电脑 GUI 前先确认目标设备已开启 computer 能力（device.inventory），未指定设备时优先 currentClient.deviceId；macOS 遇黑屏或空树先调用 operation='check_permissions'。",
  "优先采用 Observe → Act → Verify：list_windows/launch_app 定位窗口 → get_window_state(query) 获取带 [N] 编号的无障碍树与截图 → 用 element_token='<snapshot_id>:N' 交互；连续已知步骤合并为一次 run_steps(steps, observe:{})。",
  "默认使用后台输入（delivery_mode='background'）不抢占焦点，仅在返回 background_unavailable 后重新观察再切 foreground；禁止操作 NexBot 自身窗口，遇 unknown=true 不自动重放。",
];

/**
 * First-party Pi extension for NexBot Computer Use (NexComputer on macOS, `@trycua/cua-driver` elsewhere).
 *
 * Registers the `computer_use` tool through Pi's standard `ExtensionAPI` and
 * bridges execution through NexBot Core → DCP WebSocket → the target Windows/macOS
 * DeviceNode so remote device control, screen leases, macOS TCC inheritance,
 * audit receipts, and UI screenshot previews all remain intact.
 */
export function createComputerUseExtension(bridge: NexBotCoreToolBridge): ExtensionFactory {
  return (pi: ExtensionAPI) => {
    pi.registerTool({
      name: COMPUTER_USE_TOOL_NAME,
      label: "电脑界面操控",
      description: computerUseDescription,
      promptSnippet: computerUsePromptSnippet,
      promptGuidelines: computerUsePromptGuidelines,
      parameters: computerUseParameters,
      async execute(toolCallId) {
        return bridge.executeCoreAction({
          providerId: toolCallId,
          toolName: COMPUTER_USE_TOOL_NAME,
          validateArgs: (args) => {
            if (!Check(computerUseParameters, args)) {
              const fields = [...Errors(computerUseParameters, args)]
                .slice(0, 5)
                .map((error) => `${error.instancePath || "/"} ${error.message}`)
                .join("; ");
              throw new Error(`computer_use 参数无效：${fields}；可调用 operation="tools" 查询实时参数说明`);
            }
          },
        });
      },
    });
  };
}
