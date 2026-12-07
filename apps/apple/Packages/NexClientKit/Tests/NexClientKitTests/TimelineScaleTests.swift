import XCTest
@testable import NexClientKit

final class TimelineScaleTests: XCTestCase {
    func testCombinedActivityAndCardBoundaries() {
        let h = TimelineScale.hour
        let ranges = [h...2*h, (5*h/2)...3*h, (20*h)...(21*h)]
        let scale = TimelineScale(activity:ranges,from:0,to:24*h,now:nil)
        XCTAssertEqual(scale.parts.map(\.start), [h,3*h,20*h])
        XCTAssertEqual(scale.parts.map(\.end), [3*h,20*h,21*h])
        XCTAssertEqual(scale.parts[1].width,44)
        XCTAssertNil(scale.ticks.first(where: { $0.ts == 20*h }))
        XCTAssertEqual(scale.ticks.first(where: { $0.ts == 21*h })?.label,"01-02 05:00")
        let midnight = TimelineScale(activity:[(15*h)...(17*h)],from:0,to:24*h,now:nil)
        XCTAssertEqual(midnight.ticks.first(where: { $0.ts == 16*h })?.label,"01-02")
        XCTAssertEqual(scale.cardWidth(start:h,next:nil),scale.x(3*h)-2)
        XCTAssertEqual(scale.cardWidth(start:h,next:2*h),scale.x(2*h)-2)
        XCTAssertEqual(scale.cardWidth(start:20*h,next:nil),scale.width-scale.x(20*h)-2)
    }

    func testShortTitlesAndLossyRows() throws {
        for (prompt, expected) in [("修复 foo.ts 的类型错误。下一句","修复 foo.ts 的类型错误。"),
                                   ("升级到 v0.9.74. Next","升级到 v0.9.74"),("第一行\r\n第二行","第一行")] {
            let turn: [String: Any] = ["id":"t","s":1,"e":2,"kind":"run","outcome":"end","prompt":prompt]
            let row: [String: Any] = ["key":"a","title":"A","state":"future","turns":[turn]]
            let json: [String: Any] = ["level":"hours","now":2,"sessions":[["invalid":true],row]]
            let timeline = try JSONDecoder().decode(CliTimeline.self,from:JSONSerialization.data(withJSONObject:json))
            XCTAssertEqual(timeline.sessions.count,1)
            XCTAssertEqual(timeline.sessions.first?.state,.idle)
            XCTAssertEqual(TimelineText.sentence(timeline.sessions.first?.turns?.first?.prompt),expected)
        }
    }

    func testSavedSummaryAndNameHint() throws {
        for level in ["hours","days"] {
            let json = #"{"level":"LEVEL","summaryModel":"small","now":20,"sessions":[{"key":"a","title":"A","state":"idle","summary":{"goal":"目标","done":["完成"],"now":"确认","next":"","generatedAt":17}},{"key":"b","title":"B","state":"idle"}]}"#.replacingOccurrences(of:"LEVEL",with:level)
            let data = try JSONDecoder().decode(CliTimeline.self,from:Data(json.utf8))
            let summary = try XCTUnwrap(data.sessions.first?.summary)
            XCTAssertEqual(summary.lines,["目标","• 完成","当前：确认"])
            XCTAssertEqual(summary.generatedAt,17)
            XCTAssertEqual(data.summaryModel,"small")
            XCTAssertNil(data.sessions.last?.summary)
        }
    }

    func testSummaryEntryRequiresCoreSupportEvenWhenNoModelIsSelected() throws {
        let old = #"{"level":"hours","now":1,"sessions":[]}"#
        let disabled = #"{"level":"hours","now":1,"sessions":[],"summaryModel":null}"#
        for (json,supported) in [(old,false),(disabled,true)] {
            let data = try JSONDecoder().decode(CliTimeline.self,from:Data(json.utf8))
            XCTAssertEqual(data.supportsSummaries,supported)
            XCTAssertNil(data.summaryModel)
        }
    }

    func testHoursAndDaysDecoding() throws {
        let hours = #"{"level":"hours","now":20,"sessions":[{"key":"d:codex:a","title":"A","state":"idle","hasLedger":true,"online":true,"turns":[{"id":"t","s":1,"e":10,"kind":"run","outcome":"end","plan":{"done":["一","二"],"doing":null},"prompt":"提问。其他","events":[]}]}]}"#
        let chart = try JSONDecoder().decode(CliTimeline.self,from:Data(hours.utf8))
        let turn = try XCTUnwrap(chart.sessions.first?.turns?.first)
        let facts = TimelineRowFacts(title:"A",state:.idle,online:true)
        XCTAssertEqual(TimelineText.barCandidates(facts,TimelineText.blocks([turn])[0]),[["一、二","一 等 2 项","一"],["提问。"]])
        let days = #"{"level":"days","now":20,"days":["2026-12-05"],"sessions":[{"key":"d:codex:a","title":"A","state":"idle","days":[{"date":"2026-12-05","turns":2,"activeMs":2500}]}]}"#
        let chartDays = try JSONDecoder().decode(CliTimeline.self,from:Data(days.utf8))
        XCTAssertEqual(chartDays.sessions.first?.days?.first?.activeMs,2500)
        XCTAssertNil(chartDays.sessions.first?.turns)
    }
}
