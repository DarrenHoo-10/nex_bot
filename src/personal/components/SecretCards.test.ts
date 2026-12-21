// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SecretCardView } from "../../../shared/secrets";
import { SecretFillCard, SecretRevealCard } from "./SecretCards";
import { resetRevealProtectionForTests, SecretApiError } from "../secrets-client";

const mocks = vi.hoisted(() => ({
  submitSecretRequest: vi.fn(),
  dismissSecretRequest: vi.fn(),
  revealSecretRequest: vi.fn(),
  copySensitive: vi.fn(),
  setRevealProtection: vi.fn(),
}));

vi.mock("../secrets-client", async (original) => ({
  ...(await original<typeof import("../secrets-client")>()),
  submitSecretRequest: mocks.submitSecretRequest,
  dismissSecretRequest: mocks.dismissSecretRequest,
  revealSecretRequest: mocks.revealSecretRequest,
  copySensitive: mocks.copySensitive,
  setRevealProtection: mocks.setRevealProtection,
}));

const fillCard: SecretCardView = {
  requestId: "req_fill_1",
  kind: "fill",
  scene: "OpenAI API",
  form: {
    fields: [
      { key: "base_url", label: "接口地址", type: "url", required: true, default: "https://api.openai.com/v1" },
      { key: "api_key", label: "API Key", type: "password", required: true, placeholder: "sk-..." },
    ],
  },
  status: "pending",
  update: false,
  expiresAt: Date.now() + 600_000,
};

const revealCard: SecretCardView = {
  requestId: "req_rev_1",
  kind: "reveal",
  itemId: "sec_abcdef234567",
  scene: "Stripe 生产 Key",
  form: {
    fields: [
      { key: "api_key", label: "Secret Key", type: "password", required: true },
    ],
  },
  status: "pending",
  update: false,
  expiresAt: Date.now() + 600_000,
};

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  Object.defineProperty(document, "hidden", { configurable: true, value: false });
  Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });
  resetRevealProtectionForTests();
  Object.values(mocks).forEach((fn) => fn.mockReset());
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => { root.unmount(); });
  container.remove();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

function setInputValue(input: HTMLInputElement, value: string) {
  const descriptor = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!;
  descriptor.set!.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

describe("SecretFillCard", () => {
  it("validates required fields, retains input on submit failure, and collapses + clears on success", async () => {
    await act(async () => {
      root.render(createElement(SecretFillCard, { card: fillCard }));
    });

    const form = container.querySelector("form")!;
    // Missing required api_key triggers inline error without calling API
    await act(async () => {
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    expect(container.textContent).toContain("请填写「API Key」");
    expect(mocks.submitSecretRequest).not.toHaveBeenCalled();

    // Fill password and simulate server error -> value must remain in input
    const apiKeyInput = container.querySelector<HTMLInputElement>('input[name="api_key"]')!;
    expect(apiKeyInput.type).toBe("password");
    await act(async () => { setInputValue(apiKeyInput, "sk-test-secret-123456"); });
    mocks.submitSecretRequest.mockRejectedValueOnce(new SecretApiError(500, "网络异常"));

    await act(async () => {
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    expect(container.textContent).toContain("网络异常");
    expect(apiKeyInput.value).toBe("sk-test-secret-123456");

    // Retry succeeds -> card collapses to single status line with zero plaintext in DOM
    mocks.submitSecretRequest.mockResolvedValueOnce({
      ok: true,
      requestId: fillCard.requestId,
      itemId: "sec_abcdef234567",
      scene: fillCard.scene,
      version: 1,
    });
    await act(async () => {
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    expect(container.textContent).toContain("OpenAI API");
    expect(container.textContent).toContain("已保存");
    expect(container.innerHTML).not.toContain("sk-test-secret-123456");
  });

  it("shows '不修改' placeholder in update mode and skips empty fields on submit", async () => {
    const updateCard: SecretCardView = { ...fillCard, requestId: "req_fill_2", update: true, itemId: "sec_abcdef234567" };
    mocks.submitSecretRequest.mockResolvedValueOnce({
      ok: true,
      requestId: updateCard.requestId,
      itemId: "sec_abcdef234567",
      scene: updateCard.scene,
      version: 2,
    });
    await act(async () => {
      root.render(createElement(SecretFillCard, { card: updateCard }));
    });
    const urlInput = container.querySelector<HTMLInputElement>('input[name="base_url"]')!;
    const keyInput = container.querySelector<HTMLInputElement>('input[name="api_key"]')!;
    expect(urlInput.value).toBe("");
    expect(urlInput.placeholder).toBe("不修改");
    await act(async () => { setInputValue(keyInput, "sk-rotated-999999"); });
    await act(async () => {
      container.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    expect(mocks.submitSecretRequest).toHaveBeenCalledWith("req_fill_2", { api_key: "sk-rotated-999999" });
  });

  it("opens the secrets vault with the saved itemId when clicking the collapsed saved card", async () => {
    const onOpenVault = vi.fn();
    mocks.submitSecretRequest.mockResolvedValueOnce({
      ok: true,
      requestId: fillCard.requestId,
      itemId: "sec_abcdef234567",
      scene: fillCard.scene,
      version: 1,
    });
    await act(async () => {
      root.render(createElement(SecretFillCard, { card: fillCard, onOpenVault }));
    });
    const apiKeyInput = container.querySelector<HTMLInputElement>('input[name="api_key"]')!;
    await act(async () => { setInputValue(apiKeyInput, "sk-jump-vault"); });
    await act(async () => {
      container.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    const savedBtn = container.querySelector<HTMLButtonElement>('button[data-secret-status="provided"]');
    expect(savedBtn).not.toBeNull();
    await act(async () => { savedBtn!.click(); });
    expect(onOpenVault).toHaveBeenCalledWith("sec_abcdef234567");
  });
});

describe("SecretRevealCard", () => {
  it("burns plaintext automatically after 30s countdown and toggles reveal protection", async () => {
    const secretValue = "sk_live_canary_countdown_12345";
    mocks.revealSecretRequest.mockResolvedValueOnce({
      itemId: revealCard.itemId,
      scene: revealCard.scene,
      form: revealCard.form,
      values: { api_key: secretValue },
      revealedAt: Date.now(),
      ttlMs: 30_000,
    });

    await act(async () => {
      root.render(createElement(SecretRevealCard, { card: revealCard }));
    });
    expect(container.textContent).not.toContain(secretValue);

    const viewBtn = container.querySelector<HTMLButtonElement>("button")!;
    await act(async () => { viewBtn.click(); });

    expect(container.textContent).toContain(secretValue);
    expect(mocks.setRevealProtection).toHaveBeenCalledWith(true);

    // Advance 30.5 seconds -> must burn and release protection
    await act(async () => { vi.advanceTimersByTime(30_500); });
    expect(container.innerHTML).not.toContain(secretValue);
    expect(container.textContent).toContain("已焚毁");
    expect(mocks.setRevealProtection).toHaveBeenLastCalledWith(false);
  });

  it("burns plaintext immediately when document becomes hidden or hide button is clicked", async () => {
    const secretValue = "sk_live_canary_visibility_67890";
    mocks.revealSecretRequest.mockResolvedValueOnce({
      itemId: revealCard.itemId,
      scene: revealCard.scene,
      form: revealCard.form,
      values: { api_key: secretValue },
      revealedAt: Date.now(),
      ttlMs: 30_000,
    });

    await act(async () => {
      root.render(createElement(SecretRevealCard, { card: revealCard }));
    });
    await act(async () => {
      container.querySelector<HTMLButtonElement>("button")!.click();
    });
    expect(container.textContent).toContain(secretValue);

    Object.defineProperty(document, "hidden", { configurable: true, value: true });
    Object.defineProperty(document, "visibilityState", { configurable: true, value: "hidden" });
    await act(async () => {
      document.dispatchEvent(new Event("visibilitychange"));
    });

    expect(container.innerHTML).not.toContain(secretValue);
    expect(container.textContent).toContain("已焚毁");
    expect(mocks.setRevealProtection).toHaveBeenLastCalledWith(false);
  });

  it("displays already-revealed device notice on 409 conflict", async () => {
    mocks.revealSecretRequest.mockRejectedValueOnce(new SecretApiError(409, "已在 MacBook Pro 查看"));
    await act(async () => {
      root.render(createElement(SecretRevealCard, { card: revealCard }));
    });
    await act(async () => {
      container.querySelector<HTMLButtonElement>("button")!.click();
    });
    expect(container.textContent).toContain("已在 MacBook Pro 查看");
  });

  it("P1-5: discards late reveal response if page moved to background while request was in flight", async () => {
    const secretValue = "sk_live_canary_inflight_bg_99999";
    let resolveReveal!: (val: unknown) => void;
    mocks.revealSecretRequest.mockImplementationOnce(
      () => new Promise((resolve) => { resolveReveal = resolve; }),
    );
    Object.defineProperty(document, "hidden", { configurable: true, value: false });
    Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });

    await act(async () => {
      root.render(createElement(SecretRevealCard, { card: revealCard }));
    });
    // Click 查看 (request now in flight)
    await act(async () => {
      container.querySelector<HTMLButtonElement>("button")!.click();
    });

    // User switches to background BEFORE server responds
    Object.defineProperty(document, "hidden", { configurable: true, value: true });
    Object.defineProperty(document, "visibilityState", { configurable: true, value: "hidden" });
    await act(async () => {
      document.dispatchEvent(new Event("visibilitychange"));
    });

    // Even if user switches back or stays hidden, the invalidated in-flight response must NEVER display plaintext
    await act(async () => {
      resolveReveal({
        itemId: revealCard.itemId,
        scene: revealCard.scene,
        form: revealCard.form,
        values: { api_key: secretValue },
        revealedAt: Date.now(),
        ttlMs: 30_000,
      });
      await Promise.resolve();
    });

    expect(container.innerHTML).not.toContain(secretValue);
    expect(container.textContent).toContain("已焚毁");
  });
});
