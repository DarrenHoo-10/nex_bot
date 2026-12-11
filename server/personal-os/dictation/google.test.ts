import { Duplex } from "node:stream";
import type { protos } from "@google-cloud/speech";
import { afterEach, expect, it, vi } from "vitest";
import { configuredDictationProvider } from "./configuration.ts";
import type { RecognitionEvents } from "./provider.ts";

type Request = protos.google.cloud.speech.v2.IStreamingRecognizeRequest;
const sdk = vi.hoisted(() => {
  const channel = { getConnectivityState: vi.fn<(tryToConnect: boolean) => number>() };
  const stub = { getChannel: () => channel };
  return { channel, stub, constructed: vi.fn(), initialize: vi.fn<() => Promise<typeof stub>>(), rpc: vi.fn(), close: vi.fn<() => Promise<void>>() };
});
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

const cleanups: (() => void | Promise<void>)[] = [];
afterEach(async () => {
  for (const close of cleanups.splice(0).reverse()) await close();
  vi.useRealTimers();
  vi.resetAllMocks();
});

function googleProvider() {
  const provider = configuredDictationProvider({ NEXBOT_DICTATION_PROVIDER: "google", GOOGLE_CLOUD_PROJECT: "voice-fixture" })!;
  sdk.initialize.mockResolvedValue(sdk.stub);
  sdk.close.mockResolvedValue(undefined);
  cleanups.push(() => provider.close?.());
  return provider;
}

function recording(provider = googleProvider()) {
  const rpc = new SpeechRpc();
  sdk.rpc.mockReturnValue(rpc);
  const events = { ready: vi.fn(), transcript: vi.fn(), failed: vi.fn() } satisfies RecognitionEvents;
  const session = provider.open(events);
  cleanups.push(() => session.close());
  return { provider, session, events, rpc };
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
  rpc.emit("data", { results: [{ alternatives: [] }] });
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
  const { provider, session, events } = recording();
  sdk.initialize.mockImplementation(() => new Promise(resolve => { allow = () => resolve(sdk.stub); }));
  await vi.waitFor(() => expect(sdk.initialize).toHaveBeenCalledOnce());
  session.close();
  allow();
  await provider.close!();
  expect(sdk.rpc).not.toHaveBeenCalled();
  expect(sdk.close).toHaveBeenCalledOnce();
  expect(events.ready).not.toHaveBeenCalled();
  expect(events.failed).not.toHaveBeenCalled();
});

it("shares initialization between concurrent recordings and keeps their audio and cancellation independent", async () => {
  const provider = googleProvider();
  provider.warmup!();
  const first = recording(provider), second = recording(provider);
  sdk.rpc.mockReturnValueOnce(first.rpc).mockReturnValueOnce(second.rpc);
  await vi.waitFor(() => expect(second.events.ready).toHaveBeenCalledOnce());
  expect(first.events.ready).toHaveBeenCalledOnce();
  expect(sdk.initialize).toHaveBeenCalledOnce();
  first.rpc.emit("data", { results: [{ isFinal: true, alternatives: [{ transcript: "甲" }] }] });
  second.rpc.emit("data", { results: [{ isFinal: true, alternatives: [{ transcript: "乙" }] }] });
  expect(first.events.transcript.mock.calls).toEqual([["甲", false]]);
  expect(second.events.transcript.mock.calls).toEqual([["乙", false]]);
  first.session.close();
  expect(first.rpc.cancel).toHaveBeenCalledOnce();
  expect(second.rpc.cancel).not.toHaveBeenCalled();
  expect(sdk.close).not.toHaveBeenCalled();
  const audio = Buffer.from([1, 2]);
  second.session.write(audio);
  expect(first.rpc.requests).toHaveLength(1);
  expect(second.rpc.requests[1]).toEqual({ audio });
  second.session.close();

  const third = recording(provider);
  await vi.waitFor(() => expect(third.events.ready).toHaveBeenCalledOnce());
  expect(sdk.constructed).toHaveBeenCalledOnce();
  expect(sdk.rpc).toHaveBeenCalledTimes(3);
  third.session.close();
  await Promise.all([provider.close!(), provider.close!()]);
  expect(sdk.close).toHaveBeenCalledOnce();
});

it("preconnects an idle channel without a recognition RPC and stops maintaining it on shutdown", async () => {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
  const provider = googleProvider();
  provider.warmup!();
  provider.warmup!();
  await vi.waitFor(() => expect(sdk.channel.getConnectivityState).toHaveBeenCalledExactlyOnceWith(true));
  await vi.advanceTimersByTimeAsync(60_000);
  expect(sdk.channel.getConnectivityState).toHaveBeenCalledTimes(2);
  expect(sdk.constructed).toHaveBeenCalledOnce();
  expect(sdk.rpc).not.toHaveBeenCalled();
  await provider.close!();
  provider.warmup!();
  await vi.advanceTimersByTimeAsync(60_000);
  expect(sdk.channel.getConnectivityState).toHaveBeenCalledTimes(2);
  expect(sdk.close).toHaveBeenCalledOnce();
});

it("retries a failed startup warmup even when no user is dictating", async () => {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
  const provider = googleProvider(), warning = vi.spyOn(console, "warn").mockImplementation(() => {});
  try {
    sdk.initialize.mockRejectedValueOnce(new Error("fixture init"));
    provider.warmup!();
    await vi.waitFor(() => expect(warning).toHaveBeenCalledOnce());
    expect(sdk.close).toHaveBeenCalledOnce();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(sdk.channel.getConnectivityState).toHaveBeenCalledExactlyOnceWith(true);
    expect(sdk.initialize).toHaveBeenCalledTimes(2);
    expect(sdk.rpc).not.toHaveBeenCalled();
  } finally { warning.mockRestore(); }
});

it("closes a client whose initialization completes after the Core starts shutting down", async () => {
  const provider = googleProvider();
  let initialized!: () => void;
  sdk.initialize.mockImplementation(() => new Promise(resolve => { initialized = () => resolve(sdk.stub); }));
  provider.warmup!();
  await vi.waitFor(() => expect(sdk.initialize).toHaveBeenCalledOnce());
  const closing = provider.close!();
  initialized();
  await closing;
  expect(sdk.channel.getConnectivityState).not.toHaveBeenCalled();
  expect(sdk.rpc).not.toHaveBeenCalled();
  expect(sdk.close).toHaveBeenCalledOnce();
});

it("retries with a fresh client after an initialization failure", async () => {
  const provider = googleProvider();
  sdk.initialize.mockRejectedValueOnce(new Error("fixture init"));
  const first = recording(provider);
  await vi.waitFor(() => expect(first.events.failed).toHaveBeenCalledOnce());
  expect(sdk.close).toHaveBeenCalledOnce();
  const second = recording(provider);
  await vi.waitFor(() => expect(second.events.ready).toHaveBeenCalledOnce());
  expect(sdk.constructed).toHaveBeenCalledTimes(2);
});
