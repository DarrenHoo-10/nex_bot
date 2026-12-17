import CoreGraphics
import Foundation

public enum NexComputer {
    public static let version = "0.1.0"
    public static let bundleIdentifier = "cn.nexorai.nexbot.computer"
}

/// All tools, by name. Each area contributes one `all` array (SystemTools, ObserveTools, ActTools).
public enum ToolRegistry {
    public static let all: [ToolSpec] = SystemTools.all + ObserveTools.all + ActTools.all

    private static let byName: [String: ToolSpec] = {
        var d: [String: ToolSpec] = [:]
        for t in all {
            precondition(d[t.name] == nil, "duplicate tool \(t.name)")
            d[t.name] = t
        }
        return d
    }()

    public static func spec(_ name: String) -> ToolSpec? { byName[name] }

    public static var listing: JSONValue { ["tools": .array(all.map(\.listing))] }

    /// Raw dispatch without the serial gate. Tools that call other tools (run_steps) use this directly;
    /// transports go through `ToolExecutor.call`.
    public static func invoke(_ name: String, _ args: ToolArgs) async -> ToolResult {
        guard let spec = byName[name] else {
            return .error("unknown_tool", "no tool named \(name)")
        }
        do {
            try validateIDs(args)
            return try await spec.run(args)
        } catch let e as ToolError {
            return .error(e.code, e.message, structured: e.structured, completion: e.completion)
        } catch {
            return .error("internal_error", "\(error)", completion: spec.isWrite ? 2 : 1)
        }
    }
}

extension ToolRegistry {
    /// Rejects ids that do not fit their system types before any tool narrows them (`pid_t(x)` traps).
    static func validateIDs(_ args: ToolArgs) throws {
        for source in [args, try? args.object("target")].compactMap({ $0 }) {
            if let p = source.raw["pid"], !p.isNull {
                guard let v = p.intValue, v > 0, pid_t(exactly: v) != nil else { throw ToolError.invalid("invalid pid") }
            }
            if let w = source.raw["window_id"], !w.isNull {
                guard let v = w.intValue, v > 0, CGWindowID(exactly: v) != nil else { throw ToolError.invalid("invalid window_id") }
            }
            if let d = source.raw["display_id"], !d.isNull, d.stringValue == nil {
                guard let v = d.intValue, v >= 0, CGDirectDisplayID(exactly: v) != nil else {
                    throw ToolError.invalid("invalid display_id")
                }
            }
        }
    }
}

/// Carries the active `InputGuard.Ticket` created by `ToolExecutor` down to write tools (including across
/// `MainActor.run` hops) so every real side effect checks the exact same emergency-stop ticket.
enum ExecutionContext {
    @TaskLocal static var writeTicket: InputGuard.Ticket?

    /// Returns the executor-created ticket if present (after checking it), or creates a fresh ticket when a
    /// write tool is invoked directly without going through `ToolExecutor.call`.
    static func activeWriteTicket() throws -> InputGuard.Ticket {
        if let ticket = writeTicket {
            try ticket.check()
            return ticket
        }
        return try InputGuard.shared.begin()
    }

    /// Checks `ticket`, converting any abort/cancellation into a `ToolError("user_aborted", ...)` with
    /// `completion: 1` before a side effect or `completion: 2` once a side effect has occurred.
    static func checkWriteTicket(
        _ ticket: InputGuard.Ticket,
        afterSideEffect: Bool = false,
        message: String? = nil,
        structured: JSONValue? = nil
    ) throws {
        do {
            try ticket.check()
        } catch let err as ToolError {
            throw ToolError(
                err.code,
                message ?? err.message,
                structured: structured ?? err.structured,
                completion: afterSideEffect ? 2 : 1
            )
        } catch {
            throw ToolError(
                "user_aborted",
                message ?? "Input stopped by the user",
                structured: structured,
                completion: afterSideEffect ? 2 : 1
            )
        }
    }
}

/// FIFO async gate: one tool call runs at a time across every connection (input must never interleave).
public actor SerialGate {
    private struct Waiter {
        let id: UInt64
        let continuation: CheckedContinuation<Void, Error>
    }

    private var busy = false
    private var nextWaiterId: UInt64 = 0
    private var waiters: [Waiter] = []

    public init() {}

    /// Diagnostics / test hook: number of queued waiters.
    public var waiterCount: Int { waiters.count }
    /// Diagnostics / test hook: whether the gate is currently held.
    public var isBusy: Bool { busy }

    public func acquire() async {
        if !busy {
            busy = true
            return
        }
        nextWaiterId &+= 1
        let id = nextWaiterId
        _ = try? await withCheckedThrowingContinuation { (cont: CheckedContinuation<Void, Error>) in
            waiters.append(Waiter(id: id, continuation: cont))
        }
    }

    /// Acquires the gate in FIFO order, removing the waiter and throwing `CancellationError` if the task is
    /// cancelled before or while queued. Releases the gate immediately if cancelled right as ownership transfers.
    public func acquireOrCancel() async throws {
        if Task.isCancelled { throw CancellationError() }
        if !busy {
            busy = true
            return
        }
        nextWaiterId &+= 1
        let id = nextWaiterId
        try await withTaskCancellationHandler {
            try await enqueueWaiter(id: id)
        } onCancel: {
            Task { await self.cancelWaiter(id: id) }
        }
        if Task.isCancelled {
            release()
            throw CancellationError()
        }
    }

    private func enqueueWaiter(id: UInt64) async throws {
        try await withCheckedThrowingContinuation { (cont: CheckedContinuation<Void, Error>) in
            if Task.isCancelled {
                cont.resume(throwing: CancellationError())
                return
            }
            if !busy {
                busy = true
                cont.resume()
                return
            }
            waiters.append(Waiter(id: id, continuation: cont))
        }
    }

    private func cancelWaiter(id: UInt64) {
        guard let idx = waiters.firstIndex(where: { $0.id == id }) else { return }
        let waiter = waiters.remove(at: idx)
        waiter.continuation.resume(throwing: CancellationError())
    }

    public func release() {
        if waiters.isEmpty {
            busy = false
        } else {
            waiters.removeFirst().continuation.resume()
        }
    }
}

public enum ToolExecutor {
    static let gate = SerialGate()

    /// The entry point for every transport.
    public static func call(_ name: String, _ args: ToolArgs) async -> ToolResult {
        if Task.isCancelled {
            return .error("user_aborted", "request cancelled", completion: 1)
        }
        // A double-Esc stop must also cancel write calls still waiting in the queue, whatever their area.
        let isWrite = ToolRegistry.spec(name)?.isWrite ?? false
        var ticket: InputGuard.Ticket?
        if isWrite {
            do { ticket = try InputGuard.shared.begin() } catch { return aborted(error) }
        }
        do {
            try await gate.acquireOrCancel()
        } catch {
            return .error("user_aborted", "request cancelled while queued", completion: 1)
        }
        let result: ToolResult
        if Task.isCancelled {
            result = .error("user_aborted", "request cancelled", completion: 1)
        } else {
            result = await ExecutionContext.$writeTicket.withValue(ticket) {
                do {
                    try ticket?.check()
                    return await ToolRegistry.invoke(name, args)
                } catch {
                    return aborted(error)
                }
            }
        }
        await gate.release()
        return result
    }

    private static func aborted(_ error: Error) -> ToolResult {
        let e = error as? ToolError ?? ToolError("user_aborted", "Input stopped by the user")
        return .error(e.code, e.message, structured: e.structured, completion: e.completion)
    }
}
