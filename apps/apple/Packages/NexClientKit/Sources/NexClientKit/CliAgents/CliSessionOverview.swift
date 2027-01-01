import Foundation
#if canImport(CoreText)
import CoreText
#endif

// Pure sidebar overview rules ported 1:1 from `src/personal/cli-agents/session-overview.ts`:
// title cleaning, summary safety/truncation, Layout D grouping ("现在" / project groups / "其他"),
// active collaboration worker brief, Layout D semantic brief, and hover/preview overview card.
// No SwiftUI dependency; wall-clock time (`now`) is always passed in by the caller.

public struct CliProjectOverviewBranch: Sendable, Equatable, Identifiable {
    public var root: CliSession
    public var waiting: Bool
    public var live: Bool
    public var unread: Bool
    public var isError: Bool
    public var isOpen: Bool
    public var duplicateTitle: Bool
    public var entries: [CliSessionOutline]
    public var id: CliSessionKey { root.key }

    public init(
        root: CliSession,
        waiting: Bool = false,
        live: Bool = false,
        unread: Bool = false,
        isError: Bool = false,
        isOpen: Bool = false,
        duplicateTitle: Bool = false,
        entries: [CliSessionOutline] = []
    ) {
        self.root = root
        self.waiting = waiting
        self.live = live
        self.unread = unread
        self.isError = isError
        self.isOpen = isOpen
        self.duplicateTitle = duplicateTitle
        self.entries = entries
    }
}

public struct CliProjectOverviewGroup: Sendable, Equatable, Identifiable {
    public var key: String
    public var name: String
    public var openCount: Int
    public var latestAt: Int
    public var branches: [CliProjectOverviewBranch]
    public var id: String { key }

    public init(
        key: String,
        name: String,
        openCount: Int,
        latestAt: Int,
        branches: [CliProjectOverviewBranch]
    ) {
        self.key = key
        self.name = name
        self.openCount = openCount
        self.latestAt = latestAt
        self.branches = branches
    }
}

public struct CliProjectOverviewLayout: Sendable, Equatable {
    /// Cross-project active/waiting roots shown at the top ("现在"区), waiting first.
    public var nowBranches: [CliProjectOverviewBranch]
    /// Named project groups (by `session.projectName`), ordered by latest activity desc, UTF-16 name asc.
    public var groups: [CliProjectOverviewGroup]
    /// Sessions without `projectName` plus demoted cold project groups, folded at bottom as "其他".
    public var otherBranches: [CliProjectOverviewBranch]

    public init(
        nowBranches: [CliProjectOverviewBranch] = [],
        groups: [CliProjectOverviewGroup] = [],
        otherBranches: [CliProjectOverviewBranch] = []
    ) {
        self.nowBranches = nowBranches
        self.groups = groups
        self.otherBranches = otherBranches
    }
}

public struct VisibleOverviewGroup: Sendable, Equatable, Identifiable {
    public var group: CliProjectOverviewGroup
    /// Branches rendered before the fold header in ordinary ("default") row style.
    public var primaryBranches: [CliProjectOverviewBranch]
    /// Overflow branches rendered after the fold header when expanded (weakened/compact style).
    public var expandedBranches: [CliProjectOverviewBranch]
    /// All currently visible branches in exact visual/keyboard order (`primaryBranches` + `expandedBranches`).
    public var visibleBranches: [CliProjectOverviewBranch]
    /// Number of branches currently folded away (0 when expanded, `showAll`, or nothing left to fold).
    public var foldedCount: Int
    /// Whether this group's overflow is currently expanded (`showAll` with items, or user-expanded).
    public var expanded: Bool
    /// Whether to render the fold toggle ("另外 N 个" / "收起另外 N 个").
    public var showFoldToggle: Bool
    public var id: String { group.key }

    public init(
        group: CliProjectOverviewGroup,
        primaryBranches: [CliProjectOverviewBranch],
        expandedBranches: [CliProjectOverviewBranch],
        visibleBranches: [CliProjectOverviewBranch],
        foldedCount: Int,
        expanded: Bool,
        showFoldToggle: Bool
    ) {
        self.group = group
        self.primaryBranches = primaryBranches
        self.expandedBranches = expandedBranches
        self.visibleBranches = visibleBranches
        self.foldedCount = foldedCount
        self.expanded = expanded
        self.showFoldToggle = showFoldToggle
    }
}

public struct VisibleOverviewOther: Sendable, Equatable {
    /// Branches rendered before the "其他" fold header (or directly when no named projects exist / `showAll`) in ordinary row style.
    public var primaryBranches: [CliProjectOverviewBranch]
    /// Branches rendered after the "其他" fold header when expanded (weakened/compact style).
    public var expandedBranches: [CliProjectOverviewBranch]
    /// All currently visible branches in exact visual/keyboard order (`primaryBranches` + `expandedBranches`).
    public var visibleBranches: [CliProjectOverviewBranch]
    /// Number of "其他" branches currently folded away (0 when expanded, `showAll`, no named projects exist, or nothing left to fold).
    public var foldedCount: Int
    /// Whether "其他" is currently expanded (`showAll` with items, or user-expanded).
    public var expanded: Bool
    /// Whether to render the "其他 · N 个" fold header.
    public var showFoldToggle: Bool

    public init(
        primaryBranches: [CliProjectOverviewBranch] = [],
        expandedBranches: [CliProjectOverviewBranch] = [],
        visibleBranches: [CliProjectOverviewBranch] = [],
        foldedCount: Int = 0,
        expanded: Bool = false,
        showFoldToggle: Bool = false
    ) {
        self.primaryBranches = primaryBranches
        self.expandedBranches = expandedBranches
        self.visibleBranches = visibleBranches
        self.foldedCount = foldedCount
        self.expanded = expanded
        self.showFoldToggle = showFoldToggle
    }
}

public struct VisibleOverviewLayout: Sendable, Equatable {
    public var nowBranches: [CliProjectOverviewBranch]
    public var groups: [VisibleOverviewGroup]
    public var other: VisibleOverviewOther
    /// All currently visible branches across Now, Groups, and Other in exact visual/keyboard order.
    public var visibleBranches: [CliProjectOverviewBranch]

    public init(
        nowBranches: [CliProjectOverviewBranch] = [],
        groups: [VisibleOverviewGroup] = [],
        other: VisibleOverviewOther = VisibleOverviewOther(),
        visibleBranches: [CliProjectOverviewBranch] = []
    ) {
        self.nowBranches = nowBranches
        self.groups = groups
        self.other = other
        self.visibleBranches = visibleBranches
    }
}

public struct ActiveTeamBriefItem: Sendable, Equatable, Hashable {
    public var text: String
    public var waiting: Bool

    public init(text: String, waiting: Bool) {
        self.text = text
        self.waiting = waiting
    }
}

public struct ActiveTeamWorkerBrief: Sendable, Equatable, Hashable {
    public var text: String
    public var items: [ActiveTeamBriefItem]

    public init(text: String, items: [ActiveTeamBriefItem]) {
        self.text = text
        self.items = items
    }
}

public struct LayoutDBrief: Sendable, Equatable, Hashable {
    public var text: String
    public var kind: CliBriefKind
    /// Structured active worker segments when derived from live collaboration workers (Layout D "现在").
    public var items: [ActiveTeamBriefItem]?

    public init(text: String, kind: CliBriefKind, items: [ActiveTeamBriefItem]? = nil) {
        self.text = text
        self.kind = kind
        self.items = items
    }
}

public enum MainRowProgressSeparator: String, Codable, Sendable, Equatable, Hashable {
    case colon
    case dot
}

public struct MainRowProgress: Sendable, Equatable, Hashable {
    public var statusLabel: String?
    public var separator: MainRowProgressSeparator?
    public var text: String?

    public init(
        statusLabel: String? = nil,
        separator: MainRowProgressSeparator? = nil,
        text: String? = nil
    ) {
        self.statusLabel = statusLabel
        self.separator = separator
        self.text = text
    }
}

public struct MainRowPlace: Sendable, Equatable, Hashable {
    public var project: String
    public var device: String?
    public var offlineTag: String?
    public var full: String

    public init(
        project: String,
        device: String? = nil,
        offlineTag: String? = nil,
        full: String? = nil
    ) {
        self.project = project
        self.device = device
        self.offlineTag = offlineTag
        self.full = full ?? [project, device, offlineTag]
            .compactMap { $0?.isEmpty == false ? $0 : nil }
            .joined(separator: " · ")
    }
}

public struct HoverCardChildSession: Sendable, Equatable, Hashable {
    public var key: CliSessionKey
    public var title: String
    public var state: CliSessionState

    public init(key: CliSessionKey, title: String, state: CliSessionState) {
        self.key = key
        self.title = title
        self.state = state
    }
}

public enum HoverCardSubtaskTone: String, Codable, Sendable, Equatable, Hashable {
    case running
    case waiting
    case reported
    case failed
    case muted
}

public struct HoverCardSubtask: Sendable, Equatable, Hashable, Identifiable {
    public var key: String
    public var title: String
    public var statusLabel: String
    public var tone: HoverCardSubtaskTone
    public var id: String { key }

    public init(key: String, title: String, statusLabel: String, tone: HoverCardSubtaskTone) {
        self.key = key
        self.title = title
        self.statusLabel = statusLabel
        self.tone = tone
    }
}

public struct HoverCardModel: Sendable, Equatable, Hashable {
    public var title: String
    public var engine: CliEngine
    public var project: String?
    public var timeText: String?
    public var doing: String?
    public var doingBrief: String?
    public var doingBriefItems: [ActiveTeamBriefItem]?
    public var remaining: String?
    public var subtasks: [HoverCardSubtask]
    public var moreSubtasks: Int

    public init(
        title: String,
        engine: CliEngine,
        project: String? = nil,
        timeText: String? = nil,
        doing: String? = nil,
        doingBrief: String? = nil,
        doingBriefItems: [ActiveTeamBriefItem]? = nil,
        remaining: String? = nil,
        subtasks: [HoverCardSubtask] = [],
        moreSubtasks: Int = 0
    ) {
        self.title = title
        self.engine = engine
        self.project = project
        self.timeText = timeText
        self.doing = doing
        self.doingBrief = doingBrief
        self.doingBriefItems = doingBriefItems
        self.remaining = remaining
        self.subtasks = subtasks
        self.moreSubtasks = moreSubtasks
    }
}

public enum CliSessionOverview {
    public static let projectGroupDefaultLimit = 4
    public static let coldProjectMaxAgeMs = 7 * 24 * 3_600_000
    public static let otherGroupKey = "\u{0000}other"
    public static let briefMaxUTF16 = 120
    public static let lastSummaryMaxUTF16 = 120
    public static let projectNameMaxUTF16 = 40
    public static let hoverSubtaskLimit = 5

    private static let shortSummaryMinChars = 10
    private static let teamBriefSep = " · "
    private static let teamBriefSepUTF16 = 3

    // MARK: Compiled regexes (matching `session-overview.ts` verbatim, ASCII-safe `\w` equivalents)

    private static let leadingGreetingRegex = try! NSRegularExpression(
        pattern: #"^(?:你好|您好|哈喽|嗨|hi|hello|hey)[，,！!。:：\s]+"#,
        options: .caseInsensitive
    )
    private static let leadingZhPoliteRegex = try! NSRegularExpression(
        pattern: #"^(?:我想让你|我想要你|我想请你|我先让你|先让你|我再让你|麻烦你帮我|麻烦帮我|请您帮我|请帮我|麻烦你|劳烦你|劳烦|麻烦|请你|请您|帮我|帮忙|你帮我|你可以帮我|你能帮我|能否帮我|能不能帮我|可以帮我|你去看下|你去看看|你去看一下|你去|你先帮我|先帮我|再帮我)(?:看(?:一下|一看|看|下)|查(?:一下|看|下))?[，,：:\s]*"#
    )
    private static let leadingEnPoliteRegex = try! NSRegularExpression(
        pattern: #"^(?:(?:please|kindly)\s+(?:help\s+me\s+(?:to\s+)?)?|(?:can|could|would)\s+you\s+(?:please\s+)?(?:help\s+me\s+(?:to\s+)?)?|i(?:'d\s+like|\s+want)\s+you\s+to\s+|help\s+me\s+(?:to\s+)?)"#,
        options: .caseInsensitive
    )
    private static let whitespaceRunRegex = try! NSRegularExpression(pattern: #"\s+"#)
    // Note: JS `\w` is ASCII `[A-Za-z0-9_]`, whereas ICU `\w` includes CJK letters.
    // Use `[A-Za-z0-9_]` explicitly so 28+ CJK characters are never misclassified as opaque tokens.
    private static let unsafeSummaryRegex = try! NSRegularExpression(
        pattern: #"^(?:[\[{<$]|~~~)|`{3}|://|/api/|[?&][A-Za-z0-9_]+=|[A-Za-z0-9_+/=-]{28,}|(?:authorization|bearer|cookie|password|passwd|secret|token|api[_ -]?key|private[_ -]?key)(?![A-Za-z0-9_])|密码|口令|令牌|密钥|验证码|私钥|凭据|凭证"#,
        options: .caseInsensitive
    )
    private static let sentenceSplitRegex = try! NSRegularExpression(
        pattern: #"(?<=[。！？；])|(?<=[!?;])(?=\s)"#
    )
    private static let compareStripRegex = try! NSRegularExpression(pattern: #"[\s。！？!?,，.…]+"#)
    private static let reviewRoleRegex = try! NSRegularExpression(
        pattern: #"review|审查|复审|评审|验收|复核"#,
        options: .caseInsensitive
    )
    private static let reviewTitlePrefixRegex = try! NSRegularExpression(pattern: #"^审查\s*·\s*"#)
    private static let openBriefPrefixRegex = try! NSRegularExpression(pattern: #"^还差[：:]"#)
    private static let openBriefStripRegex = try! NSRegularExpression(pattern: #"^还差[：:]\s*"#)

    // MARK: UTF-16 helpers

    static func compareUTF16(_ a: String, _ b: String) -> Bool {
        a.utf16.lexicographicallyPrecedes(b.utf16)
    }

    /// Accumulates complete extended grapheme clusters from `text` without exceeding `maxUnits` UTF-16 code units.
    static func takeUTF16Prefix(_ text: String, maxUnits: Int) -> String {
        guard maxUnits > 0 else { return "" }
        if text.utf16.count <= maxUnits { return text }
        var out = ""
        out.reserveCapacity(min(text.utf8.count, maxUnits * 3))
        var used = 0
        for ch in text {
            let len = ch.utf16.count
            if used + len > maxUnits { break }
            out.append(ch)
            used += len
        }
        return out
    }

    /// Caps `text` to `maxUnits` UTF-16 code units (including the trailing `"…"` when truncated),
    /// stopping at complete grapheme boundaries so emoji and combining sequences are never split.
    static func truncateUTF16WithEllipsis(_ text: String, maxUnits: Int) -> String {
        guard maxUnits > 0 else { return "" }
        if text.utf16.count <= maxUnits { return text }
        return takeUTF16Prefix(text, maxUnits: maxUnits - 1) + "…"
    }

    private static func matches(_ regex: NSRegularExpression, in text: String) -> Bool {
        regex.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)) != nil
    }

    private static func replacingMatches(_ regex: NSRegularExpression, in text: String, with template: String) -> String {
        regex.stringByReplacingMatches(in: text, range: NSRange(text.startIndex..., in: text), withTemplate: template)
    }

    private static func collapseSpacesAndTrim(_ text: String) -> String {
        replacingMatches(whitespaceRunRegex, in: text, with: " ")
            .trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private static func hasCJK(_ text: String) -> Bool {
        text.unicodeScalars.contains { scalar in
            let v = scalar.value
            return (0x3400...0x9FFF).contains(v) || (0xF900...0xFAFF).contains(v)
        }
    }

    private static func isSubstantialTitle(_ text: String) -> Bool {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return false }
        let charCount = trimmed.unicodeScalars.count
        if hasCJK(trimmed) { return charCount >= 4 }
        let words = trimmed.split(whereSeparator: \.isWhitespace)
        return charCount >= 6 && words.count >= 2
    }

    private static func normalizeForCompare(_ text: String) -> String {
        replacingMatches(compareStripRegex, in: text.lowercased(), with: "")
    }

    private static func dedupAgainstTitle(_ summary: String?, title: String) -> String? {
        guard let summary else { return nil }
        let normSummary = normalizeForCompare(summary)
        let normTitle = normalizeForCompare(title)
        guard !normSummary.isEmpty, normSummary != normTitle else { return nil }
        return summary
    }

    private static func matchesProgressText(_ brief: String, progressText: String?) -> Bool {
        guard let progressText, !progressText.isEmpty else { return false }
        let nb = normalizeForCompare(brief)
        let np = normalizeForCompare(progressText)
        return nb == np || np.isEmpty || nb.isEmpty || np.contains(nb) || nb.contains(np)
    }

    private static func engineTitleLabel(_ engine: CliEngine) -> String {
        switch engine {
        case .claude: "Claude"
        case .codex: "Codex"
        case .zcode: "ZCode"
        case .pi: "Pi"
        case .agy: "Antigravity"
        }
    }

    private static func splitSentences(_ text: String) -> [String] {
        let fullRange = NSRange(text.startIndex..., in: text)
        let matches = sentenceSplitRegex.matches(in: text, range: fullRange)
        if matches.isEmpty { return [text] }
        var parts: [String] = []
        var cursor = text.startIndex
        for match in matches {
            guard let range = Range(match.range, in: text) else { continue }
            if range.lowerBound > cursor {
                let piece = text[cursor..<range.lowerBound].trimmingCharacters(in: .whitespacesAndNewlines)
                if !piece.isEmpty { parts.append(piece) }
            }
            cursor = range.upperBound
        }
        if cursor < text.endIndex {
            let tail = text[cursor...].trimmingCharacters(in: .whitespacesAndNewlines)
            if !tail.isEmpty { parts.append(tail) }
        }
        return parts
    }

    // MARK: Title

    /// Deterministically strips conversational/polite leading prefixes from a session title.
    /// Preserves the original text when stripping would leave the title too short.
    public static func cleanSessionTitle(_ raw: String) -> String {
        let base = collapseSpacesAndTrim(CliTranscript.summarizeUserMessage(raw))
        guard !base.isEmpty, !CliTeamBriefing.isPointerLine(base) else { return "" }
        var current = base
        for _ in 0..<2 {
            var next = replacingMatches(leadingGreetingRegex, in: current, with: "")
            next = replacingMatches(leadingZhPoliteRegex, in: next, with: "")
            next = replacingMatches(leadingEnPoliteRegex, in: next, with: "")
            next = next.trimmingCharacters(in: .whitespacesAndNewlines)
            if next.isEmpty || next == current { break }
            current = next
        }
        return isSubstantialTitle(current) ? current : base
    }

    /// Main row title priority:
    /// user rename > collaboration title > engine-written title (`native`) > memory title (`memory`) > cleaned first user message > engine fallback.
    public static func resolveMainRowTitle(
        session: CliSession,
        rename: String? = nil,
        teamTitle: String? = nil
    ) -> String {
        if let rename {
            let renamed = collapseSpacesAndTrim(CliTranscript.summarizeUserMessage(rename))
            if !renamed.isEmpty { return renamed }
        }
        if let teamTitle {
            let collab = cleanSessionTitle(teamTitle)
            if !collab.isEmpty { return collab }
        }
        let isWritten = session.titleSource == .native || session.titleSource == .memory
        let resolved = isWritten
            ? collapseSpacesAndTrim(CliTranscript.summarizeUserMessage(session.title))
            : cleanSessionTitle(session.title)
        if !resolved.isEmpty { return resolved }
        return "\(engineTitleLabel(session.engine)) 会话"
    }

    /// Returns true when no session in the full unfiltered list carries a non-empty `projectName`
    /// (legacy Core compatibility: enables `repoRoot` folder-name fallback).
    public static func usesLegacyRepoProjectFallback(for sessions: [CliSession]) -> Bool {
        !sessions.contains { session in
            guard let explicit = session.projectName?.trimmingCharacters(in: .whitespacesAndNewlines) else {
                return false
            }
            return !explicit.isEmpty
        }
    }

    /// Resolves display project name for a session:
    /// prefers `session.projectName`; only falls back to the Git `repoRoot` folder name when
    /// `allowRepoFallback` is true (legacy Core without `projectName` support; nil outside Git or for scratch folders).
    public static func fallbackProjectName(
        for session: CliSession,
        allowRepoFallback: Bool = false
    ) -> String? {
        if let explicit = session.projectName?.trimmingCharacters(in: .whitespacesAndNewlines), !explicit.isEmpty {
            return explicit
        }
        guard allowRepoFallback else { return nil }
        guard let repo = session.repoRoot?.trimmingCharacters(in: .whitespacesAndNewlines),
              !repo.isEmpty,
              !CliSessions.isScratchCwd(repo) else {
            return nil
        }
        let label = CliSessions.folderLabel(CliSessions.stripLongPath(repo))
        if label.isEmpty || label == "/" || label == "\\" || label == "未知目录" { return nil }
        return label
    }

    // MARK: Summary & Brief

    /// Keeps raw tool payloads, credential prompts, and URLs out of sidebar summaries.
    /// Joins a short (< 10 scalar) leading sentence with the following sentence and caps at `briefMaxUTF16` (120) UTF-16 units.
    public static func safeSidebarSummary(_ raw: String?) -> String? {
        guard let raw else { return nil }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        let sample = takeUTF16Prefix(trimmed, maxUnits: 360)
        guard !sample.isEmpty, !matches(unsafeSummaryRegex, in: sample) else { return nil }
        let normalized = collapseSpacesAndTrim(sample)
        guard !normalized.isEmpty else { return nil }
        let parts = splitSentences(normalized)
        var candidate = ""
        for part in parts {
            if candidate.isEmpty {
                candidate = part
            } else if let last = candidate.last, "。！？；".contains(last) {
                candidate += part
            } else {
                candidate += " " + part
            }
            if candidate.unicodeScalars.count >= shortSummaryMinChars { break }
        }
        if candidate.isEmpty { candidate = normalized }
        return truncateUTF16WithEllipsis(candidate, maxUnits: briefMaxUTF16)
    }

    private static func appendEllipsisToLast(_ out: inout [ActiveTeamBriefItem], used: Int, maxUnits: Int) {
        guard !out.isEmpty else { return }
        let lastIndex = out.count - 1
        guard !out[lastIndex].text.hasSuffix("…") else { return }
        if used < maxUnits {
            out[lastIndex].text += "…"
        } else {
            let lastLen = out[lastIndex].text.utf16.count
            let lastMaxUnits = maxUnits - (used - lastLen)
            out[lastIndex].text = takeUTF16Prefix(out[lastIndex].text, maxUnits: max(0, lastMaxUnits - 1)) + "…"
        }
    }

    private static func clipTeamBriefItems(
        _ items: [ActiveTeamBriefItem],
        maxUnits: Int = briefMaxUTF16
    ) -> [ActiveTeamBriefItem] {
        guard maxUnits > 0 else { return [] }
        var out: [ActiveTeamBriefItem] = []
        var used = 0
        for item in items {
            let sepLen = out.isEmpty ? 0 : teamBriefSepUTF16
            let itemLen = item.text.utf16.count
            let remaining = maxUnits - used - sepLen
            if remaining <= 0 {
                appendEllipsisToLast(&out, used: used, maxUnits: maxUnits)
                break
            }
            if itemLen <= remaining {
                out.append(ActiveTeamBriefItem(text: item.text, waiting: item.waiting))
                used += sepLen + itemLen
            } else {
                if remaining == 1 {
                    appendEllipsisToLast(&out, used: used, maxUnits: maxUnits)
                } else {
                    let prefix = takeUTF16Prefix(item.text, maxUnits: remaining - 1)
                    if prefix.isEmpty && !out.isEmpty {
                        appendEllipsisToLast(&out, used: used, maxUnits: maxUnits)
                    } else {
                        out.append(ActiveTeamBriefItem(text: prefix + "…", waiting: item.waiting))
                    }
                }
                break
            }
        }
        return out
    }

    /// Builds a concise overview brief from currently active (working/waiting) collaboration workers.
    /// - Uses only visible active workers (`worker.isVisible` + working/waiting).
    /// - Orders waiting first, then non-review, then review; within each bucket, `createdAt` desc, `updatedAt` desc, UTF-16 `id` asc.
    /// - Omits `审查 · <task>` when `<task>` is already listed, promoting `<task>` to waiting if the deduped review was waiting.
    public static func resolveActiveTeamWorkerBrief(
        _ workers: [CliTeamWorkerView]?,
        sessionsByKey: [CliSessionKey: CliSession]? = nil,
        pending: [CliSessionKey: Int]? = nil,
        maxChars: Int = briefMaxUTF16
    ) -> ActiveTeamWorkerBrief? {
        guard let workers, !workers.isEmpty else { return nil }

        struct Candidate {
            let index: Int
            let id: String
            let text: String
            let norm: String
            var waiting: Bool
            let isReview: Bool
            let reviewTargetNorm: String?
            let createdAt: Int
            let updatedAt: Int
        }

        var candidates: [Candidate] = []
        for (idx, worker) in workers.enumerated() {
            guard worker.isVisible else { continue }
            let session = worker.sessionKey.flatMap { sessionsByKey?[$0] }
            let hasPending = worker.sessionKey.map { (pending?[$0] ?? 0) > 0 } ?? false
            let waiting = hasPending || worker.status == .waiting || (session?.online == true && session?.state == .waiting)
            let working = !waiting && (worker.status.isWorking || (session?.online == true && session?.state == .running))
            guard waiting || working else { continue }

            let rawTitle = worker.title.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !rawTitle.isEmpty else { continue }

            let hasReviewPrefix = matches(reviewTitlePrefixRegex, in: rawTitle)
            let displayTitle: String?
            var reviewTargetNorm: String? = nil
            if hasReviewPrefix {
                let rawTarget = replacingMatches(reviewTitlePrefixRegex, in: rawTitle, with: "")
                    .trimmingCharacters(in: .whitespacesAndNewlines)
                let cleanedTarget = rawTarget.isEmpty ? "" : cleanSessionTitle(rawTarget)
                guard let safeTarget = cleanedTarget.isEmpty ? nil : safeSidebarSummary(cleanedTarget) else { continue }
                displayTitle = safeSidebarSummary("审查 · \(safeTarget)")
                let targetNorm = normalizeForCompare(safeTarget)
                reviewTargetNorm = targetNorm.isEmpty ? nil : targetNorm
            } else {
                let cleaned = cleanSessionTitle(rawTitle)
                displayTitle = cleaned.isEmpty ? nil : safeSidebarSummary(cleaned)
            }
            guard let displayTitle else { continue }

            let norm = normalizeForCompare(displayTitle)
            guard !norm.isEmpty else { continue }
            let isReview = hasReviewPrefix || (worker.role.map { matches(reviewRoleRegex, in: $0) } ?? false)
            candidates.append(Candidate(
                index: idx,
                id: worker.id,
                text: displayTitle,
                norm: norm,
                waiting: waiting,
                isReview: isReview,
                reviewTargetNorm: reviewTargetNorm,
                createdAt: worker.createdAt,
                updatedAt: worker.updatedAt
            ))
        }

        guard !candidates.isEmpty else { return nil }

        var existingTaskNorms = Set<String>()
        for candidate in candidates where candidate.reviewTargetNorm == nil {
            existingTaskNorms.insert(candidate.norm)
        }
        var waitingFromDedupedReview = Set<String>()
        var dedupedCandidates: [Candidate] = []
        for candidate in candidates {
            if let targetNorm = candidate.reviewTargetNorm, existingTaskNorms.contains(targetNorm) {
                if candidate.waiting { waitingFromDedupedReview.insert(targetNorm) }
                continue
            }
            dedupedCandidates.append(candidate)
        }
        for i in dedupedCandidates.indices {
            if dedupedCandidates[i].reviewTargetNorm == nil,
               waitingFromDedupedReview.contains(dedupedCandidates[i].norm) {
                dedupedCandidates[i].waiting = true
            }
        }

        dedupedCandidates.sort { a, b in
            if a.waiting != b.waiting { return a.waiting }
            if a.isReview != b.isReview { return !a.isReview }
            if a.createdAt != b.createdAt { return a.createdAt > b.createdAt }
            if a.updatedAt != b.updatedAt { return a.updatedAt > b.updatedAt }
            if a.id != b.id { return compareUTF16(a.id, b.id) }
            return a.index < b.index
        }

        var seen = Set<String>()
        var rawItems: [ActiveTeamBriefItem] = []
        for candidate in dedupedCandidates {
            guard seen.insert(candidate.norm).inserted else { continue }
            rawItems.append(ActiveTeamBriefItem(text: candidate.text, waiting: candidate.waiting))
        }

        let items = clipTeamBriefItems(rawItems, maxUnits: maxChars)
        guard !items.isEmpty else { return nil }
        return ActiveTeamWorkerBrief(
            text: items.map(\.text).joined(separator: teamBriefSep),
            items: items
        )
    }

    /// Resolves semantic brief text + kind for Layout D without guessing from text prefixes when `briefKind` is provided.
    /// When `teamWorkers` is supplied (Layout D "现在" rows), active collaboration worker task titles take priority.
    public static func resolveLayoutDBrief(
        session: CliSession,
        title: String,
        progressText: String? = nil,
        attentionError: String? = nil,
        attentionPhase: CliAttentionPhase? = nil,
        teamWorkers: [CliTeamWorkerView]? = nil,
        sessionsByKey: [CliSessionKey: CliSession]? = nil,
        pending: [CliSessionKey: Int]? = nil
    ) -> LayoutDBrief? {
        if let teamWorkers, !teamWorkers.isEmpty,
           let activeTeamBrief = resolveActiveTeamWorkerBrief(teamWorkers, sessionsByKey: sessionsByKey, pending: pending) {
            return LayoutDBrief(text: activeTeamBrief.text, kind: .done, items: activeTeamBrief.items)
        }
        if let rawBrief = safeSidebarSummary(session.brief),
           let deduped = dedupAgainstTitle(rawBrief, title: title) {
            if matchesProgressText(deduped, progressText: progressText) {
                return nil
            }
            let kind: CliBriefKind = session.briefKind ?? (attentionPhase == .error ? .error : .done)
            return LayoutDBrief(text: deduped, kind: kind)
        }
        if attentionPhase == .error {
            let friendly = attentionError.flatMap { CliTranscript.modelFailureReason($0) }
            let text = friendly ?? safeSidebarSummary(attentionError) ?? "出错了"
            return LayoutDBrief(text: text, kind: .error)
        }
        guard let fallback = dedupAgainstTitle(safeSidebarSummary(session.lastSummary), title: title) else {
            return nil
        }
        if matchesProgressText(fallback, progressText: progressText) {
            return nil
        }
        return LayoutDBrief(text: fallback, kind: .done)
    }

    // MARK: Layout D Grouping

    private static func branchTimeDescPrecedes(_ a: CliProjectOverviewBranch, _ b: CliProjectOverviewBranch) -> Bool {
        if a.root.lastActivityAt != b.root.lastActivityAt {
            return a.root.lastActivityAt > b.root.lastActivityAt
        }
        return compareUTF16(a.root.key, b.root.key)
    }

    private static func branchAttentionPriority(_ b: CliProjectOverviewBranch) -> Int {
        b.isOpen ? 3 : b.isError ? 2 : b.unread ? 1 : 0
    }

    /// Orders branches inside a project group:
    /// 1. Priority-picks the default exposed `limit` (4) rows so open / error / unread items are never folded away.
    /// 2. Sorts those default exposed rows by `lastActivityAt` desc, UTF-16 `key` asc.
    /// 3. Sorts the remaining overflow rows by `lastActivityAt` desc, UTF-16 `key` asc as well.
    public static func orderProjectGroupBranches(
        _ branches: [CliProjectOverviewBranch],
        limit: Int = projectGroupDefaultLimit
    ) -> [CliProjectOverviewBranch] {
        guard branches.count > 1 else { return branches }
        let prioritized = branches.sorted { a, b in
            let pa = branchAttentionPriority(a)
            let pb = branchAttentionPriority(b)
            if pa != pb { return pa > pb }
            return branchTimeDescPrecedes(a, b)
        }
        let cutoff = min(max(0, limit), prioritized.count)
        let featured = prioritized[..<cutoff].sorted(by: branchTimeDescPrecedes)
        let overflow = prioritized[cutoff...].sorted(by: branchTimeDescPrecedes)
        return featured + overflow
    }

    /// Returns true when a named project group is cold (>7 days inactive and has no open/error/unread/waiting/live items)
    /// and should be demoted into the bottom "其他" bucket.
    public static func isColdProjectGroup(
        latestAt: Int,
        openCount: Int,
        branches: [CliProjectOverviewBranch],
        now: Int,
        hasNowBranch: Bool,
        maxAgeMs: Int = coldProjectMaxAgeMs
    ) -> Bool {
        if hasNowBranch || openCount > 0 { return false }
        if branches.contains(where: { $0.isOpen || $0.isError || $0.unread || $0.waiting || $0.live }) {
            return false
        }
        return now - latestAt > maxAgeMs
    }

    public static func isColdProjectGroup(
        _ group: CliProjectOverviewGroup,
        now: Int,
        hasNowBranch: Bool,
        maxAgeMs: Int = coldProjectMaxAgeMs
    ) -> Bool {
        isColdProjectGroup(
            latestAt: group.latestAt,
            openCount: group.openCount,
            branches: group.branches,
            now: now,
            hasNowBranch: hasNowBranch,
            maxAgeMs: maxAgeMs
        )
    }

    private static func markDuplicateTitles(
        _ branches: inout [CliProjectOverviewBranch],
        titleOf: (CliSession) -> String
    ) {
        var counts: [String: Int] = [:]
        for branch in branches {
            let t = titleOf(branch.root).trimmingCharacters(in: .whitespacesAndNewlines)
            if !t.isEmpty { counts[t, default: 0] += 1 }
        }
        for i in branches.indices {
            let t = titleOf(branches[i].root).trimmingCharacters(in: .whitespacesAndNewlines)
            branches[i].duplicateTitle = !t.isEmpty && (counts[t] ?? 0) >= 2
        }
    }

    /// Builds Layout D ("现在" + project groups by `projectName` + "其他"):
    /// - Active/waiting main sessions move to `nowBranches` (waiting first) and never repeat below.
    /// - Remaining sessions with `projectName` group by `projectName`; cold groups (>7d with no open/error/unread/waiting/live) demote into `otherBranches`.
    /// - Active groups sort by latest activity desc, UTF-16 name asc; inside each group, priority-pick top 4 then sort featured and overflow by recency.
    /// - Remaining sessions go into `otherBranches`, sorted by recency.
    /// - Duplicate titles within the same group are flagged so overflow rows still show their brief.
    public static func buildProjectOverviewLayout(
        outline: [CliSessionOutline],
        sessionsByKey: [CliSessionKey: CliSession],
        isWaiting: (CliSession, [CliSessionOutline]) -> Bool,
        isLive: (CliSession, [CliSessionOutline]) -> Bool,
        isUnread: (CliSession) -> Bool,
        isError: (CliSession) -> Bool,
        isOpen: (CliSession) -> Bool,
        titleOf: (CliSession) -> String,
        projectNameOf: ((CliSession) -> String?)? = nil,
        allowRepoFallback: Bool = false,
        now: Int
    ) -> CliProjectOverviewLayout {
        var nowBranches: [CliProjectOverviewBranch] = []
        var nowProjectNames = Set<String>()
        var groupMap: [String: CliProjectOverviewGroup] = [:]
        var otherBranches: [CliProjectOverviewBranch] = []

        var i = 0
        while i < outline.count {
            var end = i + 1
            while end < outline.count && outline[end].depth > 0 { end += 1 }
            let entries = Array(outline[i..<end])
            i = end
            guard let root = sessionsByKey[entries[0].id] else { continue }

            let waiting = isWaiting(root, entries)
            let live = isLive(root, entries)
            let unread = isUnread(root)
            let isErrorFlag = isError(root)
            let isOpenFlag = isOpen(root)
            let rawPname = projectNameOf != nil
                ? projectNameOf?(root)
                : fallbackProjectName(for: root, allowRepoFallback: allowRepoFallback)
            let pname = rawPname?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""

            let branch = CliProjectOverviewBranch(
                root: root,
                waiting: waiting,
                live: live,
                unread: unread,
                isError: isErrorFlag,
                isOpen: isOpenFlag,
                duplicateTitle: false,
                entries: entries
            )

            if waiting || live {
                nowBranches.append(branch)
                if !pname.isEmpty { nowProjectNames.insert(pname) }
            } else if !pname.isEmpty {
                if var existing = groupMap[pname] {
                    existing.branches.append(branch)
                    if isOpenFlag { existing.openCount += 1 }
                    existing.latestAt = max(existing.latestAt, root.lastActivityAt)
                    groupMap[pname] = existing
                } else {
                    groupMap[pname] = CliProjectOverviewGroup(
                        key: pname,
                        name: pname,
                        openCount: isOpenFlag ? 1 : 0,
                        latestAt: root.lastActivityAt,
                        branches: [branch]
                    )
                }
            } else {
                otherBranches.append(branch)
            }
        }

        nowBranches.sort { a, b in
            if a.waiting != b.waiting { return a.waiting }
            return branchTimeDescPrecedes(a, b)
        }
        markDuplicateTitles(&nowBranches, titleOf: titleOf)

        var groups: [CliProjectOverviewGroup] = []
        for var group in groupMap.values {
            if isColdProjectGroup(group, now: now, hasNowBranch: nowProjectNames.contains(group.name)) {
                otherBranches.append(contentsOf: group.branches)
            } else {
                group.branches = orderProjectGroupBranches(group.branches, limit: projectGroupDefaultLimit)
                markDuplicateTitles(&group.branches, titleOf: titleOf)
                groups.append(group)
            }
        }
        groups.sort { a, b in
            if a.latestAt != b.latestAt { return a.latestAt > b.latestAt }
            return compareUTF16(a.name, b.name)
        }

        otherBranches.sort(by: branchTimeDescPrecedes)
        markDuplicateTitles(&otherBranches, titleOf: titleOf)

        return CliProjectOverviewLayout(
            nowBranches: nowBranches,
            groups: groups,
            otherBranches: otherBranches
        )
    }

    private static func branchContainsKey(
        _ branch: CliProjectOverviewBranch,
        selectedKey: CliSessionKey?
    ) -> Bool {
        guard let selectedKey, !selectedKey.isEmpty else { return false }
        if branch.root.key == selectedKey { return true }
        return branch.entries.contains { $0.id == selectedKey }
    }

    /// Resolves which branches in Layout D are visible, how many remain folded, and whether fold headers render.
    /// - `showAll` (search / filter / archive): expose all branches with no fold headers.
    /// - When project groups are empty and no "现在" session has a project name (via `fallbackProjectName`): expose "其他"
    ///   directly in ordinary style with no fold header.
    /// - Otherwise: top `limit` (4) per project group, "其他" folded by default, `expandedKeys` expands its section.
    /// - When `selectedKey` (or any child entry inside a branch) falls in a folded bucket: surface that branch in ordinary
    ///   style right before the fold header, decrement `foldedCount` by 1, and hide the fold header if `foldedCount` reaches 0.
    /// - Never mutates `expandedKeys` and never duplicates a branch across primary and expanded zones.
    public static func resolveVisibleOverview(
        _ layout: CliProjectOverviewLayout,
        expandedKeys: Set<String> = [],
        showAll: Bool = false,
        selectedKey: CliSessionKey? = nil,
        limit: Int = projectGroupDefaultLimit,
        allowRepoFallback: Bool = false
    ) -> VisibleOverviewLayout {
        let cutoffLimit = max(0, limit)
        let nowBranches = layout.nowBranches

        let groups: [VisibleOverviewGroup] = layout.groups.map { group in
            if showAll {
                let primaryBranches = group.branches
                return VisibleOverviewGroup(
                    group: group,
                    primaryBranches: primaryBranches,
                    expandedBranches: [],
                    visibleBranches: primaryBranches,
                    foldedCount: 0,
                    expanded: !primaryBranches.isEmpty,
                    showFoldToggle: false
                )
            }

            let cutoff = min(cutoffLimit, group.branches.count)
            let defaultBranches = Array(group.branches[..<cutoff])
            let overflowBranches = Array(group.branches[cutoff...])
            if overflowBranches.isEmpty {
                return VisibleOverviewGroup(
                    group: group,
                    primaryBranches: defaultBranches,
                    expandedBranches: [],
                    visibleBranches: defaultBranches,
                    foldedCount: 0,
                    expanded: false,
                    showFoldToggle: false
                )
            }

            if expandedKeys.contains(group.key) {
                return VisibleOverviewGroup(
                    group: group,
                    primaryBranches: defaultBranches,
                    expandedBranches: overflowBranches,
                    visibleBranches: defaultBranches + overflowBranches,
                    foldedCount: 0,
                    expanded: true,
                    showFoldToggle: true
                )
            }

            var promoted: [CliProjectOverviewBranch] = []
            var remaining: [CliProjectOverviewBranch] = []
            for branch in overflowBranches {
                if branchContainsKey(branch, selectedKey: selectedKey) {
                    promoted.append(branch)
                } else {
                    remaining.append(branch)
                }
            }
            let primaryBranches = defaultBranches + promoted
            return VisibleOverviewGroup(
                group: group,
                primaryBranches: primaryBranches,
                expandedBranches: [],
                visibleBranches: primaryBranches,
                foldedCount: remaining.count,
                expanded: false,
                showFoldToggle: !remaining.isEmpty
            )
        }

        let other: VisibleOverviewOther
        let otherBranches = layout.otherBranches
        let hasNamedNow = nowBranches.contains {
            fallbackProjectName(for: $0.root, allowRepoFallback: allowRepoFallback) != nil
        }
        if otherBranches.isEmpty {
            other = VisibleOverviewOther()
        } else if showAll {
            other = VisibleOverviewOther(
                primaryBranches: otherBranches,
                expandedBranches: [],
                visibleBranches: otherBranches,
                foldedCount: 0,
                expanded: true,
                showFoldToggle: false
            )
        } else if layout.groups.isEmpty && !hasNamedNow {
            other = VisibleOverviewOther(
                primaryBranches: otherBranches,
                expandedBranches: [],
                visibleBranches: otherBranches,
                foldedCount: 0,
                expanded: false,
                showFoldToggle: false
            )
        } else if expandedKeys.contains(otherGroupKey) {
            other = VisibleOverviewOther(
                primaryBranches: [],
                expandedBranches: otherBranches,
                visibleBranches: otherBranches,
                foldedCount: 0,
                expanded: true,
                showFoldToggle: true
            )
        } else {
            var promoted: [CliProjectOverviewBranch] = []
            var remaining: [CliProjectOverviewBranch] = []
            for branch in otherBranches {
                if branchContainsKey(branch, selectedKey: selectedKey) {
                    promoted.append(branch)
                } else {
                    remaining.append(branch)
                }
            }
            other = VisibleOverviewOther(
                primaryBranches: promoted,
                expandedBranches: [],
                visibleBranches: promoted,
                foldedCount: remaining.count,
                expanded: false,
                showFoldToggle: !remaining.isEmpty
            )
        }

        var visibleBranches: [CliProjectOverviewBranch] = []
        visibleBranches.append(contentsOf: nowBranches)
        for g in groups {
            visibleBranches.append(contentsOf: g.visibleBranches)
        }
        visibleBranches.append(contentsOf: other.visibleBranches)

        return VisibleOverviewLayout(
            nowBranches: nowBranches,
            groups: groups,
            other: other,
            visibleBranches: visibleBranches
        )
    }

    // MARK: Hover / Preview Overview Card

    private static func workerTone(_ status: CliTeamWorkerStatus) -> HoverCardSubtaskTone {
        switch status {
        case .running, .starting: .running
        case .waiting: .waiting
        case .reported: .reported
        case .failed: .failed
        case .stopped: .muted
        }
    }

    private static func workerPriority(_ status: CliTeamWorkerStatus) -> Int {
        switch status {
        case .waiting: 4
        case .running, .starting: 3
        case .failed: 2
        case .reported: 1
        case .stopped: 0
        }
    }

    /// Builds a compact, zero-fetch overview card from already-loaded sidebar list data.
    public static func buildHoverCardModel(
        session: CliSession,
        title: String,
        place: MainRowPlace? = nil,
        timeText: String? = nil,
        progress: MainRowProgress? = nil,
        waitingLine: String? = nil,
        attention: CliAttentionView? = nil,
        teamWorkers: [CliTeamWorkerView]? = nil,
        childSessions: [HoverCardChildSession]? = nil,
        useActiveWorkerBrief: Bool = false,
        sessionsByKey: [CliSessionKey: CliSession]? = nil,
        pending: [CliSessionKey: Int]? = nil
    ) -> HoverCardModel {
        let rawBrief = safeSidebarSummary(session.brief)
        let briefIsOpen: Bool = {
            guard let rawBrief else { return false }
            if let briefKind = session.briefKind { return briefKind == .open }
            return matches(openBriefPrefixRegex, in: rawBrief)
        }()
        let activeWorkerBrief: ActiveTeamWorkerBrief? = (useActiveWorkerBrief && teamWorkers?.isEmpty == false)
            ? resolveActiveTeamWorkerBrief(teamWorkers, sessionsByKey: sessionsByKey, pending: pending)
            : nil

        // 1. "正在做什么"
        let doing: String?
        if let statusLabel = progress?.statusLabel, !statusLabel.isEmpty,
           let text = progress?.text, !text.isEmpty {
            let sep = progress?.separator == .colon ? "：" : " · "
            doing = "\(statusLabel)\(sep)\(text)"
        } else if let statusLabel = progress?.statusLabel, !statusLabel.isEmpty {
            doing = statusLabel
        } else if let text = progress?.text, !text.isEmpty {
            doing = text
        } else {
            doing = dedupAgainstTitle(safeSidebarSummary(session.lastSummary), title: title)
        }

        // 2. "还差什么"
        var remaining: String? = nil
        if activeWorkerBrief == nil && briefIsOpen, let rawBrief {
            let stripped = replacingMatches(openBriefStripRegex, in: rawBrief, with: "")
                .trimmingCharacters(in: .whitespacesAndNewlines)
            remaining = stripped.isEmpty ? nil : stripped
        } else if let waitingLine, !waitingLine.isEmpty, let candidate = safeSidebarSummary(waitingLine) {
            if doing == nil || normalizeForCompare(candidate) != normalizeForCompare(doing!) {
                remaining = candidate
            }
        } else if attention?.phase == .decide, let question = attention?.dispatch?.question, !question.isEmpty {
            if let candidate = safeSidebarSummary(question),
               doing == nil || normalizeForCompare(candidate) != normalizeForCompare(doing!) {
                remaining = candidate
            }
        } else if activeWorkerBrief == nil, let rawBrief,
                  doing == nil || normalizeForCompare(rawBrief) != normalizeForCompare(doing!) {
            remaining = rawBrief
        }

        // 3. Top 5 subtasks & statuses (team workers first, then direct child sessions)
        var seenKeys = Set<String>()
        var allSubtasks: [HoverCardSubtask] = []
        if let teamWorkers, !teamWorkers.isEmpty {
            let sorted = teamWorkers.enumerated().sorted { lhs, rhs in
                let pa = workerPriority(lhs.element.status)
                let pb = workerPriority(rhs.element.status)
                if pa != pb { return pa > pb }
                if lhs.element.updatedAt != rhs.element.updatedAt {
                    return lhs.element.updatedAt > rhs.element.updatedAt
                }
                return lhs.offset < rhs.offset
            }
            for entry in sorted {
                let w = entry.element
                let k = (w.sessionKey?.isEmpty == false ? w.sessionKey! : w.id)
                guard seenKeys.insert(k).inserted else { continue }
                let subtaskTitle: String = !w.title.isEmpty ? w.title : (!w.name.isEmpty ? w.name : "子任务")
                allSubtasks.append(HoverCardSubtask(
                    key: k,
                    title: subtaskTitle,
                    statusLabel: w.status.label,
                    tone: workerTone(w.status)
                ))
            }
        }
        if let childSessions, !childSessions.isEmpty {
            for child in childSessions {
                guard seenKeys.insert(child.key).inserted else { continue }
                let tone: HoverCardSubtaskTone = switch child.state {
                case .running: .running
                case .waiting: .waiting
                case .idle, .stopped: .muted
                }
                let statusLabel: String = switch child.state {
                case .running: "运行中"
                case .waiting: "等你处理"
                case .idle, .stopped: "空闲"
                }
                allSubtasks.append(HoverCardSubtask(
                    key: child.key,
                    title: child.title.isEmpty ? "子会话" : child.title,
                    statusLabel: statusLabel,
                    tone: tone
                ))
            }
        }

        let subtasks = Array(allSubtasks.prefix(hoverSubtaskLimit))
        let moreSubtasks = max(0, allSubtasks.count - subtasks.count)

        return HoverCardModel(
            title: title,
            engine: session.engine,
            project: place?.full.isEmpty == false ? place?.full : nil,
            timeText: timeText?.isEmpty == false ? timeText : nil,
            doing: doing,
            doingBrief: activeWorkerBrief?.text,
            doingBriefItems: activeWorkerBrief?.items,
            remaining: remaining,
            subtasks: subtasks,
            moreSubtasks: moreSubtasks
        )
    }
}

// MARK: - Two-Line Trailing-Meta Truncation (UI-Independent Pure Algorithm)

/// Layout decision for fitting a multi-segment or plain overview string into at most two lines
/// while reserving `trailingWidth` at the right end of the last line for child count + timestamp.
public struct OverviewTwoLineTruncation: Sendable, Equatable, Hashable {
    public enum MetaPlacement: Sendable, Equatable, Hashable {
        /// Entire text + trailing meta fit together on line 1.
        case inlineLine1
        /// Text fits on line 1, but trailing meta does not; meta sits right-aligned on line 2.
        case metaOnlyLine2
        /// Text spans two lines and trailing meta fits on the right end of line 2 (with truncation if needed).
        case inlineLine2
    }

    /// Grapheme-aligned UTF-16 length (or substring) for line 1.
    public var line1: String
    /// Grapheme-aligned substring for line 2 (nil when text fits on line 1). Does NOT include the ellipsis.
    public var line2: String?
    /// True when line 2 was clipped to make room for `trailingWidth` and needs a trailing `"…"` rendered.
    public var truncated: Bool
    /// Where the trailing meta (child count + timestamp) sits relative to the text lines.
    public var metaPlacement: MetaPlacement
    /// Number of characters (`String.Index` offset in `text`) placed on line 1.
    public var line1EndOffset: Int
    /// Number of characters (`String.Index` offset in `text`) where line 2 begins (after skipped wrap whitespace).
    public var line2StartOffset: Int
    /// Number of characters (`String.Index` offset in `text`) placed on line 2 (excluding `"…"`).
    public var line2EndOffset: Int

    public init(
        line1: String,
        line2: String?,
        truncated: Bool,
        metaPlacement: MetaPlacement,
        line1EndOffset: Int,
        line2StartOffset: Int? = nil,
        line2EndOffset: Int
    ) {
        self.line1 = line1
        self.line2 = line2
        self.truncated = truncated
        self.metaPlacement = metaPlacement
        self.line1EndOffset = line1EndOffset
        self.line2StartOffset = line2StartOffset ?? line1EndOffset
        self.line2EndOffset = line2EndOffset
    }

    /// Full rendered line 2 string including `"…"` when `truncated` is true.
    public var renderedLine2: String? {
        guard let line2 else { return nil }
        return truncated ? line2 + "…" : line2
    }
}

/// Sanitized single-line waiting summary for one session's oldest active pending request,
/// carrying creation order so multi-child branch waiting resolution is deterministic and cacheable.
public struct CliSessionWaitingSummary: Sendable, Equatable, Hashable {
    public var line: String
    public var createdAt: Int
    public var requestId: String

    public init(line: String, createdAt: Int, requestId: String) {
        self.line = line
        self.createdAt = createdAt
        self.requestId = requestId
    }
}

public extension CliSessionOverview {
    /// Punctuation and whitespace stripped immediately before an appended ellipsis so truncated lines
    /// never read awkwardly (e.g. `"方案A，…"` -> `"方案A…"` or double ellipsis `"……"`).
    private static func isStrippedBeforeEllipsis(_ ch: Character) -> Bool {
        if ch.isWhitespace { return true }
        switch ch {
        case ",", "，", "、", ":", "：", "…":
            return true
        default:
            return false
        }
    }

    /// Pure, UI-independent two-line layout and grapheme-safe truncation solver.
    ///
    /// Given `text`, total available `width`, leading `prefixWidth` on line 1 (e.g. inline orange/blue dot),
    /// right-hand `trailingWidth` (child count + timestamp + gap), a system `suggestLineBreak` closure
    /// (returning the end character offset for a line starting at `startOffset` within `maxWidth`, e.g.
    /// backed by `CTTypesetterSuggestLineBreak`), and a `measure` closure returning the rendered width of
    /// any substring:
    /// - Fits on 1 line with trailing meta → `.inlineLine1`, no truncation.
    /// - Fits on 1 line without trailing meta → `.metaOnlyLine2`, no truncation.
    /// - Fits on 2 lines with trailing meta on line 2 → `.inlineLine2`, no truncation.
    /// - Exceeds 2 lines (or line 2 collides with `trailingWidth`) → `.inlineLine2`, `truncated = true`,
    ///   clipped strictly at Swift `Character` (extended grapheme cluster) boundaries and stripping trailing
    ///   commas, ideographic commas, colons, spaces, and ellipses before appending `ellipsis`.
    static func layoutTwoLinesWithTrailingMeta(
        text: String,
        width: Double,
        prefixWidth: Double = 0,
        trailingWidth: Double,
        gap: Double = 8,
        ellipsis: String = "…",
        suggestLineBreak: (_ startOffset: Int, _ maxWidth: Double) -> Int,
        measure: (String) -> Double
    ) -> OverviewTwoLineTruncation {
        let chars = Array(text)
        let count = chars.count
        guard count > 0, width > 0 else {
            return OverviewTwoLineTruncation(
                line1: text,
                line2: nil,
                truncated: false,
                metaPlacement: .inlineLine1,
                line1EndOffset: count,
                line2StartOffset: count,
                line2EndOffset: count
            )
        }

        let safePrefix = max(0, prefixWidth)
        let line1Budget = max(0, width - safePrefix)
        let reservedRight = trailingWidth > 0 ? (trailingWidth + max(0, gap)) : 0
        let totalWidth = measure(text)

        // Case 1: Fits completely on line 1 alongside trailing meta.
        if totalWidth + reservedRight <= line1Budget + 0.001 {
            return OverviewTwoLineTruncation(
                line1: text,
                line2: nil,
                truncated: false,
                metaPlacement: .inlineLine1,
                line1EndOffset: count,
                line2StartOffset: count,
                line2EndOffset: count
            )
        }

        // Case 2: Text alone fits on line 1, but trailing meta does not → meta drops to line 2 right.
        if totalWidth <= line1Budget + 0.001 {
            return OverviewTwoLineTruncation(
                line1: text,
                line2: nil,
                truncated: false,
                metaPlacement: .metaOnlyLine2,
                line1EndOffset: count,
                line2StartOffset: count,
                line2EndOffset: count
            )
        }

        // Helper: find largest prefix length in `chars[start..<count]` whose measured width <= `budget`
        // (optionally appending `suffix`). Always respects `Character` (grapheme cluster) boundaries.
        func maxFitCount(from start: Int, budget: Double, suffix: String = "") -> Int {
            guard start < count, budget > 0 else { return 0 }
            let remaining = count - start
            var lo = 0
            var hi = remaining
            while lo < hi {
                let mid = (lo + hi + 1) / 2
                let candidate = String(chars[start..<(start + mid)]) + suffix
                if measure(candidate) <= budget + 0.001 {
                    lo = mid
                } else {
                    hi = mid - 1
                }
            }
            return lo
        }

        func trimmedTrailingSpaces(_ end: Int, min minOffset: Int) -> Int {
            var idx = end
            while idx > minOffset && chars[idx - 1].isWhitespace {
                idx -= 1
            }
            return idx
        }

        // Delegate line 1 breaking to the system line-breaker (`suggestLineBreak`) so CJK kinsoku
        // punctuation rules and word wrapping follow platform typography. If the suggested line
        // overflows `line1Budget` when measured standalone (e.g. hanging punctuation like `）` or
        // safety margin), iteratively tighten the query width so the system breaker itself re-breaks
        // while preserving kinsoku rules.
        var queryWidth = line1Budget
        var rawLine1Break = 0
        var line1End = 0
        for _ in 0..<12 {
            guard queryWidth > 0 else { break }
            let suggested = min(count, max(0, suggestLineBreak(0, queryWidth)))
            guard suggested > 0 else { break }
            let trimmed = trimmedTrailingSpaces(suggested, min: 0)
            let candidateEnd = trimmed > 0 ? trimmed : suggested
            let candidate = String(chars[0..<candidateEnd])
            let w = measure(candidate)
            if w <= line1Budget + 0.001 {
                rawLine1Break = suggested
                line1End = candidateEnd
                break
            }
            let excess = w - line1Budget
            let nextWidth = min(queryWidth - max(1.0, excess + 1.0), queryWidth * 0.88)
            if nextWidth <= 0 || nextWidth >= queryWidth { break }
            queryWidth = nextWidth
        }

        // Fallback only when no system break fits within `line1Budget` (e.g. ultra-narrow container).
        if line1End == 0 {
            let fallbackFit = maxFitCount(from: 0, budget: line1Budget)
            line1End = max(1, fallbackFit)
            rawLine1Break = line1End
        }
        let line1 = String(chars[0..<line1End])

        // Skip leading spaces on line 2 (standard line-wrap behavior).
        var line2Start = max(rawLine1Break, line1End)
        while line2Start < count && chars[line2Start].isWhitespace {
            line2Start += 1
        }
        if line2Start >= count {
            let placement: OverviewTwoLineTruncation.MetaPlacement =
                (measure(line1) + reservedRight <= line1Budget + 0.001) ? .inlineLine1 : .metaOnlyLine2
            return OverviewTwoLineTruncation(
                line1: line1,
                line2: nil,
                truncated: false,
                metaPlacement: placement,
                line1EndOffset: line1End,
                line2StartOffset: count,
                line2EndOffset: count
            )
        }

        let line2Budget = max(0, width - reservedRight)
        let remainderEnd = trimmedTrailingSpaces(count, min: line2Start)
        let remainder = String(chars[line2Start..<remainderEnd])
        // Case 3: Remainder fits completely on line 2 alongside trailing meta → no truncation.
        if measure(remainder) <= line2Budget + 0.001 {
            return OverviewTwoLineTruncation(
                line1: line1,
                line2: remainder,
                truncated: false,
                metaPlacement: .inlineLine2,
                line1EndOffset: line1End,
                line2StartOffset: line2Start,
                line2EndOffset: remainderEnd
            )
        }

        // Case 4: Truncate line 2 with ellipsis so it never collides with trailing meta.
        let line2Fit = maxFitCount(from: line2Start, budget: line2Budget, suffix: ellipsis)
        var trimmedEnd = line2Start + line2Fit
        while trimmedEnd > line2Start && isStrippedBeforeEllipsis(chars[trimmedEnd - 1]) {
            trimmedEnd -= 1
        }
        while trimmedEnd > line2Start
            && measure(String(chars[line2Start..<trimmedEnd]) + ellipsis) > line2Budget + 0.001 {
            trimmedEnd -= 1
            while trimmedEnd > line2Start && isStrippedBeforeEllipsis(chars[trimmedEnd - 1]) {
                trimmedEnd -= 1
            }
        }
        let line2Text = trimmedEnd > line2Start ? String(chars[line2Start..<trimmedEnd]) : ""
        return OverviewTwoLineTruncation(
            line1: line1,
            line2: line2Text,
            truncated: true,
            metaPlacement: .inlineLine2,
            line1EndOffset: line1End,
            line2StartOffset: line2Start,
            line2EndOffset: trimmedEnd
        )
    }

    #if canImport(CoreText)
    /// Extra horizontal safety pad (in points) added to CoreText typographic line measurements so
    /// SwiftUI single-line `Text` rendering never clips or double-ellipsizes a computed line.
    static let coreTextSafetyMargin: Double = 2.0

    /// Measures single-line rendered width via CoreText with optional safety margin.
    static func measureCoreTextWidth(
        _ text: String,
        font: CTFont,
        safetyMargin: Double = coreTextSafetyMargin
    ) -> Double {
        guard !text.isEmpty else { return 0 }
        let attrs: [NSAttributedString.Key: Any] = [kCTFontAttributeName as NSAttributedString.Key: font]
        let attr = NSAttributedString(string: text, attributes: attrs)
        let line = CTLineCreateWithAttributedString(attr)
        return ceil(CTLineGetTypographicBounds(line, nil, nil, nil)) + max(0, safetyMargin)
    }

    /// Two-line layout and truncation backed by CoreText's `CTTypesetterSuggestLineBreak` for
    /// platform-native CJK kinsoku punctuation rules, English word wrapping, and grapheme safety.
    static func layoutTwoLinesWithCoreText(
        text: String,
        font: CTFont,
        width: Double,
        prefixWidth: Double = 0,
        trailingWidth: Double,
        gap: Double = 8,
        ellipsis: String = "…",
        safetyMargin: Double = coreTextSafetyMargin
    ) -> OverviewTwoLineTruncation {
        let pad = max(0, safetyMargin)
        let attrs: [NSAttributedString.Key: Any] = [kCTFontAttributeName as NSAttributedString.Key: font]
        let fullAttr = NSAttributedString(string: text, attributes: attrs)
        let typesetter = CTTypesetterCreateWithAttributedString(fullAttr)

        // Precompute UTF-16 offset for every Swift Character (extended grapheme cluster) boundary
        // so CoreText UTF-16 offsets always snap cleanly to complete grapheme clusters.
        var charStartUTF16: [Int] = []
        charStartUTF16.reserveCapacity(text.count + 1)
        var utf16Cursor = 0
        for ch in text {
            charStartUTF16.append(utf16Cursor)
            utf16Cursor += ch.utf16.count
        }
        charStartUTF16.append(utf16Cursor)
        let charCount = charStartUTF16.count - 1

        func utf16ToCharFloor(_ utf16Offset: Int) -> Int {
            var lo = 0
            var hi = charCount
            while lo < hi {
                let mid = (lo + hi + 1) / 2
                if charStartUTF16[mid] <= utf16Offset {
                    lo = mid
                } else {
                    hi = mid - 1
                }
            }
            return lo
        }

        return layoutTwoLinesWithTrailingMeta(
            text: text,
            width: width,
            prefixWidth: prefixWidth,
            trailingWidth: trailingWidth,
            gap: gap,
            ellipsis: ellipsis,
            suggestLineBreak: { startOffset, maxWidth in
                guard startOffset >= 0, startOffset < charCount else { return charCount }
                let effectiveBudget = maxWidth - pad
                guard effectiveBudget > 0 else { return startOffset }
                let startUTF16 = charStartUTF16[startOffset]
                let breakLen = CTTypesetterSuggestLineBreak(typesetter, startUTF16, effectiveBudget)
                guard breakLen > 0 else { return startOffset }
                let endUTF16 = min(utf16Cursor, startUTF16 + breakLen)
                return max(startOffset, utf16ToCharFloor(endUTF16))
            },
            measure: { segment in
                measureCoreTextWidth(segment, font: font, safetyMargin: pad)
            }
        )
    }
    #endif

    /// Returns the sanitized oldest pending waiting summary (`line`, `createdAt`, `requestId`) for `key`.
    static func pendingWaitingSummary(
        for key: CliSessionKey,
        in requests: CliRequestStore,
        now: Int
    ) -> CliSessionWaitingSummary? {
        let pending = requests.pending(key, now: now)
        guard let oldest = pending.min(by: { lhs, rhs in
            if lhs.view.createdAt != rhs.view.createdAt {
                return lhs.view.createdAt < rhs.view.createdAt
            }
            return lhs.view.id < rhs.view.id
        }) else {
            return nil
        }
        guard let line = safeSidebarSummary(WaitingItem(oldest.view).line) else { return nil }
        return CliSessionWaitingSummary(line: line, createdAt: oldest.view.createdAt, requestId: oldest.view.id)
    }

    /// Formats a session's live waiting request line using the exact same source (`WaitingItem(request).line`)
    /// as iPhone (`PhoneWaitingInbox`) and matching web's `waitingLines` + `safeSidebarSummary` sanitization.
    /// Picks the oldest pending request (`createdAt` ascending, then `id` ascending) in `requests` for `key`.
    static func pendingWaitingLine(
        for key: CliSessionKey,
        in requests: CliRequestStore,
        now: Int
    ) -> String? {
        pendingWaitingSummary(for: key, in: requests, now: now)?.line
    }

    /// Computes each ancestor session's branch waiting line from its waiting descendants in a single O(N) pass,
    /// mirroring web `SessionList.tsx`'s `branchWaitingLineByRoot` so individual rows never traverse `parentByKey`.
    /// Direct pending requests take priority over `session.waitingFor` fallbacks; among pending requests,
    /// the oldest `(createdAt, requestId)` wins deterministically.
    static func resolveBranchWaitingLines(
        sessions: [CliSession],
        parentByKey: [CliSessionKey: CliSessionKey],
        directWaitingSummaries: [CliSessionKey: CliSessionWaitingSummary]
    ) -> [CliSessionKey: String] {
        guard !parentByKey.isEmpty else { return [:] }

        struct Candidate {
            let line: String
            /// `0` for live pending request, `1` for `session.waitingFor` fallback.
            let tier: Int
            let createdAt: Int
            let requestId: String
            let lastActivityAt: Int
            let key: CliSessionKey

            func precedes(_ other: Candidate) -> Bool {
                if tier != other.tier { return tier < other.tier }
                if tier == 0 {
                    if createdAt != other.createdAt { return createdAt < other.createdAt }
                    if requestId != other.requestId { return CliSessionOverview.compareUTF16(requestId, other.requestId) }
                } else {
                    if lastActivityAt != other.lastActivityAt { return lastActivityAt > other.lastActivityAt }
                }
                return CliSessionOverview.compareUTF16(key, other.key)
            }
        }

        var bestByAncestor: [CliSessionKey: Candidate] = [:]
        var handledKeys = Set<CliSessionKey>()

        func propagate(_ candidate: Candidate) {
            var seen = Set<CliSessionKey>([candidate.key])
            var cursor = parentByKey[candidate.key]
            while let ancestor = cursor, seen.insert(ancestor).inserted {
                if let existing = bestByAncestor[ancestor] {
                    if candidate.precedes(existing) {
                        bestByAncestor[ancestor] = candidate
                    }
                } else {
                    bestByAncestor[ancestor] = candidate
                }
                cursor = parentByKey[ancestor]
            }
        }

        for session in sessions {
            guard parentByKey[session.key] != nil else { continue }
            handledKeys.insert(session.key)
            if let summary = directWaitingSummaries[session.key] {
                propagate(Candidate(
                    line: summary.line,
                    tier: 0,
                    createdAt: summary.createdAt,
                    requestId: summary.requestId,
                    lastActivityAt: session.lastActivityAt,
                    key: session.key
                ))
            } else if session.state == .waiting,
                      let fallback = safeSidebarSummary(session.waitingFor) {
                propagate(Candidate(
                    line: fallback,
                    tier: 1,
                    createdAt: Int.max,
                    requestId: "",
                    lastActivityAt: session.lastActivityAt,
                    key: session.key
                ))
            }
        }

        // Also cover any pending request whose key is attached in `parentByKey` even if omitted from `sessions`.
        for (key, summary) in directWaitingSummaries where !handledKeys.contains(key) && parentByKey[key] != nil {
            propagate(Candidate(
                line: summary.line,
                tier: 0,
                createdAt: summary.createdAt,
                requestId: summary.requestId,
                lastActivityAt: 0,
                key: key
            ))
        }

        return bestByAncestor.mapValues(\.line)
    }

    /// Formats a session's branch waiting line across its own pending requests and any waiting descendants
    /// (mirroring web `SessionList.tsx`'s `branchWaitingLineByRoot`), falling back to sanitized `waitingFor`.
    static func resolveSessionWaitingLine(
        for key: CliSessionKey,
        sessionsByKey: [CliSessionKey: CliSession],
        parentByKey: [CliSessionKey: CliSessionKey] = [:],
        requests: CliRequestStore,
        now: Int
    ) -> String? {
        if let direct = pendingWaitingLine(for: key, in: requests, now: now) {
            return direct
        }
        if let session = sessionsByKey[key], session.state == .waiting,
           let directWaitingFor = safeSidebarSummary(session.waitingFor) {
            return directWaitingFor
        }
        // Check direct/nested descendants attached to `key` when a child holds the pending request.
        guard !parentByKey.isEmpty else { return nil }
        var oldestChildReq: CliRequest?
        var fallbackChildLine: String?
        for (childKey, _) in parentByKey where childKey != key {
            var cursor: CliSessionKey? = parentByKey[childKey]
            var seen = Set<CliSessionKey>([childKey])
            var belongsToBranch = false
            while let p = cursor, seen.insert(p).inserted {
                if p == key {
                    belongsToBranch = true
                    break
                }
                cursor = parentByKey[p]
            }
            guard belongsToBranch else { continue }
            for record in requests.pending(childKey, now: now) {
                if let current = oldestChildReq {
                    if record.view.createdAt < current.createdAt
                        || (record.view.createdAt == current.createdAt && record.view.id < current.id) {
                        oldestChildReq = record.view
                    }
                } else {
                    oldestChildReq = record.view
                }
            }
            if fallbackChildLine == nil,
               let child = sessionsByKey[childKey], child.state == .waiting,
               let line = safeSidebarSummary(child.waitingFor) {
                fallbackChildLine = line
            }
        }
        if let oldestChildReq, let clean = safeSidebarSummary(WaitingItem(oldestChildReq).line) {
            return clean
        }
        return fallbackChildLine
    }
}

// MARK: - Main Row Progress Formatting (Shared by Web / iPhone / iPad / Mac)

public extension CliSessionOverview {
    /// Formats a raw waiting line (from `WaitingItem.line` / `pendingWaitingLine`) into `(statusLabel, separator, text)`
    /// matching web's `formatWaitingLine` in `session-overview.ts`:
    /// - `"要运行 cmd"` → `("等你批准", .colon, "cmd")`
    /// - `"要修改/改动/使用 ..."` → `("等你批准", .colon, "修改/改动/使用 ...")`
    /// - `"需要你的批准" / "要运行命令" / "要修改文件"` → `("等你处理", .colon, line)`
    /// - question → `("问你", .colon, line)`
    /// - other → `("等你处理", .colon, line)`
    static func formatWaitingProgressLine(
        _ rawLine: String,
        asked: Int
    ) -> (label: String, separator: MainRowProgressSeparator?, text: String?)? {
        guard let line = safeSidebarSummary(rawLine) else { return nil }
        let suffix = asked > 1 ? " \(asked)" : ""
        if line.hasPrefix("要运行 ") {
            let cmd = String(line.dropFirst(4)).trimmingCharacters(in: .whitespacesAndNewlines)
            return ("等你批准\(suffix)", .colon, cmd.isEmpty ? "执行命令" : cmd)
        }
        if line.range(of: #"^要(?:修改|改动|使用) "#, options: .regularExpression) != nil {
            let rest = String(line.dropFirst(1)).trimmingCharacters(in: .whitespacesAndNewlines)
            return ("等你批准\(suffix)", .colon, rest)
        }
        if line == "需要你的批准" || line == "要运行命令" || line == "要修改文件" {
            return ("等你处理\(suffix)", .colon, line)
        }
        if asked <= 1 && line.range(of: #"^(?:等待|等你|需要你)"#, options: .regularExpression) != nil {
            return (line, nil, nil)
        }
        let isQuestion = line.hasSuffix("？") || line.hasSuffix("?")
            || line.range(of: #"^(?:用|选|是否|要不要|请确认|接下来|哪)"#, options: .regularExpression) != nil
        return (isQuestion ? "问你\(suffix)" : "等你处理\(suffix)", .colon, line)
    }
}

