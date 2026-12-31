import Foundation

// Pure helpers of Agent mode: session grouping and labels, transcript merging, pending requests and the terminal
// state machine. Ports of `session-model.ts`, `transcript.ts`, `requests.ts` and `terminal-session.ts`.

// MARK: Sessions

public struct CliFolderGroup: Sendable, Hashable, Identifiable {
    /// where new sessions start: the folder used last (empty for the scratch group)
    public var cwd: String
    public var label: String
    public var sessions: [CliSession]
    /// every folder the project joins, first used last (empty for the scratch group)
    public var roots: [String] = []
    public var scratch: Bool = false
    public var id: String { scratch ? CliSessions.scratchKey : label.lowercased() }

    public init(cwd: String, label: String, sessions: [CliSession], roots: [String] = [], scratch: Bool = false) {
        self.cwd = cwd
        self.label = label
        self.sessions = sessions
        self.roots = roots
        self.scratch = scratch
    }
}

public struct CliDeviceGroup: Sendable, Hashable, Identifiable {
    public var device: CliDevice
    public var folders: [CliFolderGroup]
    public var count: Int
    public var id: String { device.id }
}

/// Resolve the directory before choosing a device, searching or ranking activity.
/// The original sessions keep their real device, checkout and action targets.
public struct CliSessionDirectory: Sendable {
    public let groups: [CliDeviceGroup]
    public let rootByKey: [CliSessionKey: CliSessionKey]
    public let parentByKey: [CliSessionKey: CliSessionKey]
    private let archivedRoots: [String: Int]

    public func archivedCount(for deviceID: String?) -> Int {
        guard let deviceID else { return archivedRoots.values.reduce(0, +) }
        return archivedRoots[deviceID] ?? 0
    }

    /// Failed workers may still need a reply in the attention section only.
    public let attentionOnly: [CliSession]

    public init(
        devices: [CliDevice] = [], deviceNames: [String: String] = [:],
        sessions: [CliSession], meta: [CliSessionKey: CliWorkbenchMeta] = [:],
        teams: CliTeamIndex = .empty, deleted: Set<CliSessionKey> = [],
        archived: Bool? = false, isArchived: (CliSession) -> Bool = CliSessions.isArchived
    ) {
        var byKey: [CliSessionKey: CliSession] = [:]
        var parents: [CliSessionKey: CliSessionKey] = [:]
        var hidden = Set<CliSessionKey>()
        var failed = Set<CliSessionKey>()
        // A malformed/self-referential assignment can have no usable owner in
        // workerBySession. It must still never turn into a standalone session.
        let workerKeys = Set(teams.runs.lazy.flatMap(\.workers).compactMap(\.sessionKey))
        for session in sessions {
            let key = session.key
            let row = meta[key]
            guard byKey[key] == nil, !deleted.contains(key), row?.deleted != true,
                  row?.kind != .side, session.nativeSideParentKey == nil else { continue }
            let binding = teams.workerBySession[key]
            guard binding?.worker.unused != true else { continue }
            // The current run owns a reused native session, even if workbench
            // metadata still points to a previous checkout or lead.
            let workbenchParent = row?.parent.flatMap { $0.isEmpty ? nil : $0 }
            // A declared workbench parent may still be loading. Do not attach
            // the child to a different native branch while it is unresolved.
            let nativeParent = row?.parentId?.isEmpty == false ? nil : session.nativeForkParentKey
            let parent = binding?.run.leadKey ?? workbenchParent ?? nativeParent
            if let parent, !parent.isEmpty {
                parents[key] = parent
            } else if row?.kind == .worker || row?.kind == .fork
                        || row?.parentId?.isEmpty == false || workerKeys.contains(key) {
                continue
            }
            if binding?.worker.isVisible == false { failed.insert(key) }
            if isArchived(session) { hidden.insert(key) }
            byKey[key] = session
        }

        // Resolve each path once. Encountering an already visited node without
        // a root means either a cycle or an earlier rejected path.
        var roots: [CliSessionKey: CliSessionKey] = [:]
        var visited = Set<CliSessionKey>()
        for key in byKey.keys where !visited.contains(key) {
            var path: [CliSessionKey] = []
            var cursor = key
            while visited.insert(cursor).inserted {
                path.append(cursor)
                guard let parent = parents[cursor] else {
                    roots[cursor] = cursor
                    break
                }
                guard byKey[parent] != nil, !failed.contains(parent),
                      hidden.contains(parent) == hidden.contains(cursor) else { break }
                cursor = parent
            }
            if let root = roots[cursor] {
                for member in path { roots[member] = root }
            }
        }

        rootByKey = roots
        parentByKey = parents.filter { roots[$0.key] != nil }
        var counts: [String: Int] = [:]
        for key in hidden where roots[key] == key {
            if let session = byKey[key] { counts[session.deviceId, default: 0] += 1 }
        }
        archivedRoots = counts
        attentionOnly = failed.compactMap { roots[$0] != nil && !hidden.contains($0) ? byKey[$0] : nil }
        var included = Set<CliSessionKey>()
        groups = CliSessions.group(devices: devices, sessions: sessions, deviceNames: deviceNames) { session in
            let key = session.key
            guard let root = roots[key], !failed.contains(key), included.insert(key).inserted else { return nil }
            if let archived, hidden.contains(key) != archived { return nil }
            return byKey[root]
        }
    }
}

public enum CliTone: String, Sendable { case offline, running, waiting, idle, stopped }

public enum CliComposerMode: Sendable, Equatable {
    case send(running: Bool)
    case stopped(hint: String?)
    case blocked(hint: String)
}

public enum CliSendStrategy: Sendable, Equatable {
    /// Direct `/send` without outbox contract so the device delivers or reports the real rejection without parking in outbox.
    case direct
    /// Idempotent workbench outbox send (`delivery: "send"`).
    case workbenchSend
    /// Enqueue into the workbench outbox (`delivery: "queue"`).
    case workbenchQueue
}

public enum CliSessions {
    public static func statusLabel(_ s: CliSession) -> String {
        if !s.online { return "电脑离线" }
        switch s.state {
        case .running: return "运行中"
        case .waiting: return "等你处理"
        case .idle: return "空闲"
        case .stopped: return "已停止"
        }
    }

    /// Offline wins over the session's own state.
    public static func tone(_ s: CliSession) -> CliTone {
        guard s.online else { return .offline }
        switch s.state {
        case .running: return .running
        case .waiting: return .waiting
        case .idle: return .idle
        case .stopped: return .stopped
        }
    }

    public static let scratchLabel = "未关联项目"
    public static let scratchKey = "/scratch"

    public static func folderLabel(_ cwd: String) -> String {
        let parts = cwd.split(whereSeparator: { $0 == "/" || $0 == "\\" })
        if let last = parts.last { return String(last) }
        return cwd.isEmpty ? "未知目录" : cwd
    }

    /// The form paths are compared in: no Windows long-path prefix, one separator, no trailing slash, lower case.
    private static let slashRunRegex = try! NSRegularExpression(pattern: #"[\\/]+"#)
    private static let trailingSlashRegex = try! NSRegularExpression(pattern: #"[\\/]+$"#)
    private static let driveRootRegex = try! NSRegularExpression(pattern: #"^[a-zA-Z]:$"#)
    private static let codexScratchRegex = try! NSRegularExpression(pattern: #"/documents/codex/\d{4}-\d{2}-\d{2}(?:/|$)"#)
    private static let zcodeScratchRegex = try! NSRegularExpression(pattern: #"/\.zcode/workspace/(?:default|\d{10,}-[0-9a-f]{6,}(?:-[0-9a-f]+)*)(?:/|$)"#)
    private static let claudeWorktreeRootRegex = try! NSRegularExpression(pattern: #"^(.*?)[\\/]\.claude[\\/]worktrees(?:[\\/]|$)"#, options: .caseInsensitive)
    private static let nexbotWorktreeRootRegex = try! NSRegularExpression(pattern: #"^(.*?)[\\/]\.nexbot-worktrees[\\/]([^\\/]+)(?:[\\/]|$)"#, options: .caseInsensitive)
    private static let worktreeNameRegexes: [NSRegularExpression] = [
        try! NSRegularExpression(pattern: #"[\\/]\.claude[\\/]worktrees[\\/]([^\\/]+)"#, options: .caseInsensitive),
        try! NSRegularExpression(pattern: #"[\\/]\.nexbot-worktrees[\\/][^\\/]+[\\/]([^\\/]+)"#, options: .caseInsensitive),
    ]
    private static let zhCNLocale = Locale(identifier: "zh-CN")

    private static func regexMatches(_ regex: NSRegularExpression, in text: String) -> Bool {
        regex.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)) != nil
    }

    public static func normalizePath(_ path: String) -> String {
        var value = stripLongPath(path)
        if value.contains("\\") || value.contains("//") {
            value = slashRunRegex.stringByReplacingMatches(in: value, range: NSRange(value.startIndex..., in: value), withTemplate: "/")
        }
        if value.hasSuffix("/") { value.removeLast() }
        return value.lowercased()
    }

    /// A folder not tied to a user project: empty cwd (e.g. Antigravity desktop chats without a workspace),
    /// Codex's `…/Documents/Codex/<yyyy-mm-dd>/…`, or ZCode's `…/.zcode/workspace/(default|<timestamp>-<uuid>)`.
    public static func isScratchCwd(_ cwd: String) -> Bool {
        if cwd.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return true }
        let clean = normalizePath(cwd)
        if clean.contains("/documents/codex/"), regexMatches(codexScratchRegex, in: clean) { return true }
        if clean.contains("/.zcode/workspace/"), regexMatches(zcodeScratchRegex, in: clean) { return true }
        return false
    }

    /// Drops the Windows long-path prefix (`\\?\D:\x` -> `D:\x`, `\\?\UNC\h\s` -> `\\h\s`).
    public static func stripLongPath(_ path: String) -> String {
        guard path.hasPrefix("\\\\?\\") else { return path }
        let rest = path.dropFirst(4)
        if rest.prefix(4).lowercased() == "unc\\" { return "\\\\" + rest.dropFirst(4) }
        return String(rest)
    }

    private static func folderPath(_ path: String) -> String {
        let clean = stripLongPath(path)
        guard clean.last == "/" || clean.last == "\\" else { return clean }
        let trimmed = trailingSlashRegex.stringByReplacingMatches(in: clean, range: NSRange(clean.startIndex..., in: clean), withTemplate: "")
        return trimmed.isEmpty || (trimmed.utf8.count == 2 && regexMatches(driveRootRegex, in: trimmed)) ? clean : trimmed
    }

    /// The repository root a linked-worktree cwd belongs to (`<root>/.claude/worktrees/<name>`,
    /// `<parent>/.nexbot-worktrees/<repo>/<name>`); any other cwd is its own root.
    public static func worktreeRoot(_ cwd: String) -> String {
        let clean = folderPath(cwd)
        guard clean.range(of: "worktrees", options: .caseInsensitive) != nil else {
            return clean.isEmpty ? cwd : clean
        }
        let sep = clean.contains("\\") ? "\\" : "/"
        let fullRange = NSRange(clean.startIndex..., in: clean)
        if let m = claudeWorktreeRootRegex.firstMatch(in: clean, range: fullRange),
           let r = Range(m.range(at: 1), in: clean) {
            let root = String(clean[r])
            if root.isEmpty || (root.utf8.count == 2 && regexMatches(driveRootRegex, in: root)) {
                return root + sep
            }
            return root
        }
        if let m = nexbotWorktreeRootRegex.firstMatch(in: clean, range: fullRange),
           let r1 = Range(m.range(at: 1), in: clean),
           let r2 = Range(m.range(at: 2), in: clean) {
            return "\(clean[r1])\(sep)\(clean[r2])"
        }
        return clean.isEmpty ? cwd : clean
    }

    /// The name of the linked worktree a cwd sits in, or nil.
    public static func worktreeName(_ cwd: String) -> String? {
        guard cwd.range(of: "worktrees", options: .caseInsensitive) != nil else { return nil }
        let fullRange = NSRange(cwd.startIndex..., in: cwd)
        for regex in worktreeNameRegexes {
            if let m = regex.firstMatch(in: cwd, range: fullRange),
               let r = Range(m.range(at: 1), in: cwd) {
                return String(cwd[r])
            }
        }
        return nil
    }

    public static func projectRoot(_ s: CliSession) -> String? {
        let explicit = s.repoRoot?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let candidate = explicit.isEmpty ? s.cwd : explicit
        if isScratchCwd(candidate) { return nil }
        return explicit.isEmpty ? worktreeRoot(s.cwd) : folderPath(explicit)
    }

    public static func projectLabel(_ s: CliSession) -> String {
        projectRoot(s).map(folderLabel) ?? scratchLabel
    }

    public static func title(_ s: CliSession) -> String {
        let t = CliTranscript.summarizeUserMessage(s.title).trimmingCharacters(in: .whitespacesAndNewlines)
        return t.isEmpty ? "\(s.engine.label) 会话" : t
    }

    /// Whether a session is natively archived or carries the legacy hidden flag.
    public static func isArchived(_ s: CliSession) -> Bool { s.archived || s.hidden }

    /// Computer, then folder, then session. A computer without sessions stays so a new session can start on it.
    public static func group(
        devices: [CliDevice],
        sessions: [CliSession],
        showHidden: Bool = false,
        deviceNames: [String: String] = [:]
    ) -> [CliDeviceGroup] {
        let visible = sessions.filter { showHidden || !isArchived($0) }
        return group(devices: devices, sessions: visible, deviceNames: deviceNames) { $0 }
    }

    /// Keep the device picker even when all its sessions are hosted elsewhere.
    fileprivate static func group(
        devices: [CliDevice], sessions: [CliSession], deviceNames: [String: String],
        projectAnchor: (CliSession) -> CliSession?
    ) -> [CliDeviceGroup] {
        var known: [String: CliDevice] = [:]
        var order: [String] = []
        for d in devices where known[d.id] == nil {
            var sanitized = d
            sanitized.name = deviceNames[d.id] ?? CliDeviceCatalog.deviceDisplayName(d)
            known[d.id] = sanitized
            order.append(d.id)
        }
        for s in sessions where known[s.deviceId] == nil {
            let name = deviceNames[s.deviceId] ?? (UUID(uuidString: s.deviceId) != nil ? CliDeviceCatalog.unknownDeviceName : s.deviceId)
            known[s.deviceId] = CliDevice(id: s.deviceId, name: name, online: s.online)
            order.append(s.deviceId)
        }
        var byDevice: [String: [(session: CliSession, project: String?)]] = [:]
        var rootCounts: [String: Int] = [:]
        for session in sessions {
            guard let anchor = projectAnchor(session) else { continue }
            byDevice[anchor.deviceId, default: []].append((session, projectRoot(anchor)))
            if session.key == anchor.key { rootCounts[anchor.deviceId, default: 0] += 1 }
        }
        var groups: [CliDeviceGroup] = []
        for id in order {
            guard let device = known[id] else { continue }
            let mine = (byDevice[id] ?? []).sorted { $0.session.lastActivityAt > $1.session.lastActivityAt }
            var folders: [String: CliFolderGroup] = [:]
            var folderOrder: [String] = []
            // a worktree sits under the repository it was made from; folders that show the same name are one project,
            // wherever they are (two `workspace` folders list once), and it starts new sessions in the one used last
            for (s, project) in mine {
                let scratch = project == nil
                let root = project ?? ""
                let label = scratch ? scratchLabel : folderLabel(root)
                let name = scratch ? scratchKey : label.lowercased()
                if folders[name] == nil {
                    folders[name] = CliFolderGroup(cwd: root, label: label, sessions: [], scratch: scratch)
                    folderOrder.append(name)
                }
                if !scratch, folders[name]?.roots.contains(root) == false { folders[name]?.roots.append(root) }
                folders[name]?.sessions.append(s)
            }
            let sortedFolders = folderOrder.compactMap { folders[$0] }.sorted {
                if $0.scratch != $1.scratch { return !$0.scratch }
                return ($0.sessions.first?.lastActivityAt ?? 0) > ($1.sessions.first?.lastActivityAt ?? 0)
            }
            groups.append(CliDeviceGroup(device: device, folders: sortedFolders, count: rootCounts[id] ?? 0))
        }
        return groups.sorted {
            if $0.device.online != $1.device.online { return $0.device.online }
            return $0.device.name.compare($1.device.name, locale: Self.zhCNLocale) == .orderedAscending
        }
    }

    public static func hiddenCount(_ sessions: [CliSession]) -> Int { sessions.filter(isArchived).count }

    /// Session keys owned by `deviceId` in `folder` whose hidden state should flip (never touches hosted remote workers).
    public static func projectHideKeys(
        in folder: CliFolderGroup,
        deviceId: String,
        hidden: Bool,
        isArchived: (CliSession) -> Bool
    ) -> [CliSessionKey] {
        folder.sessions
            .filter { $0.deviceId == deviceId && isArchived($0) != hidden }
            .map(\.key)
    }

    /// Case-insensitive multi-term search matching `matchesTerms` in `session-model.ts`.
    public static func matchesTerms(_ haystack: String, query: String) -> Bool {
        let terms = query.lowercased().split(whereSeparator: \.isWhitespace)
        guard !terms.isEmpty else { return true }
        let lower = haystack.lowercased()
        return terms.allSatisfy { lower.contains($0) }
    }

    /// Places newly seen projects in front of previously saved ones while keeping saved order.
    public static func rememberProjects(_ folders: [CliFolderGroup], saved: [String]) -> [String] {
        let savedSet = Set(saved)
        let fresh = folders.map(\.id).filter { !savedSet.contains($0) }
        return fresh + saved
    }

    /// Orders project folders by a saved ID list; unknown projects appear first in their natural order, scratch always stays last.
    public static func orderProjects(_ folders: [CliFolderGroup], saved: [String]) -> [CliFolderGroup] {
        let regular = folders.filter { !$0.scratch }
        let scratch = folders.filter(\.scratch)
        guard !saved.isEmpty else { return regular + scratch }
        var rank: [String: Int] = [:]
        for (i, id) in saved.enumerated() where rank[id] == nil { rank[id] = i }
        let ordered = regular.enumerated().sorted { a, b in
            let ra = rank[a.element.id], rb = rank[b.element.id]
            switch (ra, rb) {
            case let (l?, r?): return l < r
            case (nil, _?): return true
            case (_?, nil): return false
            case (nil, nil): return a.offset < b.offset
            }
        }.map(\.element)
        return ordered + scratch
    }

    /// Moves `moving` before or after `target` in an ordered list of project IDs.
    public static func moveProject(_ order: [String], moving: String, target: String, after: Bool) -> [String] {
        guard moving != target else { return order }
        var next = order.filter { $0 != moving }
        guard let idx = next.firstIndex(of: target) else { return [moving] + next }
        next.insert(moving, at: after ? idx + 1 : idx)
        return next
    }

    /// Compares two sessions newest-created first, falling back to `lastActivityAt` and `key` for deterministic ordering.
    public static func createdDescending(_ a: CliSession, _ b: CliSession) -> Bool {
        let ca = a.createdAt ?? a.lastActivityAt
        let cb = b.createdAt ?? b.lastActivityAt
        if ca != cb { return ca > cb }
        if a.lastActivityAt != b.lastActivityAt { return a.lastActivityAt > b.lastActivityAt }
        return a.key < b.key
    }

    /// Effective sort score (higher = earlier): user-defined `sortOrder` first, else `createdAt`, else `lastActivityAt`.
    public static func sortScore(_ s: CliSession) -> Double {
        s.sortOrder ?? Double(s.createdAt ?? s.lastActivityAt)
    }

    /// Orders sessions by user-defined `sortOrder` descending when present, falling back to `createdAt` descending, `lastActivityAt` descending, and `key` ascending.
    public static func orderSessions(_ sessions: [CliSession]) -> [CliSession] {
        sessions.sorted { a, b in
            let sa = sortScore(a), sb = sortScore(b)
            if sa != sb { return sa > sb }
            return createdDescending(a, b)
        }
    }

    /// Fixed order predicate: user `sortOrder ?? createdAt` descending, `createdAt` descending,
    /// then UTF-16 code-unit order on `key` to match Web identically. Never falls back to mutable `lastActivityAt`.
    public static func fixedOrderPrecedes(_ a: CliSession, _ b: CliSession) -> Bool {
        let sa = a.sortOrder ?? Double(a.createdAt ?? 0)
        let sb = b.sortOrder ?? Double(b.createdAt ?? 0)
        if sa != sb { return sa > sb }
        let ca = a.createdAt ?? 0
        let cb = b.createdAt ?? 0
        if ca != cb { return ca > cb }
        return a.key.utf16.lexicographicallyPrecedes(b.key.utf16)
    }

    /// Fixed sibling order for Recent view children and live pinned roots: never falls back to mutable `lastActivityAt`,
    /// breaking ties by UTF-16 code-unit order on `key` to match Web identically.
    public static func orderRecentChildren(_ sessions: [CliSession]) -> [CliSession] {
        sessions.sorted(by: fixedOrderPrecedes)
    }

    /// Computes the minimal `sortOrder` updates to place `movingKey` before or after `targetKey` among `siblings`.
    public static func computeSessionSortUpdates(
        siblings: [CliSession],
        movingKey: CliSessionKey,
        targetKey: CliSessionKey,
        after: Bool
    ) -> [CliSessionSortUpdate] {
        guard movingKey != targetKey else { return [] }
        var ordered = orderSessions(siblings)
        guard let from = ordered.firstIndex(where: { $0.key == movingKey }) else { return [] }
        let moving = ordered.remove(at: from)
        guard let targetIdx = ordered.firstIndex(where: { $0.key == targetKey }) else { return [] }
        let insertAt = targetIdx + (after ? 1 : 0)
        guard insertAt != from else { return [] }
        ordered.insert(moving, at: insertAt)

        let above = insertAt > 0 ? sortScore(ordered[insertAt - 1]) : nil
        let below = insertAt + 1 < ordered.count ? sortScore(ordered[insertAt + 1]) : nil

        if above == nil, let below {
            return [CliSessionSortUpdate(key: movingKey, sortOrder: below + 1)]
        }
        if below == nil, let above {
            return [CliSessionSortUpdate(key: movingKey, sortOrder: above - 1)]
        }
        if let above, let below {
            let mid = (above + below) / 2
            if mid < above && mid > below {
                return [CliSessionSortUpdate(key: movingKey, sortOrder: mid)]
            }
            var start = insertAt - 1
            let end = insertAt + 1
            let anchor = sortScore(ordered[end])
            while start > 0 && sortScore(ordered[start - 1]) <= anchor + Double(end - start + 1) {
                start -= 1
            }
            var updates: [CliSessionSortUpdate] = []
            for i in start..<(end) {
                let nextScore = anchor + Double(end - i)
                if ordered[i].sortOrder != nextScore {
                    updates.append(CliSessionSortUpdate(key: ordered[i].key, sortOrder: nextScore))
                }
            }
            return updates
        }
        return []
    }

    /// Running or waiting sessions on every computer, newest first: what the list pins above the projects.
    public static func active(_ sessions: [CliSession], pending: [CliSessionKey: Int] = [:]) -> [CliSession] {
        sessions.filter { s in
            guard !isArchived(s) else { return false }
            let shown = asked(s, pending: pending[s.key] ?? 0)
            return shown.online && (shown.state == .running || shown.state == .waiting)
        }.sorted { $0.lastActivityAt > $1.lastActivityAt }
    }

    /// Most recently used project roots on a computer, for the new-session sheet.
    public static func recentCwds(_ sessions: [CliSession], deviceId: String, limit: Int = 8) -> [String] {
        var latest: [String: (root: String, at: Int)] = [:]
        for s in sessions where s.deviceId == deviceId {
            guard let root = projectRoot(s) else { continue }
            let key = normalizePath(root)
            if let previous = latest[key], previous.at >= s.lastActivityAt { continue }
            latest[key] = (root, s.lastActivityAt)
        }
        return latest.values.sorted { $0.at > $1.at || ($0.at == $1.at && $0.root < $1.root) }.prefix(limit).map(\.root)
    }

    /// Why a new session cannot start on this computer, or nil when it can.
    public static func deviceBlocker(_ device: CliDevice?, engine: CliEngine? = nil) -> String? {
        guard let device else { return "电脑离线" }
        if !device.online { return device.wakeable ? nil : "电脑离线" }
        guard let agents = device.cliAgents else { return "未开启 Agent 会话" }
        if engine == .agy { return agents.engines.contains(.agy) ? nil : (agents.agyNeedsUpdate ? "请更新 Antigravity CLI" : "找不到 Antigravity CLI") }
        if engine == .pi { return agents.engines.contains(.pi) ? nil : "找不到 Pi" }
        if engine == .zcode { return agents.engines.contains(.zcode) ? nil : "找不到 ZCode" }
        if engine == nil && (agents.engines.contains(.pi) || agents.engines.contains(.agy) || agents.engines.contains(.zcode)) { return nil }
        if !agents.terminal.ready { return (agents.terminal.error?.isEmpty == false ? agents.terminal.error : nil) ?? "终端组件不可用" }
        if let engine, !agents.engines.contains(engine) { return "找不到 \(engine == .claude ? "Claude Code" : engine.label)" }
        if agents.engines.isEmpty { return agents.agyNeedsUpdate ? "请更新 Antigravity CLI" : "找不到可用的运行工具" }
        return nil
    }

    /// The chosen CLI is missing on an online computer that can look for its CLIs again (`probe`): the new-session form offers 重新检测.
    public static func canReprobe(_ device: CliDevice?, engine: CliEngine) -> Bool {
        guard let device, device.online, let agents = device.cliAgents else { return false }
        return !agents.engines.contains(engine) && agents.features.contains("probe")
    }

    /// Sessions waiting for the user: waiting by their own state, or holding a pending request (`asked` holds their keys).
    public static func waitingCount(_ sessions: [CliSession], asked: Set<String> = []) -> Int {
        sessions.filter { $0.online && !isArchived($0) && ($0.state == .waiting || asked.contains($0.key)) }.count
    }

    /// A session that holds a pending request reads as waiting whatever its file says.
    public static func asked(_ s: CliSession, pending: Int) -> CliSession {
        guard pending > 0, s.online, s.state != .waiting else { return s }
        var copy = s; copy.state = .waiting; return copy
    }

    /// The session runs in a nex_bot terminal the app can attach to.
    public static func canAttach(_ s: CliSession) -> Bool {
        s.online && s.state != .stopped && s.liveIn == .nexbot && s.terminal?.isEmpty == false
    }

    public static func composerMode(_ s: CliSession) -> CliComposerMode {
        if !s.online { return .blocked(hint: "电脑离线") }
        if s.state == .stopped { return .stopped(hint: s.writerUnknown ? "可能在电脑上打开" : nil) }
        if s.liveIn == .nexbot && s.terminal?.isEmpty == false { return .send(running: s.state == .running) }
        if s.sendVia == "rpc" || s.sendVia == "acp" || s.sendVia == "host" { return .send(running: s.state == .running || s.state == .waiting) }
        if s.sendVia == "inbox" || s.sendVia == "daemon" {
            let canStop = s.engine == .claude && s.sendVia == "inbox" && (s.state == .running || s.state == .waiting)
            return .send(running: canStop)
        }
        if s.liveIn == .desktop && s.engine == .claude { return .blocked(hint: "在 Claude 桌面应用中打开") }
        if s.liveIn == .desktop && s.engine == .codex { return .blocked(hint: "在 Codex 桌面应用中打开") }
        if s.liveIn == .desktop && s.engine == .zcode { return .blocked(hint: "在 ZCode 桌面应用中打开") }
        return .blocked(hint: s.writerUnknown ? "可能在电脑上打开" : "在电脑上运行")
    }

    /// How a composer send should hit `/send`: blocked non-stopped sessions bypass the outbox so deliverable
    /// original sessions succeed directly and truly undeliverable ones surface the exact rejection without
    /// silently parking in the outbox or wiping drafts.
    public static func sendStrategy(for s: CliSession, queued: Bool, compactBlocks: Bool) -> CliSendStrategy {
        if s.state != .stopped, case .blocked = composerMode(s) {
            return .direct
        }
        return (queued || compactBlocks) ? .workbenchQueue : .workbenchSend
    }

    /// The absolute path check of the new-session sheet: a Windows drive, a UNC share or a POSIX path.
    public static func isAbsoluteCwd(_ value: String) -> Bool {
        let chars = Array(value.unicodeScalars)
        guard !chars.isEmpty, value.utf16.count <= 4096, !value.contains("\0") else { return false }
        func isSep(_ c: Unicode.Scalar) -> Bool { c == "/" || c == "\\" }
        if chars.count >= 3, chars[1] == ":", isSep(chars[2]), (chars[0].properties.isAlphabetic && chars[0].isASCII) { return true }
        if chars.count >= 2, isSep(chars[0]), isSep(chars[1]) {
            // `\\host\share`: the host must not start with ? or ., and a share must follow
            guard chars.count > 2, chars[2] != "?", chars[2] != ".", !isSep(chars[2]) else { return false }
            let rest = chars.dropFirst(2)
            guard let hostEnd = rest.firstIndex(where: isSep) else { return false }
            let share = rest[rest.index(after: hostEnd)...]
            return share.first.map { !isSep($0) } ?? false
        }
        return chars[0] == "/"
    }
}

public enum CliCompact {
    public static let command = "/compact"

    /// nil means ordinary text. A bare command has an empty focus, not a chat payload.
    public static func instructions(in text: String, engine: CliEngine? = nil) -> String? {
        if let engine, engine != .claude && engine != .codex && engine != .pi { return nil }
        let input = text.drop(while: \.isWhitespace)
        guard input.first == "/", input.prefix(command.count).lowercased() == command else { return nil }
        let rest = input.dropFirst(command.count)
        guard rest.isEmpty || rest.first?.isWhitespace == true else { return nil }
        return rest.split(whereSeparator: \.isWhitespace).joined(separator: " ")
    }

    public static func isNotice(_ text: String) -> Bool {
        text == "上下文已压缩" || text.hasPrefix("上下文已压缩 · ")
    }
}

// MARK: Transcript

public enum CliBlock: Sendable, Hashable, Identifiable {
    case user(CliItem)
    case assistant(CliItem)
    case activity(id: String, items: [CliItem])
    case notice(id: String, level: CliNoticeLevel, text: String)

    public var id: String {
        switch self {
        case .user(let i), .assistant(let i): i.id
        case .activity(let id, _): id
        case .notice(let id, _, _): id
        }
    }
}

/// Only `items` become chat bubbles. `localDetails` exists exclusively for an old Core
/// that sent the classic transcript instead of the conversation projection.
public struct CliConversationTurn: Identifiable, Sendable {
    public let id: String
    public let info: CliTurnInfo
    public fileprivate(set) var items: [CliItem]
    public let localDetails: [CliItem]?

    public var conclusion: CliItem? {
        let segment = items.suffix(from: (items.lastIndex { $0.kind == .user } ?? -1) + 1)
        return segment.last { $0.kind == .assistant && $0.replyPhase != "artifact" } ?? segment.last { $0.kind == .assistant }
    }

    public var showsProgress: Bool {
        info.state == .running && !items.contains { $0.kind == .assistant && $0.replyPhase == "final" }
    }

    public var preview: String? {
        guard showsProgress, info.provisionalId == nil,
              let text = info.preview?.trimmingCharacters(in: .whitespacesAndNewlines), !text.isEmpty else { return nil }
        return text
    }

    /// A provisional reply can get a newer timestamp on each chunk. Its preview
    /// follows the displayed records, including any captured guide.
    public func pendingQueueStart<Row: Identifiable>(in rows: [Row]) -> Int where Row.ID == String {
        guard showsProgress else { return 0 }
        if let id = info.provisionalId, let index = rows.lastIndex(where: { $0.id == id }) { return index + 1 }
        return preview == nil ? 0 : rows.count
    }
}

public enum CliUserInlineSegment: Sendable, Hashable {
    case text(String)
    case quoteChip
}

public enum CliUserMessagePart: Sendable, Hashable {
    case quote(String)
    case text([CliUserInlineSegment])
}

public struct CliSentAnnotation: Sendable, Hashable {
    public let quote: String
    public let body: String

    public init(quote: String, body: String) {
        self.quote = quote
        self.body = body
    }
}

public enum CliRecalledMemoryKind: String, Sendable, Hashable {
    case decision
    case rule
    case lesson
    case fact
    case observation
    case kb
}

public struct CliRecalledMemoryItem: Sendable, Hashable {
    public let kind: CliRecalledMemoryKind
    public let kindLabel: String
    public let kbSlug: String?
    public let title: String
    public let snippet: String

    public init(kind: CliRecalledMemoryKind, kindLabel: String, kbSlug: String? = nil, title: String, snippet: String) {
        self.kind = kind
        self.kindLabel = kindLabel
        self.kbSlug = kbSlug
        self.title = title
        self.snippet = snippet
    }
}

public struct CliRecalledMemoryContext: Sendable, Hashable {
    public enum Mode: String, Sendable, Hashable {
        case recall
        case index
    }

    public let mode: Mode
    public let heading: String
    public let project: String?
    public let items: [CliRecalledMemoryItem]
    public let raw: String

    public init(mode: Mode, heading: String, project: String? = nil, items: [CliRecalledMemoryItem], raw: String) {
        self.mode = mode
        self.heading = heading
        self.project = project
        self.items = items
        self.raw = raw
    }
}

public enum CliTranscript {
    public static func backgroundTaskTitle(_ item: CliItem) -> String? {
        let name = item.name.lowercased().split(separator: ".").last.map(String.init) ?? ""
        guard item.kind == .tool, item.status != .error,
              ["bash", "shell", "exec_command", "shell_command"].contains(name) else { return nil }
        let fields = (try? JSONSerialization.jsonObject(with: Data(item.input.utf8))) as? [String: Any] ?? [:]
        let detached = item.output?.range(of: #"running in (?:the )?background with (?:task )?id|process running with session id"#,
                                         options: [.regularExpression, .caseInsensitive]) != nil
        guard detached || item.status == .running && fields["run_in_background"] as? Bool == true else { return nil }
        let description = shortTaskTitle(fields["description"] as? String ?? "")
        if !description.isEmpty { return description }
        let command = (fields["command"] ?? fields["cmd"] ?? item.input) as? String ?? ""
        let invocation = command.trimmingCharacters(in: .whitespacesAndNewlines)
            .replacingOccurrences(of: #"^(?:cd|chdir|pushd|set-location)\s+(?:/d\s+)?(?:"[^"]*"|'[^']*'|[^;&\r\n]+?)\s*(?:&&|;|\r?\n)\s*"#,
                                  with: "", options: [.regularExpression, .caseInsensitive])
            .replacingOccurrences(of: #"^(?:\w+=(?:"[^"]*"|'[^']*'|\S*)\s+)*"#, with: "", options: .regularExpression)
        guard let pattern = try? NSRegularExpression(pattern: #""([^"]*)"|'([^']*)'|([^\s;&|]+)"#) else { return "后台任务" }
        var tokens = pattern.matches(in: invocation, range: NSRange(invocation.startIndex..., in: invocation)).compactMap { match in
            (1...3).compactMap { Range(match.range(at: $0), in: invocation) }.first.map { String(invocation[$0]) }
        }
        func executable(_ token: String?) -> String {
            let name = token?.split(whereSeparator: { $0 == "/" || $0 == "\\" }).last.map(String.init) ?? ""
            return name.replacingOccurrences(of: #"\.(?:cmd|bat|exe)$"#, with: "", options: [.regularExpression, .caseInsensitive])
        }
        if executable(tokens.first).lowercased() == "corepack" { tokens.removeFirst() }
        let program = executable(tokens.first)
        if !tokens.isEmpty { tokens.removeFirst() }
        let lower = program.lowercased()
        let packageManager = ["npm", "pnpm", "yarn", "bun"].contains(lower)
        let runsTool = ["npx", "bunx"].contains(lower) || packageManager && ["exec", "x"].contains(tokens.first ?? "")
        if packageManager, ["exec", "run", "x"].contains(tokens.first ?? "") { tokens.removeFirst() }
        let next = tokens.first.flatMap { $0.hasPrefix("-") ? nil : $0 }
        let task = runsTool ? executable(next) : program
        if task.lowercased() == "vite" {
            switch runsTool ? tokens.dropFirst().first : next {
            case "build": return "Vite 构建"
            case "preview": return "Vite 预览服务器"
            default: return "Vite 开发服务器"
            }
        }
        if runsTool, !task.isEmpty { return task.range(of: #"^[\w@.+-]+$"#, options: .regularExpression) == nil ? "后台任务" : shortTaskTitle(task) }
        guard program.range(of: #"^[\w.+-]+$"#, options: .regularExpression) != nil else { return "后台任务" }
        if packageManager, let next, next.range(of: #"^[\w:@.+-]+$"#, options: .regularExpression) != nil {
            return shortTaskTitle("\(program) \(next)")
        }
        if ["node", "python", "python3", "deno", "ruby"].contains(lower),
           let next, next.range(of: #"\.[a-z0-9]+$"#, options: [.regularExpression, .caseInsensitive]) != nil {
            return shortTaskTitle(executable(next))
        }
        return shortTaskTitle(program)
    }

    private static func shortTaskTitle(_ title: String) -> String {
        let clean = title.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        return clean.count > 36 ? String(clean.prefix(35)) + "…" : clean
    }

    public static func formatWorkDuration(_ durationMs: Int?) -> String? {
        guard let durationMs, durationMs >= 1000 else { return nil }
        let seconds = Int((Double(durationMs) / 1000.0).rounded())
        if seconds < 60 { return "用时 \(seconds)秒" }
        let minutes = Int((Double(seconds) / 60.0).rounded())
        if minutes < 60 { return "用时 \(minutes)分钟" }
        let hours = minutes / 60
        let rest = minutes % 60
        return rest > 0 ? "用时 \(hours)小时\(rest)分钟" : "用时 \(hours)小时"
    }

    /// A conversation page is already classified. Group by the raw anchor, not by the first
    /// bubble's id: the placeholder can disappear and the user can guide a turn mid-reply.
    public static func conversation(_ items: [CliItem], active: Bool) -> [CliConversationTurn] {
        var turns: [CliConversationTurn] = []
        var pending: [CliItem] = []
        // Native boundary and completion records can describe the same compaction.
        // Coalesce before SwiftUI groups each visible item into its own block.
        func appendVisible(_ item: CliItem, to visible: inout [CliItem]) {
            if item.kind == .notice, item.level == .info, CliCompact.isNotice(item.text) {
                func merge(into rows: inout [CliItem]) -> Bool {
                    guard let last = rows.last, last.kind == .notice, last.level == .info,
                          CliCompact.isNotice(last.text) else { return false }
                    if item.text.count > last.text.count { rows[rows.count - 1].text = item.text }
                    return true
                }
                if merge(into: &visible) { return }
                if visible.isEmpty, let previous = turns.lastIndex(where: { !$0.items.isEmpty }),
                   merge(into: &turns[previous].items) { return }
            }
            if item.kind == .notice, item.level == .error,
               let last = visible.last, last.kind == .notice, last.level == .error {
                let prev = splitErrorRepeat(displayErrorText(last.text))
                let next = splitErrorRepeat(displayErrorText(item.text))
                if prev.base == next.base {
                    visible[visible.count - 1].text = "\(prev.base)（×\(prev.count + next.count)）"
                    return
                }
            }
            visible.append(item)
        }
        func flush(live: Bool = false) {
            guard let first = pending.first else { return }
            defer { pending.removeAll(keepingCapacity: true) }
            if let id = first.turnId, let info = pending.first(where: { $0.turnInfo != nil })?.turnInfo {
                var recoveredInSegment = info.state == .ended && info.hasDetails
                var droppedErrors = Set<Int>()
                for index in pending.indices.reversed() {
                    let item = pending[index]
                    if item.kind == .user, !isCommandRecord(item.text), !isInterruptRecord(item.text) {
                        recoveredInSegment = false
                    } else if item.kind == .assistant, !item.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                        recoveredInSegment = true
                    } else if item.kind == .notice, item.level == .error, recoveredInSegment {
                        droppedErrors.insert(index)
                    }
                }
                var visible: [CliItem] = []
                for (index, item) in pending.enumerated() {
                    switch item.kind {
                    case .assistant: if item.replyPhase == "commentary" { continue }
                    case .user: if isCommandRecord(item.text) { continue }
                    case .notice: if item.text.isEmpty || item.taskEnd != nil || droppedErrors.contains(index) { continue }
                    case .turn, .tool, .thinking: continue
                    }
                    appendVisible(item, to: &visible)
                }
                if info.state == .failed && !visible.contains(where: { $0.kind == .notice && $0.level == .error }) {
                    visible.append(CliItem(id: "failed:" + id, ts: info.endedAt ?? first.ts, kind: .notice, text: "执行失败", level: .error, turnId: id))
                }
                turns.append(CliConversationTurn(id: id, info: info, items: visible, localDetails: nil))
                return
            }
            let id = first.id
            var details: [CliItem] = []
            var visible: [CliItem] = []
            let interrupted = pending.last.map { ($0.kind == .turn && $0.phase == .aborted) || ($0.kind == .user && isInterruptRecord($0.text)) } == true
            let hasFinal = pending.contains { $0.kind == .assistant && $0.replyPhase == "final" }
            let tail = pending.last { item in
                item.kind != .turn && !(item.kind == .notice && item.level == .info) && !(item.kind == .assistant && item.replyPhase == "artifact")
            }
            let failed = tail?.kind == .notice && tail?.level == .error
            let state: CliTurnInfo.State = interrupted ? .aborted : live ? .running : failed ? .failed : .ended
            var visibleErrorIndices = Set<Int>()
            do {
                var recoveredInSegment = false
                var keptUnrecovered = false
                for index in pending.indices.reversed() {
                    let item = pending[index]
                    if item.kind == .user, !isCommandRecord(item.text), !isInterruptRecord(item.text) {
                        recoveredInSegment = false
                        keptUnrecovered = false
                    } else if item.kind == .tool || item.kind == .thinking ||
                              (item.kind == .assistant && !item.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty) {
                        recoveredInSegment = true
                    } else if item.kind == .notice, item.level == .error {
                        if !recoveredInSegment && !keptUnrecovered {
                            visibleErrorIndices.insert(index)
                            keptUnrecovered = true
                        }
                    }
                }
            }
            var provisionalId: String?
            var abortedAssistants: [CliItem] = []
            for (index, rawItem) in pending.enumerated() {
                var item = rawItem
                switch item.kind {
                case .turn: continue
                case .user:
                    if isInterruptRecord(item.text) { continue }
                    abortedAssistants.removeAll()
                case .tool, .thinking:
                    details.append(item)
                    continue
                case .notice:
                    guard !item.text.isEmpty, item.taskEnd == nil else { continue }
                    if item.level == .info && !CliCompact.isNotice(item.text) { details.append(item); continue }
                    if item.level == .error && !visibleErrorIndices.contains(index) { details.append(item); continue }
                case .assistant:
                    if item.replyPhase != "final", item.replyPhase != "artifact" {
                        let nonEmpty = !item.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                        if live, !hasFinal, !interrupted, !failed, nonEmpty {
                            if item.replyPhase == nil, item.id == tail?.id { provisionalId = item.id }
                            details.append(item)
                            if item.replyPhase == "commentary" { item.replyPhase = nil }
                        } else {
                            guard item.replyPhase == nil, !hasFinal, !interrupted, !failed, item.id == tail?.id, nonEmpty else {
                                if interrupted, nonEmpty { abortedAssistants.append(item) }
                                details.append(item)
                                continue
                            }
                            item.replyPhase = "final"
                        }
                    } else {
                        abortedAssistants.removeAll()
                    }
                }
                item.turnId = id
                appendVisible(item, to: &visible)
            }
            if interrupted {
                for var kept in abortedAssistants {
                    kept.turnId = id
                    kept.replyPhase = nil
                    appendVisible(kept, to: &visible)
                }
            }
            if interrupted, let last = pending.last {
                visible.append(CliItem(id: last.id, ts: last.ts, kind: .notice, text: "已中断", turnId: id))
            }
            if !visible.isEmpty || !details.isEmpty || live {
                let hasVisibleAssistant = visible.contains { $0.kind == .assistant }
                let info = CliTurnInfo(state: state, startedAt: first.ts, endedAt: live ? nil : pending.last?.ts,
                                       hasDetails: !details.isEmpty, revision: "",
                                       preview: live && !hasFinal && !hasVisibleAssistant ? details.last(where: { $0.kind == .assistant })?.text : nil,
                                       provisionalId: provisionalId)
                turns.append(CliConversationTurn(id: id, info: info, items: visible, localDetails: details))
            }
        }
        for item in items {
            if item.turnId != nil {
                if pending.first?.turnId != item.turnId { flush() }
                pending.append(item)
                continue
            }
            // Classic Cores delimit turns with markers, or (for older harnesses) a new prompt.
            if item.kind == .turn {
                if item.phase == .started { flush(); pending.append(item) }
                else if !pending.isEmpty || turns.last?.info.state != .aborted { pending.append(item); flush() }
                continue
            }
            if item.kind == .user {
                if isCommandRecord(item.text) || item.text.drop(while: \.isWhitespace).hasPrefix("<subagent_notification>") { continue }
                if isInterruptRecord(item.text) { pending.append(item); flush(); continue }
                if !item.queued, pending.first?.kind != .turn, !item.id.hasPrefix("guide:") { flush() }
            }
            pending.append(item)
        }
        flush(live: active)
        return turns
    }

    /// Reclassify just the open turn when its final assistant record is replaced.
    /// The caller can keep preceding rows, user anchors and translation eligibility.
    /// A projected page may also update its leading turn metadata on every chunk.
    public static func updatedLiveReply(_ last: CliConversationTurn, previous: [CliItem],
                                        items: [CliItem], active: Bool) -> CliConversationTurn? {
        guard active, last.showsProgress, previous.count == items.count,
              let old = previous.last, let reply = items.last,
              old.kind == .assistant, reply.kind == .assistant, old.replyPhase == nil, reply.replyPhase == nil,
              old.id == reply.id, old.turnId == reply.turnId,
              last.items.last?.id == reply.id, last.items.last?.kind == .assistant else { return nil }

        let start: Int
        if let turnID = reply.turnId {
            guard last.localDetails == nil, last.id == turnID else { return nil }
            start = previous.lastIndex { $0.turnId != turnID }.map { $0 + 1 } ?? 0
        } else {
            // Classic turns are named after the first raw item, including a start marker.
            guard last.localDetails != nil, let index = previous.lastIndex(where: { $0.id == last.id }) else { return nil }
            start = index
        }
        let end = items.count - 1
        guard previous[..<start] == items[..<start] else { return nil }
        if start < end {
            var first = previous[start]
            if reply.turnId != nil { first.turnInfo = items[start].turnInfo }
            guard first == items[start], previous[(start + 1)..<end] == items[(start + 1)..<end] else { return nil }
        }
        // Compaction notices can merge across a turn boundary. Never reuse a prefix
        // if a standalone classification changes the visible shape of this turn.
        let turns = conversation(Array(items[start...]), active: active)
        guard turns.count == 1, let next = turns.first, next.id == last.id, next.showsProgress,
              (next.localDetails == nil) == (last.localDetails == nil),
              next.items.last?.id == reply.id, next.items.last?.kind == .assistant,
              next.items.count == last.items.count else { return nil }
        return next
    }

    public static func completedReplies(_ items: [CliItem], active: Bool) -> Set<String> {
        var ids: Set<String> = []
        var closed = !active
        for item in items.reversed() {
            if item.kind == .assistant, closed { ids.insert(item.id) }
            if item.kind == .user { closed = true }
            if item.kind == .turn { closed = item.phase != .aborted }
        }
        return ids
    }

    /// Assistant blocks that have finished streaming and can be auto-translated.
    /// Unlike turn-level completion, a block already followed by a tool/thinking/next
    /// assistant block, or explicitly marked commentary/final/artifact, or paused in waiting
    /// state, will not grow further and can translate immediately.
    public static func translatableReplies(_ items: [CliItem], running: Bool) -> Set<String> {
        var ready: Set<String> = []
        var settled = !running
        var aborted = false
        for item in items.reversed() {
            if item.kind == .turn {
                aborted = item.phase == .aborted
                settled = !aborted
                continue
            }
            if item.kind == .user {
                aborted = false
                settled = true
                continue
            }
            if item.kind == .assistant {
                let explicit = item.replyPhase == "final" || item.replyPhase == "commentary" || item.replyPhase == "artifact"
                if !aborted && (settled || explicit) { ready.insert(item.id) }
                if !aborted { settled = true }
                continue
            }
            if !aborted { settled = true }
        }
        return ready
    }

    private static let fenceMarkerRegex = try! NSRegularExpression(pattern: #"^[ \t]*(`{3,}|~{3,})"#)
    private static let fenceClosingRegex = try! NSRegularExpression(pattern: #"^[ \t]*[`~]+[ \t]*$"#)
    private static let literalProseLineRegex = try! NSRegularExpression(
        pattern: #"^(?:\s*\||\s*(?:diff --git |index [0-9a-f]+\.\.|[+-]{3} |@@ |[+-](?=\S)|[$%]\s+|(?:INFO|WARN|ERROR|DEBUG|TRACE)(?:\s|:)|\d{4}-\d{2}-\d{2}[ T]\d\d:))"#
    )
    private static let listItemProseLineRegex = try! NSRegularExpression(
        pattern: #"^\s*(?:[-*+]|\d+[.)])\s"#
    )
    private static let indentedCodeLineRegex = try! NSRegularExpression(
        pattern: #"^(?: {4}|\t)"#
    )
    private static let inlineNonProseRegex = try! NSRegularExpression(
        pattern: #"(?<!`)(`+)(?!`).*?(?<!`)\1(?!`)|\]\((?:[^()\r\n]|\([^()\r\n]*\))*\)|\]\[[^\]\r\n]*\]|</?[A-Za-z][^>\r\n]*>|https?://[^\s<>()]+|(?:[A-Za-z]:[\\/]|~[\\/]|\.{1,2}[\\/]|(?<![\w:/])/)[\w@.~-][^\s`"'<>),;]*|[\w@.-]+(?:[\\/][\w@.-]+)+|(?<![\w/\\])(?:\.?[\w-]+(?:\.[\w-]+)*)\.(?:tsx?|jsx?|mjs|cjs|json|md|mdx|css|scss|less|html?|xml|svg|png|jpe?g|webp|gif|py|rs|go|java|kts?|swift|c|cpp|h|hpp|sh|zsh|bash|ps1|bat|cmd|ya?ml|toml|ini|env|lock|sql|sqlite3?|db|txt|log|csv|pdf|exe|apk|ipa|dmg|zip|tar|gz|plist|pbxproj|xcodeproj|xcworkspace)\b|(?<![\w.-])\.(?:env|gitignore|dockerignore|npmrc|eslintrc|prettierrc)(?:\.[\w-]+)*\b|\b(?:Dockerfile|Makefile|Procfile)\b|(?<![\w-])--[A-Za-z][\w-]*|\b(?:[0-9a-f]{7,40}|[A-Z][A-Z_0-9]{2,})\b"#
    )
    private static let englishWordRegex = try! NSRegularExpression(pattern: #"[A-Za-z]{3,}"#)
    private static let englishPhraseRegex = try! NSRegularExpression(pattern: #"(?<![A-Za-z'’-])[A-Za-z]+(?:['’-][A-Za-z]+)*(?:[ \t]+[A-Za-z]+(?:['’-][A-Za-z]+)*){2,}"#)
    private static let commandStartRegex = try! NSRegularExpression(pattern: #"^\s*(?:git|npm|pnpm|yarn|npx|bun|node|python|pip|cargo|docker|kubectl|curl|sudo)\s"#)
    private static let sentenceWordRegex = try! NSRegularExpression(pattern: #"\b(?:a|an|the|this|that|i|we|you|it|is|are|was|were|will|can|please)\b"#, options: .caseInsensitive)
    private static let hanRegex = try! NSRegularExpression(pattern: #"\p{Han}"#)
    private static let letterRegex = try! NSRegularExpression(pattern: #"\p{L}"#)

    private static func stripProseLines(_ source: String) -> [String] {
        var out: [String] = []
        var fence: String?
        for rawLine in source.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline) {
            let line = String(rawLine)
            let range = NSRange(line.startIndex..., in: line)
            let mark: String? = fenceMarkerRegex.firstMatch(in: line, range: range).flatMap { match in
                Range(match.range(at: 1), in: line).map { String(line[$0]) }
            }
            if let openFence = fence {
                if let mark,
                   mark.first == openFence.first,
                   mark.count >= openFence.count,
                   fenceClosingRegex.firstMatch(in: line, range: range) != nil {
                    fence = nil
                }
                continue
            }
            if let mark { fence = mark; continue }
            if indentedCodeLineRegex.firstMatch(in: line, range: range) != nil &&
                listItemProseLineRegex.firstMatch(in: line, range: range) == nil { continue }
            if literalProseLineRegex.firstMatch(in: line, range: range) != nil ||
                commandStartRegex.firstMatch(in: line, range: range) != nil { continue }
            let cleaned = inlineNonProseRegex.stringByReplacingMatches(in: line, range: range, withTemplate: " ")
                .trimmingCharacters(in: .whitespacesAndNewlines)
            if !cleaned.isEmpty { out.append(cleaned) }
        }
        return out
    }

    private static func hasEnglishProse(_ prose: String) -> Bool {
        let range = NSRange(prose.startIndex..., in: prose)
        guard englishWordRegex.firstMatch(in: prose, range: range) != nil else { return false }
        guard hanRegex.firstMatch(in: prose, range: range) != nil else { return true }
        return englishPhraseRegex.matches(in: prose, range: range).contains { match in
            guard let bounds = Range(match.range, in: prose) else { return false }
            let phrase = String(prose[bounds])
            let span = NSRange(phrase.startIndex..., in: phrase)
            guard commandStartRegex.firstMatch(in: phrase, range: span) == nil else { return false }
            let words = phrase.split(whereSeparator: \.isWhitespace)
            if words.count == 3 && sentenceWordRegex.firstMatch(in: phrase, range: span) == nil { return false }
            return words.filter { $0.first?.isLowercase == true }.count >= 2
        }
    }

    public static func hasEnglishCandidate(_ source: String) -> Bool {
        stripProseLines(source).contains { line in
            englishWordRegex.firstMatch(in: line, range: NSRange(line.startIndex..., in: line)) != nil
        }
    }

    public static func canOfferManualTranslation(_ source: String) -> Bool {
        let prose = stripProseLines(source).joined(separator: "\n")
        let range = NSRange(prose.startIndex..., in: prose)
        guard hasEnglishProse(prose) else { return false }
        let letters = letterRegex.numberOfMatches(in: prose, range: range)
        guard letters > 0 else { return false }
        let han = hanRegex.numberOfMatches(in: prose, range: range)
        return han * 2 < letters
    }

    /// An id already shown is replaced in place; a new id goes after the last item that is not newer. `reset` swaps the list.
    public static func merge(_ existing: [CliItem], _ incoming: [CliItem], reset: Bool = false, appendInRecordOrder: Bool = false) -> [CliItem] {
        if reset { return dedupe(incoming) }
        var out = existing
        var index = Dictionary(out.enumerated().map { ($1.id, $0) }, uniquingKeysWith: { a, _ in a })
        for item in incoming {
            if let at = index[item.id] { out[at] = item; continue }
            var position = out.count
            while !appendInRecordOrder && position > 0 && out[position - 1].ts > item.ts { position -= 1 }
            if position == out.count {
                out.append(item); index[item.id] = position
            } else {
                out.insert(item, at: position)
                index = Dictionary(out.enumerated().map { ($1.id, $0) }, uniquingKeysWith: { a, _ in a })
            }
        }
        return out
    }

    private static let staleResetToleranceMs: Int = 5_000

    /// A reset page (the newest page sent again). When it starts at an item already shown, everything before
    /// that item stays, so earlier pages the reader loaded survive; `kept` says so. A page that shares nothing
    /// with the list replaces it.
    public static func reset(_ existing: [CliItem], _ incoming: [CliItem]) -> (items: [CliItem], kept: Bool) {
        let page = dedupe(incoming)
        guard let first = page.first, let at = existing.firstIndex(where: { $0.id == first.id }), at > 0 else { return (page, false) }
        let fresh = Set(page.map(\.id))
        let tailAfter = existing[at...].filter { !fresh.contains($0.id) }
        let maxPageTs = page.map(\.ts).max() ?? 0
        if maxPageTs > 0, tailAfter.contains(where: { $0.kind == .user && $0.ts > maxPageTs + staleResetToleranceMs }) {
            let byId = Dictionary(uniqueKeysWithValues: page.map { ($0.id, $0) })
            return (existing.map { byId[$0.id] ?? $0 }, true)
        }
        return (existing[..<at].filter { !fresh.contains($0.id) } + page, true)
    }

    /// Canonical transcript state governed by `(epoch, seq)`.
    public struct SyncState: Sendable, Equatable {
        public var epoch: Int
        public var items: [CliItem]
        public var more: Bool
        public init(epoch: Int = 0, items: [CliItem] = [], more: Bool = false) {
            self.epoch = epoch; self.items = items; self.more = more
        }
    }

    private static func seqBounds(_ items: [CliItem]) -> (min: Int, max: Int)? {
        var minSeq = Int.max
        var maxSeq = 0
        for item in items {
            if let seq = item.seq, seq > 0 {
                if seq < minSeq { minSeq = seq }
                if seq > maxSeq { maxSeq = seq }
            }
        }
        return maxSeq > 0 ? (minSeq, maxSeq) : nil
    }

    /// Applies an incremental `(epoch, seq, removeIds)` update atomically.
    /// Stale epochs are dropped; `removeIds` are deleted before `items` are upserted;
    /// items with positive `seq` are positioned strictly by `seq` (never wall-clock `ts`).
    public static func applyDelta(
        _ state: SyncState,
        items: [CliItem],
        removeIds: [String]? = nil,
        epoch: Int? = nil,
        more: Bool? = nil
    ) -> SyncState {
        if let epoch, state.epoch > 0, epoch < state.epoch { return state }
        let nextEpoch = epoch.map { max(state.epoch, $0) } ?? state.epoch
        let nextMore = more ?? state.more

        var out = state.items
        if let removeIds, !removeIds.isEmpty {
            let removed = Set(removeIds)
            out.removeAll { removed.contains($0.id) }
        }
        // A single in-place stream update needs only the first matching ID. Leave sequence
        // changes and batches to the ordered merge below.
        if items.count == 1, let item = items.first,
           let at = out.firstIndex(where: { $0.id == item.id }), out[at].seq == item.seq {
            if out[at] != item { out[at] = item }
            return SyncState(epoch: nextEpoch, items: out, more: nextMore)
        }
        if !items.isEmpty {
            var index = Dictionary(out.enumerated().map { ($1.id, $0) }, uniquingKeysWith: { a, _ in a })
            for item in items {
                if let at = index[item.id] {
                    let existing = out[at]
                    if existing == item { continue }
                    let prevSeq = existing.seq ?? 0
                    let nextSeq = item.seq ?? 0
                    if prevSeq > 0, nextSeq > 0, prevSeq != nextSeq {
                        out.remove(at: at)
                        var pos = out.count
                        while pos > 0 && (out[pos - 1].seq ?? 0) > nextSeq { pos -= 1 }
                        out.insert(item, at: pos)
                        index = Dictionary(out.enumerated().map { ($1.id, $0) }, uniquingKeysWith: { a, _ in a })
                    } else {
                        out[at] = item
                    }
                    continue
                }
                let itemSeq = item.seq ?? 0
                var position = out.count
                if itemSeq > 0 {
                    while position > 0 && (out[position - 1].seq ?? 0) > itemSeq { position -= 1 }
                }
                if position == out.count {
                    out.append(item)
                    index[item.id] = position
                } else {
                    out.insert(item, at: position)
                    index = Dictionary(out.enumerated().map { ($1.id, $0) }, uniquingKeysWith: { a, _ in a })
                }
            }
        }
        return SyncState(epoch: nextEpoch, items: out, more: nextMore)
    }

    /// Applies an authoritative newest-page snapshot (HTTP `cliItems`, WS `cachedItems`, or WS `reset`).
    /// - Stale `epoch` (< `state.epoch`): dropped.
    /// - Strictly newer `epoch` (> `state.epoch` when `state.epoch > 0`): genuine rewind/truncation, clean replace.
    /// - Same `epoch` with positive `seq`: interval reconciliation preserving older pages `< minP`
    ///   and newer live deltas `> maxP` when intervals overlap, or clean replace on a disjoint gap.
    /// - Legacy unsequenced payloads fall back to `reset(_:_:)`.
    public static func applySnapshot(
        _ state: SyncState,
        items: [CliItem],
        more: Bool,
        epoch: Int? = nil
    ) -> SyncState {
        if let epoch, state.epoch > 0, epoch < state.epoch { return state }
        let nextEpoch = epoch.map { max(state.epoch, $0) } ?? state.epoch
        let page = dedupe(items)

        if let epoch, state.epoch > 0, epoch > state.epoch {
            return SyncState(epoch: epoch, items: page, more: more)
        }
        if page.isEmpty {
            if !state.items.isEmpty {
                return SyncState(epoch: nextEpoch, items: state.items, more: state.more)
            }
            return SyncState(epoch: nextEpoch, items: state.items, more: more)
        }
        // Projected snapshots replace *whole turns*, including the old provisional tail or
        // placeholder even when its seq lies outside the new page's visible interval.
        if let anchor = page.first?.turnId {
            let sameFeed = state.items.first?.turnId != nil && (state.epoch == 0 || nextEpoch == state.epoch)
            let at = sameFeed ? state.items.firstIndex(where: { $0.turnId == anchor }) : nil
            var merged = if let at, at > 0 { Array(state.items[..<at]) + page } else { page }
            if sameFeed, let bounds = seqBounds(page) {
                let covered = Set(page.compactMap(\.turnId))
                // A delayed same-epoch refresh must not hide a newer live turn. A shorter
                // reset for the *same* turn must still retract tentative text.
                let after = state.items.filter { item in
                    guard (item.seq ?? 0) > bounds.max else { return false }
                    if let turnId = item.turnId, covered.contains(turnId) { return false }
                    return true
                }
                if !after.isEmpty && after.count == state.items.count {
                    return nextEpoch == state.epoch ? state : SyncState(epoch: nextEpoch, items: state.items, more: state.more)
                }
                merged.append(contentsOf: after)
            }
            let nextMore = (at ?? 0) > 0 ? state.more : more
            return SyncState(epoch: nextEpoch, items: merged, more: nextMore)
        }
        if let pageBounds = seqBounds(page) {
            guard let existingBounds = seqBounds(state.items) else {
                return SyncState(epoch: nextEpoch, items: page, more: more)
            }
            if pageBounds.max < existingBounds.min {
                return SyncState(epoch: nextEpoch, items: state.items, more: state.more)
            }
            if existingBounds.max < pageBounds.min {
                return SyncState(epoch: nextEpoch, items: page, more: more)
            }
            let freshIds = Set(page.map(\.id))
            let before = state.items.filter { ($0.seq ?? 0) > 0 && ($0.seq ?? 0) < pageBounds.min && !freshIds.contains($0.id) }
            let after = state.items.filter { ($0.seq ?? 0) > pageBounds.max && !freshIds.contains($0.id) }
            let nextMore = before.isEmpty ? more : state.more
            return SyncState(epoch: nextEpoch, items: before + page + after, more: nextMore)
        }
        let next = reset(state.items, page)
        let nextMore = next.kept ? state.more : more
        return SyncState(epoch: nextEpoch, items: next.items, more: nextMore)
    }

    /// Match the prompts shown in the transcript, excluding CLI bookkeeping and interruptions.
    public static func userTurns(_ items: [CliItem]) -> Int {
        items.reduce(0) { count, item in
            guard item.kind == .user, !isCommandRecord(item.text), !isInterruptRecord(item.text) else { return count }
            return count + 1
        }
    }

    /// A projected page already holds full turns. Never cut through one when closing a session.
    static func cachedSuffix(_ items: [CliItem]) -> [CliItem] {
        guard items.first?.turnId != nil else { return Array(items.suffix(200)) }
        var turns = Set<String>()
        for index in items.indices.reversed() {
            if let id = items[index].turnId, turns.insert(id).inserted, turns.count > CoreClient.cliPageSize {
                return Array(items[(index + 1)...])
            }
        }
        return items
    }

    /// Keep the usual six-page prefetch only for classic pages unless the tail still has no prompt.
    static func shouldLoadEarlierTurns(_ items: [CliItem], pages: Int) -> Bool {
        guard !items.isEmpty, items.first?.turnId == nil, pages < 24 else { return false }
        let turns = userTurns(items)
        return turns == 0 || (turns < 3 && pages < 6)
    }

    /// An older page goes in front; items already shown win over the page's copy.
    public static func prepend(_ existing: [CliItem], _ older: [CliItem]) -> [CliItem] {
        let shown = Set(existing.map(\.id))
        return dedupe(older).filter { !shown.contains($0.id) } + existing
    }

    static func dedupe(_ items: [CliItem]) -> [CliItem] {
        var seen = Set<String>()
        return items.filter { seen.insert($0.id).inserted }
    }

    /// One block per user or assistant message and notice, and one for each run of tool calls and thinking.
    /// A turn marker only matters when the turn was interrupted.
    public static func group(_ items: [CliItem]) -> [CliBlock] {
        var blocks: [CliBlock] = []
        for item in items {
            switch item.kind {
            // a `/model` switch and other commands leave bookkeeping records, not the user's words
            case .user:
                guard !isCommandRecord(item.text) else { continue }
                // the line Claude Code records when the user stops a turn is not the user's words
                if isInterruptRecord(item.text) { blocks.append(.notice(id: item.id, level: .info, text: "你已中断本次请求")); continue }
                var shown = item
                if item.pasteRanges == nil { shown.text = unwrapPastedContent(item.text) }
                blocks.append(.user(shown))
            case .assistant: blocks.append(.assistant(item))
            case .tool, .thinking:
                if case .activity(let id, let run)? = blocks.last { blocks[blocks.count - 1] = .activity(id: id, items: run + [item]) }
                else { blocks.append(.activity(id: item.id, items: [item])) }
            case .notice:
                guard !item.text.isEmpty else { continue }
                if item.level == .info, CliCompact.isNotice(item.text),
                   case .notice(let id, .info, let lastText)? = blocks.last, CliCompact.isNotice(lastText) {
                    if item.text.count > lastText.count { blocks[blocks.count - 1] = .notice(id: id, level: .info, text: item.text) }
                    continue
                }
                if item.level == .error {
                    let text = displayErrorText(item.text)
                    if case .notice(let id, .error, let lastText)? = blocks.last {
                        let prev = splitErrorRepeat(lastText)
                        let next = splitErrorRepeat(text)
                        if prev.base == next.base {
                            blocks[blocks.count - 1] = .notice(id: id, level: .error, text: "\(prev.base)（×\(prev.count + next.count)）")
                            continue
                        }
                    }
                    blocks.append(.notice(id: item.id, level: .error, text: text))
                } else {
                    blocks.append(.notice(id: item.id, level: item.level, text: item.text))
                }
            case .turn: if item.phase == .aborted { blocks.append(.notice(id: item.id, level: .info, text: "已中断")) }
            }
        }
        return blocks
    }

    /// The last assistant block of each reply: its conclusion. Only it carries copy and branch; the text the agent
    /// wrote between its steps does not (same rule as the web client).
    public static func replyTails(_ blocks: [CliBlock]) -> Set<String> {
        var tails = Set<String>()
        var last: String?
        for block in blocks {
            switch block {
            case .user: if let last { tails.insert(last) }; last = nil
            case .assistant(let item): last = item.id
            default: break
            }
        }
        if let last { tails.insert(last) }
        return tails
    }

    /// Claude Code records text that reached it as a paste inside `<pasted_content id="…">` tags (the closing tag
    /// repeats the id); the tags are not the user's words (same rule as the web client).
    public static func unwrapPastedContent(_ text: String) -> String {
        guard text.contains("pasted_content") else { return text }
        let unwrapped = text.replacingOccurrences(of: #"</?pasted_content(?:\s+id="[^"<>\n]*")?\s*>"#, with: "", options: .regularExpression)
        return unwrapped == text ? text : unwrapped.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private static let replyMarkerRegex = try! NSRegularExpression(pattern: #"(?:^|\r?\n)[ \t]*<!--\s*reply(?:\s+\d+)?\s*-->[ \t]*(?:\r?\n|$)"#, options: .caseInsensitive)
    private static let quoteChipMarkerRegex = try! NSRegularExpression(pattern: #"@\[Quote(?::|\])"#, options: .caseInsensitive)
    private static let commandRecordRegex = try! NSRegularExpression(pattern: #"^\s*(?:<(command-name|command-message|command-args|local-command-stdout|local-command-stderr|local-command-caveat)>[\s\S]*?</\1>\s*)+$"#)
    private static let leadingMemoryContextRegex = try! NSRegularExpression(pattern: #"^\s*<nexbot-memory-context\b[^>]*>([\s\S]*?)(?:</nexbot-memory-context>\s*|$)"#)
    private static let escapedMemoryCloseRegex = try! NSRegularExpression(pattern: #"<\\/nexbot-memory-context"#, options: .caseInsensitive)
    private static let memoryHeadingRegex = try! NSRegularExpression(pattern: #"^#{1,3}\s*NexBot\s+(自动召回记忆|项目记忆摘要)(?:[（(]([^）)]+)[）)])?\s*$"#)
    private static let memoryBulletRegex = try! NSRegularExpression(pattern: #"^-\s*\[([^\]]+)\]\s*(.+)$"#)
    private static let memoryMarkdownHeadingRegex = try! NSRegularExpression(pattern: #"^#{1,3}\s*"#)
    private static let memorySpacesRegex = try! NSRegularExpression(pattern: #"\s+"#)
    private static let memoryTrailingPunctRegex = try! NSRegularExpression(pattern: #"[。！!.?？]+$"#)

    private static let memoryKindLabels: [CliRecalledMemoryKind: String] = [
        .decision: "决策",
        .rule: "规范",
        .lesson: "经验",
        .fact: "事实",
        .observation: "观察",
    ]

    private static func comparableMemoryText(_ text: String) -> String {
        let collapsed = memorySpacesRegex.stringByReplacingMatches(
            in: text,
            range: NSRange(text.startIndex..., in: text),
            withTemplate: " "
        )
        return memoryTrailingPunctRegex.stringByReplacingMatches(
            in: collapsed,
            range: NSRange(collapsed.startIndex..., in: collapsed),
            withTemplate: ""
        ).trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// Extracts an automatically prepended `<nexbot-memory-context>` envelope from a user prompt
    /// (same rule as `parseLeadingMemoryContext` in `shared/cli-agents.ts`).
    public static func parseLeadingMemoryContext(_ raw: String) -> (text: String, memory: CliRecalledMemoryContext?) {
        guard !raw.isEmpty, raw.contains("<nexbot-memory-context") else {
            return (raw, nil)
        }
        let base = unwrapPastedContent(raw)
        let normalized = base.contains("\r")
            ? base.replacingOccurrences(of: "\r\n", with: "\n").replacingOccurrences(of: "\r", with: "\n")
            : base
        guard let match = leadingMemoryContextRegex.firstMatch(
            in: normalized,
            range: NSRange(normalized.startIndex..., in: normalized)
        ),
        let fullRange = Range(match.range(at: 0), in: normalized),
        let innerRange = Range(match.range(at: 1), in: normalized) else {
            return (raw, nil)
        }

        let rawBlock = String(normalized[fullRange]).trimmingCharacters(in: .whitespacesAndNewlines)
        let rawInner = String(normalized[innerRange])
        let inner = escapedMemoryCloseRegex.stringByReplacingMatches(
            in: rawInner,
            range: NSRange(rawInner.startIndex..., in: rawInner),
            withTemplate: "</nexbot-memory-context"
        ).trimmingCharacters(in: .whitespacesAndNewlines)
        var rest = String(normalized[fullRange.upperBound...])
        while rest.first == "\n" { rest.removeFirst() }
        guard !inner.isEmpty else {
            return (rest, nil)
        }

        var mode: CliRecalledMemoryContext.Mode = .recall
        var heading = "自动召回记忆"
        var project: String? = nil
        var items: [CliRecalledMemoryItem] = []

        for rawLine in inner.split(separator: "\n", omittingEmptySubsequences: true) {
            let line = rawLine.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !line.isEmpty else { continue }
            let lineRange = NSRange(line.startIndex..., in: line)
            if let headMatch = memoryHeadingRegex.firstMatch(in: line, range: lineRange),
               let headRange = Range(headMatch.range(at: 1), in: line) {
                heading = String(line[headRange])
                mode = heading.contains("摘要") ? .index : .recall
                if headMatch.range(at: 2).location != NSNotFound,
                   let projRange = Range(headMatch.range(at: 2), in: line) {
                    let parsedProject = String(line[projRange]).trimmingCharacters(in: .whitespacesAndNewlines)
                    project = parsedProject.isEmpty ? nil : parsedProject
                }
                continue
            }
            if let bullet = memoryBulletRegex.firstMatch(in: line, range: lineRange),
               let tagRange = Range(bullet.range(at: 1), in: line),
               let bodyRange = Range(bullet.range(at: 2), in: line) {
                let rawTag = String(line[tagRange]).trimmingCharacters(in: .whitespacesAndNewlines)
                let body = String(line[bodyRange]).trimmingCharacters(in: .whitespacesAndNewlines)
                var kind: CliRecalledMemoryKind = .fact
                var kindLabel = rawTag
                var kbSlug: String? = nil
                if rawTag.hasPrefix("知识库:") {
                    kind = .kb
                    kindLabel = "知识库"
                    let slug = String(rawTag.dropFirst("知识库:".count)).trimmingCharacters(in: .whitespacesAndNewlines)
                    kbSlug = slug.isEmpty ? nil : slug
                } else if let parsedKind = CliRecalledMemoryKind(rawValue: rawTag.lowercased()),
                          let label = memoryKindLabels[parsedKind] {
                    kind = parsedKind
                    kindLabel = label
                }

                var title = body
                var snippet = ""
                var matchedExactRepeat = false
                let charCount = body.count
                if charCount >= 3 && charCount % 2 == 1 {
                    let mid = body.index(body.startIndex, offsetBy: charCount / 2)
                    if body[mid] == "：" {
                        let left = body[..<mid].trimmingCharacters(in: .whitespacesAndNewlines)
                        let right = body[body.index(after: mid)...].trimmingCharacters(in: .whitespacesAndNewlines)
                        if left == right {
                            title = left
                            matchedExactRepeat = true
                        }
                    }
                }
                if !matchedExactRepeat, let sep = body.firstIndex(of: "："), sep > body.startIndex {
                    title = body[..<sep].trimmingCharacters(in: .whitespacesAndNewlines)
                    snippet = body[body.index(after: sep)...].trimmingCharacters(in: .whitespacesAndNewlines)
                }
                if !snippet.isEmpty && comparableMemoryText(snippet) == comparableMemoryText(title) {
                    snippet = ""
                }
                items.append(CliRecalledMemoryItem(
                    kind: kind,
                    kindLabel: kindLabel,
                    kbSlug: kbSlug,
                    title: title,
                    snippet: snippet
                ))
            } else if memoryMarkdownHeadingRegex.firstMatch(in: line, range: lineRange) == nil {
                items.append(CliRecalledMemoryItem(
                    kind: .fact,
                    kindLabel: "记忆",
                    kbSlug: nil,
                    title: line,
                    snippet: ""
                ))
            }
        }

        guard !items.isEmpty else {
            return (rest, nil)
        }
        return (rest, CliRecalledMemoryContext(mode: mode, heading: heading, project: project, items: items, raw: rawBlock))
    }

    /// Removes any leading `<nexbot-memory-context>` block from a user message.
    public static func stripLeadingMemoryContext(_ raw: String) -> String {
        parseLeadingMemoryContext(raw).text
    }

    public static func hasUserQuoteMarkup(_ text: String) -> Bool {
        if text.contains("<!--"),
           replyMarkerRegex.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)) != nil {
            return true
        }
        if text.contains("@["),
           quoteChipMarkerRegex.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)) != nil {
            return true
        }
        return false
    }

    /// Parses Claude Code `<!-- reply N -->` quote-replies and Antigravity `@[Quote]` markers into structured parts
    /// (same rule as the web client). Plain messages pass through untouched.
    public static func parseUserMessageParts(_ text: String) -> [CliUserMessagePart] {
        guard hasUserQuoteMarkup(text) else {
            return text.isEmpty ? [] : [.text([.text(text)])]
        }
        let normalized = text
            .replacingOccurrences(of: "\r\n", with: "\n")
            .replacingOccurrences(of: "\r", with: "\n")
        if normalized.range(of: #"(?:^|\n)[ \t]*<!--\s*reply(?:\s+\d+)?\s*-->[ \t]*(?:\n|$)"#, options: [.regularExpression, .caseInsensitive]) == nil {
            var parts: [CliUserMessagePart] = []
            appendUserTextChunk(normalized, into: &parts)
            return parts
        }
        let lines = normalized.split(separator: "\n", omittingEmptySubsequences: false).map(String.init)
        let quoteLineRegex = try? NSRegularExpression(pattern: #"^[ \t]*>[ \t]?(.*)$"#)
        var parts: [CliUserMessagePart] = []
        var textLines: [String] = []
        func flushText() {
            while let first = textLines.first, first.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                textLines.removeFirst()
            }
            while let last = textLines.last, last.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                textLines.removeLast()
            }
            if !textLines.isEmpty {
                appendUserTextChunk(textLines.joined(separator: "\n"), into: &parts)
            }
            textLines.removeAll()
        }
        var i = 0
        while i < lines.count {
            if lines[i].range(of: #"^[ \t]*<!--\s*reply(?:\s+\d+)?\s*-->[ \t]*$"#, options: [.regularExpression, .caseInsensitive]) != nil {
                flushText()
                i += 1
                while i < lines.count, lines[i].trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    i += 1
                }
                var quoteLines: [String] = []
                while i < lines.count {
                    let line = lines[i]
                    if let regex = quoteLineRegex,
                       let match = regex.firstMatch(in: line, range: NSRange(line.startIndex..., in: line)),
                       let range = Range(match.range(at: 1), in: line) {
                        quoteLines.append(String(line[range]))
                        i += 1
                    } else {
                        break
                    }
                }
                while let last = quoteLines.last, last.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    quoteLines.removeLast()
                }
                let quoteText = quoteLines.joined(separator: "\n").trimmingCharacters(in: .whitespacesAndNewlines)
                if !quoteText.isEmpty {
                    parts.append(.quote(quoteText))
                }
                while i < lines.count, lines[i].trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    i += 1
                }
                continue
            }
            textLines.append(lines[i])
            i += 1
        }
        flushText()
        return parts
    }

    public static func isPlainUserMessageParts(_ parts: [CliUserMessagePart]) -> Bool {
        guard parts.count == 1,
              case .text(let segments) = parts[0],
              segments.count == 1,
              case .text = segments[0] else {
            return false
        }
        return true
    }

    private static let annotationOpen = "引用「"
    private static let annotationMid = "」\n注释："

    private static func findNextAnnotationOpen(in text: String, from start: String.Index) -> String.Index? {
        var searchStart = start
        while searchStart < text.endIndex {
            guard let openRange = text.range(of: annotationOpen, range: searchStart..<text.endIndex) else {
                return nil
            }
            let idx = openRange.lowerBound
            let atBoundary: Bool
            if idx == text.startIndex {
                atBoundary = true
            } else if let prev1 = text.index(idx, offsetBy: -1, limitedBy: text.startIndex),
                      let prev2 = text.index(prev1, offsetBy: -1, limitedBy: text.startIndex),
                      text[prev2..<idx] == "\n\n" {
                atBoundary = true
            } else {
                atBoundary = false
            }
            if atBoundary,
               let midRange = text.range(of: annotationMid, range: openRange.upperBound..<text.endIndex) {
                let between = text[openRange.upperBound..<midRange.lowerBound]
                if !between.contains("\n\n" + annotationOpen) {
                    return idx
                }
            }
            searchStart = openRange.upperBound
        }
        return nil
    }

    /// Splits serialized inline annotations (`引用「...」\n注释：...`) out of a sent user message
    /// while leaving side-chat quotes (`引用「...」\n\n...`) and plain text untouched (same rule as the web client).
    public static func parseSentAnnotations(_ raw: String) -> (text: String, annotations: [CliSentAnnotation]) {
        guard raw.contains(annotationOpen), raw.contains("注释：") else {
            return (raw, [])
        }
        let normalized = raw.contains("\r")
            ? raw.replacingOccurrences(of: "\r\n", with: "\n").replacingOccurrences(of: "\r", with: "\n")
            : raw
        guard normalized.contains(annotationMid) else {
            return (raw, [])
        }
        var annotations: [CliSentAnnotation] = []
        var textChunks: [String] = []
        var cursor = normalized.startIndex

        while cursor < normalized.endIndex {
            guard let openAt = findNextAnnotationOpen(in: normalized, from: cursor) else {
                let rest = normalized[cursor...].trimmingCharacters(in: .whitespacesAndNewlines)
                if !rest.isEmpty { textChunks.append(rest) }
                break
            }

            let before = normalized[cursor..<openAt].trimmingCharacters(in: .whitespacesAndNewlines)
            if !before.isEmpty { textChunks.append(before) }

            let quoteStart = normalized.index(openAt, offsetBy: annotationOpen.count)
            guard let midRange = normalized.range(of: annotationMid, range: quoteStart..<normalized.endIndex) else {
                let rest = normalized[openAt...].trimmingCharacters(in: .whitespacesAndNewlines)
                if !rest.isEmpty { textChunks.append(rest) }
                break
            }
            let quote = String(normalized[quoteStart..<midRange.lowerBound])
            let bodyStart = midRange.upperBound

            var bodyEnd = normalized.endIndex
            if let nextOpen = findNextAnnotationOpen(in: normalized, from: bodyStart),
               let sepStart = normalized.index(nextOpen, offsetBy: -2, limitedBy: bodyStart) {
                bodyEnd = min(bodyEnd, sepStart)
            }
            if let attachRange = normalized.range(
                of: #"\n\n(?=(?:附件|文件|图片|视频)：)"#,
                options: .regularExpression,
                range: bodyStart..<normalized.endIndex
            ) {
                bodyEnd = min(bodyEnd, attachRange.lowerBound)
            }

            let body = normalized[bodyStart..<bodyEnd].trimmingCharacters(in: .whitespacesAndNewlines)
            if !body.isEmpty {
                annotations.append(CliSentAnnotation(quote: quote, body: body))
            } else {
                let verbatim = normalized[openAt..<bodyEnd].trimmingCharacters(in: .whitespacesAndNewlines)
                if !verbatim.isEmpty { textChunks.append(verbatim) }
            }

            cursor = bodyEnd
            while cursor < normalized.endIndex, normalized[cursor] == "\n" {
                cursor = normalized.index(after: cursor)
            }
        }

        guard !annotations.isEmpty else { return (raw, []) }
        return (textChunks.joined(separator: "\n\n"), annotations)
    }

    /// Clean preview of a user message for session titles and timelines: unwraps `<pasted_content>`, strips
    /// `<nexbot-memory-context>`, and prefers the user's own reply text over quote/reply markup (same rule as the web client).
    public static func summarizeUserMessage(_ text: String) -> String {
        let unwrapped = stripLeadingMemoryContext(unwrapPastedContent(text))
        let parsedAnn = parseSentAnnotations(unwrapped)
        let source = parsedAnn.annotations.isEmpty ? unwrapped : parsedAnn.text
        if source.isEmpty {
            return parsedAnn.annotations.isEmpty ? "" : "\(parsedAnn.annotations.count) 条注释"
        }
        guard hasUserQuoteMarkup(source) else {
            return parsedAnn.annotations.isEmpty ? source : "\(source) · \(parsedAnn.annotations.count) 条注释"
        }
        let parts = parseUserMessageParts(source)
        var textChunks: [String] = []
        var firstQuote = ""
        var sawChip = false
        for part in parts {
            switch part {
            case .quote(let quote):
                let collapsed = quote.replacingOccurrences(of: #"\s+"#, with: " ", options: .regularExpression)
                    .trimmingCharacters(in: .whitespacesAndNewlines)
                if firstQuote.isEmpty, !collapsed.isEmpty {
                    firstQuote = collapsed
                }
            case .text(let segments):
                var pieceParts: [String] = []
                for segment in segments {
                    switch segment {
                    case .quoteChip:
                        sawChip = true
                    case .text(let raw):
                        let cleaned = raw.replacingOccurrences(of: #"\s+"#, with: " ", options: .regularExpression)
                            .trimmingCharacters(in: .whitespacesAndNewlines)
                        if !cleaned.isEmpty {
                            pieceParts.append(cleaned)
                        }
                    }
                }
                if !pieceParts.isEmpty {
                    textChunks.append(pieceParts.joined(separator: " "))
                }
            }
        }
        let summary: String
        if !textChunks.isEmpty {
            summary = textChunks.joined(separator: " ")
        } else if !firstQuote.isEmpty {
            summary = firstQuote
        } else {
            summary = sawChip ? "引用消息" : ""
        }
        if summary.isEmpty, !parsedAnn.annotations.isEmpty {
            return "\(parsedAnn.annotations.count) 条注释"
        }
        return parsedAnn.annotations.isEmpty ? summary : "\(summary) · \(parsedAnn.annotations.count) 条注释"
    }

    private static func appendUserTextChunk(_ rawChunk: String, into parts: inout [CliUserMessagePart]) {
        guard !rawChunk.isEmpty else { return }
        if rawChunk.range(of: #"@\[Quote(?::|\])"#, options: [.regularExpression, .caseInsensitive]) == nil {
            if !rawChunk.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                parts.append(.text([.text(rawChunk)]))
            }
            return
        }
        guard let regex = try? NSRegularExpression(pattern: #"@\[Quote(?::\s*([^\]]+))?\]"#, options: .caseInsensitive) else {
            parts.append(.text([.text(rawChunk)]))
            return
        }
        func trimLeadingHoriz(_ value: String) -> String {
            var s = value
            while s.first == " " || s.first == "\t" { s.removeFirst() }
            return s
        }
        func trimTrailingHoriz(_ value: String) -> String {
            var s = value
            while s.last == " " || s.last == "\t" { s.removeLast() }
            return s
        }
        func trimTrailingNewlines(_ value: String) -> String {
            var s = value
            while s.last == "\n" { s.removeLast() }
            return s
        }
        var segments: [CliUserInlineSegment] = []
        func flushSegments() {
            while let first = segments.first, case .text(let s) = first, s.isEmpty { segments.removeFirst() }
            while let last = segments.last, case .text(let s) = last, s.isEmpty { segments.removeLast() }
            if !segments.isEmpty {
                parts.append(.text(segments))
            }
            segments.removeAll()
        }
        let matches = regex.matches(in: rawChunk, range: NSRange(rawChunk.startIndex..., in: rawChunk))
        var cursor = rawChunk.startIndex
        var afterChip = false
        for match in matches {
            guard let fullRange = Range(match.range, in: rawChunk) else { continue }
            var before = String(rawChunk[cursor..<fullRange.lowerBound])
            if afterChip { before = trimLeadingHoriz(before) }
            let excerpt: String
            if match.range(at: 1).location != NSNotFound, let r = Range(match.range(at: 1), in: rawChunk) {
                excerpt = String(rawChunk[r]).trimmingCharacters(in: .whitespacesAndNewlines)
            } else {
                excerpt = ""
            }
            if !excerpt.isEmpty {
                before = trimTrailingNewlines(trimTrailingHoriz(before))
                if !before.isEmpty { segments.append(.text(before)) }
                flushSegments()
                parts.append(.quote(excerpt))
                afterChip = true
            } else {
                before = trimTrailingHoriz(before)
                if !before.isEmpty { segments.append(.text(before)) }
                segments.append(.quoteChip)
                afterChip = true
            }
            cursor = fullRange.upperBound
        }
        var tail = String(rawChunk[cursor...])
        if afterChip { tail = trimLeadingHoriz(tail) }
        if !tail.isEmpty { segments.append(.text(tail)) }
        flushSegments()
    }

    /// A user record that is only a CLI command's bookkeeping (same rule as the web client).
    /// "[Request interrupted by user]", or "… for tool use" when the turn was stopped at a tool (same rule as the web client).
    public static func isInterruptRecord(_ text: String) -> Bool {
        guard text.contains("Request interrupted by user") else { return false }
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed == "[Request interrupted by user]" || trimmed == "[Request interrupted by user for tool use]"
    }

    public static func isCommandRecord(_ text: String) -> Bool {
        if CliCompact.instructions(in: text) != nil { return true }
        guard text.contains("<") else { return false }
        return commandRecordRegex.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)) != nil
    }

    private static func displayErrorText(_ raw: String) -> String {
        if let reason = modelFailureReason(raw) { return "模型调用失败：" + reason }
        return raw
    }

    private static func splitErrorRepeat(_ text: String) -> (base: String, count: Int) {
        guard text.hasSuffix("）"),
              let open = text.range(of: "（×", options: .backwards) else { return (text, 1) }
        let digits = text[open.upperBound..<text.index(before: text.endIndex)]
        guard let count = Int(digits), count >= 2 else { return (text, 1) }
        return (String(text[..<open.lowerBound]), count)
    }

    /// Why a model call failed, in a few words, for an error the CLI recorded ("API Error: …"); nil for any other notice.
    /// The provider's raw wording is never shown (same rule as the web client).
    public static func modelFailureReason(_ text: String) -> String? {
        let raw = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !raw.isEmpty else { return nil }
        func has(_ pattern: String) -> Bool { raw.range(of: pattern, options: [.regularExpression, .caseInsensitive]) != nil }
        let apiPrefixed = has(#"^(api error|api_error)\b|request rejected|overloaded_error|rate_limit_error|authentication_error|invalid_request_error|\bHTTP (4|5)\d\d\b"#)
        let bareTransportOrServer = !raw.hasPrefix("{") && has(#"\b(?:connection (?:error|reset|closed|lost|refused|timed out)|fetch failed|premature close|stream disconnected|socket hang up|terminated|internal server error|bad gateway|service unavailable|gateway timeout|too many requests|rate[\s_-]?limit(?:ed| exceeded)?|request timed out|timed out|overloaded|ECONNRESET|ECONNREFUSED|ECONNABORTED|ETIMEDOUT|ENOTFOUND|EAI_AGAIN|EPIPE)\b"#)
        guard apiPrefixed || bareTransportOrServer else { return nil }
        var status = 0
        if let match = raw.range(of: #"\b[1-5]\d\d\b"#, options: .regularExpression) { status = Int(raw[match]) ?? 0 }
        if has("credit|quota|usage limit|billing|balance|insufficient|余额|额度") { return "模型服务的额度已用完" }
        if status == 429 || has("rate.?limit|too many requests") { return "模型服务请求太频繁，被限流了" }
        // Anthropic's answer to an address it does not serve, before it looks at any key.
        if status == 403 && has("request not allowed") { return "模型服务拒绝了当前网络，请检查代理" }
        if status == 401 || status == 403 || has("authentication|api key|unauthori[sz]ed|forbidden|permission") { return "模型服务的密钥无效或没有权限" }
        if has("context|too long|maximum.*tokens|prompt is too long") { return "对话内容超出了模型的上下文长度" }
        if status == 404 || has("model.*not.*(found|exist|available)") { return "找不到这个模型，请换一个模型" }
        if status == 408 || status == 504 || has("gateway timeout|request timed out|timed out|ETIMEDOUT") { return "模型服务响应超时" }
        if status == 529 || status >= 500 || has("overloaded|unavailable|internal server|bad gateway") { return "模型服务暂时不可用" }
        if has(#"timeout|ECONN|ENOTFOUND|EAI_AGAIN|EPIPE|network|fetch failed|socket|connection (?:error|reset|closed|lost|refused)|premature close|stream disconnected|\bterminated\b"#) { return "连接不上模型服务" }
        return "模型服务返回了错误"
    }

    /// First line of a tool's input, cut for a one-line summary.
    public static func toolSummary(_ input: String, max: Int = 120) -> String {
        let line = input.trimmingCharacters(in: .whitespacesAndNewlines).split(omittingEmptySubsequences: false, whereSeparator: \.isNewline).first.map(String.init) ?? ""
        return line.count > max ? String(line.prefix(max - 1)) + "…" : line
    }

    public static func toolStatusText(_ status: CliToolStatus) -> String {
        switch status { case .running: "运行中"; case .ok: "完成"; case .error: "失败" }
    }
}

// MARK: Requests

public struct CliRequestRecord: Sendable, Hashable, Identifiable {
    public var view: CliRequest
    public var closed: Bool
    /// Optimistically closed locally while the background answer request is still settling.
    public var optimistic: Bool
    /// True once Core confirmed resolution via WebSocket (`request.resolved`).
    public var serverConfirmed: Bool
    /// Reopened after a background answer failed; display minimized instead of re-popping a modal.
    public var reopenedAfterFailure: Bool
    /// What this app answered, when it was this app.
    public var decision: CliDecision?
    public var outcome: String?
    /// Allowed for the rest of the session.
    public var always: Bool
    public var by: CliResolvedBy?
    /// When this app saw it close (epoch ms).
    public var closedAt: Int?
    /// Hidden after the user retried, dismissed it, or sent a follow-up message.
    public var dismissed: Bool
    public var id: String { view.id }
    public init(
        view: CliRequest,
        closed: Bool = false,
        decision: CliDecision? = nil,
        always: Bool = false,
        by: CliResolvedBy? = nil,
        closedAt: Int? = nil,
        dismissed: Bool = false,
        optimistic: Bool = false,
        serverConfirmed: Bool = false,
        reopenedAfterFailure: Bool = false
    ) {
        self.view = view; self.closed = closed; self.decision = decision; self.always = always; self.by = by; self.closedAt = closedAt; self.dismissed = dismissed
        self.optimistic = optimistic; self.serverConfirmed = serverConfirmed; self.reopenedAfterFailure = reopenedAfterFailure
    }
}

public enum CliCardState: String, Sendable { case pending, allowed, always, denied, answered, delivered, queued, unconfirmed, terminal, gone, expired
    public var text: String {
        switch self {
        case .pending: "等你处理"
        case .allowed: "已允许"
        case .always: "本会话已允许"
        case .denied: "已拒绝"
        case .answered: "已处理"
        case .delivered: "回答已送达"
        case .queued: "回答已入队，待送达"
        case .unconfirmed: "回答送达待确认"
        case .terminal: "已在终端处理"
        case .gone: "会话已结束"
        case .expired: "已过期"
        }
    }
}

/// Pending permission and question requests per session. Value type; every change returns the new store.
public struct CliRequestStore: Sendable, Equatable {
    public static let expiryGraceMs = 5000
    public static let closedKeep = 10
    /// How long a card stays above the box after it closed, so the answer is seen; then it leaves (same as the web client).
    public static let closedShowMs = 4000
    public private(set) var records: [CliSessionKey: [CliRequestRecord]] = [:]
    public init() {}

    private mutating func put(_ key: CliSessionKey, _ list: [CliRequestRecord]) {
        if list.isEmpty {
            if records[key] != nil { records.removeValue(forKey: key) }
            return
        }
        let closed = list.filter(\.closed)
        let finalList: [CliRequestRecord]
        if closed.count <= Self.closedKeep {
            finalList = list
        } else {
            let drop = Set(closed.prefix(closed.count - Self.closedKeep).map(\.id))
            finalList = list.filter { !(drop.contains($0.id) && $0.closed) }
        }
        if records[key] != finalList { records[key] = finalList }
    }

    // Core reissues a refused answer with the same ID and expiry but a newer creation time.
    private func reissued(_ record: CliRequestRecord, _ view: CliRequest) -> Bool {
        record.by == .nexbot && (record.decision == nil || record.outcome == "unknown" || record.optimistic) &&
            view.tool == "request_user_input_async" && record.view.tool == view.tool &&
            record.id == view.id && record.view.key == view.key && view.createdAt > record.view.createdAt
    }

    /// Replace the open cards. A previously closed card requires an explicit reissue.
    public mutating func setPending(_ key: CliSessionKey, _ views: [CliRequest]) {
        let closed = (records[key] ?? []).filter { record in
            record.closed && !views.contains { reissued(record, $0) }
        }
        let seen = Set(closed.map(\.id))
        let open = views.filter { !seen.contains($0.id) && $0.key == key }.map { CliRequestRecord(view: $0) }
        put(key, closed + open)
    }

    /// Adds the pending requests of an HTTP answer. Never removes: a push may have arrived on the way.
    public mutating func mergePending(_ views: [CliRequest]) {
        for view in views {
            let current = (records[view.key] ?? []).filter { !reissued($0, view) }
            if current.contains(where: { $0.id == view.id }) { continue }
            put(view.key, current + [CliRequestRecord(view: view)])
        }
    }

    /// Replaces every session's open cards with an authoritative full HTTP pending snapshot while
    /// preserving closed/answered cards and reissue tracking. Callers only invoke this when no newer
    /// stream request event arrived while the HTTP snapshot was in flight.
    public mutating func reconcilePending(_ views: [CliRequest]) {
        let byKey = Dictionary(grouping: views, by: \.key)
        let keys = Set(records.keys).union(byKey.keys)
        for key in keys {
            setPending(key, byKey[key] ?? [])
        }
    }

    /// A fresh list subscription follows with the pending cards of every session that has any, so what was open is stale.
    public mutating func dropOpen() {
        var next: [CliSessionKey: [CliRequestRecord]] = [:]
        for (key, list) in records { let closed = list.filter(\.closed); if !closed.isEmpty { next[key] = closed } }
        if next != records { records = next }
    }

    private mutating func close(
        _ key: CliSessionKey,
        _ id: String,
        by: CliResolvedBy?,
        decision: CliDecision?,
        always: Bool = false,
        outcome: String? = nil,
        optimistic: Bool = false,
        serverConfirmed: Bool? = nil
    ) {
        // The HTTP receipt may follow the socket close, or an optimistic local close is being confirmed.
        guard let list = records[key], let at = list.firstIndex(where: {
            $0.id == id && (!$0.closed || $0.optimistic || (outcome != nil && $0.by == .nexbot && $0.decision == nil))
        }) else { return }
        var record = list[at]
        if let outcome { record.outcome = outcome }
        let wasClosed = record.closed
        record.closed = true
        record.by = by
        record.decision = decision
        record.always = always && decision == .allow && !record.view.isMessageConfirmation
        record.optimistic = optimistic
        if let serverConfirmed { record.serverConfirmed = serverConfirmed }
        record.reopenedAfterFailure = false
        if !wasClosed || record.closedAt == nil {
            record.closedAt = Int(Date().timeIntervalSince1970 * 1000)
        }
        var rest = list; rest.remove(at: at)
        put(key, rest + [record])
    }

    public mutating func resolve(_ key: CliSessionKey, _ id: String, by: CliResolvedBy) {
        if var list = records[key], let at = list.firstIndex(where: { $0.id == id }), list[at].closed {
            if list[at].optimistic || !list[at].serverConfirmed {
                list[at].optimistic = false
                list[at].serverConfirmed = true
                put(key, list)
            }
            return
        }
        close(key, id, by: by, decision: nil, optimistic: false, serverConfirmed: true)
    }

    public mutating func markAnswered(
        _ key: CliSessionKey,
        _ id: String,
        _ decision: CliDecision,
        always: Bool = false,
        outcome: String? = nil,
        optimistic: Bool = false
    ) {
        close(key, id, by: .nexbot, decision: decision, always: always, outcome: outcome, optimistic: optimistic)
    }

    public mutating func inferGone(_ key: CliSessionKey, _ id: String, createdAt: Int? = nil) {
        guard let list = records[key], let record = list.first(where: { $0.id == id }), !record.serverConfirmed else { return }
        if let createdAt, record.view.createdAt != createdAt { return }
        close(key, id, by: .gone, decision: nil, optimistic: false)
    }

    /// Reopens an optimistically answered request when background submission definitively failed and Core did not resolve it.
    public mutating func reopen(_ key: CliSessionKey, _ id: String, createdAt: Int? = nil) {
        guard let list = records[key], let at = list.firstIndex(where: { $0.id == id }) else { return }
        let record = list[at]
        guard record.closed, !record.serverConfirmed else { return }
        if let createdAt, record.view.createdAt != createdAt { return }
        var rest = list; rest.remove(at: at)
        put(key, rest + [CliRequestRecord(view: record.view, closed: false, reopenedAfterFailure: true)])
    }

    /// Hides lapsed cards once the user retries, dismisses them, or sends another message.
    /// An open (locally expired) card is also closed as timeout so late lists do not restore it.
    public mutating func dismiss(_ key: CliSessionKey, ids: [String]) {
        guard let list = records[key], !list.isEmpty, !ids.isEmpty else { return }
        let drop = Set(ids)
        var changed = false
        var kept: [CliRequestRecord] = []
        var newlyClosed: [CliRequestRecord] = []
        let nowMs = Int(Date().timeIntervalSince1970 * 1000)
        for var record in list {
            guard drop.contains(record.id), !record.dismissed else {
                kept.append(record)
                continue
            }
            changed = true
            record.dismissed = true
            if record.closed {
                kept.append(record)
            } else {
                record.closed = true
                record.by = .timeout
                record.closedAt = nowMs
                newlyClosed.append(record)
            }
        }
        if changed { put(key, kept + newlyClosed) }
    }

    private static func expiry(of request: CliRequest) -> Int {
        request.isMessageConfirmation ? request.expiresAt : request.expiresAt + expiryGraceMs + 1
    }

    public static func state(of record: CliRequestRecord, now: Int) -> CliCardState {
        if !record.closed { return now >= expiry(of: record.view) ? .expired : .pending }
        switch record.by {
        case .terminal?: return .terminal
        case .gone?: return .gone
        case .timeout?: return .expired
        default:
            if record.view.tool == "request_user_input_async", record.decision == .allow {
                if record.optimistic && record.outcome == nil { return .answered }
                return record.outcome == "ok" ? .delivered : record.outcome == "queued" ? .queued : .unconfirmed
            }
            if record.decision == .deny { return .denied }
            if record.decision == .allow { return record.view.kind == .question ? .answered : record.always ? .always : .allowed }
            return .answered
        }
    }

    /// The cards shown above the box: open ones, closed ones for `closedShowMs` after they closed, and timed-out
    /// requests indefinitely until retried or dismissed (§11). Open cards first.
    /// Closed `secret-reveal` cards stay mounted for 35 s so the user's 30 s countdown finishes cleanly.
    public static let revealClosedShowMs = 35_000
    private static func closedDuration(for record: CliRequestRecord) -> Int? {
        if record.by == .timeout { return nil }
        return record.view.kind == .secretReveal ? revealClosedShowMs : closedShowMs
    }

    public func shown(_ key: CliSessionKey, now: Int) -> [CliRequestRecord] {
        let list = (records[key] ?? []).filter { record in
            guard !record.dismissed else { return false }
            guard record.closed else { return true }
            guard let duration = Self.closedDuration(for: record) else { return true }
            return now < (record.closedAt ?? 0) + duration
        }
        let open = list.filter { !$0.closed }
        let blocking = open.filter { $0.view.tool != "request_user_input_async" }
        let deferred = open.filter { $0.view.tool == "request_user_input_async" }
        return blocking + deferred + list.filter(\.closed)
    }

    public func pending(_ key: CliSessionKey, now: Int) -> [CliRequestRecord] {
        (records[key] ?? []).filter { Self.state(of: $0, now: now) == .pending }
    }

    /// Pending requests per session, for the list badges.
    public func counts(now: Int) -> [CliSessionKey: Int] {
        var out: [CliSessionKey: Int] = [:]
        for (key, list) in records { let n = list.filter { Self.state(of: $0, now: now) == .pending }.count; if n > 0 { out[key] = n } }
        return out
    }

    public func pendingViews(now: Int) -> [CliRequest] {
        records.values.flatMap { $0 }.filter { Self.state(of: $0, now: now) == .pending }.map(\.view)
    }

    /// The next moment (epoch ms) a card changes after `now` (an open card flips to expired, a closed one leaves), or nil.
    public func nextExpiry(now: Int) -> Int? {
        var next: Int?
        for list in records.values {
            for r in list {
                if r.dismissed { continue }
                let at: Int
                if r.closed {
                    guard let duration = Self.closedDuration(for: r) else { continue }
                    at = (r.closedAt ?? 0) + duration + 1
                } else {
                    at = Self.expiry(of: r.view)
                }
                if at <= now { continue }
                if next == nil || at < next! { next = at }
            }
        }
        return next
    }

    // MARK: Questions

    /// Sentinel stored in Selection when the user picks the inline "其他" custom input.
    public static let otherChoice = "__other__"
    /// Chosen labels per question index.
    public typealias Selection = [Int: [String]]
    /// Custom free-text answers per question index for the "其他" choice.
    public typealias OtherAnswers = [Int: String]

    public static func toggle(_ selection: Selection, index: Int, label: String, multi: Bool) -> Selection {
        var next = selection
        let chosen = selection[index] ?? []
        if !multi { next[index] = [label] }
        else { next[index] = chosen.contains(label) ? chosen.filter { $0 != label } : chosen + [label] }
        return next
    }

    public static func questionAnswered(_ question: CliQuestion, index: Int, selection: Selection, other: OtherAnswers = [:]) -> Bool {
        let custom = (other[index] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        if question.options.isEmpty { return !custom.isEmpty }
        let chosen = selection[index] ?? []
        guard !chosen.isEmpty else { return false }
        let hasPreset = chosen.contains { $0 != otherChoice }
        let hasOther = chosen.contains(otherChoice)
        if hasOther && custom.isEmpty { return hasPreset }
        return hasPreset || (hasOther && !custom.isEmpty)
    }

    public static func answersComplete(_ questions: [CliQuestion]?, _ selection: Selection, other: OtherAnswers = [:]) -> Bool {
        guard let questions, !questions.isEmpty else { return false }
        return questions.enumerated().allSatisfy { index, question in
            question.optional || questionAnswered(question, index: index, selection: selection, other: other)
        }
    }

    /// The `answers` Core takes: the question text to the chosen label, several labels joined by ", ".
    public static func answers(_ questions: [CliQuestion], _ selection: Selection, other: OtherAnswers = [:]) -> [String: String] {
        var out: [String: String] = [:]
        for (index, q) in questions.enumerated() {
            if q.options.isEmpty {
                let custom = (other[index] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
                if !custom.isEmpty || !q.optional { out[q.question] = custom }
                continue
            }
            let chosen = selection[index] ?? []
            var labels = q.options.map(\.label).filter { chosen.contains($0) }
            if chosen.contains(otherChoice) {
                let custom = (other[index] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
                if !custom.isEmpty { labels.append(custom) }
            }
            let joined = labels.joined(separator: ", ")
            if !joined.isEmpty || !q.optional { out[q.question] = joined }
        }
        return out
    }
}

// MARK: Notifications

public enum CliNotify {
    static let bodyMax = 80

    /// Lock-screen titles must come from Core's sanitized projection, never the session row.
    public static func mobileTitle(_ value: String?) -> String {
        guard let title = value?.trimmingCharacters(in: .whitespacesAndNewlines), !title.isEmpty else { return "Agent 会话" }
        return title
    }

    /// Lock-screen device subtitle must come from Core's sanitized projection; omit when unavailable.
    public static func mobileSubtitle(_ value: String?) -> String? {
        guard let subtitle = value?.trimmingCharacters(in: .whitespacesAndNewlines), !subtitle.isEmpty else { return nil }
        return subtitle
    }

    /// Sessions waiting now that were not before. Nothing on the first list (`previous` nil).
    public static func newlyWaiting(previous: [CliSessionKey: CliSessionState]?, sessions: [CliSession]) -> [CliSession] {
        guard let previous else { return [] }
        return sessions.filter { $0.online && !CliSessions.isArchived($0) && $0.state == .waiting && previous[$0.key] != .waiting }
    }

    public static func states(_ sessions: [CliSession]) -> [CliSessionKey: CliSessionState] {
        Dictionary(sessions.map { ($0.key, $0.state) }, uniquingKeysWith: { _, b in b })
    }

    /// Requests pending now that were not before; nothing on the first look.
    public static func newRequests(previous: Set<String>?, pending: [CliRequest]) -> [CliRequest] {
        guard let previous else { return [] }
        return pending.filter { !previous.contains($0.id) }
    }

    /// The tool and what it wants, or the first question, on one line of at most 80 characters.
    public static func requestBody(_ r: CliRequest) -> String {
        let text: String
        if r.kind == .question, let q = r.questions?.first?.question, !q.isEmpty { text = q }
        else if r.kind == .question { text = r.summary }
        else if r.isMessageConfirmation { text = r.permissionPreview }
        else { text = "\(r.tool) \(r.summary)" }
        let line = text.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        if line.isEmpty { return "等你处理" }
        return line.count > bodyMax ? String(line.prefix(bodyMax - 1)) + "…" : line
    }
}

// MARK: Terminal

public enum CliTermMode: String, Sendable { case observe, control }
public enum CliTermPhase: String, Sendable { case idle, observing, controlling, reconnecting, closed }
public enum CliTermStatus: String, Sendable {
    case connecting, reconnecting, observing, controlling, closed
    public var text: String {
        switch self {
        case .connecting: "正在连接"
        case .reconnecting: "正在重新连接"
        case .observing: "只看"
        case .controlling: "操作中"
        case .closed: "已结束"
        }
    }
}

public struct CliTermState: Sendable, Equatable {
    public var phase: CliTermPhase = .idle
    /// The mode the user wants; follows the server when it answers differently.
    public var want: CliTermMode = .observe
    /// The view should send `term.open` as soon as the socket is up.
    public var needsOpen = false
    /// Id of the `term.open` waiting for its `term.opened`.
    public var req: String?
    public var sid: UInt32?
    public var mode: CliTermMode?
    public var cols = 0
    public var rows = 0
    public var reason: String?
    public var errorCode: String?

    public init(want: CliTermMode = .observe) { self.want = want }

    public enum Event: Sendable {
        case start(CliTermMode?)
        case requested(String)
        case opened(req: String, sid: UInt32, cols: Int, rows: Int, observe: Bool)
        case size(sid: UInt32, cols: Int, rows: Int)
        case closed(sid: UInt32, reason: String)
        case error(code: String, req: String?)
        case disconnected
        case mode(CliTermMode)
        case stop
    }

    /// Reasons after which Core wants the client to open the stream again.
    static let reopenReasons: Set<String> = ["overflow"]

    public mutating func apply(_ event: Event) {
        switch event {
        case .start(let want):
            var fresh = CliTermState(want: want ?? self.want); fresh.needsOpen = true; self = fresh
        case .stop:
            self = CliTermState(want: want)
        case .requested(let req):
            needsOpen = false; self.req = req; errorCode = nil
        case .opened(let req, let sid, let cols, let rows, let observe):
            guard req == self.req else { return }
            let mode: CliTermMode = observe ? .observe : .control
            phase = mode == .observe ? .observing : .controlling
            want = mode; needsOpen = false; self.req = nil; self.sid = sid; self.mode = mode; self.cols = cols; self.rows = rows
            reason = nil; errorCode = nil
        case .size(let sid, let cols, let rows):
            if sid == self.sid { self.cols = cols; self.rows = rows }
        case .closed(let sid, let reason):
            guard sid == self.sid else { return }
            if Self.reopenReasons.contains(reason) { phase = .reconnecting; needsOpen = true; req = nil; self.sid = nil; mode = nil; self.reason = nil }
            else { phase = .closed; needsOpen = false; req = nil; self.sid = nil; mode = nil; self.reason = reason }
        case .error(let code, let req):
            if let req {
                guard req == self.req else { return }
                phase = .closed; needsOpen = false; self.req = nil; errorCode = code
            } else { errorCode = code }
        case .disconnected:
            let live = sid != nil || req != nil
            if !live && phase != .reconnecting { return }
            phase = .reconnecting; needsOpen = true; req = nil; sid = nil; mode = nil
        case .mode(let want):
            if want == self.want && sid != nil { return }
            phase = .idle; self.want = want; needsOpen = true; req = nil; sid = nil; mode = nil; errorCode = nil
        }
    }

    public func status(connected: Bool) -> CliTermStatus {
        if phase == .closed { return .closed }
        if phase == .reconnecting || (!connected && phase != .idle) { return .reconnecting }
        if phase == .observing { return .observing }
        if phase == .controlling { return .controlling }
        return connected ? .connecting : .reconnecting
    }

    public static func closeReasonText(_ reason: String?) -> String {
        guard let reason, !reason.isEmpty else { return "" }
        switch reason {
        case "exited": return "程序已退出"
        case "device_offline": return "电脑离线"
        case "paused": return "本机控制已暂停"
        case "disabled": return "Agent 会话已关闭"
        case "closed": return "已关闭"
        default: return "终端已断开"
        }
    }

    /// Terminal limits of Core: 20-500 columns, 5-200 rows, 120 x 36 by default.
    public static func clampSize(cols: Int?, rows: Int?) -> (cols: Int, rows: Int) {
        (min(500, max(20, cols ?? 120)), min(200, max(5, rows ?? 36)))
    }
}

/// Counts bytes the terminal has finished drawing and hands them back in `chunk` sized credits, so the device only sends
/// as fast as the view draws.
public struct CliCreditMeter: Sendable {
    public static let chunk = 32 * 1024
    public private(set) var pending = 0
    public init() {}
    /// Returns the credit to send, if the chunk is full.
    public mutating func wrote(_ bytes: Int) -> Int? {
        pending += bytes
        guard pending >= Self.chunk else { return nil }
        let grant = pending; pending = 0; return grant
    }
}

// MARK: Session Activity (Todos, Subagents, Live Background Jobs)

/// Live activity extracted from a session's transcript, ported from `src/personal/cli-agents/session-activity.ts`.
public struct CliSessionActivity: Sendable, Equatable {
    public struct Entry: Sendable, Equatable, Identifiable {
        public var id: String
        public var title: String
        public var state: String
        public init(id: String = UUID().uuidString, title: String, state: String) {
            self.id = id; self.title = title; self.state = state
        }
    }

    public var todos: [Entry]
    public var agents: [Entry]
    public var jobs: [Entry]
    public static let empty = CliSessionActivity(todos: [], agents: [], jobs: [])

    public var isEmpty: Bool { todos.isEmpty && agents.isEmpty && jobs.isEmpty }

    public static func extract(items: [CliItem], state: CliSessionState, online: Bool) -> CliSessionActivity {
        guard online, state != .stopped else { return .empty }
        let finishedPattern = #"^(completed|failed|errored|cancelled|canceled|stopped|shutdown|not_found)$"#
        func isFinished(_ text: String) -> Bool {
            text.range(of: finishedPattern, options: [.regularExpression, .caseInsensitive]) != nil
        }
        func parseJSON(_ raw: String) -> [String: Any] {
            (try? JSONSerialization.jsonObject(with: Data(raw.utf8))) as? [String: Any] ?? [:]
        }
        func firstMatch(_ pattern: String, in text: String) -> String? {
            guard let regex = try? NSRegularExpression(pattern: pattern, options: .caseInsensitive),
                  let m = regex.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)),
                  let r = Range(m.range(at: 1), in: text) else { return nil }
            return String(text[r])
        }

        var plan: [Entry] = []
        var taskOrder: [String] = []
        var tasks: [String: Entry] = [:]
        var fgOrder: [String] = []
        var foreground: [String: Entry] = [:]
        var agentOrder: [String] = []
        var agents: [String: Entry] = [:]
        var jobOrder: [String] = []
        var jobs: [String: Entry] = [:]
        var failedJobs: [String: Entry] = [:]
        var failedAgents: [String: Entry] = [:]
        let inTurn = state == .running || state == .waiting

        func setOrdered(_ map: inout [String: Entry], _ order: inout [String], key: String, value: Entry) {
            if map[key] == nil { order.append(key) }
            map[key] = value
        }
        func removeOrdered(_ map: inout [String: Entry], _ order: inout [String], key: String) {
            map.removeValue(forKey: key)
            order.removeAll { $0 == key }
        }

        for item in items {
            if item.kind == .turn {
                foreground.removeAll(); fgOrder.removeAll()
                plan.removeAll()
                failedJobs.removeAll(); failedAgents.removeAll()
                continue
            }
            if item.kind == .notice, let taskEnd = item.taskEnd {
                let id = taskEnd.id
                let job = jobs[id], agent = agents[id]
                if inTurn && taskEnd.state == "failed" {
                    if var job { job.state = "失败"; failedJobs[id] = job }
                    if var agent { agent.state = "失败"; failedAgents[id] = agent }
                } else {
                    failedJobs.removeValue(forKey: id)
                    failedAgents.removeValue(forKey: id)
                }
                removeOrdered(&jobs, &jobOrder, key: id)
                removeOrdered(&agents, &agentOrder, key: id)
                continue
            }
            if item.kind == .user || item.kind == .notice {
                if item.text.drop(while: \.isWhitespace).hasPrefix("<subagent_notification>") {
                    let inner = item.text.replacingOccurrences(of: #"</?subagent_notification>"#, with: "", options: .regularExpression).trimmingCharacters(in: .whitespacesAndNewlines)
                    let json = parseJSON(inner)
                    if let path = json["agent_path"] as? String,
                       let status = json["status"] as? [String: Any],
                       status.keys.contains(where: isFinished) {
                        removeOrdered(&agents, &agentOrder, key: path)
                    }
                } else if item.kind == .user && !item.queued {
                    foreground.removeAll(); fgOrder.removeAll()
                    plan.removeAll()
                    failedJobs.removeAll(); failedAgents.removeAll()
                }
                continue
            }
            guard item.kind == .tool else { continue }
            let name = item.name.lowercased().split(separator: ".").last.map(String.init) ?? ""
            let data = parseJSON(item.input)
            let output = item.output ?? ""
            let result = parseJSON(output)
            if name == "write_stdin", output.range(of: #"process exited with code"#, options: [.regularExpression, .caseInsensitive]) != nil {
                if let sid = data["session_id"] { removeOrdered(&jobs, &jobOrder, key: "\(sid)") }
                continue
            }
            if item.status == .error { continue }
            if name == "todowrite" || name == "update_plan" {
                guard let rows = (data["todos"] ?? data["plan"]) as? [[String: Any]] else { continue }
                plan = rows.enumerated().compactMap { idx, row in
                    let title = (row["content"] as? String) ?? (row["step"] as? String) ?? ""
                    guard !title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return nil }
                    let rawStatus = row["status"] as? String ?? ""
                    let st = rawStatus == "completed" ? "已完成" : rawStatus == "in_progress" ? "进行中" : "待处理"
                    return Entry(id: "plan:\(idx):\(title)", title: title, state: st)
                }
            } else if name == "taskcreate" {
                let id = firstMatch(#"Task\s+#(\d+)"#, in: output) ?? ((result["task"] as? [String: Any])?["id"].map { "\($0)" })
                if let id, let subject = data["subject"] as? String {
                    setOrdered(&tasks, &taskOrder, key: id, value: Entry(id: "task:\(id)", title: subject, state: "待处理"))
                }
            } else if name == "taskupdate" {
                let id = data["taskId"].map { "\($0)" } ?? ""
                if (data["status"] as? String) == "deleted" {
                    removeOrdered(&tasks, &taskOrder, key: id)
                } else if var existing = tasks[id] {
                    if let subject = data["subject"] as? String { existing.title = subject }
                    if let rawStatus = data["status"] as? String {
                        existing.state = rawStatus == "completed" ? "已完成" : rawStatus == "in_progress" ? "进行中" : "待处理"
                    }
                    tasks[id] = existing
                }
            } else if ["agent", "task", "spawn_agent"].contains(name) {
                let rawTitle = (data["description"] as? String) ?? (data["message"] as? String) ?? (data["prompt"] as? String) ?? item.input
                let title = rawTitle.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "子代理" : rawTitle
                let entry = Entry(id: "agent:\(item.id)", title: title, state: "执行中")
                if item.status == .running {
                    setOrdered(&foreground, &fgOrder, key: item.id, value: entry)
                } else {
                    var id = result["agent_id"].map { "\($0)" }
                    if id == nil && (name == "spawn_agent" || output.range(of: #"async|background"#, options: [.regularExpression, .caseInsensitive]) != nil) {
                        id = firstMatch(#"(?:agent\s*id|agent_id|task_id)\s*[:=]\s*["']?([\w./-]+)"#, in: output)
                    }
                    if let id { setOrdered(&agents, &agentOrder, key: id, value: Entry(id: "agent:\(id)", title: title, state: "执行中")) }
                }
            } else if name == "wait_agent" || name == "wait" {
                if let statuses = result["status"] as? [String: Any] {
                    for (id, value) in statuses {
                        if let s = value as? String, isFinished(s) {
                            removeOrdered(&agents, &agentOrder, key: id)
                        } else if let obj = value as? [String: Any], obj.keys.contains(where: isFinished) {
                            removeOrdered(&agents, &agentOrder, key: id)
                        }
                    }
                }
            } else if name == "close_agent", let id = data["id"], item.status == .ok {
                removeOrdered(&agents, &agentOrder, key: "\(id)")
            } else if ["bash", "shell", "exec_command", "shell_command"].contains(name) {
                let id = firstMatch(#"(?:running in (?:the )?background with (?:task )?id|process running with session id)\s*:?\s*([\w-]+)"#, in: output)
                if id != nil || ((data["run_in_background"] as? Bool) == true && item.status == .running && inTurn) {
                    let key = id ?? item.id
                    let title = CliTranscript.backgroundTaskTitle(item) ?? "后台任务"
                    setOrdered(&jobs, &jobOrder, key: key, value: Entry(id: "job:\(key)", title: title, state: "运行中"))
                }
            } else if name == "taskstop" || name == "taskoutput" {
                if let rawId = data["task_id"] ?? data["shell_id"] {
                    let id = "\(rawId)"
                    if item.status == .ok && (name == "taskstop" || output.range(of: #"<status>(completed|failed|stopped)</status>"#, options: [.regularExpression, .caseInsensitive]) != nil) {
                        removeOrdered(&agents, &agentOrder, key: id)
                        removeOrdered(&jobs, &jobOrder, key: id)
                    }
                }
            }
        }

        let allTodos = plan + taskOrder.compactMap { tasks[$0] }
        let visibleTodos = inTurn && allTodos.contains(where: { $0.state != "已完成" }) ? allTodos : []
        let visibleAgents = (inTurn ? fgOrder.compactMap { foreground[$0] } : []) + agentOrder.compactMap { agents[$0] } + Array(failedAgents.values)
        let visibleJobs = jobOrder.compactMap { jobs[$0] } + Array(failedJobs.values)
        return CliSessionActivity(todos: visibleTodos, agents: visibleAgents, jobs: visibleJobs)
    }
}
