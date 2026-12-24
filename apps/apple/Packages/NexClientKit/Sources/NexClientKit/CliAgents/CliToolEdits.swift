import Foundation

// What an agent's file edit changed (docs/plans/2026-12-16-tone-ui-redesign.md §11),
// ported from `shared/cli-tool-edits.ts`, `ExecutionDetails.tsx` (`toolDiffs`), and `RequestCard.tsx` (`permissionDiffs`).

public struct CliToolEdit: Sendable, Hashable, Codable {
    public var path: String
    /// The text replaced; absent when the tool wrote a whole file.
    public var before: String?
    public var after: String?
    /// A unified diff or a Codex `apply_patch`, when that is what the tool took.
    public var patch: String?
    public var clipped: Bool?

    public init(path: String, before: String? = nil, after: String? = nil, patch: String? = nil, clipped: Bool? = nil) {
        self.path = path
        self.before = before
        self.after = after
        self.patch = patch
        self.clipped = clipped
    }
}

public struct CliToolDiffResult: Sendable, Equatable {
    public let files: [DiffFile]
    public let clipped: Bool

    public init(files: [DiffFile], clipped: Bool) {
        self.files = files
        self.clipped = clipped
    }
}

public enum CliToolEdits {
    public enum Limits {
        public static let files = 3
        public static let text = 2000
        public static let patch = 6000
        public static let path = 400
    }

    private static let editToolRegex = try! NSRegularExpression(
        pattern: #"^(edit|multiedit|multi_edit|write|write_file|writefile|create_file|str_replace|str_replace_editor|replace|replace_file_content|multi_replace_file_content|write_to_file|edit_file|apply_patch|applypatch|patch)$"#,
        options: .caseInsensitive
    )
    private static let patchRegex = try! NSRegularExpression(
        pattern: #"^\*\*\* (Begin Patch|Update File:|Add File:)|^diff --git |^@@ -\d"#,
        options: .anchorsMatchLines
    )

    private static let pathKeys = ["file_path", "filepath", "targetfile", "target_file", "path", "filename", "file"]
    private static let beforeKeys = ["old_string", "oldstring", "old_str", "targetcontent", "target_content"]
    private static let afterKeys = ["new_string", "newstring", "new_str", "replacementcontent", "replacement_content"]
    private static let wholeKeys = ["content", "file_text", "codecontent", "code_content", "text"]

    private static func isEditTool(_ name: String) -> Bool {
        let range = NSRange(name.startIndex..., in: name)
        return editToolRegex.firstMatch(in: name, range: range) != nil
    }

    private static func matchesPatch(_ text: String) -> Bool {
        let range = NSRange(text.startIndex..., in: text)
        return patchRegex.firstMatch(in: text, range: range) != nil
    }

    private static func strictString(_ value: JSONValue?) -> String? {
        guard case .string(let s) = value else { return nil }
        return s
    }

    private static func strictBool(_ value: JSONValue?) -> Bool? {
        guard case .bool(let b) = value else { return nil }
        return b
    }

    private static func field(_ object: [String: JSONValue], keys: [String]) -> String? {
        var lower: [String: JSONValue] = [:]
        lower.reserveCapacity(object.count)
        for (k, v) in object { lower[k.lowercased()] = v }
        for key in keys {
            if let value = strictString(lower[key]) { return value }
        }
        return nil
    }

    private static func clip(_ text: String, max: Int) -> (text: String, clipped: Bool) {
        if text.count > max {
            return (String(text.prefix(max)), true)
        }
        return (text, false)
    }

    private static func makeEdit(path: String, before: String?, after: String, bounded: Bool) -> CliToolEdit {
        if !bounded { return CliToolEdit(path: path, before: before, after: after) }
        let b = before.map { clip($0, max: Limits.text) }
        let a = clip(after, max: Limits.text)
        let isClipped = (b?.clipped == true) || a.clipped
        return CliToolEdit(
            path: String(path.prefix(Limits.path)),
            before: b?.text,
            after: a.text,
            patch: nil,
            clipped: isClipped ? true : nil
        )
    }

    /// The edits a tool call makes, read from a string input (JSON arguments or raw patch).
    public static func toolEdits(name: String, input: String) -> [CliToolEdit]? {
        parseEdits(name: name, value: .string(input), bounded: true)
    }

    /// The edits a tool call makes, read from its structured input; nil for tools that do not edit files.
    public static func toolEdits(name: String, value: JSONValue) -> [CliToolEdit]? {
        parseEdits(name: name, value: value, bounded: true)
    }

    private static func parseEdits(name: String, value: JSONValue, bounded: Bool) -> [CliToolEdit]? {
        var current = value
        if case .string(let raw) = current, raw.drop(while: \.isWhitespace).first == "{",
           let data = raw.data(using: .utf8),
           let parsed = try? JSONDecoder().decode(JSONValue.self, from: data) {
            current = parsed
        }
        let patchText: String? = switch current {
        case .string(let s): s
        case .object(let obj): field(obj, keys: ["patch", "input", "diff"])
        default: nil
        }
        let isRawString: Bool = { if case .string = current { return true }; return false }()
        if let patchText, !patchText.isEmpty, matchesPatch(patchText), (isEditTool(name) || isRawString) {
            let clipped = clip(patchText, max: Limits.patch)
            return [CliToolEdit(path: "", patch: clipped.text, clipped: clipped.clipped ? true : nil)]
        }
        guard case .object(let object) = current, isEditTool(name) else { return nil }
        let path = field(object, keys: pathKeys) ?? ""
        if let rawEdits = object["edits"]?.arrayValue {
            let edits: [CliToolEdit] = rawEdits.compactMap { entry in
                guard case .object(let rec) = entry,
                      let before = field(rec, keys: beforeKeys),
                      let after = field(rec, keys: afterKeys) else { return nil }
                return makeEdit(path: path, before: before, after: after, bounded: bounded)
            }
            return edits.isEmpty ? nil : bounded ? Array(edits.prefix(Limits.files)) : edits
        }
        if let before = field(object, keys: beforeKeys), let after = field(object, keys: afterKeys) {
            return [makeEdit(path: path, before: before, after: after, bounded: bounded)]
        }
        if let whole = field(object, keys: wholeKeys), !path.isEmpty {
            return [makeEdit(path: path, before: nil, after: whole, bounded: bounded)]
        }
        return nil
    }

    /// Edits as they arrive over the wire: shapes checked and limits re-applied.
    public static func parseToolEdits(_ value: JSONValue) -> [CliToolEdit]? {
        guard case .array(let items) = value else { return nil }
        var out: [CliToolEdit] = []
        for entry in items.compactMap(\.objectValue).prefix(Limits.files) {
            let path = strictString(entry["path"]).map { String($0.prefix(Limits.path)) } ?? ""
            let patch = strictString(entry["patch"]).map { String($0.prefix(Limits.patch)) }
            let before = strictString(entry["before"]).map { String($0.prefix(Limits.text)) }
            let after = strictString(entry["after"]).map { String($0.prefix(Limits.text)) }
            guard patch != nil || after != nil else { continue }
            let clipped: Bool? = strictBool(entry["clipped"]) == true ? true : nil
            out.append(CliToolEdit(path: path, before: before, after: after, patch: patch, clipped: clipped))
        }
        return out.isEmpty ? nil : out
    }

    /// What a file-editing tool changed, as diffs: from its recorded edits, or from a patch in its output.
    public static func toolDiffs(edits: [CliToolEdit]?, output: String?) -> CliToolDiffResult? {
        let list = edits ?? []
        var files: [DiffFile] = list.flatMap { edit -> [DiffFile] in
            if let patch = edit.patch {
                return TextDiff.parsePatch(patch)
            }
            if let after = edit.after {
                return [TextDiff.diffFile(path: edit.path, before: edit.before ?? "", after: after)]
            }
            return []
        }
        if files.isEmpty, let output, !output.isEmpty, TextDiff.looksLikePatch(output) {
            files.append(contentsOf: TextDiff.parsePatch(output))
        }
        guard !files.isEmpty else { return nil }
        return CliToolDiffResult(files: files, clipped: list.contains { $0.clipped == true })
    }

    static func permissionEdits(tool: String, detail: String) -> [CliToolEdit] {
        parseEdits(name: tool, value: .string(detail), bounded: false) ?? []
    }

    /// The change a file-editing permission would make, read from the request's `detail` JSON arguments.
    public static func permissionDiffs(tool: String, detail: String?, fullPreview: Bool = false) -> [DiffFile]? {
        guard let detail, !detail.isEmpty else { return nil }
        // A complete phone permission already fits in the 4000-unit wire budget.
        // The smaller transcript limits would silently drop lines or entire edits.
        let bounded = !fullPreview || detail.utf16.count >= 4000
        guard let edits = parseEdits(name: tool, value: .string(detail), bounded: bounded) else { return nil }
        let files: [DiffFile] = edits.flatMap { edit -> [DiffFile] in
            if let patch = edit.patch {
                return TextDiff.parsePatch(patch)
            }
            if let after = edit.after {
                return [TextDiff.diffFile(path: edit.path, before: edit.before ?? "", after: after)]
            }
            return []
        }
        return files.isEmpty ? nil : files
    }
}
