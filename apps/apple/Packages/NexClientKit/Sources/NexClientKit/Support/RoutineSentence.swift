import Foundation

// Port of `src/personal/routine-sentence.ts` (docs/plans/2026-12-16-tone-ui-redesign.md §11.10):
// recognises a 定时任务 written as one Chinese sentence — daily at a clock time, every N
// minutes / hours / days, or once (today / tomorrow / day after, or N minutes / hours from now).

/// UTF-16 character range `[start, end)` of the recognised time phrase inside a sentence.
public struct RoutineTextSpan: Sendable, Equatable, Hashable {
    public let start: Int
    public let end: Int

    public init(start: Int, end: Int) {
        self.start = start
        self.end = end
    }

    public func range(in sentence: String) -> Range<String.Index>? {
        guard start >= 0, end >= start else { return nil }
        return Range(NSRange(location: start, length: end - start), in: sentence)
    }
}

/// Recognised schedule plus its human-readable Chinese pill label.
public struct ParsedRoutineSchedule: Sendable, Equatable, Hashable {
    public let schedule: RoutineSchedule
    public let label: String

    public init(schedule: RoutineSchedule, label: String) {
        self.schedule = schedule
        self.label = label
    }
}

/// Output of `RoutineSentence.parse(_:now:calendar:)`.
public struct ParsedRoutine: Sendable, Equatable, Hashable {
    public let schedule: ParsedRoutineSchedule?
    /// Where the time was written, `[start, end)` in UTF-16 units (matching JS indices).
    public let span: RoutineTextSpan?
    public let action: String
    public let taskKind: RoutineTaskKind?
    /// Why it cannot be saved yet, nil when ready.
    public let problem: String?

    public init(
        schedule: ParsedRoutineSchedule? = nil,
        span: RoutineTextSpan? = nil,
        action: String,
        taskKind: RoutineTaskKind? = nil,
        problem: String? = nil
    ) {
        self.schedule = schedule
        self.span = span
        self.action = action
        self.taskKind = taskKind
        self.problem = problem
    }

    public var isReady: Bool {
        schedule != nil && !action.isEmpty && problem == nil
    }

    /// Converts a ready parse result into a `RoutineDraft` for `POST /api/routines`.
    public func makeDraft(botID: String, timeZone: TimeZone = .current) -> RoutineDraft? {
        guard isReady, let schedule = schedule?.schedule else { return nil }
        return RoutineDraft(
            botID: botID,
            name: String(action.prefix(40)),
            prompt: action,
            schedule: schedule,
            timeZone: timeZone.identifier,
            taskKind: taskKind
        )
    }
}

public enum RoutineSentence {
    /// Pill label for a recognised task kind (`TASK_KIND_LABEL` in `routine-sentence.ts`).
    public static func taskKindLabel(_ kind: RoutineTaskKind) -> String {
        switch kind {
        case .reminder: "提醒"
        case .monitor: "检查"
        case .report: "汇总"
        case .action: "执行"
        }
    }

    private static let digits: [String: Int] = [
        "零": 0, "一": 1, "二": 2, "两": 2, "三": 3, "四": 4, "五": 5, "六": 6, "七": 7, "八": 8, "九": 9,
    ]
    private static let numPattern = #"\d{1,3}|[零一二两三四五六七八九十]{1,3}"#
    private static let periodPattern = #"(早上|早晨|上午|中午|下午|傍晚|晚上|夜里|凌晨)?"#
    private static let clockPattern = #"(?:(\d{1,2})\s*[:：]\s*(\d{2})|("# + numPattern + #")\s*点(?:\s*(半|"# + numPattern + #")\s*分?)?)"#

    private static let chineseNumberPattern = #"^([一二两三四五六七八九])?(十)?([一二三四五六七八九])?$"#
    private static let dailyPattern = #"(每天|每日|天天)\s*"# + periodPattern + #"\s*"# + clockPattern
    private static let dayPattern = #"(今天|明天|后天)\s*"# + periodPattern + #"\s*"# + clockPattern
    private static let laterPattern = #"("# + numPattern + #"|半)\s*(分钟|个小时|小时)\s*(?:以)?后"#
    private static let everyPattern = #"每(?:隔)?\s*(?:("# + numPattern + #"|半)\s*)?(?:个)?(分钟|小时|天)"#

    private static let days = ["今天", "明天", "后天"]

    /// `3`, `十二`, `二十`, `两` → integer, or nil when unreadable.
    public static func chineseNumber(_ raw: String) -> Int? {
        guard !raw.isEmpty else { return nil }
        if raw.unicodeScalars.allSatisfy({ $0 >= "0" && $0 <= "9" }) {
            return Int(raw)
        }
        let full = NSRange(raw.startIndex..., in: raw)
        guard let match = firstMatch(chineseNumberPattern, in: raw, range: full) else { return nil }
        let tens = group(match, 1, in: raw)
        let ten = group(match, 2, in: raw)
        let ones = group(match, 3, in: raw)
        if ten == nil {
            guard ones == nil, let tens else { return nil }
            return digits[tens]
        }
        let tensValue = tens.flatMap { digits[$0] } ?? 1
        let onesValue = ones.flatMap { digits[$0] } ?? 0
        return tensValue * 10 + onesValue
    }

    public static func parse(_ sentence: String, now: Date = Date(), calendar: Calendar = .current) -> ParsedRoutine {
        let fullRange = NSRange(sentence.startIndex..., in: sentence)
        var schedule: ParsedRoutineSchedule?
        var span: RoutineTextSpan?
        var problem: String?

        func take(_ match: NSTextCheckingResult) {
            span = RoutineTextSpan(start: match.range.location, end: match.range.location + match.range.length)
        }

        let daily = firstMatch(dailyPattern, in: sentence, range: fullRange)
        let day = firstMatch(dayPattern, in: sentence, range: fullRange)
        let later = firstMatch(laterPattern, in: sentence, range: fullRange)
        let every = firstMatch(everyPattern, in: sentence, range: fullRange)

        if let daily {
            let period = group(daily, 2, in: sentence)
            if let time = clockTime(
                period: period,
                h24: group(daily, 3, in: sentence),
                m24: group(daily, 4, in: sentence),
                hCn: group(daily, 5, in: sentence),
                mCn: group(daily, 6, in: sentence)
            ) {
                take(daily)
                let hhmm = "\(pad(time.hour)):\(pad(time.minute))"
                schedule = ParsedRoutineSchedule(schedule: .daily(localTime: hhmm), label: "每天 \(hhmm)")
            }
        } else if let day {
            let dayWord = group(day, 1, in: sentence) ?? "今天"
            let period = group(day, 2, in: sentence)
            if let time = clockTime(
                period: period,
                h24: group(day, 3, in: sentence),
                m24: group(day, 4, in: sentence),
                hCn: group(day, 5, in: sentence),
                mCn: group(day, 6, in: sentence)
            ), let dayOffset = days.firstIndex(of: dayWord),
               let at = resolveDate(now: now, dayOffset: dayOffset, hour: time.hour, minute: time.minute, calendar: calendar) {
                take(day)
                schedule = ParsedRoutineSchedule(
                    schedule: .once(at: at),
                    label: "\(dayWord) \(pad(time.hour)):\(pad(time.minute))"
                )
                if at <= now {
                    problem = "这个时间已经过了"
                }
            }
        } else if let later {
            let rawCount = group(later, 1, in: sentence) ?? ""
            let unit = group(later, 2, in: sentence) ?? ""
            let count: Double? = rawCount == "半" ? 0.5 : chineseNumber(rawCount).map(Double.init)
            if let count, count > 0 {
                take(later)
                let seconds = count * (unit == "分钟" ? 60 : 3_600)
                let at = now.addingTimeInterval(seconds)
                let comps = calendar.dateComponents([.hour, .minute], from: at)
                let unitText = unit == "分钟" ? "分钟" : "小时"
                schedule = ParsedRoutineSchedule(
                    schedule: .once(at: at),
                    label: "\(rawCount) \(unitText)后 · \(pad(comps.hour ?? 0)):\(pad(comps.minute ?? 0))"
                )
            }
        } else if let every {
            let rawCount = group(every, 1, in: sentence)
            let unit = group(every, 2, in: sentence) ?? ""
            // 每天 without a time is not an interval: it asks for the time (below).
            if !(unit == "天" && rawCount == nil) {
                let count: Double?
                if let rawCount {
                    count = rawCount == "半" ? 0.5 : chineseNumber(rawCount).map(Double.init)
                } else {
                    count = 1
                }
                if let count, count > 0 {
                    take(every)
                    let multiplier: Double = unit == "分钟" ? 1 : unit == "小时" ? 60 : 1440
                    let minutes = Int((count * multiplier).rounded())
                    schedule = ParsedRoutineSchedule(
                        schedule: .interval(minutes: minutes),
                        label: intervalLabel(minutes)
                    )
                    if minutes < 5 {
                        problem = "最短每 5 分钟一次"
                    } else if minutes > 365 * 1440 {
                        problem = "最长每 365 天一次"
                    }
                }
            }
        }

        let rawAction: String
        if let span, let range = span.range(in: sentence) {
            rawAction = String(sentence[..<range.lowerBound]) + " " + String(sentence[range.upperBound...])
        } else {
            rawAction = sentence
        }
        let collapsed = rawAction.replacingOccurrences(of: #"\s+"#, with: " ", options: .regularExpression)
        let trimChars = CharacterSet.whitespacesAndNewlines.union(CharacterSet(charactersIn: "，,。.、；;：:"))
        let action = collapsed.trimmingCharacters(in: trimChars)

        if schedule == nil {
            if sentence.range(of: #"每天|每日|天天|今天|明天|后天"#, options: .regularExpression) != nil {
                problem = "写上几点，比如 9:00 或下午 3 点"
            } else {
                problem = "写上时间：每天 9:00、每 2 小时或明天下午 3 点"
            }
        } else if problem == nil, action.isEmpty {
            problem = "写上要做的事"
        }

        let taskKind = taskKindOf(action)
        return ParsedRoutine(schedule: schedule, span: span, action: action, taskKind: taskKind, problem: problem)
    }

    private static func firstMatch(_ pattern: String, in text: String, range: NSRange) -> NSTextCheckingResult? {
        guard let regex = try? NSRegularExpression(pattern: pattern) else { return nil }
        return regex.firstMatch(in: text, range: range)
    }

    private static func pad(_ value: Int) -> String {
        String(format: "%02d", value)
    }

    private static func group(_ match: NSTextCheckingResult, _ index: Int, in text: String) -> String? {
        guard index < match.numberOfRanges else { return nil }
        let range = match.range(at: index)
        guard range.location != NSNotFound, let swiftRange = Range(range, in: text) else { return nil }
        return String(text[swiftRange])
    }

    private static func clockTime(
        period: String?,
        h24: String?,
        m24: String?,
        hCn: String?,
        mCn: String?
    ) -> (hour: Int, minute: Int)? {
        let parsedHour: Int?
        let parsedMinute: Int?
        if let h24 {
            parsedHour = Int(h24)
            parsedMinute = m24.flatMap(Int.init)
        } else {
            parsedHour = hCn.flatMap(chineseNumber)
            if mCn == "半" {
                parsedMinute = 30
            } else if let mCn {
                parsedMinute = chineseNumber(mCn)
            } else {
                parsedMinute = 0
            }
        }
        guard var hour = parsedHour, let minute = parsedMinute, hour <= 24, minute <= 59 else { return nil }
        if let period {
            if (period == "下午" || period == "傍晚" || period == "晚上" || period == "夜里") && hour < 12 {
                hour += 12
            } else if period == "中午" && hour < 11 {
                hour += 12
            } else if period == "凌晨" && hour == 12 {
                hour = 0
            }
        }
        if hour == 24 { hour = 0 }
        return (hour, minute)
    }

    private static func resolveDate(now: Date, dayOffset: Int, hour: Int, minute: Int, calendar: Calendar) -> Date? {
        let dayComponents = calendar.dateComponents([.year, .month, .day], from: now)
        guard let baseDay = calendar.date(from: dayComponents),
              let targetDay = calendar.date(byAdding: .day, value: dayOffset, to: baseDay) else { return nil }
        var target = calendar.dateComponents([.year, .month, .day], from: targetDay)
        target.hour = hour
        target.minute = minute
        target.second = 0
        target.nanosecond = 0
        return calendar.date(from: target)
    }

    private static func intervalLabel(_ minutes: Int) -> String {
        if minutes % 1440 == 0 {
            return minutes == 1440 ? "每天一次" : "每 \(minutes / 1440) 天"
        }
        if minutes % 60 == 0 {
            return minutes == 60 ? "每小时" : "每 \(minutes / 60) 小时"
        }
        return "每 \(minutes) 分钟"
    }

    private static func taskKindOf(_ action: String) -> RoutineTaskKind? {
        if action.range(of: #"提醒|叫我|别忘"#, options: .regularExpression) != nil { return .reminder }
        if action.range(of: #"整理|汇总|总结|日报|周报|报告|复盘|简报"#, options: .regularExpression) != nil { return .report }
        if action.range(of: #"检查|监控|盯着?|关注|留意|有没有|是否"#, options: .regularExpression) != nil { return .monitor }
        return nil
    }
}
