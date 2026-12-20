import Foundation

// Insight cards for the statistics overview (docs/plans/2026-12-16-tone-ui-redesign.md §11.9),
// ported from `src/personal/cli-agents/stats-insights.ts`.

public enum CliStatsInsightChart: Sendable, Equatable {
    case line([Double])
    case bars(values: [Double], mark: Int)
    case share([Double])
    case dots([Bool])
}

public struct CliStatsInsight: Sendable, Equatable, Identifiable {
    public let id: String
    public let title: String
    public let value: String
    public let sub: String
    public let chart: CliStatsInsightChart

    public init(id: String, title: String, value: String, sub: String, chart: CliStatsInsightChart) {
        self.id = id
        self.title = title
        self.value = value
        self.sub = sub
        self.chart = chart
    }
}

public enum CliStatsInsights {
    /// Matches JS `Math.round`: rounds half toward +infinity.
    private static func jsRound(_ x: Double) -> Int {
        Int(floor(x + 0.5))
    }

    /// One decimal like JS `toFixed(1)`, which rounds a tie up (1.25 → "1.3"); `%.1f` would round it to even.
    private static func oneDecimal(_ x: Double) -> String {
        String(format: "%.1f", (x * 10).rounded(.toNearestOrAwayFromZero) / 10)
    }

    public static func compactTokens(_ n: Double) -> String {
        guard n.isFinite, n > 0 else { return "0" }
        if n >= 1e9 { return oneDecimal(n / 1e9) + "B" }
        if n >= 1e6 { return oneDecimal(n / 1e6) + "M" }
        if n >= 1e3 { return oneDecimal(n / 1e3) + "K" }
        return String(jsRound(n))
    }

    public static func compactTokens(_ n: Int) -> String {
        compactTokens(Double(n))
    }

    private static func shiftDate(_ ymd: String, by days: Int) -> String {
        let parts = ymd.split(separator: "-").compactMap { Int($0) }
        guard parts.count == 3 else { return ymd }
        var cal = Calendar(identifier: .gregorian)
        cal.timeZone = TimeZone(secondsFromGMT: 0)!
        var comps = DateComponents()
        comps.year = parts[0]
        comps.month = parts[1]
        comps.day = parts[2] + days
        guard let date = cal.date(from: comps) else { return ymd }
        let out = cal.dateComponents([.year, .month, .day], from: date)
        return String(format: "%04d-%02d-%02d", out.year ?? parts[0], out.month ?? parts[1], out.day ?? parts[2])
    }

    private static func percent(_ share: Double) -> Double {
        share <= 1 ? share * 100 : share
    }

    private static func speedOf(_ item: CliStatsBreakdownItem) -> Double? {
        item.outputTps.p50 ?? item.outputTps.value ?? item.outputTps.mean
    }

    /// The last `count` days up to `today`, oldest first, with days absent from the calendar as zero.
    private static func dailyTokens(from data: CliStatsOverviewResponse, today: String, count: Int) -> [Double] {
        var byDate: [String: Double] = [:]
        for day in data.calendar {
            byDate[day.date] = Double(day.totalTokens)
        }
        return (0..<count).map { index in
            byDate[shiftDate(today, by: index - count + 1)] ?? 0
        }
    }

    public static func insights(from data: CliStatsOverviewResponse, today: String) -> [CliStatsInsight] {
        guard let summary = data.summary else { return [] }
        var out: [CliStatsInsight] = []
        let days = dailyTokens(from: data, today: today, count: 14)

        let previous = days.prefix(7).reduce(0, +)
        let recent = days.dropFirst(7).reduce(0, +)
        if previous > 0 && recent > 0 {
            let change = jsRound(((recent - previous) / previous) * 100.0)
            let value = abs(change) < 1 ? "持平" : "\(change > 0 ? "+" : "−")\(abs(change))%"
            out.append(CliStatsInsight(
                id: "trend",
                title: "近 7 天 Tokens",
                value: value,
                sub: "比前 7 天 · \(compactTokens(previous)) → \(compactTokens(recent))",
                chart: .line(days)
            ))
        }

        if summary.currentStreakDays >= 2 {
            let activeRecent = days.filter { $0 > 0 }.count
            out.append(CliStatsInsight(
                id: "streak",
                title: "连续使用",
                value: "\(summary.currentStreakDays) 天",
                sub: "最长 \(summary.longestStreakDays) 天 · 近 14 天用了 \(activeRecent) 天",
                chart: .dots(days.map { $0 > 0 })
            ))
        }

        let buckets = data.hourlyDistribution?.buckets ?? []
        let hours: [Double] = (0..<24).map { hour in
            Double(buckets.first(where: { $0.hour == hour })?.totalTokens ?? 0)
        }
        let allHours = hours.reduce(0, +)
        if let peak = data.hourlyDistribution?.peakHour, peak >= 0, peak < 24, allHours > 0, hours[peak] > 0 {
            let value = String(format: "%02d:00–%02d:00", peak, (peak + 1) % 24)
            let pct = jsRound((hours[peak] / allHours) * 100.0)
            out.append(CliStatsInsight(
                id: "hours",
                title: "最忙的时段",
                value: value,
                sub: "占全天 \(pct)% 的 Tokens",
                chart: .bars(values: hours, mark: peak)
            ))
        }

        let models = (data.models ?? [])
            .filter { $0.totalTokens > 0 }
            .sorted { $0.totalTokens > $1.totalTokens }
        if models.count >= 2 {
            let top = models[0]
            let total = Double(models.reduce(0) { $0 + $1.totalTokens })
            let shares = models.map { item in
                total > 0 ? (Double(item.totalTokens) / total) * 100.0 : percent(item.share)
            }
            let parts: [Double] = shares.count > 4
                ? Array(shares.prefix(3)) + [shares.dropFirst(3).reduce(0, +)]
                : shares
            out.append(CliStatsInsight(
                id: "model",
                title: "用得最多的模型",
                value: top.name,
                sub: "占 \(jsRound(shares[0]))% · 共 \(models.count) 个模型",
                chart: .share(parts)
            ))
        }

        let timed: [(item: CliStatsBreakdownItem, speed: Double)] = models
            .compactMap { item in
                guard let speed = speedOf(item), speed > 0 else { return nil }
                return (item, speed)
            }
            .sorted { $0.speed > $1.speed }
        if timed.count >= 2 {
            let fastest = timed[0]
            let mean = timed.reduce(0.0) { $0 + $1.speed } / Double(timed.count)
            out.append(CliStatsInsight(
                id: "speed",
                title: "输出最快的模型",
                value: fastest.item.name,
                sub: "\(jsRound(fastest.speed)) tok/s · 平均 \(jsRound(mean)) tok/s",
                chart: .bars(values: timed.map(\.speed), mark: 0)
            ))
        }

        return out
    }
}
