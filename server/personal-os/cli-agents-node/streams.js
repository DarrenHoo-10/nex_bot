// Terminal streams of the Agent bridge (plan 3.6): one herdr-core attach per
// stream Core opens, output relayed as DCP binary frames, input and credit
// relayed back. The sid is Core's; the herdr-core channel stays inside the
// attach object.
import { FRAME_PAYLOAD_MAX, TERM_HISTORY, clampTermSize, } from "../../../shared/cli-agents.ts";
import { TERM_INPUT, TERM_OUTPUT, decodeTermFrame, encodeTermFrame, splitPayload } from "../../../shared/cli-agent-frames.ts";
/** Output of one stream is merged for this long before it is framed. */
export const OUTPUT_COALESCE_MS = 16;
/** Open streams per device. */
export const MAX_STREAMS = 8;
function defaultErrorCode(error) {
    return hcErrorCode(error);
}
/** herdr-core and client failures as the error code Core and the web show. */
export function hcErrorCode(error) {
    const kind = typeof error === "object" && error !== null ? String(error.kind ?? "") : "";
    switch (kind) {
        case "hc_unavailable":
        case "hc_disconnected":
        case "hc_closed":
        case "hc_protocol":
            return "hc_unavailable";
        case "hc_version":
            return "hc_version";
        case "hc_draft":
            return "busy";
        case "hc_observe_only":
            return "read_only";
        case "not_found":
        case "finished":
        case "exited":
        case "terminal_finished":
            return "stopped";
        case "invalid_params":
            return "invalid";
        default:
            return "unknown";
    }
}
export class TermStreams {
    options;
    entries = new Map();
    /** Maps each opening `sid` to an immutable per-request token (P1.02) and optional writer address. */
    opening = new Map();
    resetGeneration = 0;
    hasWriter(address) {
        return [...this.opening.values()].some((o) => o.writerAddress === address) || [...this.entries.values()].some((entry) => entry.address === address && !entry.observe);
    }
    blocked = null;
    constructor(options) {
        this.options = options;
    }
    get count() {
        return this.entries.size;
    }
    has(sid) {
        return this.entries.has(sid);
    }
    /** Streams of one terminal, for tests and status. */
    addresses() {
        return [...this.entries.values()].map((entry) => entry.address);
    }
    /** While paused or disabled no stream opens and no input passes. */
    block(reason) {
        this.blocked = reason;
    }
    async open(request) {
        const { sid } = request;
        const fail = (code) => this.options.send({ type: "cli.term.error", sid, code });
        if (this.blocked)
            return fail(this.blocked);
        if (this.entries.has(sid) || this.opening.has(sid))
            return fail("invalid");
        if (!request.address)
            return fail("not_in_terminal");
        if (this.entries.size + this.opening.size >= (this.options.maxStreams ?? MAX_STREAMS))
            return fail("busy");
        const openToken = Symbol("stream-open");
        const openGen = this.resetGeneration;
        this.opening.set(sid, { token: openToken, writerAddress: request.observe ? null : request.address });
        let stream;
        try {
            const size = clampTermSize(request.cols, request.rows);
            stream = await this.options.attach({ terminal: request.address, cols: size.cols, rows: size.rows, history: TERM_HISTORY, observe: request.observe });
        }
        catch (error) {
            const stillPending = this.resetGeneration === openGen && this.opening.get(sid)?.token === openToken;
            if (this.opening.get(sid)?.token === openToken)
                this.opening.delete(sid);
            // Do not emit stale open errors onto a new connection or reused sid after closeAll/close (P1.02).
            if (!stillPending)
                return;
            return fail((this.options.errorCode ?? defaultErrorCode)(error));
        }
        const stillPending = this.resetGeneration === openGen && this.opening.get(sid)?.token === openToken;
        if (this.opening.get(sid)?.token === openToken)
            this.opening.delete(sid);
        if (!stillPending || this.entries.has(sid)) {
            silentClose(stream);
            return;
        }
        if (this.blocked) {
            // paused while the attach was under way
            silentClose(stream);
            return fail(this.blocked);
        }
        const entry = { sid, address: request.address, stream, observe: request.observe, chunks: [], bytes: 0, timer: null, silent: false };
        this.entries.set(sid, entry);
        stream.on("data", (data) => this.onData(entry, data));
        stream.on("resize", (size) => {
            if (entry.observe && this.entries.get(sid) === entry)
                this.options.send({ type: "cli.term.size", sid, cols: size.cols, rows: size.rows });
        });
        stream.on("close", (reason) => this.onClosed(entry, reason));
        // Guard against a stream that closed during async verification before listeners were attached (R7.03).
        if (stream.closed) {
            this.drop(entry);
            return fail("hc_unavailable");
        }
        const terminal = stream.terminal;
        this.options.send({
            type: "cli.term.opened",
            sid,
            cols: clampTermSize(terminal.cols, terminal.rows).cols,
            rows: clampTermSize(terminal.cols, terminal.rows).rows,
            observe: request.observe,
        });
    }
    /** A DCP binary frame from Core: terminal input. */
    input(frame) {
        const decoded = decodeTermFrame(frame);
        if (!decoded || decoded.type !== TERM_INPUT)
            return;
        const entry = this.entries.get(decoded.sid);
        if (!entry)
            return;
        if (entry.observe || this.blocked) {
            this.options.send({ type: "cli.term.error", sid: entry.sid, code: "read_only" });
            return;
        }
        try {
            entry.stream.write(decoded.payload);
        }
        catch (error) {
            this.options.send({ type: "cli.term.error", sid: entry.sid, code: (this.options.errorCode ?? defaultErrorCode)(error) });
        }
    }
    resize(sid, cols, rows) {
        const entry = this.entries.get(sid);
        if (!entry || entry.observe || this.blocked)
            return;
        const size = clampTermSize(cols, rows);
        try {
            entry.stream.resize(size.cols, size.rows);
        }
        catch (error) {
            this.options.log?.(`resize failed: ${String(error)}`);
        }
    }
    /** Core's browser has consumed `bytes`: herdr-core may send that much more. */
    credit(sid, bytes) {
        const entry = this.entries.get(sid);
        if (!entry)
            return;
        try {
            entry.stream.ack(bytes);
        }
        catch (error) {
            this.options.log?.(`credit failed: ${String(error)}`);
        }
    }
    /** Core closed the stream: nothing is sent back. */
    close(sid) {
        this.opening.delete(sid);
        const entry = this.entries.get(sid);
        if (!entry)
            return;
        entry.silent = true;
        this.flush(entry);
        this.drop(entry);
        silentClose(entry.stream);
    }
    /** Ends every stream; Core is told why unless the link is gone (`link_lost`).
     * The terminals themselves are never touched. */
    closeAll(reason) {
        this.resetGeneration += 1;
        for (const entry of Array.from(this.entries.values())) {
            entry.silent = true;
            this.flush(entry);
            this.drop(entry);
            silentClose(entry.stream);
            if (reason !== "link_lost" && reason !== "detached")
                this.options.send({ type: "cli.term.closed", sid: entry.sid, reason });
        }
        this.opening.clear();
    }
    /** Ends the streams of one terminal (the session was stopped or removed). */
    closeTerminal(address, reason) {
        for (const entry of Array.from(this.entries.values())) {
            if (entry.address !== address)
                continue;
            entry.silent = true;
            this.flush(entry);
            this.drop(entry);
            silentClose(entry.stream);
            this.options.send({ type: "cli.term.closed", sid: entry.sid, reason });
        }
    }
    // -- internals --------------------------------------------------------------
    onData(entry, data) {
        if (this.entries.get(entry.sid) !== entry || data.length === 0)
            return;
        entry.chunks.push(data);
        entry.bytes += data.length;
        if (entry.bytes >= FRAME_PAYLOAD_MAX) {
            this.flush(entry);
            return;
        }
        if (entry.timer)
            return;
        entry.timer = setTimeout(() => this.flush(entry), this.options.coalesceMs ?? OUTPUT_COALESCE_MS);
        entry.timer.unref?.();
    }
    flush(entry) {
        if (entry.timer)
            clearTimeout(entry.timer);
        entry.timer = null;
        if (entry.bytes === 0)
            return;
        const merged = entry.chunks.length === 1 ? entry.chunks[0] : Buffer.concat(entry.chunks, entry.bytes);
        entry.chunks = [];
        entry.bytes = 0;
        for (const part of splitPayload(merged, FRAME_PAYLOAD_MAX))
            this.options.sendBinary(encodeTermFrame(TERM_OUTPUT, entry.sid, part));
    }
    drop(entry) {
        if (entry.timer)
            clearTimeout(entry.timer);
        entry.timer = null;
        this.entries.delete(entry.sid);
    }
    onClosed(entry, reason) {
        if (this.entries.get(entry.sid) !== entry)
            return;
        this.flush(entry);
        this.drop(entry);
        const exitCode = typeof reason.exitCode === "number" ? reason.exitCode : undefined;
        if (reason.reason === "exited" || reason.reason === "killed")
            this.options.onExited?.(entry.address, exitCode, entry.stream);
        if (entry.silent || reason.reason === "detached")
            return;
        this.options.send({
            type: "cli.term.closed",
            sid: entry.sid,
            reason: reason.reason.slice(0, 64) || "closed",
            ...(exitCode === undefined ? {} : { exitCode }),
        });
    }
}
function silentClose(stream) {
    try {
        stream.close();
    }
    catch {
        // the connection is already gone
    }
}
