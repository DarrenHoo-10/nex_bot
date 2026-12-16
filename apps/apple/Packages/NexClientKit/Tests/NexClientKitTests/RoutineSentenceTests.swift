import XCTest
@testable import NexClientKit

final class RoutineSentenceTests: XCTestCase {
    private static let calendar: Calendar = {
        var cal = Calendar(identifier: .gregorian)
        cal.timeZone = TimeZone(secondsFromGMT: 8 * 3600)!
        return cal
    }()

    private static func makeDate(day: Int, hour: Int, minute: Int = 0) -> Date {
        let components = DateComponents(
            calendar: calendar,
            timeZone: calendar.timeZone,
            year: 2026,
            month: 12,
            day: day,
            hour: hour,
            minute: minute,
            second: 0,
            nanosecond: 0
        )
        return calendar.date(from: components)!
    }

    private let now = RoutineSentenceTests.makeDate(day: 17, hour: 10, minute: 0)

    func testReadsChineseNumbers() {
        let inputs = ["3", "三", "十", "十二", "二十", "二十三", "两", ""]
        let expected: [Int?] = [3, 3, 10, 12, 20, 23, 2, nil]
        XCTAssertEqual(inputs.map { RoutineSentence.chineseNumber($0) }, expected)
    }

    func testSchedulesEveryDayAtATimeAndKeepsRestAsTask() {
        let first = RoutineSentence.parse("每天 9:00 整理昨天的待办", now: now, calendar: Self.calendar)
        XCTAssertEqual(
            first,
            ParsedRoutine(
                schedule: ParsedRoutineSchedule(schedule: .daily(localTime: "09:00"), label: "每天 09:00"),
                span: RoutineTextSpan(start: 0, end: 7),
                action: "整理昨天的待办",
                taskKind: .report,
                problem: nil
            )
        )
        XCTAssertTrue(first.isReady)

        let second = RoutineSentence.parse("每天下午三点半提醒我喝水", now: now, calendar: Self.calendar)
        XCTAssertEqual(
            second.schedule,
            ParsedRoutineSchedule(schedule: .daily(localTime: "15:30"), label: "每天 15:30")
        )
        XCTAssertEqual(second.action, "提醒我喝水")
        XCTAssertEqual(second.taskKind, .reminder)

        let missingAction = RoutineSentence.parse("每天中午 1 点", now: now, calendar: Self.calendar)
        XCTAssertEqual(missingAction.schedule?.schedule, .daily(localTime: "13:00"))
        XCTAssertEqual(missingAction.problem, "写上要做的事")
        XCTAssertFalse(missingAction.isReady)
    }

    func testSchedulesIntervalsWithServerLimits() {
        let twoHours = RoutineSentence.parse("每 2 小时检查一下发版状态", now: now, calendar: Self.calendar)
        XCTAssertEqual(
            twoHours.schedule,
            ParsedRoutineSchedule(schedule: .interval(minutes: 120), label: "每 2 小时")
        )
        XCTAssertEqual(twoHours.action, "检查一下发版状态")
        XCTAssertEqual(twoHours.taskKind, .monitor)
        XCTAssertNil(twoHours.problem)

        let halfHour = RoutineSentence.parse("每隔半小时看看有没有新邮件", now: now, calendar: Self.calendar)
        XCTAssertEqual(
            halfHour.schedule,
            ParsedRoutineSchedule(schedule: .interval(minutes: 30), label: "每 30 分钟")
        )

        let hourly = RoutineSentence.parse("每小时同步一次", now: now, calendar: Self.calendar)
        XCTAssertEqual(
            hourly.schedule,
            ParsedRoutineSchedule(schedule: .interval(minutes: 60), label: "每小时")
        )

        let tooShort = RoutineSentence.parse("每 3 分钟刷新", now: now, calendar: Self.calendar)
        XCTAssertEqual(tooShort.problem, "最短每 5 分钟一次")
        XCTAssertFalse(tooShort.isReady)
    }

    func testSchedulesOnceTodayOrLaterAndRefusesPastTime() {
        let tomorrow = RoutineSentence.parse("明天下午 3 点提醒我交周报", now: now, calendar: Self.calendar)
        XCTAssertEqual(
            tomorrow.schedule,
            ParsedRoutineSchedule(schedule: .once(at: Self.makeDate(day: 18, hour: 15)), label: "明天 15:00")
        )
        XCTAssertEqual(tomorrow.action, "提醒我交周报")
        XCTAssertEqual(tomorrow.taskKind, .reminder)
        XCTAssertNil(tomorrow.problem)

        let relative = RoutineSentence.parse("提醒我开会，30 分钟后", now: now, calendar: Self.calendar)
        XCTAssertEqual(
            relative.schedule,
            ParsedRoutineSchedule(schedule: .once(at: now.addingTimeInterval(30 * 60)), label: "30 分钟后 · 10:30")
        )
        XCTAssertEqual(relative.action, "提醒我开会")
        XCTAssertNil(relative.problem)

        let past = RoutineSentence.parse("今天早上 8 点跑一下测试", now: now, calendar: Self.calendar)
        XCTAssertEqual(past.problem, "这个时间已经过了")
        XCTAssertFalse(past.isReady)
    }

    func testAsksForTimeItCouldNotRead() {
        let missingClock = RoutineSentence.parse("每天提醒我喝水", now: now, calendar: Self.calendar)
        XCTAssertEqual(
            missingClock,
            ParsedRoutine(
                schedule: nil,
                span: nil,
                action: "每天提醒我喝水",
                taskKind: .reminder,
                problem: "写上几点，比如 9:00 或下午 3 点"
            )
        )

        let missingAll = RoutineSentence.parse("整理周报", now: now, calendar: Self.calendar)
        XCTAssertEqual(missingAll.problem, "写上时间：每天 9:00、每 2 小时或明天下午 3 点")
    }

    func testBuildsRoutineDraftWithTruncatedName() throws {
        let longAction = String(repeating: "查", count: 50)
        let parsed = RoutineSentence.parse("每天 9:00 \(longAction)", now: now, calendar: Self.calendar)
        let draft = try XCTUnwrap(parsed.makeDraft(botID: "bot-1", timeZone: Self.calendar.timeZone))
        XCTAssertEqual(draft.botID, "bot-1")
        XCTAssertEqual(draft.name.count, 40)
        XCTAssertEqual(draft.prompt, longAction)
        XCTAssertEqual(draft.schedule, .daily(localTime: "09:00"))
        XCTAssertEqual(draft.timeZone, Self.calendar.timeZone.identifier)
    }
}
