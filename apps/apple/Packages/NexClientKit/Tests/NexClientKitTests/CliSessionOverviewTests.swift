import Foundation
import XCTest
#if canImport(CoreText)
import CoreText
#endif
@testable import NexClientKit

// Cross-platform contract tests for `CliSession` decoding/encoding/equality and `CliSessionOverview` pure rules.
// Loads the repository-root `shared/session-layout-cases.json` directly (never copied or skipped).

private struct SharedLayoutFixture: Decodable {
    let now: Int
    let titles: [TitleCase]
    let safeSummary: [SafeSummaryCase]
    let isColdGroup: [ColdGroupCase]
    let layout: [LayoutCase]
    let layoutDBrief: [LayoutDBriefCase]
    let activeTeamWorkerBrief: [TeamBriefCase]
    let hoverCard: [HoverCardCase]
    let visibleOverview: [VisibleOverviewCase]

    struct TitleCase: Decodable {
        struct SessionInput: Decodable {
            let engine: CliEngine
            let title: String
            let titleSource: CliTitleSource?
        }
        let name: String
        let session: SessionInput
        let rename: String?
        let teamTitle: String?
        let expectedCleaned: String
        let expectedTitle: String
    }

    struct SafeSummaryCase: Decodable {
        let name: String
        let raw: String
        let expected: String?
    }

    struct ColdGroupCase: Decodable {
        struct BranchFlags: Decodable {
            let waiting: Bool?
            let live: Bool?
            let unread: Bool?
            let isError: Bool?
            let isOpen: Bool?
        }
        let name: String
        let latestAt: Int
        let openCount: Int
        let hasNowBranch: Bool
        let branches: [BranchFlags]
        let expected: Bool
    }

    struct LayoutCase: Decodable {
        struct SessionRow: Decodable {
            let key: String
            let nativeId: String
            let projectName: String?
            let repoRoot: String?
            let title: String
            let state: CliSessionState?
            let lastActivityAt: Int
            let brief: String?
            let briefKind: CliBriefKind?
            let depth: Int?
            let childCount: Int?
            let waiting: Bool?
            let live: Bool?
            let unread: Bool?
            let isError: Bool?
            let isOpen: Bool?
        }
        struct ExpectedBranch: Decodable, Equatable {
            let key: String
            let duplicateTitle: Bool
        }
        struct ExpectedGroup: Decodable, Equatable {
            let name: String
            let openCount: Int
            let branches: [ExpectedBranch]
        }
        let name: String
        let now: Int
        let allowRepoFallback: Bool?
        let sessions: [SessionRow]
        let expectedNow: [ExpectedBranch]
        let expectedGroups: [ExpectedGroup]
        let expectedOther: [ExpectedBranch]
    }

    struct WorkerInput: Decodable {
        let id: String
        let name: String
        let engine: CliEngine
        let sessionKey: String?
        let role: String?
        let title: String
        let status: CliTeamWorkerStatus
        let unused: Bool?
        let createdAt: Int?
        let updatedAt: Int?

        func toModel() -> CliTeamWorkerView {
            var worker = CliTeamWorkerView(
                id: id,
                runId: "run-shared",
                name: name,
                engine: engine,
                sessionKey: sessionKey,
                cwd: "/work/shared",
                role: role,
                title: title,
                permissions: .full,
                status: status,
                unused: unused ?? false,
                createdAt: createdAt ?? 0,
                updatedAt: updatedAt ?? 0
            )
            // Preserve explicit empty title as on Web (where `title` is not defaulted to `name`).
            worker.title = title
            return worker
        }
    }

    struct ExpectedBriefItem: Decodable, Equatable {
        let text: String
        let waiting: Bool
    }

    struct LayoutDBriefCase: Decodable {
        struct SessionInput: Decodable {
            let brief: String?
            let briefKind: CliBriefKind?
            let lastSummary: String?
        }
        struct Expected: Decodable, Equatable {
            let text: String
            let kind: CliBriefKind
            let items: [ExpectedBriefItem]?
        }
        let name: String
        let session: SessionInput
        let title: String
        let progressText: String?
        let attentionError: String?
        let attentionPhase: CliAttentionPhase?
        let teamWorkers: [WorkerInput]?
        let expected: Expected?
    }

    struct TeamBriefCase: Decodable {
        struct Expected: Decodable, Equatable {
            let text: String
            let items: [ExpectedBriefItem]
        }
        let name: String
        let workers: [WorkerInput]
        let pending: [String: Int]?
        let expected: Expected?
    }

    struct HoverCardCase: Decodable {
        struct SessionInput: Decodable {
            let engine: CliEngine
            let state: CliSessionState?
            let brief: String?
            let briefKind: CliBriefKind?
            let lastSummary: String?
        }
        struct PlaceInput: Decodable {
            let project: String
            let full: String
        }
        struct ProgressInput: Decodable {
            let statusLabel: String?
            let separator: MainRowProgressSeparator?
            let text: String?
        }
        struct DispatchInput: Decodable {
            let id: String
            let botId: String
            let title: String
            let status: CliAttentionDispatchStatus
            let question: String?
        }
        struct AttentionInput: Decodable {
            let key: String
            let phase: CliAttentionPhase
            let dispatch: DispatchInput?
        }
        struct ChildInput: Decodable {
            let key: String
            let title: String
            let state: CliSessionState
        }
        struct ExpectedSubtask: Decodable, Equatable {
            let key: String
            let title: String
            let statusLabel: String
            let tone: HoverCardSubtaskTone
        }
        struct Expected: Decodable, Equatable {
            let title: String
            let engine: CliEngine
            let project: String?
            let timeText: String?
            let doing: String?
            let doingBrief: String?
            let doingBriefItems: [ExpectedBriefItem]?
            let remaining: String?
            let subtasks: [ExpectedSubtask]
            let moreSubtasks: Int
        }
        let name: String
        let session: SessionInput
        let title: String
        let place: PlaceInput?
        let timeText: String?
        let progress: ProgressInput?
        let waitingLine: String?
        let attention: AttentionInput?
        let teamWorkers: [WorkerInput]?
        let childSessions: [ChildInput]?
        let useActiveWorkerBrief: Bool?
        let expected: Expected
    }

    struct VisibleOverviewCase: Decodable {
        struct ExpectedGroup: Decodable, Equatable {
            let key: String
            let primaryKeys: [String]
            let expandedKeys: [String]
            let visibleKeys: [String]
            let foldedCount: Int
            let expanded: Bool
            let showFoldToggle: Bool
        }
        struct ExpectedOther: Decodable, Equatable {
            let primaryKeys: [String]
            let expandedKeys: [String]
            let visibleKeys: [String]
            let foldedCount: Int
            let expanded: Bool
            let showFoldToggle: Bool
        }
        struct Expected: Decodable, Equatable {
            let nowKeys: [String]
            let groups: [ExpectedGroup]
            let other: ExpectedOther
            let visibleKeys: [String]
            let visibleEntryKeys: [String]
        }
        let name: String
        let now: Int
        let allowRepoFallback: Bool?
        let sessions: [LayoutCase.SessionRow]
        let expandedKeys: [String]
        let showAll: Bool
        let selectedKey: String?
        let expected: Expected
    }
}

final class CliSessionOverviewTests: XCTestCase {
    private func sharedFixtureURL(from filePath: StaticString = #filePath) -> URL? {
        var dir = URL(fileURLWithPath: "\(filePath)").deletingLastPathComponent()
        for _ in 0..<12 {
            let candidate = dir.appendingPathComponent("shared/session-layout-cases.json")
            if FileManager.default.fileExists(atPath: candidate.path) {
                return candidate
            }
            let parent = dir.deletingLastPathComponent()
            if parent.path == dir.path { break }
            dir = parent
        }
        return nil
    }

    private func decodeJSON<T: Decodable>(_ type: T.Type, _ object: Any) throws -> T {
        let data = try JSONSerialization.data(withJSONObject: object)
        return try JSONDecoder().decode(type, from: data)
    }

    // MARK: Shared cross-platform fixture

    func testSharedSessionLayoutCases() throws {
        let url = try XCTUnwrap(sharedFixtureURL(), "shared/session-layout-cases.json must exist in repository root")
        let data = try Data(contentsOf: url)
        let fixture = try JSONDecoder().decode(SharedLayoutFixture.self, from: data)

        let totalCases = fixture.titles.count
            + fixture.safeSummary.count
            + fixture.isColdGroup.count
            + fixture.layout.count
            + fixture.layoutDBrief.count
            + fixture.activeTeamWorkerBrief.count
            + fixture.hoverCard.count
            + fixture.visibleOverview.count
        XCTAssertGreaterThan(totalCases, 0)
        XCTAssertGreaterThan(fixture.titles.count, 0)
        XCTAssertGreaterThan(fixture.safeSummary.count, 0)
        XCTAssertGreaterThan(fixture.isColdGroup.count, 0)
        XCTAssertGreaterThan(fixture.layout.count, 0)
        XCTAssertGreaterThan(fixture.layoutDBrief.count, 0)
        XCTAssertGreaterThan(fixture.activeTeamWorkerBrief.count, 0)
        XCTAssertGreaterThan(fixture.hoverCard.count, 0)
        XCTAssertGreaterThan(fixture.visibleOverview.count, 0)

        for tc in fixture.titles {
            XCTAssertEqual(
                CliSessionOverview.cleanSessionTitle(tc.session.title),
                tc.expectedCleaned,
                "titles.clean:\(tc.name)"
            )
            let s = CliSession(
                key: "d1:\(tc.session.engine.rawValue):t1",
                deviceId: "d1",
                engine: tc.session.engine,
                nativeId: "t1",
                cwd: "/work/shared",
                title: tc.session.title,
                titleSource: tc.session.titleSource
            )
            XCTAssertEqual(
                CliSessionOverview.resolveMainRowTitle(session: s, rename: tc.rename, teamTitle: tc.teamTitle),
                tc.expectedTitle,
                "titles.resolve:\(tc.name)"
            )
        }

        for tc in fixture.safeSummary {
            let actual = CliSessionOverview.safeSidebarSummary(tc.raw)
            XCTAssertEqual(actual, tc.expected, "safeSummary:\(tc.name)")
            if let actual {
                XCTAssertLessThanOrEqual(actual.utf16.count, CliSessionOverview.briefMaxUTF16, "safeSummary.utf16:\(tc.name)")
            }
        }

        for tc in fixture.isColdGroup {
            let branches = tc.branches.enumerated().map { idx, b -> CliProjectOverviewBranch in
                let s = CliSession(
                    key: "d1:claude:cold-\(idx)",
                    deviceId: "d1",
                    nativeId: "cold-\(idx)",
                    cwd: "/work/shared",
                    lastActivityAt: tc.latestAt
                )
                return CliProjectOverviewBranch(
                    root: s,
                    waiting: b.waiting ?? false,
                    live: b.live ?? false,
                    unread: b.unread ?? false,
                    isError: b.isError ?? false,
                    isOpen: b.isOpen ?? false,
                    entries: [CliSessionOutline(id: s.key)]
                )
            }
            XCTAssertEqual(
                CliSessionOverview.isColdProjectGroup(
                    latestAt: tc.latestAt,
                    openCount: tc.openCount,
                    branches: branches,
                    now: fixture.now,
                    hasNowBranch: tc.hasNowBranch
                ),
                tc.expected,
                "isColdGroup:\(tc.name)"
            )
        }

        for tc in fixture.layout {
            var sessionsByKey: [CliSessionKey: CliSession] = [:]
            var flagsByKey: [CliSessionKey: SharedLayoutFixture.LayoutCase.SessionRow] = [:]
            var outline: [CliSessionOutline] = []
            var allSessions: [CliSession] = []
            for row in tc.sessions {
                let s = CliSession(
                    key: row.key,
                    deviceId: "d1",
                    engine: .claude,
                    nativeId: row.nativeId,
                    cwd: "/work/shared",
                    title: row.title,
                    state: row.state ?? .idle,
                    lastActivityAt: row.lastActivityAt,
                    repoRoot: row.repoRoot,
                    brief: row.brief,
                    briefKind: row.briefKind,
                    projectName: row.projectName
                )
                sessionsByKey[row.key] = s
                allSessions.append(s)
                flagsByKey[row.key] = row
                outline.append(CliSessionOutline(
                    id: row.key,
                    depth: row.depth ?? 0,
                    childCount: row.childCount ?? 0,
                    guides: []
                ))
            }
            let allowRepoFallback = tc.allowRepoFallback
                ?? CliSessionOverview.usesLegacyRepoProjectFallback(for: allSessions)
            let actual = CliSessionOverview.buildProjectOverviewLayout(
                outline: outline,
                sessionsByKey: sessionsByKey,
                isWaiting: { _, entries in entries.contains { flagsByKey[$0.id]?.waiting == true } },
                isLive: { _, entries in entries.contains { flagsByKey[$0.id]?.live == true } },
                isUnread: { flagsByKey[$0.key]?.unread == true },
                isError: { flagsByKey[$0.key]?.isError == true },
                isOpen: { flagsByKey[$0.key]?.isOpen == true },
                titleOf: { $0.title },
                allowRepoFallback: allowRepoFallback,
                now: tc.now
            )
            XCTAssertEqual(
                actual.nowBranches.map { SharedLayoutFixture.LayoutCase.ExpectedBranch(key: $0.root.key, duplicateTitle: $0.duplicateTitle) },
                tc.expectedNow,
                "layout.now:\(tc.name)"
            )
            XCTAssertEqual(
                actual.groups.map { group in
                    SharedLayoutFixture.LayoutCase.ExpectedGroup(
                        name: group.name,
                        openCount: group.openCount,
                        branches: group.branches.map {
                            SharedLayoutFixture.LayoutCase.ExpectedBranch(key: $0.root.key, duplicateTitle: $0.duplicateTitle)
                        }
                    )
                },
                tc.expectedGroups,
                "layout.groups:\(tc.name)"
            )
            XCTAssertEqual(
                actual.otherBranches.map { SharedLayoutFixture.LayoutCase.ExpectedBranch(key: $0.root.key, duplicateTitle: $0.duplicateTitle) },
                tc.expectedOther,
                "layout.other:\(tc.name)"
            )
        }

        for tc in fixture.layoutDBrief {
            let s = CliSession(
                key: "d1:claude:b1",
                deviceId: "d1",
                nativeId: "b1",
                cwd: "/work/shared",
                lastSummary: tc.session.lastSummary,
                brief: tc.session.brief,
                briefKind: tc.session.briefKind
            )
            let actual = CliSessionOverview.resolveLayoutDBrief(
                session: s,
                title: tc.title,
                progressText: tc.progressText,
                attentionError: tc.attentionError,
                attentionPhase: tc.attentionPhase,
                teamWorkers: tc.teamWorkers?.map { $0.toModel() }
            )
            let projected = actual.map { b in
                SharedLayoutFixture.LayoutDBriefCase.Expected(
                    text: b.text,
                    kind: b.kind,
                    items: b.items?.map { SharedLayoutFixture.ExpectedBriefItem(text: $0.text, waiting: $0.waiting) }
                )
            }
            XCTAssertEqual(projected, tc.expected, "layoutDBrief:\(tc.name)")
        }

        for tc in fixture.activeTeamWorkerBrief {
            let actual = CliSessionOverview.resolveActiveTeamWorkerBrief(
                tc.workers.map { $0.toModel() },
                pending: tc.pending
            )
            let projected = actual.map { b in
                SharedLayoutFixture.TeamBriefCase.Expected(
                    text: b.text,
                    items: b.items.map { SharedLayoutFixture.ExpectedBriefItem(text: $0.text, waiting: $0.waiting) }
                )
            }
            XCTAssertEqual(projected, tc.expected, "activeTeamWorkerBrief:\(tc.name)")
            if let actual {
                XCTAssertLessThanOrEqual(actual.text.utf16.count, CliSessionOverview.briefMaxUTF16, "activeTeamWorkerBrief.utf16:\(tc.name)")
            }
        }

        for tc in fixture.hoverCard {
            let s = CliSession(
                key: "d1:\(tc.session.engine.rawValue):h1",
                deviceId: "d1",
                engine: tc.session.engine,
                nativeId: "h1",
                cwd: "/work/shared",
                state: tc.session.state ?? .idle,
                lastSummary: tc.session.lastSummary,
                brief: tc.session.brief,
                briefKind: tc.session.briefKind
            )
            let attention: CliAttentionView? = tc.attention.map { att in
                CliAttentionView(
                    key: att.key,
                    phase: att.phase,
                    rank: 0,
                    counted: att.phase == .error || att.phase == .needsYou || att.phase == .decide,
                    since: 100,
                    dispatch: att.dispatch.map { d in
                        CliAttentionDispatch(
                            id: d.id,
                            botId: d.botId,
                            title: d.title,
                            status: d.status,
                            reworkCount: 0,
                            question: d.question
                        )
                    }
                )
            }
            let actual = CliSessionOverview.buildHoverCardModel(
                session: s,
                title: tc.title,
                place: tc.place.map { MainRowPlace(project: $0.project, full: $0.full) },
                timeText: tc.timeText,
                progress: tc.progress.map { MainRowProgress(statusLabel: $0.statusLabel, separator: $0.separator, text: $0.text) },
                waitingLine: tc.waitingLine,
                attention: attention,
                teamWorkers: tc.teamWorkers?.map { $0.toModel() },
                childSessions: tc.childSessions?.map { HoverCardChildSession(key: $0.key, title: $0.title, state: $0.state) },
                useActiveWorkerBrief: tc.useActiveWorkerBrief ?? false
            )
            let projected = SharedLayoutFixture.HoverCardCase.Expected(
                title: actual.title,
                engine: actual.engine,
                project: actual.project,
                timeText: actual.timeText,
                doing: actual.doing,
                doingBrief: actual.doingBrief,
                doingBriefItems: actual.doingBriefItems?.map { SharedLayoutFixture.ExpectedBriefItem(text: $0.text, waiting: $0.waiting) },
                remaining: actual.remaining,
                subtasks: actual.subtasks.map {
                    SharedLayoutFixture.HoverCardCase.ExpectedSubtask(
                        key: $0.key,
                        title: $0.title,
                        statusLabel: $0.statusLabel,
                        tone: $0.tone
                    )
                },
                moreSubtasks: actual.moreSubtasks
            )
            XCTAssertEqual(projected, tc.expected, "hoverCard:\(tc.name)")
        }

        for tc in fixture.visibleOverview {
            var sessionsByKey: [CliSessionKey: CliSession] = [:]
            var flagsByKey: [CliSessionKey: SharedLayoutFixture.LayoutCase.SessionRow] = [:]
            var outline: [CliSessionOutline] = []
            var allSessions: [CliSession] = []
            for row in tc.sessions {
                let s = CliSession(
                    key: row.key,
                    deviceId: "d1",
                    engine: .claude,
                    nativeId: row.nativeId,
                    cwd: "/work/shared",
                    title: row.title,
                    state: row.state ?? .idle,
                    lastActivityAt: row.lastActivityAt,
                    repoRoot: row.repoRoot,
                    brief: row.brief,
                    briefKind: row.briefKind,
                    projectName: row.projectName
                )
                sessionsByKey[row.key] = s
                allSessions.append(s)
                flagsByKey[row.key] = row
                outline.append(CliSessionOutline(
                    id: row.key,
                    depth: row.depth ?? 0,
                    childCount: row.childCount ?? 0,
                    guides: []
                ))
            }
            let allowRepoFallback = tc.allowRepoFallback
                ?? CliSessionOverview.usesLegacyRepoProjectFallback(for: allSessions)
            let layout = CliSessionOverview.buildProjectOverviewLayout(
                outline: outline,
                sessionsByKey: sessionsByKey,
                isWaiting: { _, entries in entries.contains { flagsByKey[$0.id]?.waiting == true } },
                isLive: { _, entries in entries.contains { flagsByKey[$0.id]?.live == true } },
                isUnread: { flagsByKey[$0.key]?.unread == true },
                isError: { flagsByKey[$0.key]?.isError == true },
                isOpen: { flagsByKey[$0.key]?.isOpen == true },
                titleOf: { $0.title },
                allowRepoFallback: allowRepoFallback,
                now: tc.now
            )
            let expandedSet = Set(tc.expandedKeys)
            let actual = CliSessionOverview.resolveVisibleOverview(
                layout,
                expandedKeys: expandedSet,
                showAll: tc.showAll,
                selectedKey: tc.selectedKey,
                allowRepoFallback: allowRepoFallback
            )
            let visibleRootKeys = actual.visibleBranches.map(\.root.key)
            XCTAssertEqual(Set(visibleRootKeys).count, visibleRootKeys.count, "visibleOverview.noDuplicates:\(tc.name)")

            let projected = SharedLayoutFixture.VisibleOverviewCase.Expected(
                nowKeys: actual.nowBranches.map(\.root.key),
                groups: actual.groups.map { g in
                    SharedLayoutFixture.VisibleOverviewCase.ExpectedGroup(
                        key: g.group.key,
                        primaryKeys: g.primaryBranches.map(\.root.key),
                        expandedKeys: g.expandedBranches.map(\.root.key),
                        visibleKeys: g.visibleBranches.map(\.root.key),
                        foldedCount: g.foldedCount,
                        expanded: g.expanded,
                        showFoldToggle: g.showFoldToggle
                    )
                },
                other: SharedLayoutFixture.VisibleOverviewCase.ExpectedOther(
                    primaryKeys: actual.other.primaryBranches.map(\.root.key),
                    expandedKeys: actual.other.expandedBranches.map(\.root.key),
                    visibleKeys: actual.other.visibleBranches.map(\.root.key),
                    foldedCount: actual.other.foldedCount,
                    expanded: actual.other.expanded,
                    showFoldToggle: actual.other.showFoldToggle
                ),
                visibleKeys: visibleRootKeys,
                visibleEntryKeys: actual.visibleBranches.flatMap { $0.entries.map(\.id) }
            )
            XCTAssertEqual(projected, tc.expected, "visibleOverview:\(tc.name)")
        }
    }

    // MARK: CliSession decoding, lossy field dropping, encoding, equality & legacy Core fallback

    func testCliSessionDecodesOverviewFieldsAndRoundTrips() throws {
        var row = cliSessionJSON(at: 2000, title: "帮我优化侧边栏")
        row["titleSource"] = "memory"
        row["lastSummary"] = "已完成分组排序。"
        row["brief"] = "还差：补齐单测"
        row["briefKind"] = "open"
        row["projectName"] = "AlphaProj"

        let decoded = try decodeJSON(CliSession.self, row)
        XCTAssertEqual(decoded.titleSource, .memory)
        XCTAssertEqual(decoded.lastSummary, "已完成分组排序。")
        XCTAssertEqual(decoded.brief, "还差：补齐单测")
        XCTAssertEqual(decoded.briefKind, .open)
        XCTAssertEqual(decoded.projectName, "AlphaProj")

        // Exact UTF-16 boundary lengths (120 / 120 / 40) are accepted.
        row["lastSummary"] = String(repeating: "a", count: 118) + "😀" // 120 UTF-16 units
        row["brief"] = String(repeating: "b", count: 118) + "😀" // 120 UTF-16 units
        row["briefKind"] = "done"
        row["projectName"] = String(repeating: "p", count: 38) + "😀" // 40 UTF-16 units
        let bounded = try decodeJSON(CliSession.self, row)
        XCTAssertEqual(bounded.lastSummary?.utf16.count, 120)
        XCTAssertEqual(bounded.brief?.utf16.count, 120)
        XCTAssertEqual(bounded.briefKind, .done)
        XCTAssertEqual(bounded.projectName?.utf16.count, 40)

        // Encode -> decode round-trip preserves all 5 fields.
        let encoded = try JSONEncoder().encode(decoded)
        let roundTripped = try JSONDecoder().decode(CliSession.self, from: encoded)
        XCTAssertEqual(roundTripped, decoded)
    }

    func testCliSessionDropsOnlyInvalidOrOversizedOverviewFields() throws {
        // Wrong types
        var badTypes = cliSessionJSON("d1:claude:s-types", at: 1000)
        badTypes["titleSource"] = 123
        badTypes["lastSummary"] = ["not", "a", "string"]
        badTypes["brief"] = true
        badTypes["briefKind"] = ["open"]
        badTypes["projectName"] = ["name": "x"]
        let s1 = try decodeJSON(CliSession.self, badTypes)
        XCTAssertEqual(s1.key, "d1:claude:s-types")
        XCTAssertNil(s1.titleSource)
        XCTAssertNil(s1.lastSummary)
        XCTAssertNil(s1.brief)
        XCTAssertNil(s1.briefKind)
        XCTAssertNil(s1.projectName)

        // Unknown enum values & overlong UTF-16 strings (emoji = 2 UTF-16 units -> 121 / 41)
        var badValues = cliSessionJSON("d1:claude:s-vals", at: 1000)
        badValues["titleSource"] = "unknown_source"
        badValues["lastSummary"] = String(repeating: "a", count: 119) + "😀" // 121 UTF-16
        badValues["brief"] = String(repeating: "b", count: 119) + "😀" // 121 UTF-16
        badValues["briefKind"] = "open" // must drop when brief was dropped
        badValues["projectName"] = String(repeating: "p", count: 39) + "😀" // 41 UTF-16
        let s2 = try decodeJSON(CliSession.self, badValues)
        XCTAssertEqual(s2.key, "d1:claude:s-vals")
        XCTAssertNil(s2.titleSource)
        XCTAssertNil(s2.lastSummary)
        XCTAssertNil(s2.brief)
        XCTAssertNil(s2.briefKind)
        XCTAssertNil(s2.projectName)

        // Valid brief with invalid briefKind keeps brief and drops only briefKind
        var badKind = cliSessionJSON("d1:claude:s-kind", at: 1000)
        badKind["brief"] = "有效概览"
        badKind["briefKind"] = "invalid_kind"
        let s3 = try decodeJSON(CliSession.self, badKind)
        XCTAssertEqual(s3.brief, "有效概览")
        XCTAssertNil(s3.briefKind)

        // Empty strings drop only those fields, and briefKind without brief drops briefKind
        var emptyFields = cliSessionJSON("d1:claude:s-empty", at: 1000)
        emptyFields["lastSummary"] = ""
        emptyFields["brief"] = ""
        emptyFields["briefKind"] = "error"
        emptyFields["projectName"] = ""
        let s4 = try decodeJSON(CliSession.self, emptyFields)
        XCTAssertNil(s4.lastSummary)
        XCTAssertNil(s4.brief)
        XCTAssertNil(s4.briefKind)
        XCTAssertNil(s4.projectName)

        // Whole list snapshot stays intact when one session has malformed optional fields
        let snapshot = try decodeJSON(CliSnapshot.self, [
            "devices": [],
            "sessions": [badTypes, badValues, badKind, emptyFields],
            "requests": [],
            "workbench": [],
            "deletedKeys": [],
        ] as [String: Any])
        XCTAssertEqual(snapshot.sessions.count, 4)
    }

    func testCliSessionLegacyCoreFallbackAndEquality() throws {
        // Legacy Core without any of the 5 new fields decodes cleanly:
        // Git repo session (with repoRoot) falls back to repo name; loose folder (without repoRoot) falls back to nil ("其他").
        var legacyRepoJSON = cliSessionJSON(cwd: "/work/sample-repo/sub", title: "帮我检查日志")
        legacyRepoJSON["repoRoot"] = "/work/sample-repo"
        let legacyRepo = try decodeJSON(CliSession.self, legacyRepoJSON)
        XCTAssertNil(legacyRepo.titleSource)
        XCTAssertNil(legacyRepo.lastSummary)
        XCTAssertNil(legacyRepo.brief)
        XCTAssertNil(legacyRepo.briefKind)
        XCTAssertNil(legacyRepo.projectName)
        XCTAssertEqual(CliSessionOverview.fallbackProjectName(for: legacyRepo, allowRepoFallback: true), "sample-repo")
        XCTAssertNil(CliSessionOverview.fallbackProjectName(for: legacyRepo, allowRepoFallback: false))
        XCTAssertNil(CliSessionOverview.fallbackProjectName(for: legacyRepo))
        XCTAssertEqual(CliSessions.title(legacyRepo), "检查日志")

        let legacyLooseJSON = cliSessionJSON(cwd: "/work/loose-dir", title: "随便聊聊")
        let legacyLoose = try decodeJSON(CliSession.self, legacyLooseJSON)
        XCTAssertNil(CliSessionOverview.fallbackProjectName(for: legacyLoose, allowRepoFallback: true))

        XCTAssertTrue(CliSessionOverview.usesLegacyRepoProjectFallback(for: [legacyRepo, legacyLoose]))
        var namedRepo = legacyRepo
        namedRepo.projectName = "DemoApp"
        XCTAssertFalse(CliSessionOverview.usesLegacyRepoProjectFallback(for: [namedRepo, legacyRepo]))

        // Changing any of the 5 new fields breaks equality (so UI diffing refreshes).
        let base = CliSession(
            key: "d1:claude:eq1",
            deviceId: "d1",
            nativeId: "eq1",
            cwd: "/work/sample-repo",
            title: "任务",
            titleSource: .prompt,
            lastSummary: "旧摘要",
            brief: "旧概览",
            briefKind: .done,
            projectName: "Alpha"
        )
        var diffBrief = base; diffBrief.brief = "新概览"
        var diffKind = base; diffKind.briefKind = .open
        var diffProject = base; diffProject.projectName = "Beta"
        var diffSummary = base; diffSummary.lastSummary = "新摘要"
        var diffSource = base; diffSource.titleSource = .native

        XCTAssertNotEqual(base, diffBrief)
        XCTAssertNotEqual(base, diffKind)
        XCTAssertNotEqual(base, diffProject)
        XCTAssertNotEqual(base, diffSummary)
        XCTAssertNotEqual(base, diffSource)

        // Hash consistency for identical values.
        let copy = base
        XCTAssertEqual(base, copy)
        XCTAssertEqual(base.hashValue, copy.hashValue)
    }

    @MainActor
    func testCliAgentsModelListDeltaPropagatesOverviewFieldChanges() throws {
        let model = CliAgentsModel(client: { fatalError("unexpected request") })
        let initial = CliSession(
            key: "d1:claude:s1",
            deviceId: "d1",
            nativeId: "s1",
            cwd: "/work/sample-repo",
            title: "任务",
            lastActivityAt: 1000,
            lastSummary: "旧摘要",
            brief: "旧概览",
            briefKind: .done,
            projectName: "Alpha"
        )
        model.handle(.message(.list(devices: [CliDevice(id: "d1", name: "Dev", online: true)], sessions: [initial])))
        XCTAssertEqual(model.session(for: initial.key)?.brief, "旧概览")

        var updated = initial
        updated.brief = "还差：补测"
        updated.briefKind = .open
        updated.projectName = "Beta"
        updated.lastSummary = "新摘要"
        updated.titleSource = .memory
        model.handle(.message(.listDelta(upserts: [updated], removes: [], devices: nil, summarySettingsChanged: false)))

        let live = try XCTUnwrap(model.session(for: initial.key))
        XCTAssertEqual(live.brief, "还差：补测")
        XCTAssertEqual(live.briefKind, .open)
        XCTAssertEqual(live.projectName, "Beta")
        XCTAssertEqual(live.lastSummary, "新摘要")
        XCTAssertEqual(live.titleSource, .memory)
    }

    @MainActor
    func testCliAgentsModelTracksNonIdleAttentionPhasesByKey() {
        let model = CliAgentsModel(client: { fatalError("unexpected request") })
        model.handle(.message(.attention(
            sessions: [
                CliAttentionView(key: "d1:claude:err", phase: .error, rank: 0, counted: true, since: 100),
                CliAttentionView(key: "d1:claude:work", phase: .working, rank: 30, counted: false, since: 100),
                CliAttentionView(key: "d1:claude:idle", phase: .idle, rank: 40, counted: false, since: 100),
            ],
            needsYou: 1,
            unread: 0
        )))
        XCTAssertEqual(model.attentionPhaseByKey, [
            "d1:claude:err": .error,
            "d1:claude:work": .working,
        ])
    }

    // MARK: - Two-Line Trailing Meta Truncation Tests

    /// Deterministic unit-width measure: CJK & emoji = 20pt, ellipsis = 12pt, ASCII = 10pt.
    private func unitMeasure(_ text: String) -> Double {
        var w = 0.0
        for ch in text {
            if ch == "…" {
                w += 12
            } else if ch.unicodeScalars.count > 1 || ch.unicodeScalars.first!.value > 0x7F {
                w += 20
            } else {
                w += 10
            }
        }
        return w
    }

    /// Deterministic simple grapheme-greedy line breaker for pure unit-width tests.
    private func unitBreaker(_ text: String) -> (_ start: Int, _ maxWidth: Double) -> Int {
        let chars = Array(text)
        return { start, maxWidth in
            var used = 0.0
            var idx = start
            while idx < chars.count {
                let w = self.unitMeasure(String(chars[idx]))
                if used + w > maxWidth + 0.001 { break }
                used += w
                idx += 1
            }
            return idx
        }
    }

    func testTwoLineTruncationFitsOneLineWithMeta() {
        let text = "简短概览"
        let res = CliSessionOverview.layoutTwoLinesWithTrailingMeta(
            text: text,
            width: 200,
            prefixWidth: 0,
            trailingWidth: 60,
            gap: 8,
            suggestLineBreak: unitBreaker(text),
            measure: unitMeasure
        )
        // 4 CJK chars = 80pt; 80 + 60 + 8 = 148 <= 200
        XCTAssertEqual(res.metaPlacement, .inlineLine1)
        XCTAssertEqual(res.line1, "简短概览")
        XCTAssertNil(res.line2)
        XCTAssertFalse(res.truncated)
    }

    func testTwoLineTruncationOneLineFitsTextButNotMetaMovesMetaToLine2() {
        let text = "一二三四五六七八"
        let res = CliSessionOverview.layoutTwoLinesWithTrailingMeta(
            text: text,
            width: 180,
            prefixWidth: 0,
            trailingWidth: 60,
            gap: 8,
            suggestLineBreak: unitBreaker(text),
            measure: unitMeasure
        )
        // 8 CJK chars = 160pt <= 180, but 160 + 68 = 228 > 180 -> meta drops to line 2 right, no truncation
        XCTAssertEqual(res.metaPlacement, .metaOnlyLine2)
        XCTAssertEqual(res.line1, "一二三四五六七八")
        XCTAssertNil(res.line2)
        XCTAssertFalse(res.truncated)
    }

    func testTwoLineTruncationExactFitOnTwoLinesDoesNotTruncate() {
        // Line 1 budget = 100 (5 CJK chars = 100pt).
        // Line 2 budget = 100 - (52 + 8) = 40 (2 CJK chars = 40pt, exact fit).
        let text = "甲乙丙丁戊己庚"
        let res = CliSessionOverview.layoutTwoLinesWithTrailingMeta(
            text: text,
            width: 100,
            prefixWidth: 0,
            trailingWidth: 52,
            gap: 8,
            suggestLineBreak: unitBreaker(text),
            measure: unitMeasure
        )
        XCTAssertEqual(res.metaPlacement, .inlineLine2)
        XCTAssertEqual(res.line1, "甲乙丙丁戊")
        XCTAssertEqual(res.line2, "己庚")
        XCTAssertEqual(res.renderedLine2, "己庚")
        XCTAssertFalse(res.truncated)
    }

    func testTwoLineTruncationOverflowTruncatesLine2WithEllipsis() {
        // Line 1 budget = 120 - 12 (dot prefix) = 108 -> 5 CJK chars (100pt)
        // Line 2 budget = 120 - (48 + 8) = 64 -> with ellipsis (12pt), max 2 CJK chars (40+12=52 <= 64, 3 CJK = 60+12=72 > 64)
        let text = "还差：主端执行或改为禁用内置工具换替代方案未定"
        let res = CliSessionOverview.layoutTwoLinesWithTrailingMeta(
            text: text,
            width: 120,
            prefixWidth: 12,
            trailingWidth: 48,
            gap: 8,
            suggestLineBreak: unitBreaker(text),
            measure: unitMeasure
        )
        XCTAssertEqual(res.metaPlacement, .inlineLine2)
        XCTAssertEqual(res.line1, "还差：主端")
        XCTAssertEqual(res.line2, "执行")
        XCTAssertEqual(res.renderedLine2, "执行…")
        XCTAssertTrue(res.truncated)
        XCTAssertLessThanOrEqual(unitMeasure(res.renderedLine2 ?? "") + 48 + 8, 120)
    }

    func testTwoLineTruncationStripsPunctuationAndSpacesBeforeEllipsis() {
        // Each punctuation mark sits right at the truncation boundary on line 2 and must be stripped before "…".
        let cases: [(text: String, expectedLine2: String)] = [
            ("第一行满格方案，第二段内容", "方案"),
            ("第一行满格方案、第二段内容", "方案"),
            ("第一行满格还差：未完成内容", "还差"),
            ("第一行满格step, more words", "step"),
            ("第一行满格tags: more words", "tags"),
            ("第一行满格方案， 第二段内容", "方案"),
            ("第一行满格方案…第二段内容", "方案"),
        ]
        for tc in cases {
            // Width 100 fits 5 CJK chars on line 1 ("第一行满格").
            // Line 2 budget = 100 - (20 + 8) = 72 -> fits 3 CJK chars + "…" (60+12=72) or 4 ASCII + punct + "…".
            let res = CliSessionOverview.layoutTwoLinesWithTrailingMeta(
                text: tc.text,
                width: 100,
                prefixWidth: 0,
                trailingWidth: 20,
                gap: 8,
                suggestLineBreak: unitBreaker(tc.text),
                measure: unitMeasure
            )
            XCTAssertTrue(res.truncated, "expected truncation for \(tc.text)")
            XCTAssertEqual(res.line2, tc.expectedLine2, "line2 for \(tc.text)")
            XCTAssertEqual(res.renderedLine2, tc.expectedLine2 + "…", "renderedLine2 for \(tc.text)")
            XCTAssertFalse((res.renderedLine2 ?? "").hasSuffix("……"), "must never emit double ellipsis for \(tc.text)")
        }
    }

    func testTwoLineTruncationPreservesCompleteEmojiGraphemeClusters() {
        // Multi-scalar ZWJ family emoji and flag emoji must never be split.
        let family = "👨‍👩‍👧‍👦"
        let flag = "🇨🇳"
        let text = "测试\(family)完成\(flag)继续\(family)补充"
        let res = CliSessionOverview.layoutTwoLinesWithTrailingMeta(
            text: text,
            width: 100,
            prefixWidth: 0,
            trailingWidth: 30,
            gap: 8,
            suggestLineBreak: unitBreaker(text),
            measure: unitMeasure
        )
        // Line 1 = 5 graphemes (100pt): "测","试",family,"完","成"
        // Line 2 budget = 100 - 38 = 62 -> 2 graphemes + "…" = 40 + 12 = 52 <= 62 (3 graphemes + "…" = 72 > 62)
        XCTAssertEqual(res.metaPlacement, .inlineLine2)
        XCTAssertEqual(res.line1, "测试\(family)完成")
        XCTAssertEqual(res.line2, "\(flag)继")
        XCTAssertTrue(res.truncated)
        XCTAssertEqual(res.renderedLine2, "\(flag)继…")
        // Verify every grapheme in output came intact from the input (no dangling ZWJ / regional indicator).
        let reconstructedPrefix = Array(res.line1) + Array(res.line2 ?? "")
        XCTAssertEqual(reconstructedPrefix, Array(text).prefix(reconstructedPrefix.count).map { $0 })
    }

    func testTwoLineTruncationHandlesUltraNarrowWidthSafely() {
        let text = "很长的一段概览文字"
        let res = CliSessionOverview.layoutTwoLinesWithTrailingMeta(
            text: text,
            width: 35,
            prefixWidth: 12,
            trailingWidth: 30,
            gap: 8,
            suggestLineBreak: unitBreaker(text),
            measure: unitMeasure
        )
        // Line 1 still advances by at least 1 grapheme; line 2 budget is 0 so line 2 truncates cleanly without crashing.
        XCTAssertEqual(res.line1, "很")
        XCTAssertEqual(res.metaPlacement, .inlineLine2)
        XCTAssertEqual(res.line2, "")
        XCTAssertTrue(res.truncated)
        XCTAssertEqual(res.renderedLine2, "…")
    }

    #if canImport(CoreText)
    private func coreTextFont(_ size: CGFloat) -> CTFont {
        CTFontCreateUIFontForLanguage(.system, size, nil)
            ?? CTFontCreateWithName("HelveticaNeue" as CFString, size, nil)
    }

    func testCoreTextLineBreakRespectsChineseKinsokuNoLeadingEndPunctuation() {
        let forbiddenLineStart: Set<Character> = Set("，。、；：！？）」』》…")
        let font = coreTextFont(13)
        let samples = [
            "已完成侧边栏分组，等待进一步真机验证结果反馈",
            "主端实现全部完成。下一步继续补齐回归测试用例",
            "支持项目名、设备名、状态标签与时间显示对齐",
            "第一阶段先收敛接口；第二阶段再推进性能优化工作",
            "待确认：是否需要保留旧版兼容开关并同步文档",
            "检查发现异常！需要立即排查数据库连接池状态",
            "是否确认合并当前分支？请先复核所有检查结果",
            "修复概览文案（含长括号说明）在窄屏下的截断问题",
            "引用「侧边栏规范」并按设计稿对齐行高与间距",
            "同步『多端一致性』检查清单中的全部核心条款",
            "参考《排版与断行规范》调整中文标点避头尾规则",
            "正在汇总多轮审查意见…请稍候查看最终报告内容",
        ]
        for text in samples {
            for width in stride(from: 64.0, through: 220.0, by: 3.0) {
                let res = CliSessionOverview.layoutTwoLinesWithCoreText(
                    text: text,
                    font: font,
                    width: width,
                    prefixWidth: 0,
                    trailingWidth: 44,
                    gap: 8
                )
                if let line2 = res.line2, let first = line2.first {
                    XCTAssertFalse(
                        forbiddenLineStart.contains(first),
                        "Line 2 must not start with forbidden punctuation '\(first)' for width=\(width), text=\(text) -> l1=[\(res.line1)], l2=[\(line2)]"
                    )
                }
            }
        }
    }

    func testCoreTextLineBreakRespectsChineseKinsokuNoTrailingOpeningBrackets() {
        let forbiddenLineEnd: Set<Character> = Set("（「『《")
        let font = coreTextFont(13)
        let samples = [
            "甲乙丙丁（说明文字很长用来触发断行）结束内容",
            "测试中文「引号内的较长标题文案」继续补充说明",
            "核对文档『内部设计稿说明文本』以及验收标准",
            "阅读材料《系统排版与断行规则手册》整理结论",
        ]
        for text in samples {
            for width in stride(from: 64.0, through: 220.0, by: 3.0) {
                let res = CliSessionOverview.layoutTwoLinesWithCoreText(
                    text: text,
                    font: font,
                    width: width,
                    prefixWidth: 0,
                    trailingWidth: 44,
                    gap: 8
                )
                if res.line2 != nil, let last = res.line1.last {
                    XCTAssertFalse(
                        forbiddenLineEnd.contains(last),
                        "Line 1 must not end with opening bracket '\(last)' for width=\(width), text=\(text) -> l1=[\(res.line1)], l2=[\(res.line2 ?? "")]"
                    )
                }
            }
        }
    }

    func testCoreTextLineBreakHandlesLongEnglishWordsEmojiAndUltraNarrowWidths() {
        let font = coreTextFont(12)

        // Long English word preceded by short prefix wraps at word boundary via CoreText, then truncates cleanly on line 2.
        let prefixed = "fix supercalifragilisticexpialidocious overflow in sidebar"
        let resPrefixed = CliSessionOverview.layoutTwoLinesWithCoreText(
            text: prefixed,
            font: font,
            width: 120,
            prefixWidth: 0,
            trailingWidth: 40,
            gap: 8
        )
        XCTAssertEqual(resPrefixed.line1, "fix")
        XCTAssertEqual(resPrefixed.metaPlacement, .inlineLine2)
        XCTAssertTrue(resPrefixed.truncated)
        XCTAssertNotNil(resPrefixed.renderedLine2)
        XCTAssertLessThanOrEqual(
            CliSessionOverview.measureCoreTextWidth(resPrefixed.renderedLine2 ?? "", font: font, safetyMargin: 0),
            120 - 40 - 8
        )

        // Single huge English token wider than line 1 breaks mid-token cleanly and fits within both line budgets.
        let singleLong = "supercalifragilisticexpialidocious_and_more_characters"
        let resSingle = CliSessionOverview.layoutTwoLinesWithCoreText(
            text: singleLong,
            font: font,
            width: 110,
            prefixWidth: 0,
            trailingWidth: 40,
            gap: 8
        )
        XCTAssertEqual(resSingle.metaPlacement, .inlineLine2)
        XCTAssertTrue(resSingle.truncated)
        XCTAssertLessThanOrEqual(
            CliSessionOverview.measureCoreTextWidth(resSingle.line1, font: font, safetyMargin: 0),
            110
        )
        XCTAssertLessThanOrEqual(
            CliSessionOverview.measureCoreTextWidth(resSingle.renderedLine2 ?? "", font: font, safetyMargin: 0),
            110 - 40 - 8
        )

        // Multi-scalar emoji (ZWJ family, regional flag, skin tone) never splits grapheme clusters.
        let emojiText = "状态👨‍👩‍👧‍👦更新🇨🇳完成👍🏽继续👨‍👩‍👧‍👦推进审查验证"
        for width in stride(from: 68.0, through: 180.0, by: 7.0) {
            let res = CliSessionOverview.layoutTwoLinesWithCoreText(
                text: emojiText,
                font: font,
                width: width,
                prefixWidth: 12,
                trailingWidth: 44,
                gap: 8
            )
            let chars = Array(emojiText)
            XCTAssertEqual(Array(res.line1), Array(chars[0..<res.line1EndOffset]))
            if let line2 = res.line2 {
                XCTAssertEqual(Array(line2), Array(chars[res.line2StartOffset..<res.line2EndOffset]))
            }
        }

        // Ultra-narrow widths never crash, always make forward progress on line 1, and never double-ellipsis.
        for narrowWidth in [6.0, 12.0, 24.0, 36.0] {
            let res = CliSessionOverview.layoutTwoLinesWithCoreText(
                text: "这是一段较长的概览文字，用来验证极窄宽度下的安全性",
                font: font,
                width: narrowWidth,
                prefixWidth: 10,
                trailingWidth: 48,
                gap: 8
            )
            XCTAssertFalse(res.line1.isEmpty)
            XCTAssertFalse((res.renderedLine2 ?? "").hasSuffix("……"))
        }
    }

    func testCoreTextMeasuredWidthsNeverExceedBudgetAcrossFontSizes() {
        let fontSizes: [CGFloat] = [12, 12.5, 13, 14, 15, 16, 18, 20, 24]
        let widths: [Double] = [120, 160, 200, 240, 280, 340]
        let trailingWidth = 56.0
        let gap = 8.0
        let samples = [
            "还差：主端执行或改为禁用内置工具换替代方案未定，需要继续跟进",
            "甲乙丙（说明文字很长用来触发右括号贴边）结束，继续验证",
            "fix LayoutD sidebar truncation with supercalifragilisticexpialidocious token, verify",
            "同步状态👨‍👩‍👧‍👦完成🇨🇳，等待审查：确认无双省略号和丢字",
            "简短概览",
            "刚好接近一行宽度的一段中文文案测试",
        ]

        for size in fontSizes {
            let font = coreTextFont(size)
            let prefixWidth = ceil(Double(size) * 0.9)
            let ellipsisWidth = CliSessionOverview.measureCoreTextWidth("…", font: font, safetyMargin: 0)
            for width in widths {
                for prefix in [0.0, prefixWidth] {
                    let line1Budget = width - prefix
                    let line2Budget = width - trailingWidth - gap
                    for text in samples {
                        let res = CliSessionOverview.layoutTwoLinesWithCoreText(
                            text: text,
                            font: font,
                            width: width,
                            prefixWidth: prefix,
                            trailingWidth: trailingWidth,
                            gap: gap
                        )
                        // Raw CoreText typographic width (zero extra margin) must strictly fit inside budget
                        // with safety margin to spare so SwiftUI single-line Text never re-truncates or drops glyphs.
                        let rawLine1Width = CliSessionOverview.measureCoreTextWidth(res.line1, font: font, safetyMargin: 0)
                        if res.metaPlacement == .inlineLine1 {
                            XCTAssertLessThanOrEqual(
                                rawLine1Width + trailingWidth + gap,
                                line1Budget,
                                "inlineLine1 overflow at size=\(size) width=\(width) prefix=\(prefix) text=\(text)"
                            )
                        } else if res.line1.count > 1 {
                            XCTAssertLessThanOrEqual(
                                rawLine1Width,
                                line1Budget,
                                "line1 overflow at size=\(size) width=\(width) prefix=\(prefix) text=\(text) l1=[\(res.line1)]"
                            )
                        }
                        if let rendered2 = res.renderedLine2, !rendered2.isEmpty {
                            XCTAssertFalse(rendered2.hasSuffix("……"), "double ellipsis at size=\(size) width=\(width) text=\(text)")
                            if line2Budget >= ellipsisWidth {
                                let rawLine2Width = CliSessionOverview.measureCoreTextWidth(rendered2, font: font, safetyMargin: 0)
                                XCTAssertLessThanOrEqual(
                                    rawLine2Width,
                                    line2Budget,
                                    "line2 overflow at size=\(size) width=\(width) text=\(text) l2=[\(rendered2)]"
                                )
                            }
                            if res.truncated, let beforeEllipsis = res.line2?.last {
                                XCTAssertFalse(
                                    ",，、:：…".contains(beforeEllipsis) || beforeEllipsis.isWhitespace,
                                    "trailing punctuation '\(beforeEllipsis)' before ellipsis at size=\(size) width=\(width) l2=[\(rendered2)]"
                                )
                            }
                        }
                    }
                }
            }
        }
    }
    #endif

    // MARK: - Shared Waiting Line (Mac / iPad / iPhone / Web Parity)

    func testPendingWaitingLineUsesWaitingItemAndSanitizesSensitiveContent() throws {
        var store = CliRequestStore()
        let now = 2_000_000
        let req1 = CliRequest(
            id: "req-bash",
            key: "dev1:claude:s1",
            kind: .permission,
            tool: "Bash",
            summary: "运行部署命令",
            detail: #"{"command":"git status --short"}"#,
            createdAt: now - 5_000,
            expiresAt: now + 60_000
        )
        let req2 = CliRequest(
            id: "req-newer",
            key: "dev1:claude:s1",
            kind: .permission,
            tool: "Edit",
            summary: "修改文件",
            detail: #"{"file_path":"/workspace/src/app.ts"}"#,
            createdAt: now - 1_000,
            expiresAt: now + 60_000
        )
        store.mergePending([req2, req1])

        // Oldest pending request wins, matching web CliAgentsWorkspace waitingLines and PhoneWaitingInbox.
        let line = CliSessionOverview.pendingWaitingLine(for: "dev1:claude:s1", in: store, now: now)
        XCTAssertEqual(line, "要运行 git status --short")

        let formatted = try XCTUnwrap(CliSessionOverview.formatWaitingProgressLine(try XCTUnwrap(line), asked: 2))
        XCTAssertEqual(formatted.label, "等你批准 2")
        XCTAssertEqual(formatted.separator, .colon)
        XCTAssertEqual(formatted.text, "git status --short")

        // Sensitive request payloads are redacted by safeSidebarSummary (same rule as web).
        var secretStore = CliRequestStore()
        let secretReq = CliRequest(
            id: "req-secret",
            key: "dev1:claude:s2",
            kind: .permission,
            tool: "Bash",
            summary: "导出环境变量",
            detail: #"{"command":"export API_KEY=sk-proj-1234567890abcdefghij"}"#,
            createdAt: now - 2_000,
            expiresAt: now + 60_000
        )
        secretStore.mergePending([secretReq])
        XCTAssertNil(CliSessionOverview.pendingWaitingLine(for: "dev1:claude:s2", in: secretStore, now: now))

        // Question request formats as "问你：..."
        var qStore = CliRequestStore()
        let qReq = CliRequest(
            id: "req-q",
            key: "dev1:claude:s3",
            kind: .question,
            tool: "AskUserQuestion",
            summary: "选择发布方式",
            questions: [CliQuestion(question: "是否立即发布？", header: "发布", options: [], multiSelect: false)],
            createdAt: now - 1_000,
            expiresAt: now + 60_000
        )
        qStore.mergePending([qReq])
        let qLine = try XCTUnwrap(CliSessionOverview.pendingWaitingLine(for: "dev1:claude:s3", in: qStore, now: now))
        XCTAssertEqual(qLine, "是否立即发布？")
        let qFormatted = try XCTUnwrap(CliSessionOverview.formatWaitingProgressLine(qLine, asked: 1))
        XCTAssertEqual(qFormatted.label, "问你")
        XCTAssertEqual(qFormatted.separator, .colon)
        XCTAssertEqual(qFormatted.text, "是否立即发布？")
    }

    @MainActor
    func testCliAgentsModelExposesWaitingLineForMacAndIPadFromRequests() {
        let model = CliAgentsModel(client: { fatalError("unexpected request") })
        let lead = CliSession(key: "dev1:claude:lead", deviceId: "dev1", nativeId: "lead", cwd: "/work/repo", title: "主任务", state: .idle, lastActivityAt: 1000)
        let worker = CliSession(key: "dev1:codex:w1", deviceId: "dev1", nativeId: "w1", cwd: "/work/repo", title: "子任务", state: .waiting, lastActivityAt: 2000)
        model.handle(.message(.list(devices: [CliDevice(id: "dev1", name: "Mac", online: true)], sessions: [lead, worker])))
        let future = Int(Date().timeIntervalSince1970 * 1000) + 120_000
        let req = CliRequest(
            id: "r1",
            key: worker.key,
            kind: .permission,
            tool: "Edit",
            summary: "编辑配置",
            detail: #"{"file_path":"/work/repo/config.json"}"#,
            createdAt: future - 10_000,
            expiresAt: future
        )
        model.handle(.message(.requests(key: worker.key, requests: [req])))

        XCTAssertEqual(model.waitingLine(for: worker.key), "要修改 config.json")
        XCTAssertNil(model.waitingLine(for: lead.key))
        // Parent resolves child waiting line across the branch.
        let branchLine = model.resolvedWaitingLine(
            for: lead.key,
            sessionsByKey: [lead.key: lead, worker.key: worker],
            parentByKey: [worker.key: lead.key]
        )
        XCTAssertEqual(branchLine, "要修改 config.json")

        // Precomputed directory branch waiting lines update when request copy changes even with same pending count (1).
        XCTAssertEqual(model.publishedWaitingSummaries[worker.key]?.line, "要修改 config.json")
        let branchMap1 = CliSessionOverview.resolveBranchWaitingLines(
            sessions: [lead, worker],
            parentByKey: [worker.key: lead.key],
            directWaitingSummaries: model.publishedWaitingSummaries
        )
        XCTAssertEqual(branchMap1[lead.key], "要修改 config.json")

        let req2 = CliRequest(
            id: "r2",
            key: worker.key,
            kind: .permission,
            tool: "Bash",
            summary: "执行测试",
            detail: #"{"command":"swift test"}"#,
            createdAt: future - 5_000,
            expiresAt: future
        )
        model.handle(.message(.requests(key: worker.key, requests: [req2])))
        XCTAssertEqual(model.publishedPendingCounts[worker.key], 1)
        XCTAssertEqual(model.publishedWaitingSummaries[worker.key]?.line, "要运行 swift test")
        let branchMap2 = CliSessionOverview.resolveBranchWaitingLines(
            sessions: [lead, worker],
            parentByKey: [worker.key: lead.key],
            directWaitingSummaries: model.publishedWaitingSummaries
        )
        XCTAssertEqual(branchMap2[lead.key], "要运行 swift test")

        // Clearing requests clears publishedWaitingSummaries and branch waiting lines.
        model.handle(.message(.requests(key: worker.key, requests: [])))
        XCTAssertNil(model.publishedWaitingSummaries[worker.key])
        let branchMap3 = CliSessionOverview.resolveBranchWaitingLines(
            sessions: [lead, worker],
            parentByKey: [worker.key: lead.key],
            directWaitingSummaries: model.publishedWaitingSummaries
        )
        XCTAssertNil(branchMap3[lead.key])
    }

    func testResolveBranchWaitingLinesPriorityNestingAndCycleSafety() {
        let root = CliSession(key: "d1:claude:root", deviceId: "d1", nativeId: "root", cwd: "/w", title: "主会话", state: .idle, lastActivityAt: 1000)
        let childA = CliSession(key: "d1:codex:a", deviceId: "d1", nativeId: "a", cwd: "/w", title: "子A", state: .waiting, waitingFor: "等待审批A", lastActivityAt: 2000)
        let childB = CliSession(key: "d1:codex:b", deviceId: "d1", nativeId: "b", cwd: "/w", title: "子B", state: .idle, lastActivityAt: 3000)
        let grandChild = CliSession(key: "d1:codex:gc", deviceId: "d1", nativeId: "gc", cwd: "/w", title: "孙", state: .waiting, lastActivityAt: 4000)
        let parents: [CliSessionKey: CliSessionKey] = [
            childA.key: root.key,
            childB.key: root.key,
            grandChild.key: childB.key,
        ]

        // Fallback to child waitingFor when no live pending request exists.
        let fallbackOnly = CliSessionOverview.resolveBranchWaitingLines(
            sessions: [root, childA, childB, grandChild],
            parentByKey: parents,
            directWaitingSummaries: [:]
        )
        XCTAssertEqual(fallbackOnly[root.key], "等待审批A")
        XCTAssertNil(fallbackOnly[childB.key])

        // Live pending request on grandchild beats waitingFor fallback on direct child and propagates to both ancestors.
        let withGrandchildReq = CliSessionOverview.resolveBranchWaitingLines(
            sessions: [root, childA, childB, grandChild],
            parentByKey: parents,
            directWaitingSummaries: [
                grandChild.key: CliSessionWaitingSummary(line: "要运行 git diff", createdAt: 500, requestId: "req-gc"),
            ]
        )
        XCTAssertEqual(withGrandchildReq[childB.key], "要运行 git diff")
        XCTAssertEqual(withGrandchildReq[root.key], "要运行 git diff")

        // Among multiple live pending requests, the oldest (createdAt asc, requestId asc) wins.
        let multiReq = CliSessionOverview.resolveBranchWaitingLines(
            sessions: [root, childA, childB, grandChild],
            parentByKey: parents,
            directWaitingSummaries: [
                grandChild.key: CliSessionWaitingSummary(line: "较新的请求", createdAt: 900, requestId: "req-new"),
                childA.key: CliSessionWaitingSummary(line: "更早的请求", createdAt: 400, requestId: "req-old"),
            ]
        )
        XCTAssertEqual(multiReq[root.key], "更早的请求")
        XCTAssertEqual(multiReq[childB.key], "较新的请求")

        // Malformed parent cycle never loops infinitely.
        let cyclic = CliSessionOverview.resolveBranchWaitingLines(
            sessions: [childA, childB],
            parentByKey: [childA.key: childB.key, childB.key: childA.key],
            directWaitingSummaries: [
                childA.key: CliSessionWaitingSummary(line: "循环保护测试", createdAt: 100, requestId: "req-cyc"),
            ]
        )
        XCTAssertEqual(cyclic[childB.key], "循环保护测试")
        XCTAssertNil(cyclic[childA.key])
    }
}
