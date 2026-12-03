import workletUrl from "./capture-worklet.js?url&no-inline";
import { DICTATION_PATH, DICTATION_SAMPLE_RATE, DICTATION_VERSION, dictationErrors, parseDictationEvent, type DictationCommand } from "../../../shared/dictation";
import type { SocketLike } from "../cli-agents/stream";

type Phase = "starting" | "listening" | "finishing";
interface Callbacks {
  phase(value: Phase): void;
  transcript(text: string): void;
  done(text: string, error?: string): void;
}

function openSocket(): SocketLike {
  const bridge = (window as unknown as { nex?: { platform?: string; openDictationSocket?: () => SocketLike } }).nex;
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

export class DictationRecording {
  private audio?: AudioContext;
  private mic?: MediaStream;
  private node?: AudioWorkletNode;
  private socket?: SocketLike;
  private timer?: ReturnType<typeof setTimeout>;
  private closed = false;
  private phase: Phase = "starting";
  private latest = "";

  constructor(private readonly events: Callbacks) {}

  async start() {
    try {
      if (!navigator.mediaDevices?.getUserMedia || !window.AudioWorkletNode) throw new Error("当前环境无法使用麦克风，请使用 HTTPS 或更新客户端");
      const audio = new AudioContext();
      this.audio = audio;
      // Resume in the original user gesture. A late permission grant must still release its tracks.
      const resume = audio.resume();
      const microphone = navigator.mediaDevices.getUserMedia({ audio: { channelCount: 1, echoCancellation: true, noiseSuppression: true } }).then(stream => {
        if (this.closed) stream.getTracks().forEach(track => track.stop());
        else this.mic = stream;
        return stream;
      });
      const [, stream] = await Promise.all([resume, microphone, audio.audioWorklet.addModule(workletUrl)]);
      if (this.closed) return;
      this.timer = setTimeout(() => this.finish("语音识别连接超时"), 15_000);
      const socket = openSocket();
      this.socket = socket;
      socket.onopen = () => {
        try { command(socket, { type: "start", version: DICTATION_VERSION }); }
        catch { this.finish(dictationErrors.failed); }
      };
      socket.onmessage = ({ data }) => {
        if (this.closed) return;
        try {
          const message = typeof data === "string" ? parseDictationEvent(data) : undefined;
          if (!message) return this.finish(dictationErrors.invalid);
          if (message.type === "error") return this.finish(dictationErrors[message.code]);
          if (message.type === "ready") {
            if (this.phase !== "starting") return this.finish(dictationErrors.invalid);
            clearTimeout(this.timer);
            const source = audio.createMediaStreamSource(stream);
            const node = new AudioWorkletNode(audio, "nexbot-dictation", { channelCount: 1, channelCountMode: "explicit", processorOptions: { targetRate: DICTATION_SAMPLE_RATE } });
            this.node = node;
            node.port.onmessage = ({ data: packet }) => {
              if (this.closed || socket.readyState !== 1) return;
              try {
                if (packet === "flushed") {
                  this.releaseAudio();
                  command(socket, { type: "stop" });
                } else if (packet instanceof ArrayBuffer) {
                  if ((socket.bufferedAmount ?? 0) > 128_000) return this.finish("网络过慢，听写已停止");
                  socket.send(new Uint8Array(packet));
                }
              } catch { this.finish(dictationErrors.failed); }
            };
            node.onprocessorerror = () => this.finish("麦克风录音中断");
            source.connect(node);
            node.connect(audio.destination); // The worklet emits silence.
            this.phase = "listening";
            this.events.phase(this.phase);
          } else {
            if (this.phase === "starting") return this.finish(dictationErrors.invalid);
            this.latest = message.text;
            this.events.transcript(this.latest);
            if (message.final) this.finish();
          }
        } catch { this.finish(dictationErrors.failed); }
      };
      socket.onerror = () => this.finish(dictationErrors.failed);
      socket.onclose = ({ code }) => this.finish(code === 4401 ? dictationErrors.unauthorized : dictationErrors.failed);
      stream.getAudioTracks().forEach(track => { track.onended = () => this.finish("麦克风已断开"); });
    } catch (error) {
      const reason = error instanceof DOMException && ["NotAllowedError", "SecurityError"].includes(error.name)
        ? "请允许使用麦克风" : error instanceof Error ? error.message : "无法启动听写";
      this.finish(reason);
    }
  }

  stop() {
    if (this.phase !== "listening" || this.closed) return;
    this.phase = "finishing";
    this.events.phase(this.phase);
    this.node?.port.postMessage("stop");
    clearTimeout(this.timer);
    this.timer = setTimeout(() => this.finish(dictationErrors.timeout), 9_000);
  }

  private releaseAudio() {
    this.mic?.getTracks().forEach(track => { track.onended = null; track.stop(); });
    this.mic = undefined;
    if (this.node) { this.node.port.onmessage = null; this.node.disconnect(); this.node = undefined; }
    if (this.audio) { void this.audio.close().catch(() => {}); this.audio = undefined; }
  }
  private finish(error?: string) {
    if (this.closed) return;
    this.release();
    this.events.done(error ? "" : this.latest, error);
  }
  cancel() {
    if (this.socket?.readyState === 1) {
      try { command(this.socket, { type: "cancel" }); } catch { /* Disconnect also cancels. */ }
    }
    this.release();
  }
  private release() {
    this.closed = true;
    clearTimeout(this.timer);
    this.releaseAudio();
    if (this.socket) {
      this.socket.onopen = this.socket.onmessage = this.socket.onclose = this.socket.onerror = null;
      this.socket.close();
      this.socket = undefined;
    }
  }
}
