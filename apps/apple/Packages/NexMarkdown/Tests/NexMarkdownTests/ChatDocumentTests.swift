import XCTest
@testable import NexMarkdown

final class ChatDocumentTests: XCTestCase {
    func testTableAlignmentAndInlineFormatting() throws {
        let document = ChatDocument("""
        | 名称 | 状态 | 数量 |
        | :--- | :---: | ---: |
        | **图片** | ~~旧~~ `新` | 12 |
        """)
        guard case .table(let table) = try XCTUnwrap(document.blocks.first) else { return XCTFail("Expected table") }
        XCTAssertEqual(table.alignments, [.left, .center, .right])
        XCTAssertEqual(table.header, [[.text("名称")], [.text("状态")], [.text("数量")]])
        XCTAssertEqual(table.rows[0][0], [.strong([.text("图片")])])
        XCTAssertEqual(table.rows[0][1], [.strikethrough([.text("旧")]), .text(" "), .code("新")])
    }

    func testEscapedPipesRaggedRowsAndOptionalOuterPipes() throws {
        let document = ChatDocument("名称 | 值\n--- | ---\na\\|b | `x\\|y`\n只有一格\n额外 | 两格 | 忽略")
        guard case .table(let table) = try XCTUnwrap(document.blocks.first) else { return XCTFail("Expected table") }
        XCTAssertEqual(table.rows.count, 3)
        XCTAssertEqual(table.rows[0], [[.text("a|b")], [.code("x|y")]])
        XCTAssertEqual(table.rows[1], [[.text("只有一格")], []])
        XCTAssertEqual(table.rows[2], [[.text("额外")], [.text("两格")]])
    }

    func testTasksKeepStateAndNestedBlocks() throws {
        let document = ChatDocument("- [ ] **待办**\n  - [X] 子项\n- [x] 已完成\n- 普通项目")
        guard case .list(let start, let items) = try XCTUnwrap(document.blocks.first) else { return XCTFail("Expected list") }
        XCTAssertNil(start)
        XCTAssertEqual(items.map(\.checked), [false, true, nil])
        XCTAssertEqual(items[0].blocks.first, .paragraph([.strong([.text("待办")])]))
        guard case .list(_, let nested) = items[0].blocks.last else { return XCTFail("Expected nested list") }
        XCTAssertEqual(nested[0].checked, true)
    }

    func testOrderedTasksAndContinuationParagraphs() throws {
        let document = ChatDocument("3. [ ] 第一步\n\n   补充说明\n\n4. [x] 第二步")
        guard case .list(let start, let items) = try XCTUnwrap(document.blocks.first) else { return XCTFail("Expected ordered list") }
        XCTAssertEqual(start, 3)
        XCTAssertEqual(items.map(\.checked), [false, true])
        XCTAssertEqual(items[0].blocks, [.paragraph([.text("第一步")]), .paragraph([.text("补充说明")])])
    }

    func testTablesAndTasksInsideQuotes() throws {
        let document = ChatDocument("> | A | B |\n> | - | - |\n> | 1 | 2 |\n>\n> - [x] 完成")
        guard case .quote(let blocks) = try XCTUnwrap(document.blocks.first) else { return XCTFail("Expected quote") }
        XCTAssertEqual(blocks.count, 2)
        guard case .table = blocks[0], case .list(_, let items) = blocks[1] else { return XCTFail("Expected nested table/list") }
        XCTAssertEqual(items[0].checked, true, String(describing: items))
    }

    func testCodeDoesNotBecomeTasksOrTables() {
        let text = "| A | B |\n| - | - |\n- [x] literal\n"
        XCTAssertEqual(ChatDocument("~~~text\n" + text + "~~~").blocks, [.code(language: "text", text: text)])
        XCTAssertEqual(ChatDocument("```\n" + text).blocks, [.code(language: nil, text: text)])
    }

    func testQuotedTaskFallbackDoesNotTreatEscapesOrCodeAsCheckboxes() throws {
        let document = ChatDocument("> - \\[x] escaped\n> - `[x]` code\n> - [ ] pending\n> - [X] **done**")
        guard case .quote(let blocks) = try XCTUnwrap(document.blocks.first),
              case .list(_, let items) = blocks.first else { return XCTFail("Expected quoted list") }
        XCTAssertEqual(items.map(\.checked), [nil, nil, false, true])
        XCTAssertEqual(items[2].blocks, [.paragraph([.text("pending")])])
        XCTAssertTrue(items[3].blocks.contains(.paragraph([.text(""), .strong([.text("done")])])))
    }

    func testStreamingSnapshotsAndMalformedTable() {
        let source = "| 名称 | 状态 |\n| --- | --- |\n| **文件** | 完成 |\n\n- [x] 结束"
        for end in source.indices { _ = ChatDocument(String(source[..<end])) }
        let incomplete = ChatDocument("| 名称 | 状态 |\n| --")
        guard case .paragraph = incomplete.blocks.first else { return XCTFail("Incomplete delimiter is text") }
        let invalid = ChatDocument("A | B\n--- | --- | ---\nvalue")
        XCTAssertFalse(invalid.blocks.contains { if case .table = $0 { return true }; return false })
    }

    func testStreamMatchesEveryPrefixOfOpenContainersAndAmbiguousLines() {
        let samples = [
            "序言\n\n````swift\nlet x = 1\n\n```\n\n仍在围栏内\n````\n\n结尾",
            "开头\n\n~~~text\n\n- 不是列表\n~~~\n接着写\n\n下一段",
            "段落\n\n1. 第一步\n\n   补充\n\n2. 第二步\n   - [x] 子项\n\n尾段",
            "段落\n\n- 第一项\n\n- 第二项\n\n    续写\n\n结束",
            "说明\n\nA | B\n--- | ---\na\\|b | 值\n只有一格\n\n结束",
            "前言\n\n> 引用\n>\n> - [x] 完成\n>   - 内层\n\n标题\n===\n\n新段",
            "标题\r\n\r\n中文👩🏽‍💻\r\n\r\n正文\r\n\r\n末尾",
            "a\n\nb\n~~~x\n~~~\n\n    缩进\n\n    代码\n\n结束",
            "先看[说明][ref]\n\n正文\n\n[ref]: https://example.test",
            "开头\n\n正文\n\n<div>结尾</div>",
            "开头\n\n正文\n\n```chart\n{}\n```",
        ]
        for sample in samples {
            var stream = ChatDocumentStream()
            var prefix = ""
            for scalar in sample.unicodeScalars {
                prefix.unicodeScalars.append(scalar)
                XCTAssertEqual(stream.update(prefix), ChatDocument(prefix), String(reflecting: prefix))
            }
            XCTAssertEqual(stream.update(sample), ChatDocument.cached(sample))
        }
    }

    func testStreamReusesClosedBlocksAndResetsOnReplacement() {
        var stream = ChatDocumentStream()
        _ = stream.update("一\n\n")
        XCTAssertEqual(stream.update("一\n\n二"), ChatDocument("一\n\n二"))
        XCTAssertEqual(stream.reusedBlockCount, 1)
        let text = "一\n\n二\n\n```swift\nlet a"
        XCTAssertEqual(stream.update(text), ChatDocument(text))
        let next = text + " = 1\n\n"
        XCTAssertEqual(stream.update(next), ChatDocument(next))
        XCTAssertEqual(stream.reusedBlockCount, 2)
        XCTAssertEqual(stream.update(next), ChatDocument(next))
        XCTAssertEqual(stream.reusedBlockCount, 3)
        for replacement in ["改\n\n二\n\n末段", "改", "", "新流"] {
            XCTAssertEqual(stream.update(replacement), ChatDocument(replacement))
            XCTAssertEqual(stream.reusedBlockCount, 0)
        }
    }

    func testAutolinksReferenceLinksAndStrikethrough() throws {
        let document = ChatDocument("~~旧~~ https://example.test [引用][ref]\n\n[ref]: https://example.test/ref")
        guard case .paragraph(let nodes) = try XCTUnwrap(document.blocks.first) else { return XCTFail("Expected paragraph") }
        XCTAssertTrue(nodes.contains(.strikethrough([.text("旧")])))
        XCTAssertTrue(nodes.contains(.link(destination: "https://example.test", children: [.text("https://example.test")])))
        XCTAssertTrue(nodes.contains(.link(destination: "https://example.test/ref", children: [.text("引用")])))
    }

    func testHeadingLineBreaksEscapesAndLiteralHTML() {
        XCTAssertEqual(ChatDocument("标题\n===").blocks, [.heading(level: 1, content: [.text("标题")])])
        XCTAssertEqual(ChatDocument("一\n二  \n三").blocks, [.paragraph([.text("一"), .text(" "), .text("二"), .text("\n"), .text("三")])])
        XCTAssertEqual(ChatDocument("\\[x] 普通文字").blocks, [.paragraph([.text("[x] 普通文字")])])
        XCTAssertEqual(ChatDocument("<script>alert(1)</script>").blocks, [.literal("<script>alert(1)</script>\n")])
        XCTAssertEqual(ChatDocument("\"plain\" -- ...").blocks, [.paragraph([.text("\"plain\" -- ...")])])
    }

    func testHeaderOnlyAndLargeTable() throws {
        let source = "A | B\n--- | ---\n" + (0..<500).map { "\($0) | value" }.joined(separator: "\n")
        guard case .table(let table) = try XCTUnwrap(ChatDocument(source).blocks.first) else { return XCTFail("Expected table") }
        XCTAssertEqual(table.rows.count, 500)
        guard case .table(let empty) = try XCTUnwrap(ChatDocument("A | B\n--- | ---").blocks.first) else { return XCTFail("Expected header") }
        XCTAssertTrue(empty.rows.isEmpty)
    }

    func testStreamingTablesWithFollowingHeadingsParagraphsAndConsecutiveTables() throws {
        let source = """
        | 章节 | 核心内容 | 对应图表 | 备注说明 |
        | --- | --- | --- | --- |
        | 3 NER与规则协同机制 | 双路识别、业务校验、位置仲裁、编码后处理 | 表1、图3 | 重点说明 |
        | 4 实验与分析 | 六组实验及应用价值验证 | 表2~4、图4 | 含对比基线 |
        | 5 结束语 | 主要结论、适用范围与后续工作 | — | 总结展望 |

        ## 二、四张表怎么设计

        ### 表1 站线候选仲裁规则

        **目的：让读者理解协同机制。**

        | 候选关系 | 判定依据 | 处置 |
        | --- | --- | --- |
        | 无冲突 | 名称或位置证据成立 | 补入 |
        | 有冲突 | 满足替换条件 | 替换 |

        三列，单栏。

        | 数据集 | 规模 | 用途 |
        | --- | --- | --- |
        | 训练集 | 12,000 | 模型训练 |

        | 指标 | 基线 | 协同方案 |
        | --- | --- | --- |
        | F1 | 89.2 | 94.6 |
        """

        var stream = ChatDocumentStream()
        var prefix = ""
        for scalar in source.unicodeScalars {
            prefix.unicodeScalars.append(scalar)
            XCTAssertEqual(stream.update(prefix), ChatDocument(prefix), String(reflecting: prefix))
        }

        let finalDoc = stream.update(source)
        XCTAssertEqual(finalDoc, ChatDocument(source))
        XCTAssertEqual(finalDoc.blocks.count, 8)
        guard case .table(let firstTable) = finalDoc.blocks[0],
              case .heading(let level2, _) = finalDoc.blocks[1],
              case .heading(let level3, _) = finalDoc.blocks[2],
              case .paragraph = finalDoc.blocks[3],
              case .table(let secondTable) = finalDoc.blocks[4],
              case .paragraph = finalDoc.blocks[5],
              case .table(let thirdTable) = finalDoc.blocks[6],
              case .table(let fourthTable) = finalDoc.blocks[7] else {
            return XCTFail("Unexpected block sequence: \(finalDoc.blocks)")
        }
        XCTAssertEqual(firstTable.rows.count, 3)
        XCTAssertEqual(level2, 2)
        XCTAssertEqual(level3, 3)
        XCTAssertEqual(secondTable.rows.count, 2)
        XCTAssertEqual(thirdTable.rows.count, 1)
        XCTAssertEqual(fourthTable.rows.count, 1)
    }
}
