import Foundation

/// What can be reviewed on the phone. Keep the original payload intact for
/// incomplete requests. Only the conversation offers a one-time override.
public struct PermissionContent: Sendable {
    public private(set) var command: String?
    public private(set) var directory: String?
    public private(set) var notes: [String] = []
    public private(set) var grants: [String] = []
    public private(set) var otherArguments: String?
    public private(set) var fields: [String] = []
    public private(set) var diffs: [DiffFile] = []
    public private(set) var raw: String?
    public private(set) var incomplete = true

    // For a Write cut in the middle of its content string, decode only the
    // received prefix for display. Never use it to establish completeness.
    static func writePrefix(_ detail: String) -> (path: String?, text: String)? {
        guard let args = try? JSONDecoder().decode([String: String].self, from: Data((detail + "\"}").utf8)),
              args.keys.allSatisfy({ $0 == "file_path" || $0 == "content" }),
              let text = args["content"], !text.isEmpty else { return nil }
        return (args["file_path"], text)
    }

    public private(set) var fileOperations: [PermissionFileOperation] = []
    public var operations: [String] { fileOperations.map(\.label) }
    private var fileCount = 0

    public var fileHeading: String? {
        fileCount > 1 ? "要改动 \(fileCount) 个文件" : nil
    }

    public var filePreview: String? {
        guard let fileHeading else { return nil }
        let deleted = Set(fileOperations.filter(\.isDeletion).map(\.path)).count
        return deleted > 0 ? "\(fileHeading)，删除 \(deleted) 个" : fileHeading
    }

    public private(set) var originalDirectory: String?
    public private(set) var hasBody = false

    public func canAllow(inConversation: Bool, always: Bool = false) -> Bool {
        hasBody && (!incomplete || (inConversation && !always))
    }

    init(detail: String?, summary: String, shell: Bool, editsFiles: Bool, tool: String) {
        let title = summary.trimmingCharacters(in: .whitespacesAndNewlines)
        let key = tool.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let text = detail ?? ""
        let body = text.trimmingCharacters(in: .whitespacesAndNewlines)
        let terminal = body.contains("Would you like to run the following command?")
        // Some senders limit UTF-8 bytes, others UTF-16 units. An emoji may straddle the boundary.
        let shortSummary = summary.utf8.count < 2045 && summary.utf16.count < 2047 &&
            !(key == "shell" && !terminal && (999...1000).contains(summary.utf16.count)) && !title.hasSuffix("…")
        let clipped = text.utf16.count >= 3999 || body.hasSuffix("…")
        defer {
            if clipped || !shortSummary { incomplete = true }
            let visible = [command, raw].compactMap { $0 } + notes + fields + grants + operations
                + diffs.map(\.path)
            if !title.isEmpty && !visible.contains(where: { $0.contains(title) }) {
                notes.insert(title, at: 0)
            }
        }

        if !body.isEmpty { raw = text }
        if key == "write", let prefix = Self.writePrefix(text) {
            raw = (prefix.path.map { $0 + "\n\n" } ?? "") + prefix.text
            hasBody = true
            return
        }
        if body.first != "{" && body.first != "[" {
            if key == "shell", terminal {
                guard !title.isEmpty, !Self.reasonOnly(title) else { return }
                command = summary
                notes = [text]
                raw = nil
            } else if shell {
                // Hooks may omit identical detail. Terminal Bash instead puts
                // the explanation in summary and the actual command in detail.
                let source = body.isEmpty && key == "bash" ? summary : text
                guard !Self.reasonOnly(source), key != "shell" else { return }
                if key == "bash command", source.hasSuffix("\nThis command requires approval") {
                    command = String(source.dropLast("\nThis command requires approval".count))
                    notes = ["This command requires approval"]
                } else {
                    command = source
                }
                raw = nil
            } else if editsFiles {
                guard !body.isEmpty else { return }
                hasBody = TextDiff.looksLikePatch(text)
                guard !clipped, let patch = PermissionPatch(text) else { return }
                fileOperations = patch.operations
                fileCount = patch.paths.count
                diffs = patch.files
                raw = nil
            } else if key == "read" && (body == "Read file" || body.isEmpty) {
                guard !title.isEmpty, !Self.reasonOnly(title), title != "Read file" else { return }
                raw = summary
                if !body.isEmpty { notes = [body] }
            } else {
                guard !body.isEmpty, !Self.reasonOnly(body) else { return }
            }
            hasBody = true
            incomplete = false
            return
        }
        guard var args = (try? JSONSerialization.jsonObject(with: Data(text.utf8))) as? [String: Any],
              !args.isEmpty else {
            // A partial payload must still identify a real operation.
            let names = shell ? ["command", "cmd"] : ["content", "new_string", "patch", "edits", "changes"]
            hasBody = names.contains { name in
                body.range(of: "\"\(name)\"\\s*:\\s*(?:\"[^\"\\s]|\\[\\s*[^\\]]|\\{\\s*\")", options: .regularExpression) != nil
            }
            return
        }
        if shell {
            let field = args["command"] == nil ? "cmd" : "command"
            let value = args.removeValue(forKey: field)
            if let string = value as? String {
                guard !string.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
                command = string
            } else if let argv = value as? [String], let executable = argv.first, !executable.isEmpty {
                command = argv.map(Self.quoted).joined(separator: " ")
            } else { return }
        } else if editsFiles {
            if let patchKey = ["patch", "input", "diff"].first(where: { args[$0] is String }),
               let patchText = args[patchKey] as? String {
                hasBody = TextDiff.looksLikePatch(patchText)
                guard !clipped, let patch = PermissionPatch(patchText) else { return }
                fileOperations = patch.operations
                fileCount = patch.paths.count
                diffs = patch.files
                args.removeValue(forKey: patchKey)
            } else if let changes = args["changes"] as? [String: Any], !changes.isEmpty {
                hasBody = true
                var labels: [PermissionFileOperation] = []
                for path in changes.keys.sorted() {
                    guard let change = changes[path] as? [String: Any], !path.isEmpty,
                          let type = change["type"] as? String else { return }
                    switch type {
                    case "delete": labels.append(.delete(path))
                    case "add":
                        guard change["content"] is String else { return }
                        labels.append(.add(path))
                    case "update":
                        let target = (change["move_path"] ?? change["movePath"]) as? String
                        if let target, !target.isEmpty { labels.append(.move(path, target)) }
                        else if change["unified_diff"] is String || change["unifiedDiff"] is String { labels.append(.modify(path)) }
                        else { return }
                    default: return
                    }
                }
                fileOperations = labels
                fileCount = changes.count
                fields = Self.rows(changes, grant: false)
                args.removeValue(forKey: "changes")
            } else {
                let files = CliToolEdits.permissionDiffs(tool: tool, detail: text, fullPreview: true) ?? []
                hasBody = !files.isEmpty
                guard !clipped, !files.isEmpty, files.allSatisfy({ !$0.path.isEmpty }) else { return }
                let consumed = Set(["file_path", "path", "old_string", "new_string", "content"])
                if let entries = args["edits"] {
                    guard let edits = entries as? [[String: Any]], edits.count == files.count else { return }
                    let extras = edits.map { $0.filter { !["old_string", "new_string"].contains($0.key) } }
                    if extras.allSatisfy(\.isEmpty) { args.removeValue(forKey: "edits") }
                    else { args["edits"] = extras }
                }
                args = args.filter { !consumed.contains($0.key) }
                diffs = files
                fileCount = Set(files.map(\.path)).count
            }
        } else if args.keys.allSatisfy({ ["description", "reason", "title", "cwd"].contains($0) }) {
            return
        }
        hasBody = true
        raw = nil
        incomplete = false
        for (key, label) in [("additionalPermissions", "额外权限"), ("networkApprovalContext", "网络访问"),
                             ("permissions", "授权范围"), ("grantRoot", "授权目录")] {
            if let value = args.removeValue(forKey: key), !(value is NSNull) {
                if key == "networkApprovalContext", let context = value as? [String: String],
                   context.count == 2, let host = context["host"], let scheme = context["protocol"] {
                    grants.append(label + "：" + scheme + "://" + host)
                } else {
                    grants.append(label + "：" + Self.describe(value, grant: true))
                }
            }
        }
        if shell || editsFiles {
            if let path = args["cwd"] as? String {
                args.removeValue(forKey: "cwd")
                if !path.isEmpty { originalDirectory = path; directory = Self.shortPath(path) }
            }
            for key in ["description", "reason"] {
                if let note = args[key] as? String {
                    args.removeValue(forKey: key)
                    if !note.isEmpty && !notes.contains(note) { notes.append(note) }
                }
            }
        }
        if shell || editsFiles {
            if !args.isEmpty, let data = try? JSONSerialization.data(withJSONObject: args,
                                              options: [.sortedKeys, .prettyPrinted, .withoutEscapingSlashes]) {
                otherArguments = String(decoding: data, as: UTF8.self)
            }
        } else if diffs.isEmpty {
            fields = Self.rows(args, grant: false)
        }
    }

    private static func reasonOnly(_ value: String) -> Bool {
        let first = value.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        return first.isEmpty || ["reason:", "description:", "原因：", "说明：", "would you like", "do you want", "this command requires approval"].contains(where: first.hasPrefix)
    }

    private static func quoted(_ part: String) -> String {
        if !part.isEmpty && part.allSatisfy({ $0.isLetter || $0.isNumber || "_@%+=:,./-".contains($0) }) {
            return part
        }
        return "'" + part.replacingOccurrences(of: "'", with: "'\\''") + "'"
    }

    private static func shortPath(_ path: String) -> String {
        path.replacingOccurrences(of: #"^(?:/(?:Users|home)/[^/]+|[A-Za-z]:\\Users\\[^\\]+|/root)(?=[/\\]|$)"#,
                                  with: "~", options: .regularExpression)
    }

    private static func rows(_ args: [String: Any], grant: Bool) -> [String] {
        let labels = ["network": "网络", "fileSystem": "文件系统", "read": "读取", "write": "写入",
                      "host": "主机", "protocol": "协议", "port": "端口", "enabled": "启用"]
        return args.keys.sorted().compactMap { key in
            guard let value = args[key] else { return nil }
            if grant && key == "network", let network = value as? [String: Any], network.count == 1,
               let enabled = network["enabled"] as? NSNumber, CFGetTypeID(enabled) == CFBooleanGetTypeID() {
                return enabled.boolValue ? "允许联网" : "禁止联网"
            }
            return (grant ? labels[key] ?? key : key) + "：" + describe(value, grant: grant)
        }
    }

    private static func describe(_ value: Any, grant: Bool) -> String {
        if let dict = value as? [String: Any] {
            return dict.isEmpty ? "无" : rows(dict, grant: grant).joined(separator: "，")
        }
        if let list = value as? [Any] {
            return list.isEmpty ? "无" : list.map { describe($0, grant: grant) }.joined(separator: "、")
        }
        if let number = value as? NSNumber, CFGetTypeID(number) == CFBooleanGetTypeID() {
            return number.boolValue ? "是" : "否"
        }
        return value is NSNull ? "无" : String(describing: value)
    }
}
