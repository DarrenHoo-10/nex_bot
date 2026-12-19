import Foundation
import cmark_gfm

/// Byte-exact `String` dictionary key so canonically equivalent UTF-8 sequences
/// (such as precomposed `é` vs `e` + U+0301) never collide in source caches.
struct UTF8StringKey: Hashable, Sendable {
    let raw: String

    init(_ raw: String) {
        self.raw = raw
    }

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.raw.utf8.count == rhs.raw.utf8.count && lhs.raw.utf8.elementsEqual(rhs.raw.utf8)
    }

    func hash(into hasher: inout Hasher) {
        hasher.combine(raw.utf8.count)
        let hashed = raw.utf8.withContiguousStorageIfAvailable { buffer -> Bool in
            hasher.combine(bytes: UnsafeRawBufferPointer(buffer))
            return true
        }
        if hashed == nil {
            Array(raw.utf8).withUnsafeBytes { hasher.combine(bytes: $0) }
        }
    }
}

public enum HTMLPreviewPart: Equatable, Sendable {
    case markdown(String)
    case preview(source: String, complete: Bool)
}

/// Explicit top-level fences only, matching shared/html-preview.ts. Model text
/// is never interpolated into the trusted shell or evaluated in its context.
public enum HTMLPreview {
    public static let sourceLimit = 500_000
    public static var shell: String {
        guard let url = Bundle.module.url(forResource: "html-preview", withExtension: "html"),
              let text = try? String(contentsOf: url, encoding: .utf8) else { return "" }
        return text
    }

    private final class PartsCache: @unchecked Sendable {
        struct Entry {
            let parts: [HTMLPreviewPart]
            let bytes: Int
            var tick: UInt64
        }

        let lock = NSLock()
        var entries: [UTF8StringKey: Entry] = [:]
        var clock: UInt64 = 0
        var totalBytes = 0
        let limit = 64
        let maxEntryBytes = 200_000
        let maxTotalBytes = 2_000_000

        func get(_ source: String) -> [HTMLPreviewPart]? {
            let key = UTF8StringKey(source)
            lock.lock(); defer { lock.unlock() }
            guard let entry = entries[key] else { return nil }
            clock &+= 1
            entries[key]?.tick = clock
            return entry.parts
        }

        func set(_ source: String, parts: [HTMLPreviewPart]) {
            let bytes = source.utf8.count
            guard bytes <= maxEntryBytes else { return }
            let key = UTF8StringKey(source)
            lock.lock(); defer { lock.unlock() }
            clock &+= 1
            if let existing = entries[key] {
                totalBytes -= existing.bytes
            }
            entries[key] = Entry(parts: parts, bytes: bytes, tick: clock)
            totalBytes += bytes
            while entries.count > limit || (totalBytes > maxTotalBytes && entries.count > 1) {
                guard let victim = entries.min(by: { $0.value.tick < $1.value.tick })?.key,
                      let removed = entries.removeValue(forKey: victim) else { break }
                totalBytes -= removed.bytes
            }
        }
    }
    private static let cache = PartsCache()

    private static func mayContainPreviewFence(_ source: String) -> Bool {
        source.contains("html-preview") && (source.contains("```") || source.contains("~~~"))
    }

    /// Bounded cached variant for settled messages. Plain messages skip locking entirely.
    public static func cachedParts(_ source: String) -> [HTMLPreviewPart] {
        guard mayContainPreviewFence(source) else { return [.markdown(source)] }
        if let hit = cache.get(source) { return hit }
        let parsed = parts(source)
        cache.set(source, parts: parsed)
        return parsed
    }

    public static func parts(_ source: String) -> [HTMLPreviewPart] {
        guard mayContainPreviewFence(source) else { return [.markdown(source)] }
        let normalized = source.utf8.contains(13)
            ? source.replacingOccurrences(of: "\r\n", with: "\n").replacingOccurrences(of: "\r", with: "\n")
            : source
        let lines = normalized.components(separatedBy: "\n")
        guard let document = normalized.withCString({ cmark_parse_document($0, normalized.utf8.count, CMARK_OPT_DEFAULT) }) else { return [.markdown(source)] }
        defer { cmark_node_free(document) }
        var parts: [HTMLPreviewPart] = [], cursor = 0, node = cmark_node_first_child(document)
        while let current = node {
            defer { node = cmark_node_next(current) }
            guard cmark_node_get_type(current) == CMARK_NODE_CODE_BLOCK,
                  let info = cmark_node_get_fence_info(current),
                  String(cString: info).trimmingCharacters(in: .whitespaces) == "html-preview" else { continue }
            let start = Int(cmark_node_get_start_line(current)) - 1
            let end = min(lines.count, Int(cmark_node_get_end_line(current)))
            guard start >= cursor, start < end else { continue }
            let opening = lines[start].trimmingCharacters(in: .whitespaces)
            guard let marker = opening.first, marker == "`" || marker == "~" else { continue }
            let count = opening.prefix(while: { $0 == marker }).count
            guard count >= 3, opening.dropFirst(count).trimmingCharacters(in: .whitespaces) == "html-preview" else { continue }
            if start > cursor { parts.append(.markdown(lines[cursor..<start].joined(separator: "\n") + "\n")) }
            let last = lines[end - 1], stripped = last.drop(while: { $0 == " " })
            let closingCount = stripped.prefix(while: { $0 == marker }).count
            let complete = end - start > 1 && last.count - stripped.count <= 3 && closingCount >= count && stripped.dropFirst(closingCount).trimmingCharacters(in: .whitespaces).isEmpty
            let html = cmark_node_get_literal(current).map { String(cString: $0) } ?? ""
            // cmark retains a trailing newline; mdast omits it.
            parts.append(.preview(source: html.hasSuffix("\n") ? String(html.dropLast()) : html, complete: complete))
            cursor = end
        }
        if cursor < lines.count || parts.isEmpty { parts.append(.markdown(lines[cursor...].joined(separator: "\n"))) }
        return parts
    }
}
