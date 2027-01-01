import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { loadAgyPoolToken, readImportedAgyPool } from "./agy-pool.ts";

const UTF8_BOM = Buffer.from([0xef, 0xbb, 0xbf]);

function withBom(text: string): Buffer {
  return Buffer.concat([UTF8_BOM, Buffer.from(text, "utf8")]);
}

let root: string;

beforeEach(() => {
  root = mkdtempSync(path.join(os.tmpdir(), "agy-pool-test-"));
});

afterEach(() => {
  rmSync(root, { recursive: true, force: true });
});

describe("agy pool config and token reading with UTF-8 BOM / CRLF", () => {
  const writeImported = (config: string | Buffer, token: string | Buffer) => {
    const dir = path.join(root, ".config", "agy-rotate-client");
    mkdirSync(dir, { recursive: true });
    writeFileSync(path.join(dir, "config.json"), config);
    writeFileSync(path.join(dir, "machine.token"), token);
  };

  it("reads imported config.json without BOM", async () => {
    writeImported(
      JSON.stringify({ server: "https://pool.example.test", machine_id: "m-plain" }),
      "tok-plain\n",
    );
    expect(await readImportedAgyPool(root)).toEqual({
      gatewayUrl: "https://pool.example.test",
      machineId: "m-plain",
      machineToken: "tok-plain",
    });
  });

  it("reads imported config.json and machine.token with UTF-8 BOM and CRLF", async () => {
    const configText = '{\r\n  "server": "https://pool.example.test/",\r\n  "machine_id": "m-win"\r\n}\r\n';
    writeImported(withBom(configText), withBom("tok-win-secret\r\n"));

    const result = await readImportedAgyPool(root);
    expect(result).toEqual({
      gatewayUrl: "https://pool.example.test",
      machineId: "m-win",
      machineToken: "tok-win-secret",
    });
    expect(result?.machineToken).not.toContain("\uFEFF");
    expect(result?.machineToken).not.toMatch(/[\r\n]/);
  });

  it("reads imported config.json with CRLF and no BOM while stripping BOM and CRLF from machine.token", async () => {
    const configText = '{\r\n  "server": "https://pool.example.test",\r\n  "machine_id": "m-crlf"\r\n}\r\n';
    writeImported(configText, withBom("tok-crlf-token\r\n"));

    const result = await readImportedAgyPool(root);
    expect(result).toEqual({
      gatewayUrl: "https://pool.example.test",
      machineId: "m-crlf",
      machineToken: "tok-crlf-token",
    });
    expect(result?.machineToken).not.toContain("\uFEFF");
    expect(result?.machineToken).not.toMatch(/[\r\n]/);
  });

  it("reads saved pool.json with UTF-8 BOM and CRLF", async () => {
    const poolFile = path.join(root, "pool.json");
    const body = '{\r\n  "gatewayUrl": "https://pool.example.test",\r\n  "machineId": "m-pool",\r\n  "machineToken": "tok-pool"\r\n}\r\n';
    writeFileSync(poolFile, withBom(body));

    expect(await loadAgyPoolToken(poolFile)).toEqual({
      gatewayUrl: "https://pool.example.test",
      machineId: "m-pool",
      machineToken: "tok-pool",
    });
  });
});
