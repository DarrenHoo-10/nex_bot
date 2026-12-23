import { afterEach, expect, it, vi } from "vitest";
import { DecisionService } from "../../decider/service.ts";
import { askDecision } from "../decisions.ts";
import type { CoreStore } from "../store.ts";
import { judgeTranslation } from "./translation-jev.ts";

const question = { state: { text: "Example" }, questions: { message: { type: "yesno" as const, instructions: "Translate?" } } };
const auth = { key: "synthetic-key" };
const yes = () => Response.json({ answers: { message: { type: "noul", noul: 0.99 } } });
const store = (coreId: string) => ({ workspace: "personal", get: () => ({ core_id: coreId }) } as unknown as CoreStore);

afterEach(() => { vi.useRealTimers(); vi.restoreAllMocks(); vi.unstubAllGlobals(); vi.unstubAllEnvs(); });

it("bounds a stalled response, then isolates the eleventh-failure pause by credential, scene and workspace", async () => {
  vi.useFakeTimers();
  const request = vi.fn<typeof fetch>().mockResolvedValue(new Response(null, { status: 503 }));
  request.mockImplementationOnce(async () => new Promise<Response>(() => {}));
  const service = new DecisionService({ fetch: request });
  const run = () => service.ask("agentTranslation", auth, question);
  const pending = run();
  await vi.advanceTimersByTimeAsync(5_000);
  expect(await pending).toMatchObject({ ok: false, reason: "timeout" });
  for (let count = 0; count < 9; count++) expect(await run()).toMatchObject({ status: 503 });
  request.mockResolvedValueOnce(yes());
  expect((await run()).ok).toBe(true);
  expect(await run()).toMatchObject({ status: 503 });
  const resumeAt = service.resumeAt("agentTranslation", auth);
  expect(resumeAt - Date.now()).toBe(3_600_000);
  expect(await run()).toEqual({ ok: false, reason: "overloaded" });
  expect(request).toHaveBeenCalledTimes(12);
  expect(service.resumeAt("feishuInteraction", auth)).toBe(0);
  expect(new DecisionService().resumeAt("agentTranslation", auth)).toBe(0);
  await vi.advanceTimersByTimeAsync(3_600_000);
  request.mockResolvedValueOnce(yes());
  expect((await run()).ok).toBe(true);
  for (let i = 0; i < 3; i++) await service.ask("feishuInteraction", auth, question);
  expect(service.resumeAt("feishuInteraction", auth)).toBeGreaterThan(Date.now());
  expect(service.resumeAt("feishuInteraction", { key: "new-key" })).toBe(0);
});

it("shares an in-flight request, bounds concurrency and never turns cancellation into an outage", async () => {
  const request = vi.fn<typeof fetch>().mockImplementation(() => new Promise<Response>(() => {}));
  const service = new DecisionService({ fetch: request });
  const stop = new AbortController();
  const pending = Array.from({ length: 3 }, () => service.ask("agentTranslation", auth, question, { signal: stop.signal }));
  expect(await service.ask("agentTranslation", auth, question)).toMatchObject({ reason: "overloaded" });
  stop.abort();
  for (const result of await Promise.all(pending)) expect(result).toMatchObject({ reason: "cancelled" });
  request.mockResolvedValueOnce(yes());
  const pair = await Promise.all([service.ask("agentTranslation", auth, question), service.ask("agentTranslation", auth, question)]);
  expect(pair.every(result => result.ok)).toBe(true);
  expect(request).toHaveBeenCalledTimes(4);
});

it("never borrows a group credential or another workspace's permission to classify a reply", async () => {
  vi.stubEnv("OMB_JEV_API_KEY", "group-only");
  vi.stubEnv("TYPESAFE_API_KEY", "");
  vi.stubEnv("NEX_TRANSLATION_JEV_PROXY", "");
  vi.stubEnv("NEX_TRANSLATION_JEV_CORE_ID", "allowed");
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal("fetch", request);
  expect(await askDecision(store("allowed"), "agentTranslation", question)).toMatchObject({ reason: "no_key" });
  vi.stubEnv("TYPESAFE_API_KEY", "scoped-fixture");
  expect(await askDecision(store("different"), "agentTranslation", question)).toMatchObject({ reason: "no_key" });
  expect(request).not.toHaveBeenCalled();
});

it("lets the message veto an isolated title, and never saves a partial batch verdict", async () => {
  vi.stubEnv("TYPESAFE_API_KEY", "fixture");
  vi.stubEnv("NEX_TRANSLATION_JEV_CORE_ID", "allowed");
  vi.stubEnv("NEX_TRANSLATION_JEV_PROXY", "");
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal("fetch", request);
  const scope = store("allowed");
  const signal = new AbortController().signal;
  const score = (noul: number) => ({ type: "noul", noul });
  request.mockResolvedValueOnce(Response.json({ answers: { message: score(0.05), p1: score(0.99) } }));
  expect(await judgeTranslation(scope, ["Hook failed"], 300, signal)).toEqual({ selected: [], confidence: 0.95 });
  request.mockResolvedValueOnce(Response.json({ answers: { message: score(0.93), p1: score(0.99) } }));
  request.mockResolvedValueOnce(Response.json({ answers: { message: score(0.99), p1: score(2) } }));
  expect(await judgeTranslation(scope, ["x".repeat(8_000), "Second paragraph."], 0, signal)).toBeUndefined();
  expect(request).toHaveBeenCalledTimes(3);
});
