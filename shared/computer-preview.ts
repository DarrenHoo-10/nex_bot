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
/** Hard upper bound on a single preview frame edge (pixels) and total pixel count to block decode bombs. */
export const PREVIEW_MAX_FRAME_EDGE = 4096;
export const PREVIEW_MAX_FRAME_PIXELS = 4_194_304;
/** Maximum unsigned 32-bit sequence number carried in the binary viewer frame header. */
export const PREVIEW_MAX_SEQ = 0xffff_ffff;
/** Maximum number of allowed call IDs carried in a single `computer.preview` control message. */
export const PREVIEW_MAX_ALLOWED_CALL_IDS = 256;
/** Preview control protocol version negotiated in device `hello` (`computerPreviewVersion`). */
export const COMPUTER_PREVIEW_PROTOCOL_VERSION = 1;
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

/** Target computer OS reported by Core to viewers (distinct from Electron viewer host `win32`). */
export type ComputerDevicePlatform = "windows" | "macos" | "linux";

export function normalizeComputerDevicePlatform(value: unknown): ComputerDevicePlatform | undefined {
  if (typeof value !== "string") return undefined;
  const normalized = value.trim().toLowerCase();
  if (normalized === "windows" || normalized === "macos" || normalized === "linux") return normalized;
  return undefined;
}

/** Device `hello` gains `computerPreview: true` and `computerPreviewVersion: 1` when its driver supports `frame/capture`. */
export type ComputerPreviewHello = { computerPreview?: boolean; computerPreviewVersion?: number };

/** Core → device. `active: false` (or no keepalive for PREVIEW_IDLE_STOP_MS) stops the stream. */
export type ComputerPreviewControl = {
  type: "computer.preview";
  streamId: string;
  active: boolean;
  /** Monotonic per-stream version for `allowedCallIds` / `resync` updates. */
  version?: number;
  /** Delivered `device.computer` call IDs currently watched on this device; fail-closed when empty/absent on active streams. */
  allowedCallIds?: string[];
  /** When true, resets hash and pause deduplication so newly joined viewers immediately receive a full frame or pause. */
  resync?: boolean;
};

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
  /** Monotonic preview target generation on the sending device (positive safe integer). */
  generation?: number;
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
  /** Monotonic preview target generation on the sending device (positive safe integer). */
  generation?: number;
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
      devicePlatform?: ComputerDevicePlatform;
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

/** Viewer → Core (strictly read-only; `resync` is rate-limited on Core to recover from decode failures). Anything else closes with 1008. */
export type ViewerClientMessage = { type: "ping" } | { type: "resync" };

/** Binary viewer frame: [u8 kind][u32 LE seq][u16 LE width][u16 LE height][f64 LE capturedAt][JPEG bytes]. */
export const VIEWER_FRAME_KIND = 0x21;
export const VIEWER_FRAME_HEADER_BYTES = 17;

export type ViewerFrame = { seq: number; width: number; height: number; capturedAt: number; jpeg: Uint8Array };

/** Parses pixel dimensions from a JPEG SOF segment without decoding entropy data. Returns `null` if malformed. */
export function parseJpegDimensions(bytes: Uint8Array): { width: number; height: number } | null {
  if (bytes.byteLength < 4 || bytes[0] !== 0xff || bytes[1] !== 0xd8) return null;
  let i = 2;
  while (i < bytes.byteLength) {
    if (bytes[i] !== 0xff) return null;
    while (i < bytes.byteLength && bytes[i] === 0xff) i++;
    if (i >= bytes.byteLength) return null;
    const marker = bytes[i++];
    if (marker === 0x00 || marker === 0xd9 || marker === 0xda) return null;
    if (marker === 0x01 || (marker >= 0xd0 && marker <= 0xd8)) continue;
    if (i + 2 > bytes.byteLength) return null;
    const segLen = (bytes[i] << 8) | bytes[i + 1];
    if (segLen < 2 || i + segLen > bytes.byteLength) return null;
    const isSof =
      (marker >= 0xc0 && marker <= 0xc3) ||
      (marker >= 0xc5 && marker <= 0xc7) ||
      (marker >= 0xc9 && marker <= 0xcb) ||
      (marker >= 0xcd && marker <= 0xcf);
    if (isSof) {
      if (segLen < 7) return null;
      const height = (bytes[i + 3] << 8) | bytes[i + 4];
      const width = (bytes[i + 5] << 8) | bytes[i + 6];
      if (width < 1 || height < 1) return null;
      return { width, height };
    }
    i += segLen;
  }
  return null;
}

export function isValidPreviewDimensions(width: unknown, height: unknown): width is number {
  return (
    typeof width === "number" &&
    typeof height === "number" &&
    Number.isSafeInteger(width) &&
    Number.isSafeInteger(height) &&
    width >= 1 &&
    height >= 1 &&
    width <= PREVIEW_MAX_FRAME_EDGE &&
    height <= PREVIEW_MAX_FRAME_EDGE &&
    width * height <= PREVIEW_MAX_FRAME_PIXELS
  );
}

export function encodeViewerFrame(frame: ViewerFrame): Uint8Array {
  if (!Number.isSafeInteger(frame.seq) || frame.seq < 0 || frame.seq > PREVIEW_MAX_SEQ) {
    throw new RangeError("ViewerFrame seq must be an unsigned 32-bit integer");
  }
  if (!isValidPreviewDimensions(frame.width, frame.height)) {
    throw new RangeError("ViewerFrame width/height must be valid positive integers within limits");
  }
  if (!Number.isFinite(frame.capturedAt) || frame.capturedAt < 0) {
    throw new RangeError("ViewerFrame capturedAt must be a finite non-negative number");
  }
  if (frame.jpeg.byteLength < 1 || frame.jpeg.byteLength > PREVIEW_MAX_JPEG_BYTES) {
    throw new RangeError("ViewerFrame jpeg byteLength out of bounds");
  }
  const dims = parseJpegDimensions(frame.jpeg);
  if (!dims || dims.width !== frame.width || dims.height !== frame.height) {
    throw new RangeError("ViewerFrame jpeg dimensions do not match header");
  }
  const out = new Uint8Array(VIEWER_FRAME_HEADER_BYTES + frame.jpeg.byteLength);
  const view = new DataView(out.buffer);
  view.setUint8(0, VIEWER_FRAME_KIND);
  view.setUint32(1, frame.seq, true);
  view.setUint16(5, frame.width, true);
  view.setUint16(7, frame.height, true);
  view.setFloat64(9, frame.capturedAt, true);
  out.set(frame.jpeg, VIEWER_FRAME_HEADER_BYTES);
  return out;
}

export function decodeViewerFrame(bytes: Uint8Array): ViewerFrame | null {
  if (bytes.byteLength <= VIEWER_FRAME_HEADER_BYTES) return null;
  if (bytes.byteLength - VIEWER_FRAME_HEADER_BYTES > PREVIEW_MAX_JPEG_BYTES) return null;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  if (view.getUint8(0) !== VIEWER_FRAME_KIND) return null;
  const seq = view.getUint32(1, true);
  const width = view.getUint16(5, true);
  const height = view.getUint16(7, true);
  const capturedAt = view.getFloat64(9, true);
  if (!isValidPreviewDimensions(width, height)) return null;
  if (!Number.isFinite(capturedAt) || capturedAt < 0) return null;
  const jpeg = bytes.subarray(VIEWER_FRAME_HEADER_BYTES);
  const dims = parseJpegDimensions(jpeg);
  if (!dims || dims.width !== width || dims.height !== height) return null;
  return { seq, width, height, capturedAt, jpeg };
}
