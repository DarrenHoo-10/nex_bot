import Foundation

/// Status filter buckets shown below the 「需要关注」 section heading.
public enum CliAttentionFilter: String, Sendable, Hashable, CaseIterable, Identifiable {
    case error
    case needsYou = "needs_you"
    case decide
    case done
    /// Combines `dispatched` and `reviewing` phases.
    case dispatched

    public var id: String { rawValue }

    public var label: String {
        switch self {
        case .error: "出错"
        case .needsYou: "等你处理"
        case .decide: "待你决定"
        case .done: "新结果"
        case .dispatched: "派活中"
        }
    }

    public func matches(_ phase: CliAttentionPhase) -> Bool {
        switch self {
        case .error: phase == .error
        case .needsYou: phase == .needsYou
        case .decide: phase == .decide
        case .done: phase.isUnreadResult
        case .dispatched: phase == .dispatched || phase == .reviewing
        }
    }
}

/// One non-zero status filter chip with its session count.
public struct CliAttentionFilterChip: Sendable, Equatable, Identifiable {
    public let filter: CliAttentionFilter
    public let count: Int
    public var id: CliAttentionFilter { filter }

    public init(filter: CliAttentionFilter, count: Int) {
        self.filter = filter
        self.count = count
    }
}

/// Computed state of the 「需要关注」 section after applying search and status filter.
public struct CliAttentionListResult: Sendable, Equatable {
    /// Sessions in the 「需要关注」 section that match the current search query (before status filtering).
    public let matchedActive: [CliSession]
    /// Non-zero status filter chips in display order; empty when all counts are zero or attention is unavailable.
    public let chips: [CliAttentionFilterChip]
    /// Active filter reconciled against `chips` and `folded` (nil when folded or its count dropped to 0).
    public let effectiveFilter: CliAttentionFilter?
    /// Sessions rendered inside 「需要关注」 after applying `effectiveFilter`.
    public let displayedActive: [CliSession]
    /// True when the project directory below 「需要关注」 should collapse.
    public var collapsesDirectory: Bool { effectiveFilter != nil }

    public init(
        matchedActive: [CliSession],
        chips: [CliAttentionFilterChip],
        effectiveFilter: CliAttentionFilter?,
        displayedActive: [CliSession]
    ) {
        self.matchedActive = matchedActive
        self.chips = chips
        self.effectiveFilter = effectiveFilter
        self.displayedActive = displayedActive
    }
}

/// Pure logic for status filtering and keeping 「需要关注」 visible during search.
public enum CliAttentionFiltering {
    /// Counts sessions in each filter bucket; buckets with count 0 are omitted.
    /// Returns an empty list when `attention` is nil or every bucket is 0.
    public static func chips(
        for sessions: [CliSession],
        attention: CliAttentionSnapshot?
    ) -> [CliAttentionFilterChip] {
        guard let attention, !sessions.isEmpty else { return [] }
        var counts: [CliAttentionFilter: Int] = [:]
        for session in sessions {
            guard let phase = attention.byKey[session.key]?.phase else { continue }
            for filter in CliAttentionFilter.allCases where filter.matches(phase) {
                counts[filter, default: 0] += 1
                break
            }
        }
        return CliAttentionFilter.allCases.compactMap { filter in
            guard let count = counts[filter], count > 0 else { return nil }
            return CliAttentionFilterChip(filter: filter, count: count)
        }
    }

    /// Filters `sessions` to those matching `filter` under `attention`. Nil `filter` returns `sessions` unchanged.
    public static func filter(
        _ sessions: [CliSession],
        by filter: CliAttentionFilter?,
        attention: CliAttentionSnapshot?
    ) -> [CliSession] {
        guard let filter else { return sessions }
        guard let attention else { return [] }
        return sessions.filter { session in
            guard let phase = attention.byKey[session.key]?.phase else { return false }
            return filter.matches(phase)
        }
    }

    /// Applies search retention and status filtering to the ordered 「需要关注」 sessions.
    public static func apply(
        active: [CliSession],
        query: String,
        matchesQuery: (CliSession) -> Bool,
        selectedFilter: CliAttentionFilter?,
        folded: Bool,
        attention: CliAttentionSnapshot?,
        pin: CliAttentionPin? = nil,
        selectedKey: CliSessionKey? = nil
    ) -> CliAttentionListResult {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        let matched = trimmed.isEmpty ? active : active.filter(matchesQuery)
        let anchor: CliAttentionPin? = (pin?.key == selectedKey) ? pin : nil
        let heldForFilter = attention != nil
            && !folded
            && selectedFilter != nil
            && anchor != nil
            && anchor?.filter == selectedFilter
            && matched.contains(where: { $0.key == anchor?.key })
        var visibleChips = chips(for: matched, attention: attention)
        if heldForFilter, let selectedFilter, !visibleChips.contains(where: { $0.filter == selectedFilter }) {
            let order = CliAttentionFilter.allCases
            let insertAt = visibleChips.firstIndex {
                (order.firstIndex(of: $0.filter) ?? 0) > (order.firstIndex(of: selectedFilter) ?? 0)
            } ?? visibleChips.endIndex
            visibleChips.insert(CliAttentionFilterChip(filter: selectedFilter, count: 0), at: insertAt)
        }
        let effective: CliAttentionFilter?
        if folded || visibleChips.isEmpty {
            effective = nil
        } else if let selectedFilter, visibleChips.contains(where: { $0.filter == selectedFilter }) {
            effective = selectedFilter
        } else {
            effective = nil
        }
        var displayed = filter(matched, by: effective, attention: attention)
        if heldForFilter, let anchor, effective != nil {
            if let idx = displayed.firstIndex(where: { $0.key == anchor.key }) {
                if idx != anchor.filterIndex {
                    let current = displayed.remove(at: idx)
                    displayed.insert(current, at: min(max(0, anchor.filterIndex), displayed.count))
                }
            } else if let held = matched.first(where: { $0.key == anchor.key }) {
                displayed.insert(held, at: min(max(0, anchor.filterIndex), displayed.count))
            }
        }
        return CliAttentionListResult(
            matchedActive: matched,
            chips: visibleChips,
            effectiveFilter: effective,
            displayedActive: displayed
        )
    }

    /// Number displayed on the 「需要关注」 heading; while searching, always reflects the matched count.
    public static func headerCount(
        matchedActiveCount: Int,
        folded: Bool,
        isSearching: Bool,
        attention: CliAttentionSnapshot?
    ) -> Int {
        if isSearching { return matchedActiveCount }
        return CliAttention.sectionCount(activeCount: matchedActiveCount, folded: folded, attention: attention)
    }
}
