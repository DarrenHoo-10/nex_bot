import { DICTATION_MAX_MS, DICTATION_SAMPLE_RATE } from "../../../shared/dictation.ts";
const PACKET_BYTES = 12 * 1024; // The v2 audio field allows up to 15 KB.
const MAX_QUEUED_BYTES = DICTATION_SAMPLE_RATE * 2 * 4;
const CHANNEL_WARM_INTERVAL_MS = 60_000;
export function googleFromEnv(env, hotwords) {
    const projectId = env.NEXBOT_GOOGLE_STT_PROJECT_ID?.trim() || env.GOOGLE_CLOUD_PROJECT?.trim();
    const location = env.NEXBOT_GOOGLE_STT_LOCATION?.trim() || "us";
    if (!projectId || !/^[a-z0-9][a-z0-9.:-]*$/i.test(projectId) || !/^[a-z][a-z0-9-]*$/.test(location))
        return;
    const apiEndpoint = location === "global" ? "speech.googleapis.com" : `${location}-speech.googleapis.com`;
    const recognizer = `projects/${projectId}/locations/${location}/recognizers/_`;
    const request = {
        recognizer,
        streamingConfig: {
            config: {
                explicitDecodingConfig: { encoding: "LINEAR16", sampleRateHertz: DICTATION_SAMPLE_RATE, audioChannelCount: 1 },
                model: env.NEXBOT_GOOGLE_STT_MODEL?.trim() || "chirp_3",
                languageCodes: [env.NEXBOT_GOOGLE_STT_LANGUAGE?.trim() || "cmn-Hans-CN"],
                features: { enableAutomaticPunctuation: true },
                ...(hotwords.length ? { adaptation: { phraseSets: [{ inlinePhraseSet: { phrases: hotwords.map(value => ({ value })) } }] } } : {}),
            },
            streamingFeatures: { interimResults: true },
        },
    };
    let connection;
    let warmTimer;
    let shutdown;
    async function connect() {
        const { default: speech } = await import("@google-cloud/speech");
        if (shutdown)
            throw new Error("Dictation provider closed");
        const client = new speech.v2.SpeechClient({ apiEndpoint, projectId });
        try {
            const stub = await client.initialize();
            return { client, channel: stub.getChannel() };
        }
        catch (error) {
            await client.close().catch(() => { });
            throw error;
        }
    }
    function getTransport() {
        return connection ??= connect().catch(error => { connection = undefined; throw error; });
    }
    function invalidateTransport(transport) {
        const current = connection;
        if (!current || shutdown)
            return;
        void current.then(candidate => {
            if (candidate !== transport || connection !== current || shutdown)
                return;
            connection = undefined;
            return candidate.client.close().catch(() => { });
        }).catch(() => {
            if (connection === current)
                connection = undefined;
        });
    }
    async function warmChannel() {
        if (shutdown)
            return;
        const transport = await getTransport();
        // grpc-js checks local state and wakes an idle channel. This sends no recognition request.
        if (!shutdown && transport.channel.getConnectivityState(true) === 4)
            invalidateTransport(transport);
    }
    return {
        warmup() {
            if (warmTimer || shutdown)
                return;
            void warmChannel().catch(() => { if (!shutdown)
                console.warn("Google Speech transport warmup will retry"); });
            warmTimer = setInterval(() => { void warmChannel().catch(() => { }); }, CHANNEL_WARM_INTERVAL_MS).unref();
        },
        open(events) {
            if (shutdown)
                throw new Error("Dictation provider closed");
            const session = new GoogleSession(events, invalidateTransport);
            void session.start(getTransport(), request);
            return session;
        },
        close() {
            if (shutdown)
                return shutdown;
            clearInterval(warmTimer);
            warmTimer = undefined;
            shutdown = connection?.then(({ client }) => client.close()).catch(() => { }) ?? Promise.resolve();
            connection = undefined;
            return shutdown;
        },
    };
}
class GoogleSession {
    events;
    transportFailed;
    transport;
    stream;
    cutoff;
    closed = false;
    finishing = false;
    queued = 0;
    committed = "";
    constructor(events, transportFailed) {
        this.events = events;
        this.transportFailed = transportFailed;
    }
    async start(connection, request) {
        try {
            const transport = await connection;
            this.transport = transport;
            const { client } = transport;
            if (this.closed)
                return;
            // The v2 bidi RPC takes a recognizer on the first message and audio on subsequent messages.
            const stream = client._streamingRecognize({
                otherArgs: { headers: { "x-goog-request-params": new URLSearchParams({ recognizer: request.recognizer }).toString() } },
            });
            this.stream = stream;
            let ended = false;
            let ok = false;
            const deliverFinal = () => {
                if (this.closed || !ended || !ok)
                    return;
                this.close();
                this.events.transcript(this.committed, true);
            };
            stream.on("error", () => this.fail(true));
            stream.on("data", (message) => this.update(message));
            stream.on("end", () => { ended = true; deliverFinal(); });
            stream.on("status", (status) => {
                if (status.code !== 0)
                    return this.fail(true);
                ok = true;
                deliverFinal();
            });
            stream.on("close", () => { if (!ended)
                this.fail(true); });
            // Half-close before Google's five-minute RPC limit so the final words have time to arrive.
            this.cutoff = setTimeout(() => this.finish(), DICTATION_MAX_MS - 5_000).unref();
            stream.write(request, (error) => {
                if (error)
                    return this.fail(true);
                if (!this.closed)
                    this.events.ready();
            });
        }
        catch {
            this.fail(true);
        }
    }
    update(message) {
        if (this.closed || !message.results?.length)
            return;
        let interim = "";
        let hasText = false;
        for (const result of message.results) {
            const text = result.alternatives?.[0]?.transcript;
            if (!text)
                continue;
            hasText = true;
            // The API supplies word spacing. Never trim a segment or add spaces between Chinese phrases.
            if (result.isFinal)
                this.committed += text;
            else
                interim += text;
        }
        if (hasText)
            this.events.transcript(this.committed + interim, false);
    }
    write(pcm) {
        if (this.closed || this.finishing)
            return;
        const stream = this.stream;
        if (!stream || this.queued + pcm.length > MAX_QUEUED_BYTES)
            return this.fail(true);
        for (let offset = 0; offset < pcm.length && !this.closed; offset += PACKET_BYTES) {
            const audio = pcm.subarray(offset, offset + PACKET_BYTES);
            this.queued += audio.length;
            stream.write({ audio }, (error) => {
                this.queued -= audio.length;
                if (error)
                    this.fail(true);
            });
        }
    }
    finish() {
        if (this.closed || this.finishing)
            return;
        this.finishing = true;
        clearTimeout(this.cutoff);
        try {
            this.stream?.end();
        }
        catch {
            this.fail(true);
        }
    }
    fail(transportFailure = false) {
        if (this.closed)
            return;
        if (transportFailure && this.transport)
            this.transportFailed(this.transport);
        this.close();
        this.events.failed();
    }
    close() {
        if (this.closed)
            return;
        this.closed = true;
        clearTimeout(this.cutoff);
        this.stream?.cancel();
    }
}
