import Foundation

// MARK: - Attachments

/// An uploaded file (`POST /api/attachments` response). It is bound to the session and bot that uploaded it
/// and becomes downloadable once a message that links it exists.
public struct ChatAttachment: Codable, Sendable, Hashable, Identifiable {
    /// At most this many attachments per message ("最多添加 5 个附件").
    public static let maxCount = 5
    /// Each file is 1 byte to 5 MiB ("文件不能超过 5 MB").
    public static let maxBytes = 5 * 1024 * 1024
    /// Videos may be up to 25 MiB ("视频不能超过 25 MB").
    public static let maxVideoBytes = 25 * 1024 * 1024
    public static let maxArchiveBytes = 100 * 1024 * 1024
    static let archivePartBytes = 6 * 1024 * 1024
    public static let tooLargeMessage = "文件不能超过 5 MB"
    public static let videoTooLargeMessage = "视频不能超过 25 MB"
    public static let archiveTooLargeMessage = "压缩包不能超过 100 MB"
    public static let tooManyMessage = "最多添加 5 个附件"
    public static let videoExtensions: Set<String> = ["mp4", "m4v", "webm", "mov"]
    private static let archiveExtensions: Set<String> = ["zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz"]

    public static func isVideoFileName(_ name: String) -> Bool {
        videoExtensions.contains((name as NSString).pathExtension.lowercased())
    }

    public static func maxBytes(forFileName name: String) -> Int {
        if isArchiveFileName(name) { return maxArchiveBytes }
        return isVideoFileName(name) ? maxVideoBytes : maxBytes
    }

    static func isArchiveFileName(_ name: String) -> Bool {
        archiveExtensions.contains((name.trimmingCharacters(in: .whitespacesAndNewlines) as NSString).pathExtension.lowercased())
    }

    public static func tooLargeMessage(forFileName name: String) -> String {
        if isArchiveFileName(name) { return archiveTooLargeMessage }
        return isVideoFileName(name) ? videoTooLargeMessage : tooLargeMessage
    }

    public var id: String
    public var botID: String
    public var name: String
    /// Media type verified by Core.
    public var mime: String
    public var size: Int

    public init(id: String, botID: String, name: String, mime: String = "application/octet-stream", size: Int) {
        self.id = id; self.botID = botID; self.name = name; self.mime = mime; self.size = size
    }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        guard let id = c.lenient(.init("id"))?.stringValue, !id.isEmpty else { throw DecodingError.dataCorrupted(.init(codingPath: [], debugDescription: "Missing attachment id")) }
        self.id = id
        botID = c.lenient(.init("botId"))?.stringValue ?? ""
        name = c.lenient(.init("name"))?.stringValue ?? ""
        mime = c.lenient(.init("mime"))?.stringValue ?? "application/octet-stream"
        size = c.lenient(.init("size"))?.intValue ?? 0
    }
    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        try c.encode(id, forKey: .init("id")); try c.encode(botID, forKey: .init("botId")); try c.encode(name, forKey: .init("name"))
        try c.encode(mime, forKey: .init("mime")); try c.encode(size, forKey: .init("size"))
    }
    public var isImage: Bool { mime.hasPrefix("image/") }
    public var isVideo: Bool { mime.hasPrefix("video/") }
}

/// A file in the composer, before the message is sent. Observe ``ConversationStore/attachments``.
public struct PendingAttachment: Sendable, Hashable, Identifiable {
    public enum State: Sendable, Hashable {
        case uploading
        case ready(ChatAttachment)
        /// The upload failed; the text is Core's message. Remove it with ``ConversationStore/removeAttachment(_:)``.
        case failed(String)
    }
    /// A local id, stable across the state changes.
    public let id: String
    public var name: String
    public var size: Int
    public var state: State
    /// The bytes of a picture or video, so the composer can show a thumbnail/preview before sending.
    public var preview: Data? = nil
    /// Retained original file bytes so a failed upload can be retried in one click; cleared once uploaded.
    public var payload: Data? = nil
    /// True when this pending attachment is a video file.
    public var isVideo: Bool = false
    public init(id: String, name: String, size: Int, state: State, preview: Data? = nil, payload: Data? = nil, isVideo: Bool = false) {
        self.id = id; self.name = name; self.size = size; self.state = state; self.preview = preview; self.payload = payload; self.isVideo = isVideo
    }
    /// The uploaded file once ``state`` is `.ready`.
    public var attachment: ChatAttachment? { if case .ready(let a) = state { a } else { nil } }
    public var isUploading: Bool { state == .uploading }
    public var errorMessage: String? { if case .failed(let m) = state { m } else { nil } }
    public var canRetry: Bool { errorMessage != nil && payload != nil }
}

/// A file link inside a message body: Core appends `[name](/api/attachments/<id>)` lines to the text it was sent with.
public struct AttachmentLink: Sendable, Hashable, Identifiable {
    public var id: String
    public var name: String
    /// Set for pictures embedded with `![alt](...)`, whatever their name.
    public var picture: Bool
    public init(id: String, name: String, picture: Bool = false) { self.id = id; self.name = name; self.picture = picture }
    /// Videos render as playable thumbnails instead of file cards.
    public var isVideo: Bool { ChatAttachment.isVideoFileName(name) }
    /// Pictures render as thumbnails instead of file cards.
    public var isImage: Bool { !isVideo && (picture || ["png", "jpg", "jpeg", "webp", "gif", "heic", "heif"].contains((name as NSString).pathExtension.lowercased())) }
    /// Images and videos share the media gallery layout above the message bubble.
    public var isMedia: Bool { isImage || isVideo }

    /// Pictures or videos embedded as `![alt](/api/attachments/<id>)`, in order.
    public static func embeddedImages(_ content: String) -> [AttachmentLink] {
        guard content.contains("](/api/attachments/") else { return [] }
        let range = NSRange(content.startIndex..., in: content)
        return embedded.matches(in: content, range: range).compactMap { match in
            guard let alt = Range(match.range(at: 1), in: content), let id = Range(match.range(at: 2), in: content) else { return nil }
            return AttachmentLink(id: String(content[id]), name: content[alt].isEmpty ? "图片" : String(content[alt]), picture: true)
        }
    }
    private static let embedded = try! NSRegularExpression(pattern: #"!\[([^\[\]]*)\]\(/api/attachments/([A-Za-z0-9_-]+)\)"#)
    private static let downloadLine = try! NSRegularExpression(pattern: #"(?m)^\[(?:下载图片|下载视频|下载|下载原图|保存图片|保存视频)\]\(/api/attachments/([A-Za-z0-9_-]+)\)\s*$"#)

    private static let tripleNewline = try! NSRegularExpression(pattern: #"\n{3,}"#)
    private static let mdFence = try! NSRegularExpression(pattern: #"(?m)^[ \t]{0,3}(?:`{3,}|~{3,})[^\n]*$"#)
    private static let mdRule = try! NSRegularExpression(pattern: #"(?m)^[ \t]{0,3}(?:[-*_][ \t]*){3,}$"#)
    private static let mdHeading = try! NSRegularExpression(pattern: #"(?m)^[ \t]{0,3}#{1,6}[ \t]+"#)
    private static let mdQuote = try! NSRegularExpression(pattern: #"(?m)^[ \t]{0,3}>+[ \t]?"#)
    private static let mdList = try! NSRegularExpression(pattern: #"(?m)^[ \t]{0,3}(?:[-*+]|\d+[.)])[ \t]+(?:\[[ xX]\][ \t]+)?"#)
    private static let mdImage = try! NSRegularExpression(pattern: #"!\[([^\]]*)\]\([^)]*\)"#)
    private static let mdLink = try! NSRegularExpression(pattern: #"\[([^\]]+)\]\([^)]*\)"#)
    private static let mdCode = try! NSRegularExpression(pattern: #"`+([^`\n]+)`+"#)
    private static let mdEmphasis = try! NSRegularExpression(pattern: #"(\*\*|__|~~)(\S(?:.*?\S)?)\1"#)
    private static let mdWhitespace = try! NSRegularExpression(pattern: #"\s+"#)

    private static func replace(_ regex: NSRegularExpression, in text: String, with template: String) -> String {
        regex.stringByReplacingMatches(in: text, range: NSRange(text.startIndex..., in: text), withTemplate: template)
    }

    /// Removes inline pictures and their generated 下载图片 links from a message body.
    /// The pictures are rendered as thumbnails by the native clients instead.
    public static func stripped(_ content: String) -> String {
        var withoutDownloads = content
        if content.contains("](/api/attachments/") {
            let range = NSRange(content.startIndex..., in: content)
            let withoutImages = embedded.stringByReplacingMatches(in: content, range: range, withTemplate: "")
            withoutDownloads = withoutImages
            if withoutImages != content {
                // A standalone [下载] can be the only link to a document. Hide only redundant media links.
                let media = Set(embeddedImages(content).map(\.id))
                let matches = downloadLine.matches(in: withoutImages, range: NSRange(withoutImages.startIndex..., in: withoutImages))
                for match in matches.reversed() {
                    if let id = Range(match.range(at: 1), in: withoutImages), media.contains(String(withoutImages[id])),
                       let line = Range(match.range, in: withoutDownloads) { withoutDownloads.removeSubrange(line) }
                }
            }
        }
        if withoutDownloads.contains("\n\n\n") {
            withoutDownloads = replace(tripleNewline, in: withoutDownloads, with: "\n\n")
        }
        return withoutDownloads.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// Strips Markdown syntax so contact-list previews read as clean plain text.
    private static func stripMarkdown(_ text: String) -> String {
        guard !text.isEmpty else { return "" }
        var out = text
        if out.contains("`") || out.contains("~") { out = replace(mdFence, in: out, with: " ") }
        if out.contains("-") || out.contains("*") || out.contains("_") { out = replace(mdRule, in: out, with: " ") }
        if out.contains("#") { out = replace(mdHeading, in: out, with: "") }
        if out.contains(">") { out = replace(mdQuote, in: out, with: "") }
        out = replace(mdList, in: out, with: "")
        if out.contains("![") { out = replace(mdImage, in: out, with: "$1") }
        if out.contains("](") { out = replace(mdLink, in: out, with: "$1") }
        if out.contains("`") { out = replace(mdCode, in: out, with: "$1") }
        if out.contains("**") || out.contains("__") || out.contains("~~") { out = replace(mdEmphasis, in: out, with: "$2") }
        return replace(mdWhitespace, in: out, with: " ").trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// One-line contact-list preview. Pictures show 图片; a file-only message
    /// shows the first file name; the generated 下载图片 line never leaks in.
    public static func preview(_ content: String) -> String {
        let parsed = parse(content)
        let body = stripMarkdown(stripped(parsed.body))
        if !body.isEmpty { return body }
        let media = embeddedImages(content) + parsed.links.filter(\.isMedia)
        if !media.isEmpty { return media.allSatisfy(\.isVideo) ? "视频" : "图片" }
        return parsed.links.first?.name ?? ""
    }

    /// Splits trailing attachment link lines off a message. `body` is the remaining Markdown, trimmed;
    /// links are in order. Only a contiguous block at the end of the content counts, so a link the user typed
    /// in the middle of a sentence stays text.
    public static func parse(_ content: String) -> (links: [AttachmentLink], body: String) {
        guard content.contains(prefix) else { return ([], content) }
        var lines = content.components(separatedBy: "\n")
        var found: [AttachmentLink] = []
        while let last = lines.last {
            let line = last.trimmingCharacters(in: .whitespaces)
            if line.isEmpty { lines.removeLast(); continue }
            guard let link = parseLine(line) else { break }
            found.append(link); lines.removeLast()
        }
        if found.isEmpty { return ([], content) }
        let body = lines.joined(separator: "\n").trimmingCharacters(in: .whitespacesAndNewlines)
        return (found.reversed(), body)
    }

    public static func inlineID(from destination: String) -> String? {
        let prefix = "/api/attachments/"
        guard destination.hasPrefix(prefix) else { return nil }
        let rest = String(destination.dropFirst(prefix.count))
        let id = rest.split(separator: "?", maxSplits: 1).first.map(String.init) ?? ""
        guard !id.isEmpty, id.unicodeScalars.allSatisfy({ CharacterSet.alphanumerics.contains($0) || $0 == "-" || $0 == "_" }) else { return nil }
        return id
    }

    private static let prefix = "](/api/attachments/"
    private static func parseLine(_ line: String) -> AttachmentLink? {
        guard line.hasPrefix("["), line.hasSuffix(")"), let r = line.range(of: prefix, options: .backwards) else { return nil }
        let name = String(line[line.index(after: line.startIndex)..<r.lowerBound])
        let id = String(line[r.upperBound..<line.index(before: line.endIndex)])
        guard !name.contains("["), !name.contains("]"), !id.isEmpty,
              id.unicodeScalars.allSatisfy({ CharacterSet.alphanumerics.contains($0) || $0 == "-" || $0 == "_" }) else { return nil }
        return AttachmentLink(id: id, name: name)
    }
}

extension CoreClient {
    /// The file name of a `Content-Disposition` header: `filename*=UTF-8''...` first, then `filename="..."`.
    static func dispositionFilename(_ header: String?) -> String? {
        guard let header else { return nil }
        for part in header.split(separator: ";").map({ $0.trimmingCharacters(in: .whitespaces) }) {
            if part.lowercased().hasPrefix("filename*="), let r = part.range(of: "''") {
                if let name = String(part[r.upperBound...]).removingPercentEncoding, !name.isEmpty { return name }
            }
        }
        for part in header.split(separator: ";").map({ $0.trimmingCharacters(in: .whitespaces) }) where part.lowercased().hasPrefix("filename=") {
            let name = part.dropFirst("filename=".count).trimmingCharacters(in: CharacterSet(charactersIn: "\""))
            if !name.isEmpty { return name }
        }
        return nil
    }
}

// MARK: - Permission mode

/// The per-agent operation permission (`bots/approval-mode`), shown as 标准权限 / 完全权限.
public enum ApprovalMode: String, Sendable, CaseIterable, Hashable, Identifiable {
    /// Effects are checked and may ask for approval.
    case standard
    /// Granted tools run without effect approvals; switching to it also releases valid pending approvals.
    case full
    public var id: String { rawValue }
    /// 标准权限 / 完全权限.
    public var title: String { self == .full ? "完全权限" : "标准权限" }
}

extension Bot {
    /// The agent's permission mode (`approval_setting`); `.full` when absent or unknown.
    public var approvalMode: ApprovalMode { ApprovalMode(rawValue: row.string("approval_setting") ?? "") ?? .full }
    /// Echoed as `version` by ``WorkspaceStore/setApprovalMode(botID:mode:)`` (`approval_setting_version`, 0 until first change).
    public var approvalModeVersion: Int { row.int("approval_setting_version") ?? 0 }
}

// MARK: - Account

extension AccountStatus {
    /// First character of the display name, for the avatar (no case change, like the web); "N" when unknown.
    public var initial: String {
        displayName?.trimmingCharacters(in: .whitespacesAndNewlines).first.map(String.init) ?? "N"
    }
}
