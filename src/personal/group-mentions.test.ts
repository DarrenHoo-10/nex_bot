import { describe, expect, it } from "vitest";
import { applyMention, mentionedMembers, mentionQuery } from "./group-mentions";

const members = [
  { id: "work", name: "工作助手" },
  { id: "research", name: "研究伙伴" },
  { id: "grok", name: "Grok Bot" },
  { id: "muse", name: "Muse" },
  { id: "muse2", name: "Muse 备用" },
];

describe("group mentions", () => {
  it("reads names typed by hand, with or without spaces around them", () => {
    expect(mentionedMembers("请@研究伙伴看看，再给@Grok Bot 核对", members)).toEqual(["research", "grok"]);
    expect(mentionedMembers("@muse 在吗", members)).toEqual(["muse"]);
    expect(mentionedMembers("@Muse 备用 在吗", members)).toEqual(["muse2"]);
  });
  it("ignores addresses, longer words, plain names and repeats", () => {
    expect(mentionedMembers("发给 a@muse.com 和 @Museum", members)).toEqual([]);
    expect(mentionedMembers("研究伙伴说的对", members)).toEqual([]);
    expect(mentionedMembers("@Muse @Muse", members)).toEqual(["muse"]);
  });
  it("needs a menu choice for namesakes and drops a choice whose name was deleted", () => {
    const twins = [{ id: "a", name: "小秘" }, { id: "b", name: "小秘" }];
    expect(mentionedMembers("@小秘 看下", twins)).toEqual([]);
    expect(mentionedMembers("@小秘 看下", twins, ["b"])).toEqual(["b"]);
    expect(mentionedMembers("看下", twins, ["b"])).toEqual([]);
  });
  it("offers members while a name is being typed and stops once it is complete", () => {
    expect(mentionQuery("请@", 2, members)).toEqual({ start: 1, text: "" });
    expect(mentionQuery("@gr", 3, members)).toEqual({ start: 0, text: "gr" });
    expect(mentionQuery("@Grok B", 7, members)).toEqual({ start: 0, text: "Grok B" });
    expect(mentionQuery("@研究伙伴 看看", 8, members)).toBeUndefined();
    expect(mentionQuery("a@m", 3, members)).toBeUndefined();
    expect(mentionQuery("@没有这个人", 6, members)).toBeUndefined();
  });
  it("replaces the query at the caret and leaves the rest alone", () => {
    expect(applyMention("请@研 看看", 3, 1, "研究伙伴")).toEqual({ text: "请@研究伙伴 看看", caret: 6 });
    expect(applyMention("@", 1, 0, "Muse")).toEqual({ text: "@Muse ", caret: 6 });
  });
});
