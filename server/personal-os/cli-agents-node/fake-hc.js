// An in-memory herdr-core for the bridge tests: the same calls the bridge makes
// (`HcLike`), terminals that record what they were given, and hooks to play the
// part of the person at the computer (a draft in the input line) and of the CLI
// (a program that exits, output that arrives). Test support only; production
// code never imports it.
import { EventEmitter } from "node:events";
import { HcError } from "./hc.ts";
export class FakeStream extends EventEmitter {
    address;
    params;
    terminal;
    observe;
    writes = [];
    acks = [];
    resizes = [];
    closed = false;
    constructor(address, params, cols, rows, identity) {
        super();
        this.address = address;
        this.params = params;
        this.terminal = { cols, rows, ...(identity ?? { address }) };
        this.observe = params.observe;
    }
    write(data) {
        if (this.observe)
            throw new HcError("hc_observe_only", "an observing stream takes no input");
        this.writes.push(Buffer.from(data));
    }
    resize(cols, rows) {
        if (this.observe)
            throw new HcError("hc_observe_only", "an observing stream cannot resize");
        this.resizes.push([cols, rows]);
    }
    ack(bytes) {
        this.acks.push(bytes);
    }
    close() {
        if (this.closed)
            return;
        this.closed = true;
        this.emit("close", { reason: "detached" });
    }
    /** Output as the terminal would produce it. */
    push(data) {
        if (!this.closed)
            this.emit("data", Buffer.from(data));
    }
    /** The program behind the terminal ended. */
    finish(reason = "exited", exitCode = 0) {
        if (this.closed)
            return;
        this.closed = true;
        this.emit("close", { reason, exitCode });
    }
    text() {
        return Buffer.concat(this.writes).toString("utf8");
    }
}
export class FakeHc extends EventEmitter {
    terminals = new Map();
    runs = [];
    /** terminals where a person has typed something that is not sent yet */
    drafts = new Set();
    /** set to make the next ensureStarted() calls fail */
    unavailable = null;
    /** plays the CLI: runs after a terminal is created, before `run` answers */
    onRun = null;
    /** delay of every `run`, to test slow starts */
    runDelayMs = 0;
    closed = false;
    starts = 0;
    subscribes = 0;
    counter = 0;
    turn = 0;
    async ensureStarted() {
        this.starts += 1;
        if (this.unavailable)
            throw this.unavailable;
    }
    close() {
        this.closed = true;
    }
    state() {
        return { status: this.unavailable ? "unavailable" : "ready", since: 0, attempt: 0 };
    }
    async run(params) {
        if (this.runDelayMs)
            await new Promise((resolve) => setTimeout(resolve, this.runDelayMs));
        if (params.name && [...this.terminals.values()].some((t) => t.name === params.name && t.state === "live")) {
            throw new HcError("name_taken", `name ${params.name} is taken`);
        }
        this.runs.push(params);
        const address = `t-${++this.counter}`;
        const terminal = {
            address,
            name: params.name ?? null,
            state: "live",
            argv: params.argv,
            cwd: params.cwd ?? "",
            cols: params.size?.cols ?? 120,
            rows: params.size?.rows ?? 36,
            pid: 1000 + this.counter,
            labels: { ...params.labels },
            exit_code: null,
            reason: null,
            created_ms: Date.now(),
            finished_ms: null,
            env: { ...params.env },
            streams: [],
            sent: [],
            interrupts: 0,
            pressed: [],
        };
        this.terminals.set(address, terminal);
        this.onRun?.(terminal, params);
        this.emitEvent("created", address);
        return terminal;
    }
    async list(params = {}) {
        const labels = params.labels ?? {};
        const terminals = [...this.terminals.values()].filter((t) => (params.all || t.state === "live") && Object.entries(labels).every(([key, value]) => t.labels[key] === value));
        return { terminals: terminals.map(plain), hidden_finished: 0, machines: [] };
    }
    async get(address) {
        const terminal = this.terminals.get(address);
        if (!terminal)
            throw new HcError("not_found", "no such terminal");
        return plain(terminal);
    }
    async read(address) {
        if (!this.terminals.has(address))
            throw new HcError("not_found", "no such terminal");
        const terminal = this.terminals.get(address);
        return { text: terminal.screen ?? terminal.reason ?? "", complete: true };
    }
    /** plays the CLI after keys were pressed */
    onKeys = null;
    /** plays the CLI right after a guarded send lands */
    onSend = null;
    async enterGuarded(address, deadline, allow, signal) {
        return this.keysGuarded(address, ["enter"], deadline, allow, signal);
    }
    async keysGuarded(address, keys, deadline, allow, signal) {
        const [terminal, screen] = await Promise.all([this.get(address), this.read(address)]);
        if (this.closed || this.drafts.has(address) || !screen.complete || !allow(terminal, screen.text) || signal?.aborted || Date.now() >= deadline)
            return;
        await this.keys(address, keys);
    }
    async keys(address, keys) {
        const terminal = this.terminals.get(address);
        if (!terminal || terminal.state !== "live")
            throw new HcError("not_found", "no such terminal");
        terminal.pressed.push(...keys);
        this.onKeys?.(terminal, keys);
        return { turn: this.turn };
    }
    async sendGuarded(params, options) {
        await options?.beforeSend?.();
        const terminal = this.live(params.terminal);
        if (this.drafts.has(terminal.address))
            throw new HcError("hc_draft", "a person has an unsent draft", "ask them to send or clear it");
        terminal.sent.push(params);
        this.onSend?.(terminal, params);
        return { turn: ++this.turn, started: true };
    }
    async interrupt(address) {
        const terminal = this.live(address);
        terminal.interrupts += 1;
        return { outcome: "interrupted" };
    }
    async attach(params) {
        const terminal = this.live(params.terminal);
        const stream = new FakeStream(terminal.address, params, terminal.cols, terminal.rows, {
            address: terminal.address,
            pid: terminal.pid,
            state: terminal.state,
            labels: { ...terminal.labels },
        });
        terminal.streams.push(stream);
        return stream;
    }
    async subscribe() {
        this.subscribes += 1;
        return { seq: 0, terminals: [...this.terminals.values()].filter((t) => t.state === "live").map(plain), resync: false };
    }
    // -- test controls ---------------------------------------------------------------
    /** Plays the process kill a bridge does: the live terminal running `pid` ends as killed. */
    killed = [];
    killPid(pid) {
        this.killed.push(pid);
        const terminal = [...this.terminals.values()].find((t) => t.pid === pid && t.state === "live");
        if (terminal)
            this.exit(terminal.address, 1);
        return Boolean(terminal);
    }
    /** The program exits; its streams close with `exited`. */
    exit(address, exitCode = 0, screen = "") {
        const terminal = this.terminals.get(address);
        if (!terminal || terminal.state !== "live")
            return;
        terminal.state = "finished";
        terminal.exit_code = exitCode;
        terminal.reason = screen;
        terminal.finished_ms = Date.now();
        for (const stream of terminal.streams)
            stream.finish("exited", exitCode);
        this.emitEvent("finished", address);
    }
    streamsOf(address) {
        return this.terminals.get(address)?.streams ?? [];
    }
    /** The terminal that was created last. */
    last() {
        const all = [...this.terminals.values()];
        return all[all.length - 1];
    }
    emitEvent(type, terminal) {
        const event = { seq: ++this.counter, type, terminal, data: {} };
        this.emit("event", event);
    }
    live(address) {
        const terminal = this.terminals.get(address);
        if (!terminal)
            throw new HcError("not_found", "no such terminal");
        if (terminal.state !== "live")
            throw new HcError("finished", "the terminal has ended");
        return terminal;
    }
}
function plain(terminal) {
    const { env: _env, streams: _streams, sent: _sent, interrupts: _interrupts, screen: _screen, pressed: _pressed, ...rest } = terminal;
    return { ...rest };
}
