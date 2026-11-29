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
}

public struct CliStatsCalendarDay: Decodable, Sendable, Identifiable {
    public var id: String { date }
    public let date: String
    public let totalTokens: Int
    public let activeTimeMs: Int
    public let level: Int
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
    public let trendPoints: [CliStatsTrendPoint]?
    public let agents: [CliStatsBreakdownItem]?
    public let models: [CliStatsBreakdownItem]?
    public let topSkills: [CliStatsSkillItem]?
    public let calendar: [CliStatsCalendarDay]
    public let hourlyDistribution: CliStatsHourlyDistribution?
    public let devices: [CliStatsDeviceOption]
    public let availableAgents: [String]
    public let availableModels: [String]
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
}

public struct CliStatsQuotaAgent: Decodable, Sendable, Identifiable {
    public var id: String { "\(harnessId):\(observedAt)" }
    public let harnessId: String
    public let observedAt: String
    public let plan: String?
    public let status: String
    public let windows: [CliStatsQuotaWindow]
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
}

extension CoreClient {
    private static func statsQuery(
        range: String? = nil,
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
        deviceId: String? = nil,
        installationId: String? = nil,
        agent: String? = nil,
        model: String? = nil,
        tzOffsetMinutes: Int = TimeZone.current.secondsFromGMT() / 60
    ) async throws -> CliStatsOverviewResponse {
        try await get(
            Self.cliBase + "/stats/overview",
            query: Self.statsQuery(range: range, deviceId: deviceId, installationId: installationId, agent: agent, model: model, tzOffsetMinutes: tzOffsetMinutes),
            timeout: 15
        )
    }

    public func cliStatsModels(
        range: String = "30d",
        deviceId: String? = nil,
        installationId: String? = nil,
        agent: String? = nil,
        model: String? = nil,
        mode: String = "by_model"
    ) async throws -> CliStatsModelsResponse {
        try await get(
            Self.cliBase + "/stats/models",
            query: Self.statsQuery(range: range, deviceId: deviceId, installationId: installationId, agent: agent, model: model, mode: mode),
            timeout: 15
        )
    }

    public func cliStatsSkills(
        range: String = "30d",
        deviceId: String? = nil,
        installationId: String? = nil,
        agent: String? = nil
    ) async throws -> CliStatsSkillsResponse {
        try await get(
            Self.cliBase + "/stats/skills",
            query: Self.statsQuery(range: range, deviceId: deviceId, installationId: installationId, agent: agent),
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
