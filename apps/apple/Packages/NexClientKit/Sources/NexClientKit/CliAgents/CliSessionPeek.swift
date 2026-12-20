import Foundation

/// Summary of the latest user prompt and assistant reply for read-only session peek.
public struct CliPeekMessages: Sendable, Equatable {
    public let lastUser: String?
    public let lastReply: String?

    public init(lastUser: String?, lastReply: String?) {
        self.lastUser = lastUser
        self.lastReply = lastReply
    }

    public var isEmpty: Bool {
        (lastUser?.isEmpty ?? true) && (lastReply?.isEmpty ?? true)
    }
}

/// Pure extractor for the latest user message (single-line) and assistant reply shown in session peek.
public enum CliSessionPeekExtract {
    /// Extracts the last user message (collapsed to one line) and the last visible assistant reply.
    public static func messages(
        from items: [CliItem],
        active: Bool,
        echoUserText: String? = nil
    ) -> CliPeekMessages {
        let turns = CliTranscript.conversation(items, active: active)
        var lastUser: String?
        var lastReply: String?

        for turn in turns.reversed() {
            if lastReply == nil {
                if let conclusion = turn.conclusion {
                    let clean = conclusion.text.trimmingCharacters(in: .whitespacesAndNewlines)
                    if !clean.isEmpty { lastReply = clean }
                }
                if lastReply == nil, let preview = turn.preview?.trimmingCharacters(in: .whitespacesAndNewlines), !preview.isEmpty {
                    lastReply = preview
                }
            }
            if lastUser == nil {
                for item in turn.items.reversed() where item.kind == .user {
                    let summary = singleLineUser(item.text, hasImages: !item.images.isEmpty)
                    if !summary.isEmpty {
                        lastUser = summary
                        break
                    }
                }
            }
            if lastUser != nil && lastReply != nil { break }
        }

        if lastUser == nil, let echoUserText {
            let summary = singleLineUser(echoUserText, hasImages: false)
            if !summary.isEmpty { lastUser = summary }
        }

        return CliPeekMessages(lastUser: lastUser, lastReply: lastReply)
    }

    private static func singleLineUser(_ raw: String, hasImages: Bool) -> String {
        let summarized = CliTranscript.summarizeUserMessage(raw)
        let singleLine = summarized
            .split(whereSeparator: \.isWhitespace)
            .joined(separator: " ")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if !singleLine.isEmpty { return singleLine }
        return hasImages ? "[图片]" : ""
    }
}
