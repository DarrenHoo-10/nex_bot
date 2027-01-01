import Foundation

// Agent mode ("cli-agent"): the JSON shapes Core sends, ported from `shared/cli-agents.ts`.
// A row that does not match is dropped by the list decoders (one bad row must not blank the page), as the web client does.

/// `<deviceId>:<engine>:<nativeId>`.
public typealias CliSessionKey = String

public enum CliEngine: String, Codable, Sendable, Hashable, CaseIterable {
    case claude, codex, zcode, agy, pi
    public var label: String {
        switch self {
        case .claude: "Claude"
        case .codex: "Codex"
        case .pi: "Pi"
        case .zcode: "ZCode"
        case .agy: "Antigravity CLI"
        }
    }
}

public enum CliSessionState: String, Codable, Sendable, Hashable { case running, waiting, idle, stopped }
public enum CliLiveIn: String, Codable, Sendable, Hashable { case nexbot, terminal, desktop, background }
public enum CliTitleSource: String, Codable, Sendable, Hashable, CaseIterable { case native, prompt, memory }
public enum CliBriefKind: String, Codable, Sendable, Hashable, CaseIterable { case open, done, error }

/// Decodes the elements of an array that decode, and skips the others.
struct LossyList<Element: Decodable & Sendable>: Decodable, Sendable {
    let values: [Element]
    private struct Skip: Decodable { init(from decoder: Decoder) throws {} }
    init(from decoder: Decoder) throws {
        var container = try decoder.unkeyedContainer()
        var out: [Element] = []
        while !container.isAtEnd {
            if let value = try? container.decode(Element.self) { out.append(value) } else { _ = try? container.decode(Skip.self) }
        }
        values = out
    }
}

/// How full a session's context is: the tokens its last request carried, and the window when known.
public struct CliContextUsage: Sendable, Hashable, Codable {
    public var used: Int
    public var window: Int?
    public var cacheHitRate: Double?
    public init(used: Int, window: Int? = nil, cacheHitRate: Double? = nil) {
        self.used = used; self.window = window; self.cacheHitRate = cacheHitRate
    }
}

/// Real-time streaming decode TPS / TTFT telemetry captured by the device's stream observer.
public struct CliSessionTelemetry: Sendable, Hashable, Codable {
    public var liveTps: Double?
    public var medianTps: Double?
    public var meanTps: Double?
    public var p99Tps: Double?
    public var ttftMs: Double?
    public var streaming: Bool?
    public var sampleCount: Int?

    public init(
        liveTps: Double? = nil,
        medianTps: Double? = nil,
        meanTps: Double? = nil,
        p99Tps: Double? = nil,
        ttftMs: Double? = nil,
        streaming: Bool? = nil,
        sampleCount: Int? = nil
    ) {
        self.liveTps = liveTps
        self.medianTps = medianTps
        self.meanTps = meanTps
        self.p99Tps = p99Tps
        self.ttftMs = ttftMs
        self.streaming = streaming
        self.sampleCount = sampleCount
    }
}

public struct CliSession: Sendable, Hashable, Identifiable, Codable {
    public var key: CliSessionKey
    public var deviceId: String
    public var hidden: Bool
    public var online: Bool
    public var engine: CliEngine
    public var nativeId: String
    public var configDir: String
    public var cwd: String
    public var title: String
    /// Where `title` came from (`native`, `memory`, or `prompt`).
    public var titleSource: CliTitleSource?
    public var gitBranch: String?
    public var state: CliSessionState
    public var waitingFor: String?
    public var liveIn: CliLiveIn?
    public var terminal: String?
    public var sendVia: String?
    public var model: String?
    public var effort: String?
    public var cliVersion: String?
    /// The repository's main checkout this session's folder belongs to; absent outside Git.
    public var repoRoot: String?
    /// What the last request carried; absent until the CLI wrote one down.
    public var context: CliContextUsage?
    /// Real-time streaming decode telemetry pushed from the device observer.
    public var telemetry: CliSessionTelemetry?
    /// Native session ID of the parent when forked natively on the device.
    public var forkOf: String?
    public var mobileNotify: Bool?
    /// Native session ID of the parent when this session is a native side-chat (`/btw`).
    public var sideOf: String?
    /// Last permission mode Core started or continued this session with, when known.
    public var permissions: CliPermissionMode?
    public var commands: [ChatSkill] = []
    /// Epoch milliseconds when the session was created (falls back to Core `first_seen_at` when unreported).
    public var createdAt: Int? = nil
    /// User-defined sort score (higher = earlier); when nil, sessions sort by `createdAt` descending.
    public var sortOrder: Double? = nil
    /// Configured CLI account ID owning this session, when multiple accounts exist.
    public var accountId: String?
    /// Redacted one-sentence progress or latest turn summary (<= 120 UTF-16 units), set by Core.
    public var lastSummary: String?
    /// Redacted one-sentence overview brief (matter open/conclusion, else lastSummary; <= 120 UTF-16 units), set by Core.
    public var brief: String?
    /// Semantic kind of `brief` (`open`, `done`, or `error`). Omitted without `brief`.
    public var briefKind: CliBriefKind?
    /// Display project name (<= 40 UTF-16 units) resolved by Core; omitted for loose folders.
    public var projectName: String?
    /// Epoch milliseconds.
    public var lastActivityAt: Int
    /// True when the native harness has archived this session.
    public var archived: Bool
    public var writerUnknown: Bool
    public var id: String { key }

    public var nativeForkParentKey: CliSessionKey? {
        guard let forkOf, !forkOf.isEmpty else { return nil }
        return "\(deviceId):\(engine.rawValue):\(forkOf)"
    }

    public var nativeSideParentKey: CliSessionKey? {
        guard let sideOf, !sideOf.isEmpty else { return nil }
        return "\(deviceId):\(engine.rawValue):\(sideOf)"
    }

    public init(key: CliSessionKey, deviceId: String, hidden: Bool = false, archived: Bool = false, online: Bool = true, engine: CliEngine = .claude, nativeId: String,
                configDir: String = "", cwd: String, title: String = "", gitBranch: String? = nil, state: CliSessionState = .idle,
                waitingFor: String? = nil, liveIn: CliLiveIn? = nil, terminal: String? = nil, model: String? = nil, effort: String? = nil, cliVersion: String? = nil,
                lastActivityAt: Int = 0, createdAt: Int? = nil, sortOrder: Double? = nil, writerUnknown: Bool = false, repoRoot: String? = nil, context: CliContextUsage? = nil,
                telemetry: CliSessionTelemetry? = nil, sendVia: String? = nil,
                forkOf: String? = nil, sideOf: String? = nil, permissions: CliPermissionMode? = nil, accountId: String? = nil,
                titleSource: CliTitleSource? = nil, lastSummary: String? = nil, brief: String? = nil, briefKind: CliBriefKind? = nil, projectName: String? = nil) {
        self.key = key; self.deviceId = deviceId; self.hidden = hidden; self.archived = archived; self.online = online; self.engine = engine; self.nativeId = nativeId
        self.configDir = configDir; self.cwd = cwd; self.title = title; self.titleSource = titleSource; self.gitBranch = gitBranch; self.state = state; self.waitingFor = waitingFor
        self.liveIn = liveIn; self.terminal = terminal; self.model = model; self.effort = effort; self.cliVersion = cliVersion; self.lastActivityAt = lastActivityAt; self.createdAt = createdAt; self.sortOrder = sortOrder
        self.writerUnknown = writerUnknown; self.repoRoot = repoRoot; self.context = context; self.telemetry = telemetry; self.sendVia = sendVia
        self.forkOf = forkOf; self.sideOf = sideOf; self.permissions = permissions; self.accountId = accountId
        self.lastSummary = lastSummary; self.brief = brief; self.briefKind = briefKind; self.projectName = projectName
    }

    enum CodingKeys: String, CodingKey {
        case key, deviceId, hidden, archived, online, engine, nativeId, configDir, cwd, title, titleSource, gitBranch, state, waitingFor, liveIn, terminal, model, effort
        case cliVersion, createdAt, sortOrder, lastActivityAt, writerUnknown, repoRoot, context, telemetry, sendVia, forkOf, mobileNotify, sideOf, permissions, commands, accountId
        case lastSummary, brief, briefKind, projectName
    }

    private static func decodeBoundedString(
        _ container: KeyedDecodingContainer<CodingKeys>,
        forKey key: CodingKeys,
        maxUTF16: Int
    ) -> String? {
        guard let value = try? container.decodeIfPresent(String.self, forKey: key),
              !value.isEmpty,
              value.utf16.count <= maxUTF16 else {
            return nil
        }
        return value
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        key = try c.decode(String.self, forKey: .key)
        deviceId = try c.decode(String.self, forKey: .deviceId)
        hidden = try c.decode(Bool.self, forKey: .hidden)
        archived = try c.decodeIfPresent(Bool.self, forKey: .archived) ?? false
        online = try c.decode(Bool.self, forKey: .online)
        engine = try c.decode(CliEngine.self, forKey: .engine)
        nativeId = try c.decode(String.self, forKey: .nativeId)
        configDir = try c.decodeIfPresent(String.self, forKey: .configDir) ?? ""
        cwd = try c.decode(String.self, forKey: .cwd)
        title = try c.decode(String.self, forKey: .title)
        titleSource = try? c.decodeIfPresent(CliTitleSource.self, forKey: .titleSource)
        gitBranch = try c.decodeIfPresent(String.self, forKey: .gitBranch)
        state = try c.decode(CliSessionState.self, forKey: .state)
        waitingFor = try c.decodeIfPresent(String.self, forKey: .waitingFor)
        liveIn = try c.decodeIfPresent(CliLiveIn.self, forKey: .liveIn)
        terminal = try c.decodeIfPresent(String.self, forKey: .terminal)
        sendVia = try? c.decodeIfPresent(String.self, forKey: .sendVia)
        model = try c.decodeIfPresent(String.self, forKey: .model)
        if let level = try? c.decode(String.self, forKey: .effort), CliLaunches.efforts[engine]?.contains(level) == true {
            effort = level
        }
        cliVersion = try c.decodeIfPresent(String.self, forKey: .cliVersion)
        createdAt = try? c.decodeIfPresent(Int.self, forKey: .createdAt)
        sortOrder = try? c.decodeIfPresent(Double.self, forKey: .sortOrder)
        lastActivityAt = try c.decode(Int.self, forKey: .lastActivityAt)
        writerUnknown = try c.decodeIfPresent(Bool.self, forKey: .writerUnknown) ?? false
        repoRoot = try? c.decodeIfPresent(String.self, forKey: .repoRoot)
        // a usage this side cannot read is left out rather than dropping the row
        context = try? c.decodeIfPresent(CliContextUsage.self, forKey: .context)
        telemetry = try? c.decodeIfPresent(CliSessionTelemetry.self, forKey: .telemetry)
        mobileNotify = try? c.decodeIfPresent(Bool.self, forKey: .mobileNotify)
        forkOf = try? c.decodeIfPresent(String.self, forKey: .forkOf)
        sideOf = try? c.decodeIfPresent(String.self, forKey: .sideOf)
        permissions = try? c.decodeIfPresent(CliPermissionMode.self, forKey: .permissions)
        commands = (try c.decodeIfPresent([ChatSkill].self, forKey: .commands) ?? []).map { $0.asCommand() }
        accountId = try? c.decodeIfPresent(String.self, forKey: .accountId)
        lastSummary = Self.decodeBoundedString(c, forKey: .lastSummary, maxUTF16: 120)
        brief = Self.decodeBoundedString(c, forKey: .brief, maxUTF16: 120)
        briefKind = brief != nil ? (try? c.decodeIfPresent(CliBriefKind.self, forKey: .briefKind)) : nil
        projectName = Self.decodeBoundedString(c, forKey: .projectName, maxUTF16: 40)
    }
}

public struct CliTerminalCapability: Sendable, Hashable, Codable {
    public var name: String
    public var version: String
    public var ready: Bool
    public var error: String?
    public init(name: String = "herdr-core", version: String = "", ready: Bool, error: String? = nil) {
        self.name = name; self.version = version; self.ready = ready; self.error = error
    }
}

public struct CliCapability: Sendable, Hashable, Codable {
    public var engines: [CliEngine]
    public var terminal: CliTerminalCapability
    public var agyNeedsUpdate: Bool
    /// what the executor does beyond the first protocol (`launchOptions`, `models`, …); empty on older ones
    public var features: [String]
    /// engines this executor can fork directly
    public var forkEngines: [CliEngine]?
    public init(engines: [CliEngine], terminal: CliTerminalCapability, features: [String] = [], agyNeedsUpdate: Bool = false, forkEngines: [CliEngine]? = nil) {
        self.engines = engines; self.terminal = terminal; self.features = features; self.agyNeedsUpdate = agyNeedsUpdate; self.forkEngines = forkEngines
    }
    enum CodingKeys: String, CodingKey { case engines, terminal, features, agyNeedsUpdate, forkEngines }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        engines = try c.decode(LossyList<CliEngine>.self, forKey: .engines).values
        terminal = try c.decode(CliTerminalCapability.self, forKey: .terminal)
        features = (try? c.decodeIfPresent(LossyList<String>.self, forKey: .features))?.values ?? []
        agyNeedsUpdate = (try? c.decode(Bool.self, forKey: .agyNeedsUpdate)) ?? false
        forkEngines = (try? c.decodeIfPresent(LossyList<CliEngine>.self, forKey: .forkEngines))?.values
    }
}

public struct CliSearchHit: Sendable, Hashable, Decodable {
    public var key: CliSessionKey
    public var snippet: String
    public init(key: CliSessionKey, snippet: String) { self.key = key; self.snippet = snippet }
}

public struct CliDevice: Sendable, Hashable, Identifiable, Codable {
    public var id: String
    public var name: String
    public var online: Bool
    public var wakeable: Bool
    public var cliAgents: CliCapability?
    public var accounts: [CliAccountView]?
    public init(id: String, name: String, online: Bool, wakeable: Bool = false, cliAgents: CliCapability? = nil, accounts: [CliAccountView]? = nil) {
        self.id = id; self.name = name; self.online = online; self.wakeable = wakeable; self.cliAgents = cliAgents; self.accounts = accounts
    }
    enum CodingKeys: String, CodingKey { case id, name, online, wakeable, cliAgents, accounts }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        name = try c.decode(String.self, forKey: .name)
        online = try c.decode(Bool.self, forKey: .online)
        wakeable = (try? c.decodeIfPresent(Bool.self, forKey: .wakeable)) ?? false
        cliAgents = try? c.decodeIfPresent(CliCapability.self, forKey: .cliAgents)
        accounts = (try? c.decodeIfPresent(LossyList<CliAccountView>.self, forKey: .accounts))?.values
    }
}

// MARK: Items

public enum CliItemKind: String, Sendable, Hashable, Codable { case user, assistant, thinking, tool, notice, turn }
public enum CliToolStatus: String, Sendable, Hashable, Codable { case running, ok, error }
public enum CliNoticeLevel: String, Sendable, Hashable, Codable { case info, error }
public enum CliTurnPhase: String, Sendable, Hashable, Codable { case started, ended, aborted }

/// Sent once per projected turn, on its first visible item (which can change during streaming).
public struct CliTurnInfo: Sendable, Hashable, Codable {
    public enum State: String, Sendable, Hashable, Codable { case running, ended, aborted, failed }
    public var state: State
    public var startedAt: Int
    public var endedAt: Int?
    public var nativeComplete: Bool?
    public var hasDetails: Bool
    public var revision: String
    public var preview: String?
    public var activity: String?
    public var pages: [String]?
    public var files: [String]?
    public var provisionalId: String?

    public var durationMs: Int? {
        guard state != .running, let endedAt, startedAt > 0, endedAt >= startedAt else { return nil }
        return endedAt - startedAt
    }
}

public struct CliTaskEnd: Sendable, Hashable, Codable {
    public var id: String
    public var state: String
    public init(id: String, state: String) { self.id = id; self.state = state }
}

/// UTF-16 positions in the original message, before stripping annotations or media.
public struct CliPasteRange: Codable, Hashable, Sendable {
    public let start: Int
    public let length: Int

    public init(start: Int, length: Int) {
        self.start = start
        self.length = length
    }

    public static func split(_ text: String, ranges: [Self]?) -> (text: String, pastes: [String]) {
        guard let ranges, !ranges.isEmpty else { return (text, []) }
        var parts: [String] = [], pastes: [String] = []
        var end = text.startIndex
        let size = text.utf16.count
        for range in ranges {
            guard range.start >= 0, range.length > 0, range.start <= size - range.length,
                  let span = Range(NSRange(location: range.start, length: range.length), in: text),
                  // Foundation can return a UTF-16 offset inside an emoji. Keep the original message intact.
                  String.Index(span.lowerBound, within: text) != nil, String.Index(span.upperBound, within: text) != nil,
                  span.lowerBound >= end else { return (text, []) }
            parts.append(String(text[end..<span.lowerBound]).trimmingCharacters(in: .whitespacesAndNewlines))
            pastes.append(String(text[span]))
            end = span.upperBound
        }
        parts.append(String(text[end...]).trimmingCharacters(in: .whitespacesAndNewlines))
        return (parts.filter { !$0.isEmpty }.joined(separator: "\n\n"), pastes)
    }
}

/// One conversation item. Which fields are set depends on `kind`: `text` for user, assistant, thinking and notice;
/// `name`, `input`, `status` and `output` for a tool; `level` for a notice; `phase` for a turn marker.
public struct CliItem: Sendable, Hashable, Identifiable, Codable {
    public var id: String
    public var ts: Int
    public var seq: Int?
    public var kind: CliItemKind
    public var text: String
    public var images: [String]
    public var queued: Bool
    public var pasteRanges: [CliPasteRange]?
    public var queuedByUser: Bool?
    public var name: String
    public var input: String
    public var status: CliToolStatus
    public var output: String?
    public var edits: [CliToolEdit]?
    public var level: CliNoticeLevel
    public var replyPhase: String?
    public var phase: CliTurnPhase
    public var taskEnd: CliTaskEnd?
    public var turnId: String?
    public var turnInfo: CliTurnInfo?

    public init(id: String, ts: Int, kind: CliItemKind, text: String = "", pasteRanges: [CliPasteRange]? = nil, images: [String] = [], queued: Bool = false, name: String = "",
                input: String = "", status: CliToolStatus = .running, output: String? = nil, edits: [CliToolEdit]? = nil, level: CliNoticeLevel = .info, phase: CliTurnPhase = .started,
                taskEnd: CliTaskEnd? = nil, seq: Int? = nil, turnId: String? = nil, turnInfo: CliTurnInfo? = nil) {
        self.id = id; self.ts = ts; self.seq = seq; self.kind = kind; self.text = text; self.images = images; self.queued = queued; self.name = name
        self.turnId = turnId; self.turnInfo = turnInfo
        self.pasteRanges = pasteRanges
        self.queuedByUser = nil
        self.input = input; self.status = status; self.output = output; self.edits = edits; self.level = level; self.phase = phase; self.taskEnd = taskEnd
    }

    enum CodingKeys: String, CodingKey { case id, ts, seq, kind, text, pasteRanges, images, queued, queuedByUser, name, input, status, output, edits, level, phase, replyPhase, taskEnd, turnId, turnInfo }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        ts = try c.decode(Int.self, forKey: .ts)
        seq = try c.decodeIfPresent(Int.self, forKey: .seq)
        turnId = try c.decodeIfPresent(String.self, forKey: .turnId)
        turnInfo = try c.decodeIfPresent(CliTurnInfo.self, forKey: .turnInfo)
        kind = try c.decode(CliItemKind.self, forKey: .kind)
        text = ""; images = []; queued = false; queuedByUser = nil; name = ""; input = ""; status = .running; output = nil; edits = nil; level = .info; phase = .started; taskEnd = nil
        switch kind {
        case .user:
            text = try c.decode(String.self, forKey: .text)
            images = try c.decodeIfPresent([String].self, forKey: .images) ?? []
            queued = try c.decodeIfPresent(Bool.self, forKey: .queued) ?? false
            pasteRanges = try? c.decodeIfPresent([CliPasteRange].self, forKey: .pasteRanges)
            queuedByUser = try c.decodeIfPresent(Bool.self, forKey: .queuedByUser)
            if queuedByUser != true, images.isEmpty, Self.isLegacyTaskNotification(text, queued: queued) {
                taskEnd = Self.parseLegacyTaskEnd(text)
                kind = .notice; text = ""; queued = false
            } else if images.isEmpty, let peer = Self.parseLegacyAgentMessage(text) {
                kind = .tool; name = "AgentMessage"; input = peer.sender; status = .ok; output = peer.body
                text = ""; queued = false; queuedByUser = nil
            }
        case .assistant, .thinking:
            text = try c.decode(String.self, forKey: .text)
            replyPhase = try c.decodeIfPresent(String.self, forKey: .replyPhase)
        case .tool:
            name = try c.decode(String.self, forKey: .name)
            input = try c.decode(String.self, forKey: .input)
            status = try c.decode(CliToolStatus.self, forKey: .status)
            output = try c.decodeIfPresent(String.self, forKey: .output)
            if let rawEdits = try? c.decodeIfPresent(JSONValue.self, forKey: .edits) {
                edits = CliToolEdits.parseToolEdits(rawEdits)
            }
        case .notice:
            level = try c.decode(CliNoticeLevel.self, forKey: .level)
            text = try c.decode(String.self, forKey: .text)
            taskEnd = try? c.decodeIfPresent(CliTaskEnd.self, forKey: .taskEnd)
            if taskEnd != nil { text = "" }
            else if level == .info, text.drop(while: \.isWhitespace).hasPrefix("<task-notification>") {
                taskEnd = Self.parseLegacyTaskEnd(text)
                text = ""
            }
        case .turn:
            phase = try c.decodeIfPresent(CliTurnPhase.self, forKey: .phase) ?? .started
        }
    }

    private static func parseLegacyTaskEnd(_ text: String) -> CliTaskEnd? {
        let header = String(text.prefix(2048))
        let payload = header.range(of: #"<(summary|result|output)>"#, options: .regularExpression)?.lowerBound ?? header.endIndex
        let fields = String(header[..<payload])
        guard let idRegex = try? NSRegularExpression(pattern: #"^\s*<task-notification>\s*<task-id>\s*([A-Za-z0-9_./:-]{1,128})\s*</task-id>"#),
              let idMatch = idRegex.firstMatch(in: fields, range: NSRange(fields.startIndex..., in: fields)),
              let idRange = Range(idMatch.range(at: 1), in: fields),
              let stRegex = try? NSRegularExpression(pattern: #"<status>\s*([\w-]+)\s*</status>"#),
              let stMatch = stRegex.firstMatch(in: fields, range: NSRange(fields.startIndex..., in: fields)),
              let stRange = Range(stMatch.range(at: 1), in: fields) else { return nil }
        let id = String(fields[idRange])
        let raw = fields[stRange].lowercased()
        switch raw {
        case "completed": return CliTaskEnd(id: id, state: "completed")
        case "failed", "errored": return CliTaskEnd(id: id, state: "failed")
        case "cancelled", "canceled", "stopped", "shutdown", "not_found": return CliTaskEnd(id: id, state: "cancelled")
        default: return nil
        }
    }

    private static func isLegacyTaskNotification(_ text: String, queued: Bool) -> Bool {
        let header = String(text.prefix(2048))
        let payload = header.range(of: #"<(summary|result|output)>"#, options: .regularExpression)?.lowerBound ?? header.endIndex
        let fields = String(header[..<payload])
        guard fields.range(of: #"^\s*<task-notification>\s*<task-id>\s*[A-Za-z0-9_./:-]{1,128}\s*</task-id>"#, options: .regularExpression) != nil else {
            return false
        }
        let hasToolUseId = fields.range(of: #"<tool-use-id>[^<]+</tool-use-id>"#, options: .regularExpression) != nil
        let hasOutputFile = fields.range(of: #"<output-file>[^<]+</output-file>"#, options: .regularExpression) != nil
        return queued ? (hasToolUseId || hasOutputFile) : (hasToolUseId && hasOutputFile)
    }

    private static func xmlAttr(_ attrs: String, _ name: String) -> String? {
        guard let regex = try? NSRegularExpression(pattern: #"(?:^|\s)"# + name + #"="([^"<>\n]+)""#),
              let match = regex.firstMatch(in: attrs, range: NSRange(attrs.startIndex..., in: attrs)),
              let range = Range(match.range(at: 1), in: attrs) else { return nil }
        let value = attrs[range].trimmingCharacters(in: .whitespacesAndNewlines)
        return value.isEmpty ? nil : value
    }

    private static func shortPeerId(_ value: String) -> String {
        let stripped = value.trimmingCharacters(in: .whitespacesAndNewlines)
            .replacingOccurrences(of: #"^uds:[/\\]+(?:\.[\\/]+pipe[\\/]+)?(?:LOCAL[\\/]+)?(?:cc-msg-)?"#, with: "", options: [.regularExpression, .caseInsensitive])
            .replacingOccurrences(of: #"^local_"#, with: "", options: [.regularExpression, .caseInsensitive])
        if stripped.range(of: #"^[A-Za-z0-9_-]{12,}$"#, options: .regularExpression) != nil {
            return String(stripped.prefix(8))
        }
        return stripped
    }

    private static func formatAgentSender(session: Bool, from: String?, name: String?) -> String {
        let cleanName = name?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let cleanFrom = from?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let shortFrom = cleanFrom.isEmpty ? "" : shortPeerId(cleanFrom)
        if session {
            if !cleanName.isEmpty { return "会话 \(cleanName)" }
            if !shortFrom.isEmpty { return "会话 \(shortFrom)" }
            return "其他会话"
        }
        if !cleanName.isEmpty, cleanName.lowercased() != "general-purpose", cleanName != cleanFrom {
            return !shortFrom.isEmpty && !cleanName.contains(shortFrom) ? "子 Agent \(cleanName) (\(shortFrom))" : "子 Agent \(cleanName)"
        }
        return shortFrom.isEmpty ? "子 Agent" : "子 Agent \(shortFrom)"
    }

    private static func parseLegacyAgentMessage(_ text: String) -> (sender: String, body: String)? {
        func match(_ pattern: String) -> (attrs: String, body: String)? {
            guard let regex = try? NSRegularExpression(pattern: pattern, options: [.dotMatchesLineSeparators]),
                  let m = regex.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)),
                  let r1 = Range(m.range(at: 1), in: text),
                  let r2 = Range(m.range(at: 2), in: text) else { return nil }
            return (String(text[r1]), text[r2].trimmingCharacters(in: .whitespacesAndNewlines))
        }
        if let m = match(#"^\s*<agent-message\b([^>\n]*)>(.*?)</agent-message>\s*$"#) {
            guard let from = xmlAttr(m.attrs, "from"), !m.body.isEmpty else { return nil }
            let name = xmlAttr(m.attrs, "name") ?? xmlAttr(m.attrs, "from-name")
            return (formatAgentSender(session: false, from: from, name: name), m.body)
        }
        if let m = match(#"^\s*<teammate-message\b([^>\n]*)>(.*?)</teammate-message>\s*$"#) {
            guard let id = xmlAttr(m.attrs, "teammate_id"), !m.body.isEmpty else { return nil }
            return (formatAgentSender(session: false, from: id, name: nil), m.body)
        }
        if let m = match(#"^\s*(?:Another Claude session sent a message(?:\s+while you were working)?:\s*\n)?<cross-session-message\b([^>\n]*)>(.*?)</cross-session-message>\s*$"#) {
            let from = xmlAttr(m.attrs, "from")
            let fromName = xmlAttr(m.attrs, "from-name") ?? xmlAttr(m.attrs, "name")
            guard (from != nil || fromName != nil), !m.body.isEmpty,
                  !m.body.hasPrefix("[NexBot]"), !m.body.hasPrefix("[NexBot 远程") else { return nil }
            return (formatAgentSender(session: true, from: from, name: fromName), m.body)
        }
        return nil
    }
}

// MARK: Requests

public enum CliRequestKind: String, Sendable, Hashable, Codable {
    case permission
    case question
    case secretFill = "secret-fill"
    case secretReveal = "secret-reveal"
}
/// Who closed a request: the CLI in the terminal, the CLI's own timeout, nex_bot's answer, or the session went away.
public enum CliResolvedBy: String, Sendable, Hashable, Decodable { case terminal, timeout, nexbot, gone }
public enum CliDecision: String, Sendable, Hashable, Codable { case allow, deny, discuss, skip }

public struct CliQuestionOption: Sendable, Hashable, Decodable {
    public var label: String
    public var description: String?
    public init(label: String, description: String? = nil) { self.label = label; self.description = description }
}

public struct CliQuestion: Sendable, Hashable, Decodable {
    public var question: String
    public var header: String?
    public var options: [CliQuestionOption]
    public var multiSelect: Bool
    public var optional: Bool
    public var allowOther: Bool
    public init(
        question: String,
        header: String? = nil,
        options: [CliQuestionOption],
        multiSelect: Bool = false,
        optional: Bool = false,
        allowOther: Bool = true
    ) {
        self.question = question
        self.header = header
        self.options = options
        self.multiSelect = multiSelect
        self.optional = optional
        self.allowOther = allowOther
    }
    enum CodingKeys: String, CodingKey { case question, header, options, multiSelect, optional, allowOther }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        question = try c.decode(String.self, forKey: .question)
        header = try c.decodeIfPresent(String.self, forKey: .header)
        options = try c.decode([CliQuestionOption].self, forKey: .options)
        multiSelect = try c.decodeIfPresent(Bool.self, forKey: .multiSelect) ?? false
        optional = try c.decodeIfPresent(Bool.self, forKey: .optional) ?? false
        allowOther = try c.decodeIfPresent(Bool.self, forKey: .allowOther) ?? true
    }
}

public struct CliRequest: Sendable, Hashable, Identifiable, Decodable {
    public var id: String
    public var key: CliSessionKey
    public var kind: CliRequestKind
    public var tool: String
    public var summary: String
    public var reviewReason: String?
    public var mobileTitle: String?
    public var mobileSubtitle: String?
    public var mobilePreview: String?
    /// Core explicitly marks whether a permission card may offer quick approve/deny on notifications or Live Activity.
    public var quick: Bool?
    /// Core marks whether the mobile preview is a shell command.
    public var command: Bool?
    /// The tool's arguments in full, when the computer sent them.
    public var detail: String?
    public var options: [String]?
    public var questions: [CliQuestion]?
    /// The computer can allow this kind of call for the rest of the session (answer with `always`).
    public var always: Bool?
    /// Secret fill or reveal card payload for `secret-fill` / `secret-reveal` requests.
    public var secret: SecretCardView?
    /// Epoch milliseconds.
    public var createdAt: Int
    public var expiresAt: Int
    public init(id: String, key: CliSessionKey, kind: CliRequestKind = .permission, tool: String = "", summary: String = "", detail: String? = nil, options: [String]? = nil,
                questions: [CliQuestion]? = nil, always: Bool? = nil, secret: SecretCardView? = nil, createdAt: Int = 0, expiresAt: Int) {
        self.id = id; self.key = key; self.kind = kind; self.tool = tool; self.summary = summary; self.detail = detail; self.options = options
        self.questions = questions; self.always = always; self.secret = secret; self.createdAt = createdAt; self.expiresAt = expiresAt
    }
    public static let messageConfirmationTool = "nexbot:message:confirm"
    public static let messageConfirmationTitle = "发送会话消息"
    public var isMessageConfirmation: Bool { kind == .permission && tool == Self.messageConfirmationTool }
    /// Offers "本会话总是允许".
    public var offersAlways: Bool { kind == .permission && !isMessageConfirmation && always == true }
}

// MARK: Errors

/// The standard wording of Core's `code` (`CLI_ERROR_TEXT`).
public enum CliErrorText {
    public static let byCode: [String: String] = [
        "disabled": "Agent 会话已关闭", "paused": "本机控制已暂停", "hc_unavailable": "终端组件不可用", "hc_version": "终端组件版本不符",
        "cli_missing": "找不到所选运行工具", "cwd_missing": "工作目录不存在", "not_found": "会话不存在", "not_in_terminal": "会话正在电脑其他窗口打开，关闭后可继续",
        "stopped": "会话已停止", "open_elsewhere": "这个会话正在电脑上运行", "read_only": "只看，不能输入", "too_large": "内容太长",
        "invalid": "参数不合法", "busy": "上一个操作还没完成", "turn_changed": "目标轮次已经结束", "conflict": "内容已被另一端修改，请刷新后重试",
        "device_offline": "电脑离线", "unknown": "结果未知",
    ]

    /// The line to show for a failed call: Core's own wording when it sent some, else the code's standard text.
    public static func text(for error: Error, fallback: String = "操作失败") -> String {
        let e = CoreError.wrap(error)
        if let code = e.code, let standard = byCode[code] {
            let detail = e.message.trimmingCharacters(in: .whitespacesAndNewlines)
            return FailureText.message(detail, fallback: standard)
        }
        return FailureText.message(e.message, fallback: fallback)
    }
}

// MARK: Overview and supervision

public struct CliSnapshot: Sendable, Decodable {
    public var devices: [CliDevice]
    public var sessions: [CliSession]
    public var requests: [CliRequest]
    public var workbench: [CliWorkbenchSession]
    public var deletedKeys: [CliSessionKey]
    /// Older Cores may serve teams only on the separate endpoint.
    public var teams: [CliTeamRunView]?
    /// Workspace-wide automation pause toggle; nil from older Cores.
    public var paused: Bool?
    public init(devices: [CliDevice] = [], sessions: [CliSession] = [], requests: [CliRequest] = [], workbench: [CliWorkbenchSession] = [], deletedKeys: [CliSessionKey] = [], teams: [CliTeamRunView]? = nil, paused: Bool? = nil) {
        self.devices = devices; self.sessions = sessions; self.requests = requests; self.workbench = workbench; self.deletedKeys = deletedKeys
        self.teams = teams; self.paused = paused
    }
    enum CodingKeys: String, CodingKey { case devices, sessions, requests, workbench, deletedKeys, teams, paused }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        devices = (try? c.decodeIfPresent(LossyList<CliDevice>.self, forKey: .devices))?.values ?? []
        sessions = (try? c.decodeIfPresent(LossyList<CliSession>.self, forKey: .sessions))?.values ?? []
        requests = (try? c.decodeIfPresent(LossyList<CliRequest>.self, forKey: .requests))?.values ?? []
        workbench = (try? c.decodeIfPresent(LossyList<CliWorkbenchSession>.self, forKey: .workbench))?.values ?? []
        deletedKeys = (try? c.decodeIfPresent(LossyList<String>.self, forKey: .deletedKeys))?.values ?? []
        teams = (try? c.decodeIfPresent(LossyList<CliTeamRunView>.self, forKey: .teams))?.values
        paused = try? c.decodeIfPresent(Bool.self, forKey: .paused)
    }
}

public enum CliWorkbenchKind: String, Sendable, Hashable, Codable { case main, fork, side, worker }

public struct CliWorkbenchSession: Sendable, Hashable, Identifiable, Codable {
    public var id: String
    public var sessionKey: CliSessionKey?
    public var deviceId: String?
    public var engine: CliEngine?
    public var cwd: String
    public var parentId: String?
    public var kind: CliWorkbenchKind
    public var title: String
    public var archived: Bool
    public var deleted: Bool
    public var version: Int
    public var activeAccountId: String?
    public var segmentCount: Int?
    public var hasPendingHandoff: Bool?

    public init(id: String, sessionKey: CliSessionKey? = nil, deviceId: String? = nil, engine: CliEngine? = nil, cwd: String = "",
                parentId: String? = nil, kind: CliWorkbenchKind = .main, title: String = "", archived: Bool = false, deleted: Bool = false, version: Int = 0,
                activeAccountId: String? = nil, segmentCount: Int? = nil, hasPendingHandoff: Bool? = nil) {
        self.id = id; self.sessionKey = sessionKey; self.deviceId = deviceId; self.engine = engine; self.cwd = cwd
        self.parentId = parentId; self.kind = kind; self.title = title; self.archived = archived; self.deleted = deleted; self.version = version
        self.activeAccountId = activeAccountId; self.segmentCount = segmentCount; self.hasPendingHandoff = hasPendingHandoff
    }

    enum CodingKeys: String, CodingKey { case id, sessionKey, deviceId, engine, cwd, parentId, kind, title, archived, deleted, version, activeAccountId, segmentCount, hasPendingHandoff }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        sessionKey = try? c.decodeIfPresent(String.self, forKey: .sessionKey)
        deviceId = try? c.decodeIfPresent(String.self, forKey: .deviceId)
        engine = try? c.decodeIfPresent(CliEngine.self, forKey: .engine)
        cwd = (try? c.decodeIfPresent(String.self, forKey: .cwd)) ?? ""
        parentId = try? c.decodeIfPresent(String.self, forKey: .parentId)
        kind = (try? c.decodeIfPresent(CliWorkbenchKind.self, forKey: .kind)) ?? .main
        title = (try? c.decodeIfPresent(String.self, forKey: .title)) ?? ""
        archived = (try? c.decodeIfPresent(Bool.self, forKey: .archived)) ?? false
        deleted = (try? c.decodeIfPresent(Bool.self, forKey: .deleted)) ?? false
        version = (try? c.decodeIfPresent(Int.self, forKey: .version)) ?? 0
        activeAccountId = try? c.decodeIfPresent(String.self, forKey: .activeAccountId)
        segmentCount = try? c.decodeIfPresent(Int.self, forKey: .segmentCount)
        hasPendingHandoff = try? c.decodeIfPresent(Bool.self, forKey: .hasPendingHandoff)
    }
}

public struct CliWorkbenchMeta: Sendable, Hashable {
    public var id: String
    public var version: Int
    public var title: String
    public var parent: CliSessionKey?
    /// The parent may not have a session key yet, or be absent from this snapshot.
    public var parentId: String?
    public var kind: CliWorkbenchKind
    public var archived: Bool
    public var deleted: Bool
    public var activeAccountId: String?
    public var hasPendingHandoff: Bool

    public init(
        id: String, version: Int, title: String, parent: CliSessionKey? = nil, parentId: String? = nil,
        kind: CliWorkbenchKind = .main, archived: Bool = false, deleted: Bool = false,
        activeAccountId: String? = nil, hasPendingHandoff: Bool = false
    ) {
        self.id = id
        self.version = version
        self.title = title
        self.parent = parent
        self.parentId = parentId
        self.kind = kind
        self.archived = archived
        self.deleted = deleted
        self.activeAccountId = activeAccountId
        self.hasPendingHandoff = hasPendingHandoff
    }
}

public struct CliBranchResult: Sendable, Hashable, Decodable {
    public var id: String
    public var parentId: String?
    public var version: Int
}

public struct CliGitInfo: Sendable, Hashable, Decodable {
    public var source: String
    public var project: String?
    public var worktree: String?
    public var worktreeName: String?
    public var branch: String?
    public var head: String?
    public var files: [String]
    public var added: Int?
    public var removed: Int?
    public var error: String?

    enum CodingKeys: String, CodingKey { case source, project, worktree, worktreeName, branch, head, files, added, removed, error }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        source = (try? c.decode(String.self, forKey: .source)) ?? "none"
        project = try? c.decodeIfPresent(String.self, forKey: .project)
        worktree = try? c.decodeIfPresent(String.self, forKey: .worktree)
        worktreeName = try? c.decodeIfPresent(String.self, forKey: .worktreeName)
        branch = try? c.decodeIfPresent(String.self, forKey: .branch)
        head = try? c.decodeIfPresent(String.self, forKey: .head)
        files = (try? c.decodeIfPresent([String].self, forKey: .files)) ?? []
        added = try? c.decodeIfPresent(Int.self, forKey: .added)
        removed = try? c.decodeIfPresent(Int.self, forKey: .removed)
        error = try? c.decodeIfPresent(String.self, forKey: .error)
    }
}

public struct CliNote: Sendable, Hashable, Identifiable, Decodable {
    public var id: String
    public var message: String
    public var num: Int
    public var start: Int?
    public var end: Int?
    public var quote: String
    public var body: String
    public var version: Int

    public init(id: String, message: String, num: Int = 1, start: Int? = nil, end: Int? = nil, quote: String, body: String, version: Int = 1) {
        self.id = id; self.message = message; self.num = num; self.start = start; self.end = end; self.quote = quote; self.body = body; self.version = version
    }

    enum CodingKeys: String, CodingKey { case id, message, num, start, end, quote, body, version }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        message = try c.decode(String.self, forKey: .message)
        num = (try? c.decodeIfPresent(Int.self, forKey: .num)) ?? 1
        start = try? c.decodeIfPresent(Int.self, forKey: .start)
        end = try? c.decodeIfPresent(Int.self, forKey: .end)
        quote = (try? c.decodeIfPresent(String.self, forKey: .quote)) ?? ""
        body = (try? c.decodeIfPresent(String.self, forKey: .body)) ?? ""
        version = (try? c.decodeIfPresent(Int.self, forKey: .version)) ?? 1
    }
}

public struct CliTranslationVerdict: Sendable, Hashable, Codable {
    public var verdict: String
    public var offerManual: Bool
    public var decidedBy: String?
    public var decision: String?
    public var policyVersion: Int?
    public var sourceHash: String?
    public var confidence: Double?
    public var retryAt: Int?

    public init(verdict: String, offerManual: Bool, decidedBy: String? = nil, decision: String? = nil,
                policyVersion: Int? = nil, sourceHash: String? = nil, confidence: Double? = nil, retryAt: Int? = nil) {
        self.verdict = verdict; self.offerManual = offerManual; self.decidedBy = decidedBy
        self.decision = decision; self.policyVersion = policyVersion; self.sourceHash = sourceHash
        self.confidence = confidence; self.retryAt = retryAt
    }

    /// Streaming edits can preserve the item ID. Legacy and unversioned decisions cannot veto a new Core check.
    public func skipsAutomaticTranslation(of source: String, now: Int) -> Bool {
        guard policyVersion == 2, decision == "skip", sourceHash == LocalContentCache.digest(source) else { return false }
        if let retryAt { return decidedBy == "rule" && retryAt > now }
        return decidedBy == "jev"
    }
}

public struct CliTranslationResponse: Sendable, Hashable, Codable {
    public var translation: String?
    public var verdict: String?
    public var offerManual: Bool?
    public var decidedBy: String?
    public var decision: String?
    public var policyVersion: Int?
    public var sourceHash: String?
    public var confidence: Double?
    public var retryAt: Int?
    public init(translation: String? = nil, verdict: String? = nil, offerManual: Bool? = nil, decidedBy: String? = nil,
                decision: String? = nil, policyVersion: Int? = nil, sourceHash: String? = nil,
                confidence: Double? = nil, retryAt: Int? = nil) {
        self.translation = translation; self.verdict = verdict; self.offerManual = offerManual; self.decidedBy = decidedBy
        self.decision = decision; self.policyVersion = policyVersion; self.sourceHash = sourceHash
        self.confidence = confidence; self.retryAt = retryAt
    }

    var tag: CliTranslationVerdict? {
        guard let verdict, let offerManual else { return nil }
        return CliTranslationVerdict(verdict: verdict, offerManual: offerManual, decidedBy: decidedBy, decision: decision,
                                     policyVersion: policyVersion, sourceHash: sourceHash, confidence: confidence, retryAt: retryAt)
    }
}

public struct CliItemsPage: Sendable, Decodable {
    public var items: [CliItem]
    public var more: Bool
    public var nextBefore: String?
    public var epoch: Int?
    public var view: String?
    public var translationEnabled: Bool
    public var translationAuto: Bool
    public var translationVerdicts: [String: CliTranslationVerdict]
    public init(items: [CliItem], more: Bool, nextBefore: String? = nil, epoch: Int? = nil, view: String? = nil, translationEnabled: Bool = false, translationAuto: Bool = false, translationVerdicts: [String: CliTranslationVerdict] = [:]) {
        self.items = items; self.more = more; self.nextBefore = nextBefore; self.epoch = epoch; self.view = view; self.translationEnabled = translationEnabled; self.translationAuto = translationAuto; self.translationVerdicts = translationVerdicts
    }
    enum CodingKeys: String, CodingKey { case items, more, nextBefore, epoch, view, translationEnabled, translationAuto, translationVerdicts }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        view = try c.decodeIfPresent(String.self, forKey: .view)
        items = (try? c.decodeIfPresent(LossyList<CliItem>.self, forKey: .items))?.values ?? []
        more = (try? c.decodeIfPresent(Bool.self, forKey: .more)) == true
        nextBefore = try? c.decodeIfPresent(String.self, forKey: .nextBefore)
        epoch = try? c.decodeIfPresent(Int.self, forKey: .epoch)
        translationEnabled = (try? c.decodeIfPresent(Bool.self, forKey: .translationEnabled)) == true
        translationAuto = (try? c.decodeIfPresent(Bool.self, forKey: .translationAuto)) == true
        translationVerdicts = (try? c.decodeIfPresent([String: CliTranslationVerdict].self, forKey: .translationVerdicts)) ?? [:]
    }
}

/// The switches of "自动处理设置" that the clients show.
public struct CliSupervisionSettings: Sendable, Hashable, Equatable {
    public var transientRetry: Bool
    public var usageLimit: Bool
    public var wakeup: Bool
    public var triage: Bool
    public var decide: Bool
    public var wake: Bool
    public static let defaults = CliSupervisionSettings(transientRetry: true, usageLimit: false, wakeup: false, triage: false, decide: false, wake: false)
    public init(transientRetry: Bool, usageLimit: Bool, wakeup: Bool, triage: Bool = false, decide: Bool = false, wake: Bool = false) {
        self.transientRetry = transientRetry; self.usageLimit = usageLimit; self.wakeup = wakeup
        self.triage = triage; self.decide = decide; self.wake = wake
    }
}

public struct CliSupervision: Sendable, Hashable, Decodable {
    public var settings: CliSupervisionSettings
    /// Folders with settings of their own.
    public var overrides: Int
    /// Actions waiting for their time.
    public var pending: Int

    public init(settings: CliSupervisionSettings = .defaults, overrides: Int = 0, pending: Int = 0) {
        self.settings = settings; self.overrides = overrides; self.pending = pending
    }

    public init(from decoder: Decoder) throws {
        let root = try decoder.singleValueContainer().decode(JSONValue.self)
        let defaults = root["defaults"], global = root["global"]
        func flag(_ key: String, _ fallback: Bool) -> Bool {
            if case .bool(let v)? = global?[key] { return v }
            if case .bool(let v)? = defaults?[key] { return v }
            return fallback
        }
        let base = CliSupervisionSettings.defaults
        settings = CliSupervisionSettings(transientRetry: flag("transientRetry", base.transientRetry), usageLimit: flag("usageLimit", base.usageLimit),
                                          wakeup: flag("wakeup", base.wakeup), triage: flag("triage", base.triage),
                                          decide: flag("decide", base.decide), wake: flag("wake", base.wake))
        overrides = root["workspaces"]?.arrayValue?.count ?? 0
        pending = root["actions"]?.arrayValue?.filter { $0["status"]?.stringValue == "pending" }.count ?? 0
    }
}

public struct CliForkResult: Sendable, Hashable, Decodable {
    public var botId: String
    public var conversationId: String
}

public struct CliLaunchEcho: Sendable, Equatable {
    public let text: String
    public var pasteRanges: [CliPasteRange]? = nil
    public var localImages: [CliImageUpload] = []
    public var nativeQueued = false
}

struct CliKeyResult: Decodable, Sendable { let key: String }
public struct CliClaudeSettings: Encodable, Equatable, Sendable {
    public let model: String?
    public let effort: String?

    public init(model: String?, effort: String?) {
        self.model = model
        self.effort = effort
    }
}

public struct CliSendResult: Decodable, Sendable {
    public let messageId: String?
    let turn: Int?
    let started: Bool?
    public let status: String?
    let delivery: String?
    public let nativeQueued: Bool?
    /// An idle Claude session on the computer did not take the message in: Claude holds it for approval there.
    public let held: Bool?
    public let errorCode: String?
    public let errorMessage: String?
    public var dispatched: Bool { status == nil || status == "sent" || status == "confirmed" }
    public var enqueued: Bool { status == "pending" || status == "claimed" }
    public var failureMessage: String? {
        let detail = errorMessage?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if let code = errorCode, let standard = CliErrorText.byCode[code] {
            return FailureText.message(detail, fallback: standard)
        }
        guard !detail.isEmpty else { return nil }
        return FailureText.message(detail, fallback: "发送失败")
    }
    /// What the composer says after a send that Claude is holding.
    public static let heldNote = "Claude 尚未收下，可能需在电脑上批准"
}
struct CliOutcomeResult: Decodable, Sendable { let outcome: String? }

public struct CliQueuedEntry: Decodable, Identifiable, Equatable, Sendable {
    public var pasteRanges: [CliPasteRange]? = nil
    public let id: String
    public let version: Int
    public let text: String
    public let status: String
    public var command: String? = nil
    public var isCompact: Bool { command == "compact" }
    /// Internal setup slash commands (`/model`, `/effort`) queued alongside a message without creating a visible user turn.
    public var isHiddenCommand: Bool {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.range(of: #"^/(?:model|effort)[ \t]+\S[^\r\n]*$"#, options: [.regularExpression, .caseInsensitive]) != nil
    }
    public var isHiddenInQueue: Bool { isCompact || isHiddenCommand }
    public var createdAt: Int? = nil
    public var seq: Int? = nil
    public var clientMessageId: String? = nil
    public var delivery: String? = nil
    public var revisesMessageId: String? = nil
    public var errorCode: String? = nil
    public var errorMessage: String? = nil

    public func failureBadgeText(codex: Bool) -> String {
        let fallback = (codex && errorCode == "read_only")
            ? "Codex 未就绪"
            : (errorCode.flatMap { $0 == "unknown" ? nil : CliErrorText.byCode[$0] } ?? "发送失败")
        let detail = errorMessage?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        guard !detail.isEmpty else { return fallback }
        return FailureText.message(detail, fallback: fallback)
    }

    /// A harness may wrap pasted text or record the signed URL used to deliver a private image.
    public static func echoText(_ text: String) -> String {
        var body = CliTranscript.stripLeadingMemoryContext(CliTranscript.unwrapPastedContent(text))
        if body.contains("?ticket=") {
            body = body.replacingOccurrences(of: #"https?://[^/\s()\"'<>]+(/api/cli-agents/images/[0-9a-fA-F-]{36})\?ticket=[0-9]+\.[0-9a-f]{64}"#,
                                             with: "$1", options: .regularExpression)
        }
        // For comparison only: a terminal can wrap the message or drop a line break.
        return body.split(whereSeparator: \.isWhitespace).joined()
    }
}
public struct CliSessionQueue: Decodable, Equatable, Sendable {
    public let sessionKey: String
    public let entries: [CliQueuedEntry]
    public let paused: Bool
    public let pauseReason: String?
    public var compactEntry: CliQueuedEntry? {
        entries.first { $0.isCompact && ["pending", "claimed", "failed", "uncertain"].contains($0.status) }
    }
}

// MARK: WebSocket messages

public enum CliSuggestionSource: String, Codable, Sendable, Equatable {
    case native
    case core
}

public struct CliSuggestion: Sendable, Equatable {
    public let text: String
    public let id: String?
    public let turnId: String?
    public let source: CliSuggestionSource?

    public init(text: String, id: String? = nil, turnId: String? = nil, source: CliSuggestionSource? = nil) {
        self.text = text
        self.id = id
        self.turnId = turnId
        self.source = source
    }
}

public enum CliServerMessage: Sendable {
    case queue(CliSessionQueue)
    case workbench([CliWorkbenchSession])
    case team(runs: [CliTeamRunView]?, run: CliTeamRunView?)
    case accounts(deviceId: String, accounts: [CliAccountView])
    case auth(CliAuthFlowView)
    case list(devices: [CliDevice], sessions: [CliSession])
    case listFragment(devices: [CliDevice]?, sessions: [CliSession])
    case listDelta(upserts: [CliSession], removes: [CliSessionKey], devices: [CliDevice]?, summarySettingsChanged: Bool)
    case items(key: CliSessionKey, items: [CliItem], reset: Bool, more: Bool?, epoch: Int?, removeIds: [String]?, view: String?, nextBefore: String?)
    case itemFragment(key: CliSessionKey, items: [CliItem], reset: Bool, more: Bool?, epoch: Int?, removeIds: [String]?, view: String?, nextBefore: String?)
    case cachedItems(key: CliSessionKey, items: [CliItem], more: Bool, snapshot: [String], epoch: Int?, view: String?, nextBefore: String?)
    case termOpened(req: String, sid: UInt32, cols: Int, rows: Int, observe: Bool)
    case termSize(sid: UInt32, cols: Int, rows: Int)
    case termClosed(sid: UInt32, reason: String)
    case error(code: String, req: String?, message: String?)
    case summary(waiting: Int, running: Int, paused: Bool? = nil)
    case requests(key: CliSessionKey, requests: [CliRequest])
    case requestResolved(key: CliSessionKey, id: String, by: CliResolvedBy)
    case telemetry(key: CliSessionKey, telemetry: CliSessionTelemetry?)
    case suggestion(key: CliSessionKey, suggestion: CliSuggestion)
    case attention(sessions: [CliAttentionView], needsYou: Int, unread: Int, mobileCompletions: [CliAttentionView] = [])
    case pong

    private struct Envelope: Decodable { let type: String }
    private struct ListBody: Decodable { let devices: LossyList<CliDevice>; let sessions: LossyList<CliSession>; let continues: Bool? }
    private struct DeltaBody: Decodable { let summarySettingsChanged: Bool?; let upserts: LossyList<CliSession>; let removes: [String]; let devices: LossyList<CliDevice>?; let continues: Bool? }
    private struct ItemsBody: Decodable { let key: String; let items: LossyList<CliItem>; let epoch: Int?; let removeIds: [String]?; let reset: Bool?; let more: Bool?; let nextBefore: String?; let continues: Bool?; let snapshot: [String]?; let view: String? }
    private struct OpenedBody: Decodable { let req: String; let sid: UInt32; let cols: Int; let rows: Int; let observe: Bool }
    private struct SizeBody: Decodable { let sid: UInt32; let cols: Int; let rows: Int }
    private struct ClosedBody: Decodable { let sid: UInt32; let reason: String }
    private struct ErrorBody: Decodable { let code: String; let req: String?; let message: String? }
    private struct SummaryBody: Decodable { let waiting: Int; let running: Int; let paused: Bool? }
    private struct RequestsBody: Decodable { let key: String; let requests: LossyList<CliRequest> }
    private struct ResolvedBody: Decodable { let key: String; let id: String; let by: CliResolvedBy }
    private struct TelemetryBody: Decodable { let key: String; let telemetry: CliSessionTelemetry? }
    private struct SuggestionBody: Decodable { let key: String; let text: String; let id: String?; let turnId: String?; let source: String? }
    private struct AttentionBody: Decodable { let sessions: LossyList<CliAttentionView>; let needsYou: Int; let unread: Int; let mobileCompletions: LossyList<CliAttentionView>? }
    private struct TeamBody: Decodable { let runs: LossyList<CliTeamRunView>?; let run: CliTeamRunView? }
    private struct AccountsBody: Decodable { let deviceId: String; let accounts: LossyList<CliAccountView> }
    private struct AuthBody: Decodable { let flow: CliAuthFlowView }

    /// Nil for anything that is not a known, well-formed message.
    public static func parse(_ data: Data) -> CliServerMessage? {
        let decoder = JSONDecoder()
        guard let type = (try? decoder.decode(Envelope.self, from: data))?.type else { return nil }
        func body<T: Decodable>(_ kind: T.Type) -> T? { try? decoder.decode(kind, from: data) }
        switch type {
        case "queue":
            struct QueueBody: Decodable { let queue: CliSessionQueue }
            return body(QueueBody.self).map { .queue($0.queue) }
        case "workbench":
            struct WorkbenchBody: Decodable { let sessions: LossyList<CliWorkbenchSession> }
            return body(WorkbenchBody.self).map { .workbench($0.sessions.values) }
        case "cli.team":
            guard let b = body(TeamBody.self), b.runs != nil || b.run != nil else { return nil }
            return .team(runs: b.runs?.values, run: b.run)
        case "cli.accounts":
            return body(AccountsBody.self).map { .accounts(deviceId: $0.deviceId, accounts: $0.accounts.values) }
        case "cli.auth":
            return body(AuthBody.self).map { .auth($0.flow) }
        case "list": return body(ListBody.self).map {
            if $0.continues == true { return .listFragment(devices: $0.devices.values, sessions: $0.sessions.values) }
            return .list(devices: $0.devices.values, sessions: $0.sessions.values)
        }
        case "list.delta": return body(DeltaBody.self).map { delta in
            if delta.continues == true { return .listFragment(devices: nil, sessions: delta.upserts.values) }
            let legacySignal = delta.upserts.values.isEmpty && delta.removes.isEmpty && delta.devices == nil
            return .listDelta(upserts:delta.upserts.values, removes:delta.removes, devices:delta.devices?.values,
                              summarySettingsChanged:delta.summarySettingsChanged ?? legacySignal)
        }
        case "items": return body(ItemsBody.self).map {
            if $0.continues == true { return .itemFragment(key: $0.key, items: $0.items.values, reset: $0.reset ?? false, more: $0.more, epoch: $0.epoch, removeIds: $0.removeIds, view: $0.view, nextBefore: $0.nextBefore) }
            if let snapshot = $0.snapshot { return .cachedItems(key: $0.key, items: $0.items.values, more: $0.more == true, snapshot: snapshot, epoch: $0.epoch, view: $0.view, nextBefore: $0.nextBefore) }
            return .items(key: $0.key, items: $0.items.values, reset: $0.reset ?? false, more: $0.more, epoch: $0.epoch, removeIds: $0.removeIds, view: $0.view, nextBefore: $0.nextBefore)
        }
        case "term.opened": return body(OpenedBody.self).map { .termOpened(req: $0.req, sid: $0.sid, cols: $0.cols, rows: $0.rows, observe: $0.observe) }
        case "term.size": return body(SizeBody.self).map { .termSize(sid: $0.sid, cols: $0.cols, rows: $0.rows) }
        case "term.closed": return body(ClosedBody.self).map { .termClosed(sid: $0.sid, reason: $0.reason) }
        case "error": return body(ErrorBody.self).map { .error(code: $0.code, req: $0.req, message: $0.message) }
        case "summary": return body(SummaryBody.self).map { .summary(waiting: $0.waiting, running: $0.running, paused: $0.paused) }
        case "requests": return body(RequestsBody.self).map { b in .requests(key: b.key, requests: b.requests.values.filter { $0.key == b.key }) }
        case "request.resolved": return body(ResolvedBody.self).map { .requestResolved(key: $0.key, id: $0.id, by: $0.by) }
        case "telemetry": return body(TelemetryBody.self).map { .telemetry(key: $0.key, telemetry: $0.telemetry) }
        case "suggestion": return body(SuggestionBody.self).map { b in
            let text = Self.normalizeSuggestionText(b.text)
            let source = b.source.flatMap(CliSuggestionSource.init(rawValue:))
            let trimmedId = b.id?.trimmingCharacters(in: .whitespacesAndNewlines)
            let id = (trimmedId?.isEmpty == false) ? trimmedId : nil
            return .suggestion(key: b.key, suggestion: CliSuggestion(text: text, id: id, turnId: b.turnId, source: source))
        }
        case "attention":
            guard let b = body(AttentionBody.self), b.needsYou >= 0, b.unread >= 0 else { return nil }
            return .attention(
                sessions: b.sessions.values,
                needsYou: b.needsYou,
                unread: b.unread,
                mobileCompletions: b.mobileCompletions?.values ?? []
            )
        case "pong": return .pong
        default: return nil
        }
    }

    private static func normalizeSuggestionText(_ raw: String) -> String {
        var collapsed = ""
        collapsed.reserveCapacity(min(raw.count, 240))
        var lastWasSpace = true
        for scalar in raw.unicodeScalars {
            let cat = scalar.properties.generalCategory
            let isControlOrBreak = cat == .control || cat == .lineSeparator || cat == .paragraphSeparator
            let isSpace = isControlOrBreak || scalar.properties.isWhitespace
            if isSpace {
                if !lastWasSpace {
                    collapsed.append(" ")
                    lastWasSpace = true
                }
            } else {
                collapsed.unicodeScalars.append(scalar)
                lastWasSpace = false
            }
        }
        if collapsed.last == " " { collapsed.removeLast() }
        let maxUTF16 = 240
        if collapsed.utf16.count <= maxUTF16 { return collapsed }
        var out = ""
        var units = 0
        for ch in collapsed {
            let count = ch.utf16.count
            if units + count > maxUTF16 { break }
            out.append(ch)
            units += count
        }
        return out.trimmingCharacters(in: .whitespaces)
    }
}

public struct CliSessionSortUpdate: Sendable, Hashable, Encodable {
    public let key: CliSessionKey
    public let sortOrder: Double?

    public init(key: CliSessionKey, sortOrder: Double?) {
        self.key = key
        self.sortOrder = sortOrder
    }

    enum CodingKeys: String, CodingKey { case key, sortOrder }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(key, forKey: .key)
        try c.encode(sortOrder, forKey: .sortOrder)
    }
}
