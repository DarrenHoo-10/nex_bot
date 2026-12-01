import { describe, expect, it } from "vitest";
import {
  StreamMasker,
  looksSecret,
  maskDeep,
  maskText,
  maskVariants,
  parseExactSecretTemplate,
  parseSecretRef,
  replaceSecretTemplates,
  secretRefsIn,
  validateScene,
  validateSecretForm,
  validateSecretValues,
  type SecretForm,
} from "./secrets.ts";

describe("shared/secrets validation", () => {
  it("detects secret-like strings consistently with assistant-memory", () => {
    expect(looksSecret("-----BEGIN RSA PRIVATE KEY-----\nabc")).toBe(true);
    expect(looksSecret("sk-1234567890abcdef1234")).toBe(true);
    expect(looksSecret("password: mysecret123")).toBe(true);
    expect(looksSecret("密码：abc123456")).toBe(true);
    expect(looksSecret("DeepSeek API（个人账号）")).toBe(false);
    expect(looksSecret("https://api.deepseek.com")).toBe(false);
  });

  it("validates scene length, newlines, and secret-like content", () => {
    expect(validateScene("  DeepSeek API  ")).toBe("DeepSeek API");
    expect(() => validateScene("")).toThrow();
    expect(() => validateScene("a".repeat(61))).toThrow();
    expect(() => validateScene("line1\nline2")).toThrow();
    expect(() => validateScene("key sk-1234567890abcdef1234")).toThrow();
  });

  it("validates form fields, uniqueness, defaults and placeholders", () => {
    const form = validateSecretForm({
      fields: [
        { key: "base_url", label: "Base URL", type: "url", default: "https://api.deepseek.com" },
        { key: "api_key", label: "API Key", type: "password", placeholder: "sk-..." },
      ],
    });
    expect(form.fields).toHaveLength(2);
    expect(form.fields[0]!.required).toBe(true);

    expect(() => validateSecretForm({ fields: [] })).toThrow();
    expect(() =>
      validateSecretForm({
        fields: Array.from({ length: 9 }, (_, i) => ({ key: `f_${i}`, label: `F${i}`, type: "text" })),
      }),
    ).toThrow();
    expect(() =>
      validateSecretForm({
        fields: [
          { key: "BadKey", label: "Bad", type: "text" },
        ],
      }),
    ).toThrow();
    expect(() =>
      validateSecretForm({
        fields: [
          { key: "dup", label: "A", type: "text" },
          { key: "dup", label: "B", type: "text" },
        ],
      }),
    ).toThrow();
    expect(() =>
      validateSecretForm({
        fields: [{ key: "api_key", label: "API Key", type: "password", default: "sk-1234567890abcdef1234" }],
      }),
    ).toThrow();
    expect(() =>
      validateSecretForm({
        fields: [{ key: "api_key", label: "API Key", type: "password", placeholder: "password: secret123" }],
      }),
    ).toThrow();
  });

  it("validates values on create and update without leaking values in errors", () => {
    const form: SecretForm = validateSecretForm({
      fields: [
        { key: "email", label: "邮箱", type: "email" },
        { key: "url", label: "地址", type: "url", required: false },
        { key: "password", label: "密码", type: "password" },
      ],
    });

    const created = validateSecretValues(form, {
      email: "user@example.com",
      url: "https://mail.example.com",
      password: "s3cr3t-value",
    });
    expect(created).toEqual({
      email: "user@example.com",
      url: "https://mail.example.com",
      password: "s3cr3t-value",
    });

    // Update leaves empty fields unchanged
    const updated = validateSecretValues(
      form,
      { email: "", password: "" },
      { isUpdate: true, existing: created },
    );
    expect(updated).toEqual(created);

    // Added required field must be filled on update
    const expandedForm = validateSecretForm({
      fields: [...form.fields, { key: "token", label: "令牌", type: "password" }],
    });
    expect(() =>
      validateSecretValues(
        expandedForm,
        { email: "", password: "" },
        { isUpdate: true, existing: created, addedKeys: new Set(["token"]) },
      ),
    ).toThrow(/令牌/);

    // Invalid email error never echoes submitted value
    const badInput = "not-an-email-CANARY-999";
    let errMsg = "";
    try {
      validateSecretValues(form, { email: badInput, password: "abcde" });
    } catch (error) {
      errMsg = (error as Error).message;
    }
    expect(errMsg).toContain("邮箱");
    expect(errMsg).not.toContain("CANARY");

    // 16 KB cap
    expect(() =>
      validateSecretValues(form, { email: "a@b.co", password: "x".repeat(16 * 1024 + 1) }),
    ).toThrow(/16 KB/);
  });
});

describe("shared/secrets references", () => {
  const idA = "sec_7k2m3q4x5p6n";
  const idB = "sec_abc234567def";

  it("parses strict refs and exact templates", () => {
    expect(parseSecretRef(`${idA}.api_key`)).toEqual({ itemId: idA, field: "api_key" });
    expect(() => parseSecretRef("sec_short.api_key")).toThrow();
    expect(() => parseSecretRef(`${idA}.BadKey`)).toThrow();
    expect(parseExactSecretTemplate(`{{secret:${idA}.password}}`)).toEqual({ itemId: idA, field: "password" });
    expect(parseExactSecretTemplate(`prefix {{secret:${idA}.password}}`)).toBeNull();
  });

  it("finds nested template and bare references uniquely", () => {
    const refs = secretRefsIn({
      headers: { Authorization: `Bearer {{secret:${idA}.api_key}}` },
      secretEnv: { DB: `${idB}.dsn`, AGAIN: `${idA}.api_key` },
      nested: [`see ${idA}.base_url and {{secret:${idB}.dsn}}`],
    });
    expect(refs).toEqual([
      { itemId: idA, field: "api_key" },
      { itemId: idB, field: "dsn" },
      { itemId: idA, field: "base_url" },
    ]);
  });

  it("replaces templates from material map", () => {
    const mat = new Map([[`${idA}.api_key`, "sk-real-value"]]);
    expect(replaceSecretTemplates(`Bearer {{secret:${idA}.api_key}}`, mat)).toBe("Bearer sk-real-value");
  });
});

describe("shared/secrets masking", () => {
  it("masks raw, base64, base64url, url-encoded, and json-escaped forms", () => {
    const raw = 's+e/c=r"e\nt?&=1234';
    const variants = maskVariants(raw);
    expect(variants.length).toBeGreaterThanOrEqual(4);
    expect(variants).toContain(raw);
    expect(variants).toContain(Buffer.from(raw, "utf8").toString("base64"));
    expect(variants).toContain(Buffer.from(raw, "utf8").toString("base64url"));
    expect(variants).toContain(encodeURIComponent(raw));
    expect(variants).toContain(JSON.stringify(raw).slice(1, -1));

    const entries = [{ value: raw, label: "测试·密码" }];
    const sample = [
      `raw=${raw}`,
      `b64=${Buffer.from(raw, "utf8").toString("base64")}`,
      `b64url=${Buffer.from(raw, "utf8").toString("base64url")}`,
      `uri=${encodeURIComponent(raw)}`,
      `json=${JSON.stringify(raw).slice(1, -1)}`,
    ].join(" | ");

    const masked = maskText(sample, entries);
    expect(masked.count).toBe(5);
    expect(masked.text).toBe(
      "raw=[密钥:测试·密码] | b64=[密钥:测试·密码] | b64url=[密钥:测试·密码] | uri=[密钥:测试·密码] | json=[密钥:测试·密码]",
    );

    const external = maskText(sample, entries, { external: true });
    expect(external.count).toBe(5);
    expect(external.text).not.toContain("测试");
    expect(external.text).toContain("[已隐藏]");
  });

  it("ignores values shorter than 4 chars and prefers longest variant", () => {
    const res = maskText("abc abcdef abcdefgh", [
      { value: "abc", label: "Short" },
      { value: "abcdef", label: "Med" },
      { value: "abcdefgh", label: "Long" },
    ]);
    expect(res.text).toBe("abc [密钥:Med] [密钥:Long]");
    expect(res.count).toBe(2);
  });

  it("masks deep objects without mutating input", () => {
    const input = { stdout: "token=NEXBOT-CANARY-9988", nested: [{ v: Buffer.from("NEXBOT-CANARY-9988").toString("base64") }], n: 42 };
    const { value, count } = maskDeep(input, [{ value: "NEXBOT-CANARY-9988", label: "API·Key" }]);
    expect(count).toBe(2);
    expect(value.stdout).toBe("token=[密钥:API·Key]");
    expect(value.nested[0]!.v).toBe("[密钥:API·Key]");
    expect(value.n).toBe(42);
    expect(input.stdout).toContain("NEXBOT-CANARY-9988");
  });

  it("StreamMasker matches maskText across arbitrary chunk sizes", () => {
    const secret = "NEXBOT-CANARY-STREAM-001";
    const b64 = Buffer.from(secret, "utf8").toString("base64");
    const entries = [
      { value: secret, label: "DeepSeek·API Key" },
      { value: "NEXBOT-CANARY", label: "Prefix·Short" },
    ];
    const full = `start ${secret} middle ${b64} short NEXBOT-CANARY tail ${secret}`;
    const expected = maskText(full, entries).text;

    for (const chunkSize of [1, 2, 3, 5, 7, 13, 24, 64]) {
      const masker = new StreamMasker(entries);
      let out = "";
      for (let i = 0; i < full.length; i += chunkSize) {
        out += masker.push(full.slice(i, i + chunkSize));
      }
      out += masker.flush();
      expect(out).toBe(expected);
    }
  });
});
