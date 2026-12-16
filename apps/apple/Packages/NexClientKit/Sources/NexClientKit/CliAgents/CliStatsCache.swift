import Foundation
import Observation

/// All responses are relative to the reporting day, including the rolling calendar on custom dates.
public struct CliStatsQuery: Hashable, Sendable {
    public enum Tab: CaseIterable, Hashable, Sendable { case overview, models, quotas, skills }

    public let tab: Tab
    public let range: String
    public let reportingDay: String
    public let date: String?
    public let deviceID: String?
    public let installationID: String?
    public let agent: String?
    public let model: String?
    public let mode: String
    let tzOffsetMinutes: Int

    public init(tab: Tab = .overview, range: String = "today", reportingDay: String = CliStatsQuery.today(),
                date: String? = nil, deviceID: String? = nil, installationID: String? = nil,
                agent: String? = nil, model: String? = nil, mode: String = "by_model") {
        self.tab = tab
        self.range = range
        self.reportingDay = reportingDay
        self.date = date
        self.deviceID = deviceID
        self.installationID = installationID
        self.agent = agent
        self.model = model
        self.mode = mode
        self.tzOffsetMinutes = tab == .overview ? TimeZone.current.secondsFromGMT() / 60 : 0
    }

    public static func today(_ now: Date = Date()) -> String {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(identifier: "Asia/Shanghai") ?? .current
        let day = calendar.dateComponents([.year, .month, .day], from: now)
        return String(format: "%04d-%02d-%02d", day.year ?? 0, day.month ?? 0, day.day ?? 0)
    }

    public var lifetime: Duration { .seconds(tab == .quotas ? 60 : 300) }

    fileprivate func fetch(_ client: CoreClient) async throws -> CliStatsPage {
        switch tab {
        case .overview:
            return .overview(try await client.cliStatsOverview(
                range: range, from: date, to: date, deviceId: deviceID, installationId: installationID,
                agent: agent, model: model, tzOffsetMinutes: tzOffsetMinutes
            ))
        case .models:
            return .models(try await client.cliStatsModels(
                range: range, from: date, to: date, deviceId: deviceID, installationId: installationID,
                agent: agent, model: model, mode: mode
            ))
        case .skills:
            return .skills(try await client.cliStatsSkills(
                range: range, from: date, to: date, deviceId: deviceID, installationId: installationID, agent: agent
            ))
        case .quotas:
            return .quotas(try await client.cliStatsQuotas())
        }
    }
}

public enum CliStatsPage: Sendable {
    case overview(CliStatsOverviewResponse)
    case models(CliStatsModelsResponse)
    case skills(CliStatsSkillsResponse)
    case quotas(CliStatsQuotasResponse)

    public var status: (configured: Bool, error: String?) {
        switch self {
        case .overview(let result): (result.configured, result.error)
        case .models(let result): (result.configured, result.error)
        case .skills(let result): (result.configured, result.error)
        case .quotas(let result): (result.configured, result.error)
        }
    }

    public var cacheable: Bool {
        guard status.configured, status.error?.isEmpty != false else { return false }
        if case .overview(let data) = self { return data.summary != nil }
        return true
    }
}

/// One cache per CoreClient, shared by its value copies, never by a new login or a rotated client.
/// No timers or credentials here. Only the visible consumer decides when to revalidate an entry.
@MainActor @Observable public final class CliStatsCache {
    public struct Entry: Sendable {
        public let page: CliStatsPage
        fileprivate let expires: ContinuousClock.Instant
        public var remaining: Duration { ContinuousClock().now.duration(to: expires) }
    }

    public private(set) var generation = UUID()
    public private(set) var accessDenied = false
    @ObservationIgnored private var entries: [CliStatsQuery: Entry] = [:]
    @ObservationIgnored private var order: [CliStatsQuery] = []
    @ObservationIgnored private var pending: [CliStatsQuery: Task<CliStatsPage, Error>] = [:]

    nonisolated init() {}

    func reset(accessDenied: Bool = false) {
        generation = UUID()
        self.accessDenied = accessDenied
        entries.removeAll()
        order.removeAll()
        for task in pending.values { task.cancel() }
        pending.removeAll()
    }

    public func isRefreshing(_ query: CliStatsQuery) -> Bool { pending[query] != nil }

    public func cached(_ query: CliStatsQuery) -> Entry? {
        guard query.reportingDay == CliStatsQuery.today() else { return nil }
        return entries[query]
    }

    private func store(_ page: CliStatsPage, for query: CliStatsQuery) {
        order.removeAll { $0 == query || $0.reportingDay != query.reportingDay }
        order.append(query)
        if order.count > 16 { order.removeFirst() }
        entries = entries.filter { order.contains($0.key) }
        // An optional trend failure should not discard a fresh summary or delay its retry for five minutes.
        var lifetime = query.lifetime
        if case .overview(let data) = page, data.trendUnavailable == true { lifetime = .seconds(60) }
        entries[query] = Entry(page: page, expires: ContinuousClock().now.advanced(by: lifetime))
    }

    fileprivate func read(_ query: CliStatsQuery, client: CoreClient, force: Bool) async throws -> CliStatsPage {
        try Task.checkCancellation()
        guard query.reportingDay == CliStatsQuery.today() else { throw CancellationError() }
        if let existing = pending[query] { return try await existing.value }
        if !force, let hit = cached(query), hit.remaining > .zero { return hit.page }
        if accessDenied && !force { throw CoreError(kind: .http, message: "登录已失效", status: 401) }
        // A view disappearing must not cancel a request another pane is already awaiting.
        guard pending.count < 12 else { throw CoreError(kind: .network, message: "请稍后重试") }
        let scope = generation
        let task = Task<CliStatsPage, Error> { @MainActor in
            defer { if scope == generation { pending[query] = nil } }
            do {
                try Task.checkCancellation()
                let page = try await query.fetch(client)
                try Task.checkCancellation()
                guard scope == generation, query.reportingDay == CliStatsQuery.today() else { throw CancellationError() }
                accessDenied = false
                if page.cacheable {
                    store(page, for: query)
                } else if !page.status.configured {
                    entries[query] = nil
                }
                return page
            } catch {
                if scope == generation, CoreError.wrap(error).invalidatesCredential {
                    reset(accessDenied: true)
                }
                throw error
            }
        }
        pending[query] = task
        return try await task.value
    }
}

extension CoreClient {
    @MainActor public func readStats(_ query: CliStatsQuery, force: Bool = false) async throws -> CliStatsPage {
        let scope = statsCache.generation
        let page = try await statsCache.read(query, client: self, force: force)
        try Task.checkCancellation()
        guard scope == statsCache.generation, query.reportingDay == CliStatsQuery.today() else { throw CancellationError() }
        return page
    }

    @MainActor public func cachedStatsOverview(range: String = "today") async throws -> CliStatsOverviewResponse {
        guard case .overview(let result) = try await readStats(CliStatsQuery(range: range)) else { throw CancellationError() }
        return result
    }

    @MainActor public func cachedStatsQuotas() async throws -> CliStatsQuotasResponse {
        guard case .quotas(let result) = try await readStats(CliStatsQuery(tab: .quotas)) else { throw CancellationError() }
        return result
    }
}
