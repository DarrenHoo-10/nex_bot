import ApplicationServices
import CoreGraphics
import XCTest
@testable import NexComputerCore

// MARK: - Synthetic helpers for offline unit tests

private final class MockTreeNode: TreeNodeSource {
    let id: Int
    var attrs: WalkNodeAttributes
    var children: [MockTreeNode]
    var childrenComplete: Bool
    var onRead: (() -> Void)?

    init(
        id: Int,
        role: String,
        subrole: String = "",
        title: String = "",
        descriptionText: String = "",
        placeholder: String = "",
        identifier: String = "",
        value: String? = nil,
        frame: CGRect? = nil,
        enabled: Bool = true,
        focused: Bool = false,
        selected: Bool = false,
        actions: [String] = [],
        hadReadError: Bool = false,
        childrenComplete: Bool = true,
        children: [MockTreeNode] = [],
        onRead: (() -> Void)? = nil
    ) {
        self.id = id
        self.attrs = WalkNodeAttributes(
            element: AXUIElementCreateSystemWide(),
            role: role,
            subrole: subrole,
            title: title,
            descriptionText: descriptionText,
            placeholder: placeholder,
            identifier: identifier,
            value: value,
            frame: frame,
            enabled: enabled,
            focused: focused,
            selected: selected,
            actions: actions,
            hadReadError: hadReadError
        )
        self.childrenComplete = childrenComplete
        self.children = children
        self.onRead = onRead
    }

    var identity: Int { id }
    func readAttributes() -> WalkNodeAttributes {
        onRead?()
        return attrs
    }
    func readChildren() -> [MockTreeNode] { children }
    func readChildrenResult() -> TreeChildrenResult<MockTreeNode> {
        TreeChildrenResult(children: children, complete: childrenComplete)
    }
}

private struct MockVerifySource: VerifyStateSource {
    var elements: [String: LiveElementState] = [:]
    var textsResult: (texts: [String], exhaustive: Bool)? = nil
    var title: String? = nil
    var focused: String? = nil
    var focusedOverride: FocusedRoleResult? = nil
    var onReadElement: ((String) -> Void)? = nil

    func readElement(token: String) -> LiveElementState? {
        onReadElement?(token)
        return elements[token]
    }
    func searchableTexts() -> (texts: [String], exhaustive: Bool)? { textsResult }
    func windowTitle() -> String? { title }
    func focusedRole() -> String? { focused }
    func focusedRoleResult() -> FocusedRoleResult {
        if let focusedOverride { return focusedOverride }
        if let focused { return .role(focused) }
        return .none
    }
}

private func makeElement(
    index: Int,
    role: String,
    subrole: String = "",
    label: String = "",
    identifier: String = "",
    value: String? = nil,
    frame: CGRect? = nil,
    enabled: Bool = true,
    focused: Bool = false,
    selected: Bool = false,
    actions: [String] = [],
    depth: Int = 1,
    parentIndex: Int? = 0,
    signature: String
) -> ElementRef {
    ElementRef(
        index: index,
        element: AXUIElementCreateSystemWide(),
        role: role,
        subrole: subrole,
        label: label,
        identifier: identifier,
        value: value,
        frame: frame,
        enabled: enabled,
        focused: focused,
        selected: selected,
        actions: actions,
        depth: depth,
        parentIndex: parentIndex,
        signature: signature
    )
}

// MARK: - Tests

final class ObserveTests: XCTestCase {

    // MARK: 1. Tree line formatting

    func testTreeLineFormattingSecureFlagsAndValueTruncation() {
        let winFrame = CGRect(x: 100, y: 50, width: 400, height: 300)
        let geom = PixelGeometry(frame: winFrame, imageSize: CGSize(width: 800, height: 600)) // 2x scale

        // Secure field via subrole: value is always <redacted>, even if value were somehow non-nil.
        let secretBySubrole = makeElement(
            index: 9, role: "AXTextField", subrole: "AXSecureTextField",
            label: "Secret", identifier: "secret", value: "top-secret-should-never-appear",
            frame: CGRect(x: 120, y: 90, width: 160, height: 22),
            signature: "AXWindow|W|#0/AXTextField|Secret|secret#0"
        )
        let secretRow = TreeFormatter.formatRow(secretBySubrole, geometry: geom)
        XCTAssertTrue(secretRow.contains("value=<redacted>"), secretRow)
        XCTAssertFalse(secretRow.contains("top-secret"), secretRow)
        XCTAssertTrue(secretRow.contains("@40,80 320x44"), secretRow)

        // Secure field via role
        let secretByRole = makeElement(
            index: 10, role: "AXSecureTextField", label: "PIN", value: "1234",
            signature: "AXWindow|W|#0/AXSecureTextField|PIN|#0"
        )
        let secretRoleRow = TreeFormatter.formatRow(secretByRole, geometry: geom)
        XCTAssertTrue(secretRoleRow.contains("value=<redacted>"), secretRoleRow)
        XCTAssertFalse(secretRoleRow.contains("1234"), secretRoleRow)

        // Flags: focused, selected, disabled only shown when true
        let normalBtn = makeElement(
            index: 3, role: "AXButton", label: "Greet", identifier: "greet",
            frame: CGRect(x: 306, y: 70, width: 40, height: 12),
            enabled: true, focused: false, selected: false,
            signature: "AXWindow|W|#0/AXButton|Greet|greet#0"
        )
        let normalRow = TreeFormatter.formatRow(normalBtn, geometry: geom)
        XCTAssertFalse(normalRow.contains("focused"))
        XCTAssertFalse(normalRow.contains("selected"))
        XCTAssertFalse(normalRow.contains("disabled"))
        XCTAssertTrue(normalRow.contains("- [3] AXButton \"Greet\" id=greet @412,40 80x24"), normalRow)

        let flaggedField = makeElement(
            index: 4, role: "AXTextField", label: "Name", identifier: "_NS:42",
            value: "Bob", enabled: false, focused: true, selected: true,
            signature: "AXWindow|W|#0/AXTextField|Name|_NS:42#0"
        )
        let flaggedRow = TreeFormatter.formatRow(flaggedField, geometry: nil)
        XCTAssertFalse(flaggedRow.contains("_NS:42"), "internal _NS identifiers should be omitted")
        XCTAssertTrue(flaggedRow.contains("value=\"Bob\""))
        XCTAssertTrue(flaggedRow.contains("focused"))
        XCTAssertTrue(flaggedRow.contains("selected"))
        XCTAssertTrue(flaggedRow.contains("disabled"))

        // CheckBox unquoted 0/1 value
        let checkbox = makeElement(
            index: 5, role: "AXCheckBox", label: "Agree", value: "0",
            signature: "AXWindow|W|#0/AXCheckBox|Agree|#0"
        )
        XCTAssertTrue(TreeFormatter.formatRow(checkbox, geometry: nil).contains("value=0"))

        // Value truncation > 80 chars and newline sanitization
        let longVal = String(repeating: "a", count: 80) + "EXTRA"
        let truncated = TreeFormatter.truncateValue(longVal)
        XCTAssertEqual(truncated.count, 80)
        XCTAssertTrue(truncated.hasSuffix("…"))
        XCTAssertFalse(truncated.contains("EXTRA"))

        let exact80 = String(repeating: "b", count: 80)
        XCTAssertEqual(TreeFormatter.truncateValue(exact80), exact80)

        let multiline = "line1\nline2\tcol"
        XCTAssertEqual(TreeFormatter.truncateValue(multiline), "line1 line2 col")

        // Header coords=points when no geometry
        let ptsHeader = TreeFormatter.formatHeader(
            appName: "Fixture", windowTitle: "NexComputer Fixture",
            pid: 123, windowId: 456, snapshotId: "s0000002a",
            elementCount: 12, truncated: false, truncationReason: nil,
            screenshot: nil, coordinateGeometry: nil,
            degradedReason: nil, sinceStatus: nil, query: nil
        )
        XCTAssertTrue(ptsHeader.contains("# Fixture — NexComputer Fixture  pid=123 window_id=456"))
        XCTAssertTrue(ptsHeader.contains("snapshot_id=s0000002a"))
        XCTAssertTrue(ptsHeader.contains("coords=points"))

        // Structured elements JSON respects <redacted> and pixel conversion
        let json = TreeFormatter.elementsJSON([secretBySubrole, normalBtn], snapshotId: "s0000002a", geometry: geom)
        let arr = json.arrayValue ?? []
        XCTAssertEqual(arr.count, 2)
        XCTAssertEqual(arr[0]["element_token"]?.stringValue, "s0000002a:9")
        XCTAssertEqual(arr[0]["value"]?.stringValue, "<redacted>")
        XCTAssertEqual(arr[1]["element_index"]?.intValue, 3)
        XCTAssertEqual(arr[1]["frame"]?["x"]?.intValue, 412)
        XCTAssertEqual(arr[1]["frame"]?["width"]?.intValue, 80)
    }

    // MARK: 2. Tree walk, container skipping, signature & query filtering

    func testWalkSignatureContainerSkippingAndQueryAncestors() {
        // Structure:
        // [0] AXWindow "Fixture"
        //   (skipped) AXGroup (row1)
        //     [1] AXTextField placeholder="Name" id="name-field"
        //     [2] AXButton title="Greet" id="greet"
        //     [3] AXStaticText id="greeting" value="Waiting"
        //   (skipped) AXGroup (row2)
        //     [4] AXCheckBox title="Agree" id="agree" value="0"
        //     [5] AXTextField subrole=AXSecureTextField placeholder="Secret" id="secret" value="hunter2"
        //   [6] AXGroup description="Toolbar" (has label -> NOT skipped!)
        //     [7] AXStaticText value="First"
        //     [8] AXStaticText value="Second"
        let root = MockTreeNode(id: 1, role: "AXWindow", title: "Fixture", children: [
            MockTreeNode(id: 2, role: "AXGroup", children: [
                MockTreeNode(id: 3, role: "AXTextField", placeholder: "Name", identifier: "name-field", value: "Alice"),
                MockTreeNode(id: 4, role: "AXButton", title: "Greet", identifier: "greet", actions: ["AXPress"]),
                MockTreeNode(id: 5, role: "AXStaticText", identifier: "greeting", value: "Waiting"),
            ]),
            MockTreeNode(id: 6, role: "AXGroup", children: [
                MockTreeNode(id: 7, role: "AXCheckBox", title: "Agree", identifier: "agree", value: "0", actions: ["AXPress"]),
                MockTreeNode(id: 8, role: "AXTextField", subrole: "AXSecureTextField", placeholder: "Secret", identifier: "secret", value: "hunter2"),
            ]),
            MockTreeNode(id: 9, role: "AXGroup", descriptionText: "Toolbar", children: [
                MockTreeNode(id: 10, role: "AXStaticText", value: "First"),
                MockTreeNode(id: 11, role: "AXStaticText", value: "Second"),
            ]),
        ])

        let full = AXTreeWalker.walk(root: root, maxElements: 250, maxDepth: 25)
        XCTAssertFalse(full.truncated)
        XCTAssertEqual(full.elements.count, 9)
        XCTAssertEqual(full.elements.map(\.index), Array(0 ..< 9))

        // Anonymous AXGroups were skipped, so children attach directly to AXWindow (index 0) at depth 1
        let greetEl = full.elements[2]
        XCTAssertEqual(greetEl.label, "Greet")
        XCTAssertEqual(greetEl.parentIndex, 0)
        XCTAssertEqual(greetEl.depth, 1)

        // Secure field value is stripped to nil during walk
        let secretEl = full.elements[5]
        XCTAssertTrue(secretEl.isSecureField)
        XCTAssertNil(secretEl.value)

        // Labeled AXGroup is NOT skipped
        XCTAssertEqual(full.elements[6].role, "AXGroup")
        XCTAssertEqual(full.elements[6].label, "Toolbar")
        XCTAssertEqual(full.elements[7].parentIndex, 6)
        XCTAssertEqual(full.elements[7].depth, 2)

        // Signatures: path with role|label|identifier#ordinal
        XCTAssertEqual(full.elements[0].signature, "AXWindow|Fixture|#0")
        XCTAssertEqual(greetEl.signature, "AXWindow|Fixture|#0/AXGroup||#0/AXButton|Greet|greet#0")
        XCTAssertEqual(full.elements[4].signature, "AXWindow|Fixture|#0/AXGroup||#1/AXCheckBox|Agree|agree#0")
        // Sibling ordinal disambiguation for two unlabeled AXStaticText nodes under Toolbar
        XCTAssertEqual(full.elements[7].signature, "AXWindow|Fixture|#0/AXGroup|Toolbar|#0/AXStaticText||#0")
        XCTAssertEqual(full.elements[8].signature, "AXWindow|Fixture|#0/AXGroup|Toolbar|#0/AXStaticText||#1")

        // Query filtering: "greet" matches [2] (label+id) and [3] (id="greeting"), keeps ancestor [0], no renumbering
        let queried = AXTreeWalker.walk(root: root, query: "GREET")
        XCTAssertEqual(queried.elements.map(\.index), [0, 2, 3])
        XCTAssertEqual(queried.elements.map(\.role), ["AXWindow", "AXButton", "AXStaticText"])

        // Deep query keeps multi-level ancestor chain: [0] -> [6] -> [8]
        let deepQuery = AXTreeWalker.walk(root: root, query: "second")
        XCTAssertEqual(deepQuery.elements.map(\.index), [0, 6, 8])

        // Query does NOT match secure field's redacted secret value
        let secretLeakQuery = AXTreeWalker.walk(root: root, query: "hunter2")
        XCTAssertTrue(secretLeakQuery.elements.isEmpty)

        // max_elements truncation
        let capped = AXTreeWalker.walk(root: root, maxElements: 4)
        XCTAssertTrue(capped.truncated)
        XCTAssertEqual(capped.truncationReason, "max_elements")
        XCTAssertEqual(capped.elements.count, 4)

        // Exact max_elements does NOT truncate
        let exact = AXTreeWalker.walk(root: root, maxElements: 9)
        XCTAssertFalse(exact.truncated)
        XCTAssertEqual(exact.elements.count, 9)

        // max_depth stops descending
        let shallow = AXTreeWalker.walk(root: root, maxDepth: 1)
        // Depth 0: AXWindow; Depth 1: AXGroup(skipped), AXGroup(skipped), AXGroup("Toolbar") -> stopped before depth 2 children
        XCTAssertEqual(shallow.elements.map(\.role), ["AXWindow", "AXGroup"])
    }

    func testSignatureComponentEscaping() {
        let seg = AXTreeWalker.signatureComponent(role: "AXButton", label: "A|B/C#D", identifier: "id/1", ordinal: 2)
        XCTAssertEqual(seg, "AXButton|A%7CB%2FC%23D|id%2F1#2")
    }

    func testContainerSkippingRulesCycleSafetyAndTextSearch() {
        let root = MockTreeNode(id: 1, role: "AXWindow", title: "W")
        let split = MockTreeNode(id: 2, role: "AXSplitGroup")
        let layout = MockTreeNode(id: 3, role: "AXLayoutArea", actions: ["AXScrollToVisible"])
        let unknown = MockTreeNode(id: 4, role: "AXUnknown")
        let clickableGroup = MockTreeNode(id: 5, role: "AXGroup", actions: ["AXPress"])
        let leaf = MockTreeNode(id: 6, role: "AXStaticText", value: "VisibleText")
        let secret = MockTreeNode(id: 7, role: "AXTextField", subrole: "AXSecureTextField", placeholder: "Password", value: "MySecret123")

        unknown.children = [clickableGroup]
        clickableGroup.children = [leaf, secret, root] // cycle back to root!
        layout.children = [unknown]
        split.children = [layout]
        root.children = [split]

        let res = AXTreeWalker.walk(root: root)
        XCTAssertFalse(res.truncated)
        // Expected emitted: [0] AXWindow, [1] AXGroup (clickable), [2] AXStaticText, [3] AXTextField (secure)
        XCTAssertEqual(res.elements.map(\.role), ["AXWindow", "AXGroup", "AXStaticText", "AXTextField"])
        XCTAssertEqual(res.elements[1].parentIndex, 0)
        XCTAssertEqual(res.elements[1].depth, 1)
        XCTAssertEqual(res.elements[2].parentIndex, 1)
        XCTAssertEqual(res.elements[2].depth, 2)

        // collectSearchableTexts finds non-secure text, ignores secure value, respects maxNodes
        let searchAll = AXTreeWalker.collectSearchableTexts(root: root, maxNodes: 2000)
        XCTAssertTrue(searchAll.exhaustive)
        XCTAssertTrue(searchAll.texts.contains("VisibleText"))
        XCTAssertTrue(searchAll.texts.contains("Password"))
        XCTAssertFalse(searchAll.texts.contains("MySecret123"))

        let searchCapped = AXTreeWalker.collectSearchableTexts(root: root, maxNodes: 3)
        XCTAssertFalse(searchCapped.exhaustive)
    }

    func testResizeAndEncodeSyntheticCGImage() throws {
        let cs = CGColorSpaceCreateDeviceRGB()
        let info = CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue
        let ctx = try XCTUnwrap(CGContext(data: nil, width: 200, height: 100, bitsPerComponent: 8, bytesPerRow: 0, space: cs, bitmapInfo: info))
        ctx.setFillColor(red: 0.2, green: 0.4, blue: 0.8, alpha: 1.0)
        ctx.fill(CGRect(x: 0, y: 0, width: 200, height: 100))
        let src = try XCTUnwrap(ctx.makeImage())

        let resized = try XCTUnwrap(ScreenCapture.resizeCGImage(src, width: 100, height: 50))
        XCTAssertEqual(resized.width, 100)
        XCTAssertEqual(resized.height, 50)

        let jpeg = try XCTUnwrap(ScreenCapture.encodeJPEG(resized, quality: 0.8))
        XCTAssertGreaterThan(jpeg.count, 100)
        // JPEG SOI marker: 0xFF 0xD8
        XCTAssertEqual(jpeg[0], 0xFF)
        XCTAssertEqual(jpeg[1], 0xD8)
    }

    // MARK: 3. `since` diff and fallback reasons

    func testSinceDiffAddedChangedRemovedNoChangeAndFallbacks() {
        let store = SnapshotStore()
        let params = SnapshotParams(query: nil, maxElements: 250, maxDepth: 25)
        let winFrame = CGRect(x: 0, y: 0, width: 640, height: 560)

        let baseElements = [
            makeElement(index: 0, role: "AXWindow", label: "Fixture", depth: 0, parentIndex: nil, signature: "AXWindow|Fixture|#0"),
            makeElement(index: 1, role: "AXTextField", label: "Name", value: "Alice", frame: CGRect(x: 10, y: 10, width: 200, height: 22), focused: true, signature: "AXWindow|Fixture|#0/AXTextField|Name|#0"),
            makeElement(index: 2, role: "AXButton", label: "Greet", frame: CGRect(x: 220, y: 10, width: 80, height: 24), enabled: true, signature: "AXWindow|Fixture|#0/AXButton|Greet|#0"),
            makeElement(index: 3, role: "AXStaticText", label: "OldBanner", value: "Bye", signature: "AXWindow|Fixture|#0/AXStaticText|OldBanner|#0"),
        ]
        let snap1 = WindowSnapshot(id: "s00000001", pid: 100, windowId: 200, params: params, elements: baseElements, appName: "Fixture", windowTitle: "Fixture", windowFrame: winFrame)

        // Fallback before anything is stored
        XCTAssertEqual(
            SnapshotDiff.resolveSince("latest", pid: 100, windowId: 200, params: params, store: store),
            .full(reason: "full:unknown_snapshot")
        )

        store.register(snap1)

        // Fallback: unknown snapshot id
        XCTAssertEqual(
            SnapshotDiff.resolveSince("s99999999", pid: 100, windowId: 200, params: params, store: store),
            .full(reason: "full:unknown_snapshot")
        )

        // Fallback: other window
        XCTAssertEqual(
            SnapshotDiff.resolveSince("s00000001", pid: 100, windowId: 999, params: params, store: store),
            .full(reason: "full:other_window")
        )

        // Fallback: params changed (query / maxElements / maxDepth)
        XCTAssertEqual(
            SnapshotDiff.resolveSince("latest", pid: 100, windowId: 200, params: SnapshotParams(query: "greet", maxElements: 250, maxDepth: 25), store: store),
            .full(reason: "full:params_changed")
        )
        XCTAssertEqual(
            SnapshotDiff.resolveSince("s00000001", pid: 100, windowId: 200, params: SnapshotParams(query: nil, maxElements: 100, maxDepth: 25), store: store),
            .full(reason: "full:params_changed")
        )

        // Exact match resolves to .diff
        XCTAssertEqual(
            SnapshotDiff.resolveSince("latest", pid: 100, windowId: 200, params: params, store: store),
            .diff(base: snap1)
        )

        // No change (including 0.5pt subpixel jitter within 1pt tolerance)
        let sameElements = [
            makeElement(index: 0, role: "AXWindow", label: "Fixture", depth: 0, parentIndex: nil, signature: "AXWindow|Fixture|#0"),
            makeElement(index: 1, role: "AXTextField", label: "Name", value: "Alice", frame: CGRect(x: 10.5, y: 10, width: 200, height: 22), focused: true, signature: "AXWindow|Fixture|#0/AXTextField|Name|#0"),
            makeElement(index: 2, role: "AXButton", label: "Greet", frame: CGRect(x: 220, y: 10, width: 80, height: 24), enabled: true, signature: "AXWindow|Fixture|#0/AXButton|Greet|#0"),
            makeElement(index: 3, role: "AXStaticText", label: "OldBanner", value: "Bye", signature: "AXWindow|Fixture|#0/AXStaticText|OldBanner|#0"),
        ]
        let snap2 = WindowSnapshot(id: "s00000002", pid: 100, windowId: 200, params: params, elements: sameElements, appName: "Fixture", windowTitle: "Fixture", windowFrame: winFrame)
        let noChange = SnapshotDiff.compute(base: snap1, current: snap2)
        XCTAssertFalse(noChange.hasChanges)
        let noChangeText = TreeFormatter.formatDiff(noChange, geometry: nil)
        XCTAssertTrue(noChangeText.hasPrefix("no change since s00000001; focused: [1] AXTextField \"Name\""), noChangeText)

        // Added + changed (value & enabled) + removed + reindexed
        let mutatedElements = [
            makeElement(index: 0, role: "AXWindow", label: "Fixture", depth: 0, parentIndex: nil, signature: "AXWindow|Fixture|#0"),
            makeElement(index: 1, role: "AXStaticText", label: "Toast", value: "Saved!", signature: "AXWindow|Fixture|#0/AXStaticText|Toast|#0"),
            makeElement(index: 2, role: "AXTextField", label: "Name", value: "Bob", frame: CGRect(x: 10, y: 10, width: 200, height: 22), focused: true, signature: "AXWindow|Fixture|#0/AXTextField|Name|#0"),
            makeElement(index: 3, role: "AXButton", label: "Greet", frame: CGRect(x: 220, y: 10, width: 80, height: 24), enabled: true, signature: "AXWindow|Fixture|#0/AXButton|Greet|#0"),
        ]
        let snap3 = WindowSnapshot(id: "s00000003", pid: 100, windowId: 200, params: params, elements: mutatedElements, appName: "Fixture", windowTitle: "Fixture", windowFrame: winFrame)
        let diff = SnapshotDiff.compute(base: snap1, current: snap3)
        XCTAssertTrue(diff.hasChanges)
        XCTAssertEqual(diff.added.map(\.index), [1])
        XCTAssertEqual(diff.changed.map(\.index), [2])
        XCTAssertEqual(diff.removed.map(\.index), [3]) // old index!
        XCTAssertEqual(diff.reindexed.count, 1)
        XCTAssertEqual(diff.reindexed[0].oldIndex, 2)
        XCTAssertEqual(diff.reindexed[0].newIndex, 3)

        let diffText = TreeFormatter.formatDiff(diff, geometry: nil)
        XCTAssertTrue(diffText.contains("+ [1] AXStaticText \"Toast\" value=\"Saved!\""), diffText)
        XCTAssertTrue(diffText.contains("~ [2] AXTextField \"Name\" value=\"Bob\" focused"), diffText)
        XCTAssertTrue(diffText.contains("- [3] AXStaticText \"OldBanner\" value=\"Bye\""), diffText)
        XCTAssertTrue(diffText.contains("reindexed: 2->3"), diffText)
    }

    // MARK: 4. verify_state predicate evaluation (synthetic data)

    func testVerifyStatePredicates() throws {
        let source = MockVerifySource(
            elements: [
                "s00000001:3": LiveElementState(exists: true, isSecure: false, enabled: true, focused: false, selected: false, value: "Waiting"),
                "s00000001:4": LiveElementState(exists: true, isSecure: false, enabled: false, focused: true, selected: true, value: "Hello, Bob"),
                "s00000001:5": LiveElementState(exists: true, isSecure: true, enabled: true, focused: false, selected: false, value: nil),
                "s00000001:6": LiveElementState(exists: false, isSecure: false),
            ],
            textsResult: (texts: ["NexComputer Fixture", "Waiting", "Greet", "Row 1"], exhaustive: true),
            title: "NexComputer Fixture",
            focused: "AXTextField"
        )

        func run(_ raw: JSONValue, on src: VerifyStateSource = source) throws -> PredicateEvaluation {
            let (pred, summary) = try StateVerifier.parsePredicate(raw, at: 0)
            return StateVerifier.evaluate(pred, index: 0, raw: raw, summary: summary, source: src)
        }

        // element_token: exists / enabled / focused / selected / value_equals / value_contains
        XCTAssertEqual(try run(["element_token": "s00000001:3", "exists": true]).status, .satisfied)
        XCTAssertEqual(try run(["element_token": "s00000001:6", "exists": false]).status, .satisfied)
        XCTAssertEqual(try run(["element_token": "s00000001:6", "exists": true]).status, .unsatisfied)
        XCTAssertEqual(try run(["element_token": "s00000001:6", "enabled": true]).status, .unknown)

        XCTAssertEqual(try run(["element_token": "s00000001:3", "enabled": true]).status, .satisfied)
        XCTAssertEqual(try run(["element_token": "s00000001:4", "enabled": false]).status, .satisfied)
        XCTAssertEqual(try run(["element_token": "s00000001:4", "focused": true]).status, .satisfied)
        XCTAssertEqual(try run(["element_token": "s00000001:4", "selected": true]).status, .satisfied)

        XCTAssertEqual(try run(["element_token": "s00000001:3", "value_equals": "Waiting"]).status, .satisfied)
        XCTAssertEqual(try run(["element_token": "s00000001:3", "value_equals": "Other"]).status, .unsatisfied)
        XCTAssertEqual(try run(["element_token": "s00000001:4", "value_contains": "Bob"]).status, .satisfied)
        XCTAssertEqual(try run(["element_token": "s00000001:4", "value_contains": "Alice"]).status, .unsatisfied)

        // Secure field value predicates must return unknown + <redacted>
        let secEval = try run(["element_token": "s00000001:5", "value_equals": "anything"])
        XCTAssertEqual(secEval.status, .unknown)
        XCTAssertEqual(secEval.actual, .string("<redacted>"))

        // text_present / text_absent (case-insensitive)
        XCTAssertEqual(try run(["text_present": "waiting"]).status, .satisfied)
        XCTAssertEqual(try run(["text_present": "不存在的文字"]).status, .unsatisfied)
        XCTAssertEqual(try run(["text_absent": "不存在的文字"]).status, .satisfied)
        XCTAssertEqual(try run(["text_absent": "WAITING"]).status, .unsatisfied)

        // Non-exhaustive walk makes text_absent -> unknown
        let partialSource = MockVerifySource(textsResult: (texts: ["Waiting"], exhaustive: false))
        XCTAssertEqual(try run(["text_absent": "Other"], on: partialSource).status, .unknown)

        // Missing AX tree makes text_present -> unknown
        let emptySource = MockVerifySource(textsResult: nil)
        XCTAssertEqual(try run(["text_present": "Waiting"], on: emptySource).status, .unknown)

        // window_title_contains & focused_role
        XCTAssertEqual(try run(["window_title_contains": "fixture"]).status, .satisfied)
        XCTAssertEqual(try run(["window_title_contains": "Safari"]).status, .unsatisfied)
        XCTAssertEqual(try run(["focused_role": "AXTextField"]).status, .satisfied)
        XCTAssertEqual(try run(["focused_role": "AXButton"]).status, .unsatisfied)

        // evaluateAll + text formatting
        let rawList: [JSONValue] = [
            ["text_present": "Waiting"],
            ["element_token": "s00000001:3", "value_equals": "Waiting"],
        ]
        let parsed = try rawList.enumerated().map { i, r in
            let (p, s) = try StateVerifier.parsePredicate(r, at: i)
            return (p, r, s)
        }
        let allOk = StateVerifier.evaluateAll(parsed, source: source)
        XCTAssertTrue(allOk.satisfied)
        XCTAssertTrue(StateVerifier.formatText(satisfied: allOk.satisfied, results: allOk.results).hasPrefix("satisfied"))

        let failingRaw: [JSONValue] = [
            ["text_present": "Waiting"],
            ["text_present": "不存在的文字"],
        ]
        let failingParsed = try failingRaw.enumerated().map { i, r in
            let (p, s) = try StateVerifier.parsePredicate(r, at: i)
            return (p, r, s)
        }
        let partial = StateVerifier.evaluateAll(failingParsed, source: source)
        XCTAssertFalse(partial.satisfied)
        let failText = StateVerifier.formatText(satisfied: partial.satisfied, results: partial.results)
        XCTAssertTrue(failText.hasPrefix("unsatisfied"), failText)
        XCTAssertTrue(failText.contains("不存在的文字"), failText)

        // Invalid predicate syntax throws invalid_arguments
        XCTAssertThrowsError(try StateVerifier.parsePredicate(["element_token": "s00000001:3"], at: 0))
        XCTAssertThrowsError(try StateVerifier.parsePredicate(["unknown_key": true], at: 0))
    }

    func testStaleSnapshotResolutionError() {
        let store = SnapshotStore()
        let params = SnapshotParams(query: nil, maxElements: 250, maxDepth: 25)
        let el = makeElement(index: 0, role: "AXWindow", label: "W", depth: 0, parentIndex: nil, signature: "AXWindow|W|#0")
        let s1 = WindowSnapshot(id: "s00000010", pid: 42, windowId: 99, params: params, elements: [el], appName: "A", windowTitle: "W", windowFrame: .zero)
        let s2 = WindowSnapshot(id: "s00000011", pid: 42, windowId: 99, params: params, elements: [el], appName: "A", windowTitle: "W", windowFrame: .zero)
        store.register(s1)
        store.register(s2)

        XCTAssertThrowsError(try store.resolve(token: "s00000010:0")) { err in
            let te = err as? ToolError
            XCTAssertEqual(te?.code, "stale_snapshot")
        }
        XCTAssertNoThrow(try store.resolve(token: "s00000011:0"))
    }

    // MARK: 5. Zoom region padding, clipping & scaling

    func testZoomPaddingClippingAndGlobalMapping() throws {
        // Window: 640x560pt at (200, 100); screenshot downscaled to 640x560px; native capture 1280x1120px (2x Retina)
        let winBounds = CGRect(x: 200, y: 100, width: 640, height: 560)
        let shotSize = CGSize(width: 640, height: 560)
        let nativeSize = CGSize(width: 1280, height: 1120)

        // Interior box: (100, 100) to (200, 150) -> width=100, height=50 -> padX=20, padY=10 -> (80, 90)-(220, 160)
        let interior = try ScreenCapture.planZoomCrop(
            x1: 100, y1: 100, x2: 200, y2: 150,
            screenshotSize: shotSize, nativeSize: nativeSize, windowBounds: winBounds
        )
        XCTAssertEqual(interior.paddedScreenshotRect.minX, 80, accuracy: 0.001)
        XCTAssertEqual(interior.paddedScreenshotRect.minY, 90, accuracy: 0.001)
        XCTAssertEqual(interior.paddedScreenshotRect.width, 140, accuracy: 0.001)
        XCTAssertEqual(interior.paddedScreenshotRect.height, 70, accuracy: 0.001)
        // Native crop is 2x: (160, 180) 280x140
        XCTAssertEqual(interior.nativeCropRect, CGRect(x: 160, y: 180, width: 280, height: 140))
        // Global frame: (280, 190) 140x70
        XCTAssertEqual(interior.globalFrame.minX, 280, accuracy: 0.001)
        XCTAssertEqual(interior.globalFrame.minY, 190, accuracy: 0.001)
        XCTAssertEqual(interior.globalFrame.width, 140, accuracy: 0.001)
        XCTAssertEqual(interior.globalFrame.height, 70, accuracy: 0.001)

        // Verify ZoomGeometry maps center of zoomed image back to original global center (350, 225)
        let zoomGeom = PixelGeometry(frame: interior.globalFrame, imageSize: interior.nativeCropRect.size)
        let centerGlobal = zoomGeom.toGlobal(140, 70)
        XCTAssertEqual(centerGlobal.x, 350, accuracy: 0.001)
        XCTAssertEqual(centerGlobal.y, 225, accuracy: 0.001)

        // Top-left corner clipping: (5, 5)-(55, 55) -> pad 10 -> (-5, -5) clipped to (0, 0)-(65, 65)
        let topLeft = try ScreenCapture.planZoomCrop(
            x1: 5, y1: 5, x2: 55, y2: 55,
            screenshotSize: shotSize, nativeSize: nativeSize, windowBounds: winBounds
        )
        XCTAssertEqual(topLeft.paddedScreenshotRect.minX, 0, accuracy: 0.001)
        XCTAssertEqual(topLeft.paddedScreenshotRect.minY, 0, accuracy: 0.001)
        XCTAssertEqual(topLeft.paddedScreenshotRect.maxX, 65, accuracy: 0.001)
        XCTAssertEqual(topLeft.paddedScreenshotRect.maxY, 65, accuracy: 0.001)
        XCTAssertEqual(topLeft.nativeCropRect.minX, 0)
        XCTAssertEqual(topLeft.nativeCropRect.minY, 0)

        // Bottom-right corner clipping + reversed coordinates (x2 < x1, y2 < y1)
        let bottomRight = try ScreenCapture.planZoomCrop(
            x1: 635, y1: 555, x2: 585, y2: 505,
            screenshotSize: shotSize, nativeSize: nativeSize, windowBounds: winBounds
        )
        XCTAssertEqual(bottomRight.paddedScreenshotRect.minX, 575, accuracy: 0.001)
        XCTAssertEqual(bottomRight.paddedScreenshotRect.minY, 495, accuracy: 0.001)
        XCTAssertEqual(bottomRight.paddedScreenshotRect.maxX, 640, accuracy: 0.001)
        XCTAssertEqual(bottomRight.paddedScreenshotRect.maxY, 560, accuracy: 0.001)
        XCTAssertEqual(bottomRight.nativeCropRect.maxX, 1280)
        XCTAssertEqual(bottomRight.nativeCropRect.maxY, 1120)

        // Degenerate / out-of-bounds rejected
        XCTAssertThrowsError(try ScreenCapture.planZoomCrop(
            x1: 100, y1: 100, x2: 100, y2: 200,
            screenshotSize: shotSize, nativeSize: nativeSize, windowBounds: winBounds
        ))
        XCTAssertThrowsError(try ScreenCapture.planZoomCrop(
            x1: 700, y1: 700, x2: 800, y2: 800,
            screenshotSize: shotSize, nativeSize: nativeSize, windowBounds: winBounds
        ))

        // scaledSize: caps long edge without upscaling; 0 preserves native
        let s1 = ScreenCapture.scaledSize(width: 2560, height: 1440, maxDimension: 1280)
        XCTAssertEqual(s1.width, 1280)
        XCTAssertEqual(s1.height, 720)
        let s2 = ScreenCapture.scaledSize(width: 2000, height: 3200, maxDimension: 1600)
        XCTAssertEqual(s2.width, 1000)
        XCTAssertEqual(s2.height, 1600)
        let s3 = ScreenCapture.scaledSize(width: 300, height: 200, maxDimension: 1600)
        XCTAssertEqual(s3.width, 300)
        XCTAssertEqual(s3.height, 200)
        let s4 = ScreenCapture.scaledSize(width: 3840, height: 2160, maxDimension: 0)
        XCTAssertEqual(s4.width, 3840)
        XCTAssertEqual(s4.height, 2160)
    }

    // MARK: 6. Tool registration & argument validation

    func testObserveToolsRegisteredAndValidateArguments() async {
        let names = ["list_windows", "get_window_state", "get_desktop_state", "zoom", "verify_state"]
        for name in names {
            let spec = ToolRegistry.spec(name)
            XCTAssertNotNil(spec, "tool \(name) should be registered")
            XCTAssertEqual(spec?.isWrite, false, "tool \(name) should be read-only")
        }

        // get_window_state rejects both include_screenshot:false and include_accessibility_tree:false
        let r1 = await ToolRegistry.invoke("get_window_state", ToolArgs([
            "pid": 12345, "window_id": 67890,
            "include_screenshot": false, "include_accessibility_tree": false,
        ]))
        XCTAssertTrue(r1.isError)
        XCTAssertEqual(r1.errorCode, "invalid_arguments")

        // verify_state rejects empty expect array
        let r2 = await ToolRegistry.invoke("verify_state", ToolArgs([
            "pid": 12345, "window_id": 67890, "expect": [],
        ]))
        XCTAssertTrue(r2.isError)
        XCTAssertEqual(r2.errorCode, "invalid_arguments")

        // zoom rejects missing region coordinates
        let r3 = await ToolRegistry.invoke("zoom", ToolArgs([
            "pid": 12345, "window_id": 67890,
        ]))
        XCTAssertTrue(r3.isError)
        XCTAssertEqual(r3.errorCode, "invalid_arguments")
    }

    // MARK: 7. Review fixes (#3, #4, #6, #7, #17, #19)

    func testAXWindowFallbackExcludesConflictingIdAndRequiresUniqueness() {
        func makeWin(_ id: CGWindowID, frame: CGRect, title: String = "") -> WindowInfo {
            WindowInfo(
                pid: 42, windowId: id, appName: "Demo", title: title,
                bounds: frame, layer: 0, isOnScreen: true, zIndex: 1, alpha: 1
            )
        }

        let sameFrame = CGRect(x: 100, y: 100, width: 500, height: 400)
        let winA = makeWin(100, frame: sameFrame, title: "Doc A")
        let winB = makeWin(200, frame: sameFrame, title: "Doc B")

        // #3 core trigger: target A (100) missing from AX list; candidate B has known non-zero ID 200 and same frame.
        // Fallback MUST NOT select B for A.
        let conflicting = ObserveTools.matchAXWindowsByIdOrUniqueFrame(
            windows: [winA],
            candidates: [(id: 200, frame: sameFrame, title: "Doc B", payload: "ax-B")]
        )
        XCTAssertNil(conflicting[100])

        // Exact ID match always wins even if frame drifted.
        let exact = ObserveTools.matchAXWindowsByIdOrUniqueFrame(
            windows: [winA],
            candidates: [(id: 100, frame: CGRect(x: 0, y: 0, width: 10, height: 10), title: "Other", payload: "ax-A")]
        )
        XCTAssertEqual(exact[100], "ax-A")

        // Single unknown-ID (0) candidate with matching frame and non-conflicting title falls back cleanly.
        let uniqueFallback = ObserveTools.matchAXWindowsByIdOrUniqueFrame(
            windows: [winA],
            candidates: [(id: 0, frame: CGRect(x: 101, y: 99.5, width: 500, height: 400), title: "", payload: "ax-unknown")]
        )
        XCTAssertEqual(uniqueFallback[100], "ax-unknown")

        // Conflicting non-empty title rejects unknown-ID fallback.
        let titleMismatch = ObserveTools.matchAXWindowsByIdOrUniqueFrame(
            windows: [winA],
            candidates: [(id: 0, frame: sameFrame, title: "Doc B", payload: "ax-wrong-title")]
        )
        XCTAssertNil(titleMismatch[100])

        // Two unknown-ID candidates with identical frame and no distinguishing title -> ambiguous -> refuse fallback.
        let twoCandidates = ObserveTools.matchAXWindowsByIdOrUniqueFrame(
            windows: [winA],
            candidates: [
                (id: 0, frame: sameFrame, title: "", payload: "ax-1"),
                (id: 0, frame: sameFrame, title: "", payload: "ax-2"),
            ]
        )
        XCTAssertNil(twoCandidates[100])

        // Two unmatched windows competing for the same unknown-ID candidate -> ambiguous -> refuse both.
        let twoWindows = ObserveTools.matchAXWindowsByIdOrUniqueFrame(
            windows: [makeWin(100, frame: sameFrame), makeWin(200, frame: sameFrame)],
            candidates: [(id: 0, frame: sameFrame, title: "", payload: "ax-only")]
        )
        XCTAssertNil(twoWindows[100])
        XCTAssertNil(twoWindows[200])

        // When winB (200) is claimed by exact ID, winA (100) uniquely matches the remaining unknown-ID candidate.
        let afterExactClaim = ObserveTools.matchAXWindowsByIdOrUniqueFrame(
            windows: [winA, winB],
            candidates: [
                (id: 200, frame: sameFrame, title: "Doc B", payload: "ax-B"),
                (id: 0, frame: sameFrame, title: "", payload: "ax-A-fallback"),
            ]
        )
        XCTAssertEqual(afterExactClaim[200], "ax-B")
        XCTAssertEqual(afterExactClaim[100], "ax-A-fallback")
    }

    func testSecureFieldUnifiedGuardAndPredicateRedaction() throws {
        // Unified secure access matrix (#4)
        XCTAssertEqual(
            AXSafeReader.classifySecureAccess(
                snapshotIsSecure: true,
                role: .value("AXTextField"),
                subrole: .missing(.noValue)
            ),
            .secure
        )
        // Plain text field dynamically switched to AXSecureTextField at verification time
        XCTAssertEqual(
            AXSafeReader.classifySecureAccess(
                snapshotIsSecure: false,
                role: .value("AXTextField"),
                subrole: .value("AXSecureTextField")
            ),
            .secure
        )
        XCTAssertEqual(
            AXSafeReader.classifySecureAccess(
                snapshotIsSecure: false,
                role: .value("AXSecureTextField"),
                subrole: .missing(.attributeUnsupported)
            ),
            .secure
        )
        // Communication error reading subrole or role -> uncertain -> must skip AXValue
        XCTAssertEqual(
            AXSafeReader.classifySecureAccess(
                snapshotIsSecure: false,
                role: .value("AXTextField"),
                subrole: .failed(.cannotComplete)
            ),
            .uncertain
        )
        XCTAssertEqual(
            AXSafeReader.classifySecureAccess(
                snapshotIsSecure: false,
                role: .failed(.cannotComplete),
                subrole: .missing(.noValue)
            ),
            .uncertain
        )
        XCTAssertEqual(
            AXSafeReader.classifySecureAccess(
                snapshotIsSecure: false,
                role: .value(""),
                subrole: .missing(.noValue)
            ),
            .uncertain
        )
        // Confirmed non-secure text field -> allowed
        XCTAssertEqual(
            AXSafeReader.classifySecureAccess(
                snapshotIsSecure: false,
                role: .value("AXTextField"),
                subrole: .missing(.noValue)
            ),
            .allowed
        )

        // Live switch to secure field strips value and marks isSecure=true in buildLiveElementState
        let liveSwitched = StateVerifier.buildLiveElementState(
            snapshotIsSecure: false,
            role: .value("AXTextField"),
            subrole: .value("AXSecureTextField"),
            enabled: .value(true),
            directFocused: .value(true),
            appFocusedMatches: nil,
            selected: .missing(.attributeUnsupported),
            value: .value("should-never-surface")
        )
        XCTAssertEqual(liveSwitched?.exists, true)
        XCTAssertEqual(liveSwitched?.isSecure, true)
        XCTAssertNil(liveSwitched?.value)

        // Subrole read error skips value even if snapshot was non-secure
        let subroleFailed = StateVerifier.buildLiveElementState(
            snapshotIsSecure: false,
            role: .value("AXTextField"),
            subrole: .failed(.cannotComplete),
            enabled: .value(true),
            directFocused: .value(false),
            appFocusedMatches: nil,
            selected: .missing(.attributeUnsupported),
            value: .value("should-not-read")
        )
        XCTAssertEqual(subroleFailed?.exists, true)
        XCTAssertEqual(subroleFailed?.isSecure, false)
        XCTAssertNil(subroleFailed?.value)

        // Secure field value_equals and value_contains redact expected string in predicateJSON, summary, and formatText
        let source = MockVerifySource(elements: [
            "s00000001:5": LiveElementState(exists: true, isSecure: true, enabled: true, value: nil),
        ])
        for (key, secret) in [("value_equals", "TopSecretPassword!"), ("value_contains", "SecretPart")] {
            let raw: JSONValue = ["element_token": "s00000001:5", key: .string(secret)]
            let (pred, summary) = try StateVerifier.parsePredicate(raw, at: 0)
            let eval = StateVerifier.evaluate(pred, index: 0, raw: raw, summary: summary, source: source)
            XCTAssertEqual(eval.status, .unknown)
            XCTAssertEqual(eval.actual, .string("<redacted>"))
            XCTAssertEqual(eval.predicateJSON[key]?.stringValue, "<redacted>")
            XCTAssertFalse(eval.summary.contains(secret), eval.summary)
            XCTAssertTrue(eval.summary.contains("<redacted>"), eval.summary)
            let formatted = StateVerifier.formatText(satisfied: false, results: [eval])
            XCTAssertFalse(formatted.contains(secret), formatted)
            XCTAssertTrue(formatted.contains("<redacted>"), formatted)
        }
    }

    func testAXFailurePreservesUnknownAndWindowOwnership() throws {
        // 1. Element destroyed (.invalidUIElement) vs communication failure (.cannotComplete / .apiDisabled)
        let gone = StateVerifier.buildLiveElementState(
            snapshotIsSecure: false,
            role: .elementGone,
            subrole: .missing(.noValue),
            enabled: .missing(.noValue),
            directFocused: .missing(.noValue),
            appFocusedMatches: nil,
            selected: .missing(.noValue),
            value: nil
        )
        XCTAssertEqual(gone?.exists, false)

        let commFailed = StateVerifier.buildLiveElementState(
            snapshotIsSecure: false,
            role: .failed(.cannotComplete),
            subrole: .missing(.noValue),
            enabled: .missing(.noValue),
            directFocused: .missing(.noValue),
            appFocusedMatches: nil,
            selected: .missing(.noValue),
            value: nil
        )
        XCTAssertNil(commFailed, ".cannotComplete must not be treated as exists=false")

        // exists=false MUST NOT pass when readElement returns nil (unknown)
        let nilSource = MockVerifySource(elements: [:])
        let (existsFalsePred, existsFalseSummary) = try StateVerifier.parsePredicate(["element_token": "s00000001:9", "exists": false], at: 0)
        let existsFalseEval = StateVerifier.evaluate(existsFalsePred, index: 0, raw: ["element_token": "s00000001:9", "exists": false], summary: existsFalseSummary, source: nilSource)
        XCTAssertEqual(existsFalseEval.status, .unknown)

        // 2. Unreadable enabled / focused / selected stay nil (unknown) instead of defaulting to true/false
        let unreadableAttrs = StateVerifier.buildLiveElementState(
            snapshotIsSecure: false,
            role: .value("AXButton"),
            subrole: .missing(.noValue),
            enabled: .failed(.cannotComplete),
            directFocused: .failed(.cannotComplete),
            appFocusedMatches: false, // must NOT fall back when directFocused failed with IPC error
            selected: .missing(.attributeUnsupported),
            value: nil
        )
        XCTAssertEqual(unreadableAttrs?.exists, true)
        XCTAssertNil(unreadableAttrs?.enabled)
        XCTAssertNil(unreadableAttrs?.focused)
        XCTAssertNil(unreadableAttrs?.selected)

        let unreadableSource = MockVerifySource(elements: ["s00000001:1": unreadableAttrs!])
        for predJSON: JSONValue in [
            ["element_token": "s00000001:1", "enabled": true],
            ["element_token": "s00000001:1", "selected": false],
            ["element_token": "s00000001:1", "focused": false],
        ] {
            let (p, s) = try StateVerifier.parsePredicate(predJSON, at: 0)
            let res = StateVerifier.evaluate(p, index: 0, raw: predJSON, summary: s, source: unreadableSource)
            XCTAssertEqual(res.status, .unknown, "predicate \(predJSON) must evaluate to unknown")
        }

        // Missing directFocused falls back to appFocusedMatches when known, stays nil when unknown
        let fallbackFocused = StateVerifier.buildLiveElementState(
            snapshotIsSecure: false,
            role: .value("AXTextField"),
            subrole: .missing(.noValue),
            enabled: .value(true),
            directFocused: .missing(.attributeUnsupported),
            appFocusedMatches: true,
            selected: .value(false),
            value: nil
        )
        XCTAssertEqual(fallbackFocused?.focused, true)

        let fallbackUnknown = StateVerifier.buildLiveElementState(
            snapshotIsSecure: false,
            role: .value("AXTextField"),
            subrole: .missing(.noValue),
            enabled: .value(true),
            directFocused: .missing(.attributeUnsupported),
            appFocusedMatches: nil,
            selected: .value(false),
            value: nil
        )
        XCTAssertNil(fallbackUnknown?.focused)

        // 3. Tree search marks incomplete on attribute or child read errors -> text_absent & missed text_present become unknown
        let brokenChildTree = MockTreeNode(id: 1, role: "AXWindow", title: "W", children: [
            MockTreeNode(id: 2, role: "AXGroup", childrenComplete: false),
        ])
        let brokenRes = AXTreeWalker.collectSearchableTexts(root: brokenChildTree)
        XCTAssertFalse(brokenRes.exhaustive)

        let brokenAttrTree = MockTreeNode(id: 1, role: "AXWindow", title: "W", children: [
            MockTreeNode(id: 2, role: "AXStaticText", hadReadError: true),
        ])
        let brokenAttrRes = AXTreeWalker.collectSearchableTexts(root: brokenAttrTree)
        XCTAssertFalse(brokenAttrRes.exhaustive)
        let brokenSearch = AXTreeWalker.searchText(root: brokenChildTree, needle: "Missing")
        XCTAssertFalse(brokenSearch.found)
        XCTAssertFalse(brokenSearch.exhaustive)

        let incompleteSource = MockVerifySource(textsResult: brokenRes)
        let (absentP, absentS) = try StateVerifier.parsePredicate(["text_absent": "Error"], at: 0)
        XCTAssertEqual(StateVerifier.evaluate(absentP, index: 0, raw: ["text_absent": "Error"], summary: absentS, source: incompleteSource).status, .unknown)
        let (presentP, presentS) = try StateVerifier.parsePredicate(["text_present": "Error"], at: 0)
        XCTAssertEqual(StateVerifier.evaluate(presentP, index: 0, raw: ["text_present": "Error"], summary: presentS, source: incompleteSource).status, .unknown)

        // 4. focused_role unknown vs none + window ownership classification
        let unknownFocusSource = MockVerifySource(focusedOverride: .unknown)
        let (frP, frS) = try StateVerifier.parsePredicate(["focused_role": "AXTextField"], at: 0)
        XCTAssertEqual(StateVerifier.evaluate(frP, index: 0, raw: ["focused_role": "AXTextField"], summary: frS, source: unknownFocusSource).status, .unknown)

        let noneFocusSource = MockVerifySource(focusedOverride: .none)
        let noneRes = StateVerifier.evaluate(frP, index: 0, raw: ["focused_role": "AXTextField"], summary: frS, source: noneFocusSource)
        XCTAssertEqual(noneRes.status, .unsatisfied)
        XCTAssertEqual(noneRes.actual, .null)

        XCTAssertEqual(StateVerifier.classifyWindowOwnership(elementPid: 99, targetPid: 42, elementWindowId: 100, targetWindowId: 100, isSameAXWindow: false), false)
        XCTAssertEqual(StateVerifier.classifyWindowOwnership(elementPid: 42, targetPid: 42, elementWindowId: 200, targetWindowId: 100, isSameAXWindow: false), false)
        XCTAssertEqual(StateVerifier.classifyWindowOwnership(elementPid: 42, targetPid: 42, elementWindowId: 100, targetWindowId: 100, isSameAXWindow: false), true)
        XCTAssertEqual(StateVerifier.classifyWindowOwnership(elementPid: 42, targetPid: 42, elementWindowId: 0, targetWindowId: 100, isSameAXWindow: true), true)
        XCTAssertNil(StateVerifier.classifyWindowOwnership(elementPid: 42, targetPid: 42, elementWindowId: 0, targetWindowId: 100, isSameAXWindow: false))
    }

    func testCachedGeometryReconcileTranslationAndResize() {
        let store = SnapshotStore()
        let pid: pid_t = 77
        let winId: CGWindowID = 888

        // Initially no cached geometry
        XCTAssertEqual(
            ObserveTools.reconcileCachedGeometry(pid: pid, windowId: winId, currentFrame: CGRect(x: 100, y: 100, width: 400, height: 300), store: store),
            .none
        )

        // Seed pixel geometry at (100, 100) 400x300 (2x image 800x600) and zoom geometry at (150, 140) 100x80
        let initialPixel = PixelGeometry(frame: CGRect(x: 100, y: 100, width: 400, height: 300), imageSize: CGSize(width: 800, height: 600))
        let initialZoom = ZoomGeometry(geometry: PixelGeometry(frame: CGRect(x: 150, y: 140, width: 100, height: 80), imageSize: CGSize(width: 200, height: 160)))
        store.setPixelGeometry(pid: pid, windowId: winId, initialPixel)
        store.setZoomGeometry(pid: pid, windowId: winId, initialZoom)

        // Pure translation by (+100, +50) -> updates both cached pixel & zoom geometry in-place
        let movedFrame = CGRect(x: 200, y: 150, width: 400, height: 300)
        let movedRes = ObserveTools.reconcileCachedGeometry(pid: pid, windowId: winId, currentFrame: movedFrame, store: store)
        guard case .valid(let updatedGeom, let translated) = movedRes else {
            XCTFail("expected .valid after pure translation, got \(movedRes)")
            return
        }
        XCTAssertTrue(translated)
        XCTAssertEqual(updatedGeom.frame, movedFrame)
        XCTAssertEqual(store.pixelGeometry(pid: pid, windowId: winId)?.frame, movedFrame)
        // Observation and input now map screenshot center (400, 300) to the same new global center (400, 300)
        XCTAssertEqual(store.pixelGeometry(pid: pid, windowId: winId)?.toGlobal(400, 300), CGPoint(x: 400, y: 300))
        XCTAssertEqual(store.zoomGeometry(pid: pid, windowId: winId)?.geometry.frame, CGRect(x: 250, y: 190, width: 100, height: 80))

        // Resize -> invalidates cached window/zoom geometry and returns .resized so observation does NOT synthesize pixel coordinates
        let resizedFrame = CGRect(x: 200, y: 150, width: 600, height: 400)
        let resizedRes = ObserveTools.reconcileCachedGeometry(pid: pid, windowId: winId, currentFrame: resizedFrame, store: store)
        XCTAssertEqual(resizedRes, .resized)
        XCTAssertNil(store.pixelGeometry(pid: pid, windowId: winId))
        XCTAssertNil(store.zoomGeometry(pid: pid, windowId: winId))

        let resizedHeader = TreeFormatter.formatHeader(
            appName: "Fixture", windowTitle: "W", pid: pid, windowId: winId,
            snapshotId: "s00000001", elementCount: 5, truncated: false, truncationReason: nil,
            screenshot: nil, coordinateGeometry: nil, geometryResized: true,
            degradedReason: nil, sinceStatus: nil, query: nil
        )
        XCTAssertTrue(resizedHeader.contains("coords=points"), resizedHeader)
        XCTAssertTrue(resizedHeader.contains("window_resized"), resizedHeader)
        XCTAssertTrue(resizedHeader.contains("include_screenshot:true"), resizedHeader)
    }

    func testWalkAndTextSearchRespectDeadlineAndCancellation() throws {
        // Build a 10-node tree that counts how many nodes were actually visited
        var visited = 0
        var cancelFlag = false
        let children = (2 ... 10).map { i in
            MockTreeNode(id: i, role: "AXStaticText", value: "Item \(i)") {
                visited += 1
                if visited >= 2 { cancelFlag = true }
            }
        }
        let root = MockTreeNode(id: 1, role: "AXWindow", title: "Root", children: children) {
            visited += 1
        }

        // Cancellation stops collectSearchableTexts immediately and marks exhaustive=false
        let cancelledCollect = AXTreeWalker.collectSearchableTexts(
            root: root, maxNodes: 2000, deadlineNs: nil, isCancelled: { cancelFlag }
        )
        XCTAssertFalse(cancelledCollect.exhaustive)
        XCTAssertLessThan(visited, 10)

        // Already-expired deadline stops collectSearchableTexts before visiting any node
        visited = 0
        let pastDeadline = DispatchTime.now().uptimeNanoseconds &- 1_000_000
        let expiredCollect = AXTreeWalker.collectSearchableTexts(
            root: root, maxNodes: 2000, deadlineNs: pastDeadline, isCancelled: { false }
        )
        XCTAssertFalse(expiredCollect.exhaustive)
        XCTAssertEqual(visited, 0)

        // searchText also stops immediately on cancellation/deadline
        cancelFlag = false
        let cancelledSearch = AXTreeWalker.searchText(
            root: root, needle: "Item 10", maxNodes: 2000, deadlineNs: nil, isCancelled: { cancelFlag }
        )
        XCTAssertFalse(cancelledSearch.found)
        XCTAssertFalse(cancelledSearch.exhaustive)

        // AXTreeWalker.walk reports truncationReason="cancelled" when cancelled
        let cancelledWalk = AXTreeWalker.walk(root: root, isCancelled: { true })
        XCTAssertTrue(cancelledWalk.truncated)
        XCTAssertEqual(cancelledWalk.truncationReason, "cancelled")

        // StateVerifier.evaluateAll stops calling source once shouldStop triggers
        var readTokens: [String] = []
        let src = MockVerifySource(
            elements: [
                "s00000001:1": LiveElementState(exists: true),
                "s00000001:2": LiveElementState(exists: true),
            ],
            onReadElement: { readTokens.append($0) }
        )
        let items: [(predicate: StatePredicate, raw: JSONValue, summary: String)] = [
            (.element(token: "s00000001:1", assertion: .exists(true)), ["element_token": "s00000001:1", "exists": true], "s00000001:1 exists=true"),
            (.element(token: "s00000001:2", assertion: .exists(true)), ["element_token": "s00000001:2", "exists": true], "s00000001:2 exists=true"),
        ]
        var evalCount = 0
        let stopped = StateVerifier.evaluateAll(items, source: src) {
            defer { evalCount += 1 }
            return evalCount >= 1
        }
        XCTAssertFalse(stopped.satisfied)
        XCTAssertEqual(readTokens, ["s00000001:1"])
        XCTAssertEqual(stopped.results[0].status, .satisfied)
        XCTAssertEqual(stopped.results[1].status, .unknown)

        // AXSafeReader.boundedTimeoutSec clamps and stops cleanly
        let now: UInt64 = 10_000_000_000
        XCTAssertNil(AXSafeReader.boundedTimeoutSec(deadlineNs: now + 500_000_000, maxTimeoutSec: 0.25, nowNs: now, isCancelled: { true }))
        XCTAssertNil(AXSafeReader.boundedTimeoutSec(deadlineNs: now, maxTimeoutSec: 0.25, nowNs: now, isCancelled: { false }))
        XCTAssertEqual(AXSafeReader.boundedTimeoutSec(deadlineNs: now + 100_000_000, maxTimeoutSec: 0.25, nowNs: now, isCancelled: { false })!, 0.1, accuracy: 0.001)
        XCTAssertEqual(AXSafeReader.boundedTimeoutSec(deadlineNs: now + 5_000_000, maxTimeoutSec: 0.25, nowNs: now, isCancelled: { false })!, AXSafeReader.minMessagingTimeoutSec, accuracy: 0.001)
        XCTAssertEqual(AXSafeReader.boundedTimeoutSec(deadlineNs: nil, maxTimeoutSec: 0.25, nowNs: now, isCancelled: { false })!, 0.25, accuracy: 0.001)
    }

    func testSinceDiffReindexedOnlyAndTooManyChangesFallback() {
        let params = SnapshotParams(query: "greet", maxElements: 250, maxDepth: 25)
        let winFrame = CGRect(x: 0, y: 0, width: 640, height: 560)

        // Trigger from review #19: query-filtered tree has identical signatures & attributes,
        // but DFS indices shifted because an unmatched sibling was inserted before them.
        let baseElements = [
            makeElement(index: 0, role: "AXWindow", label: "Fixture", depth: 0, parentIndex: nil, signature: "AXWindow|Fixture|#0"),
            makeElement(index: 2, role: "AXButton", label: "Greet", signature: "AXWindow|Fixture|#0/AXButton|Greet|#0"),
            makeElement(index: 3, role: "AXStaticText", label: "Greeting", value: "Waiting", signature: "AXWindow|Fixture|#0/AXStaticText|Greeting|#0"),
        ]
        let shiftedElements = [
            makeElement(index: 0, role: "AXWindow", label: "Fixture", depth: 0, parentIndex: nil, signature: "AXWindow|Fixture|#0"),
            makeElement(index: 3, role: "AXButton", label: "Greet", signature: "AXWindow|Fixture|#0/AXButton|Greet|#0"),
            makeElement(index: 4, role: "AXStaticText", label: "Greeting", value: "Waiting", signature: "AXWindow|Fixture|#0/AXStaticText|Greeting|#0"),
        ]
        let snap1 = WindowSnapshot(id: "s00000001", pid: 100, windowId: 200, params: params, elements: baseElements, appName: "Fixture", windowTitle: "Fixture", windowFrame: winFrame)
        let snap2 = WindowSnapshot(id: "s00000002", pid: 100, windowId: 200, params: params, elements: shiftedElements, appName: "Fixture", windowTitle: "Fixture", windowFrame: winFrame)

        let diff = SnapshotDiff.compute(base: snap1, current: snap2)
        XCTAssertTrue(diff.added.isEmpty)
        XCTAssertTrue(diff.changed.isEmpty)
        XCTAssertTrue(diff.removed.isEmpty)
        XCTAssertEqual(diff.reindexed.count, 2)
        XCTAssertTrue(diff.hasChanges, "reindexed-only diff must report hasChanges=true")
        XCTAssertFalse(SnapshotDiff.shouldFallbackToFull(diff, currentElementCount: shiftedElements.count))

        let diffText = TreeFormatter.formatDiff(diff, geometry: nil)
        XCTAssertFalse(diffText.contains("no change"), diffText)
        XCTAssertEqual(diffText, "reindexed: 2->3, 3->4")

        // When too many elements reindex (> maxInlineReindexed), shouldFallbackToFull returns true
        let manyBase = [makeElement(index: 0, role: "AXWindow", label: "W", depth: 0, parentIndex: nil, signature: "AXWindow|W|#0")]
            + (1 ... 25).map { i in
                makeElement(index: i, role: "AXButton", label: "B\(i)", signature: "AXWindow|W|#0/AXButton|B\(i)|#0")
            }
        let manyShifted = [makeElement(index: 0, role: "AXWindow", label: "W", depth: 0, parentIndex: nil, signature: "AXWindow|W|#0")]
            + (1 ... 25).map { i in
                makeElement(index: i + 1, role: "AXButton", label: "B\(i)", signature: "AXWindow|W|#0/AXButton|B\(i)|#0")
            }
        let bigSnap1 = WindowSnapshot(id: "s00000010", pid: 100, windowId: 200, params: params, elements: manyBase, appName: "Fixture", windowTitle: "W", windowFrame: winFrame)
        let bigSnap2 = WindowSnapshot(id: "s00000011", pid: 100, windowId: 200, params: params, elements: manyShifted, appName: "Fixture", windowTitle: "W", windowFrame: winFrame)
        let bigDiff = SnapshotDiff.compute(base: bigSnap1, current: bigSnap2)
        XCTAssertEqual(bigDiff.reindexed.count, 25)
        XCTAssertTrue(bigDiff.hasChanges)
        XCTAssertTrue(SnapshotDiff.shouldFallbackToFull(bigDiff, currentElementCount: manyShifted.count))
        // Direct formatDiff also emits full mapping without truncating
        let bigText = TreeFormatter.formatDiff(bigDiff, geometry: nil)
        XCTAssertTrue(bigText.contains("25->26"), bigText)
        XCTAssertFalse(bigText.contains("more)"), bigText)
    }

    // MARK: 8. PR #34 Review Fixes (#9, #10, #11, #12, #18, #23, #24)

    func testScreenshotIdBindingMultiClientIsolationEvictionAndValidation() throws {
        let store = SnapshotStore(maxScreenshotsPerScope: 3, maxScreenshotsTotal: 5)
        let bounds = CGRect(x: 100, y: 100, width: 1000, height: 600)
        let t0 = Date(timeIntervalSince1970: 1_700_000_000)

        // Client A observes at 1000x600 (1.0 px/pt); Client B later observes same window at 500x300 (0.5 px/pt).
        let geomA = PixelGeometry(frame: bounds, imageSize: CGSize(width: 1000, height: 600))
        let geomB = PixelGeometry(frame: bounds, imageSize: CGSize(width: 500, height: 300))
        let idA = store.registerWindowScreenshot(pid: 42, windowId: 100, geometry: geomA, createdAt: t0)
        let idB = store.registerWindowScreenshot(pid: 42, windowId: 100, geometry: geomB, createdAt: t0.addingTimeInterval(1))
        XCTAssertNotEqual(idA, idB)

        // Client A passing idA maps x=400 through A's 1000px geometry -> global x=500 (NOT 900!).
        let resolvedA = try store.resolvePixelGeometry(
            screenshotId: idA,
            pid: 42,
            windowId: 100,
            currentBounds: bounds,
            fromZoom: false,
            explicitFromZoom: nil,
            now: t0.addingTimeInterval(2),
            translate: InputTarget.translated
        )
        XCTAssertEqual(resolvedA.toGlobal(400, 200).x, 500, accuracy: 0.001)
        XCTAssertEqual(resolvedA.toGlobal(400, 200).y, 300, accuracy: 0.001)

        // Pure window translation (+50, -20) keeps idA valid and shifts global point accordingly.
        let movedBounds = bounds.offsetBy(dx: 50, dy: -20)
        let movedA = try store.resolvePixelGeometry(
            screenshotId: idA,
            pid: 42,
            windowId: 100,
            currentBounds: movedBounds,
            fromZoom: false,
            explicitFromZoom: nil,
            now: t0.addingTimeInterval(2),
            translate: InputTarget.translated
        )
        XCTAssertEqual(movedA.toGlobal(400, 200).x, 550, accuracy: 0.001)
        XCTAssertEqual(movedA.toGlobal(400, 200).y, 280, accuracy: 0.001)

        // Legacy call without screenshot_id uses latest geometry (idB: 500x300 -> x=400 maps to 100 + 800 = 900).
        let legacy = try store.resolvePixelGeometry(
            screenshotId: nil,
            pid: 42,
            windowId: 100,
            currentBounds: bounds,
            fromZoom: false,
            now: t0.addingTimeInterval(2),
            translate: InputTarget.translated
        )
        XCTAssertEqual(legacy.toGlobal(400, 200).x, 900, accuracy: 0.001)

        // Zoom screenshot_id works with from_zoom omitted OR true, and rejects explicit from_zoom:false.
        let zoomGeom = ZoomGeometry(
            geometry: PixelGeometry(frame: CGRect(x: 200, y: 150, width: 200, height: 100), imageSize: CGSize(width: 400, height: 200)),
            windowFrame: bounds,
            createdAt: t0.addingTimeInterval(2)
        )
        let idZoom = store.registerZoomScreenshot(pid: 42, windowId: 100, zoom: zoomGeom)
        let resolvedZoomImplicit = try store.resolvePixelGeometry(
            screenshotId: idZoom,
            pid: 42,
            windowId: 100,
            currentBounds: bounds,
            fromZoom: false,
            explicitFromZoom: nil,
            now: t0.addingTimeInterval(3),
            translate: InputTarget.translated
        )
        XCTAssertEqual(resolvedZoomImplicit.toGlobal(200, 100), CGPoint(x: 300, y: 200))
        XCTAssertThrowsError(try store.resolvePixelGeometry(
            screenshotId: idZoom,
            pid: 42,
            windowId: 100,
            currentBounds: bounds,
            fromZoom: false,
            explicitFromZoom: false,
            now: t0.addingTimeInterval(3),
            translate: InputTarget.translated
        )) { err in
            XCTAssertEqual((err as? ToolError)?.code, "invalid_arguments")
        }
        // Full window screenshot_id with explicit from_zoom:true is rejected.
        XCTAssertThrowsError(try store.resolvePixelGeometry(
            screenshotId: idA,
            pid: 42,
            windowId: 100,
            currentBounds: bounds,
            fromZoom: true,
            explicitFromZoom: true,
            now: t0.addingTimeInterval(3),
            translate: InputTarget.translated
        )) { err in
            XCTAssertEqual((err as? ToolError)?.code, "invalid_arguments")
        }

        // Unknown, wrong pid/window, and TTL-expired screenshot_id throw invalid_arguments.
        XCTAssertThrowsError(try store.resolvePixelGeometry(
            screenshotId: "imgdeadbeef",
            pid: 42,
            windowId: 100,
            currentBounds: bounds,
            fromZoom: false,
            now: t0.addingTimeInterval(3),
            translate: InputTarget.translated
        )) { err in
            XCTAssertEqual((err as? ToolError)?.code, "invalid_arguments")
        }
        XCTAssertThrowsError(try store.resolvePixelGeometry(
            screenshotId: idA,
            pid: 42,
            windowId: 999,
            currentBounds: bounds,
            fromZoom: false,
            now: t0.addingTimeInterval(3),
            translate: InputTarget.translated
        )) { err in
            XCTAssertEqual((err as? ToolError)?.code, "invalid_arguments")
        }
        XCTAssertThrowsError(try store.resolvePixelGeometry(
            screenshotId: idA,
            pid: 42,
            windowId: 100,
            currentBounds: bounds,
            fromZoom: false,
            maxAge: 60,
            now: t0.addingTimeInterval(120),
            translate: InputTarget.translated
        )) { err in
            XCTAssertEqual((err as? ToolError)?.code, "invalid_arguments")
        }

        // Per-scope bounded eviction (cap=3): 4th window screenshot on (42, 100) evicts idA.
        let idC = store.registerWindowScreenshot(pid: 42, windowId: 100, geometry: geomA, createdAt: t0.addingTimeInterval(4))
        let idD = store.registerWindowScreenshot(pid: 42, windowId: 100, geometry: geomB, createdAt: t0.addingTimeInterval(5))
        XCTAssertNil(store.screenshot(id: idA))
        XCTAssertNotNil(store.screenshot(id: idB))
        XCTAssertNotNil(store.screenshot(id: idC))
        XCTAssertNotNil(store.screenshot(id: idD))

        // Global cap=5 eviction across other windows/desktops evicts oldest entries.
        let idOther1 = store.registerWindowScreenshot(pid: 77, windowId: 201, geometry: geomA, createdAt: t0.addingTimeInterval(6))
        let idDesk = store.registerDesktopScreenshot(displayId: 1, geometry: geomA, createdAt: t0.addingTimeInterval(7))
        XCTAssertNil(store.screenshot(id: idB))
        XCTAssertNotNil(store.screenshot(id: idOther1))
        XCTAssertNotNil(store.screenshot(id: idDesk))

        // Desktop screenshot_id resolves for matching display and rejects wrong display / window scope.
        let deskResolved = try store.resolveDesktopPixelGeometry(
            screenshotId: idDesk,
            displayId: 1,
            fallback: nil,
            now: t0.addingTimeInterval(10)
        )
        XCTAssertEqual(deskResolved, geomA)
        XCTAssertThrowsError(try store.resolveDesktopPixelGeometry(
            screenshotId: idDesk,
            displayId: 2,
            fallback: nil,
            now: t0.addingTimeInterval(10)
        )) { err in
            XCTAssertEqual((err as? ToolError)?.code, "invalid_arguments")
        }
        XCTAssertThrowsError(try store.resolveDesktopPixelGeometry(
            screenshotId: idOther1,
            displayId: 1,
            fallback: nil,
            now: t0.addingTimeInterval(10)
        )) { err in
            XCTAssertEqual((err as? ToolError)?.code, "invalid_arguments")
        }
    }

    func testDefaultScreenshotGeometryExpirationEvictionInvalidationAndPidReuse() throws {
        let store = SnapshotStore(maxScreenshotsPerScope: 4, maxScreenshotsTotal: 2)
        let bounds = CGRect(x: 100, y: 100, width: 800, height: 600)
        let t0 = Date(timeIntervalSince1970: 1_700_000_000)
        let geom1 = PixelGeometry(frame: bounds, imageSize: CGSize(width: 800, height: 600))
        let zoom1 = ZoomGeometry(
            geometry: PixelGeometry(frame: CGRect(x: 120, y: 120, width: 200, height: 150), imageSize: CGSize(width: 400, height: 300)),
            windowFrame: bounds,
            createdAt: t0
        )

        // Omitted screenshotId resolves while fresh, and in-place translation update preserves createdAt (does not extend TTL).
        let winId = store.registerWindowScreenshot(pid: 10, windowId: 100, geometry: geom1, createdAt: t0)
        let zoomId = store.registerZoomScreenshot(pid: 10, windowId: 100, zoom: zoom1)
        let movedBounds = bounds.offsetBy(dx: 20, dy: 10)
        let movedGeom = PixelGeometry(frame: movedBounds, imageSize: geom1.imageSize)
        store.setPixelGeometry(pid: 10, windowId: 100, movedGeom)
        let movedZoom = ZoomGeometry(
            geometry: PixelGeometry(frame: zoom1.geometry.frame.offsetBy(dx: 20, dy: 10), imageSize: zoom1.geometry.imageSize),
            windowFrame: movedBounds,
            createdAt: t0.addingTimeInterval(50)
        )
        store.setZoomGeometry(pid: 10, windowId: 100, movedZoom)
        XCTAssertEqual(store.screenshot(id: winId)?.createdAt, t0)
        XCTAssertEqual(store.screenshot(id: zoomId)?.createdAt, t0)

        let freshWin = try store.resolvePixelGeometry(
            screenshotId: nil,
            pid: 10,
            windowId: 100,
            currentBounds: movedBounds,
            fromZoom: false,
            maxAge: 60,
            now: t0.addingTimeInterval(10),
            translate: InputTarget.translated
        )
        XCTAssertEqual(freshWin, movedGeom)

        let freshZoom = try store.resolvePixelGeometry(
            screenshotId: nil,
            pid: 10,
            windowId: 100,
            currentBounds: movedBounds,
            fromZoom: true,
            maxAge: 60,
            now: t0.addingTimeInterval(55),
            translate: InputTarget.translated
        )
        XCTAssertEqual(freshZoom, movedZoom.geometry)

        // Expired omitted screenshotId throws no_screenshot_geometry and clears the default ID.
        XCTAssertThrowsError(try store.resolvePixelGeometry(
            screenshotId: nil,
            pid: 10,
            windowId: 100,
            currentBounds: movedBounds,
            fromZoom: false,
            maxAge: 60,
            now: t0.addingTimeInterval(61),
            translate: InputTarget.translated
        )) { err in
            let toolErr = err as? ToolError
            XCTAssertEqual(toolErr?.code, "no_screenshot_geometry")
            XCTAssertTrue(toolErr?.message.lowercased().contains("expired") == true, "\(String(describing: toolErr))")
        }
        XCTAssertNil(store.pixelGeometry(pid: 10, windowId: 100, maxAge: 60, now: t0.addingTimeInterval(10)))

        XCTAssertThrowsError(try store.resolvePixelGeometry(
            screenshotId: nil,
            pid: 10,
            windowId: 100,
            currentBounds: movedBounds,
            fromZoom: true,
            maxAge: 60,
            now: t0.addingTimeInterval(61),
            translate: InputTarget.translated
        )) { err in
            let toolErr = err as? ToolError
            XCTAssertEqual(toolErr?.code, "no_screenshot_geometry")
            XCTAssertTrue(toolErr?.message.lowercased().contains("expired") == true, "\(String(describing: toolErr))")
        }
        XCTAssertNil(store.zoomGeometry(pid: 10, windowId: 100, maxAge: 60, now: t0.addingTimeInterval(10)))

        // Bounded eviction (maxScreenshotsTotal = 2) clears default references for evicted entries.
        store.reset()
        let evictA = store.registerWindowScreenshot(pid: 10, windowId: 101, geometry: geom1, createdAt: t0)
        _ = store.registerWindowScreenshot(pid: 10, windowId: 102, geometry: geom1, createdAt: t0.addingTimeInterval(1))
        _ = store.registerWindowScreenshot(pid: 10, windowId: 103, geometry: geom1, createdAt: t0.addingTimeInterval(2))
        XCTAssertNil(store.screenshot(id: evictA))
        XCTAssertNil(store.pixelGeometry(pid: 10, windowId: 101, maxAge: 600, now: t0.addingTimeInterval(3)))
        XCTAssertThrowsError(try store.resolvePixelGeometry(
            screenshotId: nil,
            pid: 10,
            windowId: 101,
            currentBounds: bounds,
            fromZoom: false,
            now: t0.addingTimeInterval(3),
            translate: InputTarget.translated
        )) { err in
            XCTAssertEqual((err as? ToolError)?.code, "no_screenshot_geometry")
        }

        // invalidateWindowGeometry clears selectively by flag and across pids when pid == nil.
        let wideStore = SnapshotStore(maxScreenshotsPerScope: 4, maxScreenshotsTotal: 16)
        _ = wideStore.registerWindowScreenshot(pid: 11, windowId: 200, geometry: geom1)
        _ = wideStore.registerZoomScreenshot(pid: 11, windowId: 200, zoom: ZoomGeometry(geometry: zoom1.geometry, windowFrame: bounds))
        _ = wideStore.registerWindowScreenshot(pid: 11, windowId: 201, geometry: geom1)
        wideStore.invalidateWindowGeometry(pid: 11, windowId: 200, includeWindow: false, includeZoom: true)
        XCTAssertNotNil(wideStore.pixelGeometry(pid: 11, windowId: 200))
        XCTAssertNil(wideStore.zoomGeometry(pid: 11, windowId: 200))
        wideStore.invalidateWindowGeometry(pid: nil, windowId: 200, includeWindow: true, includeZoom: true)
        XCTAssertNil(wideStore.pixelGeometry(pid: 11, windowId: 200))
        XCTAssertNotNil(wideStore.pixelGeometry(pid: 11, windowId: 201))

        // recordCapturedGeometry on resize invalidates zoom geometry while keeping the new window geometry.
        _ = wideStore.registerWindowScreenshot(pid: 12, windowId: 202, geometry: geom1)
        _ = wideStore.registerZoomScreenshot(pid: 12, windowId: 202, zoom: ZoomGeometry(geometry: zoom1.geometry, windowFrame: bounds))
        let resizedGeom = PixelGeometry(frame: CGRect(x: 100, y: 100, width: 1000, height: 700), imageSize: CGSize(width: 1000, height: 700))
        _ = ObserveTools.recordCapturedGeometry(pid: 12, windowId: 202, geometry: resizedGeom, store: wideStore)
        XCTAssertEqual(wideStore.pixelGeometry(pid: 12, windowId: 202), resizedGeom)
        XCTAssertNil(wideStore.zoomGeometry(pid: 12, windowId: 202))

        // Window ID reuse by a different PID clears old PID's default IDs and stale records for that windowId only.
        let oldWinId = wideStore.registerWindowScreenshot(pid: 20, windowId: 300, geometry: geom1)
        let oldZoomId = wideStore.registerZoomScreenshot(pid: 20, windowId: 300, zoom: ZoomGeometry(geometry: zoom1.geometry, windowFrame: bounds))
        let otherWinId = wideStore.registerWindowScreenshot(pid: 20, windowId: 301, geometry: geom1)
        let newWinId = wideStore.registerWindowScreenshot(pid: 21, windowId: 300, geometry: resizedGeom)
        XCTAssertNil(wideStore.pixelGeometry(pid: 20, windowId: 300))
        XCTAssertNil(wideStore.zoomGeometry(pid: 20, windowId: 300))
        XCTAssertNil(wideStore.screenshot(id: oldWinId))
        XCTAssertNil(wideStore.screenshot(id: oldZoomId))
        XCTAssertEqual(wideStore.pixelGeometry(pid: 21, windowId: 300), resizedGeom)
        XCTAssertEqual(wideStore.screenshot(id: newWinId)?.geometry, resizedGeom)
        XCTAssertEqual(wideStore.pixelGeometry(pid: 20, windowId: 301), geom1)
        XCTAssertEqual(wideStore.screenshot(id: otherWinId)?.geometry, geom1)
    }

    func testFrameCaptureDoesNotOverwriteSnapshotStoreGeometry() async throws {
        func expectErrorCode(
            _ expected: String,
            file: StaticString = #filePath,
            line: UInt = #line,
            _ op: () async throws -> JSONValue
        ) async {
            do {
                _ = try await op()
                XCTFail("expected ToolError(\(expected)), succeeded instead", file: file, line: line)
            } catch let err as ToolError {
                XCTAssertEqual(err.code, expected, "unexpected error: \(err)", file: file, line: line)
            } catch {
                XCTFail("expected ToolError(\(expected)), got \(error)", file: file, line: line)
            }
        }

        let store = SnapshotStore.shared
        store.reset()
        defer { store.reset() }

        let bounds = CGRect(x: 100, y: 100, width: 800, height: 600)
        let inputGeom = PixelGeometry(frame: bounds, imageSize: CGSize(width: 800, height: 600))
        let inputId = store.registerWindowScreenshot(pid: 55, windowId: 555, geometry: inputGeom)
        let desktopGeom = PixelGeometry(frame: CGRect(x: 0, y: 0, width: 1440, height: 900), imageSize: CGSize(width: 1440, height: 900))
        let deskId = store.registerDesktopScreenshot(displayId: 1, geometry: desktopGeom)

        let previewImage = CapturedImage(
            jpeg: Data([0xFF, 0xD8, 0x01, 0x02]),
            width: 320,
            height: 240,
            nativeWidth: 1600,
            nativeHeight: 1200,
            scaleFactor: 2.0,
            geometry: PixelGeometry(frame: bounds, imageSize: CGSize(width: 320, height: 240))
        )
        let winInfo = WindowInfo(
            pid: 55, windowId: 555, appName: "Demo", title: "Main",
            bounds: bounds, layer: 0, isOnScreen: true, zIndex: 1, alpha: 1
        )

        let resWin = try await FrameCapture.capture(
            ToolArgs(["pid": 55, "window_id": 555]),
            assertNotSelf: { _ in },
            isScreenLocked: { false },
            findWindow: { $0 == 555 ? winInfo : nil },
            isMinimized: { _ in false },
            captureWindow: { _, _, _, _ in previewImage }
        )
        XCTAssertEqual(resWin["width"]?.intValue, 320)
        XCTAssertEqual(store.pixelGeometry(pid: 55, windowId: 555), inputGeom)
        XCTAssertEqual(store.screenshot(id: inputId)?.geometry, inputGeom)

        // Internal display helper remains isolated from capture(_:) and leaves desktop geometry untouched.
        let resDesk = try await FrameCapture.captureDisplayFrame(
            displayId: 1,
            isScreenLocked: { false },
            captureDisplay: { _, _, _ in (previewImage, desktopGeom.frame) }
        )
        XCTAssertEqual(resDesk["width"]?.intValue, 320)
        XCTAssertEqual(store.desktopGeometry()?.geometry, desktopGeom)
        XCTAssertEqual(store.screenshot(id: deskId)?.geometry, desktopGeom)

        // display_id and missing / non-positive / overflow pid or window_id are rejected.
        let invalidArgs: [[String: JSONValue]] = [
            [:],
            ["display_id": 1],
            ["pid": 55, "window_id": 555, "display_id": 1],
            ["window_id": 555],
            ["pid": 55],
            ["pid": 0, "window_id": 555],
            ["pid": -1, "window_id": 555],
            ["pid": 2_147_483_648, "window_id": 555],
            ["pid": 55, "window_id": 0],
            ["pid": 55, "window_id": -1],
            ["pid": 55, "window_id": 4_294_967_296],
            ["pid": 55, "window_id": 555, "max_dimension": 1.5],
        ]
        for raw in invalidArgs {
            await expectErrorCode("invalid_arguments") {
                try await FrameCapture.capture(
                    ToolArgs(raw),
                    assertNotSelf: { _ in XCTFail("assertNotSelf should not run for invalid args \(raw)") },
                    isScreenLocked: { false },
                    findWindow: { _ in XCTFail("findWindow should not run for invalid args \(raw)"); return nil },
                    isMinimized: { _ in false },
                    captureWindow: { _, _, _, _ in XCTFail("captureWindow should not run for invalid args \(raw)"); return previewImage }
                )
            }
        }

        // assertNotSelf rejects requested pid before findWindow, and returned window.pid before captureWindow.
        await expectErrorCode("self_target") {
            try await FrameCapture.capture(
                ToolArgs(["pid": 99, "window_id": 555]),
                assertNotSelf: { pid in if pid == 99 { throw ToolError("self_target", "protected") } },
                isScreenLocked: { false },
                findWindow: { _ in XCTFail("findWindow should not run when requested pid is self"); return winInfo },
                isMinimized: { _ in false },
                captureWindow: { _, _, _, _ in previewImage }
            )
        }
        await expectErrorCode("self_target") {
            let protectedWin = WindowInfo(
                pid: 99, windowId: 555, appName: "NexBot", title: "Host",
                bounds: bounds, layer: 0, isOnScreen: true, zIndex: 1, alpha: 1
            )
            return try await FrameCapture.capture(
                ToolArgs(["pid": 55, "window_id": 555]),
                assertNotSelf: { pid in if pid == 99 { throw ToolError("self_target", "protected") } },
                isScreenLocked: { false },
                findWindow: { _ in protectedWin },
                isMinimized: { _ in false },
                captureWindow: { _, _, _, _ in XCTFail("captureWindow should not run for protected owner pid"); return previewImage }
            )
        }

        // Off-screen and minimized windows fail with window_not_visible before captureWindow.
        await expectErrorCode("window_not_visible") {
            let hiddenWin = WindowInfo(
                pid: 55, windowId: 555, appName: "Demo", title: "Hidden",
                bounds: bounds, layer: 0, isOnScreen: false, zIndex: 1, alpha: 1
            )
            return try await FrameCapture.capture(
                ToolArgs(["pid": 55, "window_id": 555]),
                assertNotSelf: { _ in },
                isScreenLocked: { false },
                findWindow: { _ in hiddenWin },
                isMinimized: { _ in false },
                captureWindow: { _, _, _, _ in XCTFail("captureWindow should not run when off-screen"); return previewImage }
            )
        }
        await expectErrorCode("window_not_visible") {
            try await FrameCapture.capture(
                ToolArgs(["pid": 55, "window_id": 555]),
                assertNotSelf: { _ in },
                isScreenLocked: { false },
                findWindow: { _ in winInfo },
                isMinimized: { _ in true },
                captureWindow: { _, _, _, _ in XCTFail("captureWindow should not run when minimized"); return previewImage }
            )
        }

        // Post-capture revalidation: screen lock, PID change, window disappearance, visibility loss, empty output.
        var locked = false
        await expectErrorCode("screen_locked") {
            try await FrameCapture.capture(
                ToolArgs(["pid": 55, "window_id": 555]),
                assertNotSelf: { _ in },
                isScreenLocked: { locked },
                findWindow: { _ in winInfo },
                isMinimized: { _ in false },
                captureWindow: { _, _, _, _ in locked = true; return previewImage }
            )
        }

        var currentWin: WindowInfo? = winInfo
        await expectErrorCode("window_owner_pid_mismatch") {
            try await FrameCapture.capture(
                ToolArgs(["pid": 55, "window_id": 555]),
                assertNotSelf: { _ in },
                isScreenLocked: { false },
                findWindow: { _ in currentWin },
                isMinimized: { _ in false },
                captureWindow: { _, _, _, _ in
                    currentWin = WindowInfo(
                        pid: 77, windowId: 555, appName: "Other", title: "Reused",
                        bounds: bounds, layer: 0, isOnScreen: true, zIndex: 1, alpha: 1
                    )
                    return previewImage
                }
            )
        }

        currentWin = winInfo
        await expectErrorCode("window_not_found") {
            try await FrameCapture.capture(
                ToolArgs(["pid": 55, "window_id": 555]),
                assertNotSelf: { _ in },
                isScreenLocked: { false },
                findWindow: { _ in currentWin },
                isMinimized: { _ in false },
                captureWindow: { _, _, _, _ in currentWin = nil; return previewImage }
            )
        }

        var minimizedAfter = false
        await expectErrorCode("window_not_visible") {
            try await FrameCapture.capture(
                ToolArgs(["pid": 55, "window_id": 555]),
                assertNotSelf: { _ in },
                isScreenLocked: { false },
                findWindow: { _ in winInfo },
                isMinimized: { _ in minimizedAfter },
                captureWindow: { _, _, _, _ in minimizedAfter = true; return previewImage }
            )
        }

        await expectErrorCode("encoding_failed") {
            let emptyImage = CapturedImage(
                jpeg: Data(),
                width: 320, height: 240, nativeWidth: 320, nativeHeight: 240, scaleFactor: 1.0,
                geometry: previewImage.geometry
            )
            return try await FrameCapture.capture(
                ToolArgs(["pid": 55, "window_id": 555]),
                assertNotSelf: { _ in },
                isScreenLocked: { false },
                findWindow: { _ in winInfo },
                isMinimized: { _ in false },
                captureWindow: { _, _, _, _ in emptyImage }
            )
        }

        // captureWindow error codes propagate intact without collapsing into window_not_visible.
        for code in ["timeout", "capture_failed", "permission_denied", "encoding_failed", "user_aborted"] {
            await expectErrorCode(code) {
                try await FrameCapture.capture(
                    ToolArgs(["pid": 55, "window_id": 555]),
                    assertNotSelf: { _ in },
                    isScreenLocked: { false },
                    findWindow: { _ in winInfo },
                    isMinimized: { _ in false },
                    captureWindow: { _, _, _, _ in throw ToolError(code, "simulated \(code)") }
                )
            }
        }
    }

    func testTreeFormatterSafeWithHugeAndNonFiniteCoordinates() throws {
        let hugeEl = makeElement(
            index: 1,
            role: "AXButton",
            label: "Huge",
            frame: CGRect(x: 1e30, y: -1e30, width: 1e30, height: 1e30),
            signature: "AXWindow|W|#0/AXButton|Huge|#0"
        )
        let hugeRow = TreeFormatter.formatRow(hugeEl, geometry: nil)
        XCTAssertTrue(hugeRow.contains("[1] AXButton \"Huge\""), hugeRow)
        let hugeJSON = TreeFormatter.elementsJSON([hugeEl], snapshotId: "s00000001", geometry: nil)
        XCTAssertNoThrow(try JSONValue.parse(hugeJSON.serialized()))

        let nanEl = makeElement(
            index: 2,
            role: "AXButton",
            label: "NaN",
            frame: CGRect(x: Double.nan, y: Double.infinity, width: 100, height: 100),
            signature: "AXWindow|W|#0/AXButton|NaN|#0"
        )
        let nanRow = TreeFormatter.formatRow(nanEl, geometry: nil)
        XCTAssertFalse(nanRow.contains("@"), "non-finite frame must be omitted safely: \(nanRow)")
        let nanJSON = TreeFormatter.elementsJSON([nanEl], snapshotId: "s00000001", geometry: nil)
        XCTAssertNoThrow(try JSONValue.parse(nanJSON.serialized()))

        let hugeWin = WindowInfo(
            pid: 10, windowId: 20, appName: "App", title: "Big",
            bounds: CGRect(x: 1e30, y: -1e30, width: 1e30, height: Double.infinity),
            layer: 0, isOnScreen: true, zIndex: 1, alpha: 1
        )
        let line = TreeFormatter.formatWindowLine(hugeWin)
        XCTAssertTrue(line.contains("10 20 App \"Big\""), line)
    }

    func testVerifyStateDynamicSecureFieldNeverEchoesExpectedValueOnTimeoutOrReadFailure() async throws {
        let secret1 = "UltraSecretPassword#1"
        let secret2 = "SecretSubstring#2"
        let rawList: [JSONValue] = [
            ["element_token": "s00000001:5", "value_equals": .string(secret1)],
            ["element_token": "s00000001:5", "value_contains": .string(secret2)],
        ]
        var items = try rawList.enumerated().map { idx, raw -> (predicate: StatePredicate, raw: JSONValue, summary: String) in
            let (p, s) = try StateVerifier.parsePredicate(raw, at: idx)
            return (p, raw, s)
        }
        var knownSecure: Set<String> = []

        // Round 1: element dynamically reports isSecure=true.
        let secureSource = MockVerifySource(elements: [
            "s00000001:5": LiveElementState(exists: true, isSecure: true, enabled: true, value: nil),
        ])
        let round1 = StateVerifier.evaluateAll(updating: &items, knownSecureTokens: &knownSecure, source: secureSource)
        XCTAssertFalse(round1.satisfied)
        XCTAssertTrue(knownSecure.contains("s00000001:5"))

        // Round 2: timeout triggers shouldStop() BEFORE reading element.
        let round2Timeout = StateVerifier.evaluateAll(updating: &items, knownSecureTokens: &knownSecure, source: secureSource) { true }
        let timeoutText = StateVerifier.formatText(satisfied: round2Timeout.satisfied, results: round2Timeout.results)
        let timeoutJSON = JSONValue.array(round2Timeout.results.map(\.json)).serialized()
        XCTAssertFalse(timeoutText.contains(secret1), timeoutText)
        XCTAssertFalse(timeoutText.contains(secret2), timeoutText)
        XCTAssertFalse(timeoutJSON.contains(secret1), timeoutJSON)
        XCTAssertFalse(timeoutJSON.contains(secret2), timeoutJSON)
        XCTAssertTrue(timeoutText.contains("<redacted>"), timeoutText)

        // Round 3: AX read fails (source returns nil) -> still redacted, never echoes expected value.
        let failingSource = MockVerifySource(elements: [:])
        let round3Fail = StateVerifier.evaluateAll(updating: &items, knownSecureTokens: &knownSecure, source: failingSource)
        let failText = StateVerifier.formatText(satisfied: round3Fail.satisfied, results: round3Fail.results)
        let failJSON = JSONValue.array(round3Fail.results.map(\.json)).serialized()
        XCTAssertFalse(failText.contains(secret1), failText)
        XCTAssertFalse(failText.contains(secret2), failText)
        XCTAssertFalse(failJSON.contains(secret1), failJSON)
        XCTAssertFalse(failJSON.contains(secret2), failJSON)

        // End-to-end evaluatePolling: round 1 observes dynamic secure field, round 2 hits deadline timeout.
        let freshItems = try rawList.enumerated().map { idx, raw -> (predicate: StatePredicate, raw: JSONValue, summary: String) in
            let (p, s) = try StateVerifier.parsePredicate(raw, at: idx)
            return (p, raw, s)
        }
        var fakeClockNs: UInt64 = 1_000_000_000
        var tick = 0
        let pollResult = try await StateVerifier.evaluatePolling(
            freshItems,
            timeoutMs: 200,
            pollIntervalNs: 150_000_000,
            makeSource: { _ in
                tick += 1
                if tick == 1 {
                    return secureSource
                }
                return failingSource
            },
            nowNs: { fakeClockNs },
            isCancelled: { false },
            sleep: { ns in fakeClockNs &+= ns + 100_000_000 } // push past deadline so tick 2 hits shouldStop()
        )
        XCTAssertFalse(pollResult.satisfied)
        let pollText = StateVerifier.formatText(satisfied: pollResult.satisfied, results: pollResult.results)
        let pollJSON = JSONValue.array(pollResult.results.map(\.json)).serialized()
        XCTAssertFalse(pollText.contains(secret1), pollText)
        XCTAssertFalse(pollText.contains(secret2), pollText)
        XCTAssertFalse(pollJSON.contains(secret1), pollJSON)
        XCTAssertFalse(pollJSON.contains(secret2), pollJSON)
        XCTAssertTrue(pollText.contains("<redacted>"), pollText)

        // Uncertain secure status (subrole read error) also redacts expected value instead of echoing it.
        let uncertainState = StateVerifier.buildLiveElementState(
            snapshotIsSecure: false,
            role: .value("AXTextField"),
            subrole: .missing(.failure),
            enabled: .value(true),
            directFocused: .value(false),
            appFocusedMatches: nil,
            selected: .missing(.noValue),
            value: nil
        )
        XCTAssertEqual(uncertainState?.secureUncertain, true)
        let uncertainSource = MockVerifySource(elements: ["s00000001:5": uncertainState!])
        let (uPred, uSummary) = try StateVerifier.parsePredicate(rawList[0], at: 0)
        let uEval = StateVerifier.evaluate(uPred, index: 0, raw: rawList[0], summary: uSummary, source: uncertainSource)
        XCTAssertEqual(uEval.status, .unknown)
        XCTAssertFalse(uEval.summary.contains(secret1), uEval.summary)
        XCTAssertFalse(uEval.json.serialized().contains(secret1))
    }

    func testCancelledObservationPublishesNoSnapshotOrScreenshotGeometry() {
        let store = SnapshotStore()
        let params = SnapshotParams(query: nil, maxElements: 250, maxDepth: 25)
        let bounds = CGRect(x: 10, y: 20, width: 600, height: 400)
        let winInfo = WindowInfo(
            pid: 88, windowId: 888, appName: "Demo", title: "Main",
            bounds: bounds, layer: 0, isOnScreen: true, zIndex: 1, alpha: 1
        )
        let origEl = makeElement(index: 0, role: "AXWindow", label: "Main", depth: 0, parentIndex: nil, signature: "AXWindow|Main|#0")
        let origSnap = WindowSnapshot(id: "s00000001", pid: 88, windowId: 888, params: params, elements: [origEl], appName: "Demo", windowTitle: "Main", windowFrame: bounds)
        store.register(origSnap)
        let origGeom = PixelGeometry(frame: bounds, imageSize: CGSize(width: 1200, height: 800))
        store.setPixelGeometry(pid: 88, windowId: 888, origGeom)

        let newShot = CapturedImage(
            jpeg: Data([0xFF, 0xD8, 0xFF, 0xD9]),
            width: 300, height: 200, nativeWidth: 600, nativeHeight: 400, scaleFactor: 2.0,
            geometry: PixelGeometry(frame: bounds, imageSize: CGSize(width: 300, height: 200))
        )
        let cancelledWalk = AXTreeWalkResult(elements: [], totalWalkedElements: 0, truncated: true, truncationReason: "cancelled")

        // Cancelled via walk.truncationReason == "cancelled": must throw user_aborted and publish nothing.
        XCTAssertThrowsError(try ObserveTools.finalizeWindowObservation(
            windowInfo: winInfo,
            resolvedTitle: "Main",
            includeTree: true,
            axWindowResolved: true,
            params: params,
            since: "latest",
            query: nil,
            treeFormat: "markdown",
            captured: newShot,
            walk: cancelledWalk,
            initialDegradedReasons: [],
            store: store,
            isCancelled: { false }
        )) { err in
            XCTAssertEqual((err as? ToolError)?.code, "user_aborted")
        }
        XCTAssertEqual(store.latest(pid: 88, windowId: 888)?.id, "s00000001")
        XCTAssertNoThrow(try store.resolve(token: "s00000001:0"))
        XCTAssertEqual(store.pixelGeometry(pid: 88, windowId: 888), origGeom)

        // Cancelled via Task.isCancelled right before commit: must also publish nothing.
        let okWalk = AXTreeWalkResult(elements: [origEl], totalWalkedElements: 1, truncated: false, truncationReason: nil)
        XCTAssertThrowsError(try ObserveTools.finalizeWindowObservation(
            windowInfo: winInfo,
            resolvedTitle: "Main",
            includeTree: true,
            axWindowResolved: true,
            params: params,
            since: nil,
            query: nil,
            treeFormat: "markdown",
            captured: newShot,
            walk: okWalk,
            initialDegradedReasons: [],
            store: store,
            isCancelled: { true }
        )) { err in
            XCTAssertEqual((err as? ToolError)?.code, "user_aborted")
        }
        XCTAssertEqual(store.latest(pid: 88, windowId: 888)?.id, "s00000001")
        XCTAssertEqual(store.pixelGeometry(pid: 88, windowId: 888), origGeom)

        // Non-cancelled observation DOES publish snapshot and screenshot_id in structured output.
        let committed = try! ObserveTools.finalizeWindowObservation(
            windowInfo: winInfo,
            resolvedTitle: "Main",
            includeTree: true,
            axWindowResolved: true,
            params: params,
            since: nil,
            query: nil,
            treeFormat: "markdown",
            captured: newShot,
            walk: okWalk,
            initialDegradedReasons: [],
            store: store,
            isCancelled: { false }
        )
        let sid = committed.structured?["screenshot_id"]?.stringValue
        XCTAssertNotNil(sid)
        XCTAssertEqual(committed.structured?["screenshot"]?["screenshot_id"]?.stringValue, sid)
        XCTAssertEqual(sid.flatMap { store.screenshot(id: $0)?.geometry }, newShot.geometry)
    }

    func testScreenCaptureTimeoutsCancellationConcurrencyCapAndGateRelease() async throws {
        final class CallbackStore: @unchecked Sendable {
            private let lock = NSLock()
            var callbacks: [@Sendable (Result<String, Error>) -> Void] = []
            var startedCount = 0
            func record(_ cb: @escaping @Sendable (Result<String, Error>) -> Void) {
                lock.lock()
                startedCount += 1
                callbacks.append(cb)
                lock.unlock()
            }
            func popFirst() -> (@Sendable (Result<String, Error>) -> Void)? {
                lock.lock()
                defer { lock.unlock() }
                return callbacks.isEmpty ? nil : callbacks.removeFirst()
            }
            var count: Int {
                lock.lock(); defer { lock.unlock() }
                return startedCount
            }
        }

        // 1. Hung content enumeration hits content timeout without starting image capture.
        let coord1 = CaptureCoordinator(maxConcurrentOperations: 2, maxQueuedWaiters: 2)
        let enumCallbacks = CallbackStore()
        let imgCallbacks = CallbackStore()
        let t1 = Date()
        do {
            let _: String = try await ScreenCapture.runTwoPhaseCapture(
                coordinator: coord1,
                contentTimeoutSeconds: 0.10,
                imageTimeoutSeconds: 1.0,
                enumerateContent: { (complete: @escaping @Sendable (Result<String, Error>) -> Void) in
                    enumCallbacks.record(complete)
                },
                captureImage: { (_: String, complete: @escaping @Sendable (Result<String, Error>) -> Void) in
                    imgCallbacks.record(complete)
                }
            )
            XCTFail("expected content enumeration timeout")
        } catch let err as ToolError {
            XCTAssertEqual(err.code, "timeout")
            XCTAssertTrue(err.message.contains("content_enumeration"), err.message)
        }
        XCTAssertLessThan(Date().timeIntervalSince(t1), 0.8)
        XCTAssertEqual(imgCallbacks.count, 0)
        // Late callback after timeout releases slot safely without crashing.
        enumCallbacks.popFirst()?(.success("late"))
        XCTAssertEqual(coord1.activeUnderlyingCount, 0)

        // 2. Fast content enumeration + hung image capture hits image timeout and releases SerialGate.
        let gate = SerialGate()
        let coord2 = CaptureCoordinator(maxConcurrentOperations: 2, maxQueuedWaiters: 2)
        let hungImageCallbacks = CallbackStore()
        try await gate.acquireOrCancel()
        let gateTask = Task {
            do {
                let _: String = try await ScreenCapture.runTwoPhaseCapture(
                    coordinator: coord2,
                    contentTimeoutSeconds: 1.0,
                    imageTimeoutSeconds: 0.10,
                    enumerateContent: { (complete: @escaping @Sendable (Result<String, Error>) -> Void) in
                        complete(.success("content"))
                    },
                    captureImage: { (_: String, complete: @escaping @Sendable (Result<String, Error>) -> Void) in
                        hungImageCallbacks.record(complete)
                    }
                )
                await gate.release()
            } catch {
                await gate.release()
                throw error
            }
        }
        do {
            try await gateTask.value
            XCTFail("expected frame_capture timeout")
        } catch let err as ToolError {
            XCTAssertEqual(err.code, "timeout")
            XCTAssertTrue(err.message.contains("frame_capture"), err.message)
        }
        // SerialGate must be released promptly so next queued caller proceeds.
        let gateCheckStart = Date()
        try await gate.acquireOrCancel()
        await gate.release()
        XCTAssertLessThan(Date().timeIntervalSince(gateCheckStart), 0.5)
        hungImageCallbacks.popFirst()?(.success("late_frame"))
        XCTAssertEqual(coord2.activeUnderlyingCount, 0)

        // 3. Task cancellation immediately unblocks hung capture with user_aborted.
        let coord3 = CaptureCoordinator(maxConcurrentOperations: 2, maxQueuedWaiters: 2)
        let cancelCallbacks = CallbackStore()
        let cancelStart = Date()
        let cancelTask = Task<String, Error> {
            try await coord3.runBounded(timeoutSeconds: 5.0, phase: "frame_capture") { complete in
                cancelCallbacks.record(complete)
            }
        }
        try await Task.sleep(nanoseconds: 30_000_000)
        cancelTask.cancel()
        do {
            _ = try await cancelTask.value
            XCTFail("expected user_aborted")
        } catch let err as ToolError {
            XCTAssertEqual(err.code, "user_aborted")
        }
        XCTAssertLessThan(Date().timeIntervalSince(cancelStart), 0.8)
        cancelCallbacks.popFirst()?(.success("after_cancel"))
        XCTAssertEqual(coord3.activeUnderlyingCount, 0)

        // 4. Concurrency cap: maxConcurrentOperations=2 blocks 3rd underlying start until a hung callback finishes.
        let coord4 = CaptureCoordinator(maxConcurrentOperations: 2, maxQueuedWaiters: 0)
        let capCallbacks = CallbackStore()
        for _ in 0 ..< 2 {
            do {
                let _: String = try await coord4.runBounded(timeoutSeconds: 0.06, phase: "frame_capture") { complete in
                    capCallbacks.record(complete)
                }
                XCTFail("expected timeout")
            } catch let err as ToolError {
                XCTAssertEqual(err.code, "timeout")
            }
        }
        XCTAssertEqual(coord4.activeUnderlyingCount, 2)
        XCTAssertEqual(capCallbacks.count, 2)

        // 3rd call must be rejected without launching another underlying capture.
        do {
            let _: String = try await coord4.runBounded(timeoutSeconds: 0.1, phase: "frame_capture") { complete in
                capCallbacks.record(complete)
            }
            XCTFail("expected concurrency rejection")
        } catch let err as ToolError {
            XCTAssertEqual(err.code, "timeout")
        }
        XCTAssertEqual(capCallbacks.count, 2, "must not start a 3rd underlying capture while 2 are hung")

        // Completing one hung callback frees a slot so a subsequent capture succeeds.
        capCallbacks.popFirst()?(.success("recovered"))
        XCTAssertEqual(coord4.activeUnderlyingCount, 1)
        let okVal: String = try await coord4.runBounded(timeoutSeconds: 1.0, phase: "frame_capture") { complete in
            complete(.success("fresh_ok"))
        }
        XCTAssertEqual(okVal, "fresh_ok")
        capCallbacks.popFirst()?(.success("cleanup"))
        XCTAssertEqual(coord4.activeUnderlyingCount, 0)
    }

    func testAXSubtreeReadFailureDegradesWithoutFalseDeletionsOrOverwritingTrustedSnapshot() throws {
        // Tree 1 (complete): Window -> [Panel("Sidebar") -> [Button("A"), Button("B")], Button("Footer")]
        let fullTree = MockTreeNode(id: 1, role: "AXWindow", title: "App", children: [
            MockTreeNode(id: 2, role: "AXGroup", title: "Sidebar", children: [
                MockTreeNode(id: 3, role: "AXButton", title: "A"),
                MockTreeNode(id: 4, role: "AXButton", title: "B"),
            ]),
            MockTreeNode(id: 5, role: "AXButton", title: "Footer"),
        ])
        let fullWalk = AXTreeWalker.walk(root: fullTree)
        XCTAssertFalse(fullWalk.hasReadErrors)
        XCTAssertFalse(fullWalk.isPartial)
        XCTAssertTrue(fullWalk.degradedReasons.isEmpty)

        // Tree 2 (partial): Sidebar's children enumeration fails (childrenComplete=false),
        // Footer is genuinely removed, and a new leaf has an attribute read error.
        let partialTree = MockTreeNode(id: 1, role: "AXWindow", title: "App", children: [
            MockTreeNode(id: 2, role: "AXGroup", title: "Sidebar", childrenComplete: false, children: []),
            MockTreeNode(id: 6, role: "AXStaticText", title: "Status", hadReadError: true),
        ])
        let partialWalk = AXTreeWalker.walk(root: partialTree)
        XCTAssertEqual(partialWalk.incompleteChildrenCount, 1)
        XCTAssertEqual(partialWalk.attributeReadErrorCount, 1)
        XCTAssertTrue(partialWalk.hasReadErrors)
        XCTAssertTrue(partialWalk.isPartial)
        XCTAssertTrue(partialWalk.degradedReasons.contains("ax_children_incomplete"))
        XCTAssertTrue(partialWalk.degradedReasons.contains("ax_attr_read_error"))
        XCTAssertTrue(partialWalk.incompleteSubtreeSignatures.contains("AXWindow|App|#0/AXGroup|Sidebar|#0"))

        // Direct SnapshotDiff.compute must NOT emit deterministic removals for Sidebar's children (A, B),
        // while still reporting Footer (outside the unreadable region) as removed.
        let params = SnapshotParams(query: nil, maxElements: 250, maxDepth: 25)
        let bounds = CGRect(x: 0, y: 0, width: 800, height: 600)
        let trustedSnap = WindowSnapshot(
            id: "s00000001", pid: 50, windowId: 500, params: params,
            elements: fullWalk.elements, appName: "Demo", windowTitle: "App", windowFrame: bounds
        )
        let partialSnap = WindowSnapshot(
            id: "s00000002", pid: 50, windowId: 500, params: params,
            elements: partialWalk.elements, appName: "Demo", windowTitle: "App", windowFrame: bounds,
            isPartial: true, incompleteSubtreeSignatures: partialWalk.incompleteSubtreeSignatures
        )
        let diff = SnapshotDiff.compute(base: trustedSnap, current: partialSnap)
        XCTAssertEqual(diff.removed.map(\.label), ["Footer"])
        XCTAssertEqual(Set(diff.unverifiedRemoved.map(\.label)), Set(["A", "B"]))
        let diffText = TreeFormatter.formatDiff(diff, geometry: nil)
        XCTAssertFalse(diffText.contains("- [2] AXButton \"A\""), diffText)
        XCTAssertFalse(diffText.contains("- [3] AXButton \"B\""), diffText)
        XCTAssertTrue(diffText.contains("unreadable:"), diffText)

        // finalizeWindowObservation with existing trusted snapshot:
        // must skip diff (full:partial_walk), report degraded_reason & partial=true, and NOT replace trustedSnap.
        let store = SnapshotStore()
        store.register(trustedSnap)
        let winInfo = WindowInfo(
            pid: 50, windowId: 500, appName: "Demo", title: "App",
            bounds: bounds, layer: 0, isOnScreen: true, zIndex: 1, alpha: 1
        )
        let obsResult = try ObserveTools.finalizeWindowObservation(
            windowInfo: winInfo,
            resolvedTitle: "App",
            includeTree: true,
            axWindowResolved: true,
            params: params,
            since: "latest",
            query: nil,
            treeFormat: "markdown",
            captured: nil,
            walk: partialWalk,
            initialDegradedReasons: [],
            store: store
        )
        XCTAssertFalse(obsResult.isError)
        XCTAssertEqual(obsResult.structured?["partial"]?.boolValue, true)
        XCTAssertEqual(obsResult.structured?["snapshot_preserved"]?.boolValue, true)
        XCTAssertEqual(obsResult.structured?["snapshot_id"]?.isNull, true)
        XCTAssertEqual(obsResult.structured?["since_status"]?.stringValue, "full:partial_walk")
        let deg = obsResult.structured?["degraded_reason"]?.stringValue ?? ""
        XCTAssertTrue(deg.contains("ax_children_incomplete"), deg)
        XCTAssertTrue(deg.contains("ax_attr_read_error"), deg)
        // Trusted snapshot and its tokens remain intact!
        XCTAssertEqual(store.latest(pid: 50, windowId: 500)?.id, "s00000001")
        XCTAssertNoThrow(try store.resolve(token: "s00000001:2"))

        // When no prior trusted snapshot exists, partial snapshot is stored with isPartial=true and skipped on next `since`.
        let emptyStore = SnapshotStore()
        let firstPartial = try ObserveTools.finalizeWindowObservation(
            windowInfo: winInfo,
            resolvedTitle: "App",
            includeTree: true,
            axWindowResolved: true,
            params: params,
            since: nil,
            query: nil,
            treeFormat: "markdown",
            captured: nil,
            walk: partialWalk,
            initialDegradedReasons: [],
            store: emptyStore
        )
        XCTAssertEqual(firstPartial.structured?["partial"]?.boolValue, true)
        XCTAssertNotNil(firstPartial.structured?["snapshot_id"]?.stringValue)
        XCTAssertEqual(
            SnapshotDiff.resolveSince("latest", pid: 50, windowId: 500, params: params, store: emptyStore),
            .full(reason: "full:partial_snapshot")
        )
    }

    func testSecureFieldSubroleErrorStrictClassification() {
        // Explicit non-secure value and normal attributeUnsupported/noValue -> allowed.
        XCTAssertEqual(
            AXSafeReader.classifySecureAccess(snapshotIsSecure: false, role: .value("AXTextField"), subrole: .value("AXSearchField")),
            .allowed
        )
        XCTAssertEqual(
            AXSafeReader.classifySecureAccess(snapshotIsSecure: false, role: .value("AXTextField"), subrole: .missing(.attributeUnsupported)),
            .allowed
        )
        XCTAssertEqual(
            AXSafeReader.classifySecureAccess(snapshotIsSecure: false, role: .value("AXTextField"), subrole: .missing(.noValue)),
            .allowed
        )

        // All other subrole errors (including .failure, .illegalArgument, .notImplemented, .actionUnsupported) -> uncertain!
        for err in [AXError.failure, .illegalArgument, .notImplemented, .actionUnsupported, .invalidUIElementObserver] {
            XCTAssertEqual(
                AXSafeReader.classifySecureAccess(snapshotIsSecure: false, role: .value("AXTextField"), subrole: .missing(err)),
                .uncertain,
                "subrole error \(err.rawValue) must NOT allow reading AXValue"
            )
            XCTAssertEqual(
                AXNode.classifySecureValueAccess(role: .value("AXTextField"), subrole: .missing(err)),
                .uncertain,
                "AXNode classification must match AXSafeReader for error \(err.rawValue)"
            )
        }

        // decodeRoleOrSubrole preserves embedded AXError values and rejects unexpected non-string objects.
        var failErr = AXError.failure
        let failAXVal = AXValueCreate(.axError, &failErr)!
        XCTAssertEqual(
            AXSafeReader.classifySecureAccess(
                snapshotIsSecure: false,
                role: .value("AXTextField"),
                subrole: AXSafeReader.decodeRoleOrSubrole(failAXVal)
            ),
            .uncertain
        )
        var unsupportedErr = AXError.attributeUnsupported
        let unsupportedAXVal = AXValueCreate(.axError, &unsupportedErr)!
        XCTAssertEqual(
            AXSafeReader.classifySecureAccess(
                snapshotIsSecure: false,
                role: .value("AXTextField"),
                subrole: AXSafeReader.decodeRoleOrSubrole(unsupportedAXVal)
            ),
            .allowed
        )
        XCTAssertEqual(
            AXSafeReader.classifySecureAccess(
                snapshotIsSecure: false,
                role: .value("AXTextField"),
                subrole: AXSafeReader.decodeRoleOrSubrole(NSArray())
            ),
            .uncertain
        )
    }

    // MARK: 8. R2 review fixes (#8 observation validity, #10 max_elements truncation as partial)

    func testObservationValidityDistinguishesUsableContentFromDegradedResults() throws {
        let bounds = CGRect(x: 0, y: 0, width: 800, height: 600)
        let params = SnapshotParams(query: nil, maxElements: 250, maxDepth: 25)
        let winInfo = WindowInfo(
            pid: 60, windowId: 600, appName: "Demo", title: "Editor",
            bounds: bounds, layer: 0, isOnScreen: true, zIndex: 1, alpha: 1
        )
        let shot = CapturedImage(
            jpeg: Data([0xFF, 0xD8, 0xFF, 0xD9]),
            width: 400, height: 300, nativeWidth: 800, nativeHeight: 600, scaleFactor: 2.0,
            geometry: PixelGeometry(frame: bounds, imageSize: CGSize(width: 400, height: 300))
        )

        // 1. ax_window_unresolved without screenshot and NO prior snapshot:
        //    must NOT register an empty snapshot, must keep snapshot_id:null / screenshot:null, observation_valid:false.
        let emptyStore = SnapshotStore()
        let noPriorUnresolved = try ObserveTools.finalizeWindowObservation(
            windowInfo: winInfo,
            resolvedTitle: "Editor",
            includeTree: true,
            axWindowResolved: false,
            params: params,
            since: nil,
            query: nil,
            treeFormat: "markdown",
            captured: nil,
            walk: nil,
            initialDegradedReasons: ["ax_window_unresolved"],
            store: emptyStore
        )
        XCTAssertFalse(noPriorUnresolved.isError)
        XCTAssertEqual(noPriorUnresolved.structured?["observation_valid"]?.boolValue, false)
        XCTAssertEqual(noPriorUnresolved.structured?["snapshot_id"]?.isNull, true)
        XCTAssertEqual(noPriorUnresolved.structured?["screenshot"]?.isNull, true)
        XCTAssertEqual(noPriorUnresolved.structured?["partial"]?.boolValue, true)
        XCTAssertEqual(noPriorUnresolved.structured?["degraded_reason"]?.stringValue, "ax_window_unresolved")
        XCTAssertNil(emptyStore.latest(pid: 60, windowId: 600))

        // 2. ax_window_unresolved WITH a valid captured screenshot -> observation_valid:true (usable screenshot obtained).
        let unresolvedWithShot = try ObserveTools.finalizeWindowObservation(
            windowInfo: winInfo,
            resolvedTitle: "Editor",
            includeTree: true,
            axWindowResolved: false,
            params: params,
            since: nil,
            query: nil,
            treeFormat: "markdown",
            captured: shot,
            walk: nil,
            initialDegradedReasons: ["ax_window_unresolved"],
            store: emptyStore
        )
        XCTAssertFalse(unresolvedWithShot.isError)
        XCTAssertEqual(unresolvedWithShot.structured?["observation_valid"]?.boolValue, true)
        XCTAssertEqual(unresolvedWithShot.structured?["snapshot_id"]?.isNull, true)
        XCTAssertNotNil(unresolvedWithShot.structured?["screenshot_id"]?.stringValue)
        XCTAssertEqual(unresolvedWithShot.structured?["degraded_reason"]?.stringValue, "ax_window_unresolved")
        XCTAssertEqual(unresolvedWithShot.images.count, 1)

        // 3. Screenshot-only request where capture failed (px_capture_unavailable) -> observation_valid:false, keeps null fields & diagnostics.
        let shotOnlyFailed = try ObserveTools.finalizeWindowObservation(
            windowInfo: winInfo,
            resolvedTitle: "Editor",
            includeTree: false,
            axWindowResolved: false,
            params: params,
            since: nil,
            query: nil,
            treeFormat: "markdown",
            captured: nil,
            walk: nil,
            initialDegradedReasons: ["px_capture_unavailable"],
            store: emptyStore
        )
        XCTAssertFalse(shotOnlyFailed.isError)
        XCTAssertEqual(shotOnlyFailed.structured?["observation_valid"]?.boolValue, false)
        XCTAssertEqual(shotOnlyFailed.structured?["snapshot_id"]?.isNull, true)
        XCTAssertEqual(shotOnlyFailed.structured?["screenshot"]?.isNull, true)
        XCTAssertEqual(shotOnlyFailed.structured?["degraded_reason"]?.stringValue, "px_capture_unavailable")

        // 4. Tree-only observation with valid full walk -> observation_valid:true.
        let tree = MockTreeNode(id: 1, role: "AXWindow", title: "Editor", children: [
            MockTreeNode(id: 2, role: "AXButton", title: "Save"),
        ])
        let fullWalk = AXTreeWalker.walk(root: tree)
        let validTreeObs = try ObserveTools.finalizeWindowObservation(
            windowInfo: winInfo,
            resolvedTitle: "Editor",
            includeTree: true,
            axWindowResolved: true,
            params: params,
            since: nil,
            query: nil,
            treeFormat: "markdown",
            captured: nil,
            walk: fullWalk,
            initialDegradedReasons: [],
            store: emptyStore
        )
        XCTAssertEqual(validTreeObs.structured?["observation_valid"]?.boolValue, true)
        XCTAssertNotNil(validTreeObs.structured?["snapshot_id"]?.stringValue)
    }

    func testMaxElementsTruncationSkipsDiffAndOmitsFalseRemovals() throws {
        // Exact R2 #10 trigger: max_elements = 3.
        // Observation 1: Window -> [Button A, Button B] (3 elements total -> complete snapshot, NOT truncated).
        let bounds = CGRect(x: 0, y: 0, width: 600, height: 400)
        let params = SnapshotParams(query: nil, maxElements: 3, maxDepth: 25)
        let winInfo = WindowInfo(
            pid: 70, windowId: 700, appName: "Demo", title: "App",
            bounds: bounds, layer: 0, isOnScreen: true, zIndex: 1, alpha: 1
        )
        let store = SnapshotStore()

        let tree1 = MockTreeNode(id: 1, role: "AXWindow", title: "App", children: [
            MockTreeNode(id: 2, role: "AXButton", title: "A"),
            MockTreeNode(id: 3, role: "AXButton", title: "B"),
        ])
        let walk1 = AXTreeWalker.walk(root: tree1, maxElements: 3)
        XCTAssertFalse(walk1.truncated)
        XCTAssertFalse(walk1.isPartial)
        XCTAssertEqual(walk1.elements.map(\.label), ["App", "A", "B"])

        let obs1 = try ObserveTools.finalizeWindowObservation(
            windowInfo: winInfo,
            resolvedTitle: "App",
            includeTree: true,
            axWindowResolved: true,
            params: params,
            since: nil,
            query: nil,
            treeFormat: "markdown",
            captured: nil,
            walk: walk1,
            initialDegradedReasons: [],
            store: store
        )
        let trustedId = try XCTUnwrap(obs1.structured?["snapshot_id"]?.stringValue)
        XCTAssertNil(obs1.structured?["partial"])
        XCTAssertEqual(obs1.structured?["observation_valid"]?.boolValue, true)
        let trustedSnap = try XCTUnwrap(store.snapshot(id: trustedId))
        XCTAssertFalse(trustedSnap.isPartial)

        // Observation 2: Button C inserted before A -> Window -> [Button C, Button A, Button B].
        // With max_elements = 3 and since = "latest", walk stops after [Window, C, A], leaving B unvisited.
        let tree2 = MockTreeNode(id: 1, role: "AXWindow", title: "App", children: [
            MockTreeNode(id: 4, role: "AXButton", title: "C"),
            MockTreeNode(id: 2, role: "AXButton", title: "A"),
            MockTreeNode(id: 3, role: "AXButton", title: "B"),
        ])
        let walk2 = AXTreeWalker.walk(root: tree2, maxElements: 3)
        XCTAssertTrue(walk2.truncated)
        XCTAssertEqual(walk2.truncationReason, "max_elements")
        XCTAssertTrue(walk2.isPartial)
        XCTAssertEqual(walk2.elements.map(\.label), ["App", "C", "A"])

        // Direct SnapshotDiff.compute must NOT report unvisited B as deterministically removed.
        let truncatedSnap = WindowSnapshot(
            id: "s00009999", pid: 70, windowId: 700, params: params,
            elements: walk2.elements, appName: "Demo", windowTitle: "App", windowFrame: bounds,
            isPartial: walk2.isPartial, incompleteSubtreeSignatures: walk2.incompleteSubtreeSignatures
        )
        let diff = SnapshotDiff.compute(base: trustedSnap, current: truncatedSnap)
        XCTAssertTrue(diff.removed.isEmpty, "Unvisited element B must not be reported as removed: \(diff.removed.map(\.label))")
        XCTAssertEqual(diff.unverifiedRemoved.map(\.label), ["B"])

        // finalizeWindowObservation treats max_elements truncation as partial for diffing (full:partial_walk) and
        // does NOT emit `- [2] AXButton "B"`. The cut is the caller's own limit, so the truncated walk is still the
        // freshest view: it replaces the earlier snapshot and counts as a valid observation.
        let obs2 = try ObserveTools.finalizeWindowObservation(
            windowInfo: winInfo,
            resolvedTitle: "App",
            includeTree: true,
            axWindowResolved: true,
            params: params,
            since: "latest",
            query: nil,
            treeFormat: "markdown",
            captured: nil,
            walk: walk2,
            initialDegradedReasons: [],
            store: store
        )
        XCTAssertFalse(obs2.isError)
        XCTAssertEqual(obs2.structured?["truncated"]?.boolValue, true)
        XCTAssertEqual(obs2.structured?["truncation_reason"]?.stringValue, "max_elements")
        XCTAssertEqual(obs2.structured?["partial"]?.boolValue, true)
        XCTAssertNil(obs2.structured?["snapshot_preserved"])
        let freshId = try XCTUnwrap(obs2.structured?["snapshot_id"]?.stringValue)
        XCTAssertNotEqual(freshId, trustedId)
        XCTAssertEqual(obs2.structured?["since_status"]?.stringValue, "full:partial_walk")
        XCTAssertEqual(obs2.structured?["observation_valid"]?.boolValue, true)
        XCTAssertFalse(obs2.text.contains("- [2] AXButton \"B\""), obs2.text)
        XCTAssertEqual(store.latest(pid: 70, windowId: 700)?.id, freshId)

        // With no prior snapshot, a max_elements-truncated walk is stored as the latest snapshot; it records the
        // root as an incomplete subtree, so a later diff against it never reports unvisited elements as removed.
        let freshStore = SnapshotStore()
        let firstTruncated = try ObserveTools.finalizeWindowObservation(
            windowInfo: winInfo,
            resolvedTitle: "App",
            includeTree: true,
            axWindowResolved: true,
            params: params,
            since: nil,
            query: nil,
            treeFormat: "markdown",
            captured: nil,
            walk: walk2,
            initialDegradedReasons: [],
            store: freshStore
        )
        XCTAssertEqual(firstTruncated.structured?["partial"]?.boolValue, true)
        XCTAssertEqual(firstTruncated.structured?["observation_valid"]?.boolValue, true)
        let partialId = try XCTUnwrap(firstTruncated.structured?["snapshot_id"]?.stringValue)
        let stored = try XCTUnwrap(freshStore.snapshot(id: partialId))
        XCTAssertEqual(freshStore.latest(pid: 70, windowId: 700)?.id, partialId)
        XCTAssertFalse(stored.incompleteSubtreeSignatures.isEmpty)
    }
}
