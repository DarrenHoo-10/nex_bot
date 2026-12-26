import XCTest
import SwiftUI
import NexMarkdown
import NexClientKit
@testable import NexRenderFixture
#if os(iOS)
import UIKit
#else
import AppKit
#endif

final class MarkdownTableLayoutTests: XCTestCase {
    private static let narrowMixedTableMarkdown = """
    | 章节 | 核心内容 | 对应图表 |
    | --- | --- | --- |
    | 3 NER与规则协同机制 | 双路识别、业务校验、位置仲裁、编码后处理 | 表1、图3 |
    | 4 实验与分析 | 六组实验及应用价值验证 | 表2~4、图4 |
    | 5 结束语 | 主要结论、适用范围与后续工作 | — |
    """

    private static let wideScrollableTableMarkdown = """
    | 章节编号与名称 | 核心机制与业务校验详情说明 | 对应图表与实验组 | 适用范围与后续工作 |
    | --- | --- | --- | --- |
    | 3 NER与规则协同机制 | 双路识别、业务校验、位置仲裁、编码后处理与冲突消解 | 表1、图3（主流程） | 全量站线命名场景 |
    | 4 实验与分析 | 六组对照实验及生产环境应用价值与鲁棒性验证 | 表2~4、图4（对比分析） | 多线路跨区域评估 |
    | 5 结束语 | 主要结论、边界条件、适用范围与下一阶段优化方向 | — | 长期迭代与维护 |
    """

    private static let secondTableMarkdown = """
    | 候选关系 | 判定依据 | 处置 |
    | --- | --- | --- |
    | 无冲突 | 名称或位置证据成立 | 补入 |
    | 无冲突 | 缺乏有效依据 | 舍弃 |
    | 有冲突 | 模型截断完整编号场名 | 保留规则 |
    | 有冲突 | 仅规则候选查表命中 | 保留规则 |
    | 有冲突 | 满足替换条件 | 替换 |
    """

    @MainActor func testTableHeightMeasurementTracksWrappingRowsAndContentHash() throws {
        let wideDoc = ChatDocument(Self.wideScrollableTableMarkdown)
        guard case .table(let wideTable) = try XCTUnwrap(wideDoc.blocks.first) else {
            return XCTFail("Expected wide table block")
        }

        let phoneColumnWidth: CGFloat = 353
        let fontSize: CGFloat = 14
        let widths = ChatTableLayout.columnWidths(
            table: wideTable,
            fontSize: fontSize,
            availableWidth: phoneColumnWidth,
            maxMeasureRows: wideTable.rows.count,
            cacheable: false
        )
        let totalWidth = widths.reduce(0, +)
        XCTAssertEqual(widths.count, 4)
        XCTAssertTrue(
            ChatTableLayout.needsHorizontalScroll(totalWidth: totalWidth, availableWidth: phoneColumnWidth),
            "4-column prose table should scroll horizontally on iPhone width"
        )

        var previousLiveHeight: CGFloat = 0
        var previousSettledHeight: CGFloat = 0
        for count in 0...wideTable.rows.count {
            let liveH = ChatTableLayout.measureCardHeight(
                table: wideTable,
                columnWidths: widths,
                fontSize: fontSize,
                shownRows: count,
                usesSelectableText: false
            )
            let settledH = ChatTableLayout.measureCardHeight(
                table: wideTable,
                columnWidths: widths,
                fontSize: fontSize,
                shownRows: count,
                usesSelectableText: true
            )
            XCTAssertGreaterThan(liveH, previousLiveHeight, "Live height must grow monotonically at row count \(count)")
            XCTAssertGreaterThan(settledH, previousSettledHeight, "Settled height must grow monotonically at row count \(count)")
            previousLiveHeight = liveH
            previousSettledHeight = settledH
        }

        let narrowerWidths = widths.map { max(72, floor($0 * 0.55)) }
        let normalHeight = ChatTableLayout.measureCardHeight(
            table: wideTable,
            columnWidths: widths,
            fontSize: fontSize,
            shownRows: wideTable.rows.count,
            usesSelectableText: true
        )
        let wrappedHeight = ChatTableLayout.measureCardHeight(
            table: wideTable,
            columnWidths: narrowerWidths,
            fontSize: fontSize,
            shownRows: wideTable.rows.count,
            usesSelectableText: true
        )
        XCTAssertGreaterThan(wrappedHeight, normalHeight, "Narrower columns must increase measured height via real text wrapping")

        let hash2 = ChatTableLayout.contentHash(table: wideTable, shownRows: 2)
        let hash3 = ChatTableLayout.contentHash(table: wideTable, shownRows: 3)
        XCTAssertNotEqual(hash2, hash3)
    }

    @MainActor func testBlockSpacingMatchesBetweenLiveAndSettledProseRuns() throws {
        let fontSize: CGFloat = 15
        XCTAssertEqual(
            ChatMarkdownLayout.proseRunLeadingTopPadding(
                firstBlock: .heading(level: 1, content: [.text("一、总览")]),
                startsAfterBlock: true,
                fontSize: fontSize,
                listDepth: 0
            ),
            ChatMarkdownLayout.headingTopPadding(level: 1, fontSize: fontSize)
        )
        XCTAssertEqual(
            ChatMarkdownLayout.proseRunLeadingTopPadding(
                firstBlock: .heading(level: 2, content: [.text("二、四张表怎么设计")]),
                startsAfterBlock: true,
                fontSize: fontSize,
                listDepth: 0
            ),
            ChatMarkdownLayout.headingTopPadding(level: 2, fontSize: fontSize)
        )
        XCTAssertEqual(
            ChatMarkdownLayout.proseRunLeadingTopPadding(
                firstBlock: .heading(level: 3, content: [.text("表1 站线候选仲裁规则")]),
                startsAfterBlock: true,
                fontSize: fontSize,
                listDepth: 0
            ),
            ChatMarkdownLayout.headingTopPadding(level: 3, fontSize: fontSize)
        )
        XCTAssertEqual(
            ChatMarkdownLayout.proseRunLeadingTopPadding(
                firstBlock: .heading(level: 2, content: [.text("首行标题")]),
                startsAfterBlock: false,
                fontSize: fontSize,
                listDepth: 0
            ),
            0
        )
        XCTAssertEqual(
            ChatMarkdownLayout.proseRunLeadingTopPadding(
                firstBlock: .paragraph([.text("三列，单栏。")]),
                startsAfterBlock: true,
                fontSize: fontSize,
                listDepth: 0
            ),
            0
        )
        XCTAssertEqual(
            ChatMarkdownLayout.proseRunLeadingTopPadding(
                firstBlock: .list(start: nil, items: []),
                startsAfterBlock: true,
                fontSize: fontSize,
                listDepth: 1
            ),
            2
        )

        // Paragraph separator newlines in merged prose runs should keep font/paragraphStyle
        // without leaking inline code background color or links onto the line break.
        let runBlocks: [ChatBlock] = [
            .paragraph([.text("说明 "), .code("inline_code")]),
            .heading(level: 2, content: [.text("二、四张表怎么设计")]),
            .paragraph([.strong([.text("目的：让读者理解协同机制。")])]),
        ]
        let attributed = AgentAttributedBuilder.proseRunAttributed(
            runBlocks,
            fontSize: fontSize,
            ink: Theme.nexAgentInk,
            onAccent: false,
            linkFiles: false
        )
        let ns = attributed.string as NSString
        var searchLocation = 0
        var newlineCount = 0
        while searchLocation < ns.length {
            let found = ns.range(of: "\n", options: .literal, range: NSRange(location: searchLocation, length: ns.length - searchLocation))
            guard found.location != NSNotFound else { break }
            newlineCount += 1
            let attrs = attributed.attributes(at: found.location, effectiveRange: nil)
            XCTAssertNotNil(attrs[.font])
            XCTAssertNotNil(attrs[.paragraphStyle])
            XCTAssertNil(attrs[.backgroundColor])
            XCTAssertNil(attrs[.link])
            searchLocation = found.location + 1
        }
        XCTAssertEqual(newlineCount, 2)

        let singleLine = AgentAttributedBuilder.literalAttributed("结尾行", fontSize: fontSize, ink: Theme.nexAgentInk)
        let withTrailingNewline = AgentAttributedBuilder.literalAttributed("结尾行\n", fontSize: fontSize, ink: Theme.nexAgentInk)
        let singleSize = AgentTextMeasurer.measure(singleLine, proposedWidth: 320, hug: false)
        let trailingSize = AgentTextMeasurer.measure(withTrailingNewline, proposedWidth: 320, hug: false)
        XCTAssertGreaterThanOrEqual(trailingSize.height, singleSize.height)
    }

    #if os(iOS)
    @Observable
    @MainActor private final class StreamingTableHarnessState {
        var source: String
        var streaming: Bool

        init(source: String, streaming: Bool) {
            self.source = source
            self.streaming = streaming
        }
    }

    private struct StreamingTableHarnessView: View {
        let state: StreamingTableHarnessState
        let coordinator: AgentSelectionCoordinator
        let messageID: String
        let columnWidth: CGFloat

        var body: some View {
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 24) {
                    MarkdownText(source: state.source, fontSize: 15, streaming: state.streaming)
                        .environment(\.agentSelectionCoordinator, coordinator)
                        .environment(\.agentAnnotationMessageID, messageID)
                        .environment(\.markdownContainerWidth, columnWidth)
                }
                .padding(EdgeInsets(top: 18, leading: 16, bottom: 18, trailing: 24))
            }
            .background(Theme.nexAgentCanvas)
        }
    }

    @MainActor private func collectTextViews(in root: UIView) -> [UITextView] {
        var result: [UITextView] = []
        if let tv = root as? UITextView {
            result.append(tv)
        }
        for subview in root.subviews {
            result.append(contentsOf: collectTextViews(in: subview))
        }
        return result
    }

    @MainActor private func collectScrollViews(in root: UIView) -> [UIScrollView] {
        var result: [UIScrollView] = []
        if let sv = root as? UIScrollView, !(sv is UITextView) {
            result.append(sv)
        }
        for subview in root.subviews {
            result.append(contentsOf: collectScrollViews(in: subview))
        }
        return result
    }

    @MainActor private func mountPhoneWindow<V: View>(_ view: V) async throws -> (window: UIWindow, host: UIHostingController<V>) {
        let host = UIHostingController(rootView: view)
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 393, height: 852))
        window.rootViewController = host
        window.makeKeyAndVisible()
        try await settleLayout(window: window, host: host)
        return (window, host)
    }

    @MainActor private func settleLayout<V: View>(window: UIWindow, host: UIHostingController<V>, milliseconds: Int = 250) async throws {
        try await Task.sleep(for: .milliseconds(milliseconds))
        host.view.setNeedsLayout()
        host.view.layoutIfNeeded()
        window.layoutIfNeeded()
        try await Task.sleep(for: .milliseconds(100))
        host.view.layoutIfNeeded()
        window.layoutIfNeeded()
    }

    @MainActor private func attachSnapshot(of view: UIView, name: String) {
        let image = UIGraphicsImageRenderer(bounds: view.bounds).image { _ in
            view.drawHierarchy(in: view.bounds, afterScreenUpdates: true)
        }
        let attachment = XCTAttachment(image: image)
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
    }

    @MainActor private func assertNoVerticalClipping(in window: UIWindow, context: String) {
        let textViews = collectTextViews(in: window)
        XCTAssertFalse(textViews.isEmpty, "Expected rendered UITextViews (\(context))")
        for tv in textViews where tv.bounds.width > 1 && !(tv.text ?? "").isEmpty {
            let contentH = ceil(tv.contentSize.height)
            XCTAssertGreaterThanOrEqual(
                tv.bounds.height + 1.5,
                contentH,
                "UITextView clipped text '\((tv.text ?? "").prefix(24))' (\(context)): bounds=\(tv.bounds.height), content=\(contentH)"
            )
        }
        let horizontalScrolls = collectScrollViews(in: window).filter { $0.contentSize.width > $0.bounds.width + 1 }
        for sv in horizontalScrolls where sv.bounds.width > 1 {
            XCTAssertGreaterThanOrEqual(
                sv.bounds.height + 1.5,
                sv.contentSize.height,
                "Horizontal table ScrollView clipped vertically (\(context)): bounds=\(sv.bounds.height), content=\(sv.contentSize.height)"
            )
        }
    }

    @MainActor func testIOSTableFollowedByHeadingDoesNotOverlapOrClip() async throws {
        let source = """
        \(Self.wideScrollableTableMarkdown)

        ## 二、四张表怎么设计

        ### 表1 站线候选仲裁规则

        **目的：让读者理解协同机制。**
        """
        let coordinator = AgentSelectionCoordinator()
        let state = StreamingTableHarnessState(source: source, streaming: false)
        let (window, host) = try await mountPhoneWindow(
            StreamingTableHarnessView(state: state, coordinator: coordinator, messageID: "msg-table-heading", columnWidth: 353)
        )
        defer { window.isHidden = true }

        assertNoVerticalClipping(in: window, context: "table-followed-by-heading")

        let textViews = collectTextViews(in: window)
        let lastRowCell = try XCTUnwrap(textViews.first { ($0.text ?? "").contains("5 结束语") })
        let lastRowWrappedCell = try XCTUnwrap(textViews.first { ($0.text ?? "").contains("主要结论、边界条件") })
        let headingRun = try XCTUnwrap(textViews.first { ($0.text ?? "").contains("二、四张表怎么设计") })

        let cellRect = lastRowCell.convert(lastRowCell.bounds, to: window)
        let wrappedRect = lastRowWrappedCell.convert(lastRowWrappedCell.bounds, to: window)
        let tableTextBottom = max(cellRect.maxY, wrappedRect.maxY)
        let headingRect = headingRun.convert(headingRun.bounds, to: window)

        XCTAssertFalse(cellRect.intersects(headingRect), "Table last row must not intersect following heading")
        XCTAssertFalse(wrappedRect.intersects(headingRect), "Wrapped table cell must not intersect following heading")
        let minimumExpectedGap = ChatTableLayout.bodyCellPaddingV
            + ChatMarkdownLayout.tableVerticalPadding
            + ChatMarkdownLayout.blockSpacing(fontSize: 15, inList: false)
            + ChatMarkdownLayout.headingTopPadding(level: 2, fontSize: 15)
            - 2
        XCTAssertGreaterThanOrEqual(
            headingRect.minY - tableTextBottom,
            minimumExpectedGap,
            "Heading after table should keep full vertical clearance (actual=\(headingRect.minY - tableTextBottom), min=\(minimumExpectedGap))"
        )

        let horizontalScrolls = collectScrollViews(in: window).filter { $0.contentSize.width > $0.bounds.width + 1 }
        let tableScroll = try XCTUnwrap(horizontalScrolls.first, "Wide 4-column table should render inside horizontal ScrollView")
        let scrollRect = tableScroll.convert(tableScroll.bounds, to: window)
        XCTAssertFalse(scrollRect.intersects(headingRect), "Horizontal ScrollView frame must not overlap following heading")
        XCTAssertGreaterThanOrEqual(headingRect.minY, scrollRect.maxY + 12)

        attachSnapshot(of: host.view, name: "ios-table-followed-by-heading")
    }

    @MainActor func testIOSTableFollowedByBodyParagraphDoesNotOverlapOrClip() async throws {
        let source = """
        \(Self.wideScrollableTableMarkdown)

        三列，单栏。这是一个紧跟在宽表格后面的普通正文段落，用于验证多行中文混排时底部不会被遮挡或裁切。
        """
        let coordinator = AgentSelectionCoordinator()
        let state = StreamingTableHarnessState(source: source, streaming: false)
        let (window, host) = try await mountPhoneWindow(
            StreamingTableHarnessView(state: state, coordinator: coordinator, messageID: "msg-table-body", columnWidth: 353)
        )
        defer { window.isHidden = true }

        assertNoVerticalClipping(in: window, context: "table-followed-by-body")

        let textViews = collectTextViews(in: window)
        let lastRowWrappedCell = try XCTUnwrap(textViews.first { ($0.text ?? "").contains("主要结论、边界条件") })
        let bodyParagraph = try XCTUnwrap(textViews.first { ($0.text ?? "").contains("三列，单栏。") })

        let cellRect = lastRowWrappedCell.convert(lastRowWrappedCell.bounds, to: window)
        let bodyRect = bodyParagraph.convert(bodyParagraph.bounds, to: window)
        XCTAssertFalse(cellRect.intersects(bodyRect), "Table last row must not intersect following body text")
        XCTAssertGreaterThanOrEqual(
            bodyRect.minY - cellRect.maxY,
            ChatTableLayout.bodyCellPaddingV + ChatMarkdownLayout.tableVerticalPadding + ChatMarkdownLayout.blockSpacing(fontSize: 15, inList: false) - 2
        )

        let horizontalScrolls = collectScrollViews(in: window).filter { $0.contentSize.width > $0.bounds.width + 1 }
        let tableScroll = try XCTUnwrap(horizontalScrolls.first)
        let scrollRect = tableScroll.convert(tableScroll.bounds, to: window)
        XCTAssertFalse(scrollRect.intersects(bodyRect))
        XCTAssertGreaterThanOrEqual(bodyRect.minY, scrollRect.maxY + 10)

        attachSnapshot(of: host.view, name: "ios-table-followed-by-body")
    }

    @MainActor func testIOSConsecutiveTablesDoNotOverlapOrClip() async throws {
        let source = """
        \(Self.wideScrollableTableMarkdown)

        \(Self.secondTableMarkdown)
        """
        let coordinator = AgentSelectionCoordinator()
        let state = StreamingTableHarnessState(source: source, streaming: false)
        let (window, host) = try await mountPhoneWindow(
            StreamingTableHarnessView(state: state, coordinator: coordinator, messageID: "msg-consecutive-tables", columnWidth: 353)
        )
        defer { window.isHidden = true }

        assertNoVerticalClipping(in: window, context: "consecutive-tables")

        let textViews = collectTextViews(in: window)
        let table1Bottom = try XCTUnwrap(textViews.first { ($0.text ?? "").contains("主要结论、边界条件") })
        let table2Header = try XCTUnwrap(textViews.first { ($0.text ?? "").contains("候选关系") })

        let firstRect = table1Bottom.convert(table1Bottom.bounds, to: window)
        let secondRect = table2Header.convert(table2Header.bounds, to: window)
        XCTAssertFalse(firstRect.intersects(secondRect), "Consecutive tables must not overlap")
        let minGap = ChatTableLayout.bodyCellPaddingV
            + ChatTableLayout.headerCellPaddingV
            + ChatMarkdownLayout.tableVerticalPadding * 2
            + ChatMarkdownLayout.blockSpacing(fontSize: 15, inList: false)
            - 2
        XCTAssertGreaterThanOrEqual(secondRect.minY - firstRect.maxY, minGap)

        let horizontalScrolls = collectScrollViews(in: window).filter { $0.contentSize.width > $0.bounds.width + 1 }
        let table1Scroll = try XCTUnwrap(horizontalScrolls.first)
        let scroll1Rect = table1Scroll.convert(table1Scroll.bounds, to: window)
        XCTAssertFalse(scroll1Rect.intersects(secondRect))
        XCTAssertGreaterThanOrEqual(secondRect.minY, scroll1Rect.maxY + 14)

        attachSnapshot(of: host.view, name: "ios-consecutive-tables")
    }

    @MainActor func testIOSStreamingTableUpdatesCompletionAndScrollStability() async throws {
        let step1 = """
        | 章节编号与名称 | 核心机制与业务校验详情说明 | 对应图表与实验组 | 适用范围与后续工作 |
        | --- | --- | --- | --- |
        | 1 引言 | 铁路站线命名背景与实体边界歧义分析 | 图1 | 问题描述 |
        """
        let step2 = step1 + "\n" + """
        | 2 相关工作 | 预训练语言模型、序列标注与领域词典融合方法 | 图2 | 对比基线 |
        | 3 NER与规则协同机制 | 双路识别、业务校验、位置仲裁、编码后处理与冲突消解 | 表1、图3（主流程） | 全量站线命名场景 |
        | 4 实验与分析 | 六组对照实验及生产环境应用价值与鲁棒性验证 | 表2~4、图4（对比分析） | 多线路跨区域评估 |
        | 5 结束语 | 主要结论、边界条件、适用范围与下一阶段优化方向 | — | 长期迭代与维护 |
        """
        let step3 = step2 + "\n\n" + """
        ## 二、四张表怎么设计

        ### 表1 站线候选仲裁规则

        **目的：让读者理解协同机制。**

        \(Self.secondTableMarkdown)

        三列，单栏。

        ### 表2 实验数据集及用途

        \(Self.narrowMixedTableMarkdown)
        """

        let coordinator = AgentSelectionCoordinator()
        let state = StreamingTableHarnessState(source: step1, streaming: true)
        let (window, host) = try await mountPhoneWindow(
            StreamingTableHarnessView(state: state, coordinator: coordinator, messageID: "msg-stream-scroll", columnWidth: 353)
        )
        defer { window.isHidden = true }

        let outerScroll = try XCTUnwrap(
            collectScrollViews(in: window).max(by: { $0.bounds.height < $1.bounds.height }),
            "Expected outer vertical transcript UIScrollView"
        )
        let height1 = outerScroll.contentSize.height

        state.source = step2
        try await settleLayout(window: window, host: host)
        let height2 = outerScroll.contentSize.height
        XCTAssertGreaterThan(height2, height1 + 80, "Streaming additional table rows must grow transcript height")

        for sv in collectScrollViews(in: window) where sv !== outerScroll && sv.contentSize.width > sv.bounds.width + 1 {
            XCTAssertGreaterThanOrEqual(sv.bounds.height + 1.5, sv.contentSize.height, "Streaming horizontal table must not clip vertically")
        }

        state.source = step3
        try await settleLayout(window: window, host: host)
        let height3 = outerScroll.contentSize.height
        XCTAssertGreaterThan(height3, height2 + 200, "Streaming headings and second table must grow transcript height")

        // Scroll partway down as if reading Table 1 -> Heading, then transition streaming -> settled.
        let maxOffsetY = max(0, outerScroll.contentSize.height - outerScroll.bounds.height)
        let targetReadOffsetY = min(120, maxOffsetY)
        outerScroll.setContentOffset(CGPoint(x: 0, y: targetReadOffsetY), animated: false)
        try await settleLayout(window: window, host: host, milliseconds: 150)
        let offsetBeforeSettle = outerScroll.contentOffset.y

        state.streaming = false
        try await settleLayout(window: window, host: host)

        let offsetAfterSettle = outerScroll.contentOffset.y
        XCTAssertLessThanOrEqual(
            abs(offsetAfterSettle - offsetBeforeSettle),
            48,
            "Settling streaming tables should keep reading scroll position stable (before=\(offsetBeforeSettle), after=\(offsetAfterSettle))"
        )

        assertNoVerticalClipping(in: window, context: "streaming-settled")

        let textViews = collectTextViews(in: window)
        let table1End = try XCTUnwrap(textViews.first { ($0.text ?? "").contains("主要结论、边界条件") })
        let heading = try XCTUnwrap(textViews.first { ($0.text ?? "").contains("二、四张表怎么设计") })
        let table2End = try XCTUnwrap(textViews.first { ($0.text ?? "").contains("满足替换条件") })
        let afterTable2 = try XCTUnwrap(textViews.first { ($0.text ?? "").contains("三列，单栏。") })

        let table1EndRect = table1End.convert(table1End.bounds, to: window)
        let headingRect = heading.convert(heading.bounds, to: window)
        let table2EndRect = table2End.convert(table2End.bounds, to: window)
        let afterTable2Rect = afterTable2.convert(afterTable2.bounds, to: window)

        XCTAssertFalse(table1EndRect.intersects(headingRect))
        XCTAssertGreaterThan(headingRect.minY, table1EndRect.maxY + 20)
        XCTAssertFalse(table2EndRect.intersects(afterTable2Rect))
        XCTAssertGreaterThan(afterTable2Rect.minY, table2EndRect.maxY + 14)

        // Scroll to bottom and back to verify LazyVStack remount/re-scroll stays non-overlapping.
        let settledMaxOffsetY = max(0, outerScroll.contentSize.height - outerScroll.bounds.height)
        outerScroll.setContentOffset(CGPoint(x: 0, y: settledMaxOffsetY), animated: false)
        try await settleLayout(window: window, host: host, milliseconds: 150)
        outerScroll.setContentOffset(CGPoint(x: 0, y: targetReadOffsetY), animated: false)
        try await settleLayout(window: window, host: host, milliseconds: 150)

        assertNoVerticalClipping(in: window, context: "streaming-settled-after-scroll")
        attachSnapshot(of: host.view, name: "ios-streaming-table-settled")
    }
    #endif
}
