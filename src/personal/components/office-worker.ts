import { parseOffice } from "./office-document";

self.onmessage = (event: MessageEvent<{ bytes: ArrayBuffer; extension: string }>) => {
  try {
    self.postMessage(parseOffice(new Uint8Array(event.data.bytes), event.data.extension));
  } catch {
    self.postMessage(null);
  }
};
