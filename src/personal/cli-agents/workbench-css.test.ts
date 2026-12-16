// The app-wide `button` rule centres flex content. Tree rows are
// buttons, so without an override a short title drifts right and the tree
// looks indented at random. Vitest does not load CSS, so this reads the file.
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const css = readFileSync(fileURLToPath(new URL("./workbench.css", import.meta.url)), "utf8");
const themeCss = readFileSync(fileURLToPath(new URL("../theme.css", import.meta.url)), "utf8");
/** The declarations of the first rule written exactly as `selector{…}`. */
function rule(selector: string, source = css): string {
  const start = source.indexOf(selector + "{");
  return start < 0 ? "" : source.slice(start + selector.length + 1, source.indexOf("}", start));
}

describe("workbench tree styles", () => {
  it("reserves four characters for titles and lets project context yield to fixed-size status and owner marks", () => {
    const title = rule(".na-stage .cli-app .cli-row-title");
    expect(title).toContain("min-width:4em!important");
    expect(title).toContain("text-overflow:ellipsis");
    const context = rule(".na-row-context");
    expect(context).toContain("flex-shrink:1");
    expect(context).toContain("min-width:0");
    expect(context).toContain("max-width:35%!important");
    expect(context).toContain("text-overflow:ellipsis");
    expect(rule(".na-owner-avatar")).toContain("flex:none");
    expect(rule(".na-stage .cli-app .cli-waiting-tag")).toContain("flex:none");
    expect(rule(".na-owner-bar")).toContain("flex-wrap:wrap");
    expect(rule(".na-dot[data-tone=\"done\"]")).toContain("#2f6fdb");
    expect(rule('.cli-app[data-dark="1"] .na-dot[data-tone="done"]')).toContain("#6b9cff");
  });

  it("starts every session row at the left edge whatever the title length", () => {
    const row = rule(".na-stage .cli-app .cli-row .cli-row-main");
    expect(row).toContain("justify-content:flex-start");
    expect(row).toContain("flex:1");
  });

  it("indents the earlier-history toggle to align with session rows on desktop and touch", () => {
    const older = rule(".na-stage .cli-app .na-older");
    expect(older).toContain("padding:0 6px 0 19px");
    expect(themeCss).toMatch(/\.na-stage\s+\.cli-app\s+\.na-older\s*\{[^}]*padding:\s*2px 8px 2px 25px/);
    expect(themeCss).toMatch(/@media\s*\(pointer:\s*coarse\)\s*\{\s*\.na-stage\s+\.cli-app\s+\.na-older\s*\{[^}]*min-height:\s*36px/);
  });

  it("keeps the project manager drag grip touch-safe and footer buttons single-line with high-contrast primary", () => {
    const grip = rule(".na-project-manager .na-pm-grip");
    expect(grip).toContain("touch-action:none");
    expect(grip).toContain("-webkit-touch-callout:none");
    expect(grip).toContain("user-select:none");
    const btn = rule(".na-project-manager .na-pm-btn");
    expect(btn).toContain("white-space:nowrap");
    const done = rule(".na-project-manager .na-pm-done");
    expect(done).toContain("background:var(--pm-solid)");
    expect(done).toContain("color:#ffffff");
    const list = rule(".na-pm-list");
    expect(list).toContain("display:flex");
    expect(list).toContain("overflow-x:hidden");
  });
});
