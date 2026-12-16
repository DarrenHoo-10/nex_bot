/**
 * Live preview of a bot operating a computer, watched read-only by the owner (first client: the iPhone app).
 *
 * Path of a frame: NexComputer `frame/capture` on the Mac → device node (`computer.frame` over DCP) → Core
 * (`ComputerPreviewHub`) → viewer WebSocket `COMPUTER_STREAM_PATH`. Frames live only in memory: they never reach
 * the model, the database, logs or tool results. A viewer cannot send input; the only action is the existing task
 * cancel (`POST /api/cancel`).
 *
 * Who decides what:
 * - Core decides whether a stream may run (owner session, task still running, task used this device for
 *   `device.computer`, device online and declared `computerPreview`) and tells the device to start/stop.
 * - The device decides which window: the window resolved by the most recent `device.computer` call it executed.
 *   It only ever captures a window (`pid` + `window_id`), never a whole display.
 */

// ---------------------------------------------------------------------------------------------------------------
// Pacing and limits
// ---------------------------------------------------------------------------------------------------------------

/** Minimum gap between two captures on the device (at most 4 per second). */
export const PREVIEW_FRAME_INTERVAL_MS = 250;
/** While the picture is unchanged the device still sends a tick this often, so viewers know the stream is alive. */
export const PREVIEW_TICK_MS = 2_000;
/** Core re-sends `active: true` this often while a stream should run. */
export const PREVIEW_KEEPALIVE_MS = 10_000;
/** A device stops a stream on its own when no keepalive arrived for this long (Core crashed or lost track). */
export const PREVIEW_IDLE_STOP_MS = 30_000;
/** Capture size and quality passed to NexComputer `frame/capture`. */
export const PREVIEW_MAX_DIMENSION = 960;
export const PREVIEW_JPEG_QUALITY = 0.55;
/** Frames larger than this (decoded JPEG bytes) are dropped by the device and by Core. */
export const PREVIEW_MAX_JPEG_BYTES = 1_500_000;
/** The device skips a capture while its DCP socket has more than this buffered. Core does the same per viewer. */
export const PREVIEW_MAX_BUFFERED_BYTES = 512 * 1024;
/** Core re-checks every open viewer (session, task, device) this often. */
export const PREVIEW_RECHECK_MS = 5_000;
/** Most recent steps replayed to a viewer when it connects. */
export const PREVIEW_STEP_HISTORY = 5;
/** How long a viewer shows the marker of a pointer step. */
export const PREVIEW_POINTER_MARK_MS = 1_200;

// ---------------------------------------------------------------------------------------------------------------
// Device ↔ Core (DCP JSON text messages)
// ---------------------------------------------------------------------------------------------------------------

/** Device `hello` gains `computerPreview: true` when its driver supports `frame/capture` (NexComputer, not cua). */
export type ComputerPreviewHello = { computerPreview?: boolean };

/** Core → device. `active: false` (or no keepalive for PREVIEW_IDLE_STOP_MS) stops the stream. */
export type ComputerPreviewControl = { type: "computer.preview"; streamId: string; active: boolean };

export type ComputerPreviewPauseReason =
  | "no_window" // no device.computer call has resolved a window yet
  | "desktop_scope" // the latest call works on the desktop, not a window
  | "window_gone" // the window closed
  | "window_hidden" // minimized or on another Space
  | "screen_locked"
  | "permission" // Screen Recording not granted
  | "capture_failed";

/** Device → Core. A new picture (`jpeg` set) or a liveness tick for an unchanged picture (`jpeg` absent). */
export type ComputerFrameMessage = {
  type: "computer.frame";
  streamId: string;
  /** Increases by one per message on a stream. */
  seq: number;
  /** The `device.computer` call whose resolved window this is. Core forwards only frames of the watched task. */
  callId: string;
  capturedAt: number;
  window: { pid: number; windowId: number; app?: string; title?: string };
  width: number;
  height: number;
  /** Base64 JPEG; absent on ticks. */
  jpeg?: string;
};

/** Device → Core. Sent once when the stream cannot show a picture, and again whenever the reason changes. */
export type ComputerPreviewPausedMessage = {
  type: "computer.preview.paused";
  streamId: string;
  callId?: string;
  reason: ComputerPreviewPauseReason;
};

export type DeviceToCorePreviewMessage = ComputerFrameMessage | ComputerPreviewPausedMessage;

// ---------------------------------------------------------------------------------------------------------------
// Core ↔ viewer (WebSocket `COMPUTER_STREAM_PATH?taskId=<id>`, owner session; Bearer for native clients)
// ---------------------------------------------------------------------------------------------------------------

export const COMPUTER_STREAM_PATH = "/api/computer/stream";

export type ViewerStatus =
  | "waiting" // the task has not touched a window on a device yet, or the device has not sent a frame yet
  | "live"
  | "paused" // see `reason` (a ComputerPreviewPauseReason)
  | "unsupported" // the device cannot stream (cua driver or an older NexBot)
  | "ended"; // see `reason` (a ViewerEndReason); Core closes the socket right after

export type ViewerEndReason =
  | "finished" // the task ended normally
  | "cancelled"
  | "failed"
  | "device_offline"
  | "session_lost" // logout, revoke, expired login
  | "not_found"; // no such task in this workspace, or it never ran

/** Core → viewer, JSON text messages. */
export type ViewerMessage =
  | {
      type: "state";
      taskId: string;
      status: ViewerStatus;
      reason?: ComputerPreviewPauseReason | ViewerEndReason;
      deviceId?: string;
      deviceName?: string;
      app?: string;
      title?: string;
    }
  | {
      type: "step";
      callId: string;
      /** Same wording as the chat's tool steps (`summarizeComputerCall`). */
      text: string;
      status: "running" | "done" | "failed" | "unknown";
      at: number;
      /** Where a finished click, scroll, drag or move landed. Sent on live `done` steps only, never replayed. */
      pointer?: ComputerPointer;
    }
  | { type: "tick"; capturedAt: number }
  | { type: "pong" };

/** Fractions (0…1) of the previewed window, origin top-left, so `x * frameWidth` is the pixel in the frame. */
export type ComputerPointer = { x: number; y: number };

/** The `pointer` a driver reports in a tool result's `structured`, if it is a valid fraction pair. */
export function parseComputerPointer(value: unknown): ComputerPointer | undefined {
  if (!value || typeof value !== "object" || Array.isArray(value)) return undefined;
  const { x, y } = value as { x?: unknown; y?: unknown };
  const fraction = (n: unknown): n is number => typeof n === "number" && Number.isFinite(n) && n >= 0 && n <= 1;
  return fraction(x) && fraction(y) ? { x, y } : undefined;
}

/** Viewer → Core. Anything else closes the socket with code 1008. */
export type ViewerClientMessage = { type: "ping" };

/** Binary viewer frame: [u8 kind][u32 LE seq][u16 LE width][u16 LE height][f64 LE capturedAt][JPEG bytes]. */
export const VIEWER_FRAME_KIND = 0x21;
export const VIEWER_FRAME_HEADER_BYTES = 17;

export type ViewerFrame = { seq: number; width: number; height: number; capturedAt: number; jpeg: Uint8Array };

export function encodeViewerFrame(frame: ViewerFrame): Uint8Array {
  const out = new Uint8Array(VIEWER_FRAME_HEADER_BYTES + frame.jpeg.byteLength);
  const view = new DataView(out.buffer);
  view.setUint8(0, VIEWER_FRAME_KIND);
  view.setUint32(1, frame.seq >>> 0, true);
  view.setUint16(5, Math.min(0xffff, Math.max(0, Math.round(frame.width))), true);
  view.setUint16(7, Math.min(0xffff, Math.max(0, Math.round(frame.height))), true);
  view.setFloat64(9, frame.capturedAt, true);
  out.set(frame.jpeg, VIEWER_FRAME_HEADER_BYTES);
  return out;
}

export function decodeViewerFrame(bytes: Uint8Array): ViewerFrame | null {
  if (bytes.byteLength <= VIEWER_FRAME_HEADER_BYTES) return null;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  if (view.getUint8(0) !== VIEWER_FRAME_KIND) return null;
  return {
    seq: view.getUint32(1, true),
    width: view.getUint16(5, true),
    height: view.getUint16(7, true),
    capturedAt: view.getFloat64(9, true),
    jpeg: bytes.subarray(VIEWER_FRAME_HEADER_BYTES),
  };
}
