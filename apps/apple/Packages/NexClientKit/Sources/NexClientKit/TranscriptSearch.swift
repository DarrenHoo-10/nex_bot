import Foundation

/// One searchable message or block inside a session transcript.
public struct TranscriptSearchEntry: Sendable, Hashable, Identifiable {
    public var id: String
    /// The SwiftUI `ScrollViewReader` id to scroll to (defaults to `id`).
    public var scrollID: String
    /// Enclosing collapsed `MoreContent` progress row id, if any.
    public var progressID: String?
    /// Enclosing collapsed `AgentActivity` id, if any.
    public var activityID: String?
    public var text: String
    public var altText: String?

    public init(
        id: String,
        scrollID: String? = nil,
        progressID: String? = nil,
        activityID: String? = nil,
        text: String,
        altText: String? = nil
    ) {
        self.id = id
        self.scrollID = scrollID ?? id
        self.progressID = progressID
        self.activityID = activityID
        self.text = text
        self.altText = altText
    }
}

/// Character-offset match span `[start, end)` within a string's `Character` array.
public struct TranscriptTermHit: Sendable, Hashable {
    public var start: Int
    public var end: Int
    /// 0 = exact substring, 1 = separator-insensitive substring, 2 = tight fuzzy subsequence.
    public var tier: Int

    public init(start: Int, end: Int, tier: Int) {
        self.start = start
        self.end = end
        self.tier = tier
    }
}

public struct TranscriptSearchSnippet: Sendable, Hashable {
    public var text: String
    public var highlightStart: Int
    public var highlightEnd: Int

    public init(text: String, highlightStart: Int, highlightEnd: Int) {
        self.text = text
        self.highlightStart = highlightStart
        self.highlightEnd = highlightEnd
    }
}

public struct TranscriptSearchMatch: Sendable, Hashable, Identifiable {
    public var id: String
    public var scrollID: String
    public var progressID: String?
    public var activityID: String?
    public var start: Int
    public var end: Int
    public var snippet: TranscriptSearchSnippet
    public var tier: Int
    public var fromAlt: Bool

    public init(
        id: String,
        scrollID: String,
        progressID: String? = nil,
        activityID: String? = nil,
        start: Int,
        end: Int,
        snippet: TranscriptSearchSnippet,
        tier: Int,
        fromAlt: Bool = false
    ) {
        self.id = id
        self.scrollID = scrollID
        self.progressID = progressID
        self.activityID = activityID
        self.start = start
        self.end = end
        self.snippet = snippet
        self.tier = tier
        self.fromAlt = fromAlt
    }
}

/// Pure in-session fuzzy search engine (mirrors Web `src/personal/transcript-search.ts`).
public enum TranscriptSearch {
    private static let maxFuzzyGap = 6
    public static let defaultSnippetMax = 88
    private static let defaultSnippetLead = 26

    /// Whitespace-separated unique lower-cased search terms.
    public static func splitTerms(_ query: String) -> [String] {
        var terms: [String] = []
        var seen: Set<String> = []
        for piece in query.trimmingCharacters(in: .whitespacesAndNewlines).lowercased().split(whereSeparator: \.isWhitespace) {
            let term = String(piece)
            if !term.isEmpty, seen.insert(term).inserted {
                terms.append(term)
            }
        }
        return terms
    }

    private static func isSeparator(_ ch: Character) -> Bool {
        if ch.isWhitespace { return true }
        switch ch {
        case "_", "-", ".", "/", ":", "\\":
            return true
        default:
            return false
        }
    }

    private static func normalize(_ chars: [Character]) -> (chars: [Character], map: [Int]) {
        var norm: [Character] = []
        var map: [Int] = []
        norm.reserveCapacity(chars.count)
        map.reserveCapacity(chars.count)
        for (idx, ch) in chars.enumerated() {
            if isSeparator(ch) { continue }
            for lc in String(ch).lowercased() {
                norm.append(lc)
                map.append(idx)
            }
        }
        return (norm, map)
    }

    private static func lowercasedWithMap(_ chars: [Character]) -> (chars: [Character], map: [Int]) {
        var out: [Character] = []
        var map: [Int] = []
        out.reserveCapacity(chars.count)
        map.reserveCapacity(chars.count)
        for (idx, ch) in chars.enumerated() {
            for lc in String(ch).lowercased() {
                out.append(lc)
                map.append(idx)
            }
        }
        return (out, map)
    }

    private static func indexOfSubarray(_ haystack: [Character], _ needle: [Character], from start: Int = 0) -> Int? {
        guard !needle.isEmpty, start >= 0, haystack.count - start >= needle.count else { return nil }
        let limit = haystack.count - needle.count
        let first = needle[0]
        var i = start
        while i <= limit {
            if haystack[i] == first {
                var matched = true
                var j = 1
                while j < needle.count {
                    if haystack[i + j] != needle[j] {
                        matched = false
                        break
                    }
                    j += 1
                }
                if matched { return i }
            }
            i += 1
        }
        return nil
    }

    private static func containsParagraphBreak(_ chars: [Character], from: Int, to: Int) -> Bool {
        guard to - from >= 2 else { return false }
        var afterNewline = false
        for char in chars[from..<to] {
            if char.isNewline {
                if afterNewline { return true }
                afterNewline = true
            } else if !char.isWhitespace {
                afterNewline = false
            }
        }
        return false
    }

    private static func isWordBoundary(_ chars: [Character], at index: Int) -> Bool {
        guard index > 0, index < chars.count else { return true }
        let prev = chars[index - 1]
        let cur = chars[index]
        if isSeparator(prev) { return true }
        if prev.isLowercase && cur.isUppercase { return true }
        return false
    }

    /// 3-tier fuzzy match for a single term:
    /// - Tier 0: case-insensitive exact substring
    /// - Tier 1: separator-insensitive substring (`claudecode` -> `Claude Code`, `quotacache` -> `quota_cache`)
    /// - Tier 2: tight bounded fuzzy subsequence (`配额刷新` -> `配额数据手动刷新`, `strob` -> `StreamObserver`)
    public static func matchTerm(_ text: String, _ rawTerm: String) -> TranscriptTermHit? {
        let term = rawTerm.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !term.isEmpty, !text.isEmpty else { return nil }

        let origChars = Array(text)
        let termChars = Array(term)
        let lowered = lowercasedWithMap(origChars)

        if let exact = indexOfSubarray(lowered.chars, termChars) {
            let start = lowered.map[exact]
            let end = lowered.map[exact + termChars.count - 1] + 1
            return TranscriptTermHit(start: start, end: end, tier: 0)
        }

        let normTerm = normalize(termChars).chars
        guard normTerm.count >= 2 else { return nil }

        let norm = normalize(origChars)
        var candidate = 0
        while let normIdx = indexOfSubarray(norm.chars, normTerm, from: candidate) {
            let start = norm.map[normIdx]
            let end = norm.map[normIdx + normTerm.count - 1] + 1
            if !containsParagraphBreak(origChars, from: start, to: end) {
                return TranscriptTermHit(start: start, end: end, tier: 1)
            }
            candidate = normIdx + 1
        }

        let firstChar = normTerm[0]
        let maxSpan = max(normTerm.count * 4, normTerm.count + 12)
        var best: (start: Int, end: Int, score: Int)?

        var startPos = 0
        while startPos < norm.chars.count {
            guard norm.chars[startPos] == firstChar else {
                startPos += 1
                continue
            }
            let origStart = norm.map[startPos]
            var prevOrig = origStart
            var cursor = startPos + 1
            var ok = true

            for ti in 1..<normTerm.count {
                let target = normTerm[ti]
                var found: Int?
                while cursor < norm.chars.count {
                    let orig = norm.map[cursor]
                    let gap = orig - prevOrig - 1
                    if gap > maxFuzzyGap || orig - origStart + 1 > maxSpan { break }
                    if norm.chars[cursor] == target && !containsParagraphBreak(origChars, from: prevOrig, to: orig) {
                        found = cursor
                        break
                    }
                    cursor += 1
                }
                guard let hit = found else {
                    ok = false
                    break
                }
                prevOrig = norm.map[hit]
                cursor = hit + 1
            }

            if ok {
                let origEnd = prevOrig + 1
                let span = origEnd - origStart
                let score = span + (isWordBoundary(origChars, at: origStart) ? 0 : 2)
                if best == nil || score < best!.score {
                    best = (origStart, origEnd, score)
                    if span == normTerm.count { break }
                }
            }
            startPos += 1
        }

        return best.map { TranscriptTermHit(start: $0.start, end: $0.end, tier: 2) }
    }

    /// Builds a compact single-line preview snippet centered around `[start, end)` with highlight offsets inside the snippet.
    public static func buildSnippet(_ text: String, start: Int, end: Int, maxLength: Int = defaultSnippetMax) -> TranscriptSearchSnippet {
        let orig = Array(text)
        var flat: [Character] = []
        var origToFlat = Array(repeating: 0, count: orig.count + 1)
        var prevSpace = true
        for (i, ch) in orig.enumerated() {
            origToFlat[i] = flat.count
            if ch.isWhitespace {
                if !prevSpace {
                    flat.append(" ")
                    prevSpace = true
                }
            } else {
                flat.append(ch)
                prevSpace = false
            }
        }
        while flat.last == " " { flat.removeLast() }
        origToFlat[orig.count] = flat.count

        let clampedStart = max(0, min(start, orig.count))
        let clampedEnd = max(clampedStart, min(end, orig.count))
        let flatStart = min(flat.count, origToFlat[clampedStart])
        let flatEnd = max(flatStart, min(flat.count, origToFlat[clampedEnd]))

        if flat.count <= maxLength {
            return TranscriptSearchSnippet(
                text: String(flat),
                highlightStart: flatStart,
                highlightEnd: flatEnd
            )
        }

        let spanLen = max(1, flatEnd - flatStart)
        let lead = min(defaultSnippetLead, max(8, (maxLength - spanLen) / 2))
        var from = max(0, min(flatStart - lead, flat.count - maxLength))
        let to = min(flat.count, from + maxLength)
        let head = from > 0
        let tail = to < flat.count
        if head { from += 1 }
        let bodyEnd = tail ? max(from, to - 1) : to
        let body = String(flat[from..<bodyEnd])
        let result = "\(head ? "…" : "")\(body)\(tail ? "…" : "")"
        let prefixLen = head ? 1 : 0
        let relStart = max(prefixLen, min(result.count, flatStart - from + prefixLen))
        let relEnd = max(relStart, min(result.count, flatEnd - from + prefixLen))
        return TranscriptSearchSnippet(text: result, highlightStart: relStart, highlightEnd: relEnd)
    }

    private static func matchEntryText(_ text: String, terms: [String]) -> TranscriptTermHit? {
        guard !text.isEmpty, !terms.isEmpty else { return nil }
        var primary: TranscriptTermHit?
        var worstTier = 0
        for (index, term) in terms.enumerated() {
            guard let hit = matchTerm(text, term) else { return nil }
            if hit.tier > worstTier { worstTier = hit.tier }
            if index == 0 { primary = hit }
        }
        guard let first = primary else { return nil }
        return TranscriptTermHit(start: first.start, end: first.end, tier: worstTier)
    }

    /// Searches entries in chronological order (oldest -> newest).
    public static func search(_ entries: [TranscriptSearchEntry], query: String) -> [TranscriptSearchMatch] {
        let terms = splitTerms(query)
        guard !terms.isEmpty else { return [] }

        var matches: [TranscriptSearchMatch] = []
        for entry in entries {
            let primaryHit = matchEntryText(entry.text, terms: terms)
            let altHit = entry.altText.flatMap { matchEntryText($0, terms: terms) }

            if let primaryHit, altHit == nil || primaryHit.tier <= altHit!.tier {
                matches.append(TranscriptSearchMatch(
                    id: entry.id,
                    scrollID: entry.scrollID,
                    progressID: entry.progressID,
                    activityID: entry.activityID,
                    start: primaryHit.start,
                    end: primaryHit.end,
                    snippet: buildSnippet(entry.text, start: primaryHit.start, end: primaryHit.end),
                    tier: primaryHit.tier,
                    fromAlt: false
                ))
                continue
            }

            if let altHit, let altText = entry.altText {
                matches.append(TranscriptSearchMatch(
                    id: entry.id,
                    scrollID: entry.scrollID,
                    progressID: entry.progressID,
                    activityID: entry.activityID,
                    start: altHit.start,
                    end: altHit.end,
                    snippet: buildSnippet(altText, start: altHit.start, end: altHit.end),
                    tier: altHit.tier,
                    fromAlt: true
                ))
                continue
            }

            if terms.count > 1, let altText = entry.altText {
                let combined = entry.text + "\n" + altText
                if let hit = matchEntryText(combined, terms: terms) {
                    let textCount = entry.text.count
                    let inAlt = hit.start > textCount
                    let source = inAlt ? altText : entry.text
                    let offset = inAlt ? textCount + 1 : 0
                    let start = max(0, hit.start - offset)
                    let end = min(source.count, max(start + 1, hit.end - offset))
                    matches.append(TranscriptSearchMatch(
                        id: entry.id,
                        scrollID: entry.scrollID,
                        progressID: entry.progressID,
                        activityID: entry.activityID,
                        start: start,
                        end: end,
                        snippet: buildSnippet(source, start: start, end: end),
                        tier: hit.tier,
                        fromAlt: inAlt
                    ))
                }
            }
        }
        return matches
    }

    public static func formatCount(query: String, index: Int, total: Int) -> String {
        guard !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return "" }
        guard total > 0 else { return "无结果" }
        let safeIndex = max(0, min(index, total - 1))
        return "\(safeIndex + 1)/\(total)"
    }
}
