import { describe, expect, it } from "vitest";
import { CLI_EDIT_LIMITS, parseToolEdits, toolEdits } from "./cli-tool-edits.ts";

describe("edits of file-editing tools", () => {
  it("reads Claude's Edit, MultiEdit and Write", () => {
    expect(toolEdits("Edit", { file_path: "/a.ts", old_string: "x", new_string: "y" })).toEqual([{ path: "/a.ts", before: "x", after: "y" }]);
    const multi = toolEdits("MultiEdit", { file_path: "/b.ts", edits: Array.from({ length: 5 }, (_, i) => ({ old_string: `o${i}`, new_string: `n${i}` })) });
    expect(multi).toHaveLength(CLI_EDIT_LIMITS.files);
    expect(multi![0]).toEqual({ path: "/b.ts", before: "o0", after: "n0" });
    expect(toolEdits("Write", { file_path: "/c.md", content: "# 新文件" })).toEqual([{ path: "/c.md", after: "# 新文件" }]);
  });

  it("reads a patch, raw or inside arguments, and a permission's JSON arguments", () => {
    expect(toolEdits("apply_patch", "*** Begin Patch\n*** Add File: a.md\n+hi")).toEqual([{ path: "", patch: "*** Begin Patch\n*** Add File: a.md\n+hi" }]);
    expect(toolEdits("apply_patch", { input: "*** Begin Patch\n*** Update File: a\n@@\n-x\n+y" })?.[0].patch).toContain("Update File");
    expect(toolEdits("Edit", JSON.stringify({ file_path: "/a.ts", old_string: "1", new_string: "2" }))).toEqual([{ path: "/a.ts", before: "1", after: "2" }]);
  });

  it("ignores tools that do not edit files, and incomplete edits", () => {
    expect(toolEdits("Bash", { command: "rm -rf build" })).toBeUndefined();
    expect(toolEdits("Edit", { file_path: "/a.ts", old_string: "x" })).toBeUndefined();
    expect(toolEdits("Edit", '{"file_path": "/a.ts", "old_string": "clipped mid-')).toBeUndefined();
  });

  it("clips long text and says so", () => {
    const [edit] = toolEdits("Edit", { file_path: "/a.ts", old_string: "a".repeat(CLI_EDIT_LIMITS.text + 10), new_string: "b" })!;
    expect(edit.before).toHaveLength(CLI_EDIT_LIMITS.text);
    expect(edit.clipped).toBe(true);
  });

  it("re-checks edits arriving over the wire", () => {
    expect(parseToolEdits([{ path: "/a", before: "x", after: "y" }, { path: "/b" }, "junk", { patch: "@@ -1 +1 @@" }])).toEqual([
      { path: "/a", before: "x", after: "y" }, { path: "", patch: "@@ -1 +1 @@" },
    ]);
    expect(parseToolEdits("nope")).toBeUndefined();
  });
});
