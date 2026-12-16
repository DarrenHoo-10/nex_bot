import XCTest
@testable import NexComputerCore

final class CoreTests: XCTestCase {
    func testTokenParsing() {
        XCTAssertEqual(SnapshotStore.parseToken("s0000002a:11")?.index, 11)
        XCTAssertEqual(SnapshotStore.parseToken("S0000002A:3")?.snapshotId, "s0000002a")
        XCTAssertNil(SnapshotStore.parseToken("s2a:1"))
        XCTAssertNil(SnapshotStore.parseToken("s0000002a:-1"))
    }

    func testPixelGeometryRoundTrip() {
        let g = PixelGeometry(frame: CGRect(x: 100, y: 50, width: 400, height: 300), imageSize: CGSize(width: 800, height: 600))
        let p = g.toGlobal(200, 100)
        XCTAssertEqual(p.x, 200, accuracy: 0.001)
        XCTAssertEqual(p.y, 100, accuracy: 0.001)
        let back = g.toPixel(p)
        XCTAssertEqual(back.x, 200, accuracy: 0.001)
    }

    func testJSONRoundTrip() throws {
        let v = try JSONValue.parse(#"{"a":1,"b":[true,null,"x"],"c":1.5}"#)
        XCTAssertEqual(v["a"]?.intValue, 1)
        XCTAssertEqual(v["c"]?.doubleValue, 1.5)
        XCTAssertEqual(try JSONValue.parse(v.serialized()), v)
    }

    func testRegistryUnknownTool() async {
        let r = await ToolRegistry.invoke("nope", ToolArgs())
        XCTAssertTrue(r.isError)
        XCTAssertEqual(r.errorCode, "unknown_tool")
    }
}
