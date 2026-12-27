// Isolated short-lived PDF text extraction worker.
// Reads raw PDF bytes from stdin and emits a single JSON line on stdout.
// Never performs network requests, filesystem writes, or secret/session access.

const MAX_INPUT_BYTES = 10 * 1024 * 1024;
const MAX_PAGES = 50;
const MAX_CHARS = 80_000;
const MAX_PAGE_CODE_UNITS = MAX_CHARS * 2 + 64;

// Silence library logging so stdout contains strictly one JSON line.
const noop = () => {};
console.log = noop;
console.info = noop;
console.debug = noop;
console.warn = noop;
console.error = noop;

// Defense-in-depth: block network fetches inside the worker process.
globalThis.fetch = () => Promise.reject(new Error("network_disabled"));

let emitted = false;
function finish(payload, exitCode) {
  if (emitted) return;
  emitted = true;
  const line = `${JSON.stringify(payload)}\n`;
  const timer = setTimeout(() => process.exit(exitCode), 500);
  timer.unref();
  process.stdout.write(line, () => process.exit(exitCode));
}

process.on("uncaughtException", () => {
  finish({ ok: false, code: "pdf_parse_failed", error: "PDF 文件解析失败" }, 1);
});

process.on("unhandledRejection", () => {
  finish({ ok: false, code: "pdf_parse_failed", error: "PDF 文件解析失败" }, 1);
});

function clampText(text, maxChars) {
  if (text.length <= maxChars) {
    return { text, truncated: false };
  }
  const chars = Array.from(text);
  if (chars.length <= maxChars) {
    return { text, truncated: false };
  }
  return { text: chars.slice(0, maxChars).join(""), truncated: true };
}

async function readStdin(maxBytes) {
  const chunks = [];
  let total = 0;
  for await (const chunk of process.stdin) {
    const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
    total += buf.length;
    if (total > maxBytes) {
      return { ok: false, code: "pdf_too_large", error: "PDF 文件过大，无法解析" };
    }
    chunks.push(buf);
  }
  if (total === 0) {
    return { ok: false, code: "pdf_invalid", error: "PDF 文件为空或已损坏" };
  }
  return { ok: true, data: Buffer.concat(chunks, total) };
}

function classifyError(err) {
  const name = err && typeof err === "object" && "name" in err ? String(err.name) : "";
  const msg = err && typeof err === "object" && "message" in err ? String(err.message) : "";
  if (name === "PasswordException" || /password|encrypted/i.test(msg)) {
    return { code: "pdf_encrypted", error: "暂不支持解析加密或受密码保护的 PDF 文件" };
  }
  if (
    name === "InvalidPDFException" ||
    name === "MissingPDFException" ||
    name === "FormatError" ||
    name === "RangeError" ||
    /invalid pdf|corrupt|malformed|unexpected|array length/i.test(msg)
  ) {
    return { code: "pdf_invalid", error: "PDF 文件无效或已损坏" };
  }
  return { code: "pdf_parse_failed", error: "PDF 文件解析失败" };
}

async function main() {
  const input = await readStdin(MAX_INPUT_BYTES);
  if (!input.ok) {
    finish(input, 0);
    return;
  }

  let pdfjs;
  try {
    pdfjs = await import("pdfjs-dist/legacy/build/pdf.mjs");
  } catch {
    finish({ ok: false, code: "pdf_worker_unavailable", error: "PDF 解析服务不可用" }, 0);
    return;
  }

  const loading = pdfjs.getDocument({
    data: new Uint8Array(input.data.buffer, input.data.byteOffset, input.data.byteLength),
    useSystemFonts: false,
    disableFontFace: true,
    isEvalSupported: false,
    useWorkerFetch: false,
    verbosity: 0,
  });

  let result;
  try {
    const pdf = await loading.promise;
    if (!pdf || !Number.isInteger(pdf.numPages) || pdf.numPages < 1) {
      result = { ok: false, code: "pdf_invalid", error: "PDF 文件无效或不包含页面" };
    } else {
      let content = "";
      let truncated = false;
      const pageLimit = Math.min(pdf.numPages, MAX_PAGES);
      for (let page = 1; page <= pageLimit && !truncated; page++) {
        const p = await pdf.getPage(page);
        try {
          const textContent = await p.getTextContent();
          const items = Array.isArray(textContent?.items) ? textContent.items : [];
          let pageText = "";
          for (let i = 0; i < items.length; i++) {
            const item = items[i];
            const str = item && typeof item.str === "string" ? item.str : "";
            if (i > 0) pageText += " ";
            pageText += str;
            if (content.length + pageText.length > MAX_PAGE_CODE_UNITS) break;
          }
          content += `\n[${page}]\n${pageText}`;
          const clamped = clampText(content, MAX_CHARS);
          content = clamped.text;
          if (clamped.truncated) {
            truncated = true;
          }
        } finally {
          try {
            p.cleanup();
          } catch {
            // ignore cleanup failure
          }
        }
      }
      result = { ok: true, text: content, truncated };
    }
  } catch (err) {
    const mapped = classifyError(err);
    result = { ok: false, code: mapped.code, error: mapped.error };
  } finally {
    try {
      await loading.destroy();
    } catch {
      // ignore destroy failure
    }
  }

  finish(result, 0);
}

void main();
