// An ACP `elicitation/create` form (how Antigravity's `ask_question` reaches a client) as NexBot question
// cards, and the card's answers back as the form's content.
//
// The form is an MCP elicitation schema: a flat object whose properties are each one question. A property
// offers its choices in any of the MCP enum shapes, and Antigravity validates all of them:
//   single choice  {type:"string", enum:[…]}                       untitled
//                  {type:"string", enum:[…], enumNames:[…]}        titled (legacy)
//                  {type:"string", oneOf:[{const, title}]}         titled
//   several        {type:"array", items:{enum:[…]}}                untitled
//                  {type:"array", items:{anyOf:[{const, title}]}}  titled
// plus booleans, numbers and free text. The card shows the titles; the answer carries the values.
import { CLI_LIMITS, type CliRequestQuestion } from "../../../shared/cli-agents.ts";
import { clipUnits } from "./items.ts";

type Rec = Record<string, unknown>;
const rec = (value: unknown): Rec => (value && typeof value === "object" && !Array.isArray(value) ? (value as Rec) : {});
const text = (value: unknown): string => (typeof value === "string" ? value.trim() : "");

export interface ElicitationOption {
  /** what the card shows */
  label: string;
  /** what the form takes */
  value: string;
  description?: string;
}

export interface ElicitationField {
  key: string;
  /** the card's question text, unique within the form */
  label: string;
  header?: string;
  type: "string" | "boolean" | "number" | "integer" | "array";
  /** the choices; empty for free text and numbers */
  options: ElicitationOption[];
  multi?: boolean;
  optional?: boolean;
  /** Companion free-form property merged from Antigravity's `Optional free-form answer to: ...` pair. */
  freeformKey?: string;
  minItems?: number;
  maxItems?: number;
}

export class ElicitationAnswerError extends Error {}

const BOOLEAN_OPTIONS: ElicitationOption[] = [{ label: "是", value: "true" }, { label: "否", value: "false" }];
const FREEFORM_PREFIX = /^optional\s+free[- ]?form\s+answer\s+(?:to|for)\s*:\s*(.+)$/i;
const OPTIONAL_PREFIX = /^optional(?:\s|:)/i;
const COMPANION_SUFFIXES = ["_other", "_freeform", "_custom", "_text", "other", "freeform", "custom"];

function normalizeMatch(value: string): string {
  return value.trim().replace(/\s+/g, " ").toLowerCase();
}

function isCompanionFreeformKey(parentKey: string, key: string): boolean {
  const base = parentKey.toLowerCase();
  const candidate = key.toLowerCase();
  return COMPANION_SUFFIXES.some((suffix) => candidate === `${base}${suffix}`);
}

/** The choices a property (or an array's items) declares: undefined when it declares none, null when they are unusable. */
function choicesOf(schema: Rec): ElicitationOption[] | null | undefined {
  const titled = Array.isArray(schema.oneOf) ? schema.oneOf : Array.isArray(schema.anyOf) ? schema.anyOf : undefined;
  let options: ElicitationOption[];
  if (titled) {
    options = [];
    for (const raw of titled) {
      const entry = rec(raw);
      const value = typeof entry.const === "string" ? entry.const : typeof entry.const === "number" || typeof entry.const === "boolean" ? String(entry.const) : "";
      if (!value) return null;
      const description = text(entry.description);
      options.push({ label: text(entry.title) || value, value, ...(description ? { description } : {}) });
    }
  } else if (Array.isArray(schema.enum)) {
    const names = Array.isArray(schema.enumNames) ? schema.enumNames : undefined;
    if (names && names.length !== schema.enum.length) return null;
    options = [];
    for (const [index, raw] of schema.enum.entries()) {
      if (typeof raw !== "string" || !raw) return null;
      options.push({ label: text(names?.[index]) || raw, value: raw });
    }
  } else {
    return undefined;
  }
  if (!options.length || options.length > CLI_LIMITS.requestOptions) return null;
  const labels = new Set<string>();
  for (const option of options) {
    option.label = clipUnits(option.label, CLI_LIMITS.requestOption);
    if (option.description) option.description = clipUnits(option.description, CLI_LIMITS.requestDescription);
    // the answer names an option by its label, so two equal labels cannot be told apart
    if (labels.has(option.label)) return null;
    labels.add(option.label);
  }
  return options;
}

function count(value: unknown): number | undefined {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : undefined;
}

/** The questions of a form, or null when it holds something a card cannot ask (the CLI then asks in chat). */
export function elicitationFields(schema: unknown, message = ""): ElicitationField[] | null {
  const form = rec(schema);
  const entries = Object.entries(rec(form.properties));
  if ((form.type !== undefined && form.type !== "object") || !entries.length || entries.length > CLI_LIMITS.requestQuestions * 2) return null;
  const rawRequired = Array.isArray(form.required)
    ? form.required.filter((entry): entry is string => typeof entry === "string" && entry.length > 0)
    : [];
  const requiredSet = rawRequired.length > 0 ? new Set(rawRequired) : undefined;
  const fields: Array<ElicitationField & { asked: string; fellBackToKey: boolean }> = [];
  const used = new Set<string>();
  for (const [key, raw] of entries) {
    const property = rec(raw);
    const type = property.type;
    if (!key || key === "__proto__") return null;
    let field: Omit<ElicitationField, "key" | "label" | "header" | "optional" | "freeformKey">;
    if (type === "string") {
      const choices = choicesOf(property);
      if (choices === null) return null;
      field = { type, options: choices ?? [] };
    } else if (type === "boolean") {
      field = { type, options: BOOLEAN_OPTIONS };
    } else if (type === "number" || type === "integer") {
      field = { type, options: [] };
    } else if (type === "array") {
      const choices = choicesOf(rec(property.items));
      if (!choices) return null;
      const minItems = count(property.minItems);
      const maxItems = count(property.maxItems);
      field = { type, options: choices, multi: true, ...(minItems !== undefined ? { minItems } : {}), ...(maxItems !== undefined ? { maxItems } : {}) };
    } else {
      return null;
    }
    const title = text(property.title);
    const description = text(property.description);
    // Antigravity emits an optional companion string property (`Optional free-form answer to: <question>`)
    // alongside each choice property. Merge it onto its parent so one question stays one question and
    // custom "其他" answers write to the companion key instead of violating the enum constraint.
    if (field.type === "string" && field.options.length === 0 && !requiredSet?.has(key)) {
      const prefixMatch = FREEFORM_PREFIX.exec(description) ?? FREEFORM_PREFIX.exec(title);
      if (prefixMatch) {
        const target = normalizeMatch(prefixMatch[1]!);
        let parent: (typeof fields)[number] | undefined;
        for (let i = fields.length - 1; i >= 0; i--) {
          const candidate = fields[i]!;
          if (!candidate.options.length || candidate.freeformKey) continue;
          const askedNorm = normalizeMatch(candidate.asked);
          const labelNorm = normalizeMatch(candidate.label);
          if (
            askedNorm === target ||
            labelNorm === target ||
            (target.length >= 8 && (askedNorm.startsWith(target) || target.startsWith(labelNorm)))
          ) {
            parent = candidate;
            break;
          }
        }
        if (parent) {
          parent.freeformKey = key;
          continue;
        }
      }
      const prev = fields.at(-1);
      if (prev && prev.options.length > 0 && !prev.freeformKey && isCompanionFreeformKey(prev.key, key)) {
        prev.freeformKey = key;
        continue;
      }
    }
    // Claude's split: a short title is the question's tag, the description the question itself
    const fellBackToKey = !description && !title;
    const asked = description || title || (entries.length === 1 ? text(message) : "") || key;
    const header = description && title && title !== description ? clipUnits(title, CLI_LIMITS.requestOption) : "";
    let label = clipUnits(asked, CLI_LIMITS.requestQuestion);
    if (used.has(label)) label = clipUnits(`${clipUnits(asked, CLI_LIMITS.requestQuestion - key.length - 3)} (${key})`, CLI_LIMITS.requestQuestion);
    if (used.has(label) || label === "__proto__") return null;
    used.add(label);
    const optional = requiredSet ? !requiredSet.has(key) : OPTIONAL_PREFIX.test(description || title);
    fields.push({ key, label, asked, fellBackToKey, ...(header ? { header } : {}), ...(optional ? { optional: true } : {}), ...field });
  }
  if (!fields.length || fields.length > CLI_LIMITS.requestQuestions) return null;
  if (fields.length === 1 && fields[0]!.fellBackToKey && text(message)) {
    const label = clipUnits(text(message), CLI_LIMITS.requestQuestion);
    if (label && label !== "__proto__") fields[0]!.label = label;
  }
  return fields.map(({ asked: _asked, fellBackToKey: _fellBackToKey, ...rest }) => rest);
}

/** The fields as card questions. */
export function elicitationQuestions(fields: readonly ElicitationField[]): CliRequestQuestion[] {
  return fields.map((field) => ({
    question: field.label,
    ...(field.header ? { header: field.header } : {}),
    options: field.options.map((option) => ({ label: option.label, ...(option.description ? { description: option.description } : {}) })),
    ...(field.multi ? { multiSelect: true } : {}),
    ...(field.optional ? { optional: true } : {}),
    ...(field.options.length > 0 && !field.freeformKey ? { allowOther: false } : {}),
  }));
}

/** Splits a multi-choice answer into matched preset options and any unmatched free-form segments. */
function splitPickedOptions(
  answer: string,
  options: readonly ElicitationOption[],
): { picked: ElicitationOption[]; other: string[] } {
  const parts = answer.split(", ");
  const picked: ElicitationOption[] = [];
  const other: string[] = [];
  let at = 0;
  while (at < parts.length) {
    let match: { option: ElicitationOption; end: number } | null = null;
    for (let end = parts.length; end > at && !match; end--) {
      const candidate = parts.slice(at, end).join(", ").trim();
      const option = options.find((entry) => entry.label === candidate || entry.value === candidate);
      if (option) match = { option, end };
    }
    if (match) {
      if (!picked.includes(match.option)) picked.push(match.option);
      at = match.end;
    } else {
      const segment = parts[at]!.trim();
      if (segment) other.push(segment);
      at += 1;
    }
  }
  return { picked, other };
}

/** The form's content for the card's answers (question text to answer). Throws ElicitationAnswerError when an answer
 * does not fit its question. `fallback` answers a lone question (an answer in words from a phone). */
export function elicitationContent(fields: readonly ElicitationField[], answers: Readonly<Record<string, string>> | undefined, fallback?: string): Record<string, unknown> {
  const content: Record<string, unknown> = Object.create(null);
  for (const field of fields) {
    const answer = (answers?.[field.label] ?? (fields.length === 1 ? fallback : undefined))?.trim();
    if (!answer) {
      if (field.optional) continue;
      throw new ElicitationAnswerError("请回答 Antigravity 的每个问题");
    }
    if (field.type === "array") {
      const { picked, other } = splitPickedOptions(answer, field.options);
      if (other.length > 0 && !field.freeformKey) {
        throw new ElicitationAnswerError("请从 Antigravity 给出的选项中选择");
      }
      if (picked.length > 0) {
        if ((field.minItems !== undefined && picked.length < field.minItems) || (field.maxItems !== undefined && picked.length > field.maxItems)) {
          throw new ElicitationAnswerError("选择的数量不符合 Antigravity 的要求");
        }
        content[field.key] = picked.map((option) => option.value);
      } else if (!other.length) {
        throw new ElicitationAnswerError("请从 Antigravity 给出的选项中选择");
      }
      if (other.length > 0 && field.freeformKey) {
        content[field.freeformKey] = other.join(", ");
      }
    } else if (field.type === "boolean") {
      const option = field.options.find((entry) => entry.label === answer || entry.value === answer);
      if (!option) throw new ElicitationAnswerError("请选择是或否");
      content[field.key] = option.value === "true";
    } else if (field.type === "number" || field.type === "integer") {
      const value = Number(answer);
      if (!Number.isFinite(value) || (field.type === "integer" && !Number.isSafeInteger(value))) throw new ElicitationAnswerError("Antigravity 需要数字答案");
      content[field.key] = value;
    } else if (field.options.length) {
      const option = field.options.find((entry) => entry.label === answer || entry.value === answer);
      if (option) {
        content[field.key] = option.value;
      } else if (field.freeformKey) {
        content[field.freeformKey] = answer;
      } else {
        throw new ElicitationAnswerError("请从 Antigravity 给出的选项中选择");
      }
    } else {
      content[field.key] = answer;
    }
  }
  return content;
}
