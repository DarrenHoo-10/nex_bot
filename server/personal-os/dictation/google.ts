import type { protos, v2 } from "@google-cloud/speech";
import { DICTATION_MAX_MS, DICTATION_SAMPLE_RATE } from "../../../shared/dictation.ts";
import type { DictationProvider, RecognitionEvents, RecognitionSession } from "./provider.ts";

type GoogleRequest = protos.google.cloud.speech.v2.IStreamingRecognizeRequest;
type GoogleResponse = protos.google.cloud.speech.v2.IStreamingRecognizeResponse;
type GoogleStream = ReturnType<v2.SpeechClient["_streamingRecognize"]>;
const PACKET_BYTES = 12 * 1024; // The v2 audio field allows up to 15 KB.
const MAX_QUEUED_BYTES = DICTATION_SAMPLE_RATE * 2 * 4;

export function googleFromEnv(env: NodeJS.ProcessEnv, hotwords: string[]): DictationProvider | undefined {
  const projectId = env.NEXBOT_GOOGLE_STT_PROJECT_ID?.trim() || env.GOOGLE_CLOUD_PROJECT?.trim();
  const location = env.NEXBOT_GOOGLE_STT_LOCATION?.trim() || "us";
  if (!projectId || !/^[a-z0-9][a-z0-9.:-]*$/i.test(projectId) || !/^[a-z][a-z0-9-]*$/.test(location)) return;
  const apiEndpoint = location === "global" ? "speech.googleapis.com" : `${location}-speech.googleapis.com`;
  const recognizer = `projects/${projectId}/locations/${location}/recognizers/_`;
  const request: GoogleRequest = {
    recognizer,
    streamingConfig: {
      config: {
        explicitDecodingConfig: { encoding: "LINEAR16", sampleRateHertz: DICTATION_SAMPLE_RATE, audioChannelCount: 1 },
        model: env.NEXBOT_GOOGLE_STT_MODEL?.trim() || "chirp_3",
        languageCodes: [env.NEXBOT_GOOGLE_STT_LANGUAGE?.trim() || "cmn-Hans-CN"],
        features: { enableAutomaticPunctuation: true },
        ...(hotwords.length ? { adaptation: { phraseSets: [{ inlinePhraseSet: { phrases: hotwords.map(value => ({ value })) } }] } } : {}),
      },
      streamingFeatures: { interimResults: true },
    },
  };
  return {
    open(events) {
      const session = new GoogleSession(events);
      void session.start({ apiEndpoint, projectId }, request);
      return session;
    },
  };
}

class GoogleSession implements RecognitionSession {
  private client?: v2.SpeechClient;
  private stream?: GoogleStream;
  private cutoff?: NodeJS.Timeout;
  private closed = false;
  private finishing = false;
  private queued = 0;
  private committed = "";

  constructor(private readonly events: RecognitionEvents) {}

  async start(options: { apiEndpoint: string; projectId: string }, request: GoogleRequest) {
    try {
      const { default: speech } = await import("@google-cloud/speech");
      if (this.closed) return;
      const client = new speech.v2.SpeechClient(options);
      this.client = client;
      await client.initialize();
      if (this.closed) return;
      // The v2 bidi RPC takes a recognizer on the first message and audio on subsequent messages.
      const stream = client._streamingRecognize({
        otherArgs: { headers: { "x-goog-request-params": new URLSearchParams({ recognizer: request.recognizer! }).toString() } },
      });
      this.stream = stream;
      let ended = false;
      let ok = false;
      const deliverFinal = () => {
        if (this.closed || !ended || !ok) return;
        this.close();
        this.events.transcript(this.committed, true);
      };
      stream.on("error", () => this.fail());
      stream.on("data", (message: GoogleResponse) => this.update(message));
      stream.on("end", () => { ended = true; deliverFinal(); });
      stream.on("status", (status: { code: number }) => {
        if (status.code !== 0) return this.fail();
        ok = true;
        deliverFinal();
      });
      stream.on("close", () => { if (!ended) this.fail(); });
      // Half-close before Google's five-minute RPC limit so the final words have time to arrive.
      this.cutoff = setTimeout(() => this.finish(), DICTATION_MAX_MS - 5_000).unref();
      stream.write(request, (error?: Error | null) => {
        if (error) return this.fail();
        if (!this.closed) this.events.ready();
      });
    } catch { this.fail(); }
  }

  private update(message: GoogleResponse) {
    if (this.closed || !message.results?.length) return;
    let interim = "";
    for (const result of message.results) {
      const text = result.alternatives?.[0]?.transcript;
      if (!text) continue;
      // The API supplies word spacing. Never trim a segment or add spaces between Chinese phrases.
      if (result.isFinal) this.committed += text;
      else interim += text;
    }
    this.events.transcript(this.committed + interim, false);
  }

  write(pcm: Buffer) {
    if (this.closed || this.finishing) return;
    const stream = this.stream;
    if (!stream || this.queued + pcm.length > MAX_QUEUED_BYTES) return this.fail();
    for (let offset = 0; offset < pcm.length && !this.closed; offset += PACKET_BYTES) {
      const audio = pcm.subarray(offset, offset + PACKET_BYTES);
      this.queued += audio.length;
      stream.write({ audio } satisfies GoogleRequest, (error?: Error | null) => {
        this.queued -= audio.length;
        if (error) this.fail();
      });
    }
  }

  finish() {
    if (this.closed || this.finishing) return;
    this.finishing = true;
    clearTimeout(this.cutoff);
    try { this.stream?.end(); } catch { this.fail(); }
  }

  private fail() {
    if (this.closed) return;
    this.close();
    this.events.failed();
  }

  close() {
    if (this.closed) return;
    this.closed = true;
    clearTimeout(this.cutoff);
    this.stream?.cancel();
    void this.client?.close().catch(() => {});
  }
}
