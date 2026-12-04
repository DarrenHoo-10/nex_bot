/** One recognition session per recording. Events start after open() returns.
 * Audio is mono 16 kHz PCM16LE. Results are whole-session snapshots; only the last is final.
 * close() must also abort a pending connection. No provider data crosses this interface. */
export interface DictationProvider {
  /** Prepare a service-owned transport in the background, independently of individual recordings. */
  warmup?(): void;
  open(events: RecognitionEvents): RecognitionSession;
  /** Release any shared transport after this provider's recordings have ended. */
  close?(): Promise<void>;
}
export interface RecognitionEvents {
  ready(): void;
  transcript(text: string, final: boolean): void;
  failed(): void;
}
export interface RecognitionSession {
  write(pcm: Buffer): void;
  finish(): void;
  close(): void;
}
