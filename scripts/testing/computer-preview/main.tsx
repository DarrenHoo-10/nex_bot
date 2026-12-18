import { useMemo, useState } from "react";
import { createRoot } from "react-dom/client";
import { Plus, Square } from "lucide-react";
import "../../../src/personal/agent.css";
import "../../../src/personal/workspace.css";
import "../../../src/personal/identity.css";
import "../../../src/personal/atmosphere.css";
import "../../../src/personal/glass.css";
import "../../../src/personal/computer-preview/computer-preview.css";
import { ComputerPreviewEntry } from "../../../src/personal/computer-preview/ComputerPreviewEntry";
import { ComputerPreviewSurface } from "../../../src/personal/computer-preview/ComputerPreviewViewer";
import {
  createComputerPreviewState,
  type ComputerPreviewState,
  type ComputerPreviewStep,
  type PointerMark,
} from "../../../src/personal/computer-preview/state";

type PresetName =
  | "entry"
  | "live"
  | "pointer"
  | "connecting"
  | "waiting"
  | "locked"
  | "paused-frame"
  | "unsupported"
  | "ended-cancelled"
  | "stopping"
  | "delayed"
  | "stop-error";

interface MockFrame {
  url: string;
  width: number;
  height: number;
}

const FRAME_W = 640;
const FRAME_H = 420;
const POINTER_DEMO_TARGET = { x: 360 / FRAME_W, y: 288 / FRAME_H };

function drawRoundedRect(
  ctx: CanvasRenderingContext2D,
  x: number,
  y: number,
  w: number,
  h: number,
  r: number,
) {
  ctx.beginPath();
  ctx.moveTo(x + r, y);
  ctx.lineTo(x + w - r, y);
  ctx.quadraticCurveTo(x + w, y, x + w, y + r);
  ctx.lineTo(x + w, y + h - r);
  ctx.quadraticCurveTo(x + w, y + h, x + w - r, y + h);
  ctx.lineTo(x + r, y + h);
  ctx.quadraticCurveTo(x, y + h, x, y + h - r);
  ctx.lineTo(x, y + r);
  ctx.quadraticCurveTo(x, y, x + r, y);
  ctx.closePath();
}

/** 用 canvas 现画一个 macOS 窗口假画面，不引入外部资源。 */
function createMockWindowFrame(): MockFrame {
  const scale = 2;
  const canvas = document.createElement("canvas");
  canvas.width = FRAME_W * scale;
  canvas.height = FRAME_H * scale;
  const ctx = canvas.getContext("2d");
  if (!ctx) return { url: "", width: FRAME_W, height: FRAME_H };
  ctx.scale(scale, scale);

  // 窗口底色
  ctx.fillStyle = "#f5f7fc";
  ctx.fillRect(0, 0, FRAME_W, FRAME_H);

  // 标题栏
  ctx.fillStyle = "#ebeff7";
  ctx.fillRect(0, 0, FRAME_W, 38);
  ctx.fillStyle = "#d1dbe8";
  ctx.fillRect(0, 37.5, FRAME_W, 0.5);

  // 红黄绿交通灯
  const dots: Array<[number, string]> = [
    [22, "#ff5f57"],
    [40, "#febc2e"],
    [58, "#28c840"],
  ];
  for (const [cx, color] of dots) {
    ctx.beginPath();
    ctx.arc(cx, 19, 6, 0, Math.PI * 2);
    ctx.fillStyle = color;
    ctx.fill();
  }

  // 地址栏
  drawRoundedRect(ctx, 170, 7, 300, 24, 6);
  ctx.fillStyle = "#ffffff";
  ctx.fill();
  ctx.fillStyle = "#596b85";
  ctx.font = '500 11px -apple-system, BlinkMacSystemFont, "PingFang SC", system-ui, sans-serif';
  ctx.textBaseline = "middle";
  ctx.fillText("github.com/nexbot/pull/418", 248, 19);

  // 左侧导航栏
  ctx.fillStyle = "#f0f5fc";
  ctx.fillRect(0, 38, 152, FRAME_H - 38);
  ctx.fillStyle = "#dbe3f0";
  ctx.fillRect(151.5, 38, 0.5, FRAME_H - 38);

  const navItems = ["概览", "文件变更 (6)", "检查项 ✓", "评论 (3)"];
  navItems.forEach((label, index) => {
    const y = 56 + index * 32;
    if (index === 3) {
      drawRoundedRect(ctx, 10, y - 4, 132, 26, 6);
      ctx.fillStyle = "rgba(54, 105, 232, 0.12)";
      ctx.fill();
    }
    ctx.fillStyle = index === 3 ? "#3669e8" : "#475770";
    ctx.font = `${index === 3 ? "600" : "400"} 12px -apple-system, BlinkMacSystemFont, "PingFang SC", system-ui, sans-serif`;
    ctx.textBaseline = "top";
    ctx.fillText(label, 20, y + 3);
  });

  // 主内容卡片
  drawRoundedRect(ctx, 172, 56, 448, 172, 10);
  ctx.fillStyle = "#ffffff";
  ctx.fill();
  ctx.strokeStyle = "#dbe3f0";
  ctx.lineWidth = 1;
  ctx.stroke();

  ctx.fillStyle = "#141f2e";
  ctx.font = '600 15px -apple-system, BlinkMacSystemFont, "PingFang SC", system-ui, sans-serif';
  ctx.fillText("feat(web): 添加 Mac 实时画面观察窗口", 190, 74);

  // 检查通过徽章
  drawRoundedRect(ctx, 190, 98, 86, 22, 11);
  ctx.fillStyle = "rgba(23, 163, 74, 0.14)";
  ctx.fill();
  ctx.fillStyle = "#178c3d";
  ctx.font = '600 11px -apple-system, BlinkMacSystemFont, "PingFang SC", system-ui, sans-serif';
  ctx.fillText("全部检查通过", 200, 104);

  // 代码差异条
  const bars: Array<[number, string]> = [
    [380, "#e6f7eb"],
    [340, "#e6f7eb"],
    [290, "#f0f5fa"],
    [360, "#f0f5fa"],
  ];
  bars.forEach(([w, fill], idx) => {
    drawRoundedRect(ctx, 190, 132 + idx * 20, w, 12, 3);
    ctx.fillStyle = fill;
    ctx.fill();
  });

  // 评论框卡片
  drawRoundedRect(ctx, 172, 244, 448, 152, 10);
  ctx.fillStyle = "#ffffff";
  ctx.fill();
  ctx.strokeStyle = "#dbe3f0";
  ctx.lineWidth = 1;
  ctx.stroke();

  drawRoundedRect(ctx, 188, 260, 416, 74, 8);
  ctx.fillStyle = "#f7faff";
  ctx.fill();
  ctx.strokeStyle = "#d1dbed";
  ctx.lineWidth = 1;
  ctx.stroke();

  ctx.fillStyle = "#242e40";
  ctx.font = '400 13px -apple-system, BlinkMacSystemFont, "PingFang SC", system-ui, sans-serif';
  ctx.fillText("已确认 PR 改动，单元测试和渲染截图全部通过，可以合并。", 200, 282);

  // 目标按钮「提交评论」
  drawRoundedRect(ctx, 505, 345, 102, 38, 11);
  ctx.strokeStyle = "rgba(54, 105, 232, 0.35)";
  ctx.lineWidth = 2.5;
  ctx.stroke();

  drawRoundedRect(ctx, 508, 348, 96, 32, 8);
  ctx.fillStyle = "#3669e8";
  ctx.fill();

  ctx.fillStyle = "#ffffff";
  ctx.font = '600 13px -apple-system, BlinkMacSystemFont, "PingFang SC", system-ui, sans-serif';
  ctx.textBaseline = "middle";
  ctx.fillText("提交评论", 530, 364);

  return { url: canvas.toDataURL("image/png"), width: FRAME_W, height: FRAME_H };
}

const SAMPLE_STEPS: ComputerPreviewStep[] = [
  { callId: "c3", text: "点击按钮「提交评论」", status: "running", at: 300 },
  { callId: "c2", text: "输入文本「已确认 PR 改动，可以合并」", status: "done", at: 200 },
  { callId: "c1", text: "滚动页面至底部评论输入框", status: "done", at: 100 },
];

interface ViewerPresetConfig {
  state: ComputerPreviewState;
  showFrame: boolean;
  delayed: boolean;
  pointerMark?: PointerMark;
  freezePointer?: boolean;
  stopError?: string;
}

function buildViewerPreset(preset: Exclude<PresetName, "entry">): ViewerPresetConfig {
  const device = "Fan 的 Mac mini";
  const now = Date.now();
  switch (preset) {
    case "live":
      return {
        state: createComputerPreviewState({
          taskId: "demo-live",
          deviceId: "dev-mac-mini",
          deviceName: device,
          app: "Safari",
          title: "Pull Request #418 · nexbot",
          linkPhase: "open",
          viewerStatus: "live",
          steps: SAMPLE_STEPS,
          frameWidth: FRAME_W,
          frameHeight: FRAME_H,
          hasFrame: true,
          lastActivityAt: now,
        }),
        showFrame: true,
        delayed: false,
      };
    case "pointer":
      return {
        state: createComputerPreviewState({
          taskId: "demo-pointer",
          deviceId: "dev-mac-mini",
          deviceName: device,
          app: "Safari",
          title: "Pull Request #418 · nexbot",
          linkPhase: "open",
          viewerStatus: "live",
          steps: [
            { callId: "c3", text: "点击评论输入框", status: "done", at: 300, pointer: POINTER_DEMO_TARGET },
            SAMPLE_STEPS[1]!,
            SAMPLE_STEPS[2]!,
          ],
          frameWidth: FRAME_W,
          frameHeight: FRAME_H,
          hasFrame: true,
          lastActivityAt: now,
        }),
        showFrame: true,
        delayed: false,
        pointerMark: { ...POINTER_DEMO_TARGET, callId: "c3", receivedAt: now },
        freezePointer: true,
      };
    case "connecting":
      return {
        state: createComputerPreviewState({
          taskId: "demo-connecting",
          deviceId: "dev-mac-mini",
          deviceName: device,
          linkPhase: "connecting",
        }),
        showFrame: false,
        delayed: false,
      };
    case "waiting":
      return {
        state: createComputerPreviewState({
          taskId: "demo-waiting",
          deviceId: "dev-mac-mini",
          deviceName: device,
          linkPhase: "open",
          viewerStatus: "waiting",
        }),
        showFrame: false,
        delayed: false,
      };
    case "locked":
      return {
        state: createComputerPreviewState({
          taskId: "demo-locked",
          deviceId: "dev-mac-mini",
          deviceName: device,
          linkPhase: "open",
          viewerStatus: "paused",
          reason: "screen_locked",
        }),
        showFrame: false,
        delayed: false,
      };
    case "paused-frame":
      return {
        state: createComputerPreviewState({
          taskId: "demo-paused-frame",
          deviceId: "dev-mac-mini",
          deviceName: device,
          app: "Safari",
          title: "Pull Request #418 · nexbot",
          linkPhase: "open",
          viewerStatus: "paused",
          reason: "window_hidden",
          steps: SAMPLE_STEPS.slice(1),
          frameWidth: FRAME_W,
          frameHeight: FRAME_H,
          hasFrame: true,
          lastActivityAt: now,
        }),
        showFrame: true,
        delayed: false,
      };
    case "unsupported":
      return {
        state: createComputerPreviewState({
          taskId: "demo-unsupported",
          deviceId: "dev-mac-mini",
          deviceName: device,
          linkPhase: "open",
          viewerStatus: "unsupported",
        }),
        showFrame: false,
        delayed: false,
      };
    case "ended-cancelled":
      return {
        state: createComputerPreviewState({
          taskId: "demo-ended-cancelled",
          deviceId: "dev-mac-mini",
          deviceName: device,
          app: "Safari",
          title: "Pull Request #418 · nexbot",
          linkPhase: "closed",
          viewerStatus: "ended",
          reason: "cancelled",
          steps: [
            { callId: "c3", text: "点击按钮「提交评论」", status: "unknown", at: 300 },
            SAMPLE_STEPS[1]!,
            SAMPLE_STEPS[2]!,
          ],
          frameWidth: FRAME_W,
          frameHeight: FRAME_H,
          hasFrame: true,
          lastActivityAt: now,
        }),
        showFrame: true,
        delayed: false,
      };
    case "stopping":
      return {
        state: createComputerPreviewState({
          taskId: "demo-stopping",
          deviceId: "dev-mac-mini",
          deviceName: device,
          app: "Safari",
          title: "Pull Request #418 · nexbot",
          linkPhase: "open",
          viewerStatus: "live",
          steps: SAMPLE_STEPS,
          frameWidth: FRAME_W,
          frameHeight: FRAME_H,
          hasFrame: true,
          lastActivityAt: now,
          isStopping: true,
        }),
        showFrame: true,
        delayed: false,
      };
    case "delayed":
      return {
        state: createComputerPreviewState({
          taskId: "demo-delayed",
          deviceId: "dev-mac-mini",
          deviceName: device,
          app: "Safari",
          title: "Pull Request #418 · nexbot",
          linkPhase: "open",
          viewerStatus: "live",
          steps: SAMPLE_STEPS,
          frameWidth: FRAME_W,
          frameHeight: FRAME_H,
          hasFrame: true,
          lastActivityAt: now - 10_000,
        }),
        showFrame: true,
        delayed: true,
      };
    case "stop-error":
      return {
        state: createComputerPreviewState({
          taskId: "demo-stop-error",
          deviceId: "dev-mac-mini",
          deviceName: device,
          app: "Safari",
          title: "Pull Request #418 · nexbot",
          linkPhase: "open",
          viewerStatus: "live",
          steps: SAMPLE_STEPS,
          frameWidth: FRAME_W,
          frameHeight: FRAME_H,
          hasFrame: true,
          lastActivityAt: now,
        }),
        showFrame: true,
        delayed: false,
        stopError: "无法停止任务：设备暂时无响应，请稍后重试",
      };
  }
}

const VALID_PRESETS = new Set<PresetName>([
  "entry",
  "live",
  "pointer",
  "connecting",
  "waiting",
  "locked",
  "paused-frame",
  "unsupported",
  "ended-cancelled",
  "stopping",
  "delayed",
  "stop-error",
]);

function readPreset(): PresetName {
  const raw = new URLSearchParams(window.location.search).get("preset")?.trim().toLowerCase() ?? "live";
  return VALID_PRESETS.has(raw as PresetName) ? (raw as PresetName) : "live";
}

function EntryPreview({ frame }: { frame: MockFrame }) {
  const [viewerOpen, setViewerOpen] = useState(false);
  const livePreset = useMemo(() => buildViewerPreset("live"), []);

  return (
    <div className="workspace-stage" data-dark="0">
      <div
        className="app rk-workspace"
        data-dark="0"
        data-left="closed"
        data-right="closed"
        style={{ gridTemplateColumns: "minmax(0, 1fr)" }}
      >
        <main style={{ margin: 0, display: "flex", flexDirection: "column", height: "100%" }}>
          <header>
            <div className="header-side" />
            <div className="contact-heading who glass">
              <strong>工作助手</strong>
            </div>
            <div className="header-actions" />
          </header>

          <div className="transcript" style={{ flex: 1 }}>
            <div className="transcript-inner" style={{ maxWidth: 720, margin: "0 auto" }}>
              <article className="message user group-end">
                <div className="message-body">
                  <div className="bubble">帮我在 Safari 打开 PR #418 并提交审查通过的评论。</div>
                </div>
              </article>
              <article className="message assistant group-end">
                <div className="message-body">
                  <div className="bubble">好的，我正在 Fan 的 Mac mini 上打开 Safari 并定位评论输入框。</div>
                </div>
              </article>
            </div>
          </div>

          <div className="composer-dock">
            <div className="composer-area">
              <ComputerPreviewEntry deviceName="Fan 的 Mac mini" onOpen={() => setViewerOpen(true)} />
              <form className="composer conversation-input message-composer glass" onSubmit={(e) => e.preventDefault()}>
                <textarea rows={1} placeholder="给 工作助手 发消息…" aria-label="发送给 Agent 的消息" readOnly />
                <div className="composer-toolbar">
                  <button type="button" className="composer-add" aria-label="添加">
                    <Plus size={18} />
                  </button>
                  <button type="button" className="send stop" aria-label="停止任务" style={{ marginLeft: "auto" }}>
                    <Square size={12} fill="currentColor" strokeWidth={0} />
                  </button>
                </div>
              </form>
            </div>
          </div>
        </main>
      </div>

      {viewerOpen ? (
        <ComputerPreviewSurface
          state={livePreset.state}
          frameUrl={frame.url}
          frameWidth={frame.width}
          frameHeight={frame.height}
          delayed={false}
          onStop={() => {}}
          onClose={() => setViewerOpen(false)}
        />
      ) : null}
    </div>
  );
}

function App() {
  const preset = readPreset();
  const frame = useMemo(() => createMockWindowFrame(), []);

  if (preset === "entry") {
    return <EntryPreview frame={frame} />;
  }

  const config = buildViewerPreset(preset);
  return (
    <ComputerPreviewSurface
      state={config.state}
      frameUrl={config.showFrame ? frame.url : undefined}
      frameWidth={config.showFrame ? frame.width : undefined}
      frameHeight={config.showFrame ? frame.height : undefined}
      delayed={config.delayed}
      pointerMark={config.pointerMark}
      freezePointer={config.freezePointer}
      stopError={config.stopError}
      onStop={() => {}}
      onClose={() => {}}
    />
  );
}

createRoot(document.getElementById("root")!).render(<App />);
