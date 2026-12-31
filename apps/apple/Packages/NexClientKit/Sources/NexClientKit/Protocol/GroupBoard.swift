import Foundation

/// Scope for group shared board reads and writes (`POST /api/groups/board/*`).
public enum GroupBoardScope: String, Codable, Hashable, Sendable {
    case group
    case work
}

/// Entry kinds supported by the group shared board, ordered to match the web UI.
public enum GroupBoardKind: String, Codable, CaseIterable, Hashable, Sendable {
    case task
    case decision
    case finding
    case blocker
}

/// Lifecycle states of a board entry.
public enum GroupBoardStatus: String, Codable, CaseIterable, Hashable, Sendable {
    case open
    case claimed
    case done
    case dismissed
    case superseded

    public var isActive: Bool {
        self == .open || self == .claimed
    }

    public var isClosed: Bool {
        !isActive
    }
}

/// Terminal statuses accepted by `action: "resolve"`.
public enum GroupBoardResolveStatus: String, Codable, Hashable, Sendable {
    case done
    case dismissed
}

/// Work status is independent of the states of the entries on its board.
public enum GroupWorkStatus: String, Decodable, Hashable, Sendable {
    case active, waiting, idle, completed, archived

    /// Core alone marks a work idle. The owner can resume it by selecting active.
    public static let ownerChoices: [Self] = [.active, .waiting, .completed, .archived]
}

/// Board scope selector. Keeps `workId` absent for `.group` so Core never sees a mismatched pair.
public enum GroupBoardTarget: Hashable, Sendable {
    case group
    case work(String)

    public var scope: GroupBoardScope {
        switch self {
        case .group: .group
        case .work: .work
        }
    }

    public var workID: String? {
        switch self {
        case .group:
            return nil
        case .work(let id):
            let trimmed = id.trimmingCharacters(in: .whitespacesAndNewlines)
            return trimmed.isEmpty ? nil : trimmed
        }
    }

    public func scopeFields(groupID: String) -> [String: JSONValue] {
        if let workID {
            return [
                "groupId": .string(groupID),
                "scope": .string(GroupBoardScope.work.rawValue),
                "workId": .string(workID),
            ]
        }
        return [
            "groupId": .string(groupID),
            "scope": .string(GroupBoardScope.group.rawValue),
        ]
    }
}

/// Localized copy for the group status board, aligned with `src/personal/group-board-i18n.ts`.
public struct GroupBoardLabels: Sendable, Equatable {
    public let title: String
    public let openBoard: String
    public let closeBoard: String
    public let groupScope: String
    public let scopeLabel: String
    public let includeClosed: String
    public let showClosed: String
    public let refresh: String
    public let add: String
    public let addEntry: String
    public let kindLabel: String
    public let summaryLabel: String
    public let summaryPlaceholder: String
    public let createSubmit: String
    public let creating: String
    public let save: String
    public let saving: String
    public let cancel: String
    public let complete: String
    public let dismiss: String
    public let edit: String
    public let delete: String
    public let confirmDelete: String
    public let retry: String
    public let backToGroup: String
    public let dismissError: String
    public let loading: String
    public let emptyActive: String
    public let emptyWork: String
    public let emptyAll: String
    public let worksSection: String
    public let archivedReadOnly: String
    public let unsupported: String
    public let loadFailed: String
    public let writeFailed: String
    public let conflictRefreshed: String
    public let notFoundRefreshed: String
    public let entryUpdatedNotice: String
    public let useLatestContent: String
    public let summaryRequired: String
    public let ownerName: String
    public let unknownAuthor: String
    public let leaseExpiringSoon: String
    public let leaseExpired: String
    public let refMessage: String
    public let refEntry: String
    public let refUrl: String
    public let justNow: String
    public let isEnglish: Bool

    public let kindTask: String
    public let kindDecision: String
    public let kindFinding: String
    public let kindBlocker: String

    public let statusOpen: String
    public let statusClaimed: String
    public let statusDone: String
    public let statusDismissed: String
    public let statusSuperseded: String

    public func panelLabel(groupName: String?) -> String {
        let name = groupName?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if isEnglish {
            return name.isEmpty ? "Group status board" : "\(name) status board"
        }
        return name.isEmpty ? "群状态板" : "\(name) 状态板"
    }

    public func workOptionFallback(_ id: String) -> String {
        let prefix = String(id.prefix(8))
        return isEnglish ? "Work \(prefix)" : "工作 \(prefix)"
    }

    public var workStatusLabel: String { isEnglish ? "Work status" : "工作状态" }
    public var continueWork: String { isEnglish ? "Continue in chat" : "在群聊中继续" }
    public var workUpdateFailed: String { isEnglish ? "Work status update failed" : "更新工作状态失败" }
    public var workUnsupported: String { isEnglish ? "This Core cannot update work status." : "当前 Core 版本不支持修改工作状态" }

    public func workStatus(_ value: GroupWorkStatus) -> String {
        switch value {
        case .active: isEnglish ? "Active" : "活跃"
        case .waiting: isEnglish ? "Waiting" : "等待"
        case .idle: isEnglish ? "Idle" : "闲置"
        case .completed: isEnglish ? "Completed" : "已完成"
        case .archived: isEnglish ? "Archived" : "已归档"
        }
    }

    public func summaryTooLong(_ max: Int) -> String {
        isEnglish ? "At most \(max) characters" : "最多 \(max) 个字符"
    }

    public func claimedBy(_ name: String) -> String {
        isEnglish ? "Claimed by \(name)" : "\(name) 认领"
    }

    public func leaseMinutesLeft(_ minutes: Int) -> String {
        isEnglish ? "\(minutes)m left" : "剩余 \(minutes) 分钟"
    }

    public func minutesAgo(_ minutes: Int) -> String {
        isEnglish ? "\(minutes)m ago" : "\(minutes) 分钟前"
    }

    public func hoursAgo(_ hours: Int) -> String {
        isEnglish ? "\(hours)h ago" : "\(hours) 小时前"
    }

    public func kind(_ value: GroupBoardKind) -> String {
        switch value {
        case .task: kindTask
        case .decision: kindDecision
        case .finding: kindFinding
        case .blocker: kindBlocker
        }
    }

    public func status(_ value: GroupBoardStatus) -> String {
        switch value {
        case .open: statusOpen
        case .claimed: statusClaimed
        case .done: statusDone
        case .dismissed: statusDismissed
        case .superseded: statusSuperseded
        }
    }

    public static let zh = GroupBoardLabels(
        title: "状态板",
        openBoard: "打开状态板",
        closeBoard: "收起状态板",
        groupScope: "群状态板",
        scopeLabel: "状态板范围",
        includeClosed: "已结束",
        showClosed: "查看已结束",
        refresh: "刷新",
        add: "新建",
        addEntry: "新建记录",
        kindLabel: "类型",
        summaryLabel: "摘要",
        summaryPlaceholder: "记录结论、发现、任务或阻塞…",
        createSubmit: "添加",
        creating: "添加中…",
        save: "保存",
        saving: "保存中…",
        cancel: "取消",
        complete: "完成",
        dismiss: "忽略",
        edit: "修改",
        delete: "删除",
        confirmDelete: "确认删除",
        retry: "重试",
        backToGroup: "返回群状态板",
        dismissError: "关闭错误",
        loading: "正在加载…",
        emptyActive: "暂无进行中的记录",
        emptyWork: "这项工作暂无进行中的记录",
        emptyAll: "状态板还是空的",
        worksSection: "关联工作",
        archivedReadOnly: "群已归档，状态板仅供查看",
        unsupported: "当前 Core 版本暂不支持状态板",
        loadFailed: "读取状态板失败",
        writeFailed: "更新状态板失败",
        conflictRefreshed: "状态板已有更新，已自动刷新",
        notFoundRefreshed: "这条记录已不存在，已自动刷新",
        entryUpdatedNotice: "此记录已更新",
        useLatestContent: "载入最新内容",
        summaryRequired: "请输入内容",
        ownerName: "我",
        unknownAuthor: "已离群成员",
        leaseExpiringSoon: "即将到期",
        leaseExpired: "租约已到期",
        refMessage: "引用消息",
        refEntry: "关联记录",
        refUrl: "链接",
        justNow: "刚刚",
        isEnglish: false,
        kindTask: "任务",
        kindDecision: "决议",
        kindFinding: "发现",
        kindBlocker: "阻塞",
        statusOpen: "待处理",
        statusClaimed: "进行中",
        statusDone: "已完成",
        statusDismissed: "已忽略",
        statusSuperseded: "已替代"
    )

    public static let en = GroupBoardLabels(
        title: "Status board",
        openBoard: "Open status board",
        closeBoard: "Close status board",
        groupScope: "Group board",
        scopeLabel: "Board scope",
        includeClosed: "Closed",
        showClosed: "Show closed",
        refresh: "Refresh",
        add: "New",
        addEntry: "New entry",
        kindLabel: "Kind",
        summaryLabel: "Summary",
        summaryPlaceholder: "Record a decision, finding, task, or blocker…",
        createSubmit: "Add",
        creating: "Adding…",
        save: "Save",
        saving: "Saving…",
        cancel: "Cancel",
        complete: "Done",
        dismiss: "Dismiss",
        edit: "Edit",
        delete: "Delete",
        confirmDelete: "Confirm delete",
        retry: "Retry",
        backToGroup: "Back to group board",
        dismissError: "Dismiss error",
        loading: "Loading…",
        emptyActive: "No active entries",
        emptyWork: "No active entries for this work",
        emptyAll: "Board is empty",
        worksSection: "Linked works",
        archivedReadOnly: "Group is archived. Board is read-only.",
        unsupported: "This Core version does not support status boards yet.",
        loadFailed: "Could not load status board",
        writeFailed: "Could not update status board",
        conflictRefreshed: "Board changed elsewhere. Refreshed.",
        notFoundRefreshed: "Entry no longer exists. Refreshed.",
        entryUpdatedNotice: "Entry changed elsewhere",
        useLatestContent: "Load latest",
        summaryRequired: "Enter a summary",
        ownerName: "Me",
        unknownAuthor: "Former member",
        leaseExpiringSoon: "Expiring soon",
        leaseExpired: "Lease expired",
        refMessage: "Message",
        refEntry: "Entry",
        refUrl: "Link",
        justNow: "Just now",
        isEnglish: true,
        kindTask: "Task",
        kindDecision: "Decision",
        kindFinding: "Finding",
        kindBlocker: "Blocker",
        statusOpen: "Open",
        statusClaimed: "Claimed",
        statusDone: "Done",
        statusDismissed: "Dismissed",
        statusSuperseded: "Superseded"
    )

    public static func forLanguage(_ identifier: String?) -> GroupBoardLabels {
        guard let identifier else { return .zh }
        let normalized = identifier.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if normalized == "en" || normalized.hasPrefix("en-") || normalized.hasPrefix("en_") {
            return .en
        }
        return .zh
    }
}

/// Optional provenance or link attached to a board entry.
public struct GroupBoardRef: Codable, Hashable, Sendable {
    public let kind: String
    public let id: String

    public init(kind: String, id: String) {
        self.kind = kind
        self.id = id
    }

    private enum CodingKeys: String, CodingKey {
        case kind, id
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let kind = try c.decode(String.self, forKey: .kind).trimmingCharacters(in: .whitespacesAndNewlines)
        let id = try c.decode(String.self, forKey: .id).trimmingCharacters(in: .whitespacesAndNewlines)
        guard !kind.isEmpty, !id.isEmpty else {
            throw DecodingError.dataCorruptedError(forKey: .id, in: c, debugDescription: "Empty board ref")
        }
        self.kind = kind
        self.id = id
    }

    public var externalURL: URL? {
        guard kind == "url" else { return nil }
        return GroupBoard.safeExternalURL(id)
    }

    public func displayLabel(labels: GroupBoardLabels = .zh) -> String {
        switch kind {
        case "message": return labels.refMessage
        case "entry": return labels.refEntry
        case "url":
            if let host = externalURL?.host, !host.isEmpty { return host }
            return labels.refUrl
        default: return kind
        }
    }
}

/// One linked work thread returned alongside the group board for scope selection.
public struct GroupBoardWork: Decodable, Identifiable, Hashable, Sendable {
    public let id: String
    public let title: String
    public let goal: String
    public internal(set) var status: GroupWorkStatus?
    public let updatedAt: Double?

    public init(id: String, title: String, goal: String = "", status: GroupWorkStatus? = nil, updatedAt: Double? = nil) {
        self.id = id
        self.title = title
        self.goal = goal
        self.status = status
        self.updatedAt = updatedAt
    }

    private enum CodingKeys: String, CodingKey {
        case id, title, goal, status, updatedAt
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let id = try c.decode(String.self, forKey: .id).trimmingCharacters(in: .whitespacesAndNewlines)
        guard !id.isEmpty else {
            throw DecodingError.dataCorruptedError(forKey: .id, in: c, debugDescription: "Empty work id")
        }
        self.id = id
        self.title = (try? c.decode(String.self, forKey: .title)) ?? ""
        self.goal = (try? c.decode(String.self, forKey: .goal)) ?? ""
        // Legacy work IDs are conversation roots. Never offer them for explicit routing.
        self.status = try? c.decode(GroupWorkStatus.self, forKey: .status)
        self.updatedAt = try? c.decode(Double.self, forKey: .updatedAt)
    }

    public func optionTitle(labels: GroupBoardLabels = .zh) -> String {
        let name = displayTitle(labels: labels)
        guard let status else { return name }
        return "\(labels.workStatus(status)) · \(name)"
    }

    public func displayTitle(labels: GroupBoardLabels = .zh) -> String {
        let cleaned = title
            .replacingOccurrences(of: #"[*_`#>]+"#, with: "", options: .regularExpression)
            .replacingOccurrences(of: #"\s+"#, with: " ", options: .regularExpression)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if !cleaned.isEmpty { return cleaned }
        let trimmed = title.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? labels.workOptionFallback(id) : trimmed
    }
}

/// A choice belongs to one composer and, once queued, to one message receipt.
/// A delayed acknowledgement must never consume a newer choice, even for the same work.
public struct GroupWorkSelection: Sendable {
    private var groupID = ""
    private var work: GroupBoardWork?
    private var clientID: String?
    private var sending = false

    public init() {}

    public mutating func select(_ work: GroupBoardWork, groupID: String) {
        self = Self()
        guard work.status != nil, !work.id.isEmpty, !groupID.isEmpty else { return }
        self.groupID = groupID
        self.work = work
    }

    public func next(in groupID: String) -> GroupBoardWork? {
        self.groupID == groupID && !sending ? work : nil
    }

    /// Called only after draft validation. The outgoing queue keeps the entire body for retry.
    public mutating func reserve(in fields: inout Row) -> GroupBoardWork? {
        guard fields["discuss"] == nil, case .string(let group) = fields["groupId"],
              case .string(let id) = fields["clientId"], !id.isEmpty, let work = next(in: group) else { return nil }
        fields["workId"] = .string(work.id)
        clientID = id
        sending = true
        return work
    }

    public mutating func setSending(_ sending: Bool, clientID: String) {
        if self.clientID == clientID { self.sending = sending }
    }

    public mutating func acknowledge(clientID: String) {
        if self.clientID == clientID { self = Self() }
    }
}

/// One item on a group or work shared board.
/// Unknown future kinds or statuses remain intact in `rawKind`/`rawStatus` so decoding never blanks the board.
public struct GroupBoardEntry: Decodable, Identifiable, Hashable, Sendable {
    public let id: String
    public let rawKind: String
    public let summary: String
    public let rawStatus: String
    public let authorId: String
    public let assigneeId: String?
    public let version: Int
    public let updatedSeq: Int
    public let updatedAt: Double
    public let leaseUntil: Double?
    public let refs: [GroupBoardRef]

    public var kind: GroupBoardKind? { GroupBoardKind(rawValue: rawKind) }
    public var status: GroupBoardStatus? { GroupBoardStatus(rawValue: rawStatus) }
    public var isActive: Bool { status?.isActive == true }
    public var isClosed: Bool { status?.isClosed == true }
    public var canClaim: Bool { kind == .task && status == .open }
    public var canRenewAsOwner: Bool { status == .claimed && assigneeId == GroupBoard.ownerID }
    public var updatedDate: Date? { updatedAt > 0 ? Date(timeIntervalSince1970: updatedAt / 1000) : nil }
    public var leaseDate: Date? { leaseUntil.flatMap { $0 > 0 ? Date(timeIntervalSince1970: $0 / 1000) : nil } }

    public func kindLabel(labels: GroupBoardLabels = .zh) -> String {
        kind.map(labels.kind) ?? rawKind
    }

    public func statusLabel(labels: GroupBoardLabels = .zh) -> String {
        status.map(labels.status) ?? rawStatus
    }

    public init(
        id: String,
        kind: GroupBoardKind,
        summary: String,
        status: GroupBoardStatus,
        authorId: String,
        assigneeId: String? = nil,
        version: Int,
        updatedSeq: Int,
        updatedAt: Double,
        leaseUntil: Double? = nil,
        refs: [GroupBoardRef] = []
    ) {
        self.id = id
        self.rawKind = kind.rawValue
        self.summary = summary
        self.rawStatus = status.rawValue
        self.authorId = authorId
        self.assigneeId = assigneeId
        self.version = version
        self.updatedSeq = updatedSeq
        self.updatedAt = updatedAt
        self.leaseUntil = leaseUntil
        self.refs = refs
    }

    public init(
        id: String,
        rawKind: String,
        summary: String,
        rawStatus: String,
        authorId: String,
        assigneeId: String? = nil,
        version: Int,
        updatedSeq: Int,
        updatedAt: Double,
        leaseUntil: Double? = nil,
        refs: [GroupBoardRef] = []
    ) {
        self.id = id
        self.rawKind = rawKind
        self.summary = summary
        self.rawStatus = rawStatus
        self.authorId = authorId
        self.assigneeId = assigneeId
        self.version = version
        self.updatedSeq = updatedSeq
        self.updatedAt = updatedAt
        self.leaseUntil = leaseUntil
        self.refs = refs
    }

    private enum CodingKeys: String, CodingKey {
        case id, summary, authorId, assigneeId, version, updatedSeq, updatedAt, leaseUntil, refs
        case rawKind = "kind"
        case rawStatus = "status"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let id = try c.decode(String.self, forKey: .id)
        let rawKind = try c.decode(String.self, forKey: .rawKind)
        let summary = try c.decode(String.self, forKey: .summary)
        let rawStatus = try c.decode(String.self, forKey: .rawStatus)
        guard !id.isEmpty, !rawKind.isEmpty, !rawStatus.isEmpty else {
            throw DecodingError.dataCorruptedError(forKey: .id, in: c, debugDescription: "Invalid board entry")
        }
        self.id = id
        self.rawKind = rawKind
        self.summary = summary
        self.rawStatus = rawStatus
        self.authorId = try c.decode(String.self, forKey: .authorId)
        let assignee = try? c.decode(String.self, forKey: .assigneeId)
        self.assigneeId = assignee.flatMap { $0.isEmpty ? nil : $0 }
        self.version = try c.decode(Int.self, forKey: .version)
        self.updatedSeq = try c.decode(Int.self, forKey: .updatedSeq)
        let updatedAt = try c.decode(Double.self, forKey: .updatedAt)
        self.updatedAt = updatedAt.isFinite ? updatedAt : 0
        let lease = try? c.decode(Double.self, forKey: .leaseUntil)
        self.leaseUntil = lease.flatMap { $0.isFinite ? $0 : nil }
        self.refs = (try? c.decode(LossyList<GroupBoardRef>.self, forKey: .refs))?.values ?? []
    }
}

/// Response of `POST /api/groups/board/list`.
public struct GroupBoardListResponse: Decodable, Equatable, Sendable {
    public let boardSeq: Int
    public let entries: [GroupBoardEntry]
    public let works: [GroupBoardWork]?
    public let deletedIds: [String]
    public let reset: Bool

    public init(
        boardSeq: Int,
        entries: [GroupBoardEntry],
        works: [GroupBoardWork]? = nil,
        deletedIds: [String] = [],
        reset: Bool = false
    ) {
        self.boardSeq = boardSeq
        self.entries = entries
        self.works = works
        self.deletedIds = deletedIds
        self.reset = reset
    }

    private enum CodingKeys: String, CodingKey {
        case boardSeq, entries, works, deletedIds, reset
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        boardSeq = try c.decode(Int.self, forKey: .boardSeq)
        entries = try c.decode(LossyList<GroupBoardEntry>.self, forKey: .entries).values
        if c.contains(.works), (try? c.decodeNil(forKey: .works)) == false {
            works = (try? c.decode(LossyList<GroupBoardWork>.self, forKey: .works))?.values
        } else {
            works = nil
        }
        deletedIds = (try? c.decode([String].self, forKey: .deletedIds)) ?? []
        reset = (try? c.decode(Bool.self, forKey: .reset)) ?? false
    }
}

/// Response of `POST /api/groups/board/write`.
public struct GroupBoardWriteResponse: Decodable, Equatable, Sendable {
    public let boardSeq: Int
    public let entry: GroupBoardEntry?

    public init(boardSeq: Int, entry: GroupBoardEntry? = nil) {
        self.boardSeq = boardSeq
        self.entry = entry
    }

    private enum CodingKeys: String, CodingKey {
        case boardSeq, entry
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        boardSeq = try c.decode(Int.self, forKey: .boardSeq)
        entry = try? c.decode(GroupBoardEntry.self, forKey: .entry)
    }
}

/// Required target pair when a `post` supersedes an existing entry (`supersedesId` + `expectedVersion`).
public struct GroupBoardSupersede: Equatable, Hashable, Sendable {
    public let entryID: String
    public let expectedVersion: Int

    public init(entryID: String, expectedVersion: Int) {
        self.entryID = entryID
        self.expectedVersion = expectedVersion
    }
}

/// Typed write actions for `POST /api/groups/board/write`.
/// Every non-post action requires `expectedVersion`; a superseding `post` requires ``GroupBoardSupersede``.
public enum GroupBoardWriteAction: Equatable, Sendable {
    case post(
        kind: GroupBoardKind,
        summary: String,
        supersedes: GroupBoardSupersede? = nil,
        refs: [GroupBoardRef]? = nil
    )
    case update(
        entryID: String,
        expectedVersion: Int,
        summary: String,
        refs: [GroupBoardRef]? = nil
    )
    case claim(entryID: String, expectedVersion: Int, leaseMinutes: Int? = nil)
    case renew(entryID: String, expectedVersion: Int, leaseMinutes: Int? = nil)
    case resolve(entryID: String, expectedVersion: Int, status: GroupBoardResolveStatus)
    case delete(entryID: String, expectedVersion: Int)

    public var targetEntryID: String? {
        switch self {
        case .post(_, _, let supersedes, _): supersedes?.entryID
        case .update(let entryID, _, _, _): entryID
        case .claim(let entryID, _, _): entryID
        case .renew(let entryID, _, _): entryID
        case .resolve(let entryID, _, _): entryID
        case .delete(let entryID, _): entryID
        }
    }

    public func body(groupID: String, target: GroupBoardTarget, clientID: String) -> [String: JSONValue] {
        var fields = target.scopeFields(groupID: groupID)
        fields["clientId"] = .string(clientID)
        switch self {
        case .post(let kind, let summary, let supersedes, let refs):
            fields["action"] = .string("post")
            fields["kind"] = .string(kind.rawValue)
            fields["summary"] = .string(summary)
            if let supersedes {
                fields["supersedesId"] = .string(supersedes.entryID)
                fields["expectedVersion"] = .number(Double(supersedes.expectedVersion))
            }
            if let refs {
                fields["refs"] = Self.encodeRefs(refs)
            }
        case .update(let entryID, let expectedVersion, let summary, let refs):
            fields["action"] = .string("update")
            fields["entryId"] = .string(entryID)
            fields["expectedVersion"] = .number(Double(expectedVersion))
            fields["summary"] = .string(summary)
            if let refs {
                fields["refs"] = Self.encodeRefs(refs)
            }
        case .claim(let entryID, let expectedVersion, let leaseMinutes):
            fields["action"] = .string("claim")
            fields["entryId"] = .string(entryID)
            fields["expectedVersion"] = .number(Double(expectedVersion))
            if let leaseMinutes {
                fields["leaseMinutes"] = .number(Double(leaseMinutes))
            }
        case .renew(let entryID, let expectedVersion, let leaseMinutes):
            fields["action"] = .string("renew")
            fields["entryId"] = .string(entryID)
            fields["expectedVersion"] = .number(Double(expectedVersion))
            if let leaseMinutes {
                fields["leaseMinutes"] = .number(Double(leaseMinutes))
            }
        case .resolve(let entryID, let expectedVersion, let status):
            fields["action"] = .string("resolve")
            fields["entryId"] = .string(entryID)
            fields["expectedVersion"] = .number(Double(expectedVersion))
            fields["status"] = .string(status.rawValue)
        case .delete(let entryID, let expectedVersion):
            fields["action"] = .string("delete")
            fields["entryId"] = .string(entryID)
            fields["expectedVersion"] = .number(Double(expectedVersion))
        }
        return fields
    }

    /// Canonical JSON signature excluding `clientId`, matching Core's sorted-object digest.
    public func idempotencySignature(groupID: String, target: GroupBoardTarget) -> String {
        var fields = body(groupID: groupID, target: target, clientID: "")
        fields.removeValue(forKey: "clientId")
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        if let data = try? encoder.encode(fields), let json = String(data: data, encoding: .utf8) {
            return json
        }
        return "\(groupID)|\(target.scope.rawValue)|\(target.workID ?? "")|\(String(describing: self))"
    }

    private static func encodeRefs(_ refs: [GroupBoardRef]) -> JSONValue {
        .array(refs.map { .object(["kind": .string($0.kind), "id": .string($0.id)]) })
    }
}

/// Reuses one `clientId` when retrying the exact same write and rotates it on change or success.
public struct GroupBoardMutationKey: Sendable, Equatable {
    private var signature = ""
    private var key = ""

    public init() {}

    public mutating func clientID(for signature: String, makeID: () -> String = { UUID().uuidString }) -> String {
        if signature != self.signature || key.isEmpty {
            self.signature = signature
            key = makeID()
        }
        return key
    }

    public mutating func reset() {
        signature = ""
        key = ""
    }
}

/// Validation, compatibility, formatting, and snapshot merging rules for group shared boards.
public enum GroupBoard {
    public static let ownerID = "owner"
    public static let maxSummaryLength = 300

    private static func containsCJK(_ text: String) -> Bool {
        text.unicodeScalars.contains { scalar in
            (0x3400...0x9FFF).contains(scalar.value)
        }
    }

    /// Unicode scalar count of trimmed text, matching Rust `str::trim().chars().count()`.
    public static func summaryLength(_ raw: String) -> Int {
        raw.trimmingCharacters(in: .whitespacesAndNewlines).unicodeScalars.count
    }

    public static func validatedSummary(_ raw: String) -> String? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, !trimmed.contains("\0"), trimmed.unicodeScalars.count <= maxSummaryLength else {
            return nil
        }
        return trimmed
    }

    /// Allows only `http`/`https` URLs without embedded credentials, matching `safeExternalUrl` on web.
    public static func safeExternalURL(_ raw: String) -> URL? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              let components = URLComponents(string: trimmed),
              let scheme = components.scheme?.lowercased(),
              scheme == "http" || scheme == "https",
              let host = components.host, !host.isEmpty,
              components.user == nil, components.password == nil else {
            return nil
        }
        return components.url
    }

    /// Distinguishes an older Core missing `/api/groups/board/*` from domain 404 errors (such as missing work or entry).
    public static func isUnsupportedError(
        _ error: CoreError,
        scope: GroupBoardScope = .group,
        knownSupported: Bool = false
    ) -> Bool {
        if error.kind == .unsupported { return true }
        if error.status == 405 || error.status == 501 { return true }
        guard error.status == 404, !knownSupported else { return false }
        let message = error.message.trimmingCharacters(in: .whitespacesAndNewlines)
        if message.isEmpty || message == CoreError.statusText(404) { return true }
        if scope == .group && !containsCJK(message) { return true }
        return false
    }

    public static func isConflictError(_ error: CoreError) -> Bool {
        error.status == 409
    }

    public static func isNotFoundError(
        _ error: CoreError,
        scope: GroupBoardScope = .work,
        knownSupported: Bool = false
    ) -> Bool {
        error.status == 404 && !isUnsupportedError(error, scope: scope, knownSupported: knownSupported)
    }

    public static func loadErrorText(
        _ error: Error,
        scope: GroupBoardScope = .group,
        knownSupported: Bool = false,
        labels: GroupBoardLabels = .zh
    ) -> String {
        let core = CoreError.wrap(error)
        if isUnsupportedError(core, scope: scope, knownSupported: knownSupported) {
            return labels.unsupported
        }
        let message = core.message.trimmingCharacters(in: .whitespacesAndNewlines)
        return message.isEmpty ? labels.loadFailed : message
    }

    public static func writeErrorText(
        _ error: Error,
        scope: GroupBoardScope = .group,
        knownSupported: Bool = false,
        labels: GroupBoardLabels = .zh
    ) -> String {
        let core = CoreError.wrap(error)
        if isUnsupportedError(core, scope: scope, knownSupported: knownSupported) {
            return labels.unsupported
        }
        let message = core.message.trimmingCharacters(in: .whitespacesAndNewlines)
        if isConflictError(core) {
            if !message.isEmpty && message != CoreError.statusText(409) && containsCJK(message) {
                return message
            }
            return labels.conflictRefreshed
        }
        if isNotFoundError(core, scope: scope, knownSupported: knownSupported) {
            if !message.isEmpty && message != CoreError.statusText(404) && containsCJK(message) {
                return message
            }
            return labels.notFoundRefreshed
        }
        return message.isEmpty ? labels.writeFailed : message
    }

    public static func formatTime(
        _ timestampMs: Double,
        now: Date = Date(),
        timeZone: TimeZone = .current,
        labels: GroupBoardLabels = .zh
    ) -> String {
        guard timestampMs > 0 else { return "" }
        let delta = now.timeIntervalSince1970 * 1000 - timestampMs
        if delta >= 0 && delta < 60_000 { return labels.justNow }
        if delta >= 0 && delta < 3_600_000 { return labels.minutesAgo(Int(delta / 60_000)) }
        if delta >= 0 && delta < 86_400_000 { return labels.hoursAgo(Int(delta / 3_600_000)) }
        let date = Date(timeIntervalSince1970: timestampMs / 1000)
        return TimeFormat.formatShortTime(date, now: now, timeZone: timeZone)
    }

    public static func formatLeaseRemaining(
        _ leaseUntilMs: Double?,
        now: Date = Date(),
        labels: GroupBoardLabels = .zh
    ) -> String? {
        guard let leaseUntilMs, leaseUntilMs > 0 else { return nil }
        let leftMs = leaseUntilMs - now.timeIntervalSince1970 * 1000
        if leftMs <= 0 { return labels.leaseExpired }
        let minutes = Int(min(9_999_999, (leftMs / 60_000).rounded(.up)))
        if minutes <= 1 { return labels.leaseExpiringSoon }
        return labels.leaseMinutesLeft(minutes)
    }

    /// Applies either a full snapshot (`incremental == false` or `response.reset == true`)
    /// or an incremental delta (`afterSeq`) into the current entry list.
    public static func mergeList(
        _ response: GroupBoardListResponse,
        into current: [GroupBoardEntry],
        includeClosed: Bool,
        incremental: Bool
    ) -> [GroupBoardEntry] {
        if !incremental || response.reset {
            let visible = includeClosed ? response.entries : response.entries.filter { !$0.isClosed }
            return sorted(visible)
        }
        var byID = Dictionary(uniqueKeysWithValues: current.map { ($0.id, $0) })
        for removed in response.deletedIds {
            byID.removeValue(forKey: removed)
        }
        for entry in response.entries {
            if !includeClosed && entry.isClosed {
                byID.removeValue(forKey: entry.id)
            } else {
                byID[entry.id] = entry
            }
        }
        return sorted(Array(byID.values))
    }

    /// Immediately reflects a confirmed write response into the local list before the next poll.
    public static func applyWrite(
        _ response: GroupBoardWriteResponse,
        action: GroupBoardWriteAction,
        to current: [GroupBoardEntry],
        includeClosed: Bool
    ) -> [GroupBoardEntry] {
        var byID = Dictionary(uniqueKeysWithValues: current.map { ($0.id, $0) })
        switch action {
        case .delete(let entryID, _):
            byID.removeValue(forKey: entryID)
        case .post(_, _, let supersedes, _):
            if let supersedes, !includeClosed {
                byID.removeValue(forKey: supersedes.entryID)
            }
            if let entry = response.entry {
                if !includeClosed && entry.isClosed {
                    byID.removeValue(forKey: entry.id)
                } else {
                    byID[entry.id] = entry
                }
            }
        case .update, .claim, .renew, .resolve:
            if let entry = response.entry {
                if !includeClosed && entry.isClosed {
                    byID.removeValue(forKey: entry.id)
                } else {
                    byID[entry.id] = entry
                }
            } else if case .resolve(let entryID, _, _) = action, !includeClosed {
                byID.removeValue(forKey: entryID)
            }
        }
        return sorted(Array(byID.values))
    }

    private static func sorted(_ entries: [GroupBoardEntry]) -> [GroupBoardEntry] {
        entries.sorted { a, b in
            if a.updatedSeq != b.updatedSeq { return a.updatedSeq > b.updatedSeq }
            if a.updatedAt != b.updatedAt { return a.updatedAt > b.updatedAt }
            return a.id < b.id
        }
    }
}

extension CoreClient {
    /// Owner work updates return a receipt identifying the changed work.
    func updateGroupWork(groupID: String, workID: String, status: GroupWorkStatus, clientID: String) async throws {
        struct Receipt: Decodable, Sendable {
            let ok: Bool
            let workId: String
        }
        let body = [
            "groupId": groupID, "action": "update", "workId": workID,
            "status": status.rawValue, "clientId": clientID,
        ]
        let receipt = try await post("/api/groups/work", body: body, as: Receipt.self, timeout: 30)
        guard receipt.ok, receipt.workId == workID else {
            throw CoreError(kind: .decoding, message: GroupBoardLabels.zh.workUpdateFailed)
        }
    }

    /// `POST /api/groups/board/list`. Omitting `afterSeq` returns the full current snapshot.
    public func listGroupBoard(
        groupID: String,
        target: GroupBoardTarget = .group,
        afterSeq: Int? = nil,
        includeClosed: Bool = false
    ) async throws -> GroupBoardListResponse {
        var body = target.scopeFields(groupID: groupID)
        if let afterSeq {
            body["afterSeq"] = .number(Double(afterSeq))
        }
        body["includeClosed"] = .bool(includeClosed)
        return try await post("/api/groups/board/list", body: body, as: GroupBoardListResponse.self, timeout: 30)
    }

    /// `POST /api/groups/board/write`. Mutating actions require `expectedVersion` and an idempotent `clientId`.
    public func writeGroupBoard(
        groupID: String,
        target: GroupBoardTarget = .group,
        clientID: String,
        action: GroupBoardWriteAction
    ) async throws -> GroupBoardWriteResponse {
        let body = action.body(groupID: groupID, target: target, clientID: clientID)
        return try await post("/api/groups/board/write", body: body, as: GroupBoardWriteResponse.self, timeout: 30)
    }
}
