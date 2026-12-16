import { describe, expect, it } from "vitest";
import { PREVIEW_POINTER_MARK_MS } from "../../../shared/computer-preview";
import {
  CLOSE_UNAUTHORIZED,
  STALL_THRESHOLD_MS,
  activePointerMark,
  createComputerPreviewState,
  findActiveComputerTask,
  isPreviewDelayed,
  isPreviewEnded,
  placeholderSpec,
  reduceComputerPreviewState,
  shouldDimPreviewFrame,
  shouldReconnectPreview,
  statusPillSpec,
  windowSubtitle,
} from "./state";

describe("windowSubtitle", () => {
  it("formats app and title, collapsing identical or blank parts", () => {
    expect(windowSubtitle({ app: "Safari", title: "Docs" })).toBe("Safari · Docs");
    expect(windowSubtitle({ app: "Safari", title: "Safari" })).toBe("Safari");
    expect(windowSubtitle({ app: "  Safari  ", title: "  Safari " })).toBe("Safari");
    expect(windowSubtitle({ app: "Safari", title: "" })).toBe("Safari");
    expect(windowSubtitle({ app: undefined, title: "Docs" })).toBe("Docs");
    expect(windowSubtitle({ app: "  ", title: "  " })).toBeUndefined();
  });
});

describe("steps deduplication and ordering", () => {
  it("keeps latest 3 steps newest-first, updates by callId in place, and drops stale replays", () => {
    let state = createComputerPreviewState({ taskId: "t1" });
    state = reduceComputerPreviewState(state, {
      type: "message",
      message: { type: "step", callId: "c1", text: "步骤 1", status: "done", at: 100 },
      now: 1_000,
    });
    state = reduceComputerPreviewState(state, {
      type: "message",
      message: { type: "step", callId: "c2", text: "步骤 2", status: "done", at: 200 },
      now: 2_000,
    });
    state = reduceComputerPreviewState(state, {
      type: "message",
      message: { type: "step", callId: "c3", text: "步骤 3", status: "done", at: 300 },
      now: 3_000,
    });
    state = reduceComputerPreviewState(state, {
      type: "message",
      message: { type: "step", callId: "c4", text: "步骤 4", status: "running", at: 400 },
      now: 4_000,
    });
    state = reduceComputerPreviewState(state, {
      type: "message",
      message: { type: "step", callId: "c5", text: "步骤 5", status: "running", at: 500 },
      now: 5_000,
    });

    expect(state.steps.map((s) => s.callId)).toEqual(["c5", "c4", "c3"]);

    // 同 callId 原地更新不挤掉历史步骤
    state = reduceComputerPreviewState(state, {
      type: "message",
      message: { type: "step", callId: "c5", text: "步骤 5（完成）", status: "done", at: 500 },
      now: 6_000,
    });
    expect(state.steps.map((s) => s.callId)).toEqual(["c5", "c4", "c3"]);
    expect(state.steps[0]).toMatchObject({ callId: "c5", text: "步骤 5（完成）", status: "done" });

    // 乱序更早步骤被截断丢弃
    state = reduceComputerPreviewState(state, {
      type: "message",
      message: { type: "step", callId: "c0", text: "更早步骤", status: "done", at: 50 },
      now: 7_000,
    });
    expect(state.steps.map((s) => s.callId)).toEqual(["c5", "c4", "c3"]);

    // 相同时间戳时后到达的排在前面
    state = reduceComputerPreviewState(state, {
      type: "message",
      message: { type: "step", callId: "c6", text: "同时到达", status: "running", at: 500 },
      now: 8_000,
    });
    expect(state.steps.map((s) => s.callId)).toEqual(["c6", "c5", "c4"]);
  });
});

describe("delay detection", () => {
  it("flags live open stream as delayed after 6s without frames or ticks, ignoring pong", () => {
    let state = createComputerPreviewState({ taskId: "t1", deviceName: "Mac mini" });
    state = reduceComputerPreviewState(state, { type: "link", phase: "open", now: 100_000 });
    state = reduceComputerPreviewState(state, {
      type: "message",
      message: { type: "state", taskId: "t1", status: "live", app: "Safari", title: "PR" },
      now: 100_000,
    });

    expect(isPreviewDelayed(state, 100_000 + STALL_THRESHOLD_MS - 1)).toBe(false);
    expect(isPreviewDelayed(state, 100_000 + STALL_THRESHOLD_MS)).toBe(true);

    // pong 不刷新画面活跃时间
    state = reduceComputerPreviewState(state, { type: "message", message: { type: "pong" }, now: 106_500 });
    expect(isPreviewDelayed(state, 106_500)).toBe(true);

    // tick 刷新活跃时间
    state = reduceComputerPreviewState(state, {
      type: "message",
      message: { type: "tick", capturedAt: 1_797_000_000_000 },
      now: 107_000,
    });
    expect(isPreviewDelayed(state, 112_999)).toBe(false);
    expect(isPreviewDelayed(state, 113_000)).toBe(true);

    // 新帧刷新活跃时间并记录尺寸
    state = reduceComputerPreviewState(state, {
      type: "frame",
      frame: { seq: 1, width: 640, height: 420, capturedAt: 1_797_000_002_000 },
      now: 114_000,
    });
    expect(state.hasFrame).toBe(true);
    expect(state.frameWidth).toBe(640);
    expect(state.frameHeight).toBe(420);
    expect(state.lastFrameSeq).toBe(1);
    expect(isPreviewDelayed(state, 119_500)).toBe(false);

    // 重连中或非 live 不算画面延迟
    const reconnecting = reduceComputerPreviewState(state, { type: "link", phase: "reconnecting", now: 125_000 });
    expect(isPreviewDelayed(reconnecting, 125_000)).toBe(false);
  });
});

describe("pointerMark lifecycle", () => {
  it("sets pointerMark only on done steps with valid pointer and expires after PREVIEW_POINTER_MARK_MS", () => {
    let state = createComputerPreviewState({ taskId: "t1", linkPhase: "open", viewerStatus: "live" });

    // running 步骤即使带 pointer 也不设置标记
    state = reduceComputerPreviewState(state, {
      type: "message",
      message: { type: "step", callId: "c1", text: "点击", status: "running", at: 100, pointer: { x: 0.5, y: 0.5 } },
      now: 1_000,
    });
    expect(state.pointerMark).toBeUndefined();

    // 越界 pointer 不设置标记
    state = reduceComputerPreviewState(state, {
      type: "message",
      message: { type: "step", callId: "c2", text: "点击", status: "done", at: 200, pointer: { x: 1.5, y: 0.2 } },
      now: 2_000,
    });
    expect(state.pointerMark).toBeUndefined();

    // 合法 done 步骤设置标记
    state = reduceComputerPreviewState(state, {
      type: "message",
      message: { type: "step", callId: "c3", text: "点击按钮", status: "done", at: 300, pointer: { x: 0.25, y: 0.75 } },
      now: 3_000,
    });
    expect(state.pointerMark).toEqual({ x: 0.25, y: 0.75, callId: "c3", receivedAt: 3_000 });
    expect(activePointerMark(state, 3_000)).toEqual(state.pointerMark);
    expect(activePointerMark(state, 3_000 + PREVIEW_POINTER_MARK_MS - 1)).toEqual(state.pointerMark);
    expect(activePointerMark(state, 3_000 + PREVIEW_POINTER_MARK_MS)).toBeUndefined();

    // 不同 callId 覆盖标记并重置时间
    state = reduceComputerPreviewState(state, {
      type: "message",
      message: { type: "step", callId: "c4", text: "再次点击", status: "done", at: 400, pointer: { x: 0.8, y: 0.4 } },
      now: 3_500,
    });
    expect(state.pointerMark).toEqual({ x: 0.8, y: 0.4, callId: "c4", receivedAt: 3_500 });

    // clear_pointer_mark 忽略旧 callId，匹配当前 callId 才清除
    const unchanged = reduceComputerPreviewState(state, { type: "clear_pointer_mark", callId: "c3" });
    expect(unchanged.pointerMark?.callId).toBe("c4");
    const cleared = reduceComputerPreviewState(state, { type: "clear_pointer_mark", callId: "c4" });
    expect(cleared.pointerMark).toBeUndefined();
  });

  it("clears pointerMark on ended, paused, unsupported, and 4401", () => {
    const base = createComputerPreviewState({
      taskId: "t1",
      linkPhase: "open",
      viewerStatus: "live",
      pointerMark: { x: 0.5, y: 0.5, callId: "c1", receivedAt: 1_000 },
    });

    const liveKeep = reduceComputerPreviewState(base, {
      type: "message",
      message: { type: "state", taskId: "t1", status: "live", app: "Safari", title: "New" },
      now: 1_100,
    });
    expect(liveKeep.pointerMark).toEqual(base.pointerMark);

    for (const status of ["paused", "unsupported", "ended"] as const) {
      const next = reduceComputerPreviewState(base, {
        type: "message",
        message: { type: "state", taskId: "t1", status },
        now: 1_200,
      });
      expect(next.pointerMark).toBeUndefined();
    }

    const lost = reduceComputerPreviewState(base, {
      type: "link",
      phase: "closed",
      code: CLOSE_UNAUTHORIZED,
      now: 1_200,
    });
    expect(lost.viewerStatus).toBe("ended");
    expect(lost.reason).toBe("session_lost");
    expect(lost.pointerMark).toBeUndefined();
    expect(shouldReconnectPreview(lost)).toBe(false);
  });
});

describe("ended and unauthorized handling", () => {
  it("disables reconnect, clears stopping, and ignores reconnecting after ended", () => {
    let state = createComputerPreviewState({
      taskId: "t1",
      linkPhase: "open",
      viewerStatus: "live",
      isStopping: true,
    });
    expect(shouldReconnectPreview(state)).toBe(true);

    state = reduceComputerPreviewState(state, {
      type: "message",
      message: { type: "state", taskId: "t1", status: "ended", reason: "cancelled" },
      now: 5_000,
    });
    expect(isPreviewEnded(state)).toBe(true);
    expect(shouldReconnectPreview(state)).toBe(false);
    expect(state.isStopping).toBe(false);
    expect(state.reason).toBe("cancelled");

    const ignored = reduceComputerPreviewState(state, { type: "link", phase: "reconnecting", now: 5_500 });
    expect(ignored.linkPhase).toBe("open");
  });
});

describe("status pills and placeholder copy", () => {
  it("matches all iOS status pill specs", () => {
    expect(statusPillSpec({ linkPhase: "reconnecting", viewerStatus: "live" }, false)).toEqual({
      spinning: true,
      label: "重连中",
    });
    expect(statusPillSpec({ linkPhase: "open", viewerStatus: "live" }, false)).toMatchObject({
      spinning: false,
      dotColor: "#4ADE80",
      label: "实时",
    });
    expect(statusPillSpec({ linkPhase: "open", viewerStatus: "live" }, true)).toMatchObject({
      spinning: false,
      dotColor: "#FBBF24",
      label: "画面延迟",
    });
    expect(statusPillSpec({ linkPhase: "open", viewerStatus: "paused" }, false)).toMatchObject({
      spinning: false,
      dotColor: "#FBBF24",
      label: "已暂停",
    });
    expect(statusPillSpec({ linkPhase: "open", viewerStatus: "unsupported" }, false)).toMatchObject({
      spinning: false,
      label: "不支持",
    });
    expect(statusPillSpec({ linkPhase: "closed", viewerStatus: "ended" }, false)).toMatchObject({
      spinning: false,
      label: "已结束",
    });
    expect(statusPillSpec({ linkPhase: "open", viewerStatus: "waiting" }, false)).toMatchObject({
      spinning: false,
      label: "等待画面",
    });
  });

  it("matches all 15 iOS placeholder titles verbatim", () => {
    expect(placeholderSpec({ linkPhase: "connecting", viewerStatus: undefined }, false)?.title).toBe("正在连接画面…");
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "waiting" }, false)?.title).toBe("等待 bot 选中窗口");
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "live" }, false)?.title).toBe("等待 bot 选中窗口");
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "live" }, true)).toBeNull();
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "paused", reason: "screen_locked" }, false)?.title).toBe("Mac 已锁屏");
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "paused", reason: "window_hidden" }, false)?.title).toBe("窗口不可见");
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "paused", reason: "window_gone" }, false)?.title).toBe("窗口已关闭");
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "paused", reason: "desktop_scope" }, false)?.title).toBe("桌面级操作不显示画面");
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "paused", reason: "permission" }, false)?.title).toBe("Mac 未开启录屏权限");
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "paused", reason: "capture_failed" }, false)?.title).toBe("暂时无法获取画面");
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "unsupported" }, false)?.title).toBe("这台设备暂不支持实时画面");
    expect(placeholderSpec({ linkPhase: "closed", viewerStatus: "ended", reason: "cancelled" }, false)?.title).toBe("已停止");
    expect(placeholderSpec({ linkPhase: "closed", viewerStatus: "ended", reason: "failed" }, false)?.title).toBe("任务出错已结束");
    expect(placeholderSpec({ linkPhase: "closed", viewerStatus: "ended", reason: "device_offline" }, false)?.title).toBe("设备已离线");
    expect(placeholderSpec({ linkPhase: "closed", viewerStatus: "ended", reason: "session_lost" }, false)?.title).toBe("登录已失效");
    expect(placeholderSpec({ linkPhase: "closed", viewerStatus: "ended", reason: "not_found" }, false)?.title).toBe("找不到这个任务");
    expect(placeholderSpec({ linkPhase: "closed", viewerStatus: "ended", reason: "finished" }, false)?.title).toBe("操作已结束");

    expect(shouldDimPreviewFrame({ viewerStatus: "paused" })).toBe(true);
    expect(shouldDimPreviewFrame({ viewerStatus: "ended" })).toBe(true);
    expect(shouldDimPreviewFrame({ viewerStatus: "unsupported" })).toBe(true);
    expect(shouldDimPreviewFrame({ viewerStatus: "live" })).toBe(false);
    expect(shouldDimPreviewFrame({ viewerStatus: "waiting" })).toBe(false);
  });
});

describe("findActiveComputerTask", () => {
  it("picks the newest active unfinished task with computer_device_id and resolves device name", () => {
    const picked = findActiveComputerTask(
      [
        { id: "t-done", status: "succeeded", computer_device_id: "d1", created_at: 5000, ended_at: 5500 },
        { id: "t-cancelling", status: "cancelling", computer_device_id: "d1", created_at: 4500, ended_at: null },
        { id: "t-empty", status: "running", computer_device_id: "", created_at: 4000, ended_at: null },
        { id: "t-old", status: "running", computer_device_id: "d1", created_at: 2000, ended_at: null },
        { id: "t-new", status: "awaiting_approval", computer_device_id: "d2", computer_device_name: "Fan 的 Mac mini", created_at: 3000, ended_at: null },
      ],
      [{ id: "d1", name: "MacBook Pro" }],
    );
    expect(picked).toEqual({ taskId: "t-new", deviceId: "d2", deviceName: "Fan 的 Mac mini" });

    // 回退到 devices 列表名称，再回退到「电脑」
    expect(
      findActiveComputerTask(
        [{ id: "t1", status: "running", computer_device_id: "d1", created_at: 1000, ended_at: null }],
        [{ id: "d1", name: "MacBook Pro" }],
      ),
    ).toEqual({ taskId: "t1", deviceId: "d1", deviceName: "MacBook Pro" });

    expect(
      findActiveComputerTask([{ id: "t2", status: "queued", computer_device_id: "d9", created_at: 1000, ended_at: null }]),
    ).toEqual({ taskId: "t2", deviceId: "d9", deviceName: "电脑" });
  });
});
