/** A composer may reuse its suspended audio context after a clean stop. Tracks and nodes belong to each hold. */
export class DictationAudioCache {
  private idle?: AudioContext;
  private timer?: ReturnType<typeof setTimeout>;

  take() {
    const audio = this.remove();
    if (audio?.state === "suspended") return audio;
    if (audio) void audio.close().catch(() => {});
  }

  store(audio: AudioContext) {
    this.clear();
    if (document.hidden || audio.state !== "running") { void audio.close().catch(() => {}); return; }
    this.idle = audio;
    this.timer = setTimeout(() => this.clear(), 30_000);
    void audio.suspend().catch(() => { if (this.idle === audio) this.clear(); });
  }

  clear() {
    const audio = this.remove();
    if (audio) void audio.close().catch(() => {});
  }

  private remove() {
    clearTimeout(this.timer);
    this.timer = undefined;
    const audio = this.idle;
    this.idle = undefined;
    return audio;
  }
}
