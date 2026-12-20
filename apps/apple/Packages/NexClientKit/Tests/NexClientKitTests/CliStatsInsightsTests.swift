import XCTest
@testable import NexClientKit

final class CliStatsInsightsTests: XCTestCase {
    private func metric(_ value: Double?) -> CliStatsMetricDouble {
        CliStatsMetricDouble(value: value, p50: value)
    }

    private func model(_ name: String, totalTokens: Int, tps: Double?) -> CliStatsBreakdownItem {
        CliStatsBreakdownItem(
            key: name,
            name: name,
            totalTokens: totalTokens,
            requestCount: 1,
            cacheHitRate: metric(nil),
            outputTps: metric(tps)
        )
    }

    func testComparesLast7DaysWithPrevious7DaysFillingMissingDays() throws {
        let calendar = [
            CliStatsCalendarDay(date: "2026-12-04", totalTokens: 1_000_000, activeTimeMs: 0, level: 1),
            CliStatsCalendarDay(date: "2026-12-10", totalTokens: 1_000_000, activeTimeMs: 0, level: 1),
            CliStatsCalendarDay(date: "2026-12-12", totalTokens: 1_500_000, activeTimeMs: 0, level: 2),
            CliStatsCalendarDay(date: "2026-12-17", totalTokens: 1_500_000, activeTimeMs: 0, level: 2),
        ]
        let data = CliStatsOverviewResponse(summary: CliStatsSummary(), calendar: calendar)
        let insights = CliStatsInsights.insights(from: data, today: "2026-12-17")
        let trend = try XCTUnwrap(insights.first)
        XCTAssertEqual(trend.id, "trend")
        XCTAssertEqual(trend.value, "+50%")
        XCTAssertEqual(trend.sub, "比前 7 天 · 2.0M → 3.0M")
        XCTAssertEqual(trend.chart, .line([1e6, 0, 0, 0, 0, 0, 1e6, 0, 1.5e6, 0, 0, 0, 0, 1.5e6]))
    }

    func testLeavesOutUnsupportedInsights() {
        XCTAssertEqual(CliStatsInsights.insights(from: CliStatsOverviewResponse(summary: nil), today: "2026-12-17"), [])

        let lone = CliStatsOverviewResponse(
            summary: CliStatsSummary(currentStreakDays: 1),
            models: [model("only", totalTokens: 5, tps: 40)],
            calendar: [CliStatsCalendarDay(date: "2026-12-17", totalTokens: 5, activeTimeMs: 0, level: 1)],
            hourlyDistribution: CliStatsHourlyDistribution(peakHour: nil, buckets: [])
        )
        XCTAssertEqual(CliStatsInsights.insights(from: lone, today: "2026-12-17"), [])
    }

    func testNamesStreakBusiestHourAndTopAndFastestModels() {
        let data = CliStatsOverviewResponse(
            summary: CliStatsSummary(currentStreakDays: 3, longestStreakDays: 5),
            models: [
                model("small", totalTokens: 100, tps: 120),
                model("big", totalTokens: 300, tps: 60),
                model("none", totalTokens: 0, tps: 200),
            ],
            calendar: [
                CliStatsCalendarDay(date: "2026-12-15", totalTokens: 1, activeTimeMs: 0, level: 1),
                CliStatsCalendarDay(date: "2026-12-16", totalTokens: 1, activeTimeMs: 0, level: 1),
                CliStatsCalendarDay(date: "2026-12-17", totalTokens: 1, activeTimeMs: 0, level: 1),
            ],
            hourlyDistribution: CliStatsHourlyDistribution(
                peakHour: 23,
                buckets: [
                    CliStatsHourlyBucket(hour: 23, totalTokens: 300, outputTokens: 0, requestCount: 1, outputTps: metric(nil)),
                    CliStatsHourlyBucket(hour: 9, totalTokens: 100, outputTokens: 0, requestCount: 1, outputTps: metric(nil)),
                ]
            )
        )
        let insights = CliStatsInsights.insights(from: data, today: "2026-12-17")
        XCTAssertEqual(insights.map(\.id), ["streak", "hours", "model", "speed"])

        XCTAssertEqual(insights[0].value, "3 天")
        XCTAssertEqual(insights[0].sub, "最长 5 天 · 近 14 天用了 3 天")

        XCTAssertEqual(insights[1].value, "23:00–00:00")
        XCTAssertEqual(insights[1].sub, "占全天 75% 的 Tokens")
        if case .bars(_, let mark) = insights[1].chart {
            XCTAssertEqual(mark, 23)
        } else {
            XCTFail("expected bars chart for hours")
        }

        XCTAssertEqual(insights[2].value, "big")
        XCTAssertEqual(insights[2].sub, "占 75% · 共 2 个模型")
        XCTAssertEqual(insights[2].chart, .share([75, 25]))

        XCTAssertEqual(insights[3].value, "small")
        XCTAssertEqual(insights[3].sub, "120 tok/s · 平均 90 tok/s")
        XCTAssertEqual(insights[3].chart, .bars(values: [120, 60], mark: 0))
    }

    func testWritesTokenCountsCompactly() {
        XCTAssertEqual([
            CliStatsInsights.compactTokens(0),
            CliStatsInsights.compactTokens(950),
            CliStatsInsights.compactTokens(12_300),
            CliStatsInsights.compactTokens(4_820_000),
            CliStatsInsights.compactTokens(2.5e9),
        ], ["0", "950", "12.3K", "4.8M", "2.5B"])
    }
}
