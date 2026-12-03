import { Duplex } from "node:stream";
import type { protos } from "@google-cloud/speech";
import { afterEach, expect, it, vi } from "vitest";
import { configuredDictationProvider } from "./configuration.ts";
import type { RecognitionEvents } from "./provider.ts";

type Request = protos.google.cloud.speech.v2.IStreamingRecognizeRequest;
const sdk = vi.hoisted(() => ({
  constructed: vi.fn(), initialize: vi.fn<() => Promise<void>>(), rpc: vi.fn(), close: vi.fn<() => Promise<void>>(),
}));
vi.mock("@google-cloud/speech", () => ({
  default: { v2: { SpeechClient: class {
    constructor(options: unknown) { sdk.constructed(options); }
    initialize = sdk.initialize;
    _streamingRecognize = sdk.rpc;
    close = sdk.close;
  } } },
}));

class SpeechRpc extends Duplex {
  readonly requests: Request[] = [];
  readonly cancel = vi.fn();
  constructor() { super({ objectMode: true }); }
  override _read() {}
  override _write(request: Request, _encoding: BufferEncoding, callback: () => void) {
    this.requests.push(request);
    callback();
  }
}

const cleanups: (() => void)[] = [];
afterEach(() => {
  for (const close of cleanups.splice(0)) close();
  vi.resetAllMocks();
});

function recording() {
  const provider = configuredDictationProvider({ NEXBOT_DICTATION_PROVIDER: "google", GOOGLE_CLOUD_PROJECT: "voice-fixture" })!;
  const rpc = new SpeechRpc();
  sdk.rpc.mockReturnValue(rpc);
  sdk.initialize.mockResolvedValue(undefined);
  sdk.close.mockResolvedValue(undefined);
  const events = { ready: vi.fn(), transcript: vi.fn(), failed: vi.fn() } satisfies RecognitionEvents;
  const session = provider.open(events);
  cleanups.push(() => session.close());
  return { session, events, rpc };
}

it("opens Google's regional v2 recognizer and sends bounded PCM messages after its configuration", async () => {
  const { rpc, events, session } = recording();
  await vi.waitFor(() => expect(events.ready).toHaveBeenCalledOnce());
  expect(sdk.constructed).toHaveBeenCalledWith({ projectId: "voice-fixture", apiEndpoint: "us-speech.googleapis.com" });
  const recognizer = "projects/voice-fixture/locations/us/recognizers/_";
  expect(rpc.requests).toEqual([{
    recognizer, streamingConfig: {
      config: {
        explicitDecodingConfig: { encoding: "LINEAR16", sampleRateHertz: 16000, audioChannelCount: 1 },
        model: "chirp_3", languageCodes: ["cmn-Hans-CN"], features: { enableAutomaticPunctuation: true },
        adaptation: { phraseSets: [{ inlinePhraseSet: { phrases: [{ value: "NexBot" }, { value: "NexAgent" }] } }] },
      }, streamingFeatures: { interimResults: true },
    },
  }]);
  const pcm = Buffer.alloc(32 * 1024);
  for (let n = 0; n < pcm.length; n++) pcm[n] = n % 251;
  session.write(pcm);
  const packets = rpc.requests.slice(1);
  expect(packets.length).toBeGreaterThan(1);
  expect(packets.every(packet => Object.keys(packet).length === 1 && (packet.audio as Buffer).byteLength <= 15_000)).toBe(true);
  expect(Buffer.concat(packets.map(packet => packet.audio as Buffer))).toEqual(pcm);
});

it("keeps a finalized sentence while the next interim sentence is revised, then publishes one final draft", async () => {
  const { rpc, session, events } = recording();
  await vi.waitFor(() => expect(events.ready).toHaveBeenCalledOnce());
  const segment = (text: string, isFinal: boolean) => ({ alternatives: [{ transcript: text }], isFinal });
  rpc.emit("data", { results: [segment("明天", false)] });
  rpc.emit("data", { results: [segment("明天下午。", true), segment("开", false)] });
  rpc.emit("data", { results: [segment("开会。", true), segment(" Nex", false)] });
  rpc.emit("data", { results: [segment(" NexBot", true)] });
  expect(events.transcript.mock.calls).toEqual([
    ["明天", false], ["明天下午。开", false], ["明天下午。开会。 Nex", false], ["明天下午。开会。 NexBot", false],
  ]);
  session.finish();
  expect(rpc.writableEnded).toBe(true);
  rpc.emit("end");
  expect(events.transcript).toHaveBeenCalledTimes(4);
  rpc.emit("status", { code: 0 });
  expect(events.transcript).toHaveBeenLastCalledWith("明天下午。开会。 NexBot", true);
  expect(events.failed).not.toHaveBeenCalled();
});

it("discards an interim hypothesis on a failed RPC", async () => {
  const { rpc, events } = recording();
  await vi.waitFor(() => expect(events.ready).toHaveBeenCalledOnce());
  rpc.emit("data", { results: [{ alternatives: [{ transcript: "草稿" }] }] });
  rpc.emit("end");
  rpc.emit("status", { code: 7 });
  expect(events.failed).toHaveBeenCalledOnce();
  expect(events.transcript.mock.calls).toEqual([["草稿", false]]);
});

it("cancels during credential initialization without opening a late stream", async () => {
  let allow!: () => void;
  const { session, events } = recording();
  sdk.initialize.mockImplementation(() => new Promise(resolve => { allow = resolve; }));
  await vi.waitFor(() => expect(sdk.initialize).toHaveBeenCalledOnce());
  session.close();
  allow();
  await Promise.resolve();
  expect(sdk.close).toHaveBeenCalledOnce();
  expect(sdk.rpc).not.toHaveBeenCalled();
  expect(events.ready).not.toHaveBeenCalled();
  expect(events.failed).not.toHaveBeenCalled();
});
