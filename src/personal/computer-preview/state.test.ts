import { describe, expect, it } from "vitest";
import { PREVIEW_POINTER_MARK_MS } from "../../../shared/computer-preview";
import {
  CLOSE_TRY_AGAIN,
  CLOSE_UNAUTHORIZED,
  STALL_THRESHOLD_MS,
  activePointerMark,
  createComputerPreviewState,
  findActiveComputerTask,
  isPreviewDelayed,
  isPreviewEnded,
  isPrivacyRedactedState,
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

    // 断线重连超过 6s 后重新 open，立即重置 lastActivityAt，不立刻误报「画面延迟」
    const reopened = reduceComputerPreviewState(reconnecting, { type: "link", phase: "open", now: 130_000 });
    expect(reopened.lastActivityAt).toBe(130_000);
    expect(isPreviewDelayed(reopened, 130_000)).toBe(false);
    expect(isPreviewDelayed(reopened, 135_999)).toBe(false);
    expect(isPreviewDelayed(reopened, 136_000)).toBe(true);
    // 重连后在收到首条 state 或 frame 前，状态胶囊仍为「重连中」而非「实时」
    expect(statusPillSpec(reopened, false)).toEqual({ spinning: true, label: "重连中" });
    const resynced = reduceComputerPreviewState(reopened, {
      type: "message",
      message: { type: "state", taskId: "t1", status: "live", app: "Safari", title: "PR" },
      now: 131_000,
    });
    expect(resynced.lastActivityAt).toBe(131_000);
    expect(statusPillSpec(resynced, false)).toMatchObject({ spinning: false, label: "实时" });
  });
});

describe("device switch, waiting reset, and stale in-flight frames", () => {
  it("clears window subtitle, frame metadata, and pointerMark on device switch or waiting and rejects stale frames", () => {
    let state = createComputerPreviewState({ taskId: "t1", deviceId: "mac-a", deviceName: "Mac A", linkPhase: "open" });
    state = reduceComputerPreviewState(state, {
      type: "message",
      message: { type: "state", taskId: "t1", status: "live", deviceId: "mac-a", deviceName: "Mac A", app: "Safari", title: "GitHub" },
      now: 1_000,
    });
    state = reduceComputerPreviewState(state, {
      type: "frame",
      frame: { seq: 1, width: 640, height: 420, capturedAt: 1_000 },
      expectedDeviceId: "mac-a",
      checkDevice: true,
      now: 1_100,
    });
    state = reduceComputerPreviewState(state, {
      type: "message",
      message: { type: "step", callId: "c1", text: "点击", status: "done", at: 100, pointer: { x: 0.4, y: 0.5 } },
      now: 1_200,
    });
    expect(state.hasFrame).toBe(true);
    expect(windowSubtitle(state)).toBe("Safari · GitHub");
    expect(state.pointerMark).toBeDefined();

    // 切到 Mac B 的 waiting：清空旧标题、旧帧信息与点击标记
    state = reduceComputerPreviewState(state, {
      type: "message",
      message: { type: "state", taskId: "t1", status: "waiting", deviceId: "mac-b", deviceName: "Mac B" },
      now: 2_000,
    });
    expect(state.viewerStatus).toBe("waiting");
    expect(state.deviceId).toBe("mac-b");
    expect(state.deviceName).toBe("Mac B");
    expect(state.app).toBeUndefined();
    expect(state.title).toBeUndefined();
    expect(windowSubtitle(state)).toBeUndefined();
    expect(state.hasFrame).toBe(false);
    expect(state.lastFrameSeq).toBeUndefined();
    expect(state.pointerMark).toBeUndefined();

    // 在途旧帧到达时不能把 waiting 翻回 live
    const afterStaleInWaiting = reduceComputerPreviewState(state, {
      type: "frame",
      frame: { seq: 2, width: 640, height: 420, capturedAt: 2_000 },
      expectedDeviceId: "mac-a",
      checkDevice: true,
      now: 2_100,
    });
    expect(afterStaleInWaiting.viewerStatus).toBe("waiting");
    expect(afterStaleInWaiting.hasFrame).toBe(false);

    // 即使 Mac B 已进入 live，来自 Mac A 的在途帧也必须被丢弃
    const macBLive = reduceComputerPreviewState(afterStaleInWaiting, {
      type: "message",
      message: { type: "state", taskId: "t1", status: "live", deviceId: "mac-b", deviceName: "Mac B", app: "Terminal", title: "zsh" },
      now: 2_200,
    });
    const afterWrongDeviceFrame = reduceComputerPreviewState(macBLive, {
      type: "frame",
      frame: { seq: 3, width: 640, height: 420, capturedAt: 2_300 },
      expectedDeviceId: "mac-a",
      checkDevice: true,
      now: 2_300,
    });
    expect(afterWrongDeviceFrame.hasFrame).toBe(false);

    // Mac B 同设备新帧正常显示，随后直接切设备到无 deviceName 的 mac-c 清空旧设备名与帧
    const macBWithFrame = reduceComputerPreviewState(macBLive, {
      type: "frame",
      frame: { seq: 4, width: 800, height: 500, capturedAt: 2_400 },
      expectedDeviceId: "mac-b",
      checkDevice: true,
      now: 2_400,
    });
    expect(macBWithFrame.hasFrame).toBe(true);

    const macCDirect = reduceComputerPreviewState(macBWithFrame, {
      type: "message",
      message: { type: "state", taskId: "t1", status: "live", deviceId: "mac-c", app: "Finder", title: "Home" },
      now: 2_500,
    });
    expect(macCDirect.deviceId).toBe("mac-c");
    expect(macCDirect.deviceName).toBeUndefined();
    expect(macCDirect.hasFrame).toBe(false);
    expect(windowSubtitle(macCDirect)).toBe("Finder · Home");

    // 同设备重新进入 waiting 也清空旧标题、旧帧与标记
    const sameDeviceWaiting = reduceComputerPreviewState(macBWithFrame, {
      type: "message",
      message: { type: "state", taskId: "t1", status: "waiting", deviceId: "mac-b" },
      now: 2_600,
    });
    expect(sameDeviceWaiting.app).toBeUndefined();
    expect(sameDeviceWaiting.title).toBeUndefined();
    expect(sameDeviceWaiting.hasFrame).toBe(false);
    expect(sameDeviceWaiting.pointerMark).toBeUndefined();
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

  it("ignores done step pointer marks when viewerStatus is not live", () => {
    for (const status of [undefined, "waiting", "paused", "unsupported", "ended"] as const) {
      const base = createComputerPreviewState({ taskId: "t1", linkPhase: "open", viewerStatus: status });
      const next = reduceComputerPreviewState(base, {
        type: "message",
        message: { type: "step", callId: "c1", text: "点击", status: "done", at: 100, pointer: { x: 0.5, y: 0.5 } },
        now: 1_000,
      });
      expect(next.pointerMark).toBeUndefined();
    }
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

  it("scrubs session state on session_lost and 4401 while keeping finished metadata", () => {
    const rich = createComputerPreviewState({
      taskId: "t1",
      deviceId: "d1",
      deviceName: "Work Mac",
      devicePlatform: "macos",
      app: "Safari",
      title: "Secret",
      linkPhase: "open",
      viewerStatus: "live",
      steps: [{ callId: "c1", text: "点击登录", status: "done", at: 100 }],
      hasFrame: true,
      lastFrameSeq: 9,
      frameWidth: 800,
      frameHeight: 500,
      lastActivityAt: 1_000,
      lastCapturedAt: 900,
      isStopping: true,
      stopAccepted: true,
      pointerMark: { x: 0.5, y: 0.5, callId: "c1", receivedAt: 1_000 },
    });

    const fromState = reduceComputerPreviewState(rich, {
      type: "message",
      message: { type: "state", taskId: "t1", status: "ended", reason: "session_lost" },
      now: 2_000,
    });
    const fromClose = reduceComputerPreviewState(rich, {
      type: "link",
      phase: "closed",
      code: CLOSE_UNAUTHORIZED,
      now: 2_000,
    });
    for (const scrubbed of [fromState, fromClose]) {
      expect(scrubbed.viewerStatus).toBe("ended");
      expect(scrubbed.reason).toBe("session_lost");
      expect(isPrivacyRedactedState(scrubbed)).toBe(true);
      expect(scrubbed.deviceId).toBeUndefined();
      expect(scrubbed.deviceName).toBeUndefined();
      expect(scrubbed.devicePlatform).toBeUndefined();
      expect(scrubbed.app).toBeUndefined();
      expect(scrubbed.title).toBeUndefined();
      expect(scrubbed.steps).toEqual([]);
      expect(scrubbed.hasFrame).toBe(false);
      expect(scrubbed.lastFrameSeq).toBeUndefined();
      expect(scrubbed.frameWidth).toBeUndefined();
      expect(scrubbed.frameHeight).toBeUndefined();
      expect(scrubbed.lastActivityAt).toBeUndefined();
      expect(scrubbed.lastCapturedAt).toBeUndefined();
      expect(scrubbed.isStopping).toBe(false);
      expect(scrubbed.stopAccepted).toBe(false);
      expect(scrubbed.pointerMark).toBeUndefined();
      expect(scrubbed.awaitingResync).toBe(false);
    }
    expect(fromClose.closeCode).toBe(CLOSE_UNAUTHORIZED);

    const finished = reduceComputerPreviewState(rich, {
      type: "message",
      message: { type: "state", taskId: "t1", status: "ended", reason: "finished" },
      now: 2_000,
    });
    expect(finished.hasFrame).toBe(true);
    expect(finished.deviceName).toBe("Work Mac");
    expect(finished.steps).toHaveLength(1);
    expect(finished.isStopping).toBe(false);
    expect(finished.stopAccepted).toBe(false);
    expect(isPrivacyRedactedState(finished)).toBe(false);

    // 正常结束后再收到 4401 不覆盖原有 finished 原因
    const closedAfterFinished = reduceComputerPreviewState(finished, {
      type: "link",
      phase: "closed",
      code: CLOSE_UNAUTHORIZED,
      now: 2_500,
    });
    expect(closedAfterFinished.reason).toBe("finished");
  });

  it("scrubs sensitive metadata and resets stopping flags on auth_pending while remaining reconnectable", () => {
    const rich = createComputerPreviewState({
      taskId: "t1",
      linkPhase: "open",
      viewerStatus: "live",
      deviceId: "dev-1",
      deviceName: "Office PC",
      devicePlatform: "windows",
      app: "Edge",
      title: "Sensitive Tab",
      steps: [{ callId: "c1", text: "输入机密信息", status: "running", at: 1_000 }],
      hasFrame: true,
      lastFrameSeq: 12,
      frameWidth: 1280,
      frameHeight: 720,
      lastActivityAt: 1_000,
      lastCapturedAt: 1_000,
      isStopping: true,
      stopAccepted: true,
      pointerMark: { x: 0.4, y: 0.6, callId: "c1", receivedAt: 1_000 },
    });

    const pending = reduceComputerPreviewState(rich, { type: "auth_pending", now: 2_000 });
    expect(pending.linkPhase).toBe("reconnecting");
    expect(pending.viewerStatus).toBeUndefined();
    expect(pending.reason).toBeUndefined();
    expect(pending.deviceId).toBeUndefined();
    expect(pending.deviceName).toBeUndefined();
    expect(pending.devicePlatform).toBeUndefined();
    expect(pending.app).toBeUndefined();
    expect(pending.title).toBeUndefined();
    expect(pending.steps).toEqual([]);
    expect(pending.hasFrame).toBe(false);
    expect(pending.lastFrameSeq).toBeUndefined();
    expect(pending.isStopping).toBe(false);
    expect(pending.stopAccepted).toBe(false);
    expect(pending.pointerMark).toBeUndefined();

    // Reconnecting after authority confirms valid repopulates live state cleanly.
    const resumed = reduceComputerPreviewState(pending, {
      type: "message",
      message: {
        type: "state",
        taskId: "t1",
        status: "live",
        deviceId: "dev-1",
        deviceName: "Office PC",
        devicePlatform: "windows",
        app: "Edge",
      },
      now: 3_000,
    });
    expect(resumed.viewerStatus).toBe("live");
    expect(resumed.deviceName).toBe("Office PC");
    expect(resumed.isStopping).toBe(false);
    expect(resumed.stopAccepted).toBe(false);
  });

  it("clears media on privacy pause and 1013 reconnecting, preserves window_hidden, and tracks stopAccepted", () => {
    let state = createComputerPreviewState({
      taskId: "t1",
      deviceId: "d1",
      deviceName: "Work PC",
      devicePlatform: "windows",
      app: "Edge",
      title: "Docs",
      linkPhase: "open",
      viewerStatus: "live",
      hasFrame: true,
      lastFrameSeq: 5,
      frameWidth: 640,
      frameHeight: 420,
      lastActivityAt: 1_000,
      pointerMark: { x: 0.2, y: 0.3, callId: "c1", receivedAt: 1_000 },
    });

    for (const reason of ["screen_locked", "permission"] as const) {
      const paused = reduceComputerPreviewState(state, {
        type: "message",
        message: { type: "state", taskId: "t1", status: "paused", reason },
        now: 1_500,
      });
      expect(isPrivacyRedactedState(paused)).toBe(true);
      expect(paused.hasFrame).toBe(false);
      expect(paused.app).toBeUndefined();
      expect(paused.title).toBeUndefined();
      expect(paused.pointerMark).toBeUndefined();
      expect(paused.devicePlatform).toBe("windows");
    }

    const hidden = reduceComputerPreviewState(state, {
      type: "message",
      message: { type: "state", taskId: "t1", status: "paused", reason: "window_hidden" },
      now: 1_500,
    });
    expect(isPrivacyRedactedState(hidden)).toBe(false);
    expect(hidden.hasFrame).toBe(true);
    expect(hidden.app).toBe("Edge");
    expect(hidden.title).toBe("Docs");

    const tryAgain = reduceComputerPreviewState(state, {
      type: "link",
      phase: "reconnecting",
      code: CLOSE_TRY_AGAIN,
      now: 1_600,
    });
    expect(tryAgain.linkPhase).toBe("reconnecting");
    expect(tryAgain.viewerStatus).toBe("live");
    expect(tryAgain.hasFrame).toBe(false);
    expect(tryAgain.app).toBeUndefined();
    expect(tryAgain.title).toBeUndefined();
    expect(tryAgain.lastFrameSeq).toBeUndefined();
    expect(tryAgain.frameWidth).toBeUndefined();
    expect(tryAgain.frameHeight).toBeUndefined();
    expect(tryAgain.pointerMark).toBeUndefined();
    expect(tryAgain.awaitingResync).toBe(true);

    // 未绑定设备的 waiting 清空 deviceId/deviceName/devicePlatform 与媒体
    const unbound = reduceComputerPreviewState(state, {
      type: "message",
      message: { type: "state", taskId: "t1", status: "waiting" },
      now: 1_700,
    });
    expect(unbound.deviceId).toBeUndefined();
    expect(unbound.deviceName).toBeUndefined();
    expect(unbound.devicePlatform).toBeUndefined();
    expect(unbound.app).toBeUndefined();
    expect(unbound.title).toBeUndefined();
    expect(unbound.hasFrame).toBe(false);
    expect(unbound.lastActivityAt).toBeUndefined();

    // 切换设备且未上报平台时不沿用旧平台
    const switched = reduceComputerPreviewState(state, {
      type: "message",
      message: { type: "state", taskId: "t1", status: "live", deviceId: "d2" },
      now: 1_800,
    });
    expect(switched.devicePlatform).toBeUndefined();

    const cleared = reduceComputerPreviewState(state, { type: "frame_cleared" });
    expect(cleared.hasFrame).toBe(false);
    expect(cleared.lastFrameSeq).toBeUndefined();
    expect(cleared.pointerMark).toBeUndefined();

    state = reduceComputerPreviewState(state, { type: "stopping", stopping: true, accepted: false });
    expect(state.isStopping).toBe(true);
    expect(state.stopAccepted).toBe(false);
    state = reduceComputerPreviewState(state, { type: "stopping", stopping: true, accepted: true });
    expect(state.stopAccepted).toBe(true);
    state = reduceComputerPreviewState(state, { type: "stopping", stopping: false, accepted: false });
    expect(state.isStopping).toBe(false);
    expect(state.stopAccepted).toBe(false);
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
    expect(placeholderSpec({ linkPhase: "connecting", viewerStatus: undefined }, false)).toEqual({
      spinning: true,
      title: "正在连接画面…",
    });
    // 首次建连失败进入重连且尚无 viewerStatus 时复用「正在连接画面…」
    expect(placeholderSpec({ linkPhase: "reconnecting", viewerStatus: undefined }, false)).toEqual({
      spinning: true,
      title: "正在连接画面…",
    });
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "waiting" }, false)?.title).toBe("等待 bot 选中窗口");
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "live" }, false)?.title).toBe("等待 bot 选中窗口");
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "live" }, true)).toBeNull();
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "paused", reason: "screen_locked" }, false)?.title).toBe("设备已锁屏");
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "paused", reason: "window_hidden" }, false)?.title).toBe("窗口不可见");
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "paused", reason: "window_gone" }, false)?.title).toBe("窗口已关闭");
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "paused", reason: "desktop_scope" }, false)?.title).toBe("桌面级操作不显示画面");
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "paused", reason: "permission" }, false)?.title).toBe("设备未开启录屏权限");
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "paused", reason: "capture_failed" }, false)?.title).toBe("暂时无法获取画面");
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "unsupported" }, false)?.title).toBe("此设备暂不支持实时画面");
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

  it("adapts lock, permission, and unsupported placeholder copy by devicePlatform", () => {
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "paused", reason: "screen_locked", devicePlatform: "macos" }, false)).toMatchObject({
      title: "Mac 已锁屏",
      detail: "解锁后画面会自动恢复。",
    });
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "paused", reason: "screen_locked", devicePlatform: "windows" }, false)?.title).toBe("Windows 已锁屏");
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "paused", reason: "screen_locked", devicePlatform: "linux" }, false)?.title).toBe("Linux 已锁屏");

    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "paused", reason: "permission", devicePlatform: "macos" }, false)).toMatchObject({
      title: "Mac 未开启录屏权限",
      detail: "在 Mac 的系统设置中给 NexBot 开启「录屏与系统录音」。",
    });
    const winPerm = placeholderSpec({ linkPhase: "open", viewerStatus: "paused", reason: "permission", devicePlatform: "windows" }, false);
    expect(winPerm).toMatchObject({
      title: "Windows 无法获取画面权限",
      detail: "请确认应用权限与当前桌面会话。",
    });
    expect(winPerm?.detail).not.toContain("录屏与系统录音");
    const linuxPerm = placeholderSpec({ linkPhase: "open", viewerStatus: "paused", reason: "permission", devicePlatform: "linux" }, false);
    expect(linuxPerm).toMatchObject({
      title: "Linux 未开启录屏权限",
      detail: "请在系统设置中授予画面权限。",
    });
    const unknownPerm = placeholderSpec({ linkPhase: "open", viewerStatus: "paused", reason: "permission" }, false);
    expect(unknownPerm).toMatchObject({
      title: "设备未开启录屏权限",
      detail: "请在设备系统设置中授予画面权限。",
    });

    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "unsupported", devicePlatform: "macos" }, false)).toMatchObject({
      title: "这台设备暂不支持实时画面",
      detail: "请把 Mac 上的 NexBot 更新到最新版本。",
    });
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "unsupported", devicePlatform: "windows" }, false)).toMatchObject({
      title: "此设备暂不支持实时画面",
      detail: "请把 Windows 上的 NexBot 更新到最新版本。",
    });
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "unsupported", devicePlatform: "linux" }, false)).toMatchObject({
      title: "此设备暂不支持实时画面",
      detail: "仍可查看操作步骤。",
    });
    expect(placeholderSpec({ linkPhase: "open", viewerStatus: "unsupported" }, false)).toMatchObject({
      title: "此设备暂不支持实时画面",
      detail: "仍可查看操作步骤。",
    });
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

  it("includes background, routine, delegation, and topic tasks for botId and aligns tie-breaking with iOS", () => {
    const tasks = [
      { id: "t-other-bot", bot_id: "b2", origin: "owner", status: "running", computer_device_id: "d1", created_at: 9999, ended_at: null },
      { id: "t-no-date", bot_id: "b1", origin: "job", status: "running", computer_device_id: "d1", created_at: null, ended_at: null },
      { id: "t-zero-date", bot_id: "b1", origin: "routine", status: "running", computer_device_id: "d1", created_at: 0, ended_at: null },
      { id: "t-delegated-first", bot_id: "b1", origin: "delegation", status: "running", computer_device_id: "d2", computer_device_name: "Mac B", created_at: 4000, ended_at: null },
      { id: "t-owner-tie", bot_id: "b1", origin: "owner", status: "running", computer_device_id: "d1", computer_device_name: "Mac A", created_at: 4000, ended_at: null },
    ];
    // 不限 origin，按 botId 筛选，created_at 相同保留先出现项（与 iOS activeComputerTask 一致）
    expect(findActiveComputerTask(tasks, [], "b1")).toEqual({
      taskId: "t-delegated-first",
      deviceId: "d2",
      deviceName: "Mac B",
    });

    // 有合法 created_at（含 0）的任务优先于缺失 created_at 的任务
    expect(
      findActiveComputerTask(
        [
          { id: "t-missing", bot_id: "b1", origin: "job", status: "running", computer_device_id: "d1", ended_at: null },
          { id: "t-zero", bot_id: "b1", origin: "routine", status: "running", computer_device_id: "d1", created_at: 0, ended_at: null },
        ],
        [],
        "b1",
      )?.taskId,
    ).toBe("t-zero");

    // 后台任务单独存在时也显示入口
    expect(
      findActiveComputerTask(
        [{ id: "t-job", bot_id: "b1", origin: "job", status: "running", computer_device_id: "d1", created_at: 1000, ended_at: null }],
        [{ id: "d1", name: "Mac mini" }],
        "b1",
      ),
    ).toEqual({ taskId: "t-job", deviceId: "d1", deviceName: "Mac mini" });
  });

  it("populates devicePlatform from task or device and trims taskSummary to 48 chars", () => {
    const longObjective = `  ${"a".repeat(60)}  `;
    expect(
      findActiveComputerTask(
        [
          {
            id: "t-win",
            status: "running",
            computer_device_id: "d1",
            computer_device_name: "Office PC",
            objective: longObjective,
            created_at: 1000,
            ended_at: null,
          },
        ],
        [{ id: "d1", name: "Office PC", platform: "Windows" }],
      ),
    ).toEqual({
      taskId: "t-win",
      deviceId: "d1",
      deviceName: "Office PC",
      devicePlatform: "windows",
      taskSummary: "a".repeat(48),
    });

    expect(
      findActiveComputerTask(
        [
          {
            id: "t-mac",
            status: "running",
            computer_device_id: "d1",
            computer_device_name: "Mac mini",
            computer_device_platform: "macos",
            created_at: 1000,
            ended_at: null,
          },
        ],
        [{ id: "d1", name: "Wrong", platform: "linux" }],
      )?.devicePlatform,
    ).toBe("macos");
  });
});
