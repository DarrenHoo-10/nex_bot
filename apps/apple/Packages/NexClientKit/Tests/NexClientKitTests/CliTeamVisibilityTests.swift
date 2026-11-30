import XCTest
@testable import NexClientKit

// Collaboration workers that ended without ever being used are hidden, as on Web.

final class CliTeamVisibilityTests: XCTestCase {
    private func worker(_ extra: String) throws -> CliTeamWorkerView {
        let json = #"{"id":"w1","runId":"r1","name":"agy-1","engine":"agy","status":"stopped""# + extra + "}"
        return try JSONDecoder().decode(CliTeamWorkerView.self, from: Data(json.utf8))
    }

    func testUnusedStoppedWorkerIsHidden() throws {
        let unused = try worker(#","unused":true"#)
        XCTAssertTrue(unused.unused)
        XCTAssertFalse(unused.isVisible)
    }

    func testStoppedWorkerThatWorkedStaysVisible() throws {
        let worked = try worker("")
        XCTAssertFalse(worked.unused)
        XCTAssertTrue(worked.isVisible)
    }

    func testFailedWorkerStaysHidden() throws {
        let json = #"{"id":"w2","runId":"r1","name":"codex-1","engine":"codex","status":"failed"}"#
        let failed = try JSONDecoder().decode(CliTeamWorkerView.self, from: Data(json.utf8))
        XCTAssertFalse(failed.isVisible)
    }
}
