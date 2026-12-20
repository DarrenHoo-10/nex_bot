import Foundation

/// What a turn was about, in a line a person reads (same rules as `shared/cli-turn-text.ts`). Wrappers that
/// clients, harnesses and NexAgent teams put around a message are not the user's words; a team message becomes
/// one line such as "跟进 · …" or "codex-1 汇报 · …".
public enum CliTurnText {
    /// Lines that only say a turn was prompted. A bar prefers anything else.
    public static let routine: Set<String> = ["查看团队消息", "提醒汇报", "继续目标"]

    private static func regex(_ pattern: String, _ options: NSRegularExpression.Options = []) -> NSRegularExpression? {
        try? NSRegularExpression(pattern: pattern, options: options)
    }
    private static let teamLinePattern = regex(#"^(?:接到任务|跟进|答复|提醒|查看团队消息|提醒汇报|\S+ (?:汇报|提问|求助))(?: · |$)"#)
    private static let envelopePattern = regex(#"^\s*<!--\s*nexagent-team:([\s\S]*?)(?:-->\s*([\s\S]*))?$"#)
    private static let teamHeadPattern = regex(#"^\s*\[NexAgent team\]\s+From\s+([^\s·]+)\s+·\s+([^\s·]+)\s+·\s+([^\n]*)\n*([\s\S]*)$"#)
    private static let pointers: [(NSRegularExpression?, String)] = [
        (regex(#"^\s*\[NexAgent\]\s+The lead assigned you a task\b"#), "接到任务"),
        (regex(#"^\s*\[NexAgent\]\s+You have \d+ new team messages?\b"#), "查看团队消息"),
        (regex(#"^\s*\[NexAgent\]\s+Your turn ended without a report\b"#), "提醒汇报"),
    ]
    private static let codexRequest = regex(#"^#{1,3}\s*My request for Codex:[^\S\n]*\n?"#, [.anchorsMatchLines])
    private static let codexPreamble = regex(#"^\s*#\s*(Files mentioned by the user|Response annotations|Context from my IDE setup)\b"#)
    private static let codexGoal = regex(#"^\s*<codex_internal_context\s+source="user_goal"[^>]*>\s*User set the goal:\s*"([\s\S]*?)(?:"\s*\n|"?\s*</codex_internal_context>|"?$)"#)
    private static let codexContinue = regex(#"^\s*<codex_internal_context\s+source="goal""#)
    private static let contextBlock = regex(#"<(persona-context|nexbot-memory-context|system-reminder|environment_context|user_instructions|codex_internal_context|local-command-stdout|local-command-stderr|local-command-caveat|command-message|command-args|ide_[a-z_]+|user-prompt-submit-hook|task-notification|agent-message|cross-session-message|teammate-message|bash-stdout|bash-stderr)\b[^>]*>[\s\S]*?(?:</\1>|$)"#)
    private static let commandName = regex(#"<command-name>\s*([^<\s]*)\s*</command-name>"#)
    private static let bashInput = regex(#"<bash-input>([\s\S]*?)(?:</bash-input>|$)"#)
    private static let image = regex(#"!\[[^\]\n]*\](?:\([^)\s]*\)?)?|<image\b[^>]*>(?:\s*</image>)?|\[Image #\d+\]"#)
    private static let sideQuote = regex(#"^\s*引用「[\s\S]*?」\n\n([\s\S]+)$"#)
    private static let clippedQuote = regex(#"^\s*引用「[^」]*$"#)
    private static let followupSubject = regex(#"^跟进要求\s*·\s*"#)
    private static let escaped = regex(#"\\(.)"#)
    private static let lineMarker = regex(#"^\s*(?:#{1,6}\s+|>\s?|[-*+]\s+|\d+[.)]\s+)"#)
    private static let link = regex(#"\[([^\]\n]+)\]\([^)\s]*\)"#)
    private static let strong = regex(#"(\*\*|__)(.+?)\1"#)
    private static let code = regex(#"`([^`\n]+)`"#)
    private static let spaces = regex(#"[ \t　]+"#)
    private static let rule = regex(#"^[-=*_|`]{3,}"#)
    private static let replyCut = regex(#"\n|[。！？!?；;](?!["'”’」』）)])|\.\s"#)
    private static let replySkip = regex(#"^\s*(\||```|[-=*_]{3,}\s*$)"#)
    private static let replyHeading = regex(#"^\s*(#{1,6}\s|\*\*[^*]+\*\*[：:]?\s*$)"#)

    private static func groups(_ re: NSRegularExpression?, _ text: String) -> [String?]? {
        guard let re else { return nil }
        let ns = text as NSString
        guard let match = re.firstMatch(in: text, range: NSRange(location: 0, length: ns.length)) else { return nil }
        return (0..<match.numberOfRanges).map { index in
            let range = match.range(at: index)
            return range.location == NSNotFound ? nil : ns.substring(with: range)
        }
    }
    private static func test(_ re: NSRegularExpression?, _ text: String) -> Bool { groups(re, text) != nil }
    private static func replacing(_ re: NSRegularExpression?, in text: String, with template: String = "") -> String {
        guard let re else { return text }
        return re.stringByReplacingMatches(in: text, range: NSRange(location: 0, length: (text as NSString).length), withTemplate: template)
    }
    /// The text after the first match, or nil when there is none.
    private static func after(_ re: NSRegularExpression?, _ text: String) -> String? {
        guard let re else { return nil }
        let ns = text as NSString
        guard let match = re.firstMatch(in: text, range: NSRange(location: 0, length: ns.length)) else { return nil }
        return ns.substring(from: match.range.location + match.range.length)
    }
    private static func normalized(_ text: String) -> String {
        text.replacingOccurrences(of: "\r\n", with: "\n").replacingOccurrences(of: "\r", with: "\n")
    }

    /// A line made from a NexAgent team message rather than from the user's words.
    public static func isTeamLine(_ text: String) -> Bool { test(teamLinePattern, text) }

    /// Markdown a reader would not see, on one line each.
    static func plain(_ text: String) -> String {
        text.components(separatedBy: "\n").map { line -> String in
            var value = replacing(lineMarker, in: line)
            value = replacing(link, in: value, with: "$1")
            value = replacing(strong, in: value, with: "$2")
            value = replacing(code, in: value, with: "$1")
            value = replacing(spaces, in: value, with: " ")
            return value.trimmingCharacters(in: .whitespaces)
        }.filter { !$0.isEmpty }.joined(separator: "\n")
    }
    private static func firstLine(_ text: String) -> String {
        plain(text).components(separatedBy: "\n").first { !test(rule, $0) } ?? ""
    }

    private static func jsonString(_ raw: String) -> String {
        if let data = "\"\(raw)\"".data(using: .utf8),
           let value = try? JSONSerialization.jsonObject(with: data, options: [.fragmentsAllowed]) as? String { return value }
        return replacing(escaped, in: raw, with: "$1")
    }
    /// The fields of a team card. A clipped digest cut its JSON short, so read what survived field by field.
    private static func teamMeta(_ json: String) -> [String: String] {
        if let data = json.trimmingCharacters(in: .whitespacesAndNewlines).data(using: .utf8),
           let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any] {
            return object.compactMapValues { $0 as? String }
        }
        var meta: [String: String] = [:]
        for key in ["kind", "heading", "subtitle", "brief"] {
            if let value = groups(regex(#""\#(key)"\s*:\s*"((?:[^"\\]|\\.)*)"#), json)?[1] { meta[key] = jsonString(value) }
        }
        return meta
    }
    private static func teamLine(kind: String, from: String, subject: String, body: String) -> String {
        let who = (from.components(separatedBy: " · ").first ?? "").trimmingCharacters(in: .whitespaces)
        func join(_ head: String, _ tail: String) -> String { tail.isEmpty ? head : "\(head) · \(tail)" }
        let first = firstLine(body)
        switch kind {
        case "task": return join("接到任务", subject)
        case "followup", "message": return join("跟进", first.isEmpty ? replacing(followupSubject, in: subject) : first)
        case "report", "review", "done": return join("\(who) 汇报", subject)
        case "question": return join("\(who) 提问", subject.isEmpty ? first : subject)
        case "answer": return join("答复", subject.isEmpty ? first : subject)
        case "escalation": return join("\(who) 求助", subject.isEmpty ? first : subject)
        case "nudge": return join("提醒", subject)
        default: return !subject.isEmpty ? subject : !first.isEmpty ? first : who
        }
    }
    private static func team(_ text: String) -> String? {
        if let envelope = groups(envelopePattern, text) {
            let meta = teamMeta(envelope[1] ?? "")
            let head = groups(teamHeadPattern, envelope[2] ?? "")
            let field = { (index: Int) -> String? in head.flatMap { $0[index] } }
            return teamLine(kind: meta["kind"] ?? field(2) ?? "", from: meta["heading"] ?? field(1) ?? "",
                            subject: (meta["subtitle"] ?? field(3) ?? "").trimmingCharacters(in: .whitespaces), body: field(4) ?? "")
        }
        if let head = groups(teamHeadPattern, text) {
            let kind = head[2] ?? ""
            return teamLine(kind: kind == "message" ? "followup" : kind, from: head[1] ?? "",
                            subject: (head[3] ?? "").trimmingCharacters(in: .whitespaces), body: head[4] ?? "")
        }
        return nil
    }

    /// The request of a turn in the user's own words. Returns "" when the stored text held only context or an image.
    public static func request(_ raw: String) -> String {
        var text = CliTranscript.stripLeadingMemoryContext(CliTranscript.unwrapPastedContent(normalized(raw)))
        if let line = team(text) { return line }
        for (pattern, line) in pointers where test(pattern, text) { return line }
        if let goal = groups(codexGoal, text) {
            let value = plain(goal[1] ?? "")
            return value.isEmpty ? "" : "目标 · " + (value.components(separatedBy: "\n").first ?? "")
        }
        if test(codexContinue, text) { return "继续目标" }
        if let rest = after(codexRequest, text) { text = rest }
        else if test(codexPreamble, text) { return "" }
        let bash = (groups(bashInput, text)?[1] ?? nil)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let named = (groups(commandName, text)?[1] ?? nil) ?? ""
        let command = !named.isEmpty ? named : bash.isEmpty ? "" : "! " + (bash.components(separatedBy: "\n").first ?? "")
        text = replacing(image, in: replacing(contextBlock, in: replacing(bashInput, in: replacing(commandName, in: text))))
        let parsed = CliTranscript.parseSentAnnotations(text)
        if let note = parsed.annotations.first {
            let own = parsed.text.trimmingCharacters(in: .whitespacesAndNewlines)
            let quote = note.quote.replacingOccurrences(of: #"\s+"#, with: " ", options: .regularExpression).trimmingCharacters(in: .whitespacesAndNewlines)
            text = own.isEmpty ? "\(note.body.trimmingCharacters(in: .whitespacesAndNewlines)) · \(quote)" : own
        } else if let side = groups(sideQuote, text) {
            // A side chat quotes first and asks after a blank line.
            text = side[1] ?? ""
        } else if test(clippedQuote, text) {
            // A quote with no end was clipped before the ask.
            return ""
        }
        text = plain(CliTranscript.summarizeUserMessage(text))
        return text.isEmpty ? command : text
    }

    /// A stored reply as a line worth showing, or "". The ledger keeps a reply's last 400 characters, so a clipped
    /// one starts mid-sentence: that piece is dropped, and tables and headings say nothing alone.
    public static func reply(_ raw: String) -> String {
        var text = normalized(raw)
        if text.unicodeScalars.count >= 400 {
            guard let rest = after(replyCut, text) else { return "" }
            text = rest
        }
        for line in text.components(separatedBy: "\n") {
            if test(replySkip, line) { continue }
            let heading = test(replyHeading, line)
            let value = plain(line)
            if heading || value.isEmpty || value.hasSuffix("：") || value.hasSuffix(":") || value.unicodeScalars.count < 4 { continue }
            return value
        }
        return ""
    }
}
