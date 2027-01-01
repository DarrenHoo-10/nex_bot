import { describe, expect, it } from "vitest";
import { firstUserPromptTitle } from "./user-title.ts";

describe("firstUserPromptTitle", () => {
  it("strips leading nexbot memory context before clipping", () => {
    const raw = `<nexbot-memory-context>
相关记忆：
- 用户偏好深色主题
</nexbot-memory-context>

帮我排查登录接口为什么返回 502`;
    expect(firstUserPromptTitle(raw)).toBe("帮我排查登录接口为什么返回 502");
  });

  it("strips local media hints, markdown image links, and attachment paths", () => {
    const imgId = "11111111-2222-3333-4444-555555555555";
    const raw = [
      `![shot.png](https://core.example.com/api/cli-agents/images/${imgId}?ticket=1.${"a".repeat(64)})`,
      `本地图片：/Users/dev/.nexbot/attachments/${imgId}.png`,
      "",
      "看下这个侧边栏怎么优化",
      "",
      "附件视频：/tmp/demo.mp4",
    ].join("\n");
    expect(firstUserPromptTitle(raw)).toBe("看下这个侧边栏怎么优化");
  });

  it("returns empty string when input contains only memory context or attachment paths", () => {
    expect(firstUserPromptTitle("<nexbot-memory-context>\nremember this\n</nexbot-memory-context>")).toBe("");
    expect(firstUserPromptTitle("本地图片：C:\\Users\\dev\\shot.png\n/tmp/a.png")).toBe("");
    expect(firstUserPromptTitle("")).toBe("");
  });

  it("clips long user messages to 60 characters", () => {
    expect(Array.from(firstUserPromptTitle("字".repeat(80)))).toHaveLength(60);
  });

  it("suppresses English team pointer lines and extracts taskTitle from team envelopes", () => {
    expect(firstUserPromptTitle("[NexAgent] The lead assigned you a task. Run `nex task` and follow it.")).toBe("");
    expect(firstUserPromptTitle('<!-- nexagent-team:{"kind":"task","taskTitle":"重做 Agent 侧边栏主会话行"} -->\n[来自协作 Team，不是用户本人]\n协作规则：\n- 只做这个任务')).toBe("重做 Agent 侧边栏主会话行");
  });
});
