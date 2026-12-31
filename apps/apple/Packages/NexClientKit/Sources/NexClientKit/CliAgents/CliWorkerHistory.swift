import Foundation

// Models, wire normalization, batch chunking (<= 50/request), selection helpers,
// and localized labels for `POST /api/cli-agents/sessions/worker-history`.

public enum CliWorkerHistoryAction: String, Codable, Sendable, Hashable {
    case archive
    case restore
}

public struct CliWorkerHistoryItem: Codable, Sendable, Equatable, Hashable, Identifiable {
    public let key: CliSessionKey
    public let title: String
    public let engine: String
    public let lastActivityAt: Int
    public let archived: Bool

    public var id: String { key }

    public var parsedEngine: CliEngine? {
        CliEngine(rawValue: engine.trimmingCharacters(in: .whitespacesAndNewlines))
    }

    public var engineLabel: String {
        if let parsed = parsedEngine {
            return parsed == .claude ? "Claude Code" : parsed.label
        }
        let clean = engine.trimmingCharacters(in: .whitespacesAndNewlines)
        return clean.isEmpty ? "CLI" : clean
    }

    public init(key: CliSessionKey, title: String, engine: String, lastActivityAt: Int, archived: Bool) {
        self.key = key
        self.title = title
        self.engine = engine
        self.lastActivityAt = lastActivityAt
        self.archived = archived
    }

    enum CodingKeys: String, CodingKey {
        case key, title, engine, lastActivityAt, archived
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let rawKey = try c.decode(String.self, forKey: .key)
        guard !rawKey.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw DecodingError.dataCorruptedError(forKey: .key, in: c, debugDescription: "empty session key")
        }
        let rawActivity = try c.decode(Int.self, forKey: .lastActivityAt)
        guard rawActivity >= 1 else {
            throw DecodingError.dataCorruptedError(forKey: .lastActivityAt, in: c, debugDescription: "non-positive lastActivityAt")
        }
        self.key = rawKey
        self.title = (try? c.decodeIfPresent(String.self, forKey: .title)) ?? ""
        self.engine = ((try? c.decodeIfPresent(String.self, forKey: .engine)) ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        self.lastActivityAt = rawActivity
        self.archived = try c.decode(Bool.self, forKey: .archived)
    }
}

public struct CliWorkerHistoryTarget: Codable, Sendable, Equatable, Hashable {
    public let key: CliSessionKey
    public let lastActivityAt: Int

    public init(key: CliSessionKey, lastActivityAt: Int) {
        self.key = key
        self.lastActivityAt = lastActivityAt
    }
}

public struct CliWorkerHistoryBatchResult: Decodable, Sendable, Equatable {
    public let succeeded: [CliSessionKey]
    public let failed: [CliSessionKey]

    public init(succeeded: [CliSessionKey], failed: [CliSessionKey]) {
        self.succeeded = succeeded
        self.failed = failed
    }
}

public struct CliWorkerHistoryBatchOutcome: Sendable, Equatable {
    public let succeeded: [CliSessionKey]
    public let failed: [CliSessionKey]
    public let errorMessage: String?

    public init(succeeded: [CliSessionKey], failed: [CliSessionKey], errorMessage: String? = nil) {
        self.succeeded = succeeded
        self.failed = failed
        self.errorMessage = errorMessage
    }
}

public enum CliWorkerHistoryFilter: String, CaseIterable, Sendable, Hashable {
    case all
    case unarchived
    case archived
}

public enum CliWorkerHistory {
    public static let maxBatchSize = 50

    public static func normalizePreview(_ items: [CliWorkerHistoryItem]) -> [CliWorkerHistoryItem] {
        var seen = Set<CliSessionKey>()
        var unique: [CliWorkerHistoryItem] = []
        unique.reserveCapacity(items.count)
        for item in items {
            guard !item.key.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { continue }
            if seen.insert(item.key).inserted {
                unique.append(item)
            }
        }
        return unique.sorted { lhs, rhs in
            if lhs.lastActivityAt != rhs.lastActivityAt {
                return lhs.lastActivityAt > rhs.lastActivityAt
            }
            return lhs.key < rhs.key
        }
    }

    public static func normalizeBatchResult(
        _ raw: CliWorkerHistoryBatchResult,
        requestedKeys: [CliSessionKey]? = nil
    ) -> CliWorkerHistoryBatchResult {
        var failedSet = Set<CliSessionKey>()
        var failedOrder: [CliSessionKey] = []
        for key in raw.failed where !key.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            if failedSet.insert(key).inserted { failedOrder.append(key) }
        }
        var succeededSet = Set<CliSessionKey>()
        var succeededOrder: [CliSessionKey] = []
        for key in raw.succeeded where !key.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && !failedSet.contains(key) {
            if succeededSet.insert(key).inserted { succeededOrder.append(key) }
        }
        if let requestedKeys {
            for key in requestedKeys where !succeededSet.contains(key) && !failedSet.contains(key) {
                if failedSet.insert(key).inserted { failedOrder.append(key) }
            }
        }
        return CliWorkerHistoryBatchResult(succeeded: succeededOrder, failed: failedOrder)
    }

    public static func chunks(
        of items: [CliWorkerHistoryTarget],
        batchSize: Int = maxBatchSize
    ) -> [[CliWorkerHistoryTarget]] {
        let limit = max(1, min(maxBatchSize, batchSize))
        var seen = Set<CliSessionKey>()
        var unique: [CliWorkerHistoryTarget] = []
        unique.reserveCapacity(items.count)
        for item in items {
            guard !item.key.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { continue }
            if seen.insert(item.key).inserted {
                unique.append(item)
            }
        }
        guard !unique.isEmpty else { return [] }
        var result: [[CliWorkerHistoryTarget]] = []
        var index = 0
        while index < unique.count {
            let end = min(index + limit, unique.count)
            result.append(Array(unique[index..<end]))
            index = end
        }
        return result
    }

    public static func applyInBatches(
        action: CliWorkerHistoryAction,
        items: [CliWorkerHistoryTarget],
        batchSize: Int = maxBatchSize,
        formatError: @Sendable (any Error) -> String = { CliErrorText.text(for: $0, fallback: "操作失败") },
        onProgress: (@Sendable (Int, Int) -> Void)? = nil,
        execute: @Sendable (CliWorkerHistoryAction, [CliWorkerHistoryTarget]) async throws -> CliWorkerHistoryBatchResult
    ) async throws -> CliWorkerHistoryBatchOutcome {
        let batches = chunks(of: items, batchSize: batchSize)
        guard !batches.isEmpty else { return CliWorkerHistoryBatchOutcome(succeeded: [], failed: []) }
        let total = batches.reduce(0) { $0 + $1.count }
        var succeededSet = Set<CliSessionKey>()
        var succeededOrder: [CliSessionKey] = []
        var failedSet = Set<CliSessionKey>()
        var failedOrder: [CliSessionKey] = []
        var completed = 0

        for (index, chunk) in batches.enumerated() {
            try Task.checkCancellation()
            do {
                let raw = try await execute(action, chunk)
                let normalized = normalizeBatchResult(raw, requestedKeys: chunk.map(\.key))
                for key in normalized.succeeded where succeededSet.insert(key).inserted {
                    succeededOrder.append(key)
                }
                for key in normalized.failed where !succeededSet.contains(key) && failedSet.insert(key).inserted {
                    failedOrder.append(key)
                }
                completed += chunk.count
                onProgress?(completed, total)
            } catch is CancellationError {
                throw CancellationError()
            } catch {
                if succeededOrder.isEmpty && failedOrder.isEmpty {
                    throw error
                }
                for rest in index..<batches.count {
                    for target in batches[rest] where !succeededSet.contains(target.key) && failedSet.insert(target.key).inserted {
                        failedOrder.append(target.key)
                    }
                }
                return CliWorkerHistoryBatchOutcome(
                    succeeded: succeededOrder,
                    failed: failedOrder,
                    errorMessage: formatError(error)
                )
            }
        }

        return CliWorkerHistoryBatchOutcome(succeeded: succeededOrder, failed: failedOrder)
    }

    public static func counts(in items: [CliWorkerHistoryItem]) -> (total: Int, unarchived: Int, archived: Int) {
        let archived = items.reduce(0) { $0 + ($1.archived ? 1 : 0) }
        return (items.count, items.count - archived, archived)
    }

    public static func filter(_ items: [CliWorkerHistoryItem], by filter: CliWorkerHistoryFilter) -> [CliWorkerHistoryItem] {
        switch filter {
        case .all: items
        case .unarchived: items.filter { !$0.archived }
        case .archived: items.filter(\.archived)
        }
    }

    public static func reconcileSelection(
        current: Set<CliSessionKey>,
        succeeded: [CliSessionKey],
        failed: [CliSessionKey],
        refreshedItems: [CliWorkerHistoryItem]
    ) -> Set<CliSessionKey> {
        let available = Set(refreshedItems.map(\.key))
        let succeededSet = Set(succeeded)
        var next = Set<CliSessionKey>()
        for key in current where available.contains(key) && !succeededSet.contains(key) {
            next.insert(key)
        }
        for key in failed where available.contains(key) {
            next.insert(key)
        }
        return next
    }

    public static func optimisticallyApply(
        _ items: [CliWorkerHistoryItem],
        action: CliWorkerHistoryAction,
        succeededKeys: [CliSessionKey]
    ) -> [CliWorkerHistoryItem] {
        guard !succeededKeys.isEmpty else { return items }
        let changed = Set(succeededKeys)
        let archived = action == .archive
        return items.map { item in
            guard changed.contains(item.key) else { return item }
            return CliWorkerHistoryItem(
                key: item.key,
                title: item.title,
                engine: item.engine,
                lastActivityAt: item.lastActivityAt,
                archived: archived
            )
        }
    }

    public static func isUnsupported(_ error: any Error) -> Bool {
        guard let core = error as? CoreError else { return false }
        if core.kind == .unsupported { return true }
        let hasCode = !(core.code ?? "").isEmpty
        return !hasCode && [404, 405, 501].contains(core.status ?? 0)
    }
}

public struct CliWorkerHistoryLabels: Sendable, Equatable {
    public let entry: String
    public let title: String
    public let close: String
    public let done: String
    public let refresh: String
    public let retry: String
    public let loading: String
    public let empty: String
    public let emptyUnarchived: String
    public let emptyArchived: String
    public let filterLabel: String
    public let filterAll: String
    public let filterUnarchived: String
    public let filterArchived: String
    public let selectAll: String
    public let statusArchived: String
    public let statusUnarchived: String
    public let statusFailed: String
    public let untitled: String
    public let archive: String
    public let archiving: String
    public let restore: String
    public let restoring: String
    public let loadFailed: String
    public let refreshFailed: String
    public let actionFailed: String
    public let unsupported: String
    public let dismissNotice: String
    public let justNow: String
    private let minutesAgoFormat: String
    private let hoursAgoFormat: String
    private let daysAgoFormat: String
    private let selectItemFormat: String
    private let selectedCountFormat: String
    private let totalCountFormat: String
    private let archiveCountFormat: String
    private let restoreCountFormat: String
    private let archivedAllFormat: String
    private let restoredAllFormat: String
    private let archivedPartialFormat: String
    private let restoredPartialFormat: String
    private let archiveFailedCountFormat: String
    private let restoreFailedCountFormat: String

    public func selectItemLabel(_ title: String) -> String {
        selectItemFormat.replacingOccurrences(of: "{title}", with: title)
    }

    public func selectedCount(_ selected: Int, total: Int) -> String {
        selectedCountFormat
            .replacingOccurrences(of: "{selected}", with: "\(selected)")
            .replacingOccurrences(of: "{total}", with: "\(total)")
    }

    public func totalCount(_ total: Int) -> String {
        totalCountFormat.replacingOccurrences(of: "{total}", with: "\(total)")
    }

    public func archiveCount(_ count: Int) -> String {
        archiveCountFormat.replacingOccurrences(of: "{count}", with: "\(count)")
    }

    public func restoreCount(_ count: Int) -> String {
        restoreCountFormat.replacingOccurrences(of: "{count}", with: "\(count)")
    }

    public func archivedAll(_ count: Int) -> String {
        archivedAllFormat.replacingOccurrences(of: "{count}", with: "\(count)")
    }

    public func restoredAll(_ count: Int) -> String {
        restoredAllFormat.replacingOccurrences(of: "{count}", with: "\(count)")
    }

    public func archivedPartial(succeeded: Int, failed: Int) -> String {
        archivedPartialFormat
            .replacingOccurrences(of: "{succeeded}", with: "\(succeeded)")
            .replacingOccurrences(of: "{failed}", with: "\(failed)")
    }

    public func restoredPartial(succeeded: Int, failed: Int) -> String {
        restoredPartialFormat
            .replacingOccurrences(of: "{succeeded}", with: "\(succeeded)")
            .replacingOccurrences(of: "{failed}", with: "\(failed)")
    }

    public func archiveFailedCount(_ count: Int) -> String {
        archiveFailedCountFormat.replacingOccurrences(of: "{count}", with: "\(count)")
    }

    public func restoreFailedCount(_ count: Int) -> String {
        restoreFailedCountFormat.replacingOccurrences(of: "{count}", with: "\(count)")
    }

    public func filterTitle(_ filter: CliWorkerHistoryFilter) -> String {
        switch filter {
        case .all: filterAll
        case .unarchived: filterUnarchived
        case .archived: filterArchived
        }
    }

    public func formatTime(timestampMs: Int, nowMs: Int, locale: Locale) -> String {
        guard timestampMs > 0 else { return "" }
        let diff = nowMs - timestampMs
        if diff >= 0 && diff < 60_000 { return justNow }
        if diff >= 0 && diff < 3_600_000 {
            return minutesAgoFormat.replacingOccurrences(of: "{minutes}", with: "\(max(1, diff / 60_000))")
        }
        if diff >= 0 && diff < 86_400_000 {
            return hoursAgoFormat.replacingOccurrences(of: "{hours}", with: "\(max(1, diff / 3_600_000))")
        }
        if diff >= 0 && diff < 7 * 86_400_000 {
            return daysAgoFormat.replacingOccurrences(of: "{days}", with: "\(max(1, diff / 86_400_000))")
        }
        let date = Date(timeIntervalSince1970: Double(timestampMs) / 1000.0)
        let now = Date(timeIntervalSince1970: Double(nowMs) / 1000.0)
        let cal = Calendar.current
        if cal.component(.year, from: date) == cal.component(.year, from: now) {
            return date.formatted(
                Date.FormatStyle().month(.defaultDigits).day(.defaultDigits).hour(.twoDigits(amPM: .omitted)).minute(.twoDigits).locale(locale)
            )
        }
        return date.formatted(Date.FormatStyle(date: .numeric, time: .omitted).locale(locale))
    }

    public static func forLocale(_ locale: Locale) -> CliWorkerHistoryLabels {
        let lang = locale.language.languageCode?.identifier.lowercased() ?? ""
        if lang == "en" { return .en }
        if lang == "zh" {
            let script = locale.language.script?.identifier.lowercased() ?? ""
            let region = locale.region?.identifier.uppercased() ?? ""
            if script == "hant" || ["TW", "HK", "MO"].contains(region) {
                return .zhHant
            }
            return .zh
        }
        return .zh
    }

    public static let zh = CliWorkerHistoryLabels(
        entry: "整理历史工人会话",
        title: "整理历史工人会话",
        close: "关闭",
        done: "完成",
        refresh: "刷新",
        retry: "重试",
        loading: "正在加载…",
        empty: "暂无可整理的历史工人会话",
        emptyUnarchived: "暂无未归档的历史工人会话",
        emptyArchived: "暂无已归档的历史工人会话",
        filterLabel: "筛选历史工人会话",
        filterAll: "全部",
        filterUnarchived: "未归档",
        filterArchived: "已归档",
        selectAll: "全选",
        statusArchived: "已归档",
        statusUnarchived: "未归档",
        statusFailed: "失败",
        untitled: "未命名会话",
        archive: "归档",
        archiving: "正在归档…",
        restore: "恢复",
        restoring: "正在恢复…",
        loadFailed: "无法加载历史工人会话",
        refreshFailed: "列表刷新失败",
        actionFailed: "操作失败",
        unsupported: "当前 Core 版本暂不支持整理历史工人会话",
        dismissNotice: "关闭提示",
        justNow: "刚刚",
        minutesAgoFormat: "{minutes} 分钟前",
        hoursAgoFormat: "{hours} 小时前",
        daysAgoFormat: "{days} 天前",
        selectItemFormat: "选择 {title}",
        selectedCountFormat: "已选 {selected} / {total}",
        totalCountFormat: "共 {total} 项",
        archiveCountFormat: "归档 ({count})",
        restoreCountFormat: "恢复 ({count})",
        archivedAllFormat: "已归档 {count} 项",
        restoredAllFormat: "已恢复 {count} 项",
        archivedPartialFormat: "已归档 {succeeded} 项，{failed} 项失败",
        restoredPartialFormat: "已恢复 {succeeded} 项，{failed} 项失败",
        archiveFailedCountFormat: "归档失败（{count} 项）",
        restoreFailedCountFormat: "恢复失败（{count} 项）"
    )

    public static let zhHant = CliWorkerHistoryLabels(
        entry: "整理歷史工人工作階段",
        title: "整理歷史工人工作階段",
        close: "關閉",
        done: "完成",
        refresh: "重新整理",
        retry: "重試",
        loading: "載入中…",
        empty: "目前沒有可整理的歷史工人工作階段",
        emptyUnarchived: "目前沒有未封存的歷史工人工作階段",
        emptyArchived: "目前沒有已封存的歷史工人工作階段",
        filterLabel: "篩選歷史工人工作階段",
        filterAll: "全部",
        filterUnarchived: "未封存",
        filterArchived: "已封存",
        selectAll: "全選",
        statusArchived: "已封存",
        statusUnarchived: "未封存",
        statusFailed: "失敗",
        untitled: "未命名工作階段",
        archive: "封存",
        archiving: "封存中…",
        restore: "還原",
        restoring: "還原中…",
        loadFailed: "無法載入歷史工人工作階段",
        refreshFailed: "列表重新整理失敗",
        actionFailed: "操作失敗",
        unsupported: "目前 Core 版本尚不支援整理歷史工人工作階段",
        dismissNotice: "關閉提示",
        justNow: "剛剛",
        minutesAgoFormat: "{minutes} 分鐘前",
        hoursAgoFormat: "{hours} 小時前",
        daysAgoFormat: "{days} 天前",
        selectItemFormat: "選取 {title}",
        selectedCountFormat: "已選 {selected} / {total}",
        totalCountFormat: "共 {total} 項",
        archiveCountFormat: "封存 ({count})",
        restoreCountFormat: "還原 ({count})",
        archivedAllFormat: "已封存 {count} 項",
        restoredAllFormat: "已還原 {count} 項",
        archivedPartialFormat: "已封存 {succeeded} 項，{failed} 項失敗",
        restoredPartialFormat: "已還原 {succeeded} 項，{failed} 項失敗",
        archiveFailedCountFormat: "封存失敗（{count} 項）",
        restoreFailedCountFormat: "還原失敗（{count} 項）"
    )

    public static let en = CliWorkerHistoryLabels(
        entry: "Organize historical worker sessions",
        title: "Organize historical worker sessions",
        close: "Close",
        done: "Done",
        refresh: "Refresh",
        retry: "Retry",
        loading: "Loading…",
        empty: "No historical worker sessions to organize",
        emptyUnarchived: "No unarchived worker sessions",
        emptyArchived: "No archived worker sessions",
        filterLabel: "Filter worker sessions",
        filterAll: "All",
        filterUnarchived: "Active",
        filterArchived: "Archived",
        selectAll: "Select all",
        statusArchived: "Archived",
        statusUnarchived: "Unarchived",
        statusFailed: "Failed",
        untitled: "Untitled session",
        archive: "Archive",
        archiving: "Archiving…",
        restore: "Restore",
        restoring: "Restoring…",
        loadFailed: "Could not load historical worker sessions",
        refreshFailed: "List refresh failed",
        actionFailed: "Operation failed",
        unsupported: "This Core version does not support organizing historical worker sessions yet",
        dismissNotice: "Dismiss notice",
        justNow: "Just now",
        minutesAgoFormat: "{minutes}m ago",
        hoursAgoFormat: "{hours}h ago",
        daysAgoFormat: "{days}d ago",
        selectItemFormat: "Select {title}",
        selectedCountFormat: "{selected} / {total} selected",
        totalCountFormat: "{total} sessions",
        archiveCountFormat: "Archive ({count})",
        restoreCountFormat: "Restore ({count})",
        archivedAllFormat: "Archived {count}",
        restoredAllFormat: "Restored {count}",
        archivedPartialFormat: "Archived {succeeded}, {failed} failed",
        restoredPartialFormat: "Restored {succeeded}, {failed} failed",
        archiveFailedCountFormat: "Archive failed ({count})",
        restoreFailedCountFormat: "Restore failed ({count})"
    )
}
