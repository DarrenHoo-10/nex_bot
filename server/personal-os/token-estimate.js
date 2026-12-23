// Conservative offline estimate; provider receipts remain the usage authority.
// Kept independent of Core modules so strip-only worker processes can import it.
// Providers bill an image by its pixels, not its base64 length: a 1 MB photo is
// ~1.4M characters but at most ~1600 tokens (Anthropic) or ~1100 (OpenAI high).
export const IMAGE_TOKENS = 2000;
export function isImagePart(value) {
    const type = value && typeof value === 'object' ? value.type : undefined;
    return type === 'image' || type === 'image_url' || type === 'input_image';
}
// Pi and Anthropic use different names for the same opaque replay data. Keep the
// actual reasoning text, and never change the stored entry or the outgoing block.
export function withoutThinkingSignature(value) {
    if (!value || typeof value !== 'object')
        return value;
    const part = value;
    if (part.type === 'thinking' && typeof part.thinking === 'string') {
        const { thinkingSignature: _pi, signature: _wire, ...content } = part;
        return content;
    }
    if (part.type === 'redacted_thinking' && typeof part.data === 'string') {
        const { data: _redacted, ...content } = part;
        return content;
    }
    return value;
}
export function tokens(value) {
    let images = 0;
    const s = typeof value === 'string' ? value : JSON.stringify(value, (_key, item) => {
        if (!isImagePart(item))
            return withoutThinkingSignature(item);
        images++;
        return null;
    }) ?? '';
    // Deliberately exclude the complete ASCII range, including control characters.
    // eslint-disable-next-line no-control-regex
    const wide = (s.match(/[^\x00-\x7f]/g) ?? []).length;
    return Math.ceil((s.length - wide) / 3 + wide * 1.5) + images * IMAGE_TOKENS;
}
/** The longest head of `value` that fits `limit` tokens (no marker added). */
export function clipTokens(value, limit) {
    if (tokens(value) <= limit)
        return value;
    let low = 0, high = value.length;
    while (low < high) {
        const middle = (low + high + 1) >> 1;
        if (tokens(value.slice(0, middle)) <= limit)
            low = middle;
        else
            high = middle - 1;
    }
    return value.slice(0, low);
}
