import Foundation

/// One live decision. Keep the board's original fields for its persisted snooze signature.
/// Display strings may change independently of that signature.
public struct WaitingItem: Identifiable, Hashable, Sendable {
    public let board: CliBoardWaitingItem
    public let request: CliRequest?
    public let approval: Approval?
    public let line: String
    /// Keep the identity shown on a waiting card even when its live attention
    /// disappears while an answer is in flight.
    public private(set) var dispatchBotID: String?
    public private(set) var dispatchTitle: String?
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

    public var canHandleInline: Bool {
        approval != nil || board.decision != nil || request?.kind == .permission || request?.kind == .question
    }

    public init?(_ view: CliAttentionView) {
        self.init(view, waitingSession: nil)
    }

    public init?(_ view: CliAttentionView, waitingSession: CliSession?) {
        switch view.phase {
        case .needsYou:
            guard let session = waitingSession, session.key == view.key, session.state == .waiting else { return nil }
            let reason = Self.clip(Self.clean(session.waitingFor) ?? "等待你的回复")
            board = .init(id: "waiting:" + view.key, sessionKey: view.key, kind: .request,
                          text: reason, since: view.since)
            line = Self.singleLine(reason)
        case .error:
            let reason = Self.clean(view.error) ?? "上一轮执行出错"
            board = .init(id: "error:" + view.key, sessionKey: view.key, kind: .error,
                          text: Self.clip(reason), since: view.since)
            line = "出错了：" + String(reason.prefix(while: { !$0.isNewline }))
        case .decide:
            guard let dispatch = view.dispatch, dispatch.status == .needsUser else { return nil }
            dispatchBotID = dispatch.botId
            dispatchTitle = Self.clean(dispatch.title)
            let text = Self.clean(dispatch.question) ?? Self.clean(dispatch.title) ?? "待你决定"
            board = .init(id: "decide:" + dispatch.id, sessionKey: view.key, kind: .decide,
                          text: Self.clip(text), since: view.since, dispatchId: dispatch.id,
                          questionId: dispatch.questionId, decisionOptions: dispatch.options)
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

    public static func next(after item: WaitingItem, in items: [WaitingItem]) -> WaitingItem? {
        items.first { $0.id != item.id && $0.canHandleInline }
    }

    public static func agentItems(sessions: [CliSession], workbench: [CliSessionKey: CliWorkbenchMeta] = [:],
                                  deleted: Set<CliSessionKey> = [], requests: CliRequestStore,
                                  attention: CliAttentionSnapshot?, now: Int,
                                  makeItem: (CliRequest) -> WaitingItem = WaitingItem.init) -> [WaitingItem] {
        var eligible: [CliSessionKey: CliSession] = [:]
        for session in sessions where session.online && !session.hidden && !session.archived {
            let meta = workbench[session.key]
            guard meta?.archived != true, meta?.deleted != true, !deleted.contains(session.key) else { continue }
            eligible[session.key] = session
        }
        let pending = requests.pendingViews(now: now).filter { eligible[$0.key] != nil && $0.expiresAt > now }
        var items = pending.map(makeItem)
        let withCard = Set(pending.map(\.key))
        if let attention {
            for view in attention.byKey.values {
                guard let session = eligible[view.key], view.phase != .needsYou || !withCard.contains(view.key),
                      let item = WaitingItem(view, waitingSession: session) else { continue }
                items.append(item)
            }
        }
        return items
    }

    public init(agents: [WaitingItem], approvals: [Approval],
                snoozed: [String: CliBoardWaitingSnooze.Entry], now: Int) {
        var all = agents.filter { ($0.request?.expiresAt ?? Int.max) > now }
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
    private var shell: Bool { PermissionContent.isShell(toolKey) }
    private var editsFiles: Bool { PermissionContent.editsFiles(toolKey) }
    private var arguments: [String: Any]? {
        guard let detail else { return nil }
        return (try? JSONSerialization.jsonObject(with: Data(detail.utf8))) as? [String: Any]
    }

    var permissionPreview: String {
        if isMessageConfirmation {
            return summary.isEmpty ? Self.messageConfirmationTitle : "\(Self.messageConfirmationTitle) · \(summary)"
        }
        if editsFiles, let preview = permissionContent.filePreview { return preview }
        return singleActionPreview
    }

    private var singleActionPreview: String {
        let summary = summary.trimmingCharacters(in: .whitespacesAndNewlines)
        if shell {
            let content = permissionContent
            if let command = content.command { return "要运行 " + command }
            return summary.isEmpty ? "要使用 " + tool : summary
        }
        if editsFiles {
            let args = arguments
            let changed = (args?["changes"] as? [String: Any])?.keys.sorted().first
            let target = (args?["file_path"] ?? args?["path"] ?? args?["filePath"]) as? String
            let prefix = args == nil && toolKey == "write" ? detail.flatMap { PermissionContent.writePrefix($0)?.path } : nil
            let path = target ?? changed ?? prefix ?? CliToolEdits.permissionDiffs(tool: tool, detail: detail)?.first?.path ?? summary
            return "要修改 " + (path.split(whereSeparator: { $0 == "/" || $0 == "\\" }).last.map(String.init) ?? "文件")
        }
        return "要使用 " + (tool.isEmpty ? summary : tool)
    }

    var permissionHeading: String { permissionHeading(content: permissionContent) }

    /// The board must show the exact message, including leading and trailing whitespace.
    var permissionDetail: String? {
        guard let detail else { return nil }
        if isMessageConfirmation { return detail }
        let text = detail.trimmingCharacters(in: .whitespacesAndNewlines)
        return text.isEmpty ? nil : text
    }

    func permissionHeading(content: PermissionContent) -> String {
        if isMessageConfirmation { return Self.messageConfirmationTitle }
        return shell ? "要运行这条命令" : content.fileHeading ?? singleActionPreview
    }

    var permissionContent: PermissionContent {
        let parts = key.split(separator: ":", maxSplits: 2, omittingEmptySubsequences: false)
        return PermissionContent(detail: detail, summary: summary, engine: parts.count == 3 ? String(parts[1]) : "", tool: tool)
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
        let candidates = items.filter { item in
            if let key {
                guard let request = item.request, request.key == key else { return false }
                if let requestID { return request.id == requestID }
                guard let preview else { return true }
                guard let original = request.mobilePreview, !preview.isEmpty else { return false }
                let line = original.split(whereSeparator: \.isWhitespace).joined(separator: " ")
                return preview == line || (preview.hasSuffix("…") && line.hasPrefix(preview.dropLast()))
            }
            guard let botID, let approval = item.approval, approval.botID == botID else { return false }
            return requestID == nil || requestID == approval.id
        }
        return candidates.count == 1 ? candidates.first : nil
    }
}

/// A deferred or expired permission must not displace a secret in the same session.
public struct WaitingSessionCards {
    public let secrets: [CliRequestRecord]
    public let modal: [CliRequestRecord]

    public init(_ records: [CliRequestRecord], snoozed: [String: CliBoardWaitingSnooze.Entry], now: Int,
                makeItem: (CliRequest) -> WaitingItem = WaitingItem.init) {
        let live = records.filter {
            !$0.closed && !$0.dismissed && $0.view.expiresAt > now &&
                (snoozed["request:" + $0.id] == nil ||
                 !CliBoardWaitingSnooze.isSnoozed(makeItem($0.view).board, in: snoozed, now: now))
        }
        secrets = live.filter { $0.view.kind == .secretFill || $0.view.kind == .secretReveal }
        modal = live.filter { $0.view.kind == .permission || $0.view.kind == .question }
    }

    public func selected(_ id: String?) -> CliRequestRecord? {
        modal.first { $0.id == id } ?? modal.first
    }
}
