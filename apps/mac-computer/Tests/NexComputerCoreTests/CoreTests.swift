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

    // MARK: #2 TargetResolver conflict detection

    func testTargetResolverRejectsConflictingTopLevelAndTargetFields() throws {
        // Identical target + top-level pid/window_id is allowed.
        let matching = try TargetResolver.resolve(ToolArgs([
            "pid": 123,
            "window_id": 456,
            "target": ["kind": "window", "pid": 123, "window_id": 456],
        ]), allowDesktop: false)
        XCTAssertEqual(matching.pid, 123)
        XCTAssertEqual(matching.windowId, 456)

        // target-only window form works.
        let targetOnly = try TargetResolver.resolve(ToolArgs([
            "target": ["kind": "window", "pid": 123, "window_id": 456],
        ]), allowDesktop: false)
        XCTAssertEqual(targetOnly.pid, 123)
        XCTAssertEqual(targetOnly.windowId, 456)

        // Conflicting pid between target.pid and top-level pid -> invalid_arguments.
        XCTAssertThrowsError(try TargetResolver.resolve(ToolArgs([
            "pid": 200,
            "window_id": 456,
            "target": ["kind": "window", "pid": 100, "window_id": 456],
        ]), allowDesktop: false)) { err in
            XCTAssertEqual((err as? ToolError)?.code, "invalid_arguments")
        }

        // Conflicting window_id between target.window_id and top-level window_id -> invalid_arguments.
        XCTAssertThrowsError(try TargetResolver.resolve(ToolArgs([
            "pid": 100,
            "window_id": 999,
            "target": ["kind": "window", "pid": 100, "window_id": 456],
        ]), allowDesktop: false)) { err in
            XCTAssertEqual((err as? ToolError)?.code, "invalid_arguments")
        }

        // Conflicting scope vs target.kind -> invalid_arguments.
        XCTAssertThrowsError(try TargetResolver.resolve(ToolArgs([
            "scope": "desktop",
            "target": ["kind": "window", "pid": 100, "window_id": 456],
        ]), allowDesktop: true)) { err in
            XCTAssertEqual((err as? ToolError)?.code, "invalid_arguments")
        }
        XCTAssertThrowsError(try TargetResolver.resolve(ToolArgs([
            "scope": "window",
            "target": ["kind": "desktop"],
        ]), allowDesktop: true)) { err in
            XCTAssertEqual((err as? ToolError)?.code, "invalid_arguments")
        }
    }

    // MARK: #10 JSONValue.rect large & non-finite safety

    func testJSONValueRectHandlesHugeFiniteAndNonFiniteCoordinatesSafely() throws {
        // Huge finite coordinates that overflow Int must not trap and must produce valid JSON.
        let huge = JSONValue.rect(CGRect(x: 1e30, y: -1e30, width: 1e30, height: Double.greatestFiniteMagnitude))
        XCTAssertEqual(huge["x"]?.doubleValue, 1e30)
        XCTAssertEqual(huge["y"]?.doubleValue, -1e30)
        XCTAssertEqual(huge["width"]?.doubleValue, 1e30)
        XCTAssertNotNil(huge["height"]?.doubleValue)
        XCTAssertNoThrow(try JSONValue.parse(huge.serialized()))

        // Non-finite values (NaN, +/-Inf, CGRect.null, CGRect.infinite) must not trap.
        let nonFinite = JSONValue.rect(CGRect(x: Double.nan, y: Double.infinity, width: -Double.infinity, height: Double.nan))
        XCTAssertNoThrow(try JSONValue.parse(nonFinite.serialized()))
        let nullRect = JSONValue.rect(.null)
        XCTAssertNoThrow(try JSONValue.parse(nullRect.serialized()))
        let infRect = JSONValue.rect(.infinite)
        XCTAssertNoThrow(try JSONValue.parse(infRect.serialized()))

        // Normal rect rounds to 0.5 as before.
        let normal = JSONValue.rect(CGRect(x: 10.2, y: 20.6, width: 100, height: 200.4))
        XCTAssertEqual(normal["x"], .int(10))
        XCTAssertEqual(normal["y"], .double(20.5))
        XCTAssertEqual(normal["width"], .int(100))
        XCTAssertEqual(normal["height"], .double(200.5))
    }

    // MARK: #12 SerialGate cancellable queue & ToolExecutor queued read cancel

    func testSerialGateCancellationRemovesWaiterAndDoesNotLeakGate() async throws {
        let gate = SerialGate()
        try await gate.acquireOrCancel()
        let busy1 = await gate.isBusy
        XCTAssertTrue(busy1)

        // Pre-cancelled task does not acquire or enqueue.
        let preCancelled = Task {
            withUnsafeCurrentTask { $0?.cancel() }
            try await gate.acquireOrCancel()
        }
        do {
            try await preCancelled.value
            XCTFail("expected CancellationError for pre-cancelled waiter")
        } catch is CancellationError {
            // expected
        }

        // Queue waiter1 and waiter2 behind the active holder.
        let waiter1 = Task { try await gate.acquireOrCancel() }
        let waiter2 = Task { try await gate.acquireOrCancel() }

        // Wait until both waiters are registered in the queue.
        let deadline = Date().addingTimeInterval(1.0)
        while await gate.waiterCount < 2 && Date() < deadline {
            try await Task.sleep(nanoseconds: 5_000_000)
        }
        let queuedBeforeCancel = await gate.waiterCount
        XCTAssertEqual(queuedBeforeCancel, 2)

        // Cancelling waiter1 immediately removes it from the queue BEFORE holder releases.
        waiter1.cancel()
        do {
            try await waiter1.value
            XCTFail("expected CancellationError for cancelled waiter1")
        } catch is CancellationError {
            // expected
        }
        let queuedAfterCancel = await gate.waiterCount
        XCTAssertEqual(queuedAfterCancel, 1)

        // Releasing holder immediately hands ownership to waiter2.
        await gate.release()
        try await waiter2.value
        let busy2 = await gate.isBusy
        XCTAssertTrue(busy2)

        await gate.release()
        let busyEnd = await gate.isBusy
        let waitersEnd = await gate.waiterCount
        XCTAssertFalse(busyEnd)
        XCTAssertEqual(waitersEnd, 0)
    }

    func testToolExecutorQueuedReadCancelledReturnsAbortedImmediately() async throws {
        try await ToolExecutor.gate.acquireOrCancel()
        var gateHeld = true
        defer {
            if gateHeld {
                Task { await ToolExecutor.gate.release() }
            }
        }

        let queuedRead = Task {
            await ToolExecutor.call("get_window_state", ToolArgs(["pid": 999999, "window_id": 888888]))
        }

        let deadline = Date().addingTimeInterval(1.0)
        while await ToolExecutor.gate.waiterCount < 1 && Date() < deadline {
            try await Task.sleep(nanoseconds: 5_000_000)
        }
        let queuedCount = await ToolExecutor.gate.waiterCount
        XCTAssertGreaterThanOrEqual(queuedCount, 1)

        // Cancel while still queued: must finish promptly with user_aborted while gate is still held.
        queuedRead.cancel()
        let result = await queuedRead.value
        XCTAssertTrue(result.isError)
        XCTAssertEqual(result.errorCode, "user_aborted")
        XCTAssertEqual(result.completion, 1)

        await ToolExecutor.gate.release()
        gateHeld = false
    }
}
