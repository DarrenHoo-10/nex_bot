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
  it.each([
    ["改了 D:\\项目\\内部\\a.ts", "改了 a.ts"],
    ["见 C:\\Program Files\\Nex Bot\\a.ts。", "见 a.ts。"],
    ["文件在 /Users/张三/项目/秘密/a.ts 里", "文件在 a.ts 里"],
    ["文件在 /Users/me/My Project/a.ts 里", "文件在 a.ts 里"],
    ["共享 \\\\server\\共享\\a.ts 和 ~/work/x/b.ts", "共享 a.ts 和 b.ts"],
    ["打开 file:///Users/me/a.ts 与 file:///C:/work/b.ts", "打开 a.ts 与 b.ts"],
  ])("drops folders in any script or with spaces: %s", (raw, shown) => {
    expect(publicProse(raw)).toBe(shown);
  });
  it("drops commands written inline, after a prompt or in a sentence", () => {
    expect(publicProse("已运行 `git push origin dev`，再执行 `pnpm test --run`")).toBe("已运行 ，再执行");
    expect(publicProse("限流已完成。git diff /repo")).toBe("限流已完成。");
    expect(publicProse("$ rm -rf /tmp/x\n完成")).toBe("完成");
    expect(publicProse("nex report --outcome succeeded")).toBe("");
  });
  it("leaves ordinary slashes and tool names alone", () => {
    const text = "iOS/Android 都已支持，iOS/Android/Web 一致，9/10 通过，2026/12/23 完成，和/或，读/写/执行，分支 feat/login，git 仓库已同步，`rateLimit.ts` 已改";
    expect(publicProse(text)).toBe(text);
  });
  it("stays fast on long input", () => {
    const started = performance.now();
    for (const text of ["a ".repeat(8000), "/a b".repeat(4000), "a/".repeat(8000), "C:\\a b ".repeat(2000), "git a ".repeat(2700)]) publicProse(text);
    expect(performance.now() - started).toBeLessThan(2000);
  });
});
