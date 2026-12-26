import { expect, it } from "vitest";
import { workspaceFiles } from "./ui-preload.ts";

it("collects the workspace module with its static imports and styles, not its lazy pages", () => {
  const chunk = (fileName: string, more: object = {}) => ({ type: "chunk", fileName, ...more });
  const bundle = {
    "assets/index.js": chunk("assets/index.js", { facadeModuleId: "/repo/index.html", imports: ["assets/api.js"] }),
    "assets/api.js": chunk("assets/api.js"),
    "assets/entry.js": chunk("assets/entry.js", {
      facadeModuleId: "C:\\repo\\src\\personal\\workspace-entry.tsx", imports: ["assets/api.js", "assets/react.js"],
      dynamicImports: ["assets/settings.js"], viteMetadata: { importedCss: new Set(["assets/entry.css"]) },
    }),
    "assets/react.js": chunk("assets/react.js", { imports: ["assets/entry.js"], viteMetadata: { importedCss: new Set(["assets/react.css", "assets/entry.css"]) } }),
    "assets/settings.js": chunk("assets/settings.js", { viteMetadata: { importedCss: new Set(["assets/settings.css"]) } }),
    "assets/entry.css": { type: "asset", fileName: "assets/entry.css" },
  };
  expect(workspaceFiles(bundle)).toEqual({
    scripts: ["assets/entry.js", "assets/api.js", "assets/react.js"],
    styles: ["assets/entry.css", "assets/react.css"],
  });
  expect(workspaceFiles({})).toEqual({ scripts: [], styles: [] });
});
