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

/// FIFO async gate: one tool call runs at a time across every connection (input must never interleave).
public actor SerialGate {
    private var busy = false
    private var waiters: [CheckedContinuation<Void, Never>] = []

    public init() {}

    public func acquire() async {
        if !busy {
            busy = true
            return
        }
        await withCheckedContinuation { waiters.append($0) }
    }

    public func release() {
        if waiters.isEmpty { busy = false } else { waiters.removeFirst().resume() }
    }
}

public enum ToolExecutor {
    static let gate = SerialGate()

    /// The entry point for every transport.
    public static func call(_ name: String, _ args: ToolArgs) async -> ToolResult {
        // A double-Esc stop must also cancel write calls still waiting in the queue, whatever their area.
        let isWrite = ToolRegistry.spec(name)?.isWrite ?? false
        var ticket: InputGuard.Ticket?
        if isWrite {
            do { ticket = try InputGuard.shared.begin() } catch { return aborted(error) }
        }
        await gate.acquire()
        let result: ToolResult
        do {
            try ticket?.check()
            result = await ToolRegistry.invoke(name, args)
        } catch {
            result = aborted(error)
        }
        await gate.release()
        return result
    }

    private static func aborted(_ error: Error) -> ToolResult {
        let e = error as? ToolError ?? ToolError("user_aborted", "Input stopped by the user")
        return .error(e.code, e.message, structured: e.structured, completion: 1)
    }
}
