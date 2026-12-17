// Served only by `pnpm dev:remote`, which loads it before the app's modules.
// Cloudflare quick tunnels buffer Server-Sent Events, so same-origin /api/ event streams
// are carried over a WebSocket that the preview gate relays from Core. The app keeps
// using the EventSource API unchanged, as with the Android bridge.
(() => {
  const Native = window.EventSource;
  class BridgedEventSource extends EventTarget {
    static CONNECTING = 0;
    static OPEN = 1;
    static CLOSED = 2;
    onopen = null;
    onmessage = null;
    onerror = null;
    readyState = 0;
    #lastId = "";
    #retry = 3000;
    #socket;
    #timer;

    constructor(url, init) {
      const target = new URL(url, location.href);
      if (target.origin !== location.origin || !target.pathname.startsWith("/api/")) return new Native(url, init);
      super();
      this.url = target.href;
      this.withCredentials = Boolean(init?.withCredentials);
      this.#connect();
    }

    #connect() {
      const target = new URL(this.url);
      const query = new URLSearchParams({ path: target.pathname + target.search });
      if (this.#lastId) query.set("lastEventId", this.#lastId);
      const socket = new WebSocket(`${location.protocol === "https:" ? "wss:" : "ws:"}//${location.host}/__preview/events?${query}`);
      this.#socket = socket;
      let pending = "", data = [], type = "", id = this.#lastId;
      // Field handling follows the HTML event-stream interpretation rules.
      const line = (text) => {
        if (text === "") {
          this.#lastId = id;
          if (data.length) this.#emit(new MessageEvent(type || "message", { data: data.join("\n"), lastEventId: id, origin: location.origin }));
          data = [];
          type = "";
          return;
        }
        if (text.startsWith(":")) return;
        const colon = text.indexOf(":");
        const field = colon < 0 ? text : text.slice(0, colon);
        let value = colon < 0 ? "" : text.slice(colon + 1);
        if (value.startsWith(" ")) value = value.slice(1);
        if (field === "event") type = value;
        else if (field === "data") data.push(value);
        else if (field === "id" && !value.includes("\0")) id = value;
        else if (field === "retry" && /^\d+$/.test(value)) this.#retry = Number(value);
      };
      socket.onmessage = (message) => {
        const frame = JSON.parse(message.data);
        if (frame.type === "open") {
          this.readyState = 1;
          this.#emit(new Event("open"));
        } else if (frame.type === "fail") {
          this.readyState = 2;
          this.#emit(new Event("error"));
        } else {
          const lines = (pending + frame.chunk).split(/\r\n|\r|\n/);
          pending = lines.pop();
          lines.forEach(line);
        }
      };
      socket.onclose = () => {
        if (this.#socket !== socket || this.readyState === 2) return;
        this.readyState = 0;
        this.#emit(new Event("error"));
        if (this.readyState === 0) this.#timer = setTimeout(() => this.#connect(), this.#retry);
      };
    }

    #emit(event) {
      if (event.type === "open") this.onopen?.(event);
      else if (event.type === "error") this.onerror?.(event);
      else if (event.type === "message") this.onmessage?.(event);
      this.dispatchEvent(event);
    }

    close() {
      this.readyState = 2;
      clearTimeout(this.#timer);
      this.#socket?.close();
    }
  }
  window.EventSource = BridgedEventSource;
})();
