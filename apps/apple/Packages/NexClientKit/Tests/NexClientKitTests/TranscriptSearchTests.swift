import XCTest
@testable import NexClientKit

final class TranscriptSearchTests: XCTestCase {
    func testSplitTermsDeduplicatesAndLowercases() {
        XCTAssertEqual(TranscriptSearch.splitTerms("  Quota   Cache quota  "), ["quota", "cache"])
        XCTAssertEqual(TranscriptSearch.splitTerms("   "), [])
    }

    func testFuzzyMatchingTiers() {
        XCTAssertEqual(TranscriptSearch.matchTerm("Hello Quota Cache", "quota"), TranscriptTermHit(start: 6, end: 11, tier: 0))
        XCTAssertEqual(TranscriptSearch.matchTerm("Claude Code session", "claudecode"), TranscriptTermHit(start: 0, end: 11, tier: 1))
        XCTAssertEqual(TranscriptSearch.matchTerm("Read quota_cache.json", "quotacache"), TranscriptTermHit(start: 5, end: 16, tier: 1))
        XCTAssertEqual(TranscriptSearch.matchTerm("配额数据手动刷新完成", "配额刷新"), TranscriptTermHit(start: 0, end: 8, tier: 2))
        XCTAssertEqual(TranscriptSearch.matchTerm("StreamObserver proxy", "strob"), TranscriptTermHit(start: 0, end: 8, tier: 2))
    }

    func testRejectsScatteredCrossParagraphMatches() {
        let distant = "alpha " + String(repeating: "x", count: 40) + " beta " + String(repeating: "y", count: 40) + " gamma"
        XCTAssertNil(TranscriptSearch.matchTerm(distant, "abg"))
        XCTAssertNil(TranscriptSearch.matchTerm("配额\n\n刷新", "配额刷新"))
        XCTAssertEqual(TranscriptSearch.matchTerm("配额\n \n刷新。配额_刷新", "配额刷新"), TranscriptTermHit(start: 8, end: 13, tier: 1))
    }

    func testSearchEntriesChronologicallyAcrossRawAndTranslatedText() {
        let entries = [
            TranscriptSearchEntry(id: "m1", text: "First message about Claude Code"),
            TranscriptSearchEntry(id: "m2", text: "Fixed StreamObserver proxy", altText: "修复了流式代理与配额缓存"),
            TranscriptSearchEntry(id: "m3", text: "unrelated message"),
            TranscriptSearchEntry(id: "m4", progressID: "p1", activityID: "a1", text: "read_file quota_cache.json"),
        ]
        XCTAssertEqual(TranscriptSearch.search(entries, query: "claudecode").map(\.id), ["m1"])
        let alt = TranscriptSearch.search(entries, query: "配额缓存")
        XCTAssertEqual(alt.map(\.id), ["m2"])
        XCTAssertEqual(alt.first?.fromAlt, true)
        XCTAssertEqual(TranscriptSearch.search(entries, query: "strob 配额").map(\.id), ["m2"])
        let tool = TranscriptSearch.search(entries, query: "quotacache")
        XCTAssertEqual(tool.first?.id, "m4")
        XCTAssertEqual(tool.first?.progressID, "p1")
        XCTAssertEqual(tool.first?.activityID, "a1")
    }

    func testSnippetAndCounterFormatting() {
        let long = String(repeating: "前文", count: 30) + "关键配额快照" + String(repeating: "后文", count: 30)
        let snippet = TranscriptSearch.buildSnippet(long, start: 60, end: 66, maxLength: 40)
        XCTAssertTrue(snippet.text.contains("关键配额快照"))
        XCTAssertTrue(snippet.text.hasPrefix("…"))
        XCTAssertTrue(snippet.text.hasSuffix("…"))
        XCTAssertLessThanOrEqual(snippet.text.count, 40)
        XCTAssertLessThan(snippet.highlightStart, snippet.highlightEnd)

        XCTAssertEqual(TranscriptSearch.formatCount(query: "", index: 0, total: 0), "")
        XCTAssertEqual(TranscriptSearch.formatCount(query: "abc", index: 0, total: 0), "无结果")
        XCTAssertEqual(TranscriptSearch.formatCount(query: "abc", index: 2, total: 5), "3/5")
    }
}
