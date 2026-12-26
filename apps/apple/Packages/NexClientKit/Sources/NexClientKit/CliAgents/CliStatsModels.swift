import Foundation

// Shared contracts for NexAgent × TokenDance unified statistics and quota monitoring.
// Mirrors `shared/cli-stats.ts`.

public struct CliStatsMetricDouble: Decodable, Sendable {
    public let value: Double?
    public let coverage: String
    public let knownCount: Int?
    public let totalCount: Int?
    public let mean: Double?
    public let p50: Double?
    public let p99: Double?

    public init(
        value: Double? = nil,
        coverage: String = "unavailable",
        knownCount: Int? = nil,
        totalCount: Int? = nil,
        mean: Double? = nil,
        p50: Double? = nil,
        p99: Double? = nil
    ) {
        self.value = value
        self.coverage = coverage
        self.knownCount = knownCount
        self.totalCount = totalCount
        self.mean = mean
        self.p50 = p50
        self.p99 = p99
    }
}

public struct CliStatsEstimatedCost: Decodable, Sendable {
    public let currency: String
    public let amount: String
    public let coverage: String
}

public struct CliStatsRange: Decodable, Sendable {
    public let from: String
    public let to: String
}

public struct CliStatsDeviceOption: Decodable, Sendable, Identifiable {
    public var id: String { installationId }
    public let installationId: String
    public let deviceId: String?
    public let deviceName: String?
    public let osType: String
    public let osVersion: String?
    public let architecture: String?
    public let collectorVersion: String?
    public let installationStatus: String?
    public let online: Bool?
    public let collectorOwner: String?
    public let collectorError: String?
    public let lastSeenAt: String?

    public init(
        installationId: String,
        deviceId: String? = nil,
        deviceName: String? = nil,
        osType: String = "",
        osVersion: String? = nil,
        architecture: String? = nil,
        collectorVersion: String? = nil,
        installationStatus: String? = nil,
        online: Bool? = nil,
        collectorOwner: String? = nil,
        collectorError: String? = nil,
        lastSeenAt: String? = nil
    ) {
        self.installationId = installationId
        self.deviceId = deviceId
        self.deviceName = deviceName
        self.osType = osType
        self.osVersion = osVersion
        self.architecture = architecture
        self.collectorVersion = collectorVersion
        self.installationStatus = installationStatus
        self.online = online
        self.collectorOwner = collectorOwner
        self.collectorError = collectorError
        self.lastSeenAt = lastSeenAt
    }
}

public struct CliStatsRanking: Decodable, Sendable {
    public let rank: Int?
    public let delta: Int?
    public let percentile: Double?
    public let visibility: String?
}

public struct CliStatsSyncInfo: Decodable, Sendable {
    public let lastCommittedAt: String?
    public let pendingLocalCount: Int?
    public let status: String
    public let watermarkAt: String?
}

public struct CliStatsSummary: Decodable, Sendable {
    public let totalTokens: Int
    public let inputTokens: Int
    public let inputContextTokens: Int?
    public let outputTokens: Int
    public let cacheReadTokens: Int
    public let cacheWriteTokens: Int
    public let reasoningTokens: Int
    public let cacheHitRate: CliStatsMetricDouble
    public let outputTps: CliStatsMetricDouble
    public let activeTimeMs: Int
    public let activeDays: Int
    public let currentStreakDays: Int
    public let longestStreakDays: Int
    public let sessionCount: Int
    public let childSessionCount: Int
    public let modelRequestCount: Int
    public let messageCount: Int?
    public let userMessageCount: Int?
    public let toolCallCount: Int
    public let skillUseCount: Int
    public let codeAddedLines: Int
    public let codeRemovedLines: Int
    public let generatedCodeLines: Int?
    public let tokensPerCodeLine: CliStatsMetricDouble?
    public let codeFileTouchCount: Int
    public let estimatedCosts: [CliStatsEstimatedCost]?
    public let estimatedSavings: [CliStatsEstimatedCost]?

    public init(
        totalTokens: Int = 0,
        inputTokens: Int = 0,
        inputContextTokens: Int? = nil,
        outputTokens: Int = 0,
        cacheReadTokens: Int = 0,
        cacheWriteTokens: Int = 0,
        reasoningTokens: Int = 0,
        cacheHitRate: CliStatsMetricDouble = CliStatsMetricDouble(),
        outputTps: CliStatsMetricDouble = CliStatsMetricDouble(),
        activeTimeMs: Int = 0,
        activeDays: Int = 0,
        currentStreakDays: Int = 0,
        longestStreakDays: Int = 0,
        sessionCount: Int = 0,
        childSessionCount: Int = 0,
        modelRequestCount: Int = 0,
        messageCount: Int? = nil,
        userMessageCount: Int? = nil,
        toolCallCount: Int = 0,
        skillUseCount: Int = 0,
        codeAddedLines: Int = 0,
        codeRemovedLines: Int = 0,
        generatedCodeLines: Int? = nil,
        tokensPerCodeLine: CliStatsMetricDouble? = nil,
        codeFileTouchCount: Int = 0,
        estimatedCosts: [CliStatsEstimatedCost]? = nil,
        estimatedSavings: [CliStatsEstimatedCost]? = nil
    ) {
        self.totalTokens = totalTokens
        self.inputTokens = inputTokens
        self.inputContextTokens = inputContextTokens
        self.outputTokens = outputTokens
        self.cacheReadTokens = cacheReadTokens
        self.cacheWriteTokens = cacheWriteTokens
        self.reasoningTokens = reasoningTokens
        self.cacheHitRate = cacheHitRate
        self.outputTps = outputTps
        self.activeTimeMs = activeTimeMs
        self.activeDays = activeDays
        self.currentStreakDays = currentStreakDays
        self.longestStreakDays = longestStreakDays
        self.sessionCount = sessionCount
        self.childSessionCount = childSessionCount
        self.modelRequestCount = modelRequestCount
        self.messageCount = messageCount
        self.userMessageCount = userMessageCount
        self.toolCallCount = toolCallCount
        self.skillUseCount = skillUseCount
        self.codeAddedLines = codeAddedLines
        self.codeRemovedLines = codeRemovedLines
        self.generatedCodeLines = generatedCodeLines
        self.tokensPerCodeLine = tokensPerCodeLine
        self.codeFileTouchCount = codeFileTouchCount
        self.estimatedCosts = estimatedCosts
        self.estimatedSavings = estimatedSavings
    }
}

public struct CliStatsCalendarDay: Decodable, Sendable, Identifiable {
    public var id: String { date }
    public let date: String
    public let totalTokens: Int
    public let activeTimeMs: Int
    public let level: Int

    public init(date: String, totalTokens: Int = 0, activeTimeMs: Int = 0, level: Int = 0) {
        self.date = date
        self.totalTokens = totalTokens
        self.activeTimeMs = activeTimeMs
        self.level = level
    }
}

public struct CliStatsHourlyBucket: Decodable, Sendable, Identifiable {
    public var id: Int { hour }
    public let hour: Int
    public let totalTokens: Int
    public let outputTokens: Int
    public let requestCount: Int
    public let outputTps: CliStatsMetricDouble

    public init(
        hour: Int,
        totalTokens: Int = 0,
        outputTokens: Int = 0,
        requestCount: Int = 0,
        outputTps: CliStatsMetricDouble = CliStatsMetricDouble()
    ) {
        self.hour = hour
        self.totalTokens = totalTokens
        self.outputTokens = outputTokens
        self.requestCount = requestCount
        self.outputTps = outputTps
    }
}

public struct CliStatsHourlyDistribution: Decodable, Sendable {
    public let peakHour: Int?
    public let buckets: [CliStatsHourlyBucket]

    public init(peakHour: Int? = nil, buckets: [CliStatsHourlyBucket] = []) {
        self.peakHour = peakHour
        self.buckets = buckets
    }
}

public struct CliStatsOverviewResponse: Decodable, Sendable {
    public let configured: Bool
    public let error: String?
    public let period: String
    public let range: CliStatsRange?
    public let deviceId: String?
    public let installationId: String?
    public let summary: CliStatsSummary?
    public let ranking: CliStatsRanking?
    public let sync: CliStatsSyncInfo?
    public let trendGranularity: String?
    public let trendUnavailable: Bool?
    public let trendPoints: [CliStatsTrendPoint]?
    public let agents: [CliStatsBreakdownItem]?
    public let models: [CliStatsBreakdownItem]?
    public let topSkills: [CliStatsSkillItem]?
    public let calendar: [CliStatsCalendarDay]
    public let hourlyDistribution: CliStatsHourlyDistribution?
    public let devices: [CliStatsDeviceOption]
    public let availableAgents: [String]
    public let availableModels: [String]

    public init(
        configured: Bool = true,
        error: String? = nil,
        period: String = "7d",
        range: CliStatsRange? = nil,
        deviceId: String? = nil,
        installationId: String? = nil,
        summary: CliStatsSummary? = nil,
        ranking: CliStatsRanking? = nil,
        sync: CliStatsSyncInfo? = nil,
        trendGranularity: String? = nil,
        trendUnavailable: Bool? = nil,
        trendPoints: [CliStatsTrendPoint]? = nil,
        agents: [CliStatsBreakdownItem]? = nil,
        models: [CliStatsBreakdownItem]? = nil,
        topSkills: [CliStatsSkillItem]? = nil,
        calendar: [CliStatsCalendarDay] = [],
        hourlyDistribution: CliStatsHourlyDistribution? = nil,
        devices: [CliStatsDeviceOption] = [],
        availableAgents: [String] = [],
        availableModels: [String] = []
    ) {
        self.configured = configured
        self.error = error
        self.period = period
        self.range = range
        self.deviceId = deviceId
        self.installationId = installationId
        self.summary = summary
        self.ranking = ranking
        self.sync = sync
        self.trendGranularity = trendGranularity
        self.trendUnavailable = trendUnavailable
        self.trendPoints = trendPoints
        self.agents = agents
        self.models = models
        self.topSkills = topSkills
        self.calendar = calendar
        self.hourlyDistribution = hourlyDistribution
        self.devices = devices
        self.availableAgents = availableAgents
        self.availableModels = availableModels
    }
}

public struct CliStatsBreakdownItem: Decodable, Sendable, Identifiable {
    public var id: String { key }
    public let key: String
    public let name: String
    public let totalTokens: Int
    public let inputTokens: Int
    public let outputTokens: Int
    public let cacheReadTokens: Int
    public let cacheWriteTokens: Int
    public let reasoningTokens: Int
    public let requestCount: Int
    public let share: Double
    public let cacheHitRate: CliStatsMetricDouble
    public let outputTps: CliStatsMetricDouble
    public let estimatedCosts: [CliStatsEstimatedCost]?

    public init(
        key: String,
        name: String,
        totalTokens: Int = 0,
        inputTokens: Int = 0,
        outputTokens: Int = 0,
        cacheReadTokens: Int = 0,
        cacheWriteTokens: Int = 0,
        reasoningTokens: Int = 0,
        requestCount: Int = 0,
        share: Double = 0,
        cacheHitRate: CliStatsMetricDouble = CliStatsMetricDouble(),
        outputTps: CliStatsMetricDouble = CliStatsMetricDouble(),
        estimatedCosts: [CliStatsEstimatedCost]? = nil
    ) {
        self.key = key
        self.name = name
        self.totalTokens = totalTokens
        self.inputTokens = inputTokens
        self.outputTokens = outputTokens
        self.cacheReadTokens = cacheReadTokens
        self.cacheWriteTokens = cacheWriteTokens
        self.reasoningTokens = reasoningTokens
        self.requestCount = requestCount
        self.share = share
        self.cacheHitRate = cacheHitRate
        self.outputTps = outputTps
        self.estimatedCosts = estimatedCosts
    }
}

public struct CliStatsTrendPoint: Decodable, Sendable, Identifiable {
    public var id: String { bucket }
    public let bucket: String
    public let totalTokens: Int
    public let inputTokens: Int
    public let outputTokens: Int
    public let cacheReadTokens: Int
    public let cacheWriteTokens: Int?
    public let reasoningTokens: Int?
    public let cacheHitRate: CliStatsMetricDouble
    public let outputTps: CliStatsMetricDouble
    public let series: [String: Int]?
}

public struct CliStatsModelsResponse: Decodable, Sendable {
    public let configured: Bool
    public let error: String?
    public let period: String
    public let range: CliStatsRange?
    public let models: [CliStatsBreakdownItem]
    public let agents: [CliStatsBreakdownItem]
    public let trendMode: String
    public let seriesKeys: [String]
    public let trendPoints: [CliStatsTrendPoint]
}

public struct CliStatsSkillItem: Decodable, Sendable, Identifiable {
    public var id: String { skillKey }
    public let skillKey: String
    public let name: String
    public let useCount: Int
    public let activeDays: Int?
    public let previousDeltaPct: Double?
    public let successRate: CliStatsMetricDouble
    public let avgDurationMs: CliStatsMetricDouble
}

public struct CliStatsSkillsResponse: Decodable, Sendable {
    public let configured: Bool
    public let error: String?
    public let period: String
    public let range: CliStatsRange?
    public let items: [CliStatsSkillItem]
}

public struct CliStatsActivityItem: Decodable, Sendable, Identifiable {
    public var id: String { "\(date)|\(agentId)|\(modelId ?? "")|\(totalTokens)" }
    public let date: String
    public let agentId: String
    public let providerId: String?
    public let modelId: String?
    public let totalTokens: Int
    public let messageCount: Int?
    public let activeDurationMs: Int?
    public let generatedCodeLines: Int
}

public struct CliStatsActivityResponse: Decodable, Sendable {
    public let configured: Bool
    public let supported: Bool?
    public let error: String?
    public let period: String
    public let range: CliStatsRange?
    public let items: [CliStatsActivityItem]
    public let nextCursor: String?
}

public struct CliStatsQuotaWindow: Decodable, Sendable, Identifiable {
    public var id: String { "\(provider ?? ""):\(label):\(windowMinutes)" }
    public let label: String
    public let provider: String?
    public let usedPercent: Double
    public let windowMinutes: Int
    public let resetsAt: Double?
    public let burnRatePerHour: Double?
    public let projectedExhaustAt: Double?
    public let pace: String
    public let cyclePace: String?
}

public struct CliStatsQuotaSource: Decodable, Sendable {
    public let installationId: String
    public let deviceId: String?
    public let deviceName: String?
    public var name: String { deviceName ?? String(installationId.prefix(8)) }
}

public struct CliStatsQuotaAgent: Decodable, Sendable, Identifiable {
    public let accountId: String?
    public var id: String { accountId ?? "\(harnessId):\(windows.first?.provider ?? ""):\(observedAt)" }
    public var sampledAt: Date? {
        (try? Date.ISO8601FormatStyle(includingFractionalSeconds: true).parse(observedAt))
            ?? (try? Date.ISO8601FormatStyle().parse(observedAt))
    }
    public func displayStatus(at now: Date) -> String {
        guard status == "ready" || status == "ok" else { return status }
        guard let sampledAt, (-300..<1800).contains(now.timeIntervalSince(sampledAt)) else { return "stale" }
        return status
    }
    public let harnessId: String
    public let observedAt: String
    public let plan: String?
    public let status: String
    public let windows: [CliStatsQuotaWindow]
    public let sources: [CliStatsQuotaSource]?
}

public struct CliStatsQuotaDeviceGroup: Decodable, Sendable, Identifiable {
    public var id: String { installationId }
    public let installationId: String
    public let deviceId: String?
    public let deviceName: String?
    public let osType: String
    public let online: Bool?
    public let agents: [CliStatsQuotaAgent]
}

public struct CliStatsQuotasResponse: Decodable, Sendable {
    public let configured: Bool
    public let error: String?
    public let devices: [CliStatsQuotaDeviceGroup]

    public var harnesses: [CliStatsQuotaHarness] {
        var groups: [String: [CliStatsQuotaAccount]] = [:]
        var latestUnread: [String: CliStatsQuotaAgent] = [:]
        for device in devices {
            let source = CliStatsQuotaSource(installationId: device.installationId, deviceId: device.deviceId, deviceName: device.deviceName)
            for agent in device.agents {
                let harness: String = switch agent.harnessId.lowercased() {
                case "agy", "antigravity-cli": "antigravity"
                case "claude": "claude-code"
                case "codex-cli": "codex"
                case "pi-coding-agent": "pi"
                case "z-code": "zcode"
                default: agent.harnessId.lowercased()
                }
                if agent.accountId == nil && agent.windows.isEmpty && !["unlimited", "no_quota"].contains(agent.status) {
                    if latestUnread[harness] == nil || (agent.sampledAt ?? .distantPast) > (latestUnread[harness]?.sampledAt ?? .distantPast) {
                        latestUnread[harness] = agent
                    }
                    continue
                }
                let provider = harness == "zcode" || harness == "pi" ? agent.windows.first?.provider : nil
                let id = agent.accountId ?? "\(device.installationId):\(harness):\(provider ?? "")"
                let sources = agent.sources.flatMap { $0.isEmpty ? nil : $0 } ?? [source]
                groups[harness, default: []].append(.init(id: id, agent: agent, sources: sources))
            }
        }
        return Set(groups.keys).union(latestUnread.keys).sorted().map { key in
            let accounts = (groups[key] ?? []).sorted { a, b in
                if (a.agent.accountId == nil) != (b.agent.accountId == nil) { return a.agent.accountId != nil }
                return a.id < b.id
            }
            let unread = latestUnread[key]?.status
            return CliStatsQuotaHarness(id: key, accounts: accounts, unreadStatus: unread == "ok" || unread == "ready" ? "unavailable" : unread)
        }
    }
}

public struct CliStatsQuotaAccount: Identifiable, Sendable {
    public let id: String
    public let agent: CliStatsQuotaAgent
    public let sources: [CliStatsQuotaSource]
}

public struct CliStatsQuotaHarness: Identifiable, Sendable {
    public let id: String
    public let accounts: [CliStatsQuotaAccount]
    public let unreadStatus: String?
    public var title: String {
        switch id {
        case "claude-code": "Claude Code"
        case "antigravity": CliEngine.agy.label
        default: CliEngine(rawValue: id)?.label ?? id
        }
    }
}

extension CoreClient {
    private static func statsQuery(
        range: String? = nil,
        from: String? = nil,
        to: String? = nil,
        deviceId: String? = nil,
        installationId: String? = nil,
        agent: String? = nil,
        model: String? = nil,
        mode: String? = nil,
        tzOffsetMinutes: Int? = nil,
        cursor: String? = nil,
        limit: Int? = nil
    ) -> [(String, String)] {
        var q: [(String, String)] = []
        if let range, !range.isEmpty { q.append(("range", range)) }
        if let from, !from.isEmpty { q.append(("from", from)) }
        if let to, !to.isEmpty { q.append(("to", to)) }
        if let deviceId, !deviceId.isEmpty { q.append(("deviceId", deviceId)) }
        if let installationId, !installationId.isEmpty { q.append(("installationId", installationId)) }
        if let agent, !agent.isEmpty { q.append(("agent", agent)) }
        if let model, !model.isEmpty { q.append(("model", model)) }
        if let mode, !mode.isEmpty { q.append(("mode", mode)) }
        if let tzOffsetMinutes { q.append(("tzOffsetMinutes", String(tzOffsetMinutes))) }
        if let cursor, !cursor.isEmpty { q.append(("cursor", cursor)) }
        if let limit, limit > 0 { q.append(("limit", String(limit))) }
        return q
    }

    public func cliStatsOverview(
        range: String = "30d",
        from: String? = nil,
        to: String? = nil,
        deviceId: String? = nil,
        installationId: String? = nil,
        agent: String? = nil,
        model: String? = nil,
        tzOffsetMinutes: Int = TimeZone.current.secondsFromGMT() / 60
    ) async throws -> CliStatsOverviewResponse {
        try await get(
            Self.cliBase + "/stats/overview",
            query: Self.statsQuery(range: range, from: from, to: to, deviceId: deviceId, installationId: installationId, agent: agent, model: model, tzOffsetMinutes: tzOffsetMinutes),
            timeout: 15
        )
    }

    public func cliStatsModels(
        range: String = "30d",
        from: String? = nil,
        to: String? = nil,
        deviceId: String? = nil,
        installationId: String? = nil,
        agent: String? = nil,
        model: String? = nil,
        mode: String = "by_model"
    ) async throws -> CliStatsModelsResponse {
        try await get(
            Self.cliBase + "/stats/models",
            query: Self.statsQuery(range: range, from: from, to: to, deviceId: deviceId, installationId: installationId, agent: agent, model: model, mode: mode),
            timeout: 15
        )
    }

    public func cliStatsSkills(
        range: String = "30d",
        from: String? = nil,
        to: String? = nil,
        deviceId: String? = nil,
        installationId: String? = nil,
        agent: String? = nil
    ) async throws -> CliStatsSkillsResponse {
        try await get(
            Self.cliBase + "/stats/skills",
            query: Self.statsQuery(range: range, from: from, to: to, deviceId: deviceId, installationId: installationId, agent: agent),
            timeout: 15
        )
    }

    public func cliStatsQuotas(
        deviceId: String? = nil,
        installationId: String? = nil
    ) async throws -> CliStatsQuotasResponse {
        try await get(
            Self.cliBase + "/stats/quotas",
            query: Self.statsQuery(deviceId: deviceId, installationId: installationId),
            timeout: 15
        )
    }

    public func cliStatsActivity(
        range: String = "30d",
        agent: String? = nil,
        model: String? = nil,
        cursor: String? = nil,
        limit: Int = 50
    ) async throws -> CliStatsActivityResponse {
        try await get(
            Self.cliBase + "/stats/activity",
            query: Self.statsQuery(range: range, agent: agent, model: model, cursor: cursor, limit: limit),
            timeout: 15
        )
    }
}
