import { afterEach, describe, expect, it } from "vitest";
import { expandWindowsVars, mergeWindowsPath, refreshWindowsPath, registryPathValue } from "./windows-path.ts";

describe("the PATH an installer wrote to the registry", () => {
  const env = { USERPROFILE: "C:\\Users\\me", LocalAppData: "C:\\Users\\me\\AppData\\Local" };

  it("expands %NAME% references case-insensitively and leaves unknown ones", () => {
    expect(expandWindowsVars("%UserProfile%\\.local\\bin;%LOCALAPPDATA%\\agy\\bin;%NOPE%\\x", env))
      .toBe("C:\\Users\\me\\.local\\bin;C:\\Users\\me\\AppData\\Local\\agy\\bin;%NOPE%\\x");
  });

  it("appends only the folders the PATH lacks, after the ones it has", () => {
    const current = "C:\\Windows\\System32;C:\\Users\\me\\.local\\bin\\";
    expect(mergeWindowsPath(current, ["%USERPROFILE%\\.local\\bin;C:\\Tools", "c:\\tools\\;relative\\dir;;C:\\Windows\\System32"], env))
      .toBe("C:\\Windows\\System32;C:\\Users\\me\\.local\\bin\\;C:\\Tools");
    expect(mergeWindowsPath("", ["C:\\A"], env)).toBe("C:\\A");
  });

  it("reads the Path value out of reg query output", () => {
    const output = "\r\nHKEY_CURRENT_USER\\Environment\r\n    Path    REG_EXPAND_SZ    %USERPROFILE%\\.local\\bin;C:\\Tools\r\n\r\n";
    expect(registryPathValue(output)).toBe("%USERPROFILE%\\.local\\bin;C:\\Tools");
    expect(registryPathValue("    Path    REG_SZ    C:\\A\r\n")).toBe("C:\\A");
    expect(registryPathValue("ERROR: The system was unable to find the specified registry key or value.")).toBeNull();
  });

  describe("refreshing this process's PATH", () => {
    const saved = process.env.PATH;
    afterEach(() => { process.env.PATH = saved; });

    it("adds the registry folders and survives a failed read", async () => {
      process.env.PATH = "C:\\Windows";
      await refreshWindowsPath(async (key) => (key.startsWith("HKCU") ? "C:\\Users\\me\\.local\\bin" : null));
      expect(process.env.PATH).toBe("C:\\Windows;C:\\Users\\me\\.local\\bin");
      await refreshWindowsPath(async () => { throw new Error("reg.exe missing"); });
      expect(process.env.PATH).toBe("C:\\Windows;C:\\Users\\me\\.local\\bin");
    });
  });
});
