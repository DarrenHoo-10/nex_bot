import { afterEach, expect, it, vi } from "vitest";
import { cliRef } from "../../../shared/cli-agents.ts";
import { StreamObserver } from "./stream-observer.ts";

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

it("clears live TPS on turn end and waits for fresh chunks in the next turn", () => {
  const start = 10_000;
  const clock = vi.spyOn(Date, "now").mockReturnValue(start);
  const onTelemetry = vi.fn();
  const observer = new StreamObserver({ onTelemetry });
  const ref = cliRef("zcode", "live-speed");
  const chunk = { engine: "zcode", nativeId: "live-speed", text: "x".repeat(64), turnStartedAt: start - 100 } as const;
  for (const elapsed of [0, 300, 600]) {
    clock.mockReturnValue(start + elapsed);
    observer.noteExternalChunk(ref, chunk);
  }
  expect(observer.snapshot(ref)).toMatchObject({ streaming: true, liveTps: expect.any(Number) });

  observer.finishExternalStream(ref);
  expect(onTelemetry).toHaveBeenLastCalledWith(ref, expect.objectContaining({ streaming: false, sampleCount: 1 }));
  expect(observer.snapshot(ref)?.liveTps).toBeUndefined();

  clock.mockReturnValue(start + 1200);
  observer.noteExternalChunk(ref, { ...chunk, turnStartedAt: start + 1100 });
  expect(observer.snapshot(ref)).toMatchObject({ streaming: true, medianTps: expect.any(Number) });
  expect(observer.snapshot(ref)?.liveTps).toBeUndefined();
  observer.finishExternalStream(ref);
  expect(observer.snapshot(ref)).toMatchObject({ streaming: false, sampleCount: 1 });
});

it("tracks a change in decode speed and expires the reading during a stall", () => {
  vi.useFakeTimers();
  vi.setSystemTime(10_000);
  const observer = new StreamObserver();
  const ref = cliRef("zcode", "variable-speed");
  const emit = (chars: number) => {
    vi.advanceTimersByTime(500);
    observer.noteExternalChunk(ref, { engine: "zcode", nativeId: "variable-speed", text: "x".repeat(chars) });
  };
  for (let i = 0; i < 3; i++) emit(100);
  expect(observer.snapshot(ref)?.liveTps).toBe(54);
  for (let i = 0; i < 6; i++) emit(20);
  expect(observer.snapshot(ref)?.liveTps).toBe(10.8);
  vi.advanceTimersByTime(2500);
  expect(observer.snapshot(ref)?.liveTps).toBeUndefined();
  expect(observer.snapshot(ref)?.streaming).toBe(false);
  emit(100);
  expect(observer.snapshot(ref)?.liveTps).toBeUndefined();
  observer.finishExternalStream(ref);
});
