import { createHash } from "node:crypto";
import type { SQLInputValue } from "node:sqlite";

export type Row = Record<string, string | number | null>;

/** Minimal secret-store interface used by DeviceNode and thin desktop/Linux clients. */
export interface NodeSecretStore {
  readonly dir: string;
  get(sql: string, ...args: SQLInputValue[]): Row | undefined;
  run(sql: string, ...args: SQLInputValue[]): unknown;
  encrypt(value: string): string;
  decrypt(value: string): string;
}

export const now = () => Date.now();
export const hash = (value: string) => createHash("sha256").update(value).digest("hex");

export function text(value: unknown, max = 32_000): string {
  if (typeof value !== "string" || !value.trim() || value.length > max) {
    throw new Error("请输入有效内容（长度超出限制或为空）");
  }
  return value.trim();
}

export const DEVICE_LEASE_MS = 30_000;
export const DEVICE_DEADLINE_MS = 120_000;

export const phoneReads = ["list_apps", "get_state", "screenshot"];

const semver = /^\d+\.\d+\.\d+$/;

/** Numeric x.y.z comparison; anything malformed is never treated as newer. */
export function newerVersion(candidate: string, current: string) {
  if (!semver.test(candidate)) return false;
  if (!semver.test(current)) return true;
  const a = candidate.split(".").map(Number);
  const b = current.split(".").map(Number);
  for (let index = 0; index < 3; index++) {
    if (a[index] !== b[index]) return a[index] > b[index];
  }
  return false;
}
