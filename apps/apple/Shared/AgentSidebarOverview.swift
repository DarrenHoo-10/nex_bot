import CoreText
import NexClientKit
import SwiftUI
#if os(macOS)
import AppKit
#else
import UIKit
#endif

// Shared v3 ("Layout D") sidebar presentation primitives for iPhone, iPad, and macOS:
// - `OverviewTrailingFlowLayout`: places child-count + relative time at the right end of the last line when it fits,
//   wrapping cleanly onto a right-aligned line below when tight or under Accessibility Dynamic Type (zero overlap).
// - `OverviewBriefText`: renders `LayoutDBrief` semantically (open orange dot, done muted, error danger, active team items).
// - `AgentSessionOverviewCard`: zero-fetch overview card for iOS contextMenu preview and macOS 400ms hover panel.
// - `AgentOverviewHelpers`: bridges list state into `CliSessionOverview.resolveLayoutDBrief` and `buildHoverCardModel`.
// - `MacHoverCardController` / `MacOverviewHoverModifier`: single-row isolated 400ms hover card on macOS.

enum OverviewRowVariant: Equatable {
    case now
    case `default`
    case compact
}

/// Progress header displayed below the title on "现在" rows and forwarded into `CliSessionOverview.buildHoverCardModel`.
struct OverviewRowProgress: Equatable {
    enum Tone: Equatable {
        case waiting
        case failed
        case running
        case done
        case bot
        case muted
        case paused
        case offline

        var color: Color {
            switch self {
            case .waiting, .paused: Theme.approval
            case .failed: Theme.danger
            case .running: Theme.success
            case .done: Theme.attentionDone
            case .bot: Theme.nexAgentInk
            case .muted, .offline: Theme.nexAgentMuted
            }
        }
    }

    var tone: Tone?
    var statusLabel: String?
    var separator: MainRowProgressSeparator?
    var text: String?
    var showDoneDot: Bool = false

    var hasVisibleProgress: Bool {
        (statusLabel?.isEmpty == false) || (text?.isEmpty == false)
    }

    var mainRowProgress: MainRowProgress {
        MainRowProgress(statusLabel: statusLabel, separator: separator, text: text)
    }
}

enum AgentOverviewHelpers {
    private static func formatTeamCompletion(done: Int, total: Int) -> String? {
        guard total > 0 else { return nil }
        if total == 1 && done == 0 { return nil }
        return "已完成 \(done)/\(total)"
    }

    private static func stripErrorPrefix(_ text: String) -> String {
        text.replacingOccurrences(of: #"^(?:出错了|出错|错误)[：:]\s*"#, with: "", options: .regularExpression)
            .trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// Computes prioritized progress for a main row ("现在" progress line & hover card "当前进展").
    static func resolveProgress(
        session: CliSession,
        title: String,
        tone: CliTone,
        waiting: Bool,
        asked: Int,
        waitingLine: String? = nil,
        hasChildWaiting: Bool = false,
        attention: CliAttentionView? = nil,
        activeRun: CliTeamRunView? = nil,
        teamCounts: (working: Int, waiting: Int)? = nil
    ) -> OverviewRowProgress {
        let visibleWorkers = activeRun?.workers.filter(\.isVisible) ?? []
        let teamDone = visibleWorkers.filter { $0.status == .reported }.count
        let teamTotal = visibleWorkers.count

        // 1. Waiting / needs user action
        if attention?.phase == .decide && !waiting && !hasChildWaiting {
            let q = CliSessionOverview.safeSidebarSummary(attention?.dispatch?.question)
                ?? CliSessionOverview.safeSidebarSummary(attention?.mobilePreview)
            return OverviewRowProgress(tone: .waiting, statusLabel: "待你决定", separator: q == nil ? nil : .colon, text: q)
        }
        if waiting || hasChildWaiting || attention?.phase == .needsYou {
            if let waitingLine, let f = CliSessionOverview.formatWaitingProgressLine(waitingLine, asked: asked) {
                return OverviewRowProgress(tone: .waiting, statusLabel: f.label, separator: f.separator, text: f.text)
            }
            if let activeRun, let counts = teamCounts, counts.waiting > 0 && !waiting {
                var parts: [String] = []
                if activeRun.status == .paused {
                    parts.append("协作已暂停")
                } else if counts.working > 0 {
                    parts.append("\(counts.working) 个 Agent 工作中")
                }
                if let completion = formatTeamCompletion(done: teamDone, total: teamTotal) {
                    parts.append(completion)
                }
                let extra = parts.isEmpty
                    ? CliSessionOverview.safeSidebarSummary(attention?.workerCards.first?.preview)
                    : parts.joined(separator: " · ")
                return OverviewRowProgress(
                    tone: .waiting,
                    statusLabel: "\(counts.waiting) 项待处理",
                    separator: extra == nil ? nil : .dot,
                    text: extra
                )
            }
            if let cleanWaitingFor = CliSessionOverview.safeSidebarSummary(session.waitingFor) {
                if asked <= 1 && cleanWaitingFor.range(of: #"^(?:等待|等你|需要你)"#, options: .regularExpression) != nil {
                    return OverviewRowProgress(tone: .waiting, statusLabel: cleanWaitingFor)
                }
                return OverviewRowProgress(
                    tone: .waiting,
                    statusLabel: asked > 1 ? "等你处理 \(asked)" : "等你处理",
                    separator: .colon,
                    text: cleanWaitingFor
                )
            }
            let preview = CliSessionOverview.safeSidebarSummary(attention?.workerCards.first?.preview)
                ?? CliSessionOverview.safeSidebarSummary(attention?.mobilePreview)
            return OverviewRowProgress(
                tone: .waiting,
                statusLabel: asked > 1 ? "等你处理 \(asked)" : "等你处理",
                separator: preview == nil ? nil : .colon,
                text: preview
            )
        }
        if attention?.phase == .asked {
            let q = CliSessionOverview.safeSidebarSummary(attention?.mobilePreview)
                ?? CliSessionOverview.safeSidebarSummary(session.lastSummary)
            return OverviewRowProgress(tone: .done, statusLabel: "在问你", separator: q == nil ? nil : .colon, text: q)
        }

        // 2. Error
        if attention?.phase == .error {
            let friendly = attention?.error.flatMap { CliTranscript.modelFailureReason($0) }
            let clean = friendly
                ?? CliSessionOverview.safeSidebarSummary(attention?.error)
                ?? CliSessionOverview.safeSidebarSummary(attention?.mobilePreview)
                ?? CliSessionOverview.safeSidebarSummary(session.lastSummary)
            let body = clean.map(stripErrorPrefix) ?? ""
            return OverviewRowProgress(
                tone: .failed,
                statusLabel: "出错",
                separator: .colon,
                text: body.isEmpty ? "上一轮执行出错" : body
            )
        }

        // 3. Active collaboration team
        if let activeRun, activeRun.status.isLive, let counts = teamCounts, counts.working > 0 || activeRun.status == .paused {
            let doneText = formatTeamCompletion(done: teamDone, total: teamTotal)
            if activeRun.status == .paused {
                return OverviewRowProgress(
                    tone: .paused,
                    statusLabel: "协作已暂停",
                    separator: doneText == nil ? nil : .dot,
                    text: doneText
                )
            }
            return OverviewRowProgress(
                tone: .running,
                statusLabel: "\(counts.working) 个 Agent 工作中",
                separator: doneText == nil ? nil : .dot,
                text: doneText
            )
        }
        if let mobileTeam = attention?.mobileTeam, mobileTeam.total > 0, (tone == .running || attention?.phase == .working) {
            let activeCount = max(1, mobileTeam.total - mobileTeam.done)
            let doneText = formatTeamCompletion(done: mobileTeam.done, total: mobileTeam.total)
            return OverviewRowProgress(
                tone: .running,
                statusLabel: "\(activeCount) 个 Agent 工作中",
                separator: doneText == nil ? nil : .dot,
                text: doneText
            )
        }

        // 4. Running / dispatched
        if attention?.phase == .dispatched {
            let count = attention?.dispatch?.reworkCount ?? 0
            let detail = CliSessionOverview.safeSidebarSummary(attention?.mobilePreview)
                ?? CliSessionOverview.safeSidebarSummary(attention?.dispatch?.title)
                ?? CliSessionOverview.safeSidebarSummary(session.lastSummary)
            let dedup = detail == title ? nil : detail
            return OverviewRowProgress(
                tone: .bot,
                statusLabel: count > 0 ? "续派 \(count) 次" : "派活中",
                separator: dedup == nil ? nil : .dot,
                text: dedup
            )
        }
        if tone == .running || attention?.phase == .working {
            let activity = CliSessionOverview.safeSidebarSummary(attention?.mobilePreview)
                ?? CliSessionOverview.safeSidebarSummary(session.lastSummary)
            let dedup = activity == title ? nil : activity
            return OverviewRowProgress(
                tone: .running,
                statusLabel: "运行中",
                separator: dedup == nil ? nil : .dot,
                text: dedup
            )
        }

        // 5. Rest (ended dispatch, unread done, offline, idle)
        if attention?.phase == .completed || attention?.phase == .reviewing {
            return OverviewRowProgress(tone: .done, statusLabel: "已完成")
        }
        if attention?.phase == .failed {
            return OverviewRowProgress(tone: .failed, statusLabel: "失败")
        }
        if attention?.phase == .cancelled {
            return OverviewRowProgress(tone: .muted, statusLabel: "已取消")
        }
        if attention?.phase == .done {
            return OverviewRowProgress(showDoneDot: true)
        }
        if tone == .offline {
            return OverviewRowProgress(tone: .offline, statusLabel: "电脑离线")
        }
        return OverviewRowProgress()
    }

    /// Resolves device tag (only in all-devices mode when > 1 device exists) and offline tag for a row.
    static func resolvePlace(
        session: CliSession,
        device: CliDevice?,
        deviceDisplayName: String? = nil,
        showDevice: Bool,
        allowRepoFallback: Bool = false,
        projectOverride: String? = nil
    ) -> MainRowPlace {
        let project = projectOverride
            ?? CliSessionOverview.fallbackProjectName(for: session, allowRepoFallback: allowRepoFallback)
            ?? ""
        let deviceLabel: String? = showDevice ? {
            if let device {
                let name = deviceDisplayName ?? device.name
                return device.online ? name : "\(name) · \(device.wakeable ? "休眠" : "离线")"
            }
            if let name = deviceDisplayName, !name.isEmpty {
                return session.online ? name : "\(name) · 离线"
            }
            return nil
        }() : nil
        let offlineTag: String? = (!showDevice && !session.online)
            ? (device?.wakeable == true ? "休眠" : "离线")
            : nil
        return MainRowPlace(project: project, device: deviceLabel, offlineTag: offlineTag)
    }

    /// Builds a zero-fetch `HoverCardModel` from already-loaded sidebar list data via `CliSessionOverview.buildHoverCardModel`.
    @MainActor
    static func buildHoverCard(
        model: CliAgentsModel,
        session: CliSession,
        title: String,
        sessionsByKey: [CliSessionKey: CliSession],
        titlesByKey: [CliSessionKey: String],
        parentByKey: [CliSessionKey: CliSessionKey] = [:],
        pending: [CliSessionKey: Int],
        showDevice: Bool,
        isNowSection: Bool,
        allowRepoFallback: Bool = false,
        waitingLine: String? = nil,
        precomputedWaitingLine: Bool = false,
        childWaiting: Bool = false
    ) -> HoverCardModel {
        let asked = pending[session.key] ?? 0
        let shown = CliSessions.asked(session, pending: asked)
        let baseTone = model.teamIndex.directoryTone(for: shown)
        let binding = model.teamIndex.workerBySession[session.key]
        let workerState: CliTeamWorkerStatus? = binding.flatMap { b in
            if b.isActiveRun && b.worker.pendingRequest != nil { return .waiting }
            return (b.isActiveRun || !b.worker.status.isLive) ? b.worker.status : nil
        }
        let waiting = asked > 0 || baseTone == .waiting || workerState == .waiting
        let effectiveTone: CliTone = waiting ? .waiting
            : (baseTone == .running || (binding != nil && workerState == .starting && session.online)) ? .running
            : baseTone
        let attentionView = model.attention(for: session.key)
        let activeRun = model.teamIndex.activeRunByLead[session.key]
        let teamCounts = activeRun.map { _ in
            model.teamIndex.activeWorkingWorkers(for: session.key, sessionsByKey: sessionsByKey, pending: pending)
        }
        let teamWorkers = activeRun?.workers.filter(\.isVisible)
        let hasChildWaiting = childWaiting || (teamCounts?.waiting ?? 0) > 0
        let resolvedWaiting: String? = precomputedWaitingLine
            ? waitingLine
            : (waitingLine ?? model.resolvedWaitingLine(
                for: session.key,
                sessionsByKey: sessionsByKey,
                parentByKey: parentByKey
            ))
        let progress = resolveProgress(
            session: session,
            title: title,
            tone: effectiveTone,
            waiting: waiting,
            asked: asked,
            waitingLine: resolvedWaiting,
            hasChildWaiting: hasChildWaiting,
            attention: attentionView,
            activeRun: activeRun,
            teamCounts: teamCounts
        )
        let place = resolvePlace(
            session: session,
            device: model.device(session.deviceId),
            deviceDisplayName: model.deviceDisplayName(for: session.deviceId),
            showDevice: showDevice,
            allowRepoFallback: allowRepoFallback
        )
        let timeText: String? = session.lastActivityAt > 1_000_000_000_000
            ? CliBoard.relativeTime(session.lastActivityAt, now: model.now)
            : nil
        let childSessions: [HoverCardChildSession] = sessionsByKey.values
            .filter { candidate in
                guard candidate.key != session.key else { return false }
                if let childBinding = model.teamIndex.workerBySession[candidate.key],
                   !childBinding.inPrimaryGroup && !childBinding.isActiveRun {
                    return false
                }
                let parent = model.teamIndex.workerBySession[candidate.key]?.run.leadKey ?? model.parentKey(of: candidate)
                return parent == session.key
            }
            .sorted { $0.lastActivityAt > $1.lastActivityAt }
            .map { child in
                HoverCardChildSession(
                    key: child.key,
                    title: titlesByKey[child.key] ?? model.displayTitle(for: child),
                    state: child.state
                )
            }

        return CliSessionOverview.buildHoverCardModel(
            session: session,
            title: title,
            place: place,
            timeText: timeText,
            progress: progress.hasVisibleProgress ? progress.mainRowProgress : nil,
            waitingLine: resolvedWaiting,
            attention: attentionView,
            teamWorkers: teamWorkers,
            childSessions: childSessions.isEmpty ? nil : childSessions,
            useActiveWorkerBrief: isNowSection,
            sessionsByKey: sessionsByKey,
            pending: pending
        )
    }
}

// MARK: - Container Width Environment & Precomputed Trailing Meta Metrics

private struct OverviewRowWidthKey: EnvironmentKey {
    static let defaultValue: CGFloat = 0
}

extension EnvironmentValues {
    /// Available horizontal width of an overview row, measured once at the list container
    /// and adjusted by section-level horizontal insets so row heights settle on the first frame.
    var overviewRowWidth: CGFloat {
        get { self[OverviewRowWidthKey.self] }
        set { self[OverviewRowWidthKey.self] = newValue }
    }
}

private struct OverviewRowWidthInsetModifier: ViewModifier {
    @Environment(\.overviewRowWidth) private var width
    let horizontalInset: CGFloat

    func body(content: Content) -> some View {
        content.environment(\.overviewRowWidth, max(0, width - horizontalInset))
    }
}

extension View {
    func overviewRowWidthInset(_ totalHorizontalInset: CGFloat) -> some View {
        modifier(OverviewRowWidthInsetModifier(horizontalInset: totalHorizontalInset))
    }
}

/// Precomputes rendered widths for trailing metadata (optional device tag, child-count badge, relative time)
/// and leading dot prefixes using the exact same `AppFonts` typography as SwiftUI views so rows never rely
/// on post-layout geometry feedback passes.
@MainActor
enum OverviewTrailingMetaMetrics {
    private static func monospacedDigitFont(from base: CTFont) -> CTFont {
        let featureSettings: [[CFString: Any]] = [[
            kCTFontFeatureTypeIdentifierKey: kNumberSpacingType,
            kCTFontFeatureSelectorIdentifierKey: kMonospacedNumbersSelector,
        ]]
        let descriptor = CTFontDescriptorCreateCopyWithAttributes(
            CTFontCopyFontDescriptor(base),
            [kCTFontFeatureSettingsAttribute: featureSettings] as CFDictionary
        )
        return CTFontCreateWithFontDescriptor(descriptor, CTFontGetSize(base), nil)
    }

    static func measureText(
        _ text: String,
        size: CGFloat,
        weight: Font.Weight = .regular,
        monospacedDigits: Bool = false
    ) -> CGFloat {
        guard !text.isEmpty else { return 0 }
        let clampedSize = max(size, AppFonts.minimumSize)
        let baseFont = AppFonts.platformFont(clampedSize, weight: weight) as CTFont
        let baseWidth = CliSessionOverview.measureCoreTextWidth(text, font: baseFont, safetyMargin: 0)
        guard monospacedDigits else { return CGFloat(baseWidth) }
        let monoFont = monospacedDigitFont(from: baseFont)
        let monoWidth = CliSessionOverview.measureCoreTextWidth(text, font: monoFont, safetyMargin: 0)
        return CGFloat(max(baseWidth, monoWidth))
    }

    /// Standalone leading status dot diameter (6pt) and trailing gap (5pt), matching web `.na-d-open-dot`.
    static let leadingDotSize: CGFloat = 6
    static let leadingDotSpacing: CGFloat = 5
    static let leadingDotPrefixWidth: CGFloat = leadingDotSize + leadingDotSpacing

    /// Exact width of the standalone leading dot view + trailing gap used on `.open` and unread `.done` briefs.
    static func dotPrefixWidth(fontSize: CGFloat) -> CGFloat {
        leadingDotPrefixWidth
    }

    /// Natural single-line typographic height of `AppFonts.platformFont` covering both CJK and Latin glyphs.
    static func naturalLineHeight(fontSize: CGFloat, weight: Font.Weight = .regular) -> CGFloat {
        let clampedSize = max(fontSize, AppFonts.minimumSize)
        let font = AppFonts.platformFont(clampedSize, weight: weight) as CTFont
        var ascent: CGFloat = 0
        var descent: CGFloat = 0
        var leading: CGFloat = 0
        let attr = NSAttributedString(
            string: "中Ag",
            attributes: [kCTFontAttributeName as NSAttributedString.Key: font]
        )
        let line = CTLineCreateWithAttributedString(attr)
        _ = CTLineGetTypographicBounds(line, &ascent, &descent, &leading)
        return ceil(ascent + descent + leading)
    }

    /// Fixed line height for two-line overview briefs so lines with and without trailing child-count badges
    /// share identical vertical rhythm (matching web desktop 17px@12px and mobile 18px@13px) while scaling
    /// safely with Dynamic Type so large text is never clipped.
    static func fixedBriefLineHeight(for fontSize: CGFloat) -> CGFloat {
        let clampedSize = max(fontSize, AppFonts.minimumSize)
        let natural = naturalLineHeight(fontSize: clampedSize)
        #if os(macOS)
        let target = ceil(clampedSize * (17.0 / 12.0))
        #else
        let target = ceil(clampedSize * (18.0 / 13.0))
        #endif
        return max(target, natural)
    }

    #if os(macOS)
    static func macWidth(
        inlineDevice: String?,
        hasChildren: Bool,
        childCount: Int,
        timeText: String
    ) -> CGFloat {
        var total: CGFloat = 0
        var parts = 0
        if let inlineDevice, !inlineDevice.isEmpty {
            total += min(78, measureText(inlineDevice, size: 11, weight: .regular))
            parts += 1
        }
        if hasChildren {
            // `sidebarCount` uses `Theme.font(11.5, weight: .medium).monospacedDigit()`, `.padding(.horizontal, 5)` (+10),
            // and `branchButton` enforces `.frame(minWidth: 22)`.
            let textW = measureText("\(childCount)", size: 11.5, weight: .medium, monospacedDigits: true)
            total += max(22, textW + 10)
            parts += 1
        }
        if !timeText.isEmpty {
            total += measureText(timeText, size: 11.5, weight: .regular, monospacedDigits: true)
            parts += 1
        }
        guard parts > 0 else { return 0 }
        let spacing: CGFloat = CGFloat(parts - 1) * 5
        return total + spacing + 2
    }
    #endif

    #if os(iOS)
    static func phoneMaxInlineDeviceWidth(scale: CGFloat) -> CGFloat {
        78 * min(scale, 1.35)
    }

    static func phoneWidth(
        inlineDevice: String?,
        hasChildren: Bool,
        childCount: Int,
        timeText: String,
        scale: CGFloat
    ) -> CGFloat {
        let metaSize = 12 * min(scale, 1.35)
        let maxInlineDeviceWidth = phoneMaxInlineDeviceWidth(scale: scale)
        var total: CGFloat = 0
        var parts = 0
        if let inlineDevice, !inlineDevice.isEmpty {
            total += min(maxInlineDeviceWidth, measureText(inlineDevice, size: metaSize, weight: .regular))
            parts += 1
        }
        if hasChildren {
            let iconPointSize = min(11 * scale, 15)
            let symbolWidth: CGFloat = {
                let config = UIImage.SymbolConfiguration(pointSize: iconPointSize, weight: .medium)
                if let img = UIImage(systemName: "arrow.triangle.branch", withConfiguration: config) {
                    return ceil(img.size.width)
                }
                return ceil(iconPointSize * 1.25)
            }()
            let countWidth = measureText("\(childCount)", size: metaSize, weight: .medium, monospacedDigits: true)
            // HStack(spacing: 3) + .padding(.horizontal, 4)
            total += symbolWidth + 3 + countWidth + 8
            parts += 1
        }
        if !timeText.isEmpty {
            total += measureText(timeText, size: metaSize, weight: .regular, monospacedDigits: true)
            parts += 1
        }
        guard parts > 0 else { return 0 }
        let spacing: CGFloat = CGFloat(parts - 1) * 6
        return total + spacing + 2
    }
    #endif
}

// MARK: - Two-Line Brief Measurement Cache & Inline Trailing Meta Layout

/// Bounded LRU-style main-actor cache for CoreText two-line break calculations so scrolling and redraws
/// reuse computed splits unless text, font size/weight, prefix width, trailing meta width, or row width changes.
@MainActor
final class OverviewTwoLineMeasureCache {
    static let shared = OverviewTwoLineMeasureCache()

    private struct Key: Hashable {
        let text: String
        let fontSizeTenths: Int
        let fontWeightRank: Int
        let prefixTenths: Int
        let widthTenths: Int
        let trailingTenths: Int
        let gapTenths: Int
    }

    private static let maxEntries = 512
    private var entries: [Key: OverviewTwoLineTruncation] = [:]
    private var order: [Key] = []

    private static func weightRank(_ weight: Font.Weight) -> Int {
        switch weight {
        case .ultraLight: 1
        case .thin: 2
        case .light: 3
        case .regular: 4
        case .medium: 5
        case .semibold: 6
        case .bold: 7
        case .heavy: 8
        case .black: 9
        default: 4
        }
    }

    func solve(
        text: String,
        fontSize: CGFloat,
        fontWeight: Font.Weight,
        prefixWidth: CGFloat,
        width: CGFloat,
        trailingWidth: CGFloat,
        gap: CGFloat
    ) -> OverviewTwoLineTruncation {
        let key = Key(
            text: text,
            fontSizeTenths: Int((fontSize * 10).rounded()),
            fontWeightRank: Self.weightRank(fontWeight),
            prefixTenths: Int((max(0, prefixWidth) * 10).rounded()),
            widthTenths: Int((max(0, width) * 10).rounded()),
            trailingTenths: Int((max(0, trailingWidth) * 10).rounded()),
            gapTenths: Int((max(0, gap) * 10).rounded())
        )
        if let hit = entries[key] {
            return hit
        }
        let clampedFontSize = max(fontSize, AppFonts.minimumSize)
        let font = AppFonts.platformFont(clampedFontSize, weight: fontWeight) as CTFont
        let computed = CliSessionOverview.layoutTwoLinesWithCoreText(
            text: text,
            font: font,
            width: Double(width),
            prefixWidth: Double(max(0, prefixWidth)),
            trailingWidth: Double(max(0, trailingWidth)),
            gap: Double(max(0, gap))
        )
        if entries.count >= Self.maxEntries {
            let dropCount = Self.maxEntries / 4
            for oldKey in order.prefix(dropCount) {
                entries.removeValue(forKey: oldKey)
            }
            order.removeFirst(min(dropCount, order.count))
        }
        entries[key] = computed
        order.append(key)
        return computed
    }
}

private struct OverviewBriefRun {
    let text: String
    let color: Color
}

private func overviewBriefCanonicalText(_ brief: LayoutDBrief) -> String {
    if let items = brief.items, !items.isEmpty {
        return items.map(\.text).joined(separator: " · ")
    }
    return brief.text
}

private func overviewBriefBaseColor(_ brief: LayoutDBrief) -> Color {
    switch brief.kind {
    case .open: Theme.nexAgentInk
    case .done: Theme.nexAgentMuted
    case .error: Theme.danger
    }
}

private func overviewBriefSliceChars(_ s: String, lo: Int, hi: Int) -> String {
    guard hi > lo, lo >= 0 else { return "" }
    let start = s.index(s.startIndex, offsetBy: min(lo, s.count))
    let end = s.index(s.startIndex, offsetBy: min(hi, s.count))
    return String(s[start..<end])
}

/// Slices a single line of `brief` into color-merged runs so plain briefs (and same-color worker briefs)
/// render as a single `Text(verbatim:)` without SwiftUI `Text + Text` rich-text autospacing.
private func overviewBriefLineRuns(
    brief: LayoutDBrief,
    from startOffset: Int,
    to endOffset: Int,
    appendEllipsis: Bool
) -> [OverviewBriefRun] {
    let baseColor = overviewBriefBaseColor(brief)
    guard endOffset > startOffset else {
        guard appendEllipsis else { return [] }
        return [OverviewBriefRun(text: "…", color: brief.items != nil ? Theme.nexAgentMuted : baseColor)]
    }
    if let items = brief.items, !items.isEmpty {
        var merged: [(text: String, waiting: Bool)] = []
        func appendSegment(_ text: String, waiting: Bool) {
            guard !text.isEmpty else { return }
            if let last = merged.indices.last, merged[last].waiting == waiting {
                merged[last].text += text
            } else {
                merged.append((text, waiting))
            }
        }
        var cursor = 0
        for (index, item) in items.enumerated() {
            if index > 0 {
                let sep = " · "
                let sepLen = sep.count
                let segStart = cursor
                let segEnd = cursor + sepLen
                if segEnd > startOffset && segStart < endOffset {
                    let lo = max(segStart, startOffset) - segStart
                    let hi = min(segEnd, endOffset) - segStart
                    appendSegment(overviewBriefSliceChars(sep, lo: lo, hi: hi), waiting: false)
                }
                cursor = segEnd
            }
            let textLen = item.text.count
            let segStart = cursor
            let segEnd = cursor + textLen
            if segEnd > startOffset && segStart < endOffset {
                let lo = max(segStart, startOffset) - segStart
                let hi = min(segEnd, endOffset) - segStart
                appendSegment(overviewBriefSliceChars(item.text, lo: lo, hi: hi), waiting: item.waiting)
            }
            cursor = segEnd
        }
        if appendEllipsis {
            if let last = merged.indices.last {
                merged[last].text += "…"
            } else {
                merged.append(("…", false))
            }
        }
        return merged.map {
            OverviewBriefRun(text: $0.text, color: $0.waiting ? Theme.approval : Theme.nexAgentMuted)
        }
    }
    let slice = overviewBriefSliceChars(brief.text, lo: startOffset, hi: endOffset)
    return [OverviewBriefRun(text: appendEllipsis ? slice + "…" : slice, color: baseColor)]
}

/// Renders one pre-broken line of brief text without concatenating `Text`s with `+`, avoiding iOS's
/// multi-run CJK/Latin autospacing mismatch against CoreText line-break measurements.
private struct OverviewBriefSingleLineView: View {
    let runs: [OverviewBriefRun]
    let fontSize: CGFloat

    var body: some View {
        if runs.count <= 1 {
            Text(verbatim: runs.first?.text ?? "")
                .font(Theme.font(fontSize))
                .foregroundStyle(runs.first?.color ?? Theme.nexAgentMuted)
                .lineLimit(1)
                .truncationMode(.tail)
        } else {
            HStack(spacing: 0) {
                ForEach(Array(runs.enumerated()), id: \.offset) { idx, run in
                    Text(verbatim: run.text)
                        .font(Theme.font(fontSize))
                        .foregroundStyle(run.color)
                        .lineLimit(1)
                        .truncationMode(.tail)
                        .fixedSize(horizontal: idx < runs.count - 1, vertical: false)
                }
            }
        }
    }
}

/// Standalone 6pt status dot placed beside line 1 text (matching web `.na-d-open-dot`).
private struct OverviewBriefLeadingDot: View {
    let color: Color

    var body: some View {
        Circle()
            .fill(color)
            .frame(
                width: OverviewTrailingMetaMetrics.leadingDotSize,
                height: OverviewTrailingMetaMetrics.leadingDotSize
            )
            .accessibilityHidden(true)
    }
}

/// Renders a two-line overview brief with trailing meta (child count + timestamp + optional device tag)
/// placed at the right end of line 1 (when both fit) or line 2 (truncating line 2 with `"…"` only when
/// overflowing so the row stays at most 2 lines high and matches the web Layout D desktop/phone screenshots).
/// Uses container-provided `availableWidth` and precomputed `trailingWidth` so all three `metaPlacement`
/// layouts resolve to their final height on the very first frame without any post-layout re-measurement.
/// Under Accessibility Dynamic Type (`forceStack == true`), stacks meta cleanly on its own line below.
struct OverviewBriefWithTrailingMeta<MetaView: View>: View {
    let brief: LayoutDBrief
    let fontSize: CGFloat
    let availableWidth: CGFloat
    let trailingWidth: CGFloat
    var showUnreadDot: Bool = false
    var maxLines: Int = 2
    var gap: CGFloat = 8
    var rowSpacing: CGFloat = 3
    var forceStack: Bool = false
    @ViewBuilder let meta: () -> MetaView

    private var leadingDotColor: Color? {
        if showUnreadDot && brief.kind == .done { return Theme.attentionDone }
        if brief.kind == .open { return Theme.approval }
        return nil
    }

    private var dotPrefixWidth: CGFloat {
        leadingDotColor != nil ? OverviewTrailingMetaMetrics.dotPrefixWidth(fontSize: fontSize) : 0
    }

    private var canonicalText: String {
        overviewBriefCanonicalText(brief)
    }

    @ViewBuilder
    private func line1View(endOffset: Int, lineHeight: CGFloat) -> some View {
        let runs = overviewBriefLineRuns(brief: brief, from: 0, to: endOffset, appendEllipsis: false)
        if let dotColor = leadingDotColor {
            HStack(alignment: .center, spacing: OverviewTrailingMetaMetrics.leadingDotSpacing) {
                OverviewBriefLeadingDot(color: dotColor)
                OverviewBriefSingleLineView(runs: runs, fontSize: fontSize)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .frame(maxWidth: .infinity, minHeight: lineHeight, alignment: .leading)
            .allowsHitTesting(false)
        } else {
            OverviewBriefSingleLineView(runs: runs, fontSize: fontSize)
                .frame(maxWidth: .infinity, minHeight: lineHeight, alignment: .leading)
                .allowsHitTesting(false)
        }
    }

    var body: some View {
        if forceStack || maxLines != 2 {
            VStack(alignment: .leading, spacing: rowSpacing) {
                OverviewBriefText(
                    brief: brief,
                    fontSize: fontSize,
                    showUnreadDot: showUnreadDot,
                    lineLimit: maxLines
                )
                .allowsHitTesting(false)
                HStack(spacing: 0) {
                    Spacer(minLength: 0)
                    meta()
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        } else if availableWidth > 0 {
            let text = canonicalText
            let lineHeight = OverviewTrailingMetaMetrics.fixedBriefLineHeight(for: fontSize)
            let layout = OverviewTwoLineMeasureCache.shared.solve(
                text: text,
                fontSize: fontSize,
                fontWeight: .regular,
                prefixWidth: dotPrefixWidth,
                width: availableWidth,
                trailingWidth: trailingWidth,
                gap: gap
            )
            Group {
                switch layout.metaPlacement {
                case .inlineLine1:
                    HStack(alignment: .center, spacing: gap) {
                        line1View(endOffset: layout.line1EndOffset, lineHeight: lineHeight)
                        meta()
                    }
                    .frame(minHeight: lineHeight, alignment: .leading)
                case .metaOnlyLine2:
                    VStack(alignment: .leading, spacing: 0) {
                        line1View(endOffset: layout.line1EndOffset, lineHeight: lineHeight)
                        HStack(spacing: 0) {
                            Spacer(minLength: 0)
                            meta()
                        }
                        .frame(minHeight: lineHeight, alignment: .trailing)
                    }
                case .inlineLine2:
                    VStack(alignment: .leading, spacing: 0) {
                        line1View(endOffset: layout.line1EndOffset, lineHeight: lineHeight)
                        HStack(alignment: .center, spacing: gap) {
                            OverviewBriefSingleLineView(
                                runs: overviewBriefLineRuns(
                                    brief: brief,
                                    from: layout.line2StartOffset,
                                    to: layout.line2EndOffset,
                                    appendEllipsis: layout.truncated
                                ),
                                fontSize: fontSize
                            )
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .allowsHitTesting(false)
                            meta()
                        }
                        .frame(minHeight: lineHeight, alignment: .leading)
                    }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        } else {
            // Single-pass SwiftUI Layout fallback when rendered outside a measured list container.
            OverviewTrailingFlowLayout(
                text: canonicalText,
                fontSize: fontSize,
                fontWeight: .regular,
                maxLines: 2,
                prefixWidth: dotPrefixWidth,
                gap: gap,
                rowSpacing: rowSpacing,
                forceStack: false
            ) {
                OverviewBriefText(
                    brief: brief,
                    fontSize: fontSize,
                    showUnreadDot: showUnreadDot,
                    lineLimit: 2
                )
                .allowsHitTesting(false)
                meta()
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

// MARK: - Inline Trailing Flow Layout (Title/Waiting + Right-Aligned Meta)

/// Places trailing metadata (child count + timestamp) on the right end of the last line of `text` when it fits
/// without overlapping or covering text; otherwise drops the metadata onto its own right-aligned line below.
struct OverviewTrailingFlowLayout: Layout {
    let text: String
    let fontSize: CGFloat
    let fontWeight: Font.Weight
    let maxLines: Int
    /// Extra leading width on line 1 (e.g., inline orange dot or unread result dot).
    var prefixWidth: CGFloat = 0
    var gap: CGFloat = 8
    var rowSpacing: CGFloat = 3
    /// Forces stacked layout (used for iOS Accessibility Dynamic Type sizes).
    var forceStack: Bool = false

    struct Cache {
        var inlinePlacement: Bool = false
        var lastLineInline: Bool = false
        var textSize: CGSize = .zero
        var metaSize: CGSize = .zero
    }

    func makeCache(subviews: Subviews) -> Cache { Cache() }

    private func fitsOnLastLine(width: CGFloat, metaWidth: CGFloat) -> Bool {
        guard width > 0, maxLines >= 2, !text.isEmpty else { return false }
        let clampedFontSize = max(fontSize, AppFonts.minimumSize)
        let font = AppFonts.platformFont(clampedFontSize, weight: fontWeight) as CTFont
        let attr = NSAttributedString(
            string: text,
            attributes: [kCTFontAttributeName as NSAttributedString.Key: font]
        )
        let typesetter = CTTypesetterCreateWithAttributedString(attr)
        let totalLen = attr.length
        guard totalLen > 0 else { return false }

        var cursor = 0
        var lineCount = 0
        var lastStart = 0
        var lastLen = 0
        while cursor < totalLen && lineCount < maxLines {
            let lineBudget = max(1.0, Double(width - (lineCount == 0 ? prefixWidth : 0)))
            let count = CTTypesetterSuggestLineBreak(typesetter, cursor, lineBudget)
            if count <= 0 { break }
            lastStart = cursor
            lastLen = count
            cursor += count
            lineCount += 1
        }
        // Only place inline on line 2+ when the text actually wrapped AND did not truncate past `maxLines`.
        guard lineCount >= 2, cursor >= totalLen, lastLen > 0 else { return false }
        let lastLine = CTTypesetterCreateLine(typesetter, CFRange(location: lastStart, length: lastLen))
        let lastWidth = CGFloat(CTLineGetTypographicBounds(lastLine, nil, nil, nil))
        let safetyPad: CGFloat = 8
        return lastWidth + safetyPad + gap + metaWidth <= width
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout Cache) -> CGSize {
        guard subviews.count == 2 else {
            return subviews.first?.sizeThatFits(proposal) ?? .zero
        }
        let textView = subviews[0]
        let metaView = subviews[1]
        let metaSize = metaView.sizeThatFits(.unspecified)
        cache.metaSize = metaSize

        guard let proposedWidth = proposal.width, proposedWidth.isFinite, proposedWidth > 0 else {
            let textSize = textView.sizeThatFits(.unspecified)
            cache.textSize = textSize
            cache.inlinePlacement = !forceStack
            cache.lastLineInline = false
            if forceStack {
                return CGSize(width: max(textSize.width, metaSize.width), height: textSize.height + rowSpacing + metaSize.height)
            }
            return CGSize(width: textSize.width + gap + metaSize.width, height: max(textSize.height, metaSize.height))
        }

        if forceStack {
            let textSize = textView.sizeThatFits(ProposedViewSize(width: proposedWidth, height: nil))
            cache.textSize = textSize
            cache.inlinePlacement = false
            cache.lastLineInline = false
            return CGSize(width: proposedWidth, height: textSize.height + rowSpacing + metaSize.height)
        }

        let idealTextSize = textView.sizeThatFits(.unspecified)
        if idealTextSize.width + gap + metaSize.width <= proposedWidth {
            cache.textSize = idealTextSize
            cache.inlinePlacement = true
            cache.lastLineInline = false
            return CGSize(width: proposedWidth, height: max(idealTextSize.height, metaSize.height))
        }

        let wrappedTextSize = textView.sizeThatFits(ProposedViewSize(width: proposedWidth, height: nil))
        cache.textSize = wrappedTextSize
        if fitsOnLastLine(width: proposedWidth, metaWidth: metaSize.width) {
            cache.inlinePlacement = false
            cache.lastLineInline = true
            return CGSize(width: proposedWidth, height: max(wrappedTextSize.height, metaSize.height))
        }

        cache.inlinePlacement = false
        cache.lastLineInline = false
        return CGSize(width: proposedWidth, height: wrappedTextSize.height + rowSpacing + metaSize.height)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout Cache) {
        guard subviews.count == 2 else {
            subviews.first?.place(at: bounds.origin, proposal: proposal)
            return
        }
        let textView = subviews[0]
        let metaView = subviews[1]
        let metaSize = cache.metaSize

        if cache.inlinePlacement {
            let textWidth = max(0, bounds.width - metaSize.width - gap)
            let textY = bounds.minY + max(0, (bounds.height - cache.textSize.height) / 2)
            let metaY = bounds.minY + max(0, (bounds.height - metaSize.height) / 2)
            textView.place(
                at: CGPoint(x: bounds.minX, y: textY),
                anchor: .topLeading,
                proposal: ProposedViewSize(width: textWidth, height: cache.textSize.height)
            )
            metaView.place(
                at: CGPoint(x: bounds.maxX - metaSize.width, y: metaY),
                anchor: .topLeading,
                proposal: ProposedViewSize(metaSize)
            )
        } else if cache.lastLineInline {
            textView.place(
                at: bounds.origin,
                anchor: .topLeading,
                proposal: ProposedViewSize(width: bounds.width, height: cache.textSize.height)
            )
            let metaY = bounds.maxY - metaSize.height
            metaView.place(
                at: CGPoint(x: bounds.maxX - metaSize.width, y: metaY),
                anchor: .topLeading,
                proposal: ProposedViewSize(metaSize)
            )
        } else {
            textView.place(
                at: bounds.origin,
                anchor: .topLeading,
                proposal: ProposedViewSize(width: bounds.width, height: cache.textSize.height)
            )
            metaView.place(
                at: CGPoint(x: bounds.maxX - metaSize.width, y: bounds.minY + cache.textSize.height + rowSpacing),
                anchor: .topLeading,
                proposal: ProposedViewSize(metaSize)
            )
        }
    }
}

// MARK: - Semantic Brief & Progress Views

/// Renders a `LayoutDBrief` with semantic coloring:
/// - active team worker items (`brief.items`): waiting items in `Theme.approval`, working items in `Theme.muted`, joined by ` · `.
/// - `.open`: standalone 6pt orange dot (`Theme.approval`) + `Theme.ink`.
/// - `.done`: `Theme.muted` (with optional standalone 6pt blue dot when unread).
/// - `.error`: `Theme.danger`.
struct OverviewBriefText: View {
    let brief: LayoutDBrief
    let fontSize: CGFloat
    var showUnreadDot: Bool = false
    var availableWidth: CGFloat = 0
    var lineLimit: Int = 2

    private var leadingDotColor: Color? {
        if showUnreadDot && brief.kind == .done { return Theme.attentionDone }
        if brief.kind == .open { return Theme.approval }
        return nil
    }

    private var dotPrefixWidth: CGFloat {
        leadingDotColor != nil ? OverviewTrailingMetaMetrics.dotPrefixWidth(fontSize: fontSize) : 0
    }

    private var baseColor: Color {
        overviewBriefBaseColor(brief)
    }

    private var wrappedText: Text {
        if let items = brief.items, !items.isEmpty {
            let hasMixedColors = items.contains(where: \.waiting)
            if !hasMixedColors {
                return Text(verbatim: overviewBriefCanonicalText(brief)).foregroundStyle(Theme.nexAgentMuted)
            }
            var result = Text("")
            for (index, item) in items.enumerated() {
                if index > 0 {
                    result = result + Text(" · ").foregroundStyle(Theme.nexAgentMuted)
                }
                result = result + Text(verbatim: item.text)
                    .foregroundStyle(item.waiting ? Theme.approval : Theme.nexAgentMuted)
            }
            return result
        }
        return Text(verbatim: brief.text).foregroundStyle(baseColor)
    }

    @ViewBuilder
    private func line1View(endOffset: Int, lineHeight: CGFloat) -> some View {
        let runs = overviewBriefLineRuns(brief: brief, from: 0, to: endOffset, appendEllipsis: false)
        if let dotColor = leadingDotColor {
            HStack(alignment: .center, spacing: OverviewTrailingMetaMetrics.leadingDotSpacing) {
                OverviewBriefLeadingDot(color: dotColor)
                OverviewBriefSingleLineView(runs: runs, fontSize: fontSize)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .frame(maxWidth: .infinity, minHeight: lineHeight, alignment: .leading)
        } else {
            OverviewBriefSingleLineView(runs: runs, fontSize: fontSize)
                .frame(maxWidth: .infinity, minHeight: lineHeight, alignment: .leading)
        }
    }

    var body: some View {
        let lineHeight = OverviewTrailingMetaMetrics.fixedBriefLineHeight(for: fontSize)
        if availableWidth > 0 && lineLimit == 2 {
            let text = overviewBriefCanonicalText(brief)
            let layout = OverviewTwoLineMeasureCache.shared.solve(
                text: text,
                fontSize: fontSize,
                fontWeight: .regular,
                prefixWidth: dotPrefixWidth,
                width: availableWidth,
                trailingWidth: 0,
                gap: 0
            )
            VStack(alignment: .leading, spacing: 0) {
                line1View(endOffset: layout.line1EndOffset, lineHeight: lineHeight)
                if layout.line2 != nil {
                    OverviewBriefSingleLineView(
                        runs: overviewBriefLineRuns(
                            brief: brief,
                            from: layout.line2StartOffset,
                            to: layout.line2EndOffset,
                            appendEllipsis: layout.truncated
                        ),
                        fontSize: fontSize
                    )
                    .frame(maxWidth: .infinity, minHeight: lineHeight, alignment: .leading)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        } else {
            let natural = OverviewTrailingMetaMetrics.naturalLineHeight(fontSize: fontSize)
            let extraSpacing = max(0, lineHeight - natural)
            let textBlock = wrappedText
                .font(Theme.font(fontSize))
                .lineSpacing(extraSpacing)
                .lineLimit(lineLimit)
                .multilineTextAlignment(.leading)
                .fixedSize(horizontal: false, vertical: true)
            if let dotColor = leadingDotColor {
                HStack(alignment: .top, spacing: OverviewTrailingMetaMetrics.leadingDotSpacing) {
                    OverviewBriefLeadingDot(color: dotColor)
                        .padding(.top, max(0, (natural - OverviewTrailingMetaMetrics.leadingDotSize) / 2))
                    textBlock
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            } else {
                textBlock
            }
        }
    }
}

/// Renders the progress line under the title on "现在" rows.
struct OverviewProgressText: View {
    let progress: OverviewRowProgress
    let fontSize: CGFloat
    var lineLimit: Int = 2

    private var composedText: Text {
        var result = Text("")
        let labelColor = progress.tone?.color ?? Theme.nexAgentMuted
        let textColor: Color = switch progress.tone {
        case .waiting: Theme.approval
        case .failed: Theme.danger
        default: Theme.nexAgentMuted
        }
        if let label = progress.statusLabel, !label.isEmpty {
            result = result + Text(verbatim: label)
                .font(Theme.font(fontSize, weight: .medium))
                .foregroundStyle(labelColor)
            if let text = progress.text, !text.isEmpty {
                if progress.separator == .colon {
                    result = result + Text("：").foregroundStyle(labelColor)
                } else {
                    result = result + Text(" · ").foregroundStyle(Theme.nexAgentMuted)
                }
            }
        }
        if let text = progress.text, !text.isEmpty {
            result = result + Text(verbatim: text)
                .font(Theme.font(fontSize))
                .foregroundStyle(textColor)
        }
        return result
    }

    var body: some View {
        composedText
            .lineLimit(lineLimit)
            .multilineTextAlignment(.leading)
            .fixedSize(horizontal: false, vertical: true)
    }
}

// MARK: - Shared Overview Card (iOS Long-Press Preview & macOS Hover Card)

/// Read-only overview card rendered from `HoverCardModel` (zero network requests).
struct AgentSessionOverviewCard: View {
    let model: HoverCardModel
    var isFloatingPanel: Bool = false

    private func subtaskColor(_ tone: HoverCardSubtaskTone) -> Color {
        switch tone {
        case .running: Theme.success
        case .waiting: Theme.approval
        case .reported: Theme.nexAgentAccent
        case .failed: Theme.danger
        case .muted: Theme.nexAgentMuted
        }
    }

    private var composedDoingBrief: Text? {
        if let items = model.doingBriefItems, !items.isEmpty {
            var out = Text("")
            for (idx, item) in items.enumerated() {
                if idx > 0 {
                    out = out + Text(" · ").foregroundStyle(Theme.nexAgentMuted)
                }
                out = out + Text(verbatim: item.text)
                    .foregroundStyle(item.waiting ? Theme.approval : Theme.nexAgentMuted)
            }
            return out
        }
        if let brief = model.doingBrief, !brief.isEmpty {
            return Text(verbatim: brief).foregroundStyle(Theme.nexAgentMuted)
        }
        return nil
    }

    var body: some View {
        let metaParts: [String] = [
            agentName(model.engine),
            model.project,
            model.timeText,
        ].compactMap { $0 }.filter { !$0.isEmpty }

        VStack(alignment: .leading, spacing: 11) {
            VStack(alignment: .leading, spacing: 4) {
                HStack(alignment: .top, spacing: 7) {
                    AgentEngineIcon(engine: model.engine, tone: .idle, size: 18, showStatusDot: false)
                        .padding(.top, 1)
                    Text(verbatim: model.title)
                        .font(Theme.font(13.5, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentInk)
                        .lineLimit(3)
                        .fixedSize(horizontal: false, vertical: true)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                if !metaParts.isEmpty {
                    Text(verbatim: metaParts.joined(separator: " · "))
                        .font(Theme.font(12))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .lineLimit(2)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }

            if model.doing != nil || composedDoingBrief != nil {
                VStack(alignment: .leading, spacing: 3) {
                    Text("当前进展")
                        .font(Theme.font(12, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentMuted)
                    if let doing = model.doing, !doing.isEmpty {
                        Text(verbatim: doing)
                            .font(Theme.font(12.5))
                            .foregroundStyle(Theme.nexAgentInk)
                            .lineLimit(3)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    if let briefText = composedDoingBrief {
                        briefText
                            .font(Theme.font(12))
                            .lineLimit(2)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
            }

            if let remaining = model.remaining, !remaining.isEmpty {
                VStack(alignment: .leading, spacing: 3) {
                    Text("还差什么")
                        .font(Theme.font(12, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentMuted)
                    Text(verbatim: remaining)
                        .font(Theme.font(12.5))
                        .foregroundStyle(Theme.nexAgentInk)
                        .lineLimit(3)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }

            if !model.subtasks.isEmpty {
                VStack(alignment: .leading, spacing: 5) {
                    Text("子任务")
                        .font(Theme.font(12, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentMuted)
                    VStack(alignment: .leading, spacing: 4) {
                        ForEach(model.subtasks) { sub in
                            HStack(spacing: 6) {
                                Circle()
                                    .fill(subtaskColor(sub.tone))
                                    .frame(width: 6, height: 6)
                                    .accessibilityHidden(true)
                                Text(verbatim: sub.title)
                                    .font(Theme.font(12))
                                    .foregroundStyle(Theme.nexAgentInk)
                                    .lineLimit(1)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                Text(verbatim: sub.statusLabel)
                                    .font(Theme.font(12, weight: .medium))
                                    .foregroundStyle(subtaskColor(sub.tone))
                                    .lineLimit(1)
                                    .fixedSize()
                            }
                        }
                    }
                    if model.moreSubtasks > 0 {
                        Text("另有 \(model.moreSubtasks) 个子任务")
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.nexAgentMuted)
                    }
                }
            }
        }
        .multilineTextAlignment(.leading)
        .padding(.horizontal, 14)
        .padding(.vertical, 13)
        .frame(width: isFloatingPanel ? 304 : 320, alignment: .leading)
        .background(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .fill(isFloatingPanel ? Theme.popover : Theme.nexAgentSurface)
        )
        .overlay {
            if isFloatingPanel {
                RoundedRectangle(cornerRadius: 12, style: .continuous)
                    .strokeBorder(Theme.nexAgentBorder, lineWidth: 1)
            }
        }
        .fixedSize(horizontal: false, vertical: true)
        .privacySensitive()
    }
}

// MARK: - macOS Non-Blocking Hover Overview Card (~400ms, Single-Row Isolated)

#if os(macOS)
@MainActor
final class MacHoverCardController {
    static let shared = MacHoverCardController()

    private var panel: NSPanel?
    private var ownerId: UUID?
    private var menuTracking = false
    private var menuObserversInstalled = false
    private var observers: [NSObjectProtocol] = []
    private var eventMonitor: Any?

    private init() {
        installMenuObservers()
    }

    func show(model: HoverCardModel, from anchorView: NSView, ownerId: UUID) {
        guard !menuTracking,
              NSEvent.pressedMouseButtons == 0,
              let window = anchorView.window,
              window.isVisible,
              window.attachedSheet == nil,
              NSApp.isActive else {
            return
        }
        installDismissMonitors()
        self.ownerId = ownerId

        let panel = ensurePanel()
        panel.appearance = window.effectiveAppearance
        let hosting = NSHostingView(rootView: AgentSessionOverviewCard(model: model, isFloatingPanel: true))
        hosting.layoutSubtreeIfNeeded()
        let fitting = hosting.fittingSize
        let width: CGFloat = 304
        let height = max(60, min(fitting.height, 420))
        hosting.frame = CGRect(x: 0, y: 0, width: width, height: height)
        panel.contentView = hosting

        let rectInWindow = anchorView.convert(anchorView.bounds, to: nil)
        let screenRect = window.convertToScreen(rectInWindow)
        let screenFrame = (window.screen ?? NSScreen.main)?.visibleFrame
            ?? NSRect(x: 0, y: 0, width: 1440, height: 900)

        let gap: CGFloat = 10
        let margin: CGFloat = 12
        var x = screenRect.maxX + gap
        if x + width > screenFrame.maxX - margin {
            let flipped = screenRect.minX - width - gap
            x = flipped >= screenFrame.minX + margin
                ? flipped
                : max(screenFrame.minX + margin, screenFrame.maxX - width - margin)
        }
        var y = screenRect.maxY - height
        if y < screenFrame.minY + margin {
            y = screenFrame.minY + margin
        }
        if y + height > screenFrame.maxY - margin {
            y = screenFrame.maxY - margin - height
        }

        panel.setFrame(NSRect(x: round(x), y: round(y), width: width, height: height), display: true)
        if !panel.isVisible {
            panel.orderFront(nil)
        }
    }

    func hide(for ownerId: UUID? = nil) {
        if let ownerId, self.ownerId != ownerId { return }
        self.ownerId = nil
        panel?.orderOut(nil)
        removeDismissMonitors()
    }

    private func ensurePanel() -> NSPanel {
        if let panel { return panel }
        let p = NSPanel(
            contentRect: NSRect(x: 0, y: 0, width: 304, height: 120),
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: true
        )
        p.isOpaque = false
        p.backgroundColor = .clear
        p.hasShadow = true
        p.ignoresMouseEvents = true
        p.hidesOnDeactivate = true
        p.level = .floating
        p.collectionBehavior = [.transient, .ignoresCycle, .fullScreenAuxiliary]
        p.isReleasedWhenClosed = false
        self.panel = p
        return p
    }

    private func installMenuObservers() {
        guard !menuObserversInstalled else { return }
        menuObserversInstalled = true
        let nc = NotificationCenter.default
        nc.addObserver(forName: NSMenu.didBeginTrackingNotification, object: nil, queue: .main) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.menuTracking = true
                self?.hide()
            }
        }
        nc.addObserver(forName: NSMenu.didEndTrackingNotification, object: nil, queue: .main) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.menuTracking = false
            }
        }
    }

    private func installDismissMonitors() {
        if observers.isEmpty {
            let nc = NotificationCenter.default
            let names: [Notification.Name] = [
                NSScrollView.willStartLiveScrollNotification,
                NSWindow.didResignKeyNotification,
            ]
            for name in names {
                let token = nc.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                    Task { @MainActor [weak self] in
                        self?.hide()
                    }
                }
                observers.append(token)
            }
        }
        if eventMonitor == nil {
            eventMonitor = NSEvent.addLocalMonitorForEvents(
                matching: [.leftMouseDown, .rightMouseDown, .otherMouseDown, .scrollWheel]
            ) { [weak self] event in
                Task { @MainActor [weak self] in
                    self?.hide()
                }
                return event
            }
        }
    }

    private func removeDismissMonitors() {
        let nc = NotificationCenter.default
        for token in observers { nc.removeObserver(token) }
        observers.removeAll()
        if let eventMonitor {
            NSEvent.removeMonitor(eventMonitor)
            self.eventMonitor = nil
        }
    }
}

private struct MacHoverAnchorProbe: NSViewRepresentable {
    let onResolve: @MainActor (NSView?) -> Void

    final class ProbeNSView: NSView {
        var onResolve: (@MainActor (NSView?) -> Void)?
        override func hitTest(_ point: NSPoint) -> NSView? { nil }
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            let view: NSView? = window != nil ? self : nil
            let cb = onResolve
            Task { @MainActor in cb?(view) }
        }
    }

    func makeNSView(context: Context) -> ProbeNSView {
        let v = ProbeNSView()
        v.onResolve = onResolve
        return v
    }

    func updateNSView(_ nsView: ProbeNSView, context: Context) {
        nsView.onResolve = onResolve
        if nsView.window != nil {
            onResolve(nsView)
        }
    }
}

/// Keeps hover state and the 400ms timer strictly inside a single row so pointer movement never redraws the list.
struct MacOverviewHoverModifier: ViewModifier {
    let enabled: Bool
    let suppressed: Bool
    let buildModel: @MainActor () -> HoverCardModel?

    @State private var ownerId = UUID()
    @State private var hovering = false
    @State private var anchorView: NSView?

    private struct Trigger: Equatable {
        let active: Bool
    }

    func body(content: Content) -> some View {
        let shouldShow = enabled && !suppressed && hovering
        content
            .background {
                if enabled {
                    MacHoverAnchorProbe { view in
                        if anchorView !== view { anchorView = view }
                    }
                    .allowsHitTesting(false)
                }
            }
            .onHover { inside in
                if hovering != inside { hovering = inside }
                if !inside {
                    MacHoverCardController.shared.hide(for: ownerId)
                }
            }
            .onChange(of: suppressed) { _, isSuppressed in
                if isSuppressed {
                    MacHoverCardController.shared.hide(for: ownerId)
                }
            }
            .onDisappear {
                hovering = false
                MacHoverCardController.shared.hide(for: ownerId)
            }
            .task(id: Trigger(active: shouldShow)) {
                guard shouldShow else {
                    MacHoverCardController.shared.hide(for: ownerId)
                    return
                }
                try? await Task.sleep(for: .milliseconds(400))
                guard !Task.isCancelled, enabled, !suppressed, hovering, let anchorView else { return }
                if let card = buildModel() {
                    MacHoverCardController.shared.show(model: card, from: anchorView, ownerId: ownerId)
                }
            }
    }
}

extension View {
    func macOverviewHover(
        enabled: Bool,
        suppressed: Bool,
        buildModel: @escaping @MainActor () -> HoverCardModel?
    ) -> some View {
        modifier(MacOverviewHoverModifier(enabled: enabled, suppressed: suppressed, buildModel: buildModel))
    }
}

/// Keeps pointer hover state local to a single control (icon menu / child count pill).
private struct MacControlHoverScope<Content: View>: View {
    @ViewBuilder let content: (Bool) -> Content
    @State private var hovering = false

    var body: some View {
        content(hovering)
            .onHover { inside in
                if hovering != inside { hovering = inside }
            }
            .onDisappear {
                if hovering { hovering = false }
            }
    }
}

/// Layout D ("最近") main session row for macOS.
/// Isolates per-row `model.attention(for:)` observation and 400ms hover overview card state.
struct MacOverviewSessionRow<FocusTarget: Hashable, GlideID: Hashable, MenuContent: View>: View {
    @Environment(\.overviewRowWidth) private var rowWidth

    let model: CliAgentsModel
    let session: CliSession
    let title: String
    let groupName: String?
    let variant: OverviewRowVariant
    let muted: Bool
    let showProjectName: Bool
    let allowRepoFallback: Bool
    let showDevice: Bool
    let asked: Int
    let hasChildren: Bool
    let childCount: Int
    let folded: Bool
    let autoOpen: Bool
    let childWaiting: Bool
    let branchWaitingLine: String?
    let isSelected: Bool
    let isArchived: Bool
    let isLaunch: Bool
    let snippet: String?
    let accountName: String?
    let sessionsByKey: [CliSessionKey: CliSession]
    let titlesByKey: [CliSessionKey: String]
    let parentByKey: [CliSessionKey: CliSessionKey]
    let pending: [CliSessionKey: Int]
    let hoverSuppressed: Bool
    let glideId: GlideID
    let focusValue: FocusTarget
    var focusedTarget: FocusState<FocusTarget?>.Binding
    let onToggleBranch: () -> Void
    let onSelectRow: () -> Void
    let onRenameRow: () -> Void
    @ViewBuilder let menuItems: () -> MenuContent

    private func branchButton(waiting: Bool) -> some View {
        MacControlHoverScope { countHovered in
            Button(action: onToggleBranch) {
                Text("\(childCount)")
                    .font(Theme.font(11.5, weight: .medium).monospacedDigit())
                    .foregroundStyle(waiting ? Theme.approval : countHovered ? Theme.ink : Theme.muted)
                    .padding(.horizontal, 5)
                    .frame(minWidth: 22, minHeight: 17)
                    .background(
                        waiting ? Color.clear : countHovered ? Theme.sidebarAccent : Theme.wash,
                        in: RoundedRectangle(cornerRadius: 5, style: .continuous)
                    )
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(autoOpen)
            .help((autoOpen ? "搜索时自动展开" : folded ? "展开 \(childCount) 个子会话" : "收起 \(childCount) 个子会话") + (waiting ? "，有待处理" : ""))
            .accessibilityLabel((autoOpen ? "\(childCount) 个子会话已展开" : folded ? "展开 \(childCount) 个子会话" : "收起 \(childCount) 个子会话") + (waiting ? "，有待处理" : ""))
        }
    }

    @ViewBuilder
    private func iconButton(effectiveTone: CliTone, isError: Bool, halo: Color) -> some View {
        let iconSize: CGFloat = 18
        let buttonSize: CGFloat = 22
        let radius: CGFloat = 6
        if isLaunch {
            AgentEngineIcon(
                engine: session.engine,
                tone: effectiveTone,
                size: iconSize,
                failed: isError,
                showStatusDot: isError || effectiveTone == .running || effectiveTone == .waiting,
                dotHalo: halo
            )
            .equatable()
            .frame(width: buttonSize, height: buttonSize)
            .allowsHitTesting(false)
        } else {
            MacControlHoverScope { iconHovered in
                Menu {
                    menuItems()
                } label: {
                    AgentEngineIcon(
                        engine: session.engine,
                        tone: effectiveTone,
                        size: iconSize,
                        failed: isError,
                        showStatusDot: isError || effectiveTone == .running || effectiveTone == .waiting,
                        dotHalo: halo
                    )
                    .equatable()
                    .scaleEffect(iconHovered ? 1.05 : 1)
                    .shadow(color: iconHovered ? Color.black.opacity(0.12) : .clear, radius: 3, y: 1)
                    .frame(width: buttonSize, height: buttonSize)
                    .background(
                        iconHovered ? Theme.nexAgentInk.opacity(0.09) : Color.clear,
                        in: RoundedRectangle(cornerRadius: radius, style: .continuous)
                    )
                    .contentShape(RoundedRectangle(cornerRadius: radius, style: .continuous))
                }
                .menuStyle(.button)
                .buttonStyle(.plain)
                .menuIndicator(.hidden)
                .fixedSize()
                .animation(.easeOut(duration: 0.12), value: iconHovered)
                .help("会话操作 · \(agentName(session.engine))")
                .accessibilityLabel("\(title) 的操作")
            }
        }
    }

    @ViewBuilder
    private func trailingMeta(timeText: String, hasChildWaiting: Bool, inlineDevice: String? = nil) -> some View {
        HStack(spacing: 5) {
            if let inlineDevice, !inlineDevice.isEmpty {
                Text(verbatim: inlineDevice)
                    .font(Theme.font(11))
                    .foregroundStyle(Theme.nexAgentMuted.opacity(0.78))
                    .lineLimit(1)
                    .frame(maxWidth: 78, alignment: .trailing)
                    .allowsHitTesting(false)
            }
            if hasChildren {
                branchButton(waiting: hasChildWaiting)
            }
            if !timeText.isEmpty {
                Text(verbatim: timeText)
                    .font(Theme.font(11.5))
                    .monospacedDigit()
                    .foregroundStyle(Theme.nexAgentMuted.opacity(0.78))
                    .lineLimit(1)
                    .fixedSize()
                    .allowsHitTesting(false)
            }
        }
        .fixedSize()
    }

    @ViewBuilder
    private func titleHeader(
        titleColor: Color,
        titleSize: CGFloat,
        titleWeight: Font.Weight,
        lineLimit: Int,
        showUnreadDot: Bool
    ) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 5) {
            if showUnreadDot {
                AgentResultDot()
                    .padding(.trailing, 1)
            }
            Text(verbatim: title)
                .font(Theme.font(titleSize, weight: titleWeight))
                .foregroundStyle(titleColor)
                .lineLimit(lineLimit)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
            if let accountName, !accountName.isEmpty {
                Text(verbatim: accountName)
                    .font(Theme.font(10.5))
                    .foregroundStyle(Theme.nexAgentMuted)
                    .padding(.horizontal, 5)
                    .padding(.vertical, 1)
                    .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 4, style: .continuous))
                    .lineLimit(1)
                    .fixedSize()
            }
        }
        .allowsHitTesting(false)
    }

    var body: some View {
        let attentionView = model.attention(for: session.key)
        let shown = CliSessions.asked(session, pending: asked)
        let baseTone = model.teamIndex.directoryTone(for: shown)
        let waiting = asked > 0 || baseTone == .waiting
        let effectiveTone: CliTone = waiting ? .waiting : baseTone
        let activeRun = model.teamIndex.activeRunByLead[session.key]
        let teamCounts: (working: Int, waiting: Int)? = activeRun.map { _ in
            model.teamIndex.activeWorkingWorkers(for: session.key, sessionsByKey: sessionsByKey, pending: pending)
        }
        let teamWorkers: [CliTeamWorkerView]? = (variant == .now)
            ? activeRun?.workers.filter(\.isVisible)
            : nil
        let hasChildWaiting = childWaiting || (teamCounts?.waiting ?? 0) > 0
        let liveWaitingLine: String? = model.waitingLine(for: session.key)
            ?? (hasChildWaiting ? branchWaitingLine : nil)

        let progress = AgentOverviewHelpers.resolveProgress(
            session: session,
            title: title,
            tone: effectiveTone,
            waiting: waiting,
            asked: asked,
            waitingLine: liveWaitingLine,
            hasChildWaiting: hasChildWaiting,
            attention: attentionView,
            activeRun: activeRun,
            teamCounts: teamCounts
        )
        let displayBrief: LayoutDBrief? = variant == .compact
            ? nil
            : CliSessionOverview.resolveLayoutDBrief(
                session: session,
                title: title,
                progressText: variant == .now ? progress.text : nil,
                attentionError: attentionView?.error,
                attentionPhase: attentionView?.phase,
                teamWorkers: teamWorkers,
                sessionsByKey: variant == .now ? sessionsByKey : nil,
                pending: variant == .now ? pending : nil
            )
        let isError = attentionView?.phase == .error || displayBrief?.kind == .error
        let timeText = session.lastActivityAt > 1_000_000_000_000
            ? CliBoard.relativeTime(session.lastActivityAt, now: model.now)
            : ""
        let device = model.device(session.deviceId)
        let projectTag: String? = (variant == .now || showProjectName)
            ? CliSessionOverview.fallbackProjectName(for: session, allowRepoFallback: allowRepoFallback)
            : nil
        let deviceTag: String? = {
            if showDevice {
                let name = model.deviceDisplayName(for: session.deviceId)
                if let device {
                    return device.online ? name : "\(name) · \(device.wakeable ? "休眠" : "离线")"
                }
                return session.online ? name : "\(name) · 离线"
            }
            if !session.online {
                return device?.wakeable == true ? "休眠" : "离线"
            }
            return nil
        }()
        let placeFooter = [projectTag, deviceTag].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")

        let titleSize: CGFloat = variant == .compact ? 13 : 13.5
        let briefSize: CGFloat = 12
        let titleWeight: Font.Weight = (variant == .compact || muted) ? .regular : .medium
        let titleColor: Color = variant == .compact
            ? Theme.nexAgentMuted
            : (muted ? Theme.nexAgentInk.opacity(0.74) : Theme.nexAgentInk)
        let titleLines = variant == .compact ? 1 : 2
        let halo: Color = isSelected ? Theme.selectedRow : (variant == .now ? Theme.wash : Theme.nexAgentNav)
        let hasTailMeta = hasChildren || !timeText.isEmpty
        let showUnreadDot = variant != .now && progress.showDoneDot && !isError
        // Row horizontal padding (6 * 2) + icon button (22) + HStack spacing (7) = 41pt.
        let textColumnWidth = max(0, rowWidth - 12 - 22 - 7)
        let rowHitShape = RoundedRectangle(cornerRadius: 10, style: .continuous)

        let a11yStatus: String? = {
            if waiting {
                if let label = progress.statusLabel, !label.isEmpty {
                    if let text = progress.text, !text.isEmpty { return "\(label)，\(text)" }
                    return label
                }
                return "等你处理"
            }
            if isError || displayBrief?.kind == .error { return "出错" }
            if displayBrief?.kind == .open { return "没做完" }
            if let label = progress.statusLabel, !label.isEmpty {
                if let text = progress.text, !text.isEmpty { return "\(label)，\(text)" }
                return label
            }
            if progress.showDoneDot { return "有新结果" }
            return nil
        }()
        let a11yBrief: String? = {
            guard let text = displayBrief?.text, !text.isEmpty else { return nil }
            if a11yStatus == "出错" && (text == "出错了" || text == "出错") { return nil }
            return text
        }()
        let a11yParts: [String] = [
            groupName ?? projectTag,
            title,
            a11yStatus,
            a11yBrief,
            hasChildren ? "\(childCount) 个子会话" : nil,
            timeText.isEmpty ? nil : timeText,
        ].compactMap { $0 }.filter { !$0.isEmpty }

        VStack(alignment: .leading, spacing: 2) {
            HStack(alignment: (variant == .compact && placeFooter.isEmpty) ? .center : .top, spacing: 7) {
                iconButton(effectiveTone: effectiveTone, isError: isError, halo: halo)
                    .padding(.top, (variant == .compact && placeFooter.isEmpty) ? 0 : 0.5)

                VStack(alignment: .leading, spacing: 3) {
                    if variant == .compact {
                        if !placeFooter.isEmpty {
                            titleHeader(
                                titleColor: titleColor,
                                titleSize: titleSize,
                                titleWeight: titleWeight,
                                lineLimit: 1,
                                showUnreadDot: showUnreadDot
                            )
                            HStack(alignment: .center, spacing: 6) {
                                Text(verbatim: placeFooter)
                                    .font(Theme.font(11.5))
                                    .foregroundStyle(Theme.nexAgentMuted.opacity(0.82))
                                    .lineLimit(1)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .allowsHitTesting(false)
                                if hasTailMeta {
                                    trailingMeta(timeText: timeText, hasChildWaiting: hasChildWaiting)
                                }
                            }
                        } else {
                            HStack(alignment: .center, spacing: 6) {
                                titleHeader(
                                    titleColor: titleColor,
                                    titleSize: titleSize,
                                    titleWeight: titleWeight,
                                    lineLimit: 1,
                                    showUnreadDot: showUnreadDot
                                )
                                if hasTailMeta {
                                    trailingMeta(timeText: timeText, hasChildWaiting: hasChildWaiting)
                                }
                            }
                        }
                    } else if variant == .now {
                        titleHeader(
                            titleColor: titleColor,
                            titleSize: titleSize,
                            titleWeight: titleWeight,
                            lineLimit: titleLines,
                            showUnreadDot: false
                        )
                        if progress.hasVisibleProgress {
                            OverviewProgressText(progress: progress, fontSize: briefSize, lineLimit: 2)
                                .allowsHitTesting(false)
                        }
                        if !placeFooter.isEmpty {
                            if let displayBrief {
                                OverviewBriefText(
                                    brief: displayBrief,
                                    fontSize: briefSize,
                                    availableWidth: textColumnWidth,
                                    lineLimit: 2
                                )
                                .allowsHitTesting(false)
                            }
                            HStack(alignment: .center, spacing: 6) {
                                Text(verbatim: placeFooter)
                                    .font(Theme.font(11.5))
                                    .foregroundStyle(Theme.nexAgentMuted.opacity(0.82))
                                    .lineLimit(1)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .allowsHitTesting(false)
                                if hasTailMeta {
                                    trailingMeta(timeText: timeText, hasChildWaiting: hasChildWaiting)
                                }
                            }
                        } else if let displayBrief, hasTailMeta {
                            let metaWidth = OverviewTrailingMetaMetrics.macWidth(
                                inlineDevice: nil,
                                hasChildren: hasChildren,
                                childCount: childCount,
                                timeText: timeText
                            )
                            OverviewBriefWithTrailingMeta(
                                brief: displayBrief,
                                fontSize: briefSize,
                                availableWidth: textColumnWidth,
                                trailingWidth: metaWidth,
                                maxLines: 2
                            ) {
                                trailingMeta(timeText: timeText, hasChildWaiting: hasChildWaiting)
                            }
                        } else if let displayBrief {
                            OverviewBriefText(
                                brief: displayBrief,
                                fontSize: briefSize,
                                availableWidth: textColumnWidth,
                                lineLimit: 2
                            )
                            .allowsHitTesting(false)
                        } else if hasTailMeta {
                            HStack {
                                Spacer(minLength: 0)
                                trailingMeta(timeText: timeText, hasChildWaiting: hasChildWaiting)
                            }
                        }
                    } else {
                        // .default variant
                        if let projectTag, !projectTag.isEmpty {
                            titleHeader(
                                titleColor: titleColor,
                                titleSize: titleSize,
                                titleWeight: titleWeight,
                                lineLimit: titleLines,
                                showUnreadDot: showUnreadDot && displayBrief == nil
                            )
                            if let displayBrief {
                                OverviewBriefText(
                                    brief: displayBrief,
                                    fontSize: briefSize,
                                    showUnreadDot: showUnreadDot,
                                    availableWidth: textColumnWidth,
                                    lineLimit: 2
                                )
                                .allowsHitTesting(false)
                            }
                            HStack(alignment: .center, spacing: 6) {
                                Text(verbatim: placeFooter)
                                    .font(Theme.font(11.5))
                                    .foregroundStyle(Theme.nexAgentMuted.opacity(0.82))
                                    .lineLimit(1)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .allowsHitTesting(false)
                                if hasTailMeta {
                                    trailingMeta(timeText: timeText, hasChildWaiting: hasChildWaiting)
                                }
                            }
                        } else if let displayBrief {
                            titleHeader(
                                titleColor: titleColor,
                                titleSize: titleSize,
                                titleWeight: titleWeight,
                                lineLimit: titleLines,
                                showUnreadDot: false
                            )
                            if hasTailMeta || deviceTag != nil {
                                let metaWidth = OverviewTrailingMetaMetrics.macWidth(
                                    inlineDevice: deviceTag,
                                    hasChildren: hasChildren,
                                    childCount: childCount,
                                    timeText: timeText
                                )
                                OverviewBriefWithTrailingMeta(
                                    brief: displayBrief,
                                    fontSize: briefSize,
                                    availableWidth: textColumnWidth,
                                    trailingWidth: metaWidth,
                                    showUnreadDot: showUnreadDot,
                                    maxLines: 2
                                ) {
                                    trailingMeta(
                                        timeText: timeText,
                                        hasChildWaiting: hasChildWaiting,
                                        inlineDevice: deviceTag
                                    )
                                }
                            } else {
                                OverviewBriefText(
                                    brief: displayBrief,
                                    fontSize: briefSize,
                                    showUnreadDot: showUnreadDot,
                                    availableWidth: textColumnWidth,
                                    lineLimit: 2
                                )
                                .allowsHitTesting(false)
                            }
                        } else if let deviceTag, !deviceTag.isEmpty {
                            titleHeader(
                                titleColor: titleColor,
                                titleSize: titleSize,
                                titleWeight: titleWeight,
                                lineLimit: titleLines,
                                showUnreadDot: showUnreadDot
                            )
                            HStack(alignment: .center, spacing: 6) {
                                Text(verbatim: deviceTag)
                                    .font(Theme.font(11.5))
                                    .foregroundStyle(Theme.nexAgentMuted.opacity(0.82))
                                    .lineLimit(1)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .allowsHitTesting(false)
                                if hasTailMeta {
                                    trailingMeta(timeText: timeText, hasChildWaiting: hasChildWaiting)
                                }
                            }
                        } else if hasTailMeta {
                            OverviewTrailingFlowLayout(
                                text: title,
                                fontSize: titleSize,
                                fontWeight: titleWeight,
                                maxLines: titleLines,
                                prefixWidth: showUnreadDot ? 12 : 0
                            ) {
                                titleHeader(
                                    titleColor: titleColor,
                                    titleSize: titleSize,
                                    titleWeight: titleWeight,
                                    lineLimit: titleLines,
                                    showUnreadDot: showUnreadDot
                                )
                                trailingMeta(timeText: timeText, hasChildWaiting: hasChildWaiting)
                            }
                        } else {
                            titleHeader(
                                titleColor: titleColor,
                                titleSize: titleSize,
                                titleWeight: titleWeight,
                                lineLimit: titleLines,
                                showUnreadDot: showUnreadDot
                            )
                        }
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }

            if let snippet, !snippet.isEmpty {
                Text(verbatim: snippet)
                    .font(Theme.font(11.5))
                    .foregroundStyle(Theme.nexAgentMuted)
                    .lineLimit(2)
                    .padding(.leading, 29)
                    .allowsHitTesting(false)
            }
        }
        .multilineTextAlignment(.leading)
        .padding(.horizontal, 6)
        .padding(.vertical, variant == .compact && placeFooter.isEmpty ? 4 : 6)
        .frame(maxWidth: .infinity, minHeight: variant == .compact ? 38 : 44, alignment: .leading)
        .background {
            Button(action: {
                MacHoverCardController.shared.hide()
                onSelectRow()
            }) {
                Color.clear
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .contentShape(rowHitShape)
            }
            .buttonStyle(.plain)
            .simultaneousGesture(TapGesture(count: 2).onEnded {
                MacHoverCardController.shared.hide()
                onRenameRow()
            })
            .focusable(!isLaunch)
            .focusEffectDisabled()
            .focused(focusedTarget, equals: focusValue)
            .accessibilityLabel(a11yParts.joined(separator: "，"))
            .accessibilityAddTraits(isSelected ? .isSelected : [])
        }
        .background {
            if isSelected {
                rowHitShape.fill(Theme.selectedRow)
                    .overlay(rowHitShape.strokeBorder(variant == .now ? Theme.borderStrong : Theme.border, lineWidth: 1))
            }
        }
        .contentShape(rowHitShape)
        .toneGlideItem(id: glideId, suppressed: isSelected)
        .macOverviewHover(enabled: !isLaunch, suppressed: hoverSuppressed) {
            AgentOverviewHelpers.buildHoverCard(
                model: model,
                session: session,
                title: title,
                sessionsByKey: sessionsByKey,
                titlesByKey: titlesByKey,
                parentByKey: parentByKey,
                pending: pending,
                showDevice: showDevice,
                isNowSection: variant == .now,
                allowRepoFallback: allowRepoFallback,
                waitingLine: liveWaitingLine
                    ?? (session.state == .waiting ? CliSessionOverview.safeSidebarSummary(session.waitingFor) : nil),
                precomputedWaitingLine: true,
                childWaiting: childWaiting
            )
        }
        .opacity(isArchived ? 0.65 : 1)
    }
}
#endif
