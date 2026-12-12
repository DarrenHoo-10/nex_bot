import Foundation

// File references in NexAgent replies and the file viewer's contract; mirrors shared/cli-files.ts.
// An agent names a file as a Markdown link, inline code or plain text, with an optional line:
// `src/a.ts:42`, `src/a.ts:42:7`, `src/a.ts#L42-L50`, `file:///C:/x/a.ts`. Core reads the file
// from the session's computer.

/// A file named in a session: the path as written (relative to the session folder, absolute or `~/…`).
public struct CliFileRef: Sendable, Hashable {
    public var path: String
    public var line: Int?
    public var endLine: Int?
    public var column: Int?

    public init(path: String, line: Int? = nil, endLine: Int? = nil, column: Int? = nil) {
        self.path = path; self.line = line; self.endLine = endLine; self.column = column
    }
}

public enum CliFileKind: String, Sendable {
    case text, markdown, html, image, video, audio, pdf, binary
}

/// A syntax colour range in UTF-16 offsets of `CliFileView.content`.
public struct CliFileSpan: Sendable, Hashable, Decodable {
    public let start: Int
    public let end: Int
    public let kind: String
}

/// What `GET /api/cli-agents/file` answers. `content` is set for text, Markdown and HTML.
public struct CliFileView: Sendable, Decodable {
    /// the resolved absolute path on the computer
    public let path: String
    public let name: String
    public let kind: CliFileKind
    public let size: Int
    /// Epoch milliseconds.
    public let updatedAt: Int
    public let truncated: Bool
    public let content: String?
    public let format: String?
    public let highlights: [CliFileSpan]

    enum CodingKeys: String, CodingKey { case path, name, kind, size, updatedAt, truncated, content, format, highlights }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        path = try c.decode(String.self, forKey: .path)
        name = (try? c.decode(String.self, forKey: .name)) ?? CliFileRefs.fileName(path)
        kind = (try? c.decode(String.self, forKey: .kind)).flatMap(CliFileKind.init(rawValue:)) ?? .binary
        size = Self.integer((try? c.decode(Double.self, forKey: .size)) ?? 0)
        updatedAt = Self.integer((try? c.decode(Double.self, forKey: .updatedAt)) ?? 0)
        truncated = (try? c.decode(Bool.self, forKey: .truncated)) ?? false
        content = try? c.decodeIfPresent(String.self, forKey: .content)
        format = try? c.decodeIfPresent(String.self, forKey: .format)
        highlights = (try? c.decodeIfPresent([CliFileSpan].self, forKey: .highlights)) ?? []
    }

    private static func integer(_ value: Double) -> Int {
        value.isFinite && abs(value) < 9e15 ? Int(value) : 0
    }
}

/// The name and one-line description of an HTML page an agent wrote (web: page-meta.ts): its `<title>`
/// and `<meta name="description">` (else `og:description`), read as text so no script runs.
public struct CliPageMeta: Sendable, Hashable {
    public var title: String
    public var description: String

    public init(title: String, description: String) {
        self.title = title; self.description = description
    }

    static let titleMax = 80
    static let descriptionMax = 160

    public static func parse(_ html: String) -> CliPageMeta {
        // both live in the head; a page without one is searched from the top
        let head: Substring = html.range(of: "</head>", options: .caseInsensitive).map { html[..<$0.lowerBound] } ?? html.prefix(262_144)
        var title = ""
        if let match = head.firstMatch(of: /<title\b[^>]*>([\s\S]*?)<\/title\s*>/.ignoresCase()) { title = String(match.output.1) }
        var named: String?, social: String?
        for tag in head.matches(of: /<meta\b(?:[^>"']|"[^"]*"|'[^']*')*>/.ignoresCase()) {
            let values = attributes(String(tag.output))
            guard let content = values["content"] else { continue }
            if named == nil, values["name"]?.lowercased() == "description" { named = content }
            if social == nil, values["property"]?.lowercased() == "og:description" { social = content }
        }
        return CliPageMeta(title: clip(decode(title), titleMax), description: clip(decode(named ?? social ?? ""), descriptionMax))
    }

    /// Attribute names (lower-cased) and raw values of one tag.
    private static func attributes(_ tag: String) -> [String: String] {
        var values: [String: String] = [:]
        for match in tag.matches(of: /([A-Za-z_:][-A-Za-z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))/) {
            let name = match.output.1.lowercased()
            let value = match.output.2 ?? match.output.3 ?? match.output.4 ?? ""
            if values[name] == nil { values[name] = String(value) }
        }
        return values
    }

    /// The common character references: `&amp; &lt; &gt; &quot; &#39; &apos; &nbsp;` and numeric ones.
    static func decode(_ text: String) -> String {
        guard text.contains("&") else { return text }
        return text.replacing(/&(#[0-9]{1,7}|#[xX][0-9A-Fa-f]{1,6}|[A-Za-z]{2,6});/) { (match) -> String in
            let body = match.output.1
            var scalar: UInt32?
            if body.hasPrefix("#x") || body.hasPrefix("#X") { scalar = UInt32(body.dropFirst(2), radix: 16) }
            else if body.hasPrefix("#") { scalar = UInt32(body.dropFirst()) }
            if let scalar {
                return Unicode.Scalar(scalar).map { String(Character($0)) } ?? String(match.output.0)
            }
            switch body.lowercased() {
            case "amp": return "&"
            case "lt": return "<"
            case "gt": return ">"
            case "quot": return "\""
            case "apos": return "'"
            case "nbsp": return " "
            default: return String(match.output.0)
            }
        }
    }

    /// Whitespace collapsed, at most `max` characters (the last one an ellipsis when cut).
    static func clip(_ text: String, _ max: Int) -> String {
        let flat = text.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        return flat.count > max ? String(flat.prefix(max - 1)) + "…" : flat
    }
}

public enum CliFileRefs {
    private static let image: Set<String> = ["png", "jpg", "jpeg", "gif", "webp", "avif", "bmp", "ico", "svg"]
    private static let video: Set<String> = ["mp4", "m4v", "webm", "mov"]
    private static let audio: Set<String> = ["mp3", "wav", "ogg", "m4a"]
    private static let markdown: Set<String> = ["md", "markdown", "mdown", "mkd", "mdx"]
    private static let html: Set<String> = ["html", "htm", "xhtml"]
    /// Files worth linking that the text catalog does not list.
    private static let other: Set<String> = image.union(video).union(audio)
        .union(["pdf", "docx", "xlsx", "pptx", "doc", "xls", "ppt", "zip", "woff", "woff2", "ttf", "otf", "wasm"])

    public static func fileName(_ path: String) -> String {
        path.split(whereSeparator: isSeparator).last.map(String.init) ?? path
    }

    /// The lower-cased extension of the last path segment; "" for none or a leading-dot name.
    public static func fileExtension(_ name: String) -> String {
        let base = name.split(omittingEmptySubsequences: false, whereSeparator: isSeparator).last ?? ""
        guard let dot = base.lastIndex(of: "."), dot > base.startIndex else { return "" }
        return base[base.index(after: dot)...].lowercased()
    }

    /// A name the viewer can do something with: a known text format or a known media/document type.
    public static func isLinkableFile(_ path: String) -> Bool {
        let ext = fileExtension(path)
        return FilePathMatcher.isKnownFormat(path) || other.contains(ext) || html.contains(ext) || markdown.contains(ext)
    }

    public static func isAbsolute(_ path: String) -> Bool {
        path.hasPrefix("/") || isDrive(path) || path.hasPrefix("~/") || path.hasPrefix("~\\")
    }

    /// The file a link target, inline code or path text names, or nil when it is something else
    /// (a web address, a sentence, a version number). `loose` (link targets) accepts any file name
    /// with an extension inside a folder; otherwise the name must be a known format.
    public static func parse(_ raw: String, loose: Bool = false) -> CliFileRef? {
        var value = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if value.count > 2, value.hasPrefix("<"), value.hasSuffix(">") { value = String(value.dropFirst().dropLast()) }
        guard !value.isEmpty, value.utf16.count <= 1024,
              !value.unicodeScalars.contains(where: { $0.value < 0x20 || $0.value == 0x7F }) else { return nil }
        if value.lowercased().hasPrefix("file://") {
            let rest = String(value.dropFirst(7))
            value = rest.removingPercentEncoding ?? rest
            // file:///C:/x → C:/x; file:///home/x → /home/x; file://host/share is a network path
            if value.hasPrefix("/"), isDrive(value.dropFirst()) { value = String(value.dropFirst()) }
            else if !value.hasPrefix("/") { return nil }
        } else if value.firstMatch(of: /^[A-Za-z][A-Za-z0-9+.\-]+:/) != nil, !isDrive(value) {
            return nil
        }
        let lead = Array(value.unicodeScalars.prefix(2))
        if lead.count == 2, isSeparator(Character(lead[0])), isSeparator(Character(lead[1])) { return nil }
        if value.hasPrefix("#") || value.hasPrefix("?") { return nil }

        var line: Int?, endLine: Int?, column: Int?
        if let match = value.firstMatch(of: /#L([0-9]{1,7})(?:C[0-9]{1,5})?(?:-L?([0-9]{1,7})(?:C[0-9]{1,5})?)?$/) {
            line = Int(match.output.1)
            if let end = match.output.2 { endLine = Int(end) }
            value = String(value[..<match.range.lowerBound])
        } else if let match = value.firstMatch(of: /:([0-9]{1,7})(?::([0-9]{1,5}))?(?:-([0-9]{1,7}))?$/) {
            let head = value[..<match.range.lowerBound]
            // `C:12` is a drive letter, not a line
            if !head.isEmpty, !isSingleLetter(head) {
                line = Int(match.output.1)
                if let col = match.output.2 { column = Int(col) }
                if let end = match.output.3 { endLine = Int(end) }
                value = String(head)
            }
        }
        if let cut = value.firstIndex(where: { $0 == "?" || $0 == "#" }) { value = String(value[..<cut]) }
        if loose, value.contains(/%[0-9A-Fa-f]{2}/) { value = value.removingPercentEncoding ?? value }
        guard let first = value.first, let last = value.last, !first.isWhitespace, !last.isWhitespace,
              !value.hasSuffix("/"), !value.hasSuffix("\\") else { return nil }
        // `git add src/a.ts` in inline code is a command, not a file; absolute paths may contain spaces
        if !loose, value.contains(where: \.isWhitespace), !isAbsolute(value) { return nil }
        let name = fileName(value)
        guard !name.isEmpty, name != ".", name != ".." else { return nil }
        let separated = value.contains(where: isSeparator)
        // A link target may name any file with an extension inside a folder; `example.com` alone is a site.
        guard isLinkableFile(value) || (loose && separated && !fileExtension(name).isEmpty) else { return nil }
        if !isAbsolute(value), separated,
           let head = value.split(omittingEmptySubsequences: false, whereSeparator: isSeparator).first,
           head.wholeMatch(of: /(?:[A-Za-z0-9\-]+\.)+[A-Za-z]{2,}/) != nil { return nil }
        if let line, line < 1 { return nil }
        let end = endLine.flatMap { end in line.flatMap { end >= $0 ? end : nil } }
        return CliFileRef(path: value, line: line, endLine: end, column: column.flatMap { $0 > 0 ? $0 : nil })
    }

    /// Resolve only a bare name, preserving the line selection and all explicit paths. Look up
    /// the most recent match on tap, without searching the filesystem or fetching a process log.
    public static func resolvingBareName(_ ref: CliFileRef, in items: [CliItem]) -> CliFileRef {
        guard !ref.path.contains(where: isSeparator), !ref.path.hasPrefix("~") else { return ref }
        let name = ref.path.lowercased()
        func match(_ raw: String) -> CliFileRef? {
            guard raw.contains(where: isSeparator), let path = parse(raw, loose: true)?.path,
                  fileName(path).lowercased() == name else { return nil }
            var resolved = ref
            resolved.path = path
            return resolved
        }
        for item in items.reversed() {
            if let info = item.turnInfo {
                for candidate in (info.files ?? []) + (info.pages ?? []) {
                    if let resolved = match(candidate) { return resolved }
                }
            } else if item.kind == .tool {
                for line in item.input.split(whereSeparator: \.isNewline).reversed() {
                    if let resolved = match(String(line)) { return resolved }
                }
            }
        }
        return ref
    }

    /// `path` resolved against `base` (a folder) in the folder's own style; absolute and `~` paths stay as they are.
    public static func resolve(base: String?, path: String) -> String {
        guard let base, !base.isEmpty, !isAbsolute(path) else { return path }
        let windows = isDrive(base) || base.contains("\\")
        let separator = windows ? "\\" : "/"
        var parts = base.split(omittingEmptySubsequences: false, whereSeparator: isSeparator).map(String.init)
        if parts.count > 1, parts.last == "" { parts.removeLast() }
        for part in path.split(omittingEmptySubsequences: false, whereSeparator: isSeparator) {
            if part.isEmpty || part == "." { continue }
            if part == ".." { if parts.count > 1 { parts.removeLast() }; continue }
            parts.append(String(part))
        }
        let joined = parts.joined(separator: separator)
        return joined.isEmpty ? separator : joined
    }

    /// The folder that contains `path`.
    public static func folder(_ path: String) -> String {
        guard let index = path.lastIndex(where: isSeparator) else { return "" }
        return index > path.startIndex ? String(path[..<index]) : String(path.prefix(1))
    }

    /// `path` relative to `folder` when it lies inside it (case-insensitive for Windows paths).
    public static func relativeInside(folder: String, path: String) -> String? {
        guard !folder.isEmpty else { return nil }
        let windows = isDrive(folder)
        func norm(_ value: String) -> String {
            var unified = value.replacingOccurrences(of: "\\", with: "/")
            while unified.hasSuffix("/") { unified.removeLast() }
            return windows ? unified.lowercased() : unified
        }
        let base = norm(folder), target = norm(path)
        if target == base { return "" }
        guard target.hasPrefix(base + "/") else { return nil }
        return String(path.replacingOccurrences(of: "\\", with: "/").dropFirst(base.count + 1))
    }

    private static func isSeparator(_ c: Character) -> Bool { c == "/" || c == "\\" }

    private static func isASCIILetter(_ scalar: Unicode.Scalar) -> Bool {
        (65...90).contains(scalar.value) || (97...122).contains(scalar.value)
    }

    private static func isSingleLetter(_ value: Substring) -> Bool {
        let scalars = Array(value.unicodeScalars)
        return scalars.count == 1 && isASCIILetter(scalars[0])
    }

    /// `C:\` or `C:/` at the start.
    private static func isDrive<S: StringProtocol>(_ value: S) -> Bool {
        let scalars = Array(value.unicodeScalars.prefix(3))
        return scalars.count == 3 && isASCIILetter(scalars[0]) && scalars[1] == ":" && (scalars[2] == "/" || scalars[2] == "\\")
    }
}
