import workletUrl from "./capture-worklet.js?url&no-inline";
import type { DictationAudioCache } from "./audio-context";
import { DICTATION_PATH, DICTATION_SAMPLE_RATE, DICTATION_VERSION, dictationErrors, parseDictationEvent, type DictationCommand } from "../../../shared/dictation";
import type { SocketLike } from "../cli-agents/stream";

interface Callbacks {
  level(value: number): void;
  listening?(): void;
  ready?(): void;
  preview?(text: string): void;
  done(text: string, error?: string): void;
}

type DictationBridge = {
  platform?: string;
  openDictationSocket?: () => SocketLike;
  ensureMicrophone?: () => Promise<string | boolean>;
};

function dictationBridge(): DictationBridge | undefined {
  return (window as unknown as { nex?: DictationBridge }).nex;
}

function openSocket(): SocketLike {
  const bridge = dictationBridge();
  if (bridge?.platform === "android") {
    if (!bridge.openDictationSocket) throw new Error("请更新 Android 客户端以使用听写");
    return bridge.openDictationSocket();
  }
  const url = new URL(DICTATION_PATH, location.href);
  url.protocol = location.protocol === "https:" ? "wss:" : "ws:";
  return new WebSocket(url) as unknown as SocketLike;
}

function command(socket: SocketLike, message: DictationCommand) {
  socket.send(JSON.stringify(message));
}

function microphoneLevel(packet: ArrayBuffer) {
  const samples = new Int16Array(packet);
  let energy = 0;
  for (const sample of samples) energy += (sample / 32768) ** 2;
  const rms = Math.sqrt(energy / samples.length);
  return Math.min(1, Math.max(0, (20 * Math.log10(Math.max(rms, 0.0001)) + 54) / 48));
}

function startupError(error: unknown) {
  if (error instanceof DOMException) {
    switch (error.name) {
      case "NotAllowedError":
      case "SecurityError": return "麦克风访问被拒绝，请检查权限和系统麦克风开关";
      case "NotFoundError": return "未找到可用的麦克风";
      case "NotReadableError": return "无法启动麦克风，请检查是否被其他应用占用";
      case "AbortError": return "录音启动已中断，请重新按住说话";
      default: return "录音初始化失败，请重试";
    }
  }
  return error instanceof Error && error.message.trim() ? error.message : "无法启动听写";
}

const audioStartupTimeout = 8_000;
const connectTimeout = 15_000;
const maxQueuedBytes = DICTATION_SAMPLE_RATE * 2 * (connectTimeout / 1000);
const maxConnectionAttempts = 3;
const retryConnectionDelays = [150, 450];
/** Tracks Android bridge ensureMicrophone instances that already confirmed RECORD_AUDIO so
 * subsequent presses call getUserMedia synchronously inside the original touch gesture. */
const grantedMicBridges = new WeakSet<object>();

export class DictationRecording {
  private readonly pressedAt = performance.now();
  private audio?: AudioContext;
  private mic?: MediaStream;
  private source?: MediaStreamAudioSourceNode;
  private node?: AudioWorkletNode;
  private socket?: SocketLike;
  private timer?: ReturnType<typeof setTimeout>;
  private audioDeadline?: ReturnType<typeof setTimeout>;
  private receivedAudio = false;
  private retryWrite?: ReturnType<typeof setTimeout>;
  private readonly packets: Uint8Array[] = [];
  private queuedBytes = 0;
  private ready = false;
  private permissionPending = false;
  private startSent = false;
  private flushed = false;
  private stopRequested = false;
  private stopSent = false;
  private connectionAttempts = 0;
  private connectionDeadline = 0;
  private retryConnection?: ReturnType<typeof setTimeout>;
  private closed = false;

  constructor(private readonly events: Callbacks, private readonly audioCache: DictationAudioCache) {}

  get awaitingPermission() { return this.permissionPending; }

  async start() {
    try {
      if (!navigator.mediaDevices?.getUserMedia || !window.AudioWorkletNode) throw new Error("当前环境无法使用麦克风，请使用 HTTPS 或更新客户端");
      const cached = this.audioCache.take();
      const audio = cached ?? new AudioContext();
      this.audio = audio;
      // Request access in the original gesture. A late permission grant must release its tracks.
      const resume = audio.resume();
      const worklet = cached ? undefined : audio.audioWorklet.addModule(workletUrl);
      // Permission, device acquisition and worklet startup can all stall before the first audio frame.
      this.audioDeadline = setTimeout(() => {
        this.finish("", this.node ? "麦克风未返回音频，请重试" : "麦克风启动超时，请重新按住说话");
      }, audioStartupTimeout);
      this.permissionPending = true;
      const bridge = dictationBridge();
      const ensureMic = bridge?.platform === "android" ? bridge.ensureMicrophone : undefined;
      const requestMedia = async () => {
        if (ensureMic && !grantedMicBridges.has(ensureMic)) {
          const permission = await ensureMic();
          if (this.closed) return undefined;
          if (permission === "settings") throw new Error("请在系统设置中允许 NexBot 使用麦克风");
          if (permission !== "granted" && permission !== true) throw new Error("请允许使用麦克风");
          grantedMicBridges.add(ensureMic);
          this.permissionPending = false;
        }
        try {
          return await navigator.mediaDevices.getUserMedia({ audio: { channelCount: 1, echoCancellation: true, noiseSuppression: true } });
        } catch (err) {
          if (ensureMic && grantedMicBridges.has(ensureMic) && err instanceof DOMException && (err.name === "NotAllowedError" || err.name === "SecurityError")) {
            grantedMicBridges.delete(ensureMic);
            if (this.closed) return undefined;
            this.permissionPending = true;
            const permission = await ensureMic();
            if (this.closed) return undefined;
            if (permission === "settings") throw new Error("请在系统设置中允许 NexBot 使用麦克风");
            if (permission !== "granted" && permission !== true) throw new Error("请允许使用麦克风");
            grantedMicBridges.add(ensureMic);
            this.permissionPending = false;
            return await navigator.mediaDevices.getUserMedia({ audio: { channelCount: 1, echoCancellation: true, noiseSuppression: true } });
          }
          throw err;
        }
      };
      const microphone = requestMedia().then(stream => {
        this.permissionPending = false;
        if (!stream) return undefined;
        if (this.closed) stream.getTracks().forEach(track => track.stop());
        else {
          this.mic = stream;
          stream.getAudioTracks().forEach(track => { track.onended = () => this.finish("", "麦克风已断开"); });
          // The permission prompt has finished. Connect while Web Audio prepares its processor.
          this.connect();
        }
        return stream;
      }, error => {
        this.permissionPending = false;
        throw error;
      });
      const [, stream] = await Promise.all([resume, microphone, worklet]);
      if (this.closed || !stream) return;

      const node = new AudioWorkletNode(audio, "nexbot-dictation", { channelCount: 1, channelCountMode: "explicit", processorOptions: { targetRate: DICTATION_SAMPLE_RATE } });
      this.node = node;
      node.port.onmessage = ({ data }) => {
        if (this.closed) return;
        if (data === "flushed") {
          if (!this.receivedAudio) return this.finish("", "麦克风未返回音频，请重试");
          this.flushed = true;
          this.releaseAudio(true);
        } else if (data instanceof ArrayBuffer && data.byteLength) {
          if (!this.receivedAudio) {
            this.receivedAudio = true;
            clearTimeout(this.audioDeadline);
            console.debug("[dictation] press-to-first-audio", Math.round(performance.now() - this.pressedAt), "ms");
          }
          this.events.level(microphoneLevel(data));
          this.queuedBytes += data.byteLength;
          if (this.queuedBytes > maxQueuedBytes) return this.finish("", "网络过慢，听写已停止");
          this.packets.push(new Uint8Array(data));
        }
        this.writePending();
      };
      node.onprocessorerror = () => this.finish("", "麦克风录音中断");
      // Meter and capture the first word while the recognizer connects.
      this.source = audio.createMediaStreamSource(stream);
      this.source.connect(node);
      node.connect(audio.destination); // The worklet emits silence.
      this.events.listening?.();
      this.startRecognition();
    } catch (error) {
      this.finish("", startupError(error));
    }
  }

  private connect() {
    if (this.closed) return;
    if (!this.connectionDeadline) this.connectionDeadline = performance.now() + connectTimeout;
    const remaining = this.connectionDeadline - performance.now();
    if (remaining <= 0 || this.connectionAttempts >= maxConnectionAttempts) {
      this.finish("", remaining <= 0 ? "语音识别连接超时" : dictationErrors.failed);
      return;
    }
    this.connectionAttempts++;
    clearTimeout(this.timer);
    this.timer = setTimeout(() => this.finish("", "语音识别连接超时"), remaining);
    let socket: SocketLike;
    try {
      socket = openSocket();
    } catch {
      this.retryConnectionAfterFailure(undefined);
      return;
    }
    this.socket = socket;
    const current = () => !this.closed && this.socket === socket;
    socket.onopen = () => { if (current()) this.startRecognition(); };
    socket.onmessage = ({ data }) => {
      if (!current()) return;
      const event = typeof data === "string" ? parseDictationEvent(data) : undefined;
      if (!event) return this.finish("", dictationErrors.invalid);
      if (event.type === "error") return this.finish("", dictationErrors[event.code]);
      if (event.type === "ready") {
        if (!this.startSent || this.ready) return this.finish("", dictationErrors.invalid);
        clearTimeout(this.timer);
        this.ready = true;
        console.debug("[dictation] press-to-service-ready", Math.round(performance.now() - this.pressedAt), "ms");
        this.events.ready?.();
        if (this.stopRequested) this.waitForFinal();
        this.writePending();
      } else if (!this.ready) {
        this.finish("", dictationErrors.invalid);
      } else if (event.final) {
        this.finish(event.text);
      } else {
        this.events.preview?.(event.text);
      }
    };
    socket.onerror = () => { if (current()) this.retryConnectionAfterFailure(socket); };
    socket.onclose = ({ code }) => {
      if (!current()) return;
      if (code === 4401) this.finish("", dictationErrors.unauthorized);
      else this.retryConnectionAfterFailure(socket);
    };
  }

  private retryConnectionAfterFailure(socket: SocketLike | undefined) {
    if (this.closed) return;
    if (socket && this.socket !== socket) return;
    const wasReady = this.ready;
    if (socket) {
      socket.onopen = socket.onmessage = socket.onclose = socket.onerror = null;
      try { socket.close(); } catch { /* already closed */ }
    }
    this.socket = undefined;
    if (wasReady || this.stopRequested && this.connectionAttempts >= maxConnectionAttempts) {
      this.finish("", dictationErrors.failed);
      return;
    }
    // A new WebSocket needs its own protocol start frame. Audio packets stay
    // queued and will be sent after the replacement socket reports ready.
    this.startSent = false;
    const delay = retryConnectionDelays[this.connectionAttempts - 1];
    if (delay === undefined || this.connectionDeadline - performance.now() <= delay) {
      this.finish("", dictationErrors.failed);
      return;
    }
    clearTimeout(this.timer);
    this.retryConnection = setTimeout(() => {
      this.retryConnection = undefined;
      this.connect();
    }, delay);
  }

  private startRecognition() {
    const socket = this.socket;
    // A short hold may have flushed all its audio before the upgrade completes.
    if ((!this.node && !this.flushed) || this.startSent || socket?.readyState !== 1) return;
    this.startSent = true;
    try { command(socket, { type: "start", version: DICTATION_VERSION }); }
    catch { this.finish("", dictationErrors.failed); }
  }

  private writePending() {
    const socket = this.socket;
    if (!this.ready || !socket || this.closed || this.stopSent) return;
    try {
      while (this.packets.length && (socket.bufferedAmount ?? 0) < 128_000) {
        const packet = this.packets.shift()!;
        socket.send(packet);
        this.queuedBytes -= packet.byteLength;
      }
      if (this.packets.length) {
        this.retryWrite ??= setTimeout(() => { this.retryWrite = undefined; this.writePending(); }, 40);
      } else if (this.flushed) {
        this.stopSent = true;
        command(socket, { type: "stop" });
        this.waitForFinal();
      }
    } catch { this.finish("", dictationErrors.failed); }
  }

  stop() {
    if (this.closed || this.stopRequested) return;
    this.stopRequested = true;
    if (!this.node) { this.finish("", "麦克风尚未就绪，请重新按住说话"); return; }
    try { this.node.port.postMessage("stop"); }
    catch { this.finish("", "麦克风录音中断，请重试"); return; }
    // A stuck audio render thread or a stalled transport must also release the microphone.
    if (this.ready || !this.timer) this.waitForFinal();
  }

  private waitForFinal() {
    clearTimeout(this.timer);
    this.timer = setTimeout(() => this.finish("", dictationErrors.timeout), 9_000);
  }

  cancel() {
    if (this.socket?.readyState === 1) {
      try { command(this.socket, { type: "cancel" }); } catch { /* Closing the socket also cancels. */ }
    }
    this.release();
  }

  private releaseAudio(reuseContext = false) {
    this.mic?.getTracks().forEach(track => { track.onended = null; track.stop(); });
    this.mic = undefined;
    this.source?.disconnect();
    this.source = undefined;
    if (this.node) {
      this.node.onprocessorerror = null;
      this.node.port.onmessage = null;
      this.node.port.close();
      this.node.disconnect();
      this.node = undefined;
    }
    if (this.audio) {
      if (reuseContext) this.audioCache.store(this.audio);
      else void this.audio.close().catch(() => {});
      this.audio = undefined;
    }
  }

  private finish(text: string, error?: string) {
    if (this.closed) return;
    this.release();
    this.events.done(text, error);
  }

  private release() {
    this.closed = true;
    this.permissionPending = false;
    clearTimeout(this.audioDeadline);
    clearTimeout(this.timer);
    clearTimeout(this.retryWrite);
    clearTimeout(this.retryConnection);
    this.packets.length = 0;
    this.releaseAudio();
    if (this.socket) {
      this.socket.onopen = this.socket.onmessage = this.socket.onclose = this.socket.onerror = null;
      this.socket.close();
      this.socket = undefined;
    }
  }
}
