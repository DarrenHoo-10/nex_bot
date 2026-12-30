import { describe, expect, it } from "vitest";
import { agyRotateConfigFromEnv } from "./agy-rotate.ts";
import { agyAcpArgs } from "./agy-acp.ts";
import { modelsFromAcpOptions } from "./agy.ts";

describe("agy-rotate configuration", () => {
  it("defaults to off and infers endpoint mode from a loopback endpoint", () => {
    expect(agyRotateConfigFromEnv({})).toEqual({ mode: "off" });
    expect(agyRotateConfigFromEnv({ NEXBOT_AGY_ROTATE_ENDPOINT: "http://127.0.0.1:18121/" })).toEqual({
      mode: "endpoint",
      endpoint: "http://127.0.0.1:18121",
    });
  });

  it("supports a PATH shim without accepting a public gateway URL", () => {
    expect(agyRotateConfigFromEnv({ NEXBOT_AGY_ROTATE_MODE: "shim" })).toMatchObject({ mode: "shim", error: expect.stringMatching(/SHIM/) });
    expect(agyRotateConfigFromEnv({
      NEXBOT_AGY_ROTATE_MODE: "endpoint",
      NEXBOT_AGY_ROTATE_ENDPOINT: "https://agy.cctessera.top",
    })).toMatchObject({ mode: "endpoint", error: expect.stringMatching(/本机 endpoint/) });
    expect(agyRotateConfigFromEnv({
      NEXBOT_AGY_ROTATE_MODE: "off",
      NEXBOT_AGY_ROTATE_ENDPOINT: "https://agy.cctessera.top",
    })).toEqual({ mode: "off" });
    expect(agyRotateConfigFromEnv({
      NEXBOT_AGY_ROTATE_MODE: "shim",
      NEXBOT_AGY_ROTATE_SHIM: "/Users/me/.local/bin/agy",
    })).toEqual({ mode: "shim", shimPath: "/Users/me/.local/bin/agy" });
  });

  it("adds the endpoint only to the ACP child command", () => {
    expect(agyAcpArgs(["--gemini-dir", "/tmp/gemini"], "http://127.0.0.1:18121")).toEqual([
      "acp", "--cloud_code_endpoint", "http://127.0.0.1:18121", "--gemini-dir", "/tmp/gemini",
    ]);
    expect(agyAcpArgs(["--app-data-dir", "antigravity-cli"])).toEqual(["acp", "--app-data-dir", "antigravity-cli"]);
  });

  it("uses ACP config options for gateway-backed model discovery", () => {
    expect(modelsFromAcpOptions({
      configOptions: [{
        id: "model",
        type: "select",
        currentValue: "gemini-rotate-high",
        options: [
          { value: "gemini-rotate", name: "Rotate" },
          { value: "gemini-rotate-high", name: "Rotate (high)" },
        ],
      }],
    }, "", "")).toEqual({
      models: [{ id: "gemini-rotate", label: "Rotate", efforts: ["high"] }],
      current: "gemini-rotate",
      currentEffort: "high",
    });
  });
});
