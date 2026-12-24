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

    public func canAllow(inConversation: Bool, always: Bool = false) -> Bool {
        !incomplete || (inConversation && !always && raw != nil)
    }

    init(detail: String?, summary: String, shell: Bool, editsFiles: Bool, tool: String) {
        guard let detail, !detail.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        raw = detail
        if tool.lowercased() == "write", let prefix = Self.writePrefix(detail) {
            raw = (prefix.path.map { $0 + "\n\n" } ?? "") + prefix.text
            return
        }
        guard detail.utf16.count < 4000, !detail.hasSuffix("…") else { return }
        let first = detail.drop(while: \.isWhitespace).first
        if first != "{" && first != "[" {
            if shell {
                let preview = summary.trimmingCharacters(in: .whitespacesAndNewlines)
                guard preview.isEmpty || detail.contains(preview) else { return }
                command = detail
                raw = nil
            } else if editsFiles {
                guard let files = CliToolEdits.permissionDiffs(tool: tool, detail: detail, fullPreview: true) else { return }
                diffs = files
                raw = nil
            }
            incomplete = false
            return
        }
        guard var args = (try? JSONSerialization.jsonObject(with: Data(detail.utf8))) as? [String: Any],
              !args.isEmpty else { return }
        if shell {
            let key = args["command"] == nil ? "cmd" : "command"
            let value = args.removeValue(forKey: key)
            if let string = value as? String {
                guard !string.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
                command = string
            } else if let argv = value as? [String], let executable = argv.first, !executable.isEmpty {
                command = argv.map(Self.quoted).joined(separator: " ")
            } else { return }
        } else if editsFiles {
            diffs = CliToolEdits.permissionDiffs(tool: tool, detail: detail, fullPreview: true) ?? []
            guard !diffs.isEmpty || (args["changes"] as? [String: Any])?.isEmpty == false else { return }
        }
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
                if !path.isEmpty { directory = Self.shortPath(path) }
            }
            for key in ["description", "reason"] {
                if let note = args[key] as? String {
                    args.removeValue(forKey: key)
                    if !note.isEmpty && !notes.contains(note) { notes.append(note) }
                }
            }
        }
        if shell {
            let extra = args
            if !extra.isEmpty, let data = try? JSONSerialization.data(withJSONObject: extra,
                                              options: [.sortedKeys, .prettyPrinted, .withoutEscapingSlashes]) {
                otherArguments = String(decoding: data, as: UTF8.self)
            }
        } else if diffs.isEmpty {
            fields = Self.rows(args, grant: false)
        }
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
