import Foundation

/// One live decision. Keep the board's original fields for its persisted snooze signature.
/// Display strings may change independently of that signature.
public struct WaitingItem: Identifiable, Hashable, Sendable {
    public let board: CliBoardWaitingItem
    public let request: CliRequest?
    public let approval: Approval?
    public let line: String
    public var id: String { board.id }

    private static func clean(_ value: String?) -> String? {
        guard let value else { return nil }
        let text = value.trimmingCharacters(in: .whitespacesAndNewlines)
        return text.isEmpty ? nil : text
    }

    private static func singleLine(_ value: String) -> String {
        value.split(whereSeparator: \.isNewline).joined(separator: " ")
    }

    // Match board.ts clipNote, including the UTF-16 limit.
    private static func clip(_ value: String) -> String {
        guard value.utf16.count > 1000 else { return value }
        var units = value.utf16.prefix(999)
        if let last = units.last, (0xD800...0xDBFF).contains(last) { units = units.dropLast() }
        return String(decoding: units, as: UTF16.self).trimmingCharacters(in: .whitespacesAndNewlines) + "…"
    }

    public init(_ value: CliRequest) {
        request = value
        approval = nil
        let tool = Self.clean(value.tool)
        let summary = Self.clean(value.summary)
        let first = value.questions?.first
        let question = first?.question
        let options = first?.options.map(\.label).filter { !$0.isEmpty } ?? []
        let text: String
        let preview: String
        switch value.kind {
        case .permission:
            if let tool, !tool.hasPrefix("nexbot:") {
                text = tool + (summary.map { "：" + $0 } ?? "")
            } else {
                text = summary ?? tool ?? "等待审批"
            }
            preview = value.permissionPreview
        case .question:
            text = Self.clean(question) ?? summary ?? "等待你的回复"
            preview = text
        case .secretFill, .secretReveal:
            text = summary ?? (value.kind == .secretReveal ? "密钥查看请求" : "密钥填写请求")
            preview = "要用到密钥：" + (Self.clean(value.secret?.scene) ?? text)
        }
        board = .init(id: "request:" + value.id, sessionKey: value.key, kind: .request,
                      text: Self.clip(text), since: value.createdAt, requestId: value.id,
                      requestKind: value.kind, tool: tool, question: question, options: options,
                      singleChoice: value.questions?.count == 1 && first?.multiSelect == false)
        line = Self.singleLine(preview)
    }

    public init?(_ view: CliAttentionView) {
        switch view.phase {
        case .error:
            let reason = Self.clean(view.error) ?? "上一轮执行出错"
            board = .init(id: "error:" + view.key, sessionKey: view.key, kind: .error,
                          text: Self.clip(reason), since: view.since)
            line = "出错了：" + String(reason.prefix(while: { !$0.isNewline }))
        case .decide:
            guard let dispatch = view.dispatch, dispatch.status == .needsUser else { return nil }
            let text = Self.clean(dispatch.question) ?? Self.clean(dispatch.title) ?? "待你决定"
            board = .init(id: "decide:" + dispatch.id, sessionKey: view.key, kind: .decide,
                          text: Self.clip(text), since: view.since, dispatchId: dispatch.id)
            line = Self.singleLine(text)
        default: return nil
        }
        request = nil
        approval = nil
    }

    public init(_ value: Approval) {
        request = nil
        approval = value
        let title = Self.clean(value.rememberLabel) ?? Self.clean(value.title) ?? "审批操作"
        line = Self.singleLine(title.hasPrefix("要") ? title : "要" + title)
        // Core's state projection exposes expires_at but omits created_at.
        // runtime.ts issues these approvals with a fixed 24-hour lifetime.
        let issued = value.row.int("created_at") ?? value.row.int("expires_at").map { max(0, $0) - 86_400_000 } ?? 0
        board = .init(id: "approval:" + value.id, sessionKey: value.botID, kind: .request,
                      text: line, since: issued, requestId: value.id, tool: value.toolName,
                      options: [value.argumentHash])
    }
}

public struct WaitingQueue: Equatable, Sendable {
    public let items: [WaitingItem]
    public let later: [WaitingItem]

    public init(requests: CliRequestStore, attention: CliAttentionSnapshot?, approvals: [Approval],
                snoozed: [String: CliBoardWaitingSnooze.Entry], now: Int) {
        var all = requests.pendingViews(now: now).filter { $0.expiresAt > now }.map(WaitingItem.init)
        if let attention { all += attention.byKey.values.compactMap(WaitingItem.init) }
        all += approvals.filter { ($0.row.int("expires_at") ?? Int.max) > now }.map(WaitingItem.init)
        var seen = Set<String>()
        var visible: [WaitingItem] = []
        var deferred: [WaitingItem] = []
        for item in all.sorted(by: { ($0.board.since, $0.id) < ($1.board.since, $1.id) })
            where seen.insert(item.id).inserted {
            if CliBoardWaitingSnooze.isSnoozed(item.board, in: snoozed, now: now) {
                deferred.append(item)
            } else {
                visible.append(item)
            }
        }
        items = visible
        later = deferred
    }

    public func first(keeping id: String?) -> WaitingItem? {
        items.first { $0.id == id } ?? items.first
    }
}

public extension CliRequest {
    private var toolKey: String { tool.lowercased().trimmingCharacters(in: .whitespacesAndNewlines) }
    private var shell: Bool {
        ["bash", "shell", "exec", "terminal", "command", "powershell", "run_command",
         "device.exec", "shell_command", "exec_command", "run_shell_command", "commandexecution"].contains(toolKey)
    }
    private var editsFiles: Bool {
        ["edit", "write", "patch", "replace", "filechange"].contains(where: toolKey.contains)
            && !toolKey.hasPrefix("mcp") && !toolKey.hasPrefix("connector.")
    }
    private var arguments: [String: Any]? {
        guard let detail else { return nil }
        return (try? JSONSerialization.jsonObject(with: Data(detail.utf8))) as? [String: Any]
    }

    var permissionPreview: String {
        let summary = summary.trimmingCharacters(in: .whitespacesAndNewlines)
        if shell {
            let args = arguments
            let raw = args?["command"] ?? args?["cmd"]
            let command = raw as? String ?? (raw as? [String])?.joined(separator: " ")
            return "要运行 " + (command ?? (summary.isEmpty ? detail ?? tool : summary))
        }
        if editsFiles {
            let args = arguments
            let changed = (args?["changes"] as? [String: Any])?.keys.sorted().first
            let target = (args?["file_path"] ?? args?["path"] ?? args?["filePath"]) as? String
            let path = target ?? changed ?? CliToolEdits.permissionDiffs(tool: tool, detail: detail)?.first?.path ?? summary
            return "要修改 " + (path.split(whereSeparator: { $0 == "/" || $0 == "\\" }).last.map(String.init) ?? "文件")
        }
        return "要使用 " + (tool.isEmpty ? summary : tool)
    }

    var permissionHeading: String { shell ? "要运行这条命令" : permissionPreview }

    /// Never approve a preview, truncated payload or incomplete JSON. Keep cwd, reason
    /// and all other arguments visible when the command isn't the sole field.
    var fullPermissionDetail: String? {
        guard kind == .permission, let detail, !detail.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              detail.utf16.count < 4000, !detail.hasSuffix("…") else { return nil }
        if detail.drop(while: \.isWhitespace).first == "{" {
            guard let args = arguments, !args.isEmpty else { return nil }
            if shell {
                let raw = args["command"] ?? args["cmd"]
                if let command = raw as? String {
                    guard !command.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return nil }
                    if args.count == 1 { return command }
                } else if (raw as? [String])?.isEmpty != false { return nil }
            }
            if editsFiles, CliToolEdits.toolEdits(name: tool, input: detail) == nil,
               (args["changes"] as? [String: Any])?.isEmpty != false { return nil }
        } else if shell {
            // A screen prompt can contain just a reason in detail. It isn't a command.
            let preview = summary.trimmingCharacters(in: .whitespacesAndNewlines)
            if !preview.isEmpty && !detail.contains(preview) { return nil }
        } else if editsFiles && CliToolEdits.toolEdits(name: tool, input: detail) == nil {
            return nil
        }
        return detail
    }
}


/// Remote pushes can predate request IDs. Match the existing sanitized preview
/// only within the addressed session. An unrelated reply must open the session.
public struct WaitingNotification: Equatable, Sendable {
    public let key: String?
    public let botID: String?
    public let requestID: String?
    public let preview: String?
    public let token = UUID()

    public init(key: String?, botID: String?, requestID: String? = nil, preview: String? = nil) {
        self.key = key
        self.botID = botID
        self.requestID = requestID
        self.preview = preview
    }

    public func match(in items: [WaitingItem]) -> WaitingItem? {
        items.first { item in
            if let key {
                guard let request = item.request, request.key == key else { return false }
                if let requestID { return request.id == requestID }
                guard let preview, let original = request.mobilePreview else { return true }
                let line = original.split(whereSeparator: \.isWhitespace).joined(separator: " ")
                return preview == line || (preview.hasSuffix("…") && line.hasPrefix(preview.dropLast()))
            }
            return botID != nil && item.approval?.botID == botID
        }
    }
}
