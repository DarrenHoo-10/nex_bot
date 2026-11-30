// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SecretItemSummary } from "../../shared/secrets";
import { SecretsSettings } from "./SecretsSettings";

const mocks = vi.hoisted(() => ({
  listSecrets: vi.fn(),
  getSecret: vi.fn(),
  patchSecret: vi.fn(),
  deleteSecret: vi.fn(),
  restoreSecret: vi.fn(),
  createRevealTicket: vi.fn(),
}));

vi.mock("./secrets-client", async (original) => ({
  ...(await original<typeof import("./secrets-client")>()),
  listSecrets: mocks.listSecrets,
  getSecret: mocks.getSecret,
  patchSecret: mocks.patchSecret,
  deleteSecret: mocks.deleteSecret,
  restoreSecret: mocks.restoreSecret,
  createRevealTicket: mocks.createRevealTicket,
}));

const multilineItem: SecretItemSummary = {
  id: "sec_abcdef234567",
  scene: "SSH 部署私钥",
  form: {
    fields: [
      { key: "private_key", label: "私钥", type: "multiline", required: true },
    ],
  },
  createdBy: "user:s1",
  version: 3,
  createdAt: 1_700_000_000_000,
  updatedAt: 1_700_000_000_000,
  lastUsedAt: null,
  deletedAt: null,
};

const deletedItem: SecretItemSummary = {
  ...multilineItem,
  id: "sec_deleted23456",
  scene: "已删密钥",
  version: 7,
  deletedAt: 1_700_000_100_000,
};

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  Object.values(mocks).forEach((fn) => fn.mockReset());
  mocks.listSecrets.mockResolvedValue({ items: [multilineItem], deleted: [deletedItem] });
  mocks.patchSecret.mockResolvedValue({ ...multilineItem, version: 4 });
  mocks.restoreSecret.mockResolvedValue({ ...deletedItem, version: 8, deletedAt: null });
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => { root.unmount(); });
  container.remove();
  vi.unstubAllGlobals();
});

function setTextareaValue(textarea: HTMLTextAreaElement, value: string) {
  const descriptor = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!;
  descriptor.set!.call(textarea, value);
  textarea.dispatchEvent(new Event("input", { bubbles: true }));
}

describe("SecretsSettings P1-7 & P1-12", () => {
  it("P1-7: uses masked multiline textarea editor for multiline fields and preserves newlines on save", async () => {
    await act(async () => {
      root.render(createElement(SecretsSettings, { active: true }));
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 25));
    });

    const editBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("编辑"));
    expect(editBtn).toBeTruthy();
    await act(async () => { editBtn!.click(); });

    const textarea = container.querySelector<HTMLTextAreaElement>("textarea.secret-textarea");
    expect(textarea).toBeTruthy();
    expect(textarea!.className).toContain("is-masked");

    const pemKey = "-----BEGIN OPENSSH PRIVATE KEY-----\nLINE2-SECRET\n-----END OPENSSH PRIVATE KEY-----";
    await act(async () => { setTextareaValue(textarea!, pemKey); });
    expect(textarea!.value).toBe(pemKey);

    const form = container.querySelector<HTMLFormElement>("form.secrets-editor")!;
    await act(async () => {
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    expect(mocks.patchSecret).toHaveBeenCalledWith(
      multilineItem.id,
      expect.objectContaining({
        expectedVersion: 3,
        values: { private_key: pemKey },
      }),
    );
  });

  it("P1-12: passes expectedVersion when restoring a deleted secret", async () => {
    await act(async () => {
      root.render(createElement(SecretsSettings, { active: true }));
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 25));
    });

    const toggleDeleted = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("最近删除"));
    expect(toggleDeleted).toBeTruthy();
    await act(async () => { toggleDeleted!.click(); });

    const restoreBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("恢复"));
    expect(restoreBtn).toBeTruthy();
    await act(async () => { restoreBtn!.click(); });

    expect(mocks.restoreSecret).toHaveBeenCalledWith(deletedItem.id, 7);
  });

  it("P2-1: caps added fields in settings editor at SECRET_MAX_FIELDS (8)", async () => {
    const eightFieldItem: SecretItemSummary = {
      ...multilineItem,
      id: "sec_eightfields2",
      scene: "八字段密钥",
      form: {
        fields: Array.from({ length: 8 }, (_, i) => ({
          key: `f${i + 1}`,
          label: `字段${i + 1}`,
          type: "password" as const,
          required: false,
        })),
      },
    };
    mocks.listSecrets.mockResolvedValueOnce({ items: [eightFieldItem], deleted: [] });

    await act(async () => {
      root.render(createElement(SecretsSettings, { active: true }));
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 25));
    });

    const editBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("编辑"));
    expect(editBtn).toBeTruthy();
    await act(async () => { editBtn!.click(); });

    const addBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("添加字段"));
    expect(addBtn).toBeTruthy();
    expect(addBtn!.disabled).toBe(true);
    expect(container.querySelectorAll(".secrets-edit-row")).toHaveLength(8);
  });
});
