import { expect, it } from "vitest";
import { quotaHarnessId } from "./cli-stats.ts";

it("groups Pi provider usage under the Pi harness", () => {
  expect(quotaHarnessId("Pi")).toBe("pi");
  expect(quotaHarnessId("pi-coding-agent")).toBe("pi");
});
