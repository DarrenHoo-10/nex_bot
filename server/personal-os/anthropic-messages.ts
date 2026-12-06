import { now } from "./store.ts";

// Converts an OpenAI-style chat completion request to Anthropic's Messages API and back, for model connections that
// speak only Anthropic (assistant-model.ts) and for coding-agent transcripts (cli-agents/translation.ts).
type Json = Record<string, unknown>;
export function toAnthropic(body: Json): Json {
  const system: string[] = [], messages: Json[] = [];
  for (const item of body.messages as Json[]) {
    if (item.role === "system") { system.push(String(item.content ?? "")); continue; }
    if (item.role === "tool") { messages.push({ role: "user", content: [{ type: "tool_result", tool_use_id: item.tool_call_id, content: typeof item.content === "string" ? item.content : JSON.stringify(item.content) }] }); continue; }
    if (!["user", "assistant"].includes(String(item.role))) throw new Error("Unsupported background message");
    const content: Json[] = item.content ? [{ type: "text", text: String(item.content) }] : [];
    if (Array.isArray(item.tool_calls)) for (const call of item.tool_calls as Json[]) { const fn = call.function as Json; content.push({ type: "tool_use", id: call.id, name: fn.name, input: JSON.parse(String(fn.arguments)) }); }
    messages.push({ role: item.role, content: content.length ? content : [{ type: "text", text: " " }] });
  }
  const payload: Json = { model: body.model, system: system.join("\n\n"), messages, max_tokens: body.max_tokens };
  if (body.temperature !== undefined) payload.temperature = body.temperature;
  if (Array.isArray(body.tools)) payload.tools = (body.tools as Json[]).map((tool) => { const fn = tool.function as Json; return { name: fn.name, description: fn.description, input_schema: fn.parameters }; });
  const format = body.response_format as Json | undefined;
  const schema = format?.json_schema as Json | undefined;
  if (schema?.schema) {
    payload.tools = [{ name: "memory_result", description: "Return the structured memory result", input_schema: schema.schema }];
    payload.tool_choice = { type: "tool", name: "memory_result" };
  } else if (format?.type === "json_object") payload.system = `${payload.system}\nReturn only a valid JSON object.`;
  return payload;
}
export function fromAnthropic(response: Json, request: Json): Json {
  if (!Array.isArray(response.content)) throw new Error("Invalid provider response");
  const structured = Boolean((request.response_format as Json | undefined)?.json_schema);
  const content = (response.content as Json[]).filter((p) => structured ? p.type === "tool_use" && p.name === "memory_result" : p.type === "text").map((p) => structured ? JSON.stringify(p.input) : String(p.text)).join("");
  const usage = response.usage as Json | undefined;
  const tools = structured ? [] : (response.content as Json[]).filter((p) => p.type === "tool_use").map((p) => ({ id: p.id, type: "function", function: { name: p.name, arguments: JSON.stringify(p.input) } }));
  return { id: response.id, model: response.model, object: "chat.completion", created: Math.floor(now() / 1000), choices: [{ index: 0, message: { role: "assistant", content, ...(tools.length ? { tool_calls: tools } : {}) }, finish_reason: tools.length ? "tool_calls" : response.stop_reason === "max_tokens" ? "length" : "stop" }], usage: { prompt_tokens: usage?.input_tokens, completion_tokens: usage?.output_tokens } };
}
