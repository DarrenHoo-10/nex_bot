import { afterEach, expect, it, vi } from "vitest";
import type { AppConfig } from "../config.ts";
import { createDecider } from "../decider/index.ts";
import { ROOM_ROUTING_INSTRUCTIONS } from "../decider/room-routing.ts";
import { askDecision } from "./decisions.ts";
import type { CoreStore } from "./store.ts";

afterEach(() => { vi.unstubAllEnvs(); vi.unstubAllGlobals(); });

it("keeps the room relay on its exact request shape and never uses it for personal decisions", async () => {
  vi.stubEnv("OMB_CLOUD_DECIDER_URL", "https://relay.example/decider");
  vi.stubEnv("OMB_CLOUD_DECIDER_TOKEN", "included-fixture");
  vi.stubEnv("TYPESAFE_API_KEY", "");
  vi.stubEnv("OMB_JEV_API_KEY", "");
  const fetch = vi.fn<typeof globalThis.fetch>().mockResolvedValueOnce(Response.json({
    answers: { answer: { choice: "a", probabilities: { a: 1 } } },
  }));
  vi.stubGlobal("fetch", fetch);
  const room = createDecider({ config: () => ({ decider: { enabled: true } } as AppConfig), fetch });
  const state = { room: "fixture", humans_in_room: [], bots_in_room: [], new_message: { text: "example" } };
  const instructions = ROOM_ROUTING_INSTRUCTIONS;
  const result = await room.choose("roomRouting", state, { instructions, options: { a: "A", b: "B" } });
  expect(result).toMatchObject({ ok: true, answers: { choice: "a" } });
  const [url, init] = fetch.mock.calls[0]!;
  expect(String(url)).toBe("https://relay.example/decider/v1/systemone");
  expect(new Headers(init?.headers).get("authorization")).toBe("Bearer included-fixture");
  expect(JSON.parse(String(init?.body)).model).toBe("jev-latest");
  const rich = { answer: { type: "choice" as const, instructions, options: { a: { name: "A" }, b: { name: "B" } } } };
  expect(await room.ask("roomRouting", state, rich)).toMatchObject({ ok: false, reason: "misconfigured" });
  for (const scene of ["agentTranslation", "groupRouting", "feishuInteraction"] as const) {
    expect(await askDecision({} as CoreStore, scene, { state, questions: rich })).toMatchObject({ ok: false, reason: "no_key" });
  }
  expect(fetch).toHaveBeenCalledTimes(1);
});
