import Foundation

// Multi-agent collaboration ("协作", code name `team`) models, wire parsers, transcript card
// extraction and lead/worker lookup indexes. Ported from `shared/cli-team.ts` and `src/personal/cli-agents/team.ts`.

public enum CliTeamRunStatus: String, Codable, Sendable, Hashable {
    case active, paused, finished, cancelled

    public var label: String {
        switch self {
        case .active: "进行中"
        case .paused: "已暂停"
        case .finished: "已完成"
        case .cancelled: "已结束"
        }
    }

    public var isLive: Bool { self == .active || self == .paused }
}

public enum CliTeamWorkerStatus: String, Codable, Sendable, Hashable {
    case starting, running, waiting, reported, stopped, failed

    public var label: String {
        switch self {
        case .starting: "启动中"
        case .running: "工作中"
        case .waiting: "等你处理"
        case .reported: "已汇报"
        case .stopped: "已停止"
        case .failed: "失败"
        }
    }

    public var isLive: Bool { self == .starting || self == .running || self == .waiting }
    public var isWorking: Bool { self == .starting || self == .running }
    /// Failed collaborators are hidden from UI lists/panels while kept in the ledger for auditing.
    public var isVisible: Bool { self != .failed }
}

public enum CliTeamDispatchMode: String, Codable, Sendable, Hashable, CaseIterable {
    case prompt, auto, off

    public var label: String {
        switch self {
        case .prompt: "用户提出时"
        case .auto: "Agent 可自行派活"
        case .off: "关闭"
        }
    }

    public var hint: String {
        switch self {
        case .prompt: "你在对话中提出协作后，由主会话自行拆解和派活"
        case .auto: "主会话认为需要时，可主动开启协作并派活"
        case .off: "禁止所有会话派活"
        }
    }
}

public struct CliTeamFindingCount: Sendable, Hashable, Codable, Identifiable {
    public var severity: String
    public var label: String
    public var count: Int
    public var id: String { severity }

    public init(severity: String, label: String, count: Int) {
        self.severity = severity; self.label = label; self.count = count
    }
}

public struct CliTeamFinding: Sendable, Hashable, Codable, Identifiable {
    public var severity: String
    public var file: String
    public var line: Int?
    public var issue: String
    public var id: String { "\(file):\(line ?? -1):\(issue.prefix(32))" }

    public var severityLabel: String {
        CliTeamBriefing.normalizeFindingSeverity(severity).label
    }

    public init(severity: String = "medium", file: String, line: Int? = nil, issue: String) {
        self.severity = severity; self.file = file; self.line = line; self.issue = issue
    }
}

/// Concise report/review briefing extraction ported from `shared/cli-team.ts`.
public enum CliTeamBriefing {
    private static let severityOrder: [String: Int] = [
        "p0": 0, "p1": 1, "p2": 2, "p3": 3, "high": 4, "medium": 5, "low": 6,
    ]
    private static let teamHeaderPattern = #"^\s*(?:\[NexAgent team\]\s+From\s+[^\n]+|\[来自协作 Team，不是用户本人\])(?:\r?\n)*"#
    private static let teamWorkerRulesPattern = #"^\s*协作规则\s*[:：]\s*(?:\r?\n-\s[^\n]*)+(?:\r?\n)*"#
    private static let teamPointerPattern = #"^\s*\[NexAgent\]\s+(?:The lead assigned you a task\.[\s\S]*|You have \d+ new team messages?\.[\s\S]*)$"#
    private static let teamFooterPattern = #"(?:\r?\n)+(?:如需跟进请运行|如果修改请运行|主控提示（|答复方式：|完成后请(?:再次)?运行|全部完成后运行)[^\n]*\s*$"#
    private static let reviewStopHeadingPattern = #"^(?:#{1,6}\s*|\*\*)?(?:验证范围|测试范围|测试情况|测试结果|复现环境|环境说明|验证记录|检查范围|详细过程|详细日志|verification(?:\s+scope)?|test(?:ing)?(?:\s+scope|\s+plan)?|environment)\b"#
    private static let reportStopHeadingPattern = #"^(?:#{1,6}\s*|\*\*)?(?:验证范围|详细日志|完整输出|修改细节|verification(?:\s+scope)?|detailed\s+logs?|raw\s+output)\b"#
    private static let taskMetaLinePattern = #"^(?:任务|目录|工作目录|基线提交(?:（[^）]*）)?|工人代号|角色)\s*[:：]\s*[^\n]*$"#
    private static let taskSpecHeadingPattern = #"^#{1,6}\s*(?:当前任务\s*[:：].*|任务说明|任务详情)\s*$"#
    private static let taskGoalLinePattern = #"^(?:[-*•]\s*|\d+[.)、]\s*)?(?:\*\*)?(?:任务目标|目标|目的|goal|objective)\s*[:：]\s*(.+)$"#
    private static let taskGoalHeadingPattern = #"^#{1,6}\s*(?:任务目标|目标|目的|goal|objective)\b"#
    private static let taskActionPrefixPattern = #"^(?:\*\*)?(?:任务内容|要做什么|工作内容|执行内容|具体任务|修改要求|要求|摘要|简报|说明|scope|summary|tasks?)\s*[:：]\s*(.+)$"#
    private static let taskStopHeadingPattern = #"^(?:#{1,6}\s*|\*\*)?(?:约束|限制|注意事项|输出要求|汇报要求|验证范围|验收标准|参考资料|背景细节|constraints?|notes?|references?)\b"#
    private static let blockerLinePattern = #"^(?:[-*•]\s*|\d+[.)、]\s*)?(?:\*\*)?(?:阻塞原因|失败原因|异常原因|报错原因|卡点|阻塞|blocker|blocked(?:\s+by)?|failure(?:\s+reason)?)\s*[:：]\s*(.+)$"#
    private static let blockerHeadingPattern = #"^#{1,6}\s*(?:阻塞原因|失败原因|异常原因|阻塞|卡点|blocker|blocked(?:\s+by)?)\b"#
    private static let needsHelpLinePattern = #"^(?:[-*•]\s*|\d+[.)、]\s*)?(?:\*\*)?(?:需要协助|需协助|需要支持|需要确认|需要决策|需要主控|待确认|协助需求|请求协助|needs?(?:\s+help|\s+assistance|\s+input|\s+decision)?|help\s+needed|action\s+needed)\s*[:：]\s*(.+)$"#
    private static let needsHelpHeadingPattern = #"^#{1,6}\s*(?:需要协助|需协助|需要支持|需要确认|需要决策|协助需求|needs?\s+help|help\s+needed|action\s+needed)\b"#
    private static let blockerHintPattern = #"(?:阻塞|失败|无法|未能|超时|缺少|缺失|拒绝|不可达|报错|错误|异常|未通过|中断|停止|未汇报|待确认|blocked|failed|error|timeout|missing|denied|cannot)"#
    private static let needsHelpHintPattern = #"(?:需要[^。！？\n]{0,16}(?:协助|确认|支持|决策|提供|授权)|请(?:确认|协助|提供|决定|处理)|等待[^。！？\n]{0,16}(?:确认|处理|回复)|needs?\s+(?:help|input|decision|approval)|please\s+(?:confirm|provide|approve))"#
    private static let findingLinePattern = #"^\s*(?:\d+[.)、]|[-*•])\s*(?:\*\*)?(?:\[(P[0-3]|critical|high|medium|low|阻塞|严重|高|中|低)\]|(P[0-3]|critical|high|medium|low)(?=(?:\*\*)?[\s:：\-–—）)\u4e00-\u9fff])|(阻塞|严重|高|中|低)(?=优先级|(?:\*\*)?[\s:：\-–—）)]))"#
    private static let conclusionLinePattern = #"^(?:\*\*)?(?:交付结论|审查结论|复审结论|总体结论|结论|摘要|简报|总结|summary|verdict|conclusion)\s*[:：]\s*(.+)$"#

    public static func normalizeFindingSeverity(_ raw: String) -> (severity: String, label: String) {
        let clean = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        switch clean {
        case "p0", "critical", "blocker", "阻塞": return ("p0", "P0")
        case "p1", "严重": return ("p1", "P1")
        case "p2": return ("p2", "P2")
        case "p3": return ("p3", "P3")
        case "high", "高": return ("high", "高")
        case "medium", "中": return ("medium", "中")
        case "low", "低": return ("low", "低")
        default:
            let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            return (clean.isEmpty ? "medium" : clean, trimmed.isEmpty ? "中" : trimmed.uppercased())
        }
    }

    /// Returns true when `text` is only a machine-directed pointer line (`Run nex task` / `Run nex inbox`).
    public static func isPointerLine(_ text: String) -> Bool {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, let re = try? NSRegularExpression(pattern: teamPointerPattern) else { return false }
        return re.firstMatch(in: trimmed, range: NSRange(trimmed.startIndex..., in: trimmed)) != nil
    }

    /// Strips machine-directed `[NexAgent team] From ...` headers, worker-rules preambles, and LLM command-hint footers.
    public static func stripFraming(_ text: String) -> String {
        var out = text.trimmingCharacters(in: .whitespacesAndNewlines)
        out = out.replacingOccurrences(of: teamHeaderPattern, with: "", options: .regularExpression)
        out = out.replacingOccurrences(of: teamWorkerRulesPattern, with: "", options: .regularExpression)
        for _ in 0..<3 {
            let next = out.replacingOccurrences(of: teamFooterPattern, with: "", options: .regularExpression)
            if next == out { break }
            out = next
        }
        return out.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private static func stripMarkdownLine(_ line: String) -> String {
        line
            .replacingOccurrences(of: #"^\s*#{1,6}\s+"#, with: "", options: .regularExpression)
            .replacingOccurrences(of: #"\*\*([^*]+)\*\*"#, with: "$1", options: .regularExpression)
            .replacingOccurrences(of: #"__([^_]+)__"#, with: "$1", options: .regularExpression)
            .replacingOccurrences(of: #"`([^`]+)`"#, with: "$1", options: .regularExpression)
            .replacingOccurrences(of: #"\s+"#, with: " ", options: .regularExpression)
            .trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private static func clip(_ text: String, max: Int) -> String {
        let clean = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard clean.count > max else { return clean }
        let prefix = String(clean.prefix(max - 1))
        let trimmedEnd = prefix.replacingOccurrences(of: #"\s+$"#, with: "", options: .regularExpression)
        return trimmedEnd + "…"
    }

    public static func summarizeFindingCounts(findings: [CliTeamFinding] = [], fallbackText: String? = nil) -> [CliTeamFindingCount] {
        var counts: [String: CliTeamFindingCount] = [:]
        func add(_ raw: String) {
            let norm = normalizeFindingSeverity(raw)
            if var existing = counts[norm.severity] {
                existing.count += 1
                counts[norm.severity] = existing
            } else {
                counts[norm.severity] = CliTeamFindingCount(severity: norm.severity, label: norm.label, count: 1)
            }
        }
        if !findings.isEmpty {
            for f in findings { add(f.severity.isEmpty ? "medium" : f.severity) }
        } else if let fallbackText, !fallbackText.isEmpty {
            let cleaned = stripFraming(fallbackText)
            let stopRe = try? NSRegularExpression(pattern: reviewStopHeadingPattern, options: .caseInsensitive)
            let findRe = try? NSRegularExpression(pattern: findingLinePattern, options: .caseInsensitive)
            var inCode = false
            for rawLine in cleaned.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline) {
                let line = String(rawLine)
                let trimmed = line.trimmingCharacters(in: .whitespaces)
                if trimmed.hasPrefix("```") { inCode.toggle(); continue }
                if inCode { continue }
                if let stopRe, stopRe.firstMatch(in: trimmed, range: NSRange(trimmed.startIndex..., in: trimmed)) != nil { break }
                if let findRe, let m = findRe.firstMatch(in: line, range: NSRange(line.startIndex..., in: line)) {
                    for g in 1...3 {
                        if let r = Range(m.range(at: g), in: line) {
                            add(String(line[r]))
                            break
                        }
                    }
                }
            }
        }
        return counts.values.sorted { a, b in
            let oa = severityOrder[a.severity] ?? 99
            let ob = severityOrder[b.severity] ?? 99
            if oa != ob { return oa < ob }
            return a.label.localizedStandardCompare(b.label) == .orderedAscending
        }
    }

    public static func formatFindingCountsSummary(_ counts: [CliTeamFindingCount]) -> String {
        guard !counts.isEmpty else { return "未发现问题" }
        let parts = counts.map { entry -> String in
            let isP = entry.label.range(of: #"^P\d$"#, options: [.regularExpression, .caseInsensitive]) != nil
            return isP ? "\(entry.count) 个 \(entry.label)" : "\(entry.count) 个\(entry.label)优先级"
        }
        return "发现 \(parts.joined(separator: "、"))问题"
    }

    public static func buildReportBrief(
        brief: String?,
        body: String?,
        findings: [CliTeamFinding],
        isReview: Bool,
        outcome: String?
    ) -> (brief: String, findingCounts: [CliTeamFindingCount]) {
        let cleanedBody = body.map(stripFraming) ?? ""
        let findingCounts = summarizeFindingCounts(findings: findings, fallbackText: isReview ? cleanedBody : nil)

        let explicit = brief.map(stripFraming) ?? ""
        if !explicit.isEmpty {
            let lines = explicit
                .split(whereSeparator: \.isNewline)
                .map { $0.trimmingCharacters(in: .whitespaces) }
                .filter { !$0.isEmpty }
                .prefix(4)
            return (clip(lines.joined(separator: "\n"), max: 320), findingCounts)
        }

        let stopRe = try? NSRegularExpression(pattern: isReview ? reviewStopHeadingPattern : reportStopHeadingPattern, options: .caseInsensitive)
        let findRe = try? NSRegularExpression(pattern: findingLinePattern, options: .caseInsensitive)
        let conclRe = try? NSRegularExpression(pattern: conclusionLinePattern, options: .caseInsensitive)

        var contentLines: [String] = []
        var inCode = false
        for raw in cleanedBody.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline) {
            let trimmed = raw.trimmingCharacters(in: .whitespaces)
            if trimmed.hasPrefix("```") { inCode.toggle(); continue }
            if inCode || trimmed.isEmpty { continue }
            if let stopRe, stopRe.firstMatch(in: trimmed, range: NSRange(trimmed.startIndex..., in: trimmed)) != nil { break }
            contentLines.append(trimmed)
        }

        func conclusionText(_ line: String) -> String? {
            guard let conclRe, let m = conclRe.firstMatch(in: line, range: NSRange(line.startIndex..., in: line)),
                  let r = Range(m.range(at: 1), in: line) else { return nil }
            let val = line[r].trimmingCharacters(in: .whitespaces)
            return val.isEmpty ? nil : val
        }

        func isFindingLine(_ line: String) -> Bool {
            guard let findRe else { return false }
            return findRe.firstMatch(in: line, range: NSRange(line.startIndex..., in: line)) != nil
        }

        if isReview {
            for line in contentLines {
                let clean = stripMarkdownLine(line)
                if let verdict = conclusionText(clean) {
                    return (clip(verdict, max: 160), findingCounts)
                }
            }
            let proseCandidates = contentLines.filter { $0.range(of: #"^#{1,6}\s"#, options: .regularExpression) == nil && !isFindingLine($0) }
            if let prose = proseCandidates.first {
                let clean = stripMarkdownLine(prose)
                let nextProse = proseCandidates.dropFirst().first
                let hasPunct = clean.range(of: #"[。！？.!?]"#, options: .regularExpression) != nil
                let chosen = (clean.count <= 24 && !hasPunct && nextProse != nil) ? stripMarkdownLine(nextProse!) : clean
                if !chosen.isEmpty { return (clip(chosen, max: 160), findingCounts) }
            }
            if !findingCounts.isEmpty {
                return ("\(formatFindingCountsSummary(findingCounts))，详情可点进会话查看。", findingCounts)
            }
            let fallback = contentLines.first.map(stripMarkdownLine) ?? ""
            let chosen = !fallback.isEmpty ? fallback : (outcome == "failed" ? "审查未能完成" : "审查完成，未发现阻塞问题。")
            return (clip(chosen, max: 160), findingCounts)
        }

        var picked: [String] = []
        for (i, line) in contentLines.enumerated() {
            let isHeading = line.range(of: #"^#{1,6}\s"#, options: .regularExpression) != nil
            let clean = stripMarkdownLine(line)
            if clean.isEmpty { continue }
            if isHeading && i == 0 && contentLines.count > 1 { continue }
            if isHeading {
                if !picked.isEmpty { break }
                continue
            }
            let bulletPrefix = #"^\s*(?:[-*•]|\d+[.)、])\s+"#
            if line.range(of: bulletPrefix, options: .regularExpression) != nil {
                let bulletBody = stripMarkdownLine(line.replacingOccurrences(of: bulletPrefix, with: "", options: .regularExpression))
                if bulletBody.isEmpty { continue }
                let firstSentence = firstSentenceOf(bulletBody)
                picked.append("- \(clip(firstSentence, max: 90))")
            } else {
                let sentence = conclusionText(clean) ?? clean
                picked.append(clip(sentence, max: 140))
            }
            if picked.count >= 3 { break }
        }
        let joined = picked.joined(separator: "\n")
        let fallback = outcome == "failed" ? "任务执行失败" : "任务已完成。"
        return (clip(joined.isEmpty ? fallback : joined, max: 280), findingCounts)
    }

    private static func firstSentenceOf(_ text: String) -> String {
        if let r = text.range(of: #"(?:[。！？；]\s*|[.!?]\s+)"#, options: .regularExpression) {
            return String(text[..<r.upperBound]).trimmingCharacters(in: .whitespaces)
        }
        return text
    }

    private static func normalizeComparable(_ text: String) -> String {
        stripMarkdownLine(text)
            .replacingOccurrences(of: #"[。！？.!?；;：:]+$"#, with: "", options: .regularExpression)
            .lowercased()
    }

    private static func matches(_ re: NSRegularExpression?, _ line: String) -> Bool {
        guard let re else { return false }
        return re.firstMatch(in: line, range: NSRange(line.startIndex..., in: line)) != nil
    }

    private static func captureFirst(_ re: NSRegularExpression?, _ line: String) -> String? {
        guard let re,
              let m = re.firstMatch(in: line, range: NSRange(line.startIndex..., in: line)),
              m.numberOfRanges > 1,
              let r = Range(m.range(at: 1), in: line) else { return nil }
        let value = line[r].trimmingCharacters(in: .whitespacesAndNewlines)
        return value.isEmpty ? nil : value
    }

    /// Builds a concise task goal & action summary ("目标" + "内容") for dispatch and follow-up cards.
    public static func buildTaskBrief(
        title: String?,
        goal explicitGoalInput: String?,
        brief explicitBriefInput: String?,
        body: String?
    ) -> (goal: String?, brief: String) {
        let cleanTitle = title.map(stripMarkdownLine) ?? ""
        let cleanedBody: String = {
            guard let body, !body.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty, !isPointerLine(body) else { return "" }
            return stripFraming(body)
        }()
        let explicitGoal = explicitGoalInput.map { clip(stripMarkdownLine(stripFraming($0)), max: 140) } ?? ""
        let explicitBrief = explicitBriefInput.map(stripFraming) ?? ""

        let metaRe = try? NSRegularExpression(pattern: taskMetaLinePattern)
        let specRe = try? NSRegularExpression(pattern: taskSpecHeadingPattern)
        let goalLineRe = try? NSRegularExpression(pattern: taskGoalLinePattern, options: .caseInsensitive)
        let goalHeadRe = try? NSRegularExpression(pattern: taskGoalHeadingPattern, options: .caseInsensitive)
        let actionRe = try? NSRegularExpression(pattern: taskActionPrefixPattern, options: .caseInsensitive)
        let stopHeadRe = try? NSRegularExpression(pattern: taskStopHeadingPattern, options: .caseInsensitive)

        var contentLines: [String] = []
        var inCode = false
        var pastLeadingMeta = false
        for raw in cleanedBody.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline) {
            let trimmed = raw.trimmingCharacters(in: .whitespaces)
            if trimmed.hasPrefix("```") { inCode.toggle(); continue }
            if inCode || trimmed.isEmpty { continue }
            if !pastLeadingMeta && (matches(metaRe, trimmed) || matches(specRe, trimmed)) { continue }
            pastLeadingMeta = true
            contentLines.append(trimmed)
        }

        var goal = explicitGoal
        var goalLineIndex = -1
        if goal.isEmpty {
            for (i, line) in contentLines.enumerated() {
                if let inline = captureFirst(goalLineRe, line) {
                    let extracted = stripMarkdownLine(inline)
                    if !extracted.isEmpty {
                        goal = clip(extracted, max: 140)
                        goalLineIndex = i
                        break
                    }
                }
                if matches(goalHeadRe, line) {
                    for j in (i + 1)..<contentLines.count {
                        let candidate = contentLines[j]
                        if candidate.range(of: #"^#{1,6}\s"#, options: .regularExpression) != nil { break }
                        let clean = stripMarkdownLine(candidate.replacingOccurrences(of: #"^\s*(?:[-*•]|\d+[.)、])\s+"#, with: "", options: .regularExpression))
                        if !clean.isEmpty {
                            goal = clip(clean, max: 140)
                            goalLineIndex = j
                            break
                        }
                    }
                    if !goal.isEmpty { break }
                }
            }
        }
        if goal.isEmpty && !cleanTitle.isEmpty {
            goal = clip(cleanTitle, max: 120)
        }

        if !explicitBrief.isEmpty {
            let lines = explicitBrief
                .split(whereSeparator: \.isNewline)
                .map { $0.trimmingCharacters(in: .whitespaces) }
                .filter { !$0.isEmpty }
                .prefix(4)
            return (goal.nilIfEmpty, clip(lines.joined(separator: "\n"), max: 320))
        }

        let comparableGoal = goal.isEmpty ? "" : normalizeComparable(goal)
        let comparableTitle = cleanTitle.isEmpty ? "" : normalizeComparable(cleanTitle)
        var picked: [String] = []
        var inGoalSection = false
        let bulletPrefix = #"^\s*(?:[-*•]|\d+[.)、])\s+"#
        for (i, line) in contentLines.enumerated() {
            let isHeading = line.range(of: #"^#{1,6}\s"#, options: .regularExpression) != nil
            if isHeading {
                if matches(goalHeadRe, line) {
                    inGoalSection = true
                    continue
                }
                inGoalSection = false
                if matches(stopHeadRe, line) {
                    if !picked.isEmpty { break }
                    continue
                }
                if !picked.isEmpty { break }
                continue
            }
            if i == goalLineIndex || inGoalSection { continue }
            if matches(stopHeadRe, line) {
                if !picked.isEmpty { break }
                continue
            }
            let clean = stripMarkdownLine(line)
            if clean.isEmpty { continue }
            let comparable = normalizeComparable(clean)
            if !comparable.isEmpty && (comparable == comparableGoal || comparable == comparableTitle) { continue }

            if line.range(of: bulletPrefix, options: .regularExpression) != nil {
                let bulletBody = stripMarkdownLine(line.replacingOccurrences(of: bulletPrefix, with: "", options: .regularExpression))
                if bulletBody.isEmpty { continue }
                picked.append("- \(clip(firstSentenceOf(bulletBody), max: 95))")
            } else {
                let sentence = captureFirst(actionRe, clean) ?? clean
                picked.append(clip(sentence, max: 140))
            }
            if picked.count >= 3 { break }
        }

        if picked.isEmpty, !contentLines.isEmpty {
            for (idx, line) in contentLines.enumerated() {
                if idx == goalLineIndex || line.range(of: #"^#{1,6}\s"#, options: .regularExpression) != nil { continue }
                let clean = stripMarkdownLine(line)
                if !clean.isEmpty && normalizeComparable(clean) != comparableGoal {
                    let strippedBullet = stripMarkdownLine(line.replacingOccurrences(of: bulletPrefix, with: "", options: .regularExpression))
                    picked.append(clip(strippedBullet, max: 160))
                    break
                }
            }
        }

        return (goal.nilIfEmpty, clip(picked.joined(separator: "\n"), max: 280))
    }

    /// Extracts concise blocker reason ("阻塞原因") and assistance needed ("需要协助") for report/escalation cards.
    public static func extractBlockerInfo(
        blocker explicitBlocker: String?,
        needsHelp explicitNeedsHelp: String?,
        body: String?,
        brief: String?,
        kind: CliTeamCardKind?,
        outcome: String?
    ) -> (blocker: String?, needsHelp: String?) {
        var blocker = explicitBlocker.map { clip(stripMarkdownLine(stripFraming($0)), max: 180) }?.nilIfEmpty
        var needsHelp = explicitNeedsHelp.map { clip(stripMarkdownLine(stripFraming($0)), max: 180) }?.nilIfEmpty

        let sources = [body, brief]
            .compactMap { entry -> String? in
                guard let entry, !entry.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty, !isPointerLine(entry) else { return nil }
                return stripFraming(entry).nilIfEmpty
            }

        let blockerLineRe = try? NSRegularExpression(pattern: blockerLinePattern, options: .caseInsensitive)
        let blockerHeadRe = try? NSRegularExpression(pattern: blockerHeadingPattern, options: .caseInsensitive)
        let helpLineRe = try? NSRegularExpression(pattern: needsHelpLinePattern, options: .caseInsensitive)
        let helpHeadRe = try? NSRegularExpression(pattern: needsHelpHeadingPattern, options: .caseInsensitive)
        let blockerHintRe = try? NSRegularExpression(pattern: blockerHintPattern, options: .caseInsensitive)
        let helpHintRe = try? NSRegularExpression(pattern: needsHelpHintPattern, options: .caseInsensitive)
        let findRe = try? NSRegularExpression(pattern: findingLinePattern, options: .caseInsensitive)
        let bulletPrefix = #"^\s*(?:[-*•]|\d+[.)、])\s+"#

        func scanExplicit(_ text: String) {
            var lines: [String] = []
            var inCode = false
            for raw in text.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline) {
                let trimmed = raw.trimmingCharacters(in: .whitespaces)
                if trimmed.hasPrefix("```") { inCode.toggle(); continue }
                if !inCode && !trimmed.isEmpty { lines.append(trimmed) }
            }
            for (i, line) in lines.enumerated() {
                if blocker == nil {
                    if let inline = captureFirst(blockerLineRe, line) {
                        let clean = stripMarkdownLine(inline)
                        if !clean.isEmpty { blocker = clip(clean, max: 180) }
                    } else if matches(blockerHeadRe, line) {
                        for j in (i + 1)..<lines.count {
                            let candidate = lines[j]
                            if candidate.range(of: #"^#{1,6}\s"#, options: .regularExpression) != nil { break }
                            let clean = stripMarkdownLine(candidate.replacingOccurrences(of: bulletPrefix, with: "", options: .regularExpression))
                            if !clean.isEmpty { blocker = clip(clean, max: 180); break }
                        }
                    }
                }
                if needsHelp == nil {
                    if let inline = captureFirst(helpLineRe, line) {
                        let clean = stripMarkdownLine(inline)
                        if !clean.isEmpty { needsHelp = clip(clean, max: 180) }
                    } else if matches(helpHeadRe, line) {
                        for j in (i + 1)..<lines.count {
                            let candidate = lines[j]
                            if candidate.range(of: #"^#{1,6}\s"#, options: .regularExpression) != nil { break }
                            let clean = stripMarkdownLine(candidate.replacingOccurrences(of: bulletPrefix, with: "", options: .regularExpression))
                            if !clean.isEmpty { needsHelp = clip(clean, max: 180); break }
                        }
                    }
                }
                if blocker != nil && needsHelp != nil { break }
            }
        }

        for src in sources {
            scanExplicit(src)
            if blocker != nil && needsHelp != nil { break }
        }

        let isBlockedOrFailed = outcome == "failed" || outcome == "blocked" || kind == .escalation
        if isBlockedOrFailed && (blocker == nil || needsHelp == nil) {
            var candidateLines: [String] = []
            for src in sources {
                var inCode = false
                for raw in src.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline) {
                    let trimmed = raw.trimmingCharacters(in: .whitespaces)
                    if trimmed.hasPrefix("```") { inCode.toggle(); continue }
                    if inCode || trimmed.isEmpty || trimmed.range(of: #"^#{1,6}\s"#, options: .regularExpression) != nil { continue }
                    candidateLines.append(trimmed)
                }
            }
            if blocker == nil {
                let hint = candidateLines.first { !matches(helpLineRe, $0) && !matches(findRe, $0) && matches(blockerHintRe, $0) }
                let fallback = hint ?? candidateLines.first { !matches(helpLineRe, $0) }
                if let fallback {
                    let clean = stripMarkdownLine(fallback.replacingOccurrences(of: bulletPrefix, with: "", options: .regularExpression))
                    if !clean.isEmpty { blocker = clip(clean, max: 160) }
                }
            }
            if needsHelp == nil {
                let comparableBlocker = blocker.map(normalizeComparable) ?? ""
                if let helpLine = candidateLines.first(where: { line in
                    guard matches(helpHintRe, line) else { return false }
                    let clean = stripMarkdownLine(line.replacingOccurrences(of: bulletPrefix, with: "", options: .regularExpression))
                    return !clean.isEmpty && normalizeComparable(clean) != comparableBlocker
                }) {
                    let clean = stripMarkdownLine(helpLine.replacingOccurrences(of: bulletPrefix, with: "", options: .regularExpression))
                    if !clean.isEmpty { needsHelp = clip(clean, max: 160) }
                }
            }
        }

        return (blocker, needsHelp)
    }
}

public struct CliTeamPendingRequest: Sendable, Hashable, Identifiable, Codable {
    public let id: String
    public let kind: CliRequestKind
    public let tool: String
    public let summary: String
    public let trust: Bool?
}

public struct CliTeamWorkerStats: Sendable, Hashable, Codable {
    public struct Counts: Sendable, Hashable, Codable {
        public let files: Int
        public let added: Int
        public let removed: Int
    }

    public struct Changes: Sendable, Hashable, Codable {
        public let files: Int
        public let added: Int
        public let removed: Int
        public let untracked: Int?
        public let committed: Counts?
        public let incomplete: Bool?
    }

    public let elapsedMs: Int?
    public let tokens: Int?
    public let changes: Changes?
    public let gitUnavailable: Bool?

    public var summary: String {
        var parts: [String] = []
        if let elapsedMs, elapsedMs >= 0 {
            parts.append(elapsedMs >= 60_000 ? "用时 \(elapsedMs / 60_000) 分" : "用时 \(elapsedMs / 1000) 秒")
        }
        if let tokens, tokens >= 0 {
            parts.append("\(CliContext.tokens(tokens)) token")
        }
        if let changes, changes.files >= 0, changes.added >= 0, changes.removed >= 0 {
            if let committed = changes.committed {
                parts.append("已提交 \(committed.files) 文件 +\(committed.added)/-\(committed.removed)")
            }
            let untracked = max(0, changes.untracked ?? 0)
            parts.append("未提交 \(max(0, changes.files - untracked)) 文件 +\(changes.added)/-\(changes.removed)")
            if untracked > 0 { parts.append("未跟踪 \(untracked) 文件（不计行数）") }
            if changes.incomplete == true { parts.append("统计不完整") }
        } else if gitUnavailable == true { parts.append("Git 统计不可用") }
        return parts.joined(separator: " · ")
    }
}

public enum CliTeamDeviceResolver {
    /// Parses `<deviceId>:<engine>:<nativeId>` and returns `<deviceId>` when well-formed.
    public static func deviceId(fromSessionKey key: CliSessionKey?) -> String? {
        guard let key else { return nil }
        let parts = key.split(separator: ":", omittingEmptySubsequences: false)
        guard parts.count == 3,
              !parts[0].isEmpty,
              CliEngine(rawValue: String(parts[1])) != nil,
              !parts[2].isEmpty else { return nil }
        return String(parts[0])
    }
}

/// Identity of one participation. Session keys and short names can span runs.
public struct CliTeamWorkerID: Sendable, Hashable {
    public let runId: String
    public let workerId: String

    public init(runId: String, workerId: String) {
        self.runId = runId
        self.workerId = workerId
    }

    public var dispatchRowID: String { "team-dispatch:\(runId.utf8.count):\(runId):\(workerId)" }
}

public struct CliTeamWorkerView: Sendable, Hashable, Identifiable, Codable {
    public var id: String
    public var runId: String
    public var name: String
    public var engine: CliEngine
    public var sessionKey: CliSessionKey?
    public var deviceId: String?
    public var cwd: String
    public var role: String?
    public var title: String
    public var permissions: CliPermissionMode
    public var model: String?
    public var status: CliTeamWorkerStatus
    public var pendingRequest: CliTeamPendingRequest?
    /// Hide workers stopped before receiving a task or reporting, as on Web.
    public var unused: Bool
    public var summary: String?
    public var findingsCount: Int?
    public var unreadCount: Int?
    public var context: CliContextUsage?
    public var stats: CliTeamWorkerStats?
    public var createdAt: Int
    public var updatedAt: Int
    /// Where the automatic review of this worker's task stands. Nil without one.
    public var gate: CliReviewGate?
    public var participation: CliTeamWorkerID { CliTeamWorkerID(runId: runId, workerId: id) }
    public var isVisible: Bool { status.isVisible && !unused }
    public var statusLabel: String { status == .failed || status == .stopped || status == .waiting ? status.label : gate?.state?.label ?? status.label }

    /// Real target device ID: prefers `sessionKey` prefix for legacy-Core compatibility,
    /// falling back to explicit `deviceId` (e.g. launch failures without a session key).
    public var resolvedDeviceId: String? {
        CliTeamDeviceResolver.deviceId(fromSessionKey: sessionKey) ?? deviceId
    }

    /// Copy with volatile live telemetry/timing (`context`, `stats`, `updatedAt`) zeroed so pane/transcript caches ignore pure stats churn.
    public func strippingLiveStats() -> CliTeamWorkerView {
        var copy = self
        copy.context = nil
        copy.stats = nil
        copy.updatedAt = 0
        return copy
    }

    public init(id: String, runId: String, name: String, engine: CliEngine, sessionKey: CliSessionKey? = nil, cwd: String = "",
                role: String? = nil, title: String = "", permissions: CliPermissionMode = .full, model: String? = nil,
                status: CliTeamWorkerStatus = .stopped, unused: Bool = false, summary: String? = nil, findingsCount: Int? = nil, unreadCount: Int? = nil,
                context: CliContextUsage? = nil, createdAt: Int = 0, updatedAt: Int = 0, pendingRequest: CliTeamPendingRequest? = nil,
                stats: CliTeamWorkerStats? = nil, deviceId: String? = nil) {
        self.id = id; self.runId = runId; self.name = name; self.engine = engine; self.sessionKey = sessionKey; self.deviceId = deviceId; self.cwd = cwd
        self.role = role; self.title = title.isEmpty ? name : title; self.permissions = permissions; self.model = model
        self.status = status; self.unused = unused; self.summary = summary; self.findingsCount = findingsCount; self.unreadCount = unreadCount
        self.context = context; self.createdAt = createdAt; self.updatedAt = updatedAt
        self.pendingRequest = pendingRequest
        self.stats = stats
    }

    enum CodingKeys: String, CodingKey {
        case id, runId, name, engine, sessionKey, deviceId, cwd, role, title, permissions, model, status, pendingRequest, unused, summary, findingsCount, unreadCount, context, stats, createdAt, updatedAt
        case phase, reviewRound, reviewRounds, reviewIssues
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = String((try c.decode(String.self, forKey: .id)).prefix(128))
        runId = String((try c.decode(String.self, forKey: .runId)).prefix(128))
        name = String((try c.decode(String.self, forKey: .name)).prefix(64))
        engine = try c.decode(CliEngine.self, forKey: .engine)
        let rawKey = try? c.decodeIfPresent(String.self, forKey: .sessionKey)
        sessionKey = (rawKey?.split(separator: ":").count == 3) ? rawKey : nil
        let rawDeviceId = (try? c.decodeIfPresent(String.self, forKey: .deviceId))?.trimmingCharacters(in: .whitespacesAndNewlines)
        deviceId = rawDeviceId?.isEmpty == false ? String(rawDeviceId!.prefix(128)) : nil
        cwd = (try? c.decodeIfPresent(String.self, forKey: .cwd)) ?? ""
        let rawRole = (try? c.decodeIfPresent(String.self, forKey: .role))?.trimmingCharacters(in: .whitespacesAndNewlines)
        role = rawRole?.isEmpty == false ? String(rawRole!.prefix(40)) : nil
        let rawTitle = (try? c.decodeIfPresent(String.self, forKey: .title))?.trimmingCharacters(in: .whitespacesAndNewlines)
        title = rawTitle?.isEmpty == false ? String(rawTitle!.prefix(200)) : name
        permissions = (try? c.decodeIfPresent(String.self, forKey: .permissions)).flatMap(CliPermissionMode.init(rawValue:)) ?? .full
        let rawModel = (try? c.decodeIfPresent(String.self, forKey: .model))?.trimmingCharacters(in: .whitespacesAndNewlines)
        model = rawModel?.isEmpty == false ? String(rawModel!.prefix(200)) : nil
        status = (try? c.decodeIfPresent(CliTeamWorkerStatus.self, forKey: .status)) ?? .stopped
        pendingRequest = try? c.decodeIfPresent(CliTeamPendingRequest.self, forKey: .pendingRequest)
        unused = (try? c.decodeIfPresent(Bool.self, forKey: .unused)) ?? false
        let rawSummary = (try? c.decodeIfPresent(String.self, forKey: .summary))?.trimmingCharacters(in: .whitespacesAndNewlines)
        summary = rawSummary?.isEmpty == false ? String(rawSummary!.prefix(2000)) : nil
        if let n = try? c.decodeIfPresent(Int.self, forKey: .findingsCount), n >= 0 { findingsCount = n } else { findingsCount = nil }
        if let n = try? c.decodeIfPresent(Int.self, forKey: .unreadCount), n >= 0 { unreadCount = n } else { unreadCount = nil }
        context = try? c.decodeIfPresent(CliContextUsage.self, forKey: .context)
        stats = try? c.decodeIfPresent(CliTeamWorkerStats.self, forKey: .stats)
        gate = CliReviewGate(role: role, phase: try? c.decodeIfPresent(String.self, forKey: .phase), round: try? c.decodeIfPresent(Int.self, forKey: .reviewRound),
                             rounds: try? c.decodeIfPresent(Int.self, forKey: .reviewRounds), issues: (try? c.decodeIfPresent(LossyList<CliReviewIssue>.self, forKey: .reviewIssues))?.values)
        createdAt = (try? c.decodeIfPresent(Int.self, forKey: .createdAt)) ?? 0
        updatedAt = (try? c.decodeIfPresent(Int.self, forKey: .updatedAt)) ?? 0
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(id, forKey: .id)
        try c.encode(runId, forKey: .runId)
        try c.encode(name, forKey: .name)
        try c.encode(engine, forKey: .engine)
        try c.encodeIfPresent(sessionKey, forKey: .sessionKey)
        try c.encodeIfPresent(deviceId, forKey: .deviceId)
        try c.encode(cwd, forKey: .cwd)
        try c.encodeIfPresent(role, forKey: .role)
        try c.encode(title, forKey: .title)
        try c.encode(permissions, forKey: .permissions)
        try c.encodeIfPresent(model, forKey: .model)
        try c.encode(status, forKey: .status)
        try c.encodeIfPresent(pendingRequest, forKey: .pendingRequest)
        try c.encode(unused, forKey: .unused)
        try c.encodeIfPresent(summary, forKey: .summary)
        try c.encodeIfPresent(findingsCount, forKey: .findingsCount)
        try c.encodeIfPresent(unreadCount, forKey: .unreadCount)
        try c.encodeIfPresent(context, forKey: .context)
        try c.encodeIfPresent(stats, forKey: .stats)
        try c.encode(createdAt, forKey: .createdAt)
        try c.encode(updatedAt, forKey: .updatedAt)
        if let gate {
            try c.encode(gate.phase, forKey: .phase)
            try c.encode(gate.round, forKey: .reviewRound)
            try c.encode(gate.rounds, forKey: .reviewRounds)
            if !gate.issues.isEmpty {
                try c.encode(gate.issues, forKey: .reviewIssues)
            }
        }
    }
}

public struct CliTeamRunView: Sendable, Hashable, Identifiable, Codable {
    public var id: String
    public var leadKey: CliSessionKey
    public var title: String
    public var status: CliTeamRunStatus
    public var limit: Int
    public var limitHit: String?
    public var heldCount: Int?
    public var summary: String?
    public var workers: [CliTeamWorkerView]
    public var createdAt: Int
    public var updatedAt: Int
    public var finishedAt: Int?
    public var visibleWorkers: [CliTeamWorkerView] { workers.filter(\.isVisible) }
    public var hasHistory: Bool {
        !status.isLive && (summary?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false
            || workers.contains { !$0.unused })
    }

    public func matchesHistory(_ query: String) -> Bool {
        guard hasHistory else { return false }
        if query.isEmpty || CliSessions.matchesTerms([title, summary ?? ""].joined(separator: " "), query: query) {
            return true
        }
        return workers.contains { worker in
            guard !worker.unused else { return false }
            let text = [title, worker.title, worker.name, worker.role ?? "", worker.engine.rawValue,
                        worker.cwd, worker.summary ?? ""].joined(separator: " ")
            return CliSessions.matchesTerms(text, query: query)
        }
    }

    public var leadDeviceId: String? { CliTeamDeviceResolver.deviceId(fromSessionKey: leadKey) }

    /// Concise device name when a collaborator targets a different device than the lead, or nil for same-device / legacy unknown.
    public func remoteDeviceName(for worker: CliTeamWorkerView, deviceName: (String) -> String?) -> String? {
        guard let workerDev = worker.resolvedDeviceId,
              let leadDev = leadDeviceId,
              workerDev != leadDev else { return nil }
        let resolved = deviceName(workerDev)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if !resolved.isEmpty && resolved != workerDev { return resolved }
        return UUID(uuidString: workerDev) != nil ? CliDeviceCatalog.unknownDeviceName : workerDev
    }

    /// Copy with volatile live worker stats and `updatedAt` stripped while preserving run header status, alerts (`limitHit`/`heldCount`), empty-worker runs, and worker permissions/dispatch fields.
    public func strippingLiveStats() -> CliTeamRunView {
        var copy = self
        copy.updatedAt = 0
        copy.workers = workers.map { $0.strippingLiveStats() }
        return copy
    }

    public init(id: String, leadKey: CliSessionKey, title: String = "协作", status: CliTeamRunStatus = .active, limit: Int = 5,
                limitHit: String? = nil, heldCount: Int? = nil, summary: String? = nil, workers: [CliTeamWorkerView] = [],
                createdAt: Int = 0, updatedAt: Int = 0, finishedAt: Int? = nil) {
        self.id = id; self.leadKey = leadKey; self.title = title; self.status = status; self.limit = limit
        self.limitHit = limitHit; self.heldCount = heldCount; self.summary = summary; self.workers = workers
        self.createdAt = createdAt; self.updatedAt = updatedAt; self.finishedAt = finishedAt
    }

    enum CodingKeys: String, CodingKey {
        case id, leadKey, title, status, limit, limitHit, heldCount, summary, workers, createdAt, updatedAt, finishedAt
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = String((try c.decode(String.self, forKey: .id)).prefix(128))
        leadKey = try c.decode(String.self, forKey: .leadKey)
        let rawTitle = (try? c.decodeIfPresent(String.self, forKey: .title))?.trimmingCharacters(in: .whitespacesAndNewlines)
        title = rawTitle?.isEmpty == false ? String(rawTitle!.prefix(200)) : "协作"
        status = (try? c.decodeIfPresent(CliTeamRunStatus.self, forKey: .status)) ?? .finished
        let rawLimit = (try? c.decodeIfPresent(Int.self, forKey: .limit)) ?? 5
        limit = max(1, min(CliTeamSettings.maxWorkerLimit, rawLimit))
        let rawLimitHit = (try? c.decodeIfPresent(String.self, forKey: .limitHit))?.trimmingCharacters(in: .whitespacesAndNewlines)
        limitHit = rawLimitHit?.isEmpty == false ? String(rawLimitHit!.prefix(300)) : nil
        if let n = try? c.decodeIfPresent(Int.self, forKey: .heldCount), n > 0 { heldCount = n } else { heldCount = nil }
        let rawSummary = (try? c.decodeIfPresent(String.self, forKey: .summary))?.trimmingCharacters(in: .whitespacesAndNewlines)
        summary = rawSummary?.isEmpty == false ? String(rawSummary!.prefix(4000)) : nil
        workers = (try? c.decodeIfPresent(LossyList<CliTeamWorkerView>.self, forKey: .workers))?.values ?? []
        createdAt = (try? c.decodeIfPresent(Int.self, forKey: .createdAt)) ?? 0
        updatedAt = (try? c.decodeIfPresent(Int.self, forKey: .updatedAt)) ?? 0
        finishedAt = try? c.decodeIfPresent(Int.self, forKey: .finishedAt)
    }
}

public struct CliTeamLimits: Sendable, Hashable, Codable {
    public var mailPerHour: Int
    public var idlePauseHours: Int
    public var circuitBreakerFailures: Int

    public static let defaults = CliTeamLimits()

    public init(mailPerHour: Int = 1000, idlePauseHours: Int = 24, circuitBreakerFailures: Int = 3) {
        self.mailPerHour = max(1, mailPerHour)
        self.idlePauseHours = max(1, idlePauseHours)
        self.circuitBreakerFailures = max(1, circuitBreakerFailures)
    }

    enum CodingKeys: String, CodingKey { case mailPerHour, idlePauseHours, circuitBreakerFailures }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let d = Self.defaults
        mailPerHour = max(1, (try? c.decodeIfPresent(Int.self, forKey: .mailPerHour)) ?? d.mailPerHour)
        idlePauseHours = max(1, (try? c.decodeIfPresent(Int.self, forKey: .idlePauseHours)) ?? d.idlePauseHours)
        circuitBreakerFailures = max(1, (try? c.decodeIfPresent(Int.self, forKey: .circuitBreakerFailures)) ?? d.circuitBreakerFailures)
    }
}

/// How NexAgent sessions reach the network (Web: `CliNetworkProxyMode`).
public enum CliNetworkProxyMode: String, Sendable, Hashable, Codable, CaseIterable {
    case system, off
    public var label: String {
        switch self {
        case .system: "跟随系统代理"
        case .off: "不干预"
        }
    }
}

public struct CliTeamSettings: Sendable, Hashable, Decodable {
    public static let maxScriptChars = 16_000

    public var dispatchMode: CliTeamDispatchMode
    public var maxWorkers: Int
    public var allowNexInAsk: Bool
    public var networkProxy: CliNetworkProxyMode
    public var enabledEngines: [CliEngine]
    public var installedEngines: [CliEngine]
    public var defaultPermissions: [String: String]
    public var script: String
    public var limits: CliTeamLimits

    public static let maxWorkerLimit = 20
    public static let defaults = CliTeamSettings(
        dispatchMode: .prompt,
        maxWorkers: 5,
        allowNexInAsk: true,
        networkProxy: .system,
        enabledEngines: [.claude, .codex, .agy, .pi],
        installedEngines: [.claude, .codex, .agy, .pi],
        defaultPermissions: ["claude": "default", "codex": "default", "agy": "default", "pi": "full"],
        script: "",
        limits: .defaults
    )

    public init(dispatchMode: CliTeamDispatchMode = .prompt, maxWorkers: Int = 5, allowNexInAsk: Bool = true,
                networkProxy: CliNetworkProxyMode = .system,
                enabledEngines: [CliEngine] = [.claude, .codex, .agy, .pi], installedEngines: [CliEngine] = [.claude, .codex, .agy, .pi],
                defaultPermissions: [String: String] = [:], script: String = "", limits: CliTeamLimits = .defaults) {
        self.dispatchMode = dispatchMode
        self.maxWorkers = max(1, min(Self.maxWorkerLimit, maxWorkers))
        self.allowNexInAsk = allowNexInAsk
        self.networkProxy = networkProxy
        self.enabledEngines = enabledEngines
        self.installedEngines = installedEngines
        self.defaultPermissions = defaultPermissions
        self.script = Self.normalizeScript(script)
        self.limits = limits
    }

    public static func normalizeScript(_ raw: String) -> String {
        let lf = raw.replacingOccurrences(of: "\r\n", with: "\n").replacingOccurrences(of: "\r", with: "\n")
        return lf.count > maxScriptChars ? String(lf.prefix(maxScriptChars)) : lf
    }

    enum CodingKeys: String, CodingKey {
        case dispatchMode, maxWorkers, allowNexInAsk, allowNexagentInAsk, networkProxy, enabledEngines, installedEngines, defaultPermissions, script, limits
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let d = Self.defaults
        dispatchMode = (try? c.decodeIfPresent(CliTeamDispatchMode.self, forKey: .dispatchMode)) ?? d.dispatchMode
        maxWorkers = max(1, min(Self.maxWorkerLimit, (try? c.decodeIfPresent(Int.self, forKey: .maxWorkers)) ?? d.maxWorkers))
        if let v = try? c.decodeIfPresent(Bool.self, forKey: .allowNexInAsk) {
            allowNexInAsk = v
        } else if let v = try? c.decodeIfPresent(Bool.self, forKey: .allowNexagentInAsk) {
            allowNexInAsk = v
        } else {
            allowNexInAsk = d.allowNexInAsk
        }
        networkProxy = (try? c.decodeIfPresent(CliNetworkProxyMode.self, forKey: .networkProxy)) ?? d.networkProxy
        let installed = (try? c.decodeIfPresent(LossyList<CliEngine>.self, forKey: .installedEngines))?.values ?? d.installedEngines
        installedEngines = installed
        enabledEngines = (try? c.decodeIfPresent(LossyList<CliEngine>.self, forKey: .enabledEngines))?.values ?? installed
        defaultPermissions = (try? c.decodeIfPresent([String: String].self, forKey: .defaultPermissions)) ?? d.defaultPermissions
        script = Self.normalizeScript((try? c.decodeIfPresent(String.self, forKey: .script)) ?? d.script)
        limits = (try? c.decodeIfPresent(CliTeamLimits.self, forKey: .limits)) ?? .defaults
    }
}

public struct CliTeamSettingsPatch: Encodable, Sendable {
    public var dispatchMode: CliTeamDispatchMode?
    public var maxWorkers: Int?
    public var allowNexInAsk: Bool?
    public var networkProxy: CliNetworkProxyMode?
    public var enabledEngines: [CliEngine]?
    public var script: String?

    public init(dispatchMode: CliTeamDispatchMode? = nil, maxWorkers: Int? = nil, allowNexInAsk: Bool? = nil,
                networkProxy: CliNetworkProxyMode? = nil,
                enabledEngines: [CliEngine]? = nil, script: String? = nil) {
        self.dispatchMode = dispatchMode
        self.maxWorkers = maxWorkers
        self.allowNexInAsk = allowNexInAsk
        self.networkProxy = networkProxy
        self.enabledEngines = enabledEngines
        self.script = script
    }
}

// MARK: Lead / Worker Index

public struct CliTeamWorkerBinding: Sendable, Hashable {
    public var run: CliTeamRunView
    public var worker: CliTeamWorkerView
    public var isActiveRun: Bool
    public var inPrimaryGroup: Bool { isActiveRun }

    public func strippingLiveStats() -> CliTeamWorkerBinding {
        CliTeamWorkerBinding(
            run: run.strippingLiveStats(),
            worker: worker.strippingLiveStats(),
            isActiveRun: isActiveRun
        )
    }
}

public struct CliTeamIndex: Sendable {
    /// Keep every assignment for directory exclusion, even when a malformed or superseded row has no live owner.
    public let runs: [CliTeamRunView]
    public let runsByLead: [CliSessionKey: [CliTeamRunView]]
    public let activeRunByLead: [CliSessionKey: CliTeamRunView]
    public let historyByLead: [CliSessionKey: [CliTeamRunView]]
    /// Full run ledger, including workers without a native session.
    public let workerByID: [CliTeamWorkerID: CliTeamWorkerBinding]
    /// Native directory ownership only. Never use this key to read a historical report.
    public let workerBySession: [CliSessionKey: CliTeamWorkerBinding]
    public let workerKeysByLead: [CliSessionKey: [CliSessionKey]]

    public static let empty = build([])

    public static func build(_ runs: [CliTeamRunView]) -> CliTeamIndex {
        var byLead: [CliSessionKey: [CliTeamRunView]] = [:]
        var activeByLead: [CliSessionKey: CliTeamRunView] = [:]
        var history: [CliSessionKey: [CliTeamRunView]] = [:]
        var byID: [CliTeamWorkerID: CliTeamWorkerBinding] = [:]
        var workerBySession: [CliSessionKey: CliTeamWorkerBinding] = [:]
        var workerKeysByLead: [CliSessionKey: [CliSessionKey]] = [:]

        // A closed run cannot reopen. Sort globally so a stale lead can never
        // claim a current key just because its dictionary bucket came last.
        let unique = Dictionary(runs.map { ($0.id, $0) }, uniquingKeysWith: { a, b in
            if a.status.isLive != b.status.isLive { return a.status.isLive ? b : a }
            return a.updatedAt >= b.updatedAt ? a : b
        })
        let ordered = unique.values.sorted { a, b in
            if a.status.isLive != b.status.isLive { return a.status.isLive }
            let ta = a.finishedAt ?? a.updatedAt, tb = b.finishedAt ?? b.updatedAt
            if ta != tb { return ta > tb }
            if a.createdAt != b.createdAt { return a.createdAt > b.createdAt }
            return a.id < b.id
        }
        for var run in ordered where !run.id.isEmpty {
            let lead = run.leadKey
            let current = run.status.isLive && activeByLead[lead] == nil
            // The server permits a single open run per lead. Ignore a superseded
            // live snapshot until it closes, rather than treating it as history.
            guard current || !run.status.isLive else { continue }
            run.workers = normalizedWorkers(in: run)
            if current {
                // During a lead rekey, two open snapshots may briefly reference
                // one session. Only the selected owner can offer live controls.
                run.workers.removeAll { worker in
                    guard let key = worker.sessionKey, !key.isEmpty else { return false }
                    return key == lead || workerBySession[key] != nil
                }
            }
            byLead[lead, default: []].append(run)
            if current { activeByLead[lead] = run }
            if run.hasHistory { history[lead, default: []].append(run) }
            for worker in run.workers {
                let binding = CliTeamWorkerBinding(run: run, worker: worker, isActiveRun: current)
                byID[worker.participation] = binding
                guard let key = worker.sessionKey, !key.isEmpty, key != lead, workerBySession[key] == nil else { continue }
                workerBySession[key] = binding
                workerKeysByLead[lead, default: []].append(key)
            }
        }
        return CliTeamIndex(runs: runs, runsByLead: byLead, activeRunByLead: activeByLead, historyByLead: history, workerByID: byID,
                            workerBySession: workerBySession, workerKeysByLead: workerKeysByLead)
    }

    private static func normalizedWorkers(in run: CliTeamRunView) -> [CliTeamWorkerView] {
        var seen: [String: Int] = [:]
        var rows: [CliTeamWorkerView] = []
        for var worker in run.workers where worker.runId == run.id && !worker.id.isEmpty {
            if !run.status.isLive {
                // Older servers project telemetry from the *current* process.
                worker.context = nil
                worker.stats = nil
                worker.pendingRequest = nil
                worker.unreadCount = nil
                if worker.status.isLive { worker.status = .stopped }
            }
            if let index = seen[worker.id] {
                if worker.updatedAt > rows[index].updatedAt { rows[index] = worker }
            } else {
                seen[worker.id] = rows.count
                rows.append(worker)
            }
        }
        guard run.status.isLive else { return rows }
        // A replacement may share a key with its previous record. Keep only
        // its current owner in the roster, without coalescing unbound starts.
        func rank(_ w: CliTeamWorkerView) -> (Int, Int, Int, String) {
            (w.status.isLive ? 2 : w.status == .reported ? 1 : 0, w.createdAt, w.updatedAt, w.id)
        }
        var owners: [CliSessionKey: CliTeamWorkerView] = [:]
        for worker in rows {
            guard let key = worker.sessionKey, !key.isEmpty else { continue }
            if let prior = owners[key], rank(prior) >= rank(worker) { continue }
            owners[key] = worker
        }
        return rows.filter { worker in
            guard let key = worker.sessionKey, !key.isEmpty else { return true }
            return owners[key]?.id == worker.id
        }
    }

    /// A closed run normally contributes its report under the original lead.
    /// A native row needed for interaction or as a parent keeps that same lineage.
    public func nativeDirectoryRows(
        _ sessions: [CliSession], parents: [CliSessionKey: CliSessionKey], query: String,
        keepSession: (CliSessionKey) -> Bool
    ) -> [CliSession] {
        guard !historyByLead.isEmpty else { return sessions }
        let hasChildren = Set(sessions.compactMap { parents[$0.key] })
        return sessions.filter { session in
            let key = session.key
            guard let binding = workerBySession[key], !binding.isActiveRun,
                  !hasChildren.contains(key), historyByLead[key] == nil, !keepSession(key),
                  !session.online || (session.state != .waiting && session.state != .running) else { return true }
            return !query.isEmpty && !binding.run.matchesHistory(query)
        }
    }

    /// A lead's runs follow its last visible descendant. A history-only lead
    /// still observes its own disclosure even though childCount is zero.
    public func historyFooters(
        in outline: [CliSessionOutline], closed: (CliSessionKey) -> Bool = { _ in false }
    ) -> [CliSessionKey: [CliSessionOutline]] {
        guard !historyByLead.isEmpty else { return [:] }
        var result: [CliSessionKey: [CliSessionOutline]] = [:]
        var leads: [CliSessionOutline] = []
        for (index, node) in outline.enumerated() {
            if historyByLead[node.id] != nil && !closed(node.id) { leads.append(node) }
            let nextDepth = index + 1 < outline.count ? outline[index + 1].depth : 0
            while let lead = leads.last, lead.depth >= nextDepth {
                result[node.id, default: []].append(leads.removeLast())
            }
        }
        return result
    }

    /// Native sessions can still be running after the worker has reported.
    /// Only the current participation can affect the session's directory row.
    public func directoryTone(for session: CliSession) -> CliTone {
        let tone = CliSessions.tone(session)
        guard let binding = workerBySession[session.key], binding.isActiveRun,
              binding.worker.status == .reported else { return tone }
        if binding.worker.pendingRequest != nil { return .waiting }
        return tone == .running || tone == .stopped ? .idle : tone
    }

    public func activeWorkingWorkers(
        for leadKey: CliSessionKey,
        sessionsByKey: [CliSessionKey: CliSession],
        pending: [CliSessionKey: Int] = [:]
    ) -> (working: Int, waiting: Int) {
        guard let run = activeRunByLead[leadKey], run.status.isLive else { return (0, 0) }
        var working = 0
        var waiting = 0
        for worker in run.workers {
            guard worker.isVisible, worker.status != .stopped else { continue }
            let session = worker.sessionKey.flatMap { sessionsByKey[$0] }
            let hasPending = worker.sessionKey.map { (pending[$0] ?? 0) > 0 } ?? false
            if hasPending || worker.pendingRequest != nil || worker.status == .waiting || (session?.online == true && session?.state == .waiting) {
                waiting += 1
            } else if worker.status.isWorking {
                working += 1
            }
        }
        return (working, waiting)
    }
}

// MARK: Transcript Collaboration Cards

public enum CliTeamCardKind: String, Sendable, Hashable, Codable {
    case task, report, review, followup, question, answer, nudge, escalation, done

    public var badge: String {
        switch self {
        case .task: "派发"
        case .report: "汇报"
        case .review: "审查"
        case .followup: "修改"
        case .question: "提问"
        case .answer: "答复"
        case .nudge: "催促"
        case .escalation: "异常"
        case .done: "交付"
        }
    }

    public var typeLabel: String {
        switch self {
        case .task: "任务派发"
        case .report: "完成报告"
        case .review: "审查结果"
        case .followup: "修改要求"
        case .question: "提问"
        case .answer: "答复"
        case .nudge: "催促汇报"
        case .escalation: "异常升级"
        case .done: "交付摘要"
        }
    }
}

public struct CliTeamCard: Sendable, Hashable {
    public var kind: CliTeamCardKind
    public var heading: String
    public var subtitle: String?
    public var actorEngine: CliEngine?
    public var actorLabel: String?
    public var targetEngine: CliEngine?
    public var targetLabel: String?
    public var targetSessionKey: CliSessionKey?
    public var sourceSessionKey: CliSessionKey?
    public var participation: CliTeamWorkerID? = nil
    public var role: String?
    /// Assigned worker name on dispatch / follow-up cards (e.g. "agy-1").
    public var assignee: String? = nil
    /// Reporting or escalating worker name (e.g. "codex-1").
    public var workerName: String? = nil
    /// Corresponding task title for both dispatch and report cards.
    public var taskTitle: String? = nil
    /// Concise task goal for dispatch cards.
    public var goal: String? = nil
    public var outcome: String? // "succeeded" | "failed" | "blocked"
    public var brief: String?
    /// Blocker or failure reason highlighted on failed/blocked/escalation cards.
    public var blocker: String? = nil
    /// Assistance or decision needed from the lead/user when blocked or escalated.
    public var needsHelp: String? = nil
    public var findingCounts: [CliTeamFindingCount] = []
    public var body: String?
    public var files: [String]
    public var findings: [CliTeamFinding]

    public var jumpKey: CliSessionKey? { sourceSessionKey ?? targetSessionKey }

    /// The card body is self-contained. Only an exact current binding can
    /// additionally offer a jump to an unsegmented native conversation.
    public func currentSessionKey(in lead: CliSessionKey, binding: CliTeamWorkerBinding?) -> CliSessionKey? {
        guard let binding, binding.isActiveRun, binding.run.leadKey == lead, !binding.worker.unused,
              participation == binding.worker.participation,
              let key = jumpKey, key == binding.worker.sessionKey else { return nil }
        return key
    }

    /// Synthesizes a read-only inline dispatch card for the lead session transcript without injecting fake mail.
    public static func dispatch(for worker: CliTeamWorkerView, leadEngine: CliEngine? = nil) -> CliTeamCard {
        let trimmedTitle = worker.title.trimmingCharacters(in: .whitespacesAndNewlines)
        let title = trimmedTitle.isEmpty ? worker.name : trimmedTitle
        let summary = worker.summary?.trimmingCharacters(in: .whitespacesAndNewlines)
        return CliTeamCard(
            kind: .task,
            heading: "派发给 \(worker.name)",
            subtitle: title != worker.name ? title : nil,
            actorEngine: leadEngine,
            actorLabel: "主会话",
            targetEngine: worker.engine,
            targetLabel: worker.name,
            targetSessionKey: worker.sessionKey,
            sourceSessionKey: nil,
            participation: worker.participation,
            role: worker.role,
            assignee: worker.name,
            workerName: worker.name,
            taskTitle: title,
            goal: nil,
            outcome: worker.status == .failed ? "failed" : nil,
            brief: summary?.isEmpty == false ? summary : nil,
            blocker: nil,
            needsHelp: nil,
            findingCounts: [],
            body: nil,
            files: [],
            findings: []
        )
    }

    private static let subtitlePrefixPattern = #"^(?:跟进要求|补充说明|阻塞升级|提问|答复)\s*·\s*"#

    private static func trimOptional(_ raw: Any?) -> String? {
        guard let s = raw as? String else { return nil }
        return s.trimmingCharacters(in: .whitespacesAndNewlines).nilIfEmpty
    }

    private static func cleanTaskTitle(from subtitle: String?) -> String? {
        guard let subtitle, !subtitle.isEmpty else { return nil }
        return subtitle
            .replacingOccurrences(of: subtitlePrefixPattern, with: "", options: .regularExpression)
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .nilIfEmpty
    }

    private static func inferAssignee(from heading: String) -> String? {
        if let re = try? NSRegularExpression(pattern: #"→\s*([^·\n]+)"#),
           let m = re.firstMatch(in: heading, range: NSRange(heading.startIndex..., in: heading)),
           let r = Range(m.range(at: 1), in: heading) {
            if let value = heading[r].trimmingCharacters(in: .whitespacesAndNewlines).nilIfEmpty { return value }
        }
        if let re = try? NSRegularExpression(pattern: #"^派发给\s+([^·\n]+)"#),
           let m = re.firstMatch(in: heading, range: NSRange(heading.startIndex..., in: heading)),
           let r = Range(m.range(at: 1), in: heading) {
            if let value = heading[r].trimmingCharacters(in: .whitespacesAndNewlines).nilIfEmpty { return value }
        }
        return nil
    }

    private static func inferWorker(from heading: String) -> String? {
        if heading.contains("→") { return nil }
        guard let first = heading.split(separator: "·", maxSplits: 1).first else { return nil }
        let head = first.trimmingCharacters(in: .whitespacesAndNewlines)
        if head.isEmpty || head == "主会话" || head == "NexAgent" || head == "系统催促" || head.hasPrefix("协作通知") {
            return nil
        }
        return head
    }

    private static let assignedTaskRegex = try! NSRegularExpression(pattern: #"^\[NexAgent\]\s+The lead assigned you a task\."#)
    private static let newMessagesRegex = try! NSRegularExpression(pattern: #"^\[NexAgent\]\s+You have (\d+) new team messages?\."#)
    private static let envelopeRegex = try! NSRegularExpression(pattern: #"^\s*<!--\s*nexagent-team:([\s\S]*?)-->\s*([\s\S]*)$"#)
    private static let plainHeadRegex = try! NSRegularExpression(pattern: #"^\[NexAgent team\]\s+From\s+([^\s·]+)\s+·\s+([^\s·]+)\s+·\s+([^\n]+)(?:\n+([\s\S]*))?$"#)
    private static let nudgeRegex = try! NSRegularExpression(pattern: #"^\[NexAgent\]\s+(Your turn ended without a report\.[\s\S]*)$"#)

    private final class ParsedCard {
        let card: CliTeamCard?
        init(_ card: CliTeamCard?) { self.card = card }
    }
    /// Transcript rows ask for their card on every render while scrolling; a team card also parses JSON and builds briefs.
    nonisolated(unsafe) private static let parsedCards: NSCache<NSString, ParsedCard> = {
        let cache = NSCache<NSString, ParsedCard>()
        cache.countLimit = 400
        return cache
    }()

    public static func parse(_ text: String) -> CliTeamCard? {
        // Every card starts with its envelope or a `[NexAgent…]` line; anything else is a plain message.
        let head = text.drop(while: { $0.isWhitespace })
        guard head.hasPrefix("<!--") || head.hasPrefix("[NexAgent") else { return nil }
        let key = text as NSString
        if let hit = parsedCards.object(forKey: key) { return hit.card }
        let card = parseUncached(text)
        parsedCards.setObject(ParsedCard(card), forKey: key)
        return card
    }

    private static func parseUncached(_ text: String) -> CliTeamCard? {
        if let envelope = matchEnvelope(text) { return envelope }
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix("[NexAgent") else { return nil }
        if let plain = matchPlainHead(trimmed) { return plain }
        if let nudge = matchNudge(trimmed) { return nudge }
        let fullRange = NSRange(trimmed.startIndex..., in: trimmed)
        if assignedTaskRegex.firstMatch(in: trimmed, range: fullRange) != nil {
            return CliTeamCard(
                kind: .task,
                heading: "主会话 · 已派发任务",
                subtitle: "通过 nex task 读取任务说明",
                brief: "已派发新任务，工人通过 nex task 读取完整任务目标与说明。",
                files: [],
                findings: []
            )
        }
        if let m = newMessagesRegex.firstMatch(in: trimmed, range: fullRange),
           let r = Range(m.range(at: 1), in: trimmed) {
            return CliTeamCard(kind: .nudge, heading: "协作通知 · \(trimmed[r]) 条新消息", subtitle: "通过 nex inbox 读取", files: [], findings: [])
        }
        return nil
    }

    private static func parseFindingCounts(_ raw: Any?) -> [CliTeamFindingCount]? {
        guard let arr = raw as? [[String: Any]] else { return nil }
        var out: [CliTeamFindingCount] = []
        for entry in arr.prefix(20) {
            guard let sev = entry["severity"] as? String,
                  let countNum = entry["count"] as? NSNumber,
                  countNum.doubleValue.isFinite, countNum.doubleValue > 0 else { continue }
            let norm = CliTeamBriefing.normalizeFindingSeverity(sev)
            let customLabel = (entry["label"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines)
            let label = (customLabel?.isEmpty == false) ? String(customLabel!.prefix(16)) : norm.label
            out.append(CliTeamFindingCount(severity: norm.severity, label: label, count: Int(countNum.doubleValue.rounded())))
        }
        return out.isEmpty ? nil : out
    }

    private static func matchEnvelope(_ text: String) -> CliTeamCard? {
        guard text.contains("nexagent-team:"),
              let match = envelopeRegex.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)),
              let metaRange = Range(match.range(at: 1), in: text),
              let bodyRange = Range(match.range(at: 2), in: text) else { return nil }
        let metaText = text[metaRange].trimmingCharacters(in: .whitespacesAndNewlines)
        guard let data = metaText.data(using: .utf8),
              let obj = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
              let kindRaw = obj["kind"] as? String,
              let kind = CliTeamCardKind(rawValue: kindRaw),
              let heading = obj["heading"] as? String else { return nil }
        let trailingBody = text[bodyRange].trimmingCharacters(in: .whitespacesAndNewlines)
        let metaBody = trimOptional(obj["body"])
        let rawBody = !trailingBody.isEmpty ? trailingBody : metaBody
        let isPointerBody = rawBody.map(CliTeamBriefing.isPointerLine) ?? false
        let cleanedBody: String? = (rawBody != nil && !isPointerBody)
            ? rawBody.map(CliTeamBriefing.stripFraming).flatMap { $0.nilIfEmpty }
            : nil
        let subtitle = trimOptional(obj["subtitle"])
        let actorLabel = trimOptional(obj["actorLabel"])
        let targetLabel = trimOptional(obj["targetLabel"])
        let role = trimOptional(obj["role"])
        let taskTitle = trimOptional(obj["taskTitle"]) ?? cleanTaskTitle(from: subtitle)
        let findings: [CliTeamFinding] = ((obj["findings"] as? [[String: Any]]) ?? []).compactMap { entry in
            guard let file = entry["file"] as? String, let issue = entry["issue"] as? String else { return nil }
            let sev = (entry["severity"] as? String) ?? "medium"
            let line = entry["line"] as? Int
            return CliTeamFinding(severity: sev, file: file, line: line, issue: issue)
        }
        let files = ((obj["files"] as? [String]) ?? []).filter { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
        func validKey(_ raw: Any?) -> CliSessionKey? {
            guard let s = raw as? String, s.split(separator: ":").count == 3 else { return nil }
            return s
        }
        let outcomeRaw = obj["outcome"] as? String
        let outcome = (outcomeRaw == "succeeded" || outcomeRaw == "failed" || outcomeRaw == "blocked") ? outcomeRaw : nil
        let explicitBrief = trimOptional(obj["brief"]) ?? trimOptional(obj["summary"])
        let explicitGoal = trimOptional(obj["goal"])
        let explicitBlocker = trimOptional(obj["blocker"])
        let explicitNeedsHelp = trimOptional(obj["needsHelp"]) ?? trimOptional(obj["needs"])
        let metaCounts = parseFindingCounts(obj["findingCounts"])

        let isDispatchLike = kind == .task || kind == .followup
        let isReportLike = kind == .report || kind == .review || kind == .escalation
        let assignee = trimOptional(obj["assignee"])
            ?? (isDispatchLike ? (targetLabel ?? trimOptional(obj["workerName"]) ?? inferAssignee(from: heading)) : nil)
        let workerName = trimOptional(obj["workerName"])
            ?? ((isReportLike || kind == .question) ? (actorLabel ?? inferWorker(from: heading)) : nil)

        var goal = explicitGoal
        var brief = explicitBrief
        var findingCounts = metaCounts ?? []
        var blocker = explicitBlocker
        var needsHelp = explicitNeedsHelp

        if isDispatchLike {
            let taskSummary = CliTeamBriefing.buildTaskBrief(
                title: taskTitle ?? subtitle,
                goal: explicitGoal,
                brief: explicitBrief,
                body: cleanedBody
            )
            goal = kind == .task ? (taskSummary.goal ?? explicitGoal) : explicitGoal
            brief = taskSummary.brief.nilIfEmpty ?? explicitBrief
        } else if isReportLike {
            let hasReportInput = explicitBrief != nil || cleanedBody != nil || !findings.isEmpty
            let reportSummary = hasReportInput
                ? CliTeamBriefing.buildReportBrief(
                    brief: explicitBrief,
                    body: cleanedBody,
                    findings: findings,
                    isReview: kind == .review,
                    outcome: kind == .escalation ? "failed" : outcome
                )
                : nil
            let blockerInfo = CliTeamBriefing.extractBlockerInfo(
                blocker: explicitBlocker,
                needsHelp: explicitNeedsHelp,
                body: cleanedBody,
                brief: reportSummary?.brief,
                kind: kind,
                outcome: outcome
            )
            findingCounts = metaCounts ?? reportSummary?.findingCounts ?? []
            brief = reportSummary?.brief.nilIfEmpty ?? explicitBrief
            blocker = blockerInfo.blocker
            needsHelp = blockerInfo.needsHelp
        }

        return CliTeamCard(
            kind: kind,
            heading: heading,
            subtitle: subtitle,
            actorEngine: (obj["actorEngine"] as? String).flatMap(CliEngine.init(rawValue:)),
            actorLabel: actorLabel,
            targetEngine: (obj["targetEngine"] as? String).flatMap(CliEngine.init(rawValue:)),
            targetLabel: targetLabel,
            targetSessionKey: validKey(obj["targetSessionKey"]),
            sourceSessionKey: validKey(obj["sourceSessionKey"]),
            participation: {
                guard let run = trimOptional(obj["runId"]), let worker = trimOptional(obj["workerId"]) else { return nil }
                return CliTeamWorkerID(runId: run, workerId: worker)
            }(),
            role: role,
            assignee: assignee,
            workerName: workerName,
            taskTitle: taskTitle,
            goal: goal,
            outcome: outcome,
            brief: brief,
            blocker: blocker,
            needsHelp: needsHelp,
            findingCounts: findingCounts,
            body: cleanedBody,
            files: files,
            findings: findings
        )
    }

    private static func matchPlainHead(_ text: String) -> CliTeamCard? {
        guard text.hasPrefix("[NexAgent team]"),
              let m = plainHeadRegex.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)),
              let rSender = Range(m.range(at: 1), in: text),
              let rType = Range(m.range(at: 2), in: text),
              let rSub = Range(m.range(at: 3), in: text) else { return nil }
        let sender = String(text[rSender])
        let type = text[rType].lowercased()
        let subject = text[rSub].trimmingCharacters(in: .whitespacesAndNewlines)
        let rawBody = Range(m.range(at: 4), in: text).map { text[$0].trimmingCharacters(in: .whitespacesAndNewlines) }
        let cleanedBody = rawBody.map(CliTeamBriefing.stripFraming).flatMap { $0.nilIfEmpty }
        let looksLikeReview = type == "report" && (
            subject.range(of: #"审|review"#, options: [.regularExpression, .caseInsensitive]) != nil ||
            !(cleanedBody.map { CliTeamBriefing.summarizeFindingCounts(fallbackText: $0) } ?? []).isEmpty
        )
        let kind: CliTeamCardKind = if looksLikeReview {
            .review
        } else {
            switch type {
            case "report": .report
            case "task": .task
            case "question": .question
            case "answer": .answer
            case "escalation": .escalation
            case "message": .followup
            default: .report
            }
        }
        let subtitle = subject.nilIfEmpty
        let taskTitle = cleanTaskTitle(from: subtitle)
        let isDispatchLike = kind == .task || kind == .followup
        let isReportLike = kind == .report || kind == .review || kind == .escalation
        let taskSummary = isDispatchLike
            ? CliTeamBriefing.buildTaskBrief(title: taskTitle ?? subtitle, goal: nil, brief: nil, body: cleanedBody)
            : nil
        let reportSummary = (isReportLike && cleanedBody != nil)
            ? CliTeamBriefing.buildReportBrief(
                brief: nil,
                body: cleanedBody,
                findings: [],
                isReview: kind == .review,
                outcome: kind == .escalation ? "failed" : nil
            )
            : nil
        let blockerInfo = isReportLike
            ? CliTeamBriefing.extractBlockerInfo(
                blocker: nil,
                needsHelp: nil,
                body: cleanedBody,
                brief: reportSummary?.brief,
                kind: kind,
                outcome: nil
            )
            : nil
        let workerName = (isReportLike && sender != "主会话" && sender != "NexAgent") ? sender : nil
        return CliTeamCard(
            kind: kind,
            heading: "\(sender) · \(kind.typeLabel)",
            subtitle: subtitle,
            actorLabel: sender,
            workerName: workerName,
            taskTitle: taskTitle,
            goal: kind == .task ? taskSummary?.goal : nil,
            brief: taskSummary?.brief.nilIfEmpty ?? reportSummary?.brief.nilIfEmpty,
            blocker: blockerInfo?.blocker,
            needsHelp: blockerInfo?.needsHelp,
            findingCounts: reportSummary?.findingCounts ?? [],
            body: cleanedBody,
            files: [],
            findings: []
        )
    }

    private static func matchNudge(_ text: String) -> CliTeamCard? {
        guard let m = nudgeRegex.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)),
              let rBody = Range(m.range(at: 1), in: text) else { return nil }
        return CliTeamCard(kind: .nudge, heading: "系统催促", subtitle: "本轮结束但尚未汇报", body: String(text[rBody]), files: [], findings: [])
    }
}

private extension String {
    var nilIfEmpty: String? { isEmpty ? nil : self }
}

public struct CliTeamDispatchCutoff: Equatable, Sendable {
    public let ts: Int
    public let inclusive: Bool

    public init(ts: Int, inclusive: Bool) {
        self.ts = ts
        self.inclusive = inclusive
    }
}

/// Pure causal cursor for interleaving synthesized inline team dispatch cards inside a lead transcript.
public struct CliTeamDispatchCursor: Sendable {
    private let eligible: [CliTeamWorkerView]
    private var index = 0

    public init(runs: [CliTeamRunView], firstBlockTs: Int?, hasMoreOlder: Bool) {
        guard !runs.isEmpty else {
            self.eligible = []
            return
        }
        var seen = Set<CliTeamWorkerID>()
        var out: [CliTeamWorkerView] = []
        for run in runs {
            for worker in run.visibleWorkers where worker.createdAt > 0 && seen.insert(worker.participation).inserted {
                out.append(worker)
            }
        }
        let sorted = out.sorted {
            if $0.createdAt != $1.createdAt { return $0.createdAt < $1.createdAt }
            return ($0.runId, $0.id) < ($1.runId, $1.id)
        }
        if hasMoreOlder, let firstBlockTs, firstBlockTs > 0 {
            self.eligible = sorted.filter { $0.createdAt >= firstBlockTs }
        } else {
            self.eligible = sorted
        }
    }

    public mutating func take(before untilTs: Int? = nil, inclusive: Bool = false) -> [CliTeamWorkerView] {
        var batch: [CliTeamWorkerView] = []
        while index < eligible.count {
            let worker = eligible[index]
            if let untilTs {
                if inclusive ? worker.createdAt > untilTs : worker.createdAt >= untilTs {
                    break
                }
            }
            batch.append(worker)
            index += 1
        }
        return batch
    }

    /// Returns the causal flush cutoff before a transcript item inside a turn:
    /// - `.user`: strict `< ts` so workers spawned by that prompt stay below it.
    /// - `.assistant` / `.turn`: inclusive `<= cutoff` (using `max(ts, turn.endedAt)` for a settled
    ///   conclusion) so workers spawned during the turn appear above the lead's final conclusion.
    public static func cutoff(for item: CliItem, conclusionEndCutoff: Int?) -> CliTeamDispatchCutoff? {
        switch item.kind {
        case .user:
            return item.ts > 0 ? CliTeamDispatchCutoff(ts: item.ts, inclusive: false) : nil
        case .assistant:
            let ts = conclusionEndCutoff ?? item.ts
            return ts > 0 ? CliTeamDispatchCutoff(ts: ts, inclusive: true) : nil
        case .turn:
            return item.ts > 0 ? CliTeamDispatchCutoff(ts: item.ts, inclusive: true) : nil
        default:
            return nil
        }
    }
}
