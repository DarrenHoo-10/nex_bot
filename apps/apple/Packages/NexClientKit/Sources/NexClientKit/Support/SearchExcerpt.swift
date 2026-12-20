import Foundation

// Conversation search snippet cleanup and match splitting (docs/plans/2026-12-16-tone-ui-redesign.md §11.6),
// ported from `src/personal/components/ConversationSearch.tsx`.

public struct SearchExcerptSegment: Sendable, Equatable {
    public let text: String
    public let isHit: Bool

    public init(text: String, isHit: Bool) {
        self.text = text
        self.isHit = isHit
    }
}

public enum SearchExcerpt {
    private static let markdownQueryChars = CharacterSet(charactersIn: "*_`~#>")
    private static let inlineMarkersRegex = try! NSRegularExpression(pattern: #"\*\*|__|~~|`"#)
    private static let linePrefixRegex = try! NSRegularExpression(
        pattern: #"^[ \t]{0,3}(?:#{1,6}|>)[ \t]+"#,
        options: .anchorsMatchLines
    )

    /// Message text is Markdown; the snippet shows it as reading text. Emphasis and heading markers go
    /// unless the query itself contains them, so a search for `**` still finds and marks its hit.
    public static func plain(_ snippet: String, query: String) -> String {
        if query.rangeOfCharacter(from: markdownQueryChars) != nil {
            return snippet
        }
        let noInline = inlineMarkersRegex.stringByReplacingMatches(
            in: snippet,
            range: NSRange(snippet.startIndex..., in: snippet),
            withTemplate: ""
        )
        return linePrefixRegex.stringByReplacingMatches(
            in: noInline,
            range: NSRange(noInline.startIndex..., in: noInline),
            withTemplate: ""
        )
    }

    /// The cleaned snippet split into plain and case-insensitive hit segments.
    public static func segments(snippet: String, query: String) -> [SearchExcerptSegment] {
        let cleaned = plain(snippet, query: query)
        guard !cleaned.isEmpty else { return [] }
        guard !query.isEmpty else { return [SearchExcerptSegment(text: cleaned, isHit: false)] }

        var parts: [SearchExcerptSegment] = []
        var cursor = cleaned.startIndex
        while cursor < cleaned.endIndex,
              let range = cleaned.range(of: query, options: .caseInsensitive, range: cursor..<cleaned.endIndex),
              !range.isEmpty {
            if range.lowerBound > cursor {
                parts.append(SearchExcerptSegment(text: String(cleaned[cursor..<range.lowerBound]), isHit: false))
            }
            parts.append(SearchExcerptSegment(text: String(cleaned[range]), isHit: true))
            cursor = range.upperBound
        }
        if cursor < cleaned.endIndex {
            parts.append(SearchExcerptSegment(text: String(cleaned[cursor...]), isHit: false))
        }
        return parts
    }
}
