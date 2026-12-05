/* Runs on the audio thread. Carry the fractional sample position across render blocks. */
class DictationCapture extends AudioWorkletProcessor {
  constructor(options) {
    super();
    this.rate = options.processorOptions.targetRate;
    // Deliver actual input to the meter after 20 ms, then batch the stream in 100 ms packets.
    this.samples = new Int16Array(this.rate / 50);
    this.used = 0;
    this.phase = 0;
    this.sum = 0;
    this.count = 0;
    this.ended = false;
    this.port.onmessage = () => {
      this.ended = true;
      if (this.used) this.port.postMessage(this.samples.slice(0, this.used).buffer);
      this.port.postMessage("flushed");
    };
  }
  process(inputs) {
    if (this.ended) return false;
    const mono = inputs[0]?.[0];
    if (!mono) return true;
    for (const sample of mono) {
      this.sum += sample;
      this.count++;
      this.phase += this.rate;
      if (this.phase < sampleRate) continue;
      const value = Math.max(-1, Math.min(1, this.sum / this.count));
      while (this.phase >= sampleRate) {
        this.phase -= sampleRate;
        this.samples[this.used++] = Math.round(value * (value < 0 ? 32768 : 32767));
        if (this.used === this.samples.length) {
          this.port.postMessage(this.samples.buffer, [this.samples.buffer]);
          this.samples = new Int16Array(this.rate / 10);
          this.used = 0;
        }
      }
      this.sum = 0;
      this.count = 0;
    }
    return true;
  }
}
registerProcessor("nexbot-dictation", DictationCapture);
