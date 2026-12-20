// Embedded into the standalone nex.mjs via Function.toString(); keep this free of external references.
export function parseNexFindingsArg(value, fileContents = false) {
  const text = value.trim();
  if (!text) return null;
  if (!fileContents && !text.startsWith("[") && !text.startsWith("{")) {
    return text === value ? value : null;
  }
  try {
    const parsed = JSON.parse(text);
    return Array.isArray(parsed) ? parsed : null;
  } catch {
    return null;
  }
}
