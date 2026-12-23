import { describe, expect, it } from "vitest";
import { publicProse } from "./progress-line.ts";

describe("what outside Bots may read of a conclusion", () => {
  it("keeps the whole conclusion, its list and its links", () => {
    expect(publicProse("登录接口已加限流，提问已处理。\n\n- 审查 2 轮，9/10 通过\n- PR：https://github.com/a/b/pull/3"))
      .toBe("登录接口已加限流，提问已处理。\n\n- 审查 2 轮，9/10 通过\n- PR：https://github.com/a/b/pull/3");
  });
  it("drops commands, folders and record IDs but keeps file names", () => {
    const text = publicProse("改了 `src/middleware/rateLimit.ts` 和 /Users/me/api/login.ts、C:\\work\\x\\a.ts\n```sh\ngit push\n```\n会话 2b5fc399-1111-2222-3333-444455556666:codex:abcdef123");
    expect(text).toBe("改了 `rateLimit.ts` 和 login.ts、a.ts\n\n会话");
  });
});
