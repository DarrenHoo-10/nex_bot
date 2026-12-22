// The app-wide `button` rule centres flex content. Tree rows are
// buttons, so without an override a short title drifts right and the tree
// looks indented at random. Vitest does not load CSS, so this reads the file.
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const css = readFileSync(fileURLToPath(new URL("./workbench.css", import.meta.url)), "utf8");
const themeCss = readFileSync(fileURLToPath(new URL("../theme.css", import.meta.url)), "utf8");
const plushCss = readFileSync(fileURLToPath(new URL("../plush.css", import.meta.url)), "utf8");
const phoneSessionsCss = readFileSync(fileURLToPath(new URL("./phone-sessions.css", import.meta.url)), "utf8");
const toneCss = readFileSync(fileURLToPath(new URL("../tone.css", import.meta.url)), "utf8");
const motionCss = readFileSync(fileURLToPath(new URL("../motion.css", import.meta.url)), "utf8");
const cliAgentsCss = readFileSync(fileURLToPath(new URL("./cli-agents.css", import.meta.url)), "utf8");
const planCss = readFileSync(fileURLToPath(new URL("../plan.css", import.meta.url)), "utf8");
const requestModalCss = readFileSync(fileURLToPath(new URL("./request-modal.css", import.meta.url)), "utf8");
const homeCss = readFileSync(fileURLToPath(new URL("../home.css", import.meta.url)), "utf8");
/** The declarations of the first rule written exactly as `selector{…}`. */
function rule(selector: string, source = css): string {
  const start = source.indexOf(selector + "{");
  return start < 0 ? "" : source.slice(start + selector.length + 1, source.indexOf("}", start));
}

describe("workbench tree styles", () => {
  it("reserves four characters for titles in legacy layer without blocking plush narrow-rail shrinking", () => {
    const title = rule(".na-stage .cli-app .cli-row-title");
    expect(title).toContain("min-width:4em");
    expect(title).not.toContain("min-width:4em!important");
    expect(title).toContain("text-overflow:ellipsis");
    expect(plushCss).toMatch(/\.na-stage\s+\.cli-app\s+\.cli-list\s+\.cli-row-title\s*\{[^}]*min-width:\s*0;/);
    expect(plushCss).toMatch(/@container\s+session-row\s*\(max-width:\s*135px\)\s*\{[^}]*\.na-row-time\s*\{\s*display:\s*none;\s*\}/);
    expect(plushCss).toMatch(/\.harness-mark\[data-harness="zcode"\][^{]*\{[^}]*outline:\s*1px solid/);
    const context = rule(".na-row-context");
    expect(context).toContain("flex-shrink:1");
    expect(context).toContain("min-width:48px");
    expect(context).toContain("max-width:35%!important");
    expect(context).toContain("text-overflow:ellipsis");
    expect(css).toMatch(/@container\s+session-row\s*\(max-width:224px\)\{[^}]*\.na-row-context:has\(\+\s*\.cli-waiting-tag\)\{display:none\}/);
    expect(css).toMatch(/@container\s+session-row\s*\(max-width:244px\)\{[^}]*\.na-worker-role:has\(~\s*\.cli-waiting-tag\)/);
    expect(themeCss).toMatch(/\.na-stage\s+\.cli-app\s+\.na-row-context\s*\{[^}]*min-width:\s*48px/);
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
    expect(done).toContain("color:var(--on-solid)");
    const list = rule(".na-pm-list");
    expect(list).toContain("display:flex");
    expect(list).toContain("overflow-x:hidden");
  });

  it("hides plush companions below 1024px and fades them out for bottom pills (U2)", () => {
    expect(themeCss).toMatch(/\.na-pets\s*\{[^}]*transition:\s*opacity 160ms ease/);
    expect(themeCss).toMatch(/@media\s*\(max-width:\s*1023px\)\s*\{[\s\S]*?\.na-pets\s*\{[^}]*display:\s*none/);
    expect(themeCss).toMatch(/\.composer-dock:has\(>\s*\.scroll-pill\)\s+\.na-pets[\s\S]*?\.cli-pane:has\(\.na-scroll-pill,\s*\.na-request-minimized-pill\)\s+\.na-pets\s*\{[^}]*opacity:\s*0;[^}]*pointer-events:\s*none/);
    expect(themeCss).toMatch(/\.cli-pane:has\(\.na-scroll-pill,\s*\.na-request-minimized-pill\)\s+\.na-pets\s+\.na-pet\s*\{[^}]*pointer-events:\s*none/);
  });

  it("centers scroll-to-bottom pills 12px above the composer on phones (<768px) (U3)", () => {
    expect(themeCss).toMatch(/@media\s*\(max-width:\s*767px\)\s*\{[\s\S]*?\.rk-workspace\s+\.scroll-pill\s*\{[^}]*left:\s*50%;[^}]*right:\s*auto;[^}]*bottom:\s*calc\(100%\s*\+\s*12px\);[^}]*translate:\s*-50%\s+0/);
    expect(cliAgentsCss).toMatch(/@media\s*\(max-width:\s*767px\)\s*\{[\s\S]*?\.cli-app\s+\.na-scroll-pill[\s\S]*?left:\s*50%;[^}]*right:\s*auto;[^}]*bottom:\s*12px;[^}]*translate:\s*-50%\s+0/);
  });

  it("ellipsizes plan card titles on a single line instead of fading/clipping them (U4)", () => {
    const headStrong = planCss.match(/\.plan-head\s*>\s*strong\s*\{[^}]*\}/)?.[0] ?? "";
    expect(headStrong).toContain("min-width: 0");
    expect(headStrong).toContain("overflow: hidden");
    expect(headStrong).toContain("text-overflow: ellipsis");
    expect(headStrong).toContain("white-space: nowrap");
    expect(headStrong).not.toContain("mask-image");
    expect(planCss).toMatch(/\.na-stage\s+\.cli-app\s+\.na-turn-plan\s*\{[^}]*grid-template-columns:\s*minmax\(0,\s*1fr\)/);
  });

  it("starts request modal overlays below the mobile header and limits login focus rings to :focus-visible (U5, U7)", () => {
    expect(requestModalCss).toMatch(/@media\s*\(max-width:\s*720px\)\s*\{[\s\S]*?\.na-request-modal-overlay\s*\{[^}]*top:\s*var\(--na-request-overlay-top,\s*var\(--workspace-title-height,\s*56px\)\)/);
    expect(requestModalCss).toMatch(/@media\s*\(max-width:\s*720px\)\s*\{[\s\S]*?\.na-request-detail-overlay\s*\{[^}]*top:\s*var\(--na-request-overlay-top,\s*var\(--workspace-title-height,\s*56px\)\)/);
    expect(homeCss).toContain(".home-auth:focus, .home-auth :is(a, button):focus:not(:focus-visible) { outline: none; }");
  });

  it("keeps the Agent main pane on warm-paper canvas and avoids desktop white project slabs", () => {
    expect(toneCss).toMatch(/\.na-stage\s+\.cli-app\[data-page="cli"\]\s+\.cli-content\.glass\s*\{[^}]*background:\s*var\(--na-canvas\)/);
    expect(plushCss).not.toMatch(/\.na-stage\s+\.cli-app\s+\.cli-list\s+\.na-project\s*>\s*\.na-branch\s*\{[^}]*background:\s*var\(--na-paper\)/);
  });

  it("keeps the Bot/Agent switch prominent and desktop session rows compact", () => {
    expect(motionCss).toMatch(/\.rk-workspace\s+\.mode-switch\s*>\s*button\s*\{[^}]*height:\s*42px;[^}]*font-size:\s*15px;/);
    expect(plushCss).toMatch(/\.na-stage\s+\.cli-app\s+\.cli-list\s+\.cli-row\[data-level\]\s*\{[^}]*min-height:\s*44px;/);
    expect(plushCss).toMatch(/\.na-stage\s+\.cli-app\s+\.cli-list\s+\.cli-row\[data-level\]:not\(\[data-level="0"\]\)\s*\{[^}]*min-height:\s*38px;/);
    expect(plushCss).toMatch(/\.na-stage\s+\.cli-app\s+\.cli-list\s+\.cli-row-title\s*\{[^}]*font-size:\s*14px;/);
  });

  it("anchors child session pills at bottom-right so time and status stay vertically aligned across rows", () => {
    expect(plushCss).toMatch(/\.na-stage\s+\.cli-app\s+\.cli-list\s+\.cli-row\[data-parent\]\s+:is\(\.na-row-bottom,\s*\.na-worker-line\)\s*\{[^}]*padding-inline-end:\s*42px;/);
    expect(plushCss).toMatch(/\.na-stage\s+\.cli-app\s+\.cli-list\s+\.na-child-count\s*\{[^}]*position:\s*absolute;[^}]*inset-inline-end:\s*6px;[^}]*bottom:\s*2px;/);
    expect(phoneSessionsCss).toMatch(/\.na-stage\s+\.cli-app\s+\.cli-list\s+\.cli-row\[data-parent\]\s+:is\(\.na-row-bottom,\s*\.na-worker-line\)\s*\{[^}]*padding-inline-end:\s*50px;/);
    expect(phoneSessionsCss).toMatch(/\.na-stage\s+\.cli-app\s+\.cli-list\s+\.na-child-count\s*\{[^}]*position:\s*absolute;[^}]*inset-inline-end:\s*6px;[^}]*bottom:\s*2px;/);
    expect(phoneSessionsCss).toMatch(/\.na-sr\.cli-chip\s*\{[^}]*padding:\s*0;/);
  });
});
