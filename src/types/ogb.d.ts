// Older desktop shells can provide a fallback when the web clipboard is unavailable.
interface Window {
  ogb?: { copyText?(text: string): Promise<boolean> };
}
