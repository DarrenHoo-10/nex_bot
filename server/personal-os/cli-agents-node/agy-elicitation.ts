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
  minItems?: number;
  maxItems?: number;
}

export class ElicitationAnswerError extends Error {}

const BOOLEAN_OPTIONS: ElicitationOption[] = [{ label: "是", value: "true" }, { label: "否", value: "false" }];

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
  if ((form.type !== undefined && form.type !== "object") || !entries.length || entries.length > CLI_LIMITS.requestQuestions) return null;
  const fields: ElicitationField[] = [];
  const used = new Set<string>();
  for (const [key, raw] of entries) {
    const property = rec(raw);
    const type = property.type;
    if (!key || key === "__proto__") return null;
    let field: Omit<ElicitationField, "key" | "label" | "header">;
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
    // Claude's split: a short title is the question's tag, the description the question itself
    const title = text(property.title);
    const description = text(property.description);
    const asked = description || title || (entries.length === 1 ? text(message) : "") || key;
    const header = description && title && title !== description ? clipUnits(title, CLI_LIMITS.requestOption) : "";
    let label = clipUnits(asked, CLI_LIMITS.requestQuestion);
    if (used.has(label)) label = clipUnits(`${clipUnits(asked, CLI_LIMITS.requestQuestion - key.length - 3)} (${key})`, CLI_LIMITS.requestQuestion);
    if (used.has(label) || label === "__proto__") return null;
    used.add(label);
    fields.push({ key, label, ...(header ? { header } : {}), ...field });
  }
  return fields;
}

/** The fields as card questions. */
export function elicitationQuestions(fields: readonly ElicitationField[]): CliRequestQuestion[] {
  return fields.map((field) => ({
    question: field.label,
    ...(field.header ? { header: field.header } : {}),
    options: field.options.map((option) => ({ label: option.label, ...(option.description ? { description: option.description } : {}) })),
    ...(field.multi ? { multiSelect: true } : {}),
  }));
}

/** The options a several-choice answer names. The card joins labels with ", ", and a label may hold ", " itself, so
 * the longest label that fits is taken at each step. Null when some part names no option. */
function pickedOptions(answer: string, options: readonly ElicitationOption[]): ElicitationOption[] | null {
  const parts = answer.split(", ");
  const picked: ElicitationOption[] = [];
  let at = 0;
  while (at < parts.length) {
    let match: { option: ElicitationOption; end: number } | null = null;
    for (let end = parts.length; end > at && !match; end--) {
      const candidate = parts.slice(at, end).join(", ").trim();
      const option = options.find((entry) => entry.label === candidate || entry.value === candidate);
      if (option) match = { option, end };
    }
    if (!match) return null;
    if (!picked.includes(match.option)) picked.push(match.option);
    at = match.end;
  }
  return picked;
}

/** The form's content for the card's answers (question text to answer). Throws ElicitationAnswerError when an answer
 * does not fit its question. `fallback` answers a lone question (an answer in words from a phone). */
export function elicitationContent(fields: readonly ElicitationField[], answers: Readonly<Record<string, string>> | undefined, fallback?: string): Record<string, unknown> {
  const content: Record<string, unknown> = Object.create(null);
  for (const field of fields) {
    const answer = (answers?.[field.label] ?? (fields.length === 1 ? fallback : undefined))?.trim();
    if (!answer) throw new ElicitationAnswerError("请回答 Antigravity 的每个问题");
    if (field.type === "array") {
      const picked = pickedOptions(answer, field.options);
      if (!picked?.length) throw new ElicitationAnswerError("请从 Antigravity 给出的选项中选择");
      if ((field.minItems !== undefined && picked.length < field.minItems) || (field.maxItems !== undefined && picked.length > field.maxItems)) {
        throw new ElicitationAnswerError("选择的数量不符合 Antigravity 的要求");
      }
      content[field.key] = picked.map((option) => option.value);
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
      if (!option) throw new ElicitationAnswerError("请从 Antigravity 给出的选项中选择");
      content[field.key] = option.value;
    } else {
      content[field.key] = answer;
    }
  }
  return content;
}
