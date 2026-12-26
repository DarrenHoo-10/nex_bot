import Foundation

/// @ mentions typed in the group composer, matching `src/personal/group-mentions.ts`.
public enum GroupMentions {
    public struct Member: Equatable, Sendable {
        public let id: String
        public let name: String
        public init(id: String, name: String) {
            self.id = id
            self.name = name
        }
    }

    /// The members a message is for, in reading order. `picked` settles namesakes chosen from the menu.
    public static func mentioned(in text: String, members: [Member], picked: [String] = []) -> [String] {
        var ids: [String] = []
        var left = picked
        var index = text.startIndex
        while let at = text[index...].firstIndex(of: "@") {
            index = text.index(after: at)
            guard opens(text, at) else { continue }
            let found = names(in: text[index...], members)
            guard !found.isEmpty else { continue }
            var id: String?
            if let choice = left.firstIndex(where: { candidate in found.contains { $0.id == candidate } }) {
                id = left.remove(at: choice)
            } else if found.count == 1 {
                id = found[0].id
            }
            if let id, !ids.contains(id) { ids.append(id) }
        }
        return ids
    }

    /// Native text views report UTF-16 offsets. The range includes @ and ends at the caret.
    public struct Query: Equatable, Sendable {
        public let text: String
        public let range: NSRange
    }

    public static func query(in text: String, members: [Member]) -> String? {
        query(in: text, caret: text.utf16.count, members: members)?.text
    }

    public static func query(in text: String, caret: Int, members: [Member]) -> Query? {
        guard let end = Range(NSRange(location: caret, length: 0), in: text)?.lowerBound,
              let at = text[..<end].lastIndex(of: "@"), opens(text, at) else { return nil }
        let query = String(text[text.index(after: at)..<end])
        guard !query.contains(where: \.isNewline), query.count <= 40 else { return nil }
        if !query.isEmpty {
            let lower = query.lowercased()
            let longer = members.contains { $0.name.lowercased().hasPrefix(lower) && $0.name.count > query.count }
            if !longer, members.contains(where: { !$0.name.isEmpty && lower.hasPrefix($0.name.lowercased()) }) { return nil }
            guard members.contains(where: { $0.name.lowercased().contains(lower) }) else { return nil }
        }
        return Query(text: query, range: NSRange(at..<end, in: text))
    }

    /// Replace a query or insert at an empty range. A nil name opens the menu.
    public static func insert(_ name: String?, in text: String, range: NSRange) -> (text: String, caret: Int)? {
        guard let span = Range(range, in: text) else { return nil }
        let after = text[span.upperBound...]
        var inserted = opens(text, span.lowerBound) ? "@" : " @"
        if let name {
            inserted += name
            if after.first.map({ $0.isLetter || $0.isNumber || $0 == "_" }) ?? true { inserted += " " }
        }
        return (String(text[..<span.lowerBound]) + inserted + String(after), range.location + inserted.utf16.count)
    }

    public static func complete(_ text: String, with name: String) -> String {
        guard let at = text.lastIndex(of: "@") else { return text }
        return insert(name, in: text, range: NSRange(at..., in: text))?.text ?? text
    }

    public static func append(_ name: String, to text: String) -> String {
        insert(name, in: text, range: NSRange(location: text.utf16.count, length: 0))?.text ?? text
    }

    private static func latin(_ character: Character) -> Bool {
        character.isASCII && (character.isLetter || character.isNumber || character == "_")
    }

    /// `a@b.com` is an address, `请@研究伙伴` is a mention.
    private static func opens(_ text: String, _ at: String.Index) -> Bool {
        guard at > text.startIndex else { return true }
        let before = text[text.index(before: at)]
        return !latin(before) && !".+-".contains(before)
    }

    private static func names(in rest: Substring, _ members: [Member]) -> [Member] {
        let lower = rest.lowercased()
        var length = 0
        var found: [Member] = []
        for member in members {
            let name = member.name.trimmingCharacters(in: .whitespaces).lowercased()
            guard let end = name.last, name.count >= length, lower.hasPrefix(name) else { continue }
            if latin(end), let next = lower.dropFirst(name.count).first, latin(next) { continue }
            if name.count > length { length = name.count; found = [] }
            found.append(member)
        }
        return found
    }
}
