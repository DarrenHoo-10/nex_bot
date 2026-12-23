import { randomUUID } from "node:crypto";
import { gunzipSync, gzipSync } from "node:zlib";
import { WebSocket } from "ws";
import { DICTATION_SAMPLE_RATE } from "../../../shared/dictation.ts";
const ENDPOINT = "wss://openspeech.bytedance.com/api/v3/sauc/bigmodel_async";
const MAX_RESPONSE = 1024 * 1024;
const PACKET_BYTES = DICTATION_SAMPLE_RATE * 2 / 5; // 200 ms, including a shorter last packet.
export function doubaoFromEnv(env, hotwords) {
    const key = env.NEXBOT_DOUBAO_ASR_API_KEY?.trim();
    if (!key)
        return;
    const config = { key, resource: env.NEXBOT_DOUBAO_ASR_RESOURCE_ID?.trim() || "volc.seedasr.sauc.duration", hotwords };
    return { open: events => new DoubaoSession(config, events) };
}
// Volcengine binary v1: 4-byte header, signed sequence, compressed size, gzip payload.
export function encodeDoubaoFrame(type, sequence, data) {
    const body = gzipSync(data);
    const header = Buffer.alloc(12);
    header[0] = 0x11;
    header[1] = (type === "request" ? 0x10 : 0x20) | (sequence < 0 ? 3 : 1);
    header[2] = type === "request" ? 0x11 : 0x01;
    header.writeInt32BE(sequence, 4);
    header.writeUInt32BE(body.length, 8);
    return Buffer.concat([header, body]);
}
export function decodeDoubaoFrame(frame) {
    const invalid = () => new Error("Invalid recognition frame");
    if (frame.length < 8 || frame[0] >> 4 !== 1 || frame[1] >> 4 !== 9)
        throw invalid();
    const flags = frame[1] & 15, compression = frame[2] & 15;
    const header = (frame[0] & 15) * 4;
    const offset = header + (flags & 1 ? 4 : 0) + (flags & 4 ? 4 : 0);
    if (header < 4 || offset + 4 > frame.length || frame.readUInt32BE(offset) !== frame.length - offset - 4 || compression > 1)
        throw invalid();
    const payload = frame.subarray(offset + 4);
    const raw = compression && payload.length ? gunzipSync(payload, { maxOutputLength: MAX_RESPONSE }) : payload;
    const reply = raw.length ? JSON.parse(raw.toString("utf8")) : {};
    if (!reply || typeof reply !== "object" || (reply.code && reply.code !== 1000 && reply.code !== 20000000))
        throw invalid();
    const text = reply.result?.text;
    if (text !== undefined && typeof text !== "string")
        throw invalid();
    return { text, last: (flags & 2) !== 0 };
}
class DoubaoSession {
    events;
    socket;
    sequence = 1;
    pending = Buffer.alloc(0);
    ready = false;
    ended = false;
    latest = "";
    constructor(config, events) {
        this.events = events;
        const id = randomUUID();
        this.socket = new WebSocket(ENDPOINT, { headers: {
                "X-Api-Key": config.key, "X-Api-Resource-Id": config.resource, "X-Api-Request-Id": id, "X-Api-Connect-Id": id,
            }, handshakeTimeout: 10_000, maxPayload: MAX_RESPONSE, perMessageDeflate: false });
        this.socket.on("error", () => this.fail());
        this.socket.on("close", () => this.fail());
        this.socket.on("open", () => {
            if (this.ended)
                return;
            const request = { user: { uid: "nexbot" }, audio: { format: "pcm", codec: "raw", rate: DICTATION_SAMPLE_RATE, bits: 16, channel: 1 },
                request: { model_name: "bigmodel", result_type: "full", enable_punc: true, enable_itn: true, enable_nonstream: true,
                    ...(config.hotwords.length ? { corpus: { context: JSON.stringify({ hotwords: config.hotwords.map(word => ({ word })) }) } } : {}) } };
            this.socket.send(encodeDoubaoFrame("request", this.sequence++, Buffer.from(JSON.stringify(request))));
        });
        this.socket.on("message", (frame, binary) => {
            if (this.ended)
                return;
            try {
                if (!binary || !Buffer.isBuffer(frame))
                    throw new Error("Invalid recognition response");
                const result = decodeDoubaoFrame(frame);
                if (!this.ready) {
                    this.ready = true;
                    this.events.ready();
                }
                if (result.text !== undefined)
                    this.latest = result.text;
                if (result.last)
                    this.ended = true;
                if (result.text !== undefined || result.last)
                    this.events.transcript(this.latest, result.last);
            }
            catch {
                this.fail();
            }
        });
    }
    write(pcm) {
        if (this.socket.bufferedAmount > 128_000)
            throw new Error("Recognition transport stalled");
        this.pending = Buffer.concat([this.pending, pcm]);
        // Keep one packet for the signed last frame, even when an utterance ends on a packet boundary.
        while (this.pending.length > PACKET_BYTES) {
            this.socket.send(encodeDoubaoFrame("audio", this.sequence++, this.pending.subarray(0, PACKET_BYTES)));
            this.pending = this.pending.subarray(PACKET_BYTES);
        }
    }
    finish() {
        this.socket.send(encodeDoubaoFrame("audio", -this.sequence++, this.pending));
        this.pending = Buffer.alloc(0);
    }
    fail() {
        if (this.ended)
            return;
        this.ended = true;
        this.events.failed();
    }
    close() {
        this.ended = true;
        this.pending = Buffer.alloc(0);
        this.socket.terminate();
    }
}
