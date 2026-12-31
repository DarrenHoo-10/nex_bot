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
    private var isMessageConfirmation = false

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

    public enum Result: String, Sendable { case full, partial, none }
    public var result: Result { !hasBody ? .none : incomplete ? .partial : .full }

    public func canAllow(inConversation: Bool, always: Bool = false) -> Bool {
        if isMessageConfirmation { return !always && result == .full }
        if always { return inConversation && result == .full }
        return result == .full || (inConversation && result == .partial)
    }

    static func isShell(_ key: String) -> Bool {
        ["bash", "bash command", "shell", "exec", "terminal", "command", "powershell", "run_command",
         "device.exec", "shell_command", "exec_command", "run_shell_command", "commandexecution", "antigravity"].contains(key)
    }

    static func editsFiles(_ key: String) -> Bool {
        ["edit", "write", "patch", "replace", "filechange"].contains(where: key.contains)
            && !key.hasPrefix("mcp") && !key.hasPrefix("connector.")
    }

    // The hook clips nested inputs before serializing them. Valid JSON can
    // therefore be incomplete even well below the outer transport limit.
    private static func reachedLimit(_ value: Any) -> Bool {
        if let string = value as? String { return string.utf16.count >= 1999 }
        if let list = value as? [Any] { return list.count >= 50 || list.contains(where: reachedLimit) }
        if let object = value as? [String: Any] {
            return object.count >= 50 || object.contains { $0.key.utf16.count >= 1999 || reachedLimit($0.value) }
        }
        return false
    }

    private static let commandKeys = ["command", "cmd", "CommandLine"]
    private static func commandValue(_ value: Any?, partial: Bool) -> String? {
        if let value = value as? String, !(partial ? value : value.trimmingCharacters(in: .whitespacesAndNewlines)).isEmpty {
            return value
        }
        if let argv = value as? [String], let executable = argv.first, !executable.isEmpty {
            return argv.map(quoted).joined(separator: " ")
        }
        return nil
    }

    // Decode only top-level fields. A quoted example inside a description or
    // an argument nested under a different key must never authorize a command.
    private static func partialCommand(_ text: String) -> String? {
        guard text.first == "{" else { return nil }
        var stack = [Character]()
        var quoted = false, escape = false
        var lastFieldEnd: String.Index?
        for index in text.indices {
            let c = text[index]
            if escape { escape = false }
            else if quoted && c == "\\" { escape = true }
            else if c == "\"" { quoted.toggle() }
            else if !quoted {
                switch c {
                case "{": stack.append("}")
                case "[": stack.append("]")
                case "}", "]": guard stack.popLast() == c else { return nil }
                case "," where stack.count == 1: lastFieldEnd = index
                default: break
                }
            }
        }
        var candidates: [String] = []
        if !stack.isEmpty {
            var prefix = text
            if quoted {
                if escape { prefix.removeLast() }
                else if let range = prefix.range(of: #"\\u[0-9a-fA-F]{0,3}$"#, options: .regularExpression) {
                    prefix.removeSubrange(range)
                }
                prefix += "\""
            }
            candidates.append(prefix + String(stack.reversed()))
        }
        if let lastFieldEnd { candidates.append(String(text[..<lastFieldEnd]) + "}") }
        for candidate in candidates {
            guard let fields = try? JSONSerialization.jsonObject(with: Data(candidate.utf8)) as? [String: Any] else { continue }
            for key in commandKeys {
                if let value = commandValue(fields[key], partial: true) { return value }
            }
        }
        return nil
    }

    init(detail: String?, summary: String, engine: String, tool: String) {
        let title = summary.trimmingCharacters(in: .whitespacesAndNewlines)
        if tool == CliRequest.messageConfirmationTool {
            // Core supplies a complete plain-text review, including at the 4000-unit limit.
            // Never interpret message text as arguments, a patch or a clipped command.
            isMessageConfirmation = true
            raw = detail
            hasBody = detail?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false
            incomplete = !hasBody || title.isEmpty || (detail?.utf16.count ?? 0) > 4000
            return
        }
        let key = tool.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let shell = Self.isShell(key), editsFiles = Self.editsFiles(key)
        let text = detail ?? ""
        let body = text.trimmingCharacters(in: .whitespacesAndNewlines)
        let missing = body.isEmpty || body == "null"
        let clipped = text.utf16.count >= 3999
        var usesSummary = false
        let json = missing ? nil : try? JSONSerialization.jsonObject(with: Data(text.utf8))
        defer {
            let summaryLimit = engine == "claude" && key == "bash"
                ? summary.utf8.count >= 2045 || summary.utf16.count >= 1999
                : summary.utf16.count >= 2047
            if clipped || (usesSummary && summaryLimit) || json.map(Self.reachedLimit) == true {
                incomplete = true
            }
            var visible: [String] = [command, raw].compactMap { $0 }
            visible.append(contentsOf: notes)
            visible.append(contentsOf: fields)
            visible.append(contentsOf: grants)
            visible.append(contentsOf: operations)
            visible.append(contentsOf: diffs.map(\.path))
            if !title.isEmpty && !visible.contains(where: { $0.contains(title) }) {
                notes.insert(title, at: 0)
            }
        }

        if !missing { raw = text }
        if key == "write", let prefix = Self.writePrefix(text) {
            raw = (prefix.path.map { $0 + "\n\n" } ?? "") + prefix.text
            hasBody = true
            return
        }
        if shell, json == nil || (engine == "claude" && key == "bash command" && !(json is [String: Any])) {
            if let prefix = Self.partialCommand(String(text.drop(while: \.isWhitespace))) {
                command = prefix
                otherArguments = text
                raw = nil
                hasBody = true
                return
            }
            // A clipped object containing only a description has no command.
            // Plain shell groups and tests can also start with a brace or bracket.
            if body.range(of: #"^\{\s*""#, options: .regularExpression) != nil { return }
            if engine == "claude", key == "bash command", !missing {
                command = text
            } else if engine == "codex", key == "shell", !title.isEmpty,
                      !body.hasPrefix("{"), !body.hasPrefix("[") {
                command = summary
                usesSummary = true
                if !missing { notes = [text] }
            } else if engine == "claude", key == "bash", missing, !title.isEmpty {
                command = summary
                usesSummary = true
            } else { return }
            raw = nil
            hasBody = true
            incomplete = false
            return
        }
        if !shell && body.first != "{" && body.first != "[" {
            if editsFiles {
                guard !missing else { return }
                hasBody = TextDiff.looksLikePatch(text) || body.hasPrefix("*** ") || body.hasPrefix("--- ")
                guard !clipped, let patch = PermissionPatch(text) else { return }
                fileOperations = patch.operations
                fileCount = patch.paths.count
                diffs = patch.files
                raw = nil
            } else if key == "read" && (body == "Read file" || missing) {
                guard !title.isEmpty, !Self.reasonOnly(title), title != "Read file" else { return }
                raw = summary
                usesSummary = true
                if !missing { notes = [body] }
            } else {
                guard !missing, !Self.reasonOnly(body), body != tool else { return }
            }
            hasBody = true
            incomplete = false
            return
        }
        guard var args = json as? [String: Any], !args.isEmpty else {
            if editsFiles {
                hasBody = ["content", "new_string", "patch", "input", "diff", "edits", "changes"].contains { name in
                    body.range(of: "\"\(name)\"\\s*:\\s*(?:\"[^\"\\s]|\\[\\s*[^\\]]|\\{\\s*\")", options: .regularExpression) != nil
                }
            }
            return
        }
        if shell {
            guard let field = Self.commandKeys.first(where: { Self.commandValue(args[$0], partial: false) != nil }) else { return }
            command = Self.commandValue(args.removeValue(forKey: field), partial: false)
        } else if editsFiles {
            // Never consume only the first operation when multiple edit
            // representations were supplied in the same payload.
            let sources = ["patch", "input", "diff", "changes", "edits", "new_string", "content"]
            if sources.filter({ args[$0] != nil }).count > 1 {
                hasBody = true
                return
            }
            if let patchKey = ["patch", "input", "diff"].first(where: { args[$0] is String }),
               let patchText = args[patchKey] as? String {
                hasBody = !patchText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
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
                let edits = CliToolEdits.permissionEdits(tool: tool, detail: text)
                hasBody = !edits.isEmpty || ["edits", "new_string", "content"].contains { args[$0] != nil }
                guard !clipped, !edits.isEmpty, edits.allSatisfy({ !$0.path.isEmpty }) else { return }
                if let entries = args["edits"] {
                    guard let entries = entries as? [[String: Any]], entries.count == edits.count else { return }
                    let extras = entries.map { $0.filter { !["old_string", "new_string"].contains($0.key) } }
                    if extras.allSatisfy(\.isEmpty) { args.removeValue(forKey: "edits") }
                    else { args["edits"] = extras }
                }
                var files: [DiffFile] = []
                for edit in edits {
                    guard let after = edit.after else { return }
                    let before = edit.before ?? ""
                    let file = TextDiff.diffFile(path: edit.path, before: before, after: after)
                    if file.added == 0 && file.removed == 0 && !before.utf8.elementsEqual(after.utf8) {
                        fields.append(edit.path + "：只改了换行格式")
                    } else { files.append(file) }
                }
                let consumed = Set(["file_path", "path", "old_string", "new_string", "content"])
                args = args.filter { !consumed.contains($0.key) }
                diffs = files
                fileCount = Set(edits.map(\.path)).count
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
            let directoryKey = args["cwd"] == nil ? "Cwd" : "cwd"
            if let path = args[directoryKey] as? String {
                args.removeValue(forKey: directoryKey)
                if !path.isEmpty { originalDirectory = path; directory = Self.shortPath(path) }
            }
            for key in ["description", "reason"] {
                if let note = args[key] as? String {
                    args.removeValue(forKey: key)
                    if !note.isEmpty && !notes.contains(note) { notes.append(note) }
                }
            }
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
