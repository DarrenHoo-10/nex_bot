import Foundation

// Main Bot and the Bot ↔ Agent session links (docs/design/main-bot-agent-link.md).
// Every endpoint here is owner-only; other accounts get 403 "此账号没有管理 Agent 关联的权限".

/// A folder on one computer that a Bot looks after (`bots[].projects`, `GET /api/bots/links` `projects`).
public struct BotProject: Sendable, Hashable, Identifiable {
    public let id: String
    public let deviceId: String
    public let cwd: String
    public let label: String?
    /// Only in `GET /api/bots/links`: the computer's name, or its id when it has none.
    public let deviceName: String?
    public init(row: Row) {
        id = row.string("id") ?? ""
        deviceId = row.string("deviceId") ?? ""
        cwd = row.string("cwd") ?? ""
        label = row.string("label").flatMap {
            let trimmed = $0.trimmingCharacters(in: .whitespacesAndNewlines)
            return trimmed.isEmpty ? nil : trimmed
        }
        deviceName = row.string("deviceName").flatMap {
            let trimmed = $0.trimmingCharacters(in: .whitespacesAndNewlines)
            return trimmed.isEmpty ? nil : trimmed
        }
    }
    /// What a row shows: the label, else the folder's last path component.
    public var title: String {
        if let label { return label }
        let parts = cwd.split(whereSeparator: { $0 == "/" || $0 == "\\" })
        return parts.last.map(String.init) ?? cwd
    }
}

/// Visual tone for a linked session's status badge (aligned with Web `BotWorkLinks.tsx`).
public enum BotLinkTone: String, Sendable, Hashable {
    case running, attention, muted
}

/// Resolved status badge for a linked session row.
public struct BotSessionBadge: Sendable, Hashable {
    public let label: String
    public let tone: BotLinkTone
    public init(label: String, tone: BotLinkTone) {
        self.label = label
        self.tone = tone
    }
}

/// How a session came to belong to a Bot. `project` means it sits under one of the Bot's project folders.
public enum BotLinkOrigin: String, Sendable, Hashable {
    case started, linked, assigned, project
    /// Explicit links can be removed; a project-derived owner cannot.
    public var isExplicit: Bool { self != .project }
}

/// A Bot's latest dispatch (派活) on a session.
public struct BotDispatch: Sendable, Hashable, Identifiable {
    public enum Status: String, Sendable, Hashable {
        case running, reviewing, accepted, needsUser = "needs_user", cancelled
        public var isOpen: Bool {
            switch self {
            case .running, .reviewing, .needsUser: true
            case .accepted, .cancelled: false
            }
        }
    }
    public let id: String
    public let title: String
    public let status: Status
    public let reworkCount: Int
    public let question: String?
    public init?(row: Row) {
        guard let id = row.string("id"), let status = row.string("status").flatMap(Status.init(rawValue:)) else { return nil }
        self.id = id
        title = row.string("title") ?? ""
        self.status = status
        reworkCount = row.int("reworkCount") ?? 0
        question = row.string("question")
    }
    /// The status label used in Bot profiles: nil once the work is accepted or cancelled.
    public var label: String? {
        switch status {
        case .running: reworkCount > 0 ? "返工 \(reworkCount)/2" : "派活中"
        case .reviewing: "待验收"
        case .needsUser: "待你决定"
        case .accepted, .cancelled: nil
        }
    }
}

/// A session row in `GET /api/bots/links`: a session the Bot looks after, or a candidate nobody owns.
public struct BotLinkedSession: Sendable, Hashable, Identifiable {
    public var id: CliSessionKey { key }
    public let key: CliSessionKey
    public let deviceId: String
    public let engine: String
    public let title: String
    public let cwd: String
    public let state: String
    public let online: Bool
    public let lastActivityAt: Date?
    /// Nil for candidates.
    public let origin: BotLinkOrigin?
    public let dispatch: BotDispatch?
    /// An explicitly linked session the computer no longer reports: it can only be unlinked.
    public let gone: Bool
    public init(row: Row) {
        key = row.string("key") ?? ""
        deviceId = row.string("deviceId") ?? ""
        engine = row.string("engine") ?? ""
        title = row.string("title") ?? ""
        cwd = row.string("cwd") ?? ""
        state = row.string("state") ?? ""
        online = row.bool("online") ?? false
        lastActivityAt = row.double("lastActivityAt").flatMap { $0 > 0 ? dateFromMilliseconds($0) : nil }
        origin = row.string("origin").flatMap(BotLinkOrigin.init(rawValue:))
        dispatch = row["dispatch"]?.objectValue.flatMap(BotDispatch.init(row:))
        gone = row.bool("gone") ?? false
    }

    public static func formatEngine(_ raw: String) -> String {
        switch raw {
        case "claude": "Claude"
        case "codex": "Codex"
        case "zcode": "ZCode"
        case "agy": "Antigravity"
        default: raw
        }
    }

    /// Display name for the CLI engine (`Claude`, `Codex`, `ZCode`, `Antigravity`).
    public var engineLabel: String { Self.formatEngine(engine) }

    /// Display title matching Web `sessionTitle`: trimmed title, else engine for gone rows, else folder name, else key.
    public var displayTitle: String {
        let trimmed = title.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmed.isEmpty { return trimmed }
        if gone {
            let parts = key.split(separator: ":", maxSplits: 2, omittingEmptySubsequences: false)
            let parsedEngine = parts.count >= 2 && !parts[1].isEmpty ? String(parts[1]) : engine
            return Self.formatEngine(parsedEngine)
        }
        let trimmedCwd = cwd.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmedCwd.isEmpty { return CliSessions.folderLabel(trimmedCwd) }
        return key
    }

    /// Status badge matching Web `sessionBadge`: gone wins, then open dispatch, then session state/online.
    public var badge: BotSessionBadge {
        if gone { return BotSessionBadge(label: "已失效", tone: .muted) }
        if let dispatch, let label = dispatch.label {
            let tone: BotLinkTone = dispatch.status == .running ? .running : .attention
            return BotSessionBadge(label: label, tone: tone)
        }
        if !online { return BotSessionBadge(label: "电脑离线", tone: .muted) }
        switch state {
        case "running": return BotSessionBadge(label: "运行中", tone: .running)
        case "waiting": return BotSessionBadge(label: "等你处理", tone: .attention)
        case "idle": return BotSessionBadge(label: "空闲", tone: .muted)
        default: return BotSessionBadge(label: "已停止", tone: .muted)
        }
    }

    /// The question awaiting the user's decision, when active and non-empty.
    public var needsUserQuestion: String? {
        guard !gone, dispatch?.status == .needsUser else { return nil }
        let trimmed = dispatch?.question?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return trimmed.isEmpty ? nil : trimmed
    }
}

/// A computer that runs Agent sessions, for picking a project's device.
public struct BotLinkDevice: Sendable, Hashable, Identifiable {
    public let id: String
    public let name: String
    public let online: Bool
    public init(id: String, name: String, online: Bool) {
        self.id = id
        self.name = name.isEmpty ? id : name
        self.online = online
    }
    public init(row: Row) {
        let id = row.string("id") ?? ""
        self.id = id
        let rawName = row.string("name")?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        name = rawName.isEmpty ? id : rawName
        online = row.bool("online") ?? false
    }
}

/// `GET /api/bots/links?botId=`.
public struct BotLinks: Decodable, Sendable, Hashable {
    public var projects: [BotProject]
    public var sessions: [BotLinkedSession]
    public var candidates: [BotLinkedSession]
    public var devices: [BotLinkDevice]
    public init(projects: [BotProject] = [], sessions: [BotLinkedSession] = [], candidates: [BotLinkedSession] = [], devices: [BotLinkDevice] = []) {
        self.projects = projects
        self.sessions = sessions
        self.candidates = candidates
        self.devices = devices
    }
    public init(from decoder: Decoder) throws {
        let row = try Row(from: decoder)
        func rows(_ key: String) -> [Row] { row[key]?.arrayValue?.compactMap(\.objectValue) ?? [] }
        projects = rows("projects").map(BotProject.init)
        sessions = rows("sessions").map(BotLinkedSession.init)
        candidates = rows("candidates").map(BotLinkedSession.init)
        devices = rows("devices").map(BotLinkDevice.init)
    }

    /// Devices offered by the add-project form; falls back to devices seen in sessions/candidates if `devices` is empty.
    public var availableDevices: [BotLinkDevice] {
        if !devices.isEmpty { return devices }
        var seen = Set<String>()
        var out: [BotLinkDevice] = []
        for item in sessions + candidates where !item.deviceId.isEmpty && seen.insert(item.deviceId).inserted {
            out.append(BotLinkDevice(id: item.deviceId, name: item.deviceId, online: true))
        }
        return out
    }

    /// Display name for a project's computer.
    public func deviceName(for project: BotProject) -> String {
        if let name = project.deviceName, !name.isEmpty { return name }
        if let device = devices.first(where: { $0.id == project.deviceId }), !device.name.isEmpty { return device.name }
        return project.deviceId
    }

    /// Existing session folders on `deviceId`, deduplicated in order, for the add-project directory picker.
    public func suggestedCwds(deviceId: String) -> [String] {
        guard !deviceId.isEmpty else { return [] }
        var seen = Set<String>()
        var out: [String] = []
        for item in sessions + candidates where item.deviceId == deviceId && !item.cwd.isEmpty && seen.insert(item.cwd).inserted {
            out.append(item.cwd)
        }
        return out
    }
}

public enum BotProjectFolder {
    /// The add-project form's check, matching the web: nil when the folder is acceptable, else the message to show.
    public static func problem(_ cwd: String) -> String? {
        let value = cwd.trimmingCharacters(in: .whitespacesAndNewlines)
        if !CliSessions.isAbsoluteCwd(value) { return "请填写绝对路径" }
        if hasDotSegment(value) { return "目录不能包含 . 或 .. 段" }
        return nil
    }
    /// A `.` or `..` path segment (either separator).
    public static func hasDotSegment(_ cwd: String) -> Bool {
        cwd.split(whereSeparator: { $0 == "/" || $0 == "\\" }).contains { $0 == "." || $0 == ".." }
    }
}

struct BotMainBody: Encodable { let botId: String }
struct BotProjectAddBody: Encodable { let botId: String; let deviceId: String; let cwd: String; let label: String? }
struct BotProjectRemoveBody: Encodable { let id: String }
struct BotSessionLinkBody: Encodable { let botId: String; let key: String }
struct BotSessionUnlinkBody: Encodable { let key: String }
struct BotDispatchAcceptBody: Encodable { let id: String }
struct BotDispatchCancelBody: Encodable { let id: String?; let key: String? }
struct BotCreateMainBody: Encodable { let name: String; let instructions: String?; let appearance: AppearanceChoice?; let main: Bool }

extension CoreClient {
    /// `GET /api/bots/links?botId=`.
    public func botLinks(botId: String) async throws -> BotLinks {
        try await get("/api/bots/links", query: [("botId", botId)])
    }
    /// `POST /api/bots` with `main: true`: the new Bot becomes the main Bot. Returns its id.
    public func createMainBot(name: String, instructions: String? = nil, appearance: AppearanceChoice? = nil) async throws -> String {
        try await post("/api/bots", body: BotCreateMainBody(name: name, instructions: instructions, appearance: appearance, main: true), as: IDResult.self).id
    }
    /// `POST /api/bots/main`.
    public func setMainBot(botId: String) async throws {
        try await post("/api/bots/main", body: BotMainBody(botId: botId))
    }
    /// `POST /api/bots/projects/add`. Returns the project id.
    public func addBotProject(botId: String, deviceId: String, cwd: String, label: String?) async throws -> String {
        let label = label?.trimmingCharacters(in: .whitespacesAndNewlines)
        return try await post("/api/bots/projects/add", body: BotProjectAddBody(botId: botId, deviceId: deviceId, cwd: cwd.trimmingCharacters(in: .whitespacesAndNewlines), label: label?.isEmpty == false ? label : nil), as: IDResult.self).id
    }
    /// `POST /api/bots/projects/remove`.
    public func removeBotProject(id: String) async throws {
        try await post("/api/bots/projects/remove", body: BotProjectRemoveBody(id: id))
    }
    /// `POST /api/bots/sessions/link`: the Bot now looks after the session (moving it cancels another Bot's open dispatch).
    public func linkBotSession(botId: String, key: CliSessionKey) async throws {
        try await post("/api/bots/sessions/link", body: BotSessionLinkBody(botId: botId, key: key))
    }
    /// `POST /api/bots/sessions/unlink`: removes an explicit link; a project folder may still give the session an owner.
    public func unlinkBotSession(key: CliSessionKey) async throws {
        try await post("/api/bots/sessions/unlink", body: BotSessionUnlinkBody(key: key))
    }
    /// Accepts the dispatch awaiting the owner's decision by its original id.
    public func acceptBotDispatch(id: String) async throws {
        try await post("/api/bots/dispatches/accept", body: BotDispatchAcceptBody(id: id))
    }
    /// `POST /api/bots/dispatches/cancel`: cancels an open dispatch by dispatch id or session key.
    public func cancelBotDispatch(id: String? = nil, key: CliSessionKey? = nil) async throws {
        try await post("/api/bots/dispatches/cancel", body: BotDispatchCancelBody(id: id, key: key))
    }
}

extension WorkspaceStore {
    /// Creates an agent designated as the main Bot (`POST /api/bots` with `main: true`) and refreshes state.
    @discardableResult
    public func createMainAgent(name: String, instructions: String = "", appearance: AppearanceChoice? = nil) async throws -> String {
        let id: String
        do { id = try await client.createMainBot(name: name, instructions: instructions, appearance: appearance) }
        catch { throw report(error) }
        await refresh()
        return id
    }

    /// Loads projects, sessions, candidates, and devices for one Bot (`GET /api/bots/links?botId=`).
    public func botLinks(botID: String) async throws -> BotLinks {
        do { return try await client.botLinks(botId: botID) }
        catch { throw report(error) }
    }

    /// Promotes an existing Bot to be the main Bot (`POST /api/bots/main`) and refreshes state.
    public func setMainBot(botID: String) async throws {
        do { try await client.setMainBot(botId: botID) }
        catch { throw report(error) }
        await refresh()
    }

    /// Binds a project folder to a Bot (`POST /api/bots/projects/add`) and refreshes state.
    @discardableResult
    public func addBotProject(botID: String, deviceId: String, cwd: String, label: String?) async throws -> String {
        let id: String
        do { id = try await client.addBotProject(botId: botID, deviceId: deviceId, cwd: cwd, label: label) }
        catch { throw report(error) }
        await refresh()
        return id
    }

    /// Removes a project folder binding (`POST /api/bots/projects/remove`) and refreshes state.
    public func removeBotProject(id: String) async throws {
        do { try await client.removeBotProject(id: id) }
        catch { throw report(error) }
        await refresh()
    }

    /// Explicitly links a CLI Agent session to a Bot (`POST /api/bots/sessions/link`) and refreshes state.
    public func linkBotSession(botID: String, key: CliSessionKey) async throws {
        do { try await client.linkBotSession(botId: botID, key: key) }
        catch { throw report(error) }
        await refresh()
    }

    /// Removes an explicit CLI Agent session link (`POST /api/bots/sessions/unlink`) and refreshes state.
    public func unlinkBotSession(key: CliSessionKey) async throws {
        do { try await client.unlinkBotSession(key: key) }
        catch { throw report(error) }
        await refresh()
    }

    /// Cancels an open Bot dispatch (`POST /api/bots/dispatches/cancel`) and refreshes state.
    public func cancelBotDispatch(id: String? = nil, key: CliSessionKey? = nil) async throws {
        do { try await client.cancelBotDispatch(id: id, key: key) }
        catch { throw report(error) }
        await refresh()
    }
}
