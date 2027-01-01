import Foundation

/// Decodes any JSON object into a ``Row`` and exposes typed accessors over it.
public protocol RowBacked: Codable, Sendable, Hashable, Identifiable {
    var row: Row { get }
    init(row: Row)
}
extension RowBacked {
    public init(from decoder: Decoder) throws { self.init(row: try Row(from: decoder)) }
    public func encode(to encoder: Encoder) throws { try row.encode(to: encoder) }
    public var id: String { row.string("id") ?? "" }
}

public enum BotNotificationKind: String, Sendable {
    case approval, reply, report, urgentReply, knowledgeReminder

    public var requiresReplyOptIn: Bool { self != .approval }
    public var passive: Bool { self == .knowledgeReminder }
    public var silentActive: Bool { self == .reply || self == .report }
}

/// Optional metadata accompanying a local Bot notification so iOS fallback alerts match remote pushes.
public struct BotNotificationDetails: Equatable, Sendable {
    public var stage: String?
    public var request: NotificationRequestMetadata?
    public var durationMs: Int?

    public init(stage: String? = nil, request: NotificationRequestMetadata? = nil, durationMs: Int? = nil) {
        self.stage = stage
        self.request = request
        self.durationMs = durationMs
    }
}

/// An agent contact (`bots[]` of `/api/state`, merged with the contact summary).
public struct Bot: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var name: String { row.string("name") ?? id }
    public var externalPlatform: String? { row.string("external_platform") }
    public var isExternalBot: Bool { externalPlatform != nil }
    public var externalLinkedDeviceID: String? {
        row.string("external_linked_device_id").flatMap { $0.isEmpty ? nil : $0 }
    }
    public var externalWakeStatus: String? { row.string("external_wake_status") }
    public var externalWakeError: String? {
        row.string("external_wake_error").flatMap { $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : $0 }
    }
    public var externalWakeNotice: String? {
        guard isExternalBot, externalWakeStatus == "failed" else { return nil }
        if let error = externalWakeError { return "唤醒失败：\(error)" }
        return "唤醒已失效，请重新绑定"
    }
    public var externalSignalLastSeenAt: Double? { row.double("external_signal_last_seen_at") }
    public var externalCheckinEveryMinutes: Int? { row.int("external_checkin_every_minutes") }
    public var isExternalSignalLive: Bool {
        guard let seen = externalSignalLastSeenAt else { return false }
        return Date().timeIntervalSince1970 * 1000 - seen < 120_000
    }
    /// Unlike `name`, this is safe to put on the lock screen. Older Cores omit it.
    var notificationTitle: String {
        guard case .string(let value) = row["notification_title"] else { return "助手" }
        let title = value.trimmingCharacters(in: .whitespacesAndNewlines)
        return title.isEmpty ? "助手" : title
    }
    /// Safe lock-screen title for a job/routine completion report, falling back to `notificationTitle`.
    var notificationReportTitle: String {
        if case .string(let value) = row["notification_report_title"] {
            let title = value.trimmingCharacters(in: .whitespacesAndNewlines)
            if !title.isEmpty { return title }
        }
        return notificationTitle
    }
    /// Explicit null excludes internal receipts; missing preview means an older Core.
    public var notificationStage: String? {
        row.string("notification_stage").flatMap { $0.isEmpty ? nil : $0 }
    }
    /// Turn/job duration in milliseconds for Bot completion reports, when Core provides it.
    public var notificationDurationMs: Int? {
        row.int("notification_duration_ms")
    }
    func mobileReply(after prior: Bot?) -> (title: String, body: String, kind: BotNotificationKind, seq: Int?, stage: String?, durationMs: Int?)? {
        let seq = row.int("notification_seq")
        if let seq {
            if seq <= 0 || seq <= (prior?.row.int("notification_seq") ?? 0) { return nil }
        } else if unreadCount <= (prior?.unreadCount ?? 0) {
            return nil
        }
        let preview = row["notification_preview"] ?? .string("")
        guard case .string(let text) = preview else { return nil }
        let urgent = row["notification_urgent"] == .bool(true)
        let report = row["notification_report"] == .bool(true)
        let reminder = row.int("notification_is_knowledge_reminder").map { $0 == 1 } ?? lastMessageIsKnowledgeReminder
        let kind: BotNotificationKind = urgent ? .urgentReply : report ? .report : reminder ? .knowledgeReminder : .reply
        let title = report ? notificationReportTitle : notificationTitle
        let fallback = report ? "查看最新回复" : "发来新消息"
        return (title, text.isEmpty ? fallback : text, kind, seq, notificationStage, notificationDurationMs)
    }
    public var instructions: String { row.string("instructions") ?? "" }
    /// Highest message seq the owner has read in the main conversation.
    public var readSeq: Int { row.int("read_seq") ?? 0 }
    /// Non-user unread messages across the main conversation and non-deleted topics.
    public var unreadCount: Int { row.int("unread_count") ?? 0 }
    /// Number of non-deleted topic conversations belonging to this agent.
    public var topicCount: Int { row.int("topic_count") ?? 0 }
    public var startsNewTopic: Bool { row.string("chat_mode") == "topics" }
    /// Unread non-user messages inside this agent's non-deleted topics.
    public var topicUnreadCount: Int { row.int("topic_unread_count") ?? 0 }
    public var lastMessage: String? {
        guard let text = row.string("last_message") else { return nil }
        return FailureText.preview(text, kind: row.string("last_message_kind"))
    }
    /// True when `last_message` is a proactive knowledge reminder digest (1/0 or Bool; false on older Cores).
    public var lastMessageIsKnowledgeReminder: Bool {
        row.int("last_message_is_knowledge_reminder") == 1 || row.bool("last_message_is_knowledge_reminder") == true
    }
    public var lastMessageAt: Date? { dateFromMilliseconds(row.double("last_message_at")) }
    /// Optimistic-concurrency version of the name and instructions (`bots/update`, `bots/archive`).
    public var version: Int { row.int("version") ?? 1 }
    /// Version of the tool policy (`bots/policy`).
    public var policyVersion: Int { row.int("policy_version") ?? 0 }
    /// Granted action ids from `policy_json.tools`, unfiltered, in stored order.
    public var policyTools: [String] { jsonField("policy_json")?["tools"]?.arrayValue?.compactMap(\.stringValue) ?? [] }
    /// Expertise tags from `expertise_json`.
    public var expertise: [String] { jsonField("expertise_json")?.arrayValue?.compactMap(\.stringValue) ?? [] }
    /// Version echoed by `bots/appearance`; 0 while no appearance row exists.
    public var appearanceVersion: Int { row.int("appearance_version") ?? 0 }
    /// Raw `appearance_json` text, nil when the bot has no saved look.
    public var appearanceJSON: String? { row.string("appearance_json") }
    private func jsonField(_ key: String) -> JSONValue? { parseJSONText(row.string(key)) }
    /// First visible character, for avatar initials.
    public var initials: String { String(name.trimmingCharacters(in: .whitespaces).prefix(1)).uppercased() }
    /// When the Bot was created (`created_at`), nil on older Cores.
    public var createdAt: Date? { dateFromMilliseconds(row.double("created_at")) }
    /// Earliest-created Bot's id, breaking ties by id and falling back to the first Bot on older Cores.
    public static func firstCreatedID(in bots: [Bot]) -> String? {
        var bestID: String?
        var bestAt = Double.infinity
        for bot in bots {
            guard let at = bot.row.double("created_at"), at.isFinite else { continue }
            if let currentBest = bestID {
                if at < bestAt || (at == bestAt && bot.id < currentBest) {
                    bestAt = at
                    bestID = bot.id
                }
            } else {
                bestAt = at
                bestID = bot.id
            }
        }
        return bestID ?? bots.first?.id
    }
}

/// A pending approval (`approvals[]`). Decide with the committed ``argumentHash``.
public struct Approval: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var botID: String { row.string("bot_id") ?? "" }
    public var taskID: String { row.string("task_id") ?? "" }
    public var toolName: String { row.string("tool_name") ?? "" }
    public var argumentHash: String { row.string("argument_hash") ?? "" }
    /// Pretty-printed tool arguments (`display_arguments_json` when Core provides secret labels, else `arguments_json`).
    public var argumentsText: String {
        let raw = row.string("display_arguments_json").flatMap { $0.isEmpty ? nil : $0 } ?? row.string("arguments_json")
        guard let raw, let data = raw.data(using: .utf8),
              let value = try? JSONDecoder().decode(JSONValue.self, from: data) else { return raw ?? "" }
        let encoder = JSONEncoder(); encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        return (try? encoder.encode(value)).flatMap { String(data: $0, encoding: .utf8) } ?? raw
    }
    public var expiresAt: Date? { dateFromMilliseconds(row.double("expires_at")) }
    public var title: String { ToolLabels.approvalTitle(toolName) }
    public var reviewReason: String? { row.string("review_reason") }
    /// Core supplies the scope only when it supports remembered approvals.
    public var rememberLabel: String? { row.string("remember_label").flatMap { $0.isEmpty ? nil : $0 } }
    /// True when Core disables "始终允许" (e.g. plan proposals or cross-origin secret usage).
    public var rememberDisabled: Bool { row.bool("remember_disabled") ?? false }
    public var canRemember: Bool { !rememberDisabled && !isPlanProposal && rememberLabel != nil }
    /// True when this pending approval is a task plan proposal (`plan.propose`).
    public var isPlanProposal: Bool { toolName == "plan.propose" }
    /// Root conversation ID (resolves child jobs/delegations back to their root topic when present).
    public var rootConversationID: String? {
        row.string("root_conversation_id").flatMap { $0.isEmpty ? nil : $0 }
            ?? row.string("conversation_id").flatMap { $0.isEmpty ? nil : $0 }
    }
    /// Bot that owns the root topic (equals ``botID`` unless a topic/group delegated to another bot).
    public var rootBotID: String {
        row.string("root_bot_id").flatMap { $0.isEmpty ? nil : $0 } ?? botID
    }
    /// True when this pending approval originated inside a silent external group chat (Feishu / WeCom group).
    public var isExternalGroup: Bool { row.int("external_group") == 1 || row.bool("external_group") == true }
    /// Core explicitly allows one-shot approve/deny on notifications or Live Activity. Client never infers `true`.
    public var quick: Bool? { row.bool("quick") }
    /// Core marks whether `mobilePreview` is a single shell command.
    public var command: Bool? { row.bool("command") }
    /// Core-sanitized mobile preview for notifications, when provided.
    public var mobilePreview: String? {
        row.string("mobile_preview").flatMap { $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : $0 }
    }
}

public struct ApprovalRule: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var botID: String { row.string("bot_id") ?? "" }
    public var label: String { row.string("label") ?? "" }
    public var isActive: Bool { row["active"]?.boolValue ?? false }
}

/// A task row (`tasks[]`).
public struct AgentTask: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var botID: String { row.string("bot_id") ?? "" }
    public var status: String { row.string("status") ?? "" }
    public var objective: String { row.string("objective") ?? "" }
    public var origin: String { row.string("origin") ?? "" }
    public var activeTool: String? { row.string("active_tool") }
    /// Target device of this task's most recent `device.computer` call, or nil when absent/null.
    public var computerDeviceId: String? {
        row.string("computer_device_id").flatMap { $0.isEmpty ? nil : $0 }
    }
    /// Name of that device (`devices[]` is absent from chat-scoped state), or nil.
    public var computerDeviceName: String? {
        row.string("computer_device_name").flatMap { $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : $0 }
    }
    /// Normalized platform of that device (`"windows"`, `"macos"`, or `"linux"`), or nil.
    public var computerDevicePlatform: String? {
        WorkspaceState.normalizeComputerDevicePlatform(row.string("computer_device_platform"))
    }
    public var createdAt: Date? { dateFromMilliseconds(row.double("created_at")) }
    /// Nil while the task is unfinished.
    public var endedAt: Date? { dateFromMilliseconds(row.double("ended_at")) }
    public var isUnfinished: Bool { row["ended_at"].map { $0 == .null } ?? true }
    /// Root conversation ID (resolves child jobs/delegations back to their root topic when present).
    public var rootConversationID: String? {
        row.string("root_conversation_id").flatMap { $0.isEmpty ? nil : $0 }
            ?? row.string("conversation_id").flatMap { $0.isEmpty ? nil : $0 }
    }
    /// True when this task runs inside a silent external group chat (Feishu / WeCom group).
    public var isExternalGroup: Bool { row.int("external_group") == 1 || row.bool("external_group") == true }
    /// Short Chinese status phrase, e.g. 执行中 / 等你批准.
    public var phrase: String { ToolLabels.taskPhrase(self) }
}

/// Summary of CLI agent sessions returned by `/api/state` (`cliAgents`).
public struct CliAgentsSummary: Codable, Sendable, Hashable {
    public var waiting: Int
    public var running: Int
    /// Sessions that need the user (error, needs_you, decide). Nil from Cores without attention tracking.
    public var needsYou: Int?
    /// Workspace-wide automation pause toggle. Nil from older Cores.
    public var paused: Bool?
    public init(waiting: Int = 0, running: Int = 0, needsYou: Int? = nil, paused: Bool? = nil) {
        self.waiting = waiting
        self.running = running
        self.needsYou = needsYou
        self.paused = paused
    }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        waiting = c.lenient(.init("waiting"))?.intValue ?? 0
        running = c.lenient(.init("running"))?.intValue ?? 0
        needsYou = c.lenient(.init("needsYou"))?.intValue
        paused = c.lenient(.init("paused"))?.boolValue
    }
}

/// Core-sanitized Bot entry eligible for the unified iOS Live Activity (`activityItems[]` of `/api/state`).
public struct LiveActivityItem: Codable, Sendable, Hashable {
    public var key: String
    public var phase: String
    public var rank: Int
    public var title: String
    public var preview: String
    public var since: Int
    public var source: String
    public var botId: String?
    public var request: NotificationRequestMetadata?

    public init(
        key: String,
        phase: String,
        rank: Int,
        title: String,
        preview: String,
        since: Int,
        source: String = "bot",
        botId: String? = nil,
        request: NotificationRequestMetadata? = nil
    ) {
        self.key = key
        self.phase = phase
        self.rank = rank
        self.title = title
        self.preview = preview
        self.since = since
        self.source = source
        self.botId = botId
        self.request = request
    }

    enum CodingKeys: String, CodingKey {
        case key, phase, rank, title, preview, since, source, botId, request
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        key = try c.decode(String.self, forKey: .key)
        phase = try c.decode(String.self, forKey: .phase)
        rank = (try? c.decode(Int.self, forKey: .rank)) ?? 30
        title = (try? c.decode(String.self, forKey: .title)) ?? "助手"
        preview = (try? c.decode(String.self, forKey: .preview)) ?? ""
        since = (try? c.decode(Int.self, forKey: .since)) ?? 0
        source = (try? c.decode(String.self, forKey: .source)) ?? "bot"
        botId = try? c.decodeIfPresent(String.self, forKey: .botId)
        request = try? c.decodeIfPresent(NotificationRequestMetadata.self, forKey: .request)
    }
}

public enum OnboardingStep: CaseIterable, Hashable, Sendable {
    case model, firstMessage, computer, feishu
}

/// `GET /api/state`. Unknown fields are ignored; collections are typed wrappers over open rows (`row` keeps every column).
public struct WorkspaceState: Codable, Sendable {
    public var sync: SyncIdentity
    public var historySeq: Int?
    public var bots: [Bot]
    public var approvals: [Approval]
    public var approvalRules: [ApprovalRule] = []
    public var tasks: [AgentTask]
    public var conversations: [Row]
    public var routines: [Routine]
    public var occurrences: [RoutineOccurrence]
    /// Background jobs, open first then recent (`jobs`). Empty on Cores that predate them.
    public var jobs: [Job] = []
    public var jobHistoryBotIDs: [String] = []
    /// Task plans of the open assistant's recent tasks (`plans`). Empty on older Cores.
    public var plans: [NexBotPlan] = []
    public var devices: [Device]
    public var delegations: [Delegation]
    public var onlineDevices: [String]
    public var connectors: [ConnectorView]
    public var connectorCatalog: [ConnectorCatalogEntry] = []
    /// GitHub 监视配置（docs/design/github-connector.md 第 7 节）。Absent on older Cores.
    public var connectorMonitors: [ConnectorMonitor] = []
    public var gmailAvailable: Bool { connectorCatalog.first { $0.id == "gmail" }?.available == true }
    public var githubAvailable: Bool { connectorCatalog.first { $0.id == "github" }?.available == true }
    /// Owner-only summary. Older Cores and non-owner sessions omit it.
    public var todoSummary: TodoSummary?
    /// Agent mode waiting/running summary (`cliAgents`); nil on older Cores.
    public var cliAgents: CliAgentsSummary?
    /// Core-sanitized Bot items eligible for the unified iOS Live Activity; nil on older Cores.
    public var activityItems: [LiveActivityItem]?
    /// Present only when this Core can send iOS alerts.
    public var apnsTopic: String?
    /// Whether this login session currently has an active APNs device row on Core. Nil on older Cores.
    public var apnsRegistered: Bool?
    /// Whether Core recently recorded an APNs delivery error or backoff for this login session. Nil when healthy or on older Cores.
    public var apnsDeliveryIssue: Bool?
    /// True for the Core's primary/admin workspace; false for isolated non-admin account workspaces.
    public var workspaceAdmin: Bool = false
    public var userAvatar: UserAvatarPreference?
    public var userProfile: UserProfile?
    /// Feishu connection state (job, user auth, apps). Nil on older Cores.
    public var wecom: WecomState?
    public var feishu: FeishuState?
    public var memories: [Memory]
    public var journal: [JournalEntry]
    public var usage: [Usage]
    /// Nil until a model is configured.
    public var config: ModelConfig?
    /// Per-bot model readiness from `/api/state` (`modelStatus`). Nil on older Cores.
    public var modelStatus: [String: ModelStatus]?
    /// Default model readiness when there is no bot (`modelStatusDefault`). Nil on older Cores.
    public var modelStatusDefault: ModelStatus?
    public var node: NodeState?
    public var directory: [Row]
    public var hostDeviceID: String?
    /// The origin Core sees for this request (`address`).
    public var address: String
    public var dataDir: String
    /// e.g. "Pi 1.0.4".
    public var runtime: String
    public var lanEnabled: Bool
    /// Models the pickers offer for the current connection (`nil` models = all). Absent on older Cores.
    public var modelVisibility: ModelVisibility
    /// `connections`: the model providers (see ``connections``). Empty on older Cores.
    public var connectionRows: [Row] = []
    /// `imageModelSelection`: the models offered for image generation (always a list; OpenAI-compatible connections only).
    public var imageModelSelection: ModelVisibility = ModelVisibility(models: [])

    public init(sync: SyncIdentity, bots: [Bot] = [], approvals: [Approval] = [], tasks: [AgentTask] = [], conversations: [Row] = [], routines: [Routine] = [], occurrences: [RoutineOccurrence] = [], devices: [Device] = [], delegations: [Delegation] = [], onlineDevices: [String] = [], connectors: [ConnectorView] = [], memories: [Memory] = [], journal: [JournalEntry] = [], usage: [Usage] = [], config: ModelConfig? = nil, node: NodeState? = nil, directory: [Row] = [], hostDeviceID: String? = nil, address: String = "", dataDir: String = "", runtime: String = "", lanEnabled: Bool = false, modelVisibility: ModelVisibility = ModelVisibility(), feishu: FeishuState? = nil, wecom: WecomState? = nil, jobs: [Job] = [], plans: [NexBotPlan] = [], modelStatus: [String: ModelStatus]? = nil, modelStatusDefault: ModelStatus? = nil) {
        self.sync = sync; self.bots = bots; self.approvals = approvals; self.tasks = tasks; self.conversations = conversations
        self.routines = routines; self.occurrences = occurrences; self.devices = devices; self.delegations = delegations; self.onlineDevices = onlineDevices
        self.connectors = connectors; self.memories = memories; self.journal = journal; self.usage = usage; self.config = config; self.node = node
        self.directory = directory; self.hostDeviceID = hostDeviceID
        self.address = address; self.dataDir = dataDir; self.runtime = runtime; self.lanEnabled = lanEnabled; self.modelVisibility = modelVisibility; self.feishu = feishu
        self.wecom = wecom
        self.jobs = jobs
        self.plans = plans
        self.modelStatus = modelStatus
        self.modelStatusDefault = modelStatusDefault
    }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        func rows(_ key: String) -> [Row] { c.lenient(.init(key))?.arrayValue?.compactMap(\.objectValue) ?? [] }
        func object(_ key: String) -> Row? { c.lenient(.init(key))?.objectValue }
        sync = try c.decode(SyncIdentity.self, forKey: .init("sync"))
        historySeq = c.lenient(.init("historySeq"))?.intValue
        bots = rows("bots").map(Bot.init); approvals = rows("approvals").map(Approval.init); tasks = rows("tasks").map(AgentTask.init)
        approvalRules = rows("approvalRules").map(ApprovalRule.init)
        conversations = rows("conversations"); routines = rows("routines").map(Routine.init); occurrences = rows("occurrences").map(RoutineOccurrence.init)
        delegations = rows("delegations").map(Delegation.init)
        jobs = rows("jobs").map(Job.init)
        jobHistoryBotIDs = c.lenient(.init("jobHistoryBotIds"))?.arrayValue?.compactMap(\.stringValue) ?? []
        plans = rows("plans").map(NexBotPlan.init)
        onlineDevices = c.lenient(.init("onlineDevices"))?.arrayValue?.compactMap(\.stringValue) ?? []
        let online = Set(onlineDevices)
        devices = rows("devices").map { Device(row: $0, online: online.contains($0.string("id") ?? "")) }
        connectors = rows("connectors").map(ConnectorView.init); memories = rows("memories").map(Memory.init)
        connectorCatalog = rows("connectorCatalog").map(ConnectorCatalogEntry.init)
        connectorMonitors = (try? c.decodeIfPresent([ConnectorMonitor].self, forKey: .init("connectorMonitors"))) ?? []
        todoSummary = try? c.decodeIfPresent(TodoSummary.self, forKey: .init("todoSummary"))
        cliAgents = try? c.decodeIfPresent(CliAgentsSummary.self, forKey: .init("cliAgents"))
        activityItems = try? c.decodeIfPresent([LiveActivityItem].self, forKey: .init("activityItems"))
        apnsTopic = c.lenient(.init("apnsTopic"))?.stringValue
        apnsRegistered = c.lenient(.init("apnsRegistered"))?.boolValue
        apnsDeliveryIssue = c.lenient(.init("apnsDeliveryIssue"))?.boolValue
        workspaceAdmin = c.lenient(.init("workspaceAdmin"))?.boolValue ?? false
        userAvatar = try? c.decodeIfPresent(UserAvatarPreference.self, forKey: .init("userAvatar"))
        userProfile = try? c.decodeIfPresent(UserProfile.self, forKey: .init("userProfile"))
        wecom = try c.decodeIfPresent(WecomState.self, forKey: .init("wecom"))
        feishu = object("feishu").map(FeishuState.init)
        journal = rows("journal").map(JournalEntry.init); usage = rows("usage").map(Usage.init)
        config = object("config").map(ModelConfig.init); node = object("node").map(NodeState.init)
        modelStatus = try? c.decodeIfPresent([String: ModelStatus].self, forKey: .init("modelStatus"))
        modelStatusDefault = try? c.decodeIfPresent(ModelStatus.self, forKey: .init("modelStatusDefault"))

        directory = rows("directory")
        hostDeviceID = c.lenient(.init("hostDeviceId"))?.stringValue
        address = c.lenient(.init("address"))?.stringValue ?? ""; dataDir = c.lenient(.init("dataDir"))?.stringValue ?? ""
        runtime = c.lenient(.init("runtime"))?.stringValue ?? ""; lanEnabled = c.lenient(.init("lanEnabled"))?.boolValue ?? false
        modelVisibility = (try? c.decodeIfPresent(ModelVisibility.self, forKey: .init("modelVisibility"))) ?? ModelVisibility()
        connectionRows = rows("connections")
        imageModelSelection = (try? c.decodeIfPresent(ModelVisibility.self, forKey: .init("imageModelSelection"))) ?? ModelVisibility(models: [])
        if imageModelSelection.models == nil { imageModelSelection.models = [] }
    }
    /// Newest unfinished main-chat task of a bot (tasks arrive unfinished-first, newest first). Background jobs, routines and
    /// delegated children have their own state and are never the chat's work.
    public func unfinishedTask(botID: String) -> AgentTask? { tasks.first { $0.botID == botID && $0.origin == "owner" && $0.isUnfinished } }
    /// Unfinished owner task excluding silent external group chats (for contact previews and main-chat status).
    public func mainUnfinishedTask(botID: String) -> AgentTask? { tasks.first { $0.botID == botID && $0.origin == "owner" && $0.isUnfinished && !$0.isExternalGroup } }
    /// All unfinished main-chat tasks of a bot, newest first.
    public func unfinishedTasks(botID: String) -> [AgentTask] { tasks.filter { $0.botID == botID && $0.origin == "owner" && $0.isUnfinished } }
    /// Task statuses eligible for the live computer-preview entry bar.
    public static let activeComputerTaskStatuses: Set<String> = ["queued", "running", "awaiting_approval"]
    /// Most recently started active task of `botID` (or rooted in `conversationID`) that has a non-empty `computerDeviceId`.
    /// Main-chat calls (`conversationID == nil`) exclude silent external-group tasks so group objectives never leak into private chat.
    public func activeComputerTask(botID: String, conversationID: String? = nil) -> AgentTask? {
        var best: AgentTask?
        for task in tasks {
            if let conversationID {
                guard task.rootConversationID == conversationID else { continue }
            } else {
                guard task.botID == botID, !task.isExternalGroup else { continue }
            }
            guard task.isUnfinished,
                  Self.activeComputerTaskStatuses.contains(task.status),
                  task.computerDeviceId != nil else { continue }
            if let current = best {
                if let candidateDate = task.createdAt {
                    if let currentDate = current.createdAt {
                        if candidateDate > currentDate { best = task }
                    } else {
                        best = task
                    }
                }
            } else {
                best = task
            }
        }
        return best
    }
    /// Normalizes a target computer platform (`"windows"`, `"macos"`, or `"linux"`), returning nil otherwise.
    public static func normalizeComputerDevicePlatform(_ raw: String?) -> String? {
        guard let raw else { return nil }
        let normalized = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        switch normalized {
        case "windows", "macos", "linux": return normalized
        default: return nil
        }
    }
    /// Looks up a device's display name by id from `devices[]`.
    public func deviceName(for deviceID: String) -> String? {
        guard let raw = devices.first(where: { $0.id == deviceID })?.name else { return nil }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }
    /// Looks up a device's normalized platform by id from `devices[]`.
    public func devicePlatform(for deviceID: String) -> String? {
        Self.normalizeComputerDevicePlatform(devices.first(where: { $0.id == deviceID })?.platform)
    }
    public func jobs(botID: String) -> [Job] { jobs.filter { $0.botID == botID } }
    /// Task plans belonging to `botID`.
    public func plans(botID: String) -> [NexBotPlan] { plans.filter { $0.botID == botID } }
    /// Matching plan for a pending `plan.propose` approval, falling back to parsing its arguments.
    public func plan(for approval: Approval) -> NexBotPlan? {
        guard approval.isPlanProposal else { return nil }
        return plans.first(where: { $0.approvalID == approval.id }) ?? NexBotPlan.fromApproval(approval)
    }
    /// Jobs that still need the assistant or the user.
    public func openJobs(botID: String) -> [Job] { jobs.filter { $0.botID == botID && $0.isOpen } }
    /// Open jobs eligible to light up the inspector toggle indicator (excludes silent external-group jobs).
    public func badgeOpenJobs(botID: String) -> [Job] { openJobs(botID: botID).filter { !$0.isExternalGroup } }
    public func job(_ id: String) -> Job? { jobs.first { $0.id == id } }
    /// What a contact row says while the assistant works: its main-chat task, else a non-group running background job.
    public func workingPhrase(botID: String) -> String? {
        if let task = mainUnfinishedTask(botID: botID) { return task.phrase }
        return jobs.first { $0.botID == botID && !$0.isExternalGroup && $0.isBusy }.map { "后台任务：\($0.title)" }
    }
    public func routines(botID: String) -> [Routine] { routines.filter { $0.botID == botID } }
    /// Up to `limit` newest occurrences of a bot's routines (web 工作 tab: 10).
    public func occurrences(botID: String, limit: Int = 10) -> [RoutineOccurrence] { Array(occurrences.filter { $0.botID == botID }.prefix(limit)) }
    /// Memories shown in a bot's 资料 tab: workspace-shared plus that bot's own.
    public func memories(botID: String) -> [Memory] { memories.filter { $0.isShared || $0.botID == botID } }
    /// The bot's work records (web shows the first 8).
    public func journal(botID: String, limit: Int = 8) -> [JournalEntry] { Array(journal.filter { $0.botID == botID }.prefix(limit)) }
    public func usage(botID: String) -> Usage { usage.first { $0.botID == botID } ?? Usage(row: ["bot_id": .string(botID)]) }
    /// Bound (not revoked) devices.
    public var boundDevices: [Device] { devices.filter(\.isBound) }
    public var onlineDeviceCount: Int { onlineDevices.count }
    public var enabledConnectorCount: Int { connectors.filter(\.enabled).count }
    /// Enabled connectors, every one of which serves every bot (web 工作 tab 连接器 list).
    public func connectors(grantedTo botID: String) -> [ConnectorView] {
        connectors.filter(\.enabled)
    }
    public func isHost(_ device: Device) -> Bool { device.id == hostDeviceID }

    /// Only model readiness is scoped to the open assistant. The other steps span the workspace.
    public func pendingOnboardingSteps(forBotID botID: String) -> [OnboardingStep] {
        OnboardingStep.allCases.filter { step in
            switch step {
            case .model: !isModelReady(forBotID: botID)
            case .firstMessage:
                !bots.contains { ($0.lastMessageAt?.timeIntervalSince1970 ?? 0) > 0 || $0.lastMessage?.isEmpty == false }
            case .computer: !devices.contains { $0.row.string("kind") == "computer" }
            case .feishu: feishu?.apps.isEmpty ?? true
            }
        }
    }
}

/// One step of `tool_steps` on an assistant message.
public struct ToolStep: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var toolName: String { row.string("tool_name") ?? "" }
    public var status: String { row.string("status") ?? "" }
    public var summary: String { row.string("summary") ?? "" }
    public var preview: String { row.string("preview") ?? "" }
    public var createdAt: Date? { dateFromMilliseconds(row.double("created_at")) }
    /// `device.computer` / `device.phone`: Core sets `screen: true` when the step returned a screen image.
    public var screen: Bool { row.bool("screen") ?? false }
    /// Collapsed row label, e.g. 检索记忆.
    public var label: String { ToolLabels.label(for: toolName) }
}

/// A conversation message (`agents/messages`).
public struct AgentMessage: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var botID: String { row.string("bot_id") ?? "" }
    public var conversationID: String? { row.string("conversation_id") }
    public var seq: Int { row.int("seq") ?? 0 }
    /// `user`, `assistant`, `peer` or `system`.
    public var role: String { row.string("role") ?? "" }
    /// `message`, `request`, `result`, `activity` or `error`.
    public var kind: String { row.string("kind") ?? "" }
    public var content: String {
        let text = row.string("content") ?? ""
        guard !isFromUser, jobState != "blocked",
              kind == "error" || jobState == "failed" || (role == "system" && kind.isEmpty) else { return text }
        return FailureText.report(text)
    }
    public var taskID: String? { row.string("task_id") }
    public var streamProgress: String { row.string("stream_progress") ?? "" }
    public func removingExpiredCallDetails(from previous: SyncIdentity, to next: SyncIdentity) -> AgentMessage {
        guard let batch = next.callRetention, next.isCallRetention(after: previous),
              next.privacyEpoch - previous.privacyEpoch > 1 || batch.tasks.contains(taskID ?? "") else { return self }
        var clean = row
        for field in ["tool_steps", "asks", "references", "todo", "todos", "stream_progress"] where clean[field] != nil {
            clean.removeValue(forKey: field)
        }
        return AgentMessage(row: clean)
    }
    public var senderBotID: String? { row.string("sender_bot_id") }
    public var createdAt: Date? { dateFromMilliseconds(row.double("created_at")) }
    public var a2aDirection: String? { row.string("a2a_direction") }
    public var a2aPeerID: String? { row.string("a2a_peer_id") }
    public var toolSteps: [ToolStep] { row["tool_steps"]?.arrayValue?.compactMap(\.objectValue).map(ToolStep.init) ?? [] }
    public var isFromUser: Bool { role == "user" }
    public var sourceKey: String { row.string("source_key") ?? "" }
    /// The background job this message belongs to: its hand-off, a report or the user's direct reply.
    public var jobID: String? { row.string("job_id") }
    public var jobTitle: String { row.string("job_title") ?? "" }
    /// `ready`, `question`, `blocked`, `failed` or `dropped` on a job report.
    public var jobState: String? { row.string("job_state") }
    /// 已交给后台：the main chat handed work to a job.
    public var isJobStart: Bool { jobID != nil && sourceKey.hasPrefix("job-start:") }
    public var isJobReport: Bool { jobID != nil && jobState != nil }
    /// The request this message split into parts that run at the same time.
    public var split: JobSplit? { sourceKey.hasPrefix("job-split:") ? JobSplit(row: row["split"]?.objectValue) : nil }
    /// 已留下：the user kept a helper as a lasting assistant.
    public var keptBotID: String? { row.string("kept_bot_id") }
    public var isSplitRow: Bool { sourceKey.hasPrefix("job-split:") && row["split"] != nil }
    /// The NexAgent dispatch linked to this system notice (`cli-dispatch*`).
    public var cliDispatchID: String? { row.string("cli_dispatch_id") }
    public var cliSessionKey: String? { row.string("cli_session_key") }
    public var cliDispatchTitle: String { row.string("cli_dispatch_title") ?? "" }
    public var cliDispatchEvent: String? { row.string("cli_dispatch_event") }
    public var cliDispatchStatus: String? { row.string("cli_dispatch_status") }
    public var cliDispatchReason: String? { row.string("cli_dispatch_reason") }
    public var isCliDispatch: Bool { cliSessionKey != nil && sourceKey.hasPrefix("cli-dispatch") }
    public var todo: MessageTodo? { MessageTodo(row: row["todo"]?.objectValue) }
    public var todos: [MessageTodo] {
        if let entries = row["todos"]?.arrayValue {
            return entries.compactMap { MessageTodo(row: $0.objectValue) }
        }
        return todo.map { [$0] } ?? []
    }
    /// Structured secret fill/reveal card projected by Core on `secret:*` messages.
    public var secretCard: SecretCardView? { row["secret"].flatMap(SecretCardView.decode(from:)) }
    /// Material the assistant's lookups returned for this reply (`references`).
    public var references: TaskReferences? { TaskReferences(row: row["references"]?.objectValue) }
    /// Recommendation / connection cards under this reply (`asks`).
    public var asks: [TaskAsk] { row["asks"]?.arrayValue?.compactMap(\.objectValue).compactMap(TaskAsk.init(row:)) ?? [] }
    /// The report text without its first line, which repeats the title.
    public var jobReportBody: String {
        guard content.hasPrefix("后台任务「"), let end = content.firstIndex(of: "\n") else { return content.hasPrefix("后台任务「") ? "" : content }
        return String(content[content.index(after: end)...])
    }
}

public struct StreamingText: Codable, Sendable, Hashable {
    public var taskId: String
    public var text: String
    public init(taskId: String, text: String) { self.taskId = taskId; self.text = text }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        taskId = c.lenient(.init("taskId"))?.stringValue ?? ""
        text = c.lenient(.init("text"))?.stringValue ?? ""
    }
}

/// `GET /api/agents/messages`
public struct Feed: Codable, Sendable {
    public var messages: [AgentMessage]
    public var streaming: [StreamingText]
    public var sync: SyncIdentity
    public var hasMore: Bool
    public var hasOlder: Bool?
    public init(messages: [AgentMessage] = [], streaming: [StreamingText] = [], sync: SyncIdentity, hasMore: Bool = false, hasOlder: Bool? = nil) {
        self.messages = messages; self.streaming = streaming; self.sync = sync; self.hasMore = hasMore; self.hasOlder = hasOlder
    }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        sync = try c.decode(SyncIdentity.self, forKey: .init("sync"))
        messages = c.lenient(.init("messages"))?.arrayValue?.compactMap(\.objectValue).map(AgentMessage.init) ?? []
        streaming = (try? c.decodeIfPresent([StreamingText].self, forKey: .init("streaming"))) ?? []
        hasMore = c.lenient(.init("hasMore"))?.boolValue ?? false
        hasOlder = c.lenient(.init("hasOlder"))?.boolValue
    }
}

/// A signed-in client session of this account.
public struct ClientSession: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var sessionID: String { row.string("session_id") ?? "" }
    public var id: String { sessionID }
    /// Device name the session logged in with (`client_name`).
    public var name: String { row.string("client_name") ?? row.string("name") ?? "" }
    public var lastSeenAt: Date? { dateFromMilliseconds(row.double("last_seen_at")) }
    public var createdAt: Date? { dateFromMilliseconds(row.double("created_at")) }
    public var expiresAt: Date? { dateFromMilliseconds(row.double("expires_at")) }
}

/// Live host load metrics reported periodically by connected Linux/Windows/macOS devices.
public struct DeviceTelemetry: Codable, Sendable, Equatable {
    public var sampledAt: Double
    public var cpuPercent: Int
    public var cpuHistory: [Int]
    public var cpuCores: Int
    public var cpuModel: String?
    public var loadAvg: [Double]?
    public var memUsedBytes: Double
    public var memTotalBytes: Double
    public var diskUsedBytes: Double?
    public var diskTotalBytes: Double?
    public var diskMount: String?
    public var uptimeSec: Int

    public init(
        sampledAt: Double,
        cpuPercent: Int,
        cpuHistory: [Int] = [],
        cpuCores: Int,
        cpuModel: String? = nil,
        loadAvg: [Double]? = nil,
        memUsedBytes: Double,
        memTotalBytes: Double,
        diskUsedBytes: Double? = nil,
        diskTotalBytes: Double? = nil,
        diskMount: String? = nil,
        uptimeSec: Int
    ) {
        self.sampledAt = sampledAt
        self.cpuPercent = cpuPercent
        self.cpuHistory = cpuHistory
        self.cpuCores = cpuCores
        self.cpuModel = cpuModel
        self.loadAvg = loadAvg
        self.memUsedBytes = memUsedBytes
        self.memTotalBytes = memTotalBytes
        self.diskUsedBytes = diskUsedBytes
        self.diskTotalBytes = diskTotalBytes
        self.diskMount = diskMount
        self.uptimeSec = uptimeSec
    }

    enum CodingKeys: String, CodingKey {
        case sampledAt, cpuPercent, cpuHistory, cpuCores, cpuModel, loadAvg
        case memUsedBytes, memTotalBytes, diskUsedBytes, diskTotalBytes, diskMount, uptimeSec
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        sampledAt = (try? c.decode(Double.self, forKey: .sampledAt)) ?? 0
        if let v = try? c.decode(Int.self, forKey: .cpuPercent) {
            cpuPercent = min(100, max(0, v))
        } else {
            let v = try c.decode(Double.self, forKey: .cpuPercent)
            cpuPercent = min(100, max(0, Int(v.rounded())))
        }
        if let hist = try? c.decodeIfPresent([Int].self, forKey: .cpuHistory) {
            cpuHistory = hist.map { min(100, max(0, $0)) }
        } else if let histD = try? c.decodeIfPresent([Double].self, forKey: .cpuHistory) {
            cpuHistory = histD.map { min(100, max(0, Int($0.rounded()))) }
        } else {
            cpuHistory = []
        }
        if let cores = try? c.decode(Int.self, forKey: .cpuCores) {
            cpuCores = max(1, cores)
        } else {
            let cores = (try? c.decode(Double.self, forKey: .cpuCores)) ?? 1
            cpuCores = max(1, Int(cores.rounded()))
        }
        cpuModel = try? c.decodeIfPresent(String.self, forKey: .cpuModel)
        if let avg = try? c.decodeIfPresent([Double].self, forKey: .loadAvg), avg.count == 3 {
            loadAvg = avg
        } else {
            loadAvg = nil
        }
        memUsedBytes = try c.decode(Double.self, forKey: .memUsedBytes)
        memTotalBytes = try c.decode(Double.self, forKey: .memTotalBytes)
        diskUsedBytes = try? c.decodeIfPresent(Double.self, forKey: .diskUsedBytes)
        diskTotalBytes = try? c.decodeIfPresent(Double.self, forKey: .diskTotalBytes)
        diskMount = try? c.decodeIfPresent(String.self, forKey: .diskMount)
        if let up = try? c.decode(Int.self, forKey: .uptimeSec) {
            uptimeSec = max(0, up)
        } else {
            let up = (try? c.decode(Double.self, forKey: .uptimeSec)) ?? 0
            uptimeSec = max(0, Int(up.rounded()))
        }
    }

    public var memPercent: Int {
        guard memTotalBytes > 0 else { return 0 }
        return min(100, max(0, Int((memUsedBytes / memTotalBytes * 100).rounded())))
    }

    public var diskPercent: Int? {
        guard let used = diskUsedBytes, let total = diskTotalBytes, total > 0 else { return nil }
        return min(100, max(0, Int((used / total * 100).rounded())))
    }

    public var diskFreeBytes: Double? {
        guard let used = diskUsedBytes, let total = diskTotalBytes, total > 0 else { return nil }
        return max(0, total - used)
    }
}

public struct DeviceNexBotUpgradeState: Codable, Sendable, Equatable {
    public var phase: String
    public var canRepairDefaultProfile: Bool?
    public var requestId: String?
    public var targetVersion: String?
    public var previousVersion: String?
    public var progress: Double?
    public var startedAt: Double?
    public var updatedAt: Double?
    public var error: String?
    public var output: String?

    public init(
        phase: String,
        requestId: String? = nil,
        targetVersion: String? = nil,
        previousVersion: String? = nil,
        progress: Double? = nil,
        startedAt: Double? = nil,
        updatedAt: Double? = nil,
        error: String? = nil,
        output: String? = nil
    ) {
        self.phase = phase
        self.requestId = requestId
        self.targetVersion = targetVersion
        self.previousVersion = previousVersion
        self.progress = progress
        self.startedAt = startedAt
        self.updatedAt = updatedAt
        self.error = error
        self.output = output
    }

    public var isActive: Bool {
        phase == "checking" || phase == "downloading" || phase == "installing" || phase == "restarting"
    }
}

public struct DeviceNexBotInfo: Codable, Sendable, Equatable {
    public var version: String?
    public var installKind: String?
    public var updatePlatform: String?
    public var latestVersion: String?
    public var updateAvailable: Bool?
    public var releaseNotes: String?
    public var publishedAt: String?
    public var canRemoteUpgrade: Bool?
    public var cannotUpgradeReason: String?
    public var serviceUnit: String?
    public var serviceScope: String?
    public var runtimeMode: String?
    public var guiAttached: Bool?
    public var upgrade: DeviceNexBotUpgradeState?

    public init(
        version: String? = nil,
        installKind: String? = nil,
        updatePlatform: String? = nil,
        latestVersion: String? = nil,
        updateAvailable: Bool? = nil,
        releaseNotes: String? = nil,
        publishedAt: String? = nil,
        canRemoteUpgrade: Bool? = nil,
        cannotUpgradeReason: String? = nil,
        serviceUnit: String? = nil,
        serviceScope: String? = nil,
        runtimeMode: String? = nil,
        guiAttached: Bool? = nil,
        upgrade: DeviceNexBotUpgradeState? = nil
    ) {
        self.version = version
        self.installKind = installKind
        self.updatePlatform = updatePlatform
        self.latestVersion = latestVersion
        self.updateAvailable = updateAvailable
        self.releaseNotes = releaseNotes
        self.publishedAt = publishedAt
        self.canRemoteUpgrade = canRemoteUpgrade
        self.cannotUpgradeReason = cannotUpgradeReason
        self.serviceUnit = serviceUnit
        self.serviceScope = serviceScope
        self.runtimeMode = runtimeMode
        self.guiAttached = guiAttached
        self.upgrade = upgrade
    }

    public var isUpgrading: Bool { upgrade?.isActive == true }
}

/// Unified computer or companion client entry returned by `GET /api/clients`.
public struct ManagedDevice: Codable, Sendable, Equatable, Identifiable {
    public var id: String
    public var kind: String
    public var deviceId: String?
    public var sessionId: String?
    public var name: String
    public var platform: String
    public var osLabel: String?
    public var hostname: String?
    public var online: Bool
    public var isCurrent: Bool
    public var isHost: Bool
    public var lastSeenAt: Double?
    public var activeSessions: Int
    public var engines: [String]
    public var telemetry: DeviceTelemetry?
    public var nexbot: DeviceNexBotInfo?
    public var wakeable: Bool
    public var wakeState: String?
    public var wakeError: String?
    public var externalBotId: String?
    public var externalBotPlatform: String?
    public var externalBotName: String?

    public init(
        id: String,
        kind: String,
        deviceId: String? = nil,
        sessionId: String? = nil,
        name: String,
        platform: String,
        osLabel: String? = nil,
        hostname: String? = nil,
        online: Bool,
        isCurrent: Bool,
        isHost: Bool = false,
        lastSeenAt: Double? = nil,
        activeSessions: Int = 0,
        engines: [String] = [],
        telemetry: DeviceTelemetry? = nil,
        nexbot: DeviceNexBotInfo? = nil,
        wakeable: Bool = false,
        wakeState: String? = nil,
        wakeError: String? = nil,
        externalBotId: String? = nil,
        externalBotPlatform: String? = nil,
        externalBotName: String? = nil
    ) {
        self.id = id
        self.kind = kind
        self.deviceId = deviceId
        self.sessionId = sessionId
        self.name = name
        self.platform = platform
        self.osLabel = osLabel
        self.hostname = hostname
        self.online = online
        self.isCurrent = isCurrent
        self.isHost = isHost
        self.lastSeenAt = lastSeenAt
        self.activeSessions = activeSessions
        self.engines = engines
        self.telemetry = telemetry
        self.nexbot = nexbot
        self.wakeable = wakeable
        self.wakeState = wakeState
        self.wakeError = wakeError
        self.externalBotId = externalBotId
        self.externalBotPlatform = externalBotPlatform
        self.externalBotName = externalBotName
    }

    enum CodingKeys: String, CodingKey {
        case id, kind, deviceId, sessionId, name, platform, osLabel, hostname
        case online, isCurrent, isHost, lastSeenAt, activeSessions, engines, telemetry, nexbot
        case wakeable, wakeState, wakeError, externalBotId, externalBotPlatform, externalBotName
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        kind = (try? c.decode(String.self, forKey: .kind)) ?? "client"
        deviceId = try? c.decodeIfPresent(String.self, forKey: .deviceId)
        sessionId = try? c.decodeIfPresent(String.self, forKey: .sessionId)
        name = (try? c.decode(String.self, forKey: .name)) ?? "未命名设备"
        platform = (try? c.decode(String.self, forKey: .platform)) ?? "unknown"
        osLabel = try? c.decodeIfPresent(String.self, forKey: .osLabel)
        hostname = try? c.decodeIfPresent(String.self, forKey: .hostname)
        online = (try? c.decode(Bool.self, forKey: .online)) ?? false
        isCurrent = (try? c.decode(Bool.self, forKey: .isCurrent)) ?? false
        isHost = (try? c.decodeIfPresent(Bool.self, forKey: .isHost)) ?? false
        lastSeenAt = try? c.decodeIfPresent(Double.self, forKey: .lastSeenAt)
        activeSessions = (try? c.decodeIfPresent(Int.self, forKey: .activeSessions)) ?? 0
        engines = (try? c.decodeIfPresent([String].self, forKey: .engines)) ?? []
        telemetry = try? c.decodeIfPresent(DeviceTelemetry.self, forKey: .telemetry)
        nexbot = try? c.decodeIfPresent(DeviceNexBotInfo.self, forKey: .nexbot)
        wakeable = (try? c.decodeIfPresent(Bool.self, forKey: .wakeable)) ?? false
        wakeState = try? c.decodeIfPresent(String.self, forKey: .wakeState)
        wakeError = try? c.decodeIfPresent(String.self, forKey: .wakeError)
        externalBotId = try? c.decodeIfPresent(String.self, forKey: .externalBotId)
        externalBotPlatform = try? c.decodeIfPresent(String.self, forKey: .externalBotPlatform)
        externalBotName = try? c.decodeIfPresent(String.self, forKey: .externalBotName)
    }

    public var isComputer: Bool { kind == "computer" }
    public var lastSeenDate: Date? { dateFromMilliseconds(lastSeenAt) }

    public static func inferPlatform(from name: String) -> String {
        let lower = name.lowercased()
        if lower.range(of: #"\b(android|iphone|ipad|ios|mobile|phone|pixel|huawei|xiaomi|redmi|honor|oppo|vivo|oneplus|samsung)\b|手机"#, options: .regularExpression) != nil {
            return "mobile"
        }
        if lower.range(of: #"\b(browser|chrome|safari|firefox|edge|web)\b|浏览器"#, options: .regularExpression) != nil {
            return "web"
        }
        if lower.range(of: #"\b(mac|macos|darwin|macbook|imac)\b"#, options: .regularExpression) != nil {
            return "macos"
        }
        // "Win11 Dev", "Windows 11": a version number may follow without a word boundary (same rule as shared/device-telemetry.ts)
        if lower.range(of: #"\bwin(?:dows)?(?:\s?\d{1,2})?\b"#, options: .regularExpression) != nil {
            return "windows"
        }
        if lower.range(of: #"\b(linux|ubuntu|debian|centos|fedora|arch|alpine)\b"#, options: .regularExpression) != nil {
            return "linux"
        }
        return "unknown"
    }

    /// Fallback when talking to an older Core that returns only `sessions` from `/api/clients`.
    public static func synthesize(from sessions: [ClientSession], currentSessionID: String, now: Date = Date()) -> [ManagedDevice] {
        let active = sessions.filter { $0.row.double("revoked_at") == nil && ($0.expiresAt.map { $0 > now } ?? true) }
        let entries: [(device: ManagedDevice, createdAt: Double)] = active.map { session in
            let displayName = session.name.isEmpty ? "未命名设备" : session.name
            let platform = inferPlatform(from: displayName)
            let isComputer = platform == "macos" || platform == "windows" || platform == "linux"
            let online = session.lastSeenAt.map { now.timeIntervalSince($0) < 90 } ?? false
            let osLabel: String? = switch platform {
            case "macos": "macOS"
            case "windows": "Windows"
            case "linux": "Linux"
            default: nil
            }
            let device = ManagedDevice(
                id: "session:\(session.sessionID)",
                kind: isComputer ? "computer" : "client",
                sessionId: session.sessionID,
                name: displayName,
                platform: platform,
                osLabel: osLabel,
                online: online,
                isCurrent: session.sessionID == currentSessionID,
                lastSeenAt: session.row.double("last_seen_at")
            )
            let createdAt = session.row.double("created_at") ?? Double.greatestFiniteMagnitude
            return (device, createdAt)
        }
        return entries
            .sorted { a, b in
                if a.device.isComputer != b.device.isComputer { return a.device.isComputer }
                if a.device.online != b.device.online { return a.device.online }
                if a.device.isCurrent != b.device.isCurrent { return a.device.isCurrent }
                if a.createdAt != b.createdAt { return a.createdAt < b.createdAt }
                return a.device.id < b.device.id
            }
            .map(\.device)
    }
}

/// `GET /api/clients`
public struct ClientSessionList: Codable, Sendable {
    public var sessions: [ClientSession]
    public var currentSessionId: String
    public var devices: [ManagedDevice]?
    public var maxSessions: Int?
    public init(sessions: [ClientSession] = [], currentSessionId: String = "", devices: [ManagedDevice]? = nil, maxSessions: Int? = nil) {
        self.sessions = sessions
        self.currentSessionId = currentSessionId
        self.devices = devices
        self.maxSessions = maxSessions
    }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        sessions = c.lenient(.init("sessions"))?.arrayValue?.compactMap(\.objectValue).map(ClientSession.init) ?? []
        currentSessionId = c.lenient(.init("currentSessionId"))?.stringValue ?? ""
        devices = try? c.decodeIfPresent([ManagedDevice].self, forKey: .init("devices"))
        maxSessions = c.lenient(.init("maxSessions"))?.intValue
    }
}

extension Array where Element == AgentMessage {
    /// The rows that may stay on screen after a privacy update: withdrawn messages go, expired call details are cleared.
    public func keeping(from previous: SyncIdentity, to next: SyncIdentity) -> [AgentMessage] {
        if next.isCallRetention(after: previous) {
            return map { $0.removingExpiredCallDetails(from: previous, to: next) }
        }
        let removed = next.removedMessages(after: previous)
        return removed.isEmpty ? self : filter { !removed.contains($0.id) }
    }
}
