import { createServer } from "node:http";
// Fixture control-plane health is outside any model-fetch accounting hook.
const fixtureFetch = globalThis.fetch;
function sse(chunks) {
    return chunks.map((chunk) => `data: ${JSON.stringify(chunk)}\n\n`).join("") + "data: [DONE]\n\n";
}
function openaiText(text) {
    return sse([
        {
            id: "chatcmpl-p0",
            object: "chat.completion.chunk",
            choices: [{ index: 0, delta: { role: "assistant", content: "" }, finish_reason: null }],
        },
        {
            id: "chatcmpl-p0",
            object: "chat.completion.chunk",
            choices: [{ index: 0, delta: { content: text }, finish_reason: null }],
        },
        {
            id: "chatcmpl-p0",
            object: "chat.completion.chunk",
            choices: [{ index: 0, delta: {}, finish_reason: "stop" }],
            usage: { prompt_tokens: 3, completion_tokens: 2, total_tokens: 5 },
        },
    ]);
}
function openaiTool(calls, usage, text) {
    return sse([
        {
            id: "chatcmpl-p0-tool",
            object: "chat.completion.chunk",
            choices: [{
                    index: 0,
                    delta: {
                        role: "assistant",
                        ...(text ? { content: text } : {}),
                        tool_calls: calls.map((call, index) => ({
                            index,
                            id: call.id,
                            type: "function",
                            function: { name: call.name, arguments: "" },
                        })),
                    },
                    finish_reason: null,
                }],
        },
        ...calls.map((call, index) => ({
            id: "chatcmpl-p0-tool",
            object: "chat.completion.chunk",
            choices: [{
                    index: 0,
                    delta: { tool_calls: [{ index, function: { arguments: call.args } }] },
                    finish_reason: null,
                }],
        })),
        {
            id: "chatcmpl-p0-tool",
            object: "chat.completion.chunk",
            choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }],
            ...(usage ? { usage } : {}),
        },
    ]);
}
function anthropicFrame(events) {
    return events.map((event) => {
        const record = event;
        return `event: ${record.type}\ndata: ${JSON.stringify(event)}\n\n`;
    }).join("");
}
function anthropicText(text, model) {
    return anthropicFrame([
        {
            type: "message_start",
            message: {
                id: "msg_p0",
                type: "message",
                role: "assistant",
                model,
                content: [],
                usage: { input_tokens: 1, output_tokens: 1 },
            },
        },
        { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } },
        { type: "content_block_delta", index: 0, delta: { type: "text_delta", text } },
        { type: "content_block_stop", index: 0 },
        { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 1 } },
        { type: "message_stop" },
    ]);
}
function anthropicTool(id, name, args, model) {
    return anthropicFrame([
        {
            type: "message_start",
            message: {
                id: "msg_p0_tool",
                type: "message",
                role: "assistant",
                model,
                content: [],
                usage: { input_tokens: 1, output_tokens: 1 },
            },
        },
        { type: "content_block_start", index: 0, content_block: { type: "tool_use", id, name, input: {} } },
        { type: "content_block_delta", index: 0, delta: { type: "input_json_delta", partial_json: args } },
        { type: "content_block_stop", index: 0 },
        { type: "message_delta", delta: { stop_reason: "tool_use" }, usage: { output_tokens: 1 } },
        { type: "message_stop" },
    ]);
}
function errorBody(message) {
    return JSON.stringify({
        type: "error",
        error: { type: "rate_limit_error", message },
    });
}
async function readBody(req) {
    const chunks = [];
    for await (const chunk of req)
        chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk));
    return Buffer.concat(chunks).toString("utf8");
}
function write(res, status, contentType, body) {
    res.writeHead(status, { "content-type": contentType });
    res.end(body);
}
export function startFakeModel(probeFetch = fixtureFetch) {
    const scripts = [];
    const requests = [];
    const server = createServer(async (req, res) => {
        if (req.method === "GET" && req.url === "/v1/models") {
            write(res, 200, "application/json", JSON.stringify({ data: [{ id: "fixture-model" }, { id: "fixture-reasoning" }] }));
            return;
        }
        if (req.method === "GET" && req.url === "/__nex_fixture_health") {
            write(res, 200, "application/json", JSON.stringify({ fixture: true }));
            return;
        }
        const body = await readBody(req);
        const url = req.url ?? "";
        requests.push({ url, body });
        const script = scripts.shift();
        if (!script) {
            write(res, 500, "application/json", errorBody(`no script for ${url}`));
            return;
        }
        if (script.waitFor)
            await script.waitFor;
        if (script.kind === "disconnect") {
            req.socket.destroy();
            return;
        }
        if (script.kind === "hang") {
            await new Promise((resolve) => {
                const done = () => resolve();
                req.on("aborted", done);
                req.on("close", done);
                res.on("close", done);
            });
            if (!res.writableEnded)
                res.end();
            return;
        }
        if (script.kind === "openai-error" || script.kind === "anthropic-error") {
            write(res, script.status, "application/json", errorBody(script.message));
            return;
        }
        if (script.kind === "openai-text") {
            if (JSON.parse(body).stream === false) {
                write(res, 200, 'application/json', JSON.stringify({ choices: [{ message: { content: script.text }, finish_reason: 'stop' }], usage: { prompt_tokens: 3, completion_tokens: 2 } }));
                return;
            }
            write(res, 200, "text/event-stream", openaiText(script.text));
            return;
        }
        if (script.kind === "openai-tool") {
            write(res, 200, "text/event-stream", openaiTool(script.calls, script.usage, script.text));
            return;
        }
        if (script.kind === "anthropic-text") {
            write(res, 200, "text/event-stream", anthropicText(script.text, "p0-anthropic"));
            return;
        }
        write(res, 200, "text/event-stream", anthropicTool(script.id, script.name, script.args, "p0-anthropic"));
    });
    return new Promise((resolve, reject) => {
        server.once("error", reject);
        let attempts = 0;
        const listen = () => server.listen(0, "127.0.0.1", async () => {
            const address = server.address();
            const port = typeof address === "object" && address ? address.port : 0;
            const origin = `http://127.0.0.1:${port}`;
            try {
                // Windows can allocate e.g. 6000/10080 when its dynamic range starts
                // at 1024. Fetch rejects these before sending any model request.
                // Probe only fixture health; never retry a business/model operation.
                const response = await probeFetch(origin + "/__nex_fixture_health", { signal: AbortSignal.timeout(5000) });
                const health = await response.json();
                if (!response.ok || health.fixture !== true)
                    throw new Error("Invalid synthetic model fixture health");
            }
            catch (error) {
                server.closeAllConnections();
                const badPort = error instanceof Error && error.cause instanceof Error && error.cause.message === "bad port";
                server.close(() => { if (badPort && ++attempts < 8)
                    listen();
                else
                    reject(error); });
                return;
            }
            resolve({
                origin,
                port,
                scripts,
                requests,
                close: () => new Promise((done, fail) => {
                    server.close((error) => error ? fail(error) : done());
                    server.closeAllConnections();
                }),
            });
        });
        listen();
    });
}
