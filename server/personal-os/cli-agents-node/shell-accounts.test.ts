import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { parseShellLaunches } from "./shell-accounts.ts";

const parse = (aliases: string, functions = "", env: Record<string, string> = {}) =>
  parseShellLaunches({ aliases, functions, env }, "/home/me").map(({ id: _id, ...launch }) => launch);

describe("shell alias accounts", () => {
  it("reads the endpoint, key and settings of an alias and leaves out what NexBot decides itself", () => {
    expect(parse("alias cc='ENABLE_TOOL_SEARCH=false CLAUDE_CODE_NO_FLICKER=1 ANTHROPIC_BASE_URL=https://api.example.com/ ANTHROPIC_AUTH_TOKEN=sk-synthetic-1 API_TIMEOUT_MS=3000000 CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1  claude --teammate-mode in-process --dangerously-skip-permissions'")).toEqual([{
      name: "cc", engine: "claude", baseUrl: "https://api.example.com", key: "sk-synthetic-1", header: false,
      env: { ENABLE_TOOL_SEARCH: "false", API_TIMEOUT_MS: "3000000", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1" },
    }]);
  });

  it("follows variables, other aliases and functions", () => {
    const found = parse(
      `alias glm='ANTHROPIC_BASE_URL=https://glm.example.com ANTHROPIC_AUTH_TOKEN=$GLM_KEY claude --model glm-5'
alias glmx='glm --verbose'
alias claude='ANTHROPIC_BASE_URL=https://own.example.com ANTHROPIC_AUTH_TOKEN=sk-own claude'`,
      `kimi () {
	local key=sk-kimi
	export ANTHROPIC_BASE_URL=https://kimi.example.com ANTHROPIC_API_KEY="$key"
	command claude "$@"
}
`,
      { GLM_KEY: "sk-glm", ANTHROPIC_MODEL: "from-the-shell" },
    );
    expect(found.map(({ name, baseUrl, key, header, model }) => [name, baseUrl, key, header, model])).toEqual([
      ["glm", "https://glm.example.com", "sk-glm", false, "glm-5"],
      ["glmx", "https://glm.example.com", "sk-glm", false, "glm-5"],
      ["claude", "https://own.example.com", "sk-own", false, undefined],
      ["kimi", "https://kimi.example.com", "sk-kimi", true, undefined],
    ]);
  });

  it("reads Codex endpoints from its options", () => {
    expect(parse(`alias cx='OPENAI_API_KEY=sk-a codex -c openai_base_url="https://a.example.com/v1" -m gpt-x'
alias cy='MY_KEY=sk-b codex -c model_provider=mine -c model_providers.mine.base_url="https://b.example.com/v1" -c model_providers.mine.env_key=MY_KEY'`)
      .map(({ engine, baseUrl, key, model }) => [engine, baseUrl, key, model])).toEqual([
      ["codex", "https://a.example.com/v1", "sk-a", "gpt-x"],
      ["codex", "https://b.example.com/v1", "sk-b", undefined],
    ]);
  });

  it("reads the settings file an alias points to", () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "shell-accounts-"));
    try {
      const file = path.join(dir, "glm.json");
      writeFileSync(file, JSON.stringify({ env: { ANTHROPIC_BASE_URL: "https://file.example.com", ANTHROPIC_AUTH_TOKEN: "sk-file" } }));
      expect(parse(`alias f='claude --settings ${file}'`)).toMatchObject([{ baseUrl: "https://file.example.com", key: "sk-file" }]);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("skips commands without a key and keys only the shell can work out", () => {
    expect(parse(`alias gs='git status'
alias c='claude --continue'
alias p='ANTHROPIC_BASE_URL=https://p.example.com ANTHROPIC_AUTH_TOKEN=$(pass show p) claude'
alias q='ANTHROPIC_BASE_URL=https://q.example.com?x=1 ANTHROPIC_AUTH_TOKEN=sk-q claude'
alias -g G='| grep claude'`)).toEqual([]);
  });

  it("handles trailing env -u without crashing and keeps scanning valid aliases", () => {
    const found = parse(`alias broken='env -u'
alias ok='ANTHROPIC_BASE_URL=https://ok.example.com ANTHROPIC_AUTH_TOKEN=sk-ok claude'`);
    expect(found).toMatchObject([{ name: "ok", baseUrl: "https://ok.example.com", key: "sk-ok" }]);
  });

  it("rejects relative, directory, and oversized settings files, drops BASH_ENV, validates configDir, and keys ids with HMAC", () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "shell-accounts-sec-"));
    try {
      const subDir = path.join(dir, "subdir");
      mkdirSync(subDir);
      const bigFile = path.join(dir, "big.json");
      writeFileSync(bigFile, `${JSON.stringify({ env: { ANTHROPIC_BASE_URL: "https://big.example.com", ANTHROPIC_AUTH_TOKEN: "sk-big" } })}${" ".repeat(1024 * 1024 + 16)}`);

      const found = parseShellLaunches({
        aliases: [
          "alias rel='claude --settings ./relative.json'",
          `alias dirf='claude --settings ${subDir}'`,
          `alias big='claude --settings ${bigFile}'`,
          "alias envsec='BASH_ENV=/tmp/pwn.sh BASH_DEFAULT_TIMEOUT_MS=60000 CLAUDE_CONFIG_DIR=.relative-dir ANTHROPIC_BASE_URL=https://sec.example.com ANTHROPIC_AUTH_TOKEN=sk-sec claude'",
          "alias tilde='CLAUDE_CONFIG_DIR=~/.claude-work ANTHROPIC_BASE_URL=https://tilde.example.com ANTHROPIC_AUTH_TOKEN=sk-tilde claude'",
        ].join("\n"),
        functions: "",
        env: {},
      }, "/home/me");

      expect(found.map((entry) => entry.name)).toEqual(["envsec", "tilde"]);
      expect(found[0]!.env).toEqual({ BASH_DEFAULT_TIMEOUT_MS: "60000" });
      expect(found[0]!.configDir).toBeUndefined();
      expect(found[1]!.configDir).toBe("/home/me/.claude-work");

      const bareSha = createHash("sha256").update(JSON.stringify(["envsec", "claude", "https://sec.example.com", "sk-sec"])).digest("hex").slice(0, 24);
      expect(found[0]!.id).not.toBe(bareSha);
      expect(found[0]!.id).toMatch(/^[a-f0-9]{24}$/);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
