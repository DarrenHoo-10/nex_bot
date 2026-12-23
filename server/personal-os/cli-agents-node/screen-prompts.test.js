// Approval dialogs read off a terminal screen. The Claude screens are what
// Claude Code 2.1.331 drew in a herdr-core terminal on Windows 11; the Codex one
// follows the Codex TUI's wording.
import { describe, expect, it } from "vitest";
import { ScreenPromptError, ScreenPrompts, TERMINAL_PROMPT_TOOL, parsePromptScreen, promptCard, promptQuestionCard } from "./screen-prompts.ts";
const RULE = "─".repeat(120);
const DOTS = "╌".repeat(120);
const CLAUDE_THEME = [
    "Welcome to Claude Code",
    "Choose the text style that looks best with your terminal:",
    "To change this later, run /theme",
    "❯ 1. Auto (match terminal)",
    "  2. Dark mode",
    "  3. Light mode",
    "  4. Dark mode (colorblind-friendly)",
    "  5. Light mode (colorblind-friendly)",
    "  6. Dark mode (ANSI colors only)",
    "  7. Light mode (ANSI colors only)",
    "Press Enter to continue…",
].join("\n");
const CLAUDE_THEME_UNNUMBERED = [
    "Welcome to Claude Code",
    "Choose the text style that looks best with your terminal:",
    "To change this later, run /theme",
    "❯ ✔ Auto (match terminal)",
    "  Dark mode",
    "  Light mode",
    "  Dark mode (colorblind-friendly)",
    "  Light mode (colorblind-friendly)",
    "  Dark mode (ANSI colors only)",
    "  Light mode (ANSI colors only)",
    "↑/↓ to navigate · enter to continue · ctrl+t to disable highlighting",
].join("\n");
const CLAUDE_READ = [
    "● I'll read the file.",
    RULE,
    " Read file",
    DOTS,
    " Read(C:\\Users\\Administrator\\AppData\\Local\\Temp\\permprobe\\outside\\x.txt)",
    DOTS,
    " Do you want to proceed?",
    " ❯ 1. Yes",
    "   2. Yes, allow reading from /c/Users/Administrator/AppData/Local/Temp/permprobe/outside during this session",
    "   3. No",
    "",
    " Esc to cancel · Tab to amend",
    "",
].join("\n");
const CLAUDE_BASH = [
    RULE,
    " Bash command",
    " Tip: auto mode handles these prompts for you — choose \"switch to auto mode\" below",
    " Initialize a new git repository named probe-repo",
    DOTS,
    " git init probe-repo",
    DOTS,
    " This command requires approval",
    " Do you want to proceed?",
    " ❯ 1. Yes",
    "   2. Yes, and don’t ask again for: git init *",
    "   3. Yes, and switch to auto mode · auto mode handles these prompts for you",
    "   4. No",
    " Esc to cancel · Tab to amend",
].join("\n");
const CODEX = [
    "• Running git init probe2",
    "",
    "  Would you like to run the following command?",
    "",
    "  $ git init probe2",
    "",
    "  Reason: create the repository",
    "",
    "› 1. Yes, proceed (y)",
    "  2. Yes, and don't ask again for this command (p)",
    "  3. No, and tell Codex what to do differently (esc)",
    "",
    "  Press enter to confirm or esc to cancel",
].join("\n");
const HOOK_CHOICES = ["Review hooks", "Trust all and continue", "Continue without trusting (hooks won't run)"];
const HOOK_WARNING = "Hooks can run outside the sandbox after you trust them.";
function codexHooks(cursor = 0) {
    return [
        "  Hooks need review",
        "  5 hooks are new or changed.",
        `  ${HOOK_WARNING}`,
        "", "",
        ...HOOK_CHOICES.map((label, i) => `${cursor === i ? "›" : " "} ${i + 1}. ${label}`),
        "",
        "  enter confirm · esc skip",
        "",
    ].join("\n");
}
// the same dialog with the question right above the options
const CODEX_QUESTION_LAST = [
    "  $ git init probe2",
    "  Would you like to run the following command?",
    "› 1. Yes, proceed (y)",
    "  2. Yes, and don't ask again for this command (p)",
    "  3. No, and tell Codex what to do differently (esc)",
].join("\n");
describe("parsePromptScreen", () => {
    it("recognizes Claude's first-run theme picker as an answerable choice", () => {
        const prompt = parsePromptScreen(CLAUDE_THEME);
        expect(prompt).toMatchObject({
            mode: "choice",
            question: "Choose the text style that looks best with your terminal:",
        });
        expect(prompt.options.map((option) => option.label)).toEqual([
            "Auto (match terminal)",
            "Dark mode",
            "Light mode",
            "Dark mode (colorblind-friendly)",
            "Light mode (colorblind-friendly)",
            "Dark mode (ANSI colors only)",
            "Light mode (ANSI colors only)",
        ]);
        expect(prompt.options[0].keys).toEqual(["enter"]);
        expect(prompt.options[1].keys).toEqual(["down", "enter"]);
        expect(promptQuestionCard(prompt, "claude").questions[0]?.options.map((option) => option.label)).toEqual(prompt.options.map((option) => option.label));
    });
    it("recognizes Claude 2.1.353's unnumbered theme picker and extended footer", () => {
        const prompt = parsePromptScreen(CLAUDE_THEME_UNNUMBERED);
        expect(prompt).toMatchObject({ mode: "choice", question: "Choose the text style that looks best with your terminal:" });
        expect(prompt.options.map((option) => option.label)).toEqual([
            "Auto (match terminal)",
            "Dark mode",
            "Light mode",
            "Dark mode (colorblind-friendly)",
            "Light mode (colorblind-friendly)",
            "Dark mode (ANSI colors only)",
            "Light mode (ANSI colors only)",
        ]);
        expect(prompt.options[0].keys).toEqual(["enter"]);
        expect(prompt.options[1].keys).toEqual(["down", "enter"]);
    });
    it("reads Claude's Read dialog: the call, its argument and the session option", () => {
        const prompt = parsePromptScreen(CLAUDE_READ);
        expect(prompt).toMatchObject({ title: "Read file", question: "Do you want to proceed?" });
        expect(prompt.options.map((option) => option.key)).toEqual(["1", "2", "3"]);
        expect(prompt.allow?.key).toBe("1");
        expect(prompt.always?.key).toBe("2");
        expect(prompt.deny?.key).toBe("3");
        expect(promptCard(prompt, "claude")).toEqual({
            tool: "Read",
            summary: "C:\\Users\\Administrator\\AppData\\Local\\Temp\\permprobe\\outside\\x.txt",
            detail: "Read file",
        });
    });
    it("reads Claude's Bash dialog and never takes the auto-mode option for always", () => {
        const prompt = parsePromptScreen(CLAUDE_BASH);
        expect(prompt.title).toBe("Bash command");
        expect(prompt.always?.label).toBe("Yes, and don’t ask again for: git init *");
        expect(prompt.deny).toMatchObject({ key: "4", label: "No" });
        const card = promptCard(prompt, "claude");
        expect(card.tool).toBe("Bash command");
        expect(card.summary).toBe("Initialize a new git repository named probe-repo");
        expect(card.detail).toContain("git init probe-repo");
        expect(card.detail).not.toContain("Tip:");
    });
    it("uses the hotkeys a Codex dialog shows, with the command below the question", () => {
        const prompt = parsePromptScreen(CODEX);
        expect(prompt).toMatchObject({ title: "Would you like to run the following command?", body: ["$ git init probe2", "Reason: create the repository"] });
        expect(prompt.allow?.key).toBe("y");
        expect(prompt.always?.key).toBe("p");
        expect(prompt.deny?.key).toBe("esc");
        expect(promptCard(prompt, "codex")).toEqual({
            tool: "shell",
            summary: "git init probe2",
            detail: "Would you like to run the following command?\nReason: create the repository",
        });
        expect(promptCard(parsePromptScreen(CODEX_QUESTION_LAST), "codex").summary).toBe("git init probe2");
    });
    it("joins wrapped continuation lines inside numbered Codex approval options", () => {
        const wrapped = [
            "  Would you like to run the following command?",
            "",
            "  Environment: local",
            "  Reason: 沙箱启动失败，是否允许在当前工作树只读查看 Git 差异",
            "",
            "  $ git rev-parse HEAD; git diff --no-ext-diff --no-color -U3 HEAD -- apps/apple src/personal",
            "",
            "› 1. Yes, proceed (y)",
            "  2. Yes, and don't ask again for commands that start with `git rev-parse HEAD; git",
            "     diff --no-color -U3 HEAD -- apps/apple src/personal` (p)",
            "  3. No, and tell Codex what to do differently (esc)",
            "",
            "  Press enter to confirm or esc to cancel",
        ].join("\n");
        const prompt = parsePromptScreen(wrapped);
        expect(prompt).not.toBeNull();
        expect(prompt.options).toHaveLength(3);
        expect(prompt.allow?.key).toBe("y");
        expect(prompt.always?.key).toBe("p");
        expect(prompt.deny?.key).toBe("esc");
    });
    it("reads Claude's workspace trust dialog and bypass permissions warning", () => {
        const trust = [
            " Accessing workspace:",
            "   D:\\projects\\nexbotcode",
            " Quick safety check: Is this a project you created or one you trust? (Like your own code,",
            " a well-known open source project, or work from your team). If not, review this folder first.",
            " ❯ 1. Yes, I trust this folder",
            "   2. No, exit",
            " Enter to confirm · Esc to cancel",
        ].join("\n");
        const parsedTrust = parsePromptScreen(trust);
        expect(parsedTrust).not.toBeNull();
        expect(parsedTrust.allow).toMatchObject({ key: "1", keys: ["enter"], label: "Yes, I trust this folder" });
        expect(parsedTrust.deny).toMatchObject({ key: "2", keys: ["down", "enter"], label: "No, exit" });
        const bypass = [
            " WARNING: Claude Code running in Bypass Permissions mode",
            " In Bypass Permissions mode, Claude Code will not ask for your approval before running commands.",
            " ❯ 1. No, exit",
            "   2. Yes, I accept",
            " Enter to confirm",
        ].join("\n");
        const parsedBypass = parsePromptScreen(bypass);
        expect(parsedBypass).not.toBeNull();
        expect(parsedBypass.allow).toMatchObject({ key: "2", keys: ["down", "enter"], label: "Yes, I accept" });
        expect(parsedBypass.deny).toMatchObject({ key: "1", keys: ["enter"], label: "No, exit" });
        const unnumberedBypass = [
            " WARNING: Claude Code running in Bypass Permissions mode",
            " In Bypass Permissions mode, Claude Code will not ask for your approval before running commands.",
            " > No, exit",
            "   Yes, I accept",
            " Enter to confirm",
        ].join("\n");
        const parsedUnnumbered = parsePromptScreen(unnumberedBypass);
        expect(parsedUnnumbered).not.toBeNull();
        expect(parsedUnnumbered.allow).toMatchObject({ keys: ["down", "enter"], label: "Yes, I accept" });
        expect(parsedUnnumbered.deny).toMatchObject({ keys: ["enter"], label: "No, exit" });
    });
    it("keeps the Codex hooks warning and choices separate from directory trust and tool approval", () => {
        const prompt = parsePromptScreen("Previous user question?\n" + codexHooks() + "\n".repeat(60));
        expect(prompt.mode).toBe("choice");
        expect(prompt.trust).toBeUndefined();
        expect(prompt.allow).toBeUndefined();
        expect(prompt.always).toBeUndefined();
        expect(prompt.deny?.label).toBe(HOOK_CHOICES[2]);
        expect(promptQuestionCard(prompt, "codex")).toEqual({
            tool: TERMINAL_PROMPT_TOOL,
            summary: "Hooks need review",
            questions: [{
                    header: "Codex", question: `Hooks need review\n5 hooks are new or changed.\n${HOOK_WARNING}`,
                    options: HOOK_CHOICES.map((label) => ({ label })), multiSelect: false, allowOther: false,
                }],
        });
        const wrapped = codexHooks(2).replace("trusting (hooks", "trusting\n     (hooks").replaceAll("\n", "\r\n");
        expect(parsePromptScreen(wrapped)?.fingerprint).toBe(prompt.fingerprint);
    });
    it("ignores incomplete hook menus and earlier menus above a live composer", () => {
        for (const frame of [
            codexHooks(-1), codexHooks().replace("  2.", "› 2."), codexHooks().replace(HOOK_WARNING, ""),
            codexHooks().replace("enter confirm · esc skip", ""), codexHooks().replace(/  3\..*\n/, ""),
            codexHooks() + "› Ask Codex to do anything\n  ? for shortcuts",
        ])
            expect(parsePromptScreen(frame)).toBeNull();
    });
    it("ignores screens that are no approval dialog", () => {
        const cases = [
            "",
            "❯ \n" + RULE + "\n  ? for shortcuts",
            // numbered text in an answer, no question above
            "Steps:\n1. Yes we can\n2. No we cannot",
            // a list that does not start at 1
            "Pick one?\n2. Yes\n3. No",
            // options without a no
            "Which model?\n❯ 1. Yes, opus\n  2. Yes, sonnet",
            // a numbered dialog far above the bottom of the screen
            CLAUDE_READ + "\n" + Array.from({ length: 12 }, (_, i) => `line ${i}`).join("\n"),
        ];
        for (const screen of cases)
            expect(parsePromptScreen(screen), JSON.stringify(screen.slice(0, 40))).toBeNull();
    });
    it("does not turn approval text above a live Codex input into a permission grant", () => {
        expect(parsePromptScreen(`${CODEX_QUESTION_LAST}\n› Ask Codex to do anything\n  ? for shortcuts`)).toBeNull();
        const dialog = parsePromptScreen("要执行以下命令吗？\n  $ pwd\n› 1. 允许 (y)\n  2. 拒绝 (esc)");
        expect(dialog).toMatchObject({ mode: "permission", allow: { keys: ["y"] }, deny: { keys: ["esc"] } });
    });
    it("reads the same dialog the same and a different one differently", () => {
        expect(parsePromptScreen(CLAUDE_READ).fingerprint).toBe(parsePromptScreen("noise above\n" + CLAUDE_READ).fingerprint);
        expect(parsePromptScreen(CLAUDE_READ).fingerprint).not.toBe(parsePromptScreen(CLAUDE_READ.replace("x.txt", "y.txt")).fingerprint);
    });
    it("classifies Claude's effort/model cache-loss confirmations as settingConfirm choices, never tool permissions", () => {
        const effortConfirm = [
            RULE,
            " Change effort level?",
            " Your next response will be slower and",
            " use more tokens",
            " ❯ 1. Yes",
            "   2. No",
            " Enter to confirm · Esc to cancel",
        ].join("\n");
        const parsedEffort = parsePromptScreen(effortConfirm);
        expect(parsedEffort).toMatchObject({ mode: "choice", settingConfirm: true, question: "Change effort level?" });
        expect(parsedEffort.allow).toMatchObject({ keys: ["enter"], label: "Yes" });
        const modelConfirm = [
            " Switch model?",
            " This conversation is cached for the current model. Switching to sonnet means the full history gets re-read.",
            " Your next response will be slower and use more tokens",
            " ❯ 1. No, keep current model",
            "   2. Yes, switch to sonnet",
            " Enter to confirm · Esc to cancel",
        ].join("\n");
        const parsedModel = parsePromptScreen(modelConfirm);
        expect(parsedModel).toMatchObject({ mode: "choice", settingConfirm: true, question: "Switch model?" });
        expect(parsedModel.allow).toMatchObject({ keys: ["down", "enter"], label: "Yes, switch to sonnet" });
        const quotaSwitch = [
            " You've reached your Fable limit for this week. Switch models?",
            " ❯ 1. Yes, switch to Sonnet",
            "   2. No",
        ].join("\n");
        expect(parsePromptScreen(quotaSwitch)?.settingConfirm).toBeUndefined();
    });
});
describe("ScreenPrompts", () => {
    const REF = "claude:11111111-1111-4111-8111-111111111111";
    const terminal = { ref: REF, engine: "claude", address: "t-1" };
    function rig(options = {}) {
        const state = { screen: CLAUDE_READ, waiting: true, reported: false, linked: true, terminals: [terminal], now: 1000 };
        const messages = [];
        const pressed = [];
        const prompts = new ScreenPrompts({
            terminals: () => state.terminals,
            reported: () => state.reported,
            maybeWaiting: async () => state.waiting,
            read: async () => state.screen,
            press: async (_address, keys) => void pressed.push(...keys),
            emit: (message) => (state.linked ? (messages.push(message), true) : false),
            linked: () => state.linked,
            now: () => state.now,
            graceMs: () => options.grace ?? 0,
        });
        const requests = () => messages.filter((m) => m.type === "cli.request");
        const resolved = () => messages.filter((m) => m.type === "cli.request.resolved");
        return { state, messages, pressed, prompts, requests, resolved };
    }
    it("turns a waiting dialog into one card and answers it with the dialog's keys", async () => {
        const r = rig();
        await r.prompts.scan();
        await r.prompts.scan();
        expect(r.requests()).toHaveLength(1);
        const card = r.requests()[0];
        expect(card).toMatchObject({ ref: REF, kind: "permission", tool: "Read", always: true });
        expect(r.prompts.owns(card.id)).toBe(true);
        expect(await r.prompts.answer({ id: card.id, decision: "allow", always: true })).toBe("ok");
        expect(r.pressed).toEqual(["2"]);
        expect(r.prompts.owns(card.id)).toBe(false);
    });
    it("denies with the dialog's no option and allows once with its first option", async () => {
        const r = rig();
        await r.prompts.scan();
        await r.prompts.answer({ id: r.requests()[0].id, decision: "deny" });
        expect(r.pressed).toEqual(["3"]);
        // the same dialog still on the screen comes back as a new card
        await r.prompts.scan();
        await r.prompts.answer({ id: r.requests()[1].id, decision: "allow" });
        expect(r.pressed).toEqual(["3", "1"]);
    });
    it("ignores a stale Codex frame after pressing the key, not a different approval", async () => {
        const r = rig();
        r.state.terminals = [{ ref: "codex:one", engine: "codex", address: "t-1" }];
        r.state.screen = CODEX;
        await r.prompts.scan();
        await r.prompts.answer({ id: r.requests()[0].id, decision: "deny" });
        await r.prompts.scan();
        expect(r.requests()).toHaveLength(1);
        r.state.screen = CODEX.replaceAll("probe2", "other");
        await r.prompts.scan();
        expect(r.requests()).toHaveLength(2);
        expect(r.pressed).toEqual(["esc"]);
    });
    it("waits out the grace time so a hook can report the prompt first", async () => {
        const r = rig({ grace: 4000 });
        await r.prompts.scan();
        expect(r.requests()).toHaveLength(0);
        r.state.now += 1000;
        await r.prompts.scan();
        expect(r.requests()).toHaveLength(0);
        r.state.now += 3500;
        await r.prompts.scan();
        expect(r.requests()).toHaveLength(1);
    });
    it("leaves a prompt to the hook that reported it and closes its own card", async () => {
        const r = rig();
        r.state.reported = true;
        await r.prompts.scan();
        expect(r.requests()).toHaveLength(0);
        r.state.reported = false;
        await r.prompts.scan();
        expect(r.requests()).toHaveLength(1);
        r.state.reported = true;
        await r.prompts.scan();
        expect(r.resolved()).toEqual([{ type: "cli.request.resolved", id: r.requests()[0].id, by: "terminal" }]);
    });
    it("closes the card when the dialog was answered at the computer and refuses a late answer", async () => {
        const r = rig();
        await r.prompts.scan();
        const card = r.requests()[0];
        r.state.screen = "● Done.\n" + RULE + "\n❯ ";
        r.state.waiting = false;
        await r.prompts.scan();
        expect(r.resolved()).toEqual([{ type: "cli.request.resolved", id: card.id, by: "terminal" }]);
        await expect(r.prompts.answer({ id: card.id, decision: "allow" })).rejects.toBeInstanceOf(ScreenPromptError);
        expect(r.pressed).toEqual([]);
    });
    it("keeps the card when the key could not be pressed", async () => {
        let fail = true;
        const messages = [];
        const prompts = new ScreenPrompts({
            terminals: () => [terminal],
            reported: () => false,
            maybeWaiting: async () => true,
            read: async () => CLAUDE_READ,
            press: async () => { if (fail)
                throw new Error("terminal busy"); },
            emit: (message) => (messages.push(message), true),
            linked: () => true,
            graceMs: () => 0,
        });
        await prompts.scan();
        const id = messages[0].id;
        await expect(prompts.answer({ id, decision: "allow" })).rejects.toThrow("terminal busy");
        expect(prompts.owns(id)).toBe(true);
        // the next scan sees the same dialog and keeps the same card
        await prompts.scan();
        expect(messages.filter((m) => m.type === "cli.request")).toHaveLength(1);
        fail = false;
        expect(await prompts.answer({ id, decision: "allow" })).toBe("ok");
    });
    it("tells Core on relink about a card that closed while the link was down", async () => {
        const r = rig();
        await r.prompts.scan();
        const card = r.requests()[0];
        r.state.linked = false;
        r.state.screen = "● Done.";
        r.state.waiting = false;
        await r.prompts.scan();
        expect(r.resolved()).toHaveLength(0);
        r.state.linked = true;
        r.prompts.relink();
        expect(r.resolved()).toEqual([{ type: "cli.request.resolved", id: card.id, by: "terminal" }]);
    });
    it("never types into a different dialog than the card showed", async () => {
        const r = rig();
        await r.prompts.scan();
        const card = r.requests()[0];
        r.state.screen = CLAUDE_BASH;
        await expect(r.prompts.answer({ id: card.id, decision: "allow" })).rejects.toMatchObject({ code: "not_found" });
        expect(r.pressed).toEqual([]);
    });
    it("closes the card when the terminal goes and announces open cards again after a reconnect", async () => {
        const r = rig();
        r.state.linked = false;
        await r.prompts.scan();
        expect(r.requests()).toHaveLength(0);
        r.state.linked = true;
        r.prompts.relink();
        expect(r.requests()).toHaveLength(1);
        r.state.terminals = [];
        await r.prompts.scan();
        expect(r.resolved()).toEqual([{ type: "cli.request.resolved", id: r.requests()[0].id, by: "gone" }]);
    });
    it("does not read a screen while the session is not waiting", async () => {
        const r = rig();
        r.state.waiting = false;
        let reads = 0;
        const prompts = new ScreenPrompts({
            terminals: () => [terminal],
            reported: () => false,
            maybeWaiting: async () => false,
            read: async () => (reads++, CLAUDE_READ),
            press: async () => undefined,
            emit: () => true,
            linked: () => true,
            graceMs: () => 0,
        });
        await prompts.scan();
        expect(reads).toBe(0);
        expect(prompts.openCount).toBe(0);
    });
    const codex = { ref: "codex:01a24e52-9c92-77b1-8231-310183ef07a8", engine: "codex", address: "t-2", instance: "original" };
    it.each([
        [0, 0, ["enter"]], [0, 1, ["down", "enter"]], [0, 2, ["down", "down", "enter"]], [2, 0, ["up", "up", "enter"]],
    ])("answers the explicit hooks choice using the current cursor (%i to %i)", async (cursor, target, keys) => {
        const r = rig();
        r.state.terminals = [codex];
        r.state.screen = codexHooks();
        await r.prompts.scan();
        await r.prompts.scan();
        expect(r.requests()).toHaveLength(1);
        const card = r.requests()[0];
        expect(card).toMatchObject({ kind: "question", tool: TERMINAL_PROMPT_TOOL, ref: codex.ref });
        const question = card.questions[0].question;
        const answer = { id: card.id, decision: "allow" };
        await expect(r.prompts.answer(answer)).rejects.toMatchObject({ code: "invalid" });
        await expect(r.prompts.answer({ ...answer, answers: { [question]: "Yes" } })).rejects.toMatchObject({ code: "invalid" });
        await expect(r.prompts.answer({ ...answer, answers: { Other: HOOK_CHOICES[1] } })).rejects.toMatchObject({ code: "invalid" });
        expect(r.pressed).toEqual([]);
        r.state.screen = codexHooks(cursor);
        await r.prompts.answer({ ...answer, answers: { [question]: HOOK_CHOICES[target] } });
        expect(r.pressed).toEqual(keys);
    });
    it.each(["changed count", "restarted", "late", "replaced"])("rejects a stale hooks choice before pressing any keys (%s)", async (cause) => {
        const r = rig();
        r.state.terminals = [codex];
        r.state.screen = codexHooks();
        await r.prompts.scan();
        const card = r.requests()[0];
        if (cause === "changed count")
            r.state.screen = codexHooks().replace("5 hooks", "6 hooks");
        if (cause === "restarted")
            r.state.terminals = [{ ...codex, instance: "other" }];
        if (cause === "replaced")
            r.state.terminals = [{ ...codex, address: "t-3" }];
        if (cause === "late")
            r.state.now = card.expiresAt;
        await expect(r.prompts.answer({ id: card.id, decision: "allow", answers: { [card.questions[0].question]: HOOK_CHOICES[1] } })).rejects.toMatchObject({ code: "not_found" });
        expect(r.pressed).toEqual([]);
        expect(r.prompts.openCount).toBe(0);
    });
    it("turns a Codex directory trust dialog into a question card with all options and navigates via cursor + Enter", async () => {
        const CODEX_TRUST = [
            "> You are in E:\\win10data\\projects\\CRRCProjects\\AutoSendJS",
            "",
            "  Do you trust the contents of this directory? Working with untrusted",
            "  contents comes with higher risk of prompt injection.",
            "",
            "› 1. Yes, continue",
            "  2. No, quit",
            "",
            "  Press enter to continue",
        ].join("\n");
        const parsed = parsePromptScreen(CODEX_TRUST);
        expect(parsed).toMatchObject({ mode: "choice", trust: true });
        expect(parsed.options[0]?.keys).toEqual(["enter"]);
        expect(parsed.options[1]?.keys).toEqual(["down", "enter"]);
        const qCard = promptQuestionCard(parsed, "codex");
        expect(qCard.tool).toBe(TERMINAL_PROMPT_TOOL);
        expect(qCard.questions[0]?.header).toBe("目录信任");
        expect(qCard.questions[0]?.question).toContain("Do you trust the contents of this directory?");
        expect(qCard.questions[0]?.options.map((o) => o.label)).toEqual(["Yes, continue", "No, quit"]);
        const codexRef = "codex:01a24e52-9c92-77b1-8231-310183ef07a8";
        const keysSent = [];
        const emitted = [];
        const prompts = new ScreenPrompts({
            terminals: () => [{ ref: codexRef, engine: "codex", address: "t2" }],
            reported: () => false,
            maybeWaiting: async () => true,
            read: async () => CODEX_TRUST,
            press: async (_addr, keys) => { keysSent.push(keys); },
            emit: (m) => { emitted.push(m); return true; },
            linked: () => true,
            graceMs: () => 0,
        });
        await prompts.scan();
        const card = emitted.find((m) => m.type === "cli.request");
        expect(card).toMatchObject({ kind: "question", tool: TERMINAL_PROMPT_TOOL });
        const questionKey = card.questions[0].question;
        await expect(prompts.answer({ id: card.id, decision: "allow", answers: { [questionKey]: "invalid" } })).rejects.toMatchObject({ code: "invalid" });
        expect(await prompts.answer({ id: card.id, decision: "allow", answers: { [questionKey]: "Yes, continue" } })).toBe("ok");
        expect(keysSent).toEqual([["enter"]]);
        await prompts.scan();
        const card2 = emitted.filter((m) => m.type === "cli.request")[1];
        expect(await prompts.answer({ id: card2.id, decision: "allow", answers: { [questionKey]: "No, quit" } })).toBe("ok");
        expect(keysSent).toEqual([["enter"], ["down", "enter"]]);
        expect(qCard.questions[0]?.allowOther).toBe(false);
    });
    it("suppresses stale terminal dialogs briefly after noteAnswered", async () => {
        const ref = "claude:01a24e52-9c92-77b1-8231-310183ef07a9";
        let clock = 10_000;
        const emitted = [];
        const prompts = new ScreenPrompts({
            terminals: () => [{ ref, engine: "claude", address: "t3" }],
            reported: () => false,
            maybeWaiting: async () => true,
            read: async () => "Do you want to proceed?\n❯ 1. Yes\n  2. No",
            press: async () => { },
            emit: (m) => { emitted.push(m); return true; },
            linked: () => true,
            now: () => clock,
            graceMs: () => 0,
        });
        prompts.noteAnswered(ref, 2500);
        await prompts.scan();
        expect(emitted).toHaveLength(0);
        clock += 2400;
        await prompts.scan();
        expect(emitted).toHaveLength(0);
        clock += 200;
        await prompts.scan();
        expect(emitted.filter((m) => m.type === "cli.request")).toHaveLength(1);
    });
    it("leaves manual cache confirmations to the user as choices", async () => {
        const r = rig();
        r.state.screen = [
            " Change effort level?",
            " Your next response will be slower and use more tokens",
            " ❯ Yes",
            "   No",
            " Enter to confirm · Esc to cancel",
        ].join("\n");
        await r.prompts.scan();
        expect(r.pressed).toEqual([]);
        expect(r.requests()[0]).toMatchObject({ kind: "question", tool: TERMINAL_PROMPT_TOOL, summary: "Change effort level?" });
    });
    it("never re-inserts a failed approval card or stale unsent/cooldown state after clear() across scope switch (R4.04 / R5.04)", async () => {
        const ref = "claude:01a24e52-9c92-77b1-8231-310183ef07aa";
        const ref2 = "claude:01a24e52-9c92-77b1-8231-310183ef07ab";
        let clock = 10_000;
        let linked = true;
        const emitted = [];
        let failPress;
        const pressGate = new Promise((_, reject) => { failPress = reject; });
        let pressEntered;
        const enteredPromise = new Promise((resolve) => { pressEntered = resolve; });
        const termA = { ref, engine: "claude", address: "t-a", launchId: "launch-a", scopeKey: "scope-a", hcGeneration: 1 };
        const termA2 = { ref: ref2, engine: "claude", address: "t-a2", launchId: "launch-a2", scopeKey: "scope-a", hcGeneration: 1 };
        let liveTerms = [termA, termA2];
        const prompts = new ScreenPrompts({
            terminals: () => liveTerms,
            reported: () => false,
            maybeWaiting: async () => true,
            read: async () => CLAUDE_READ,
            press: async () => {
                pressEntered();
                await pressGate;
            },
            emit: (m) => {
                if (!linked)
                    return false;
                emitted.push(m);
                return true;
            },
            linked: () => linked,
            now: () => clock,
            graceMs: () => 0,
        });
        await prompts.scan();
        const cards = emitted.filter((m) => m.type === "cli.request");
        expect(cards).toHaveLength(2);
        const card = cards.find((c) => c.ref === ref);
        const card2 = cards.find((c) => c.ref === ref2);
        expect(prompts.owns(card.id)).toBe(true);
        expect(prompts.owns(card2.id)).toBe(true);
        // Queue a REAL unsent cli.request.resolved by closing card2 via noteAnswered while unlinked (R5.04),
        // and hang answer() on card1 inside press()
        emitted.length = 0;
        linked = false;
        prompts.noteAnswered(ref2, 2500);
        expect(prompts.owns(card2.id)).toBe(false);
        expect(emitted).toEqual([]); // delivery failed because linked=false -> queued in unsent!
        linked = true;
        const answerPromise = prompts.answer({ id: card.id, decision: "allow" });
        await enteredPromise;
        // Scope switches -> bridge calls clear() and replaces terminals
        liveTerms = [];
        prompts.clear();
        // Now the stale press() rejects
        failPress(new Error("scope changed"));
        await expect(answerPromise).rejects.toThrow("scope changed");
        // Old card must NOT be re-inserted, and relink() must emit ZERO old requests and ZERO stale unsent resolves
        expect(prompts.owns(card.id)).toBe(false);
        expect(prompts.openCount).toBe(0);
        emitted.length = 0;
        prompts.relink();
        expect(emitted).toEqual([]);
        // Cooldown from the cleared scope was also cleared
        clock += 100;
        liveTerms = [{ ref: ref2, engine: "claude", address: "t-b", launchId: "launch-b", scopeKey: "scope-b", hcGeneration: 2 }];
        await prompts.scan();
        expect(emitted.filter((m) => m.type === "cli.request")).toHaveLength(1);
    });
});
