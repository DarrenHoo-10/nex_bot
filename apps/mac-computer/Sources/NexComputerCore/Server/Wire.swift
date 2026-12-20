import ApplicationServices
import CoreGraphics
import Foundation

/// The nex-computer wire protocol, shared by the socket daemon and `stdio` mode. One JSON object per line.
///
///   request:  {"id": 1, "method": "ping" | "tools/list" | "tools/call", "params": {"name": "...", "arguments": {...}}}
///             {"id": 2, "method": "frame/capture", "params": {"pid": 812, "window_id": 3616}}   (preview frames, see FrameCapture)
///   response: {"id": 1, "result": ...}   or   {"id": 1, "error": {"code": "...", "message": "..."}}
///
/// `tools/call` results are `ToolResult.toJSON()`. Transport errors (bad JSON, unknown method) use `error`;
/// tool failures are results with `isError: true`.
public enum Wire {
    public static let defaultSocketPath: String = {
        let caches = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first!
        return caches.appendingPathComponent("nex-computer/nex-computer.sock").path
    }()

    public static var mode = "standalone"

    private static let logLock = NSLock()
    private static let stderrWriter = LineWriter(fd: STDERR_FILENO)
    private static var customLogSink: (@Sendable (String) -> Void)?

    /// Test hook to intercept stderr tool-call logs. Pass `nil` to restore default stderr logging.
    public static func setLogSink(_ sink: (@Sendable (String) -> Void)?) {
        logLock.lock()
        customLogSink = sink
        logLock.unlock()
    }

    public static func ping() -> JSONValue {
        [
            "version": .string(NexComputer.version),
            "protocol_version": .int(1),
            "capabilities": .array([.string("tools/list"), .string("tools/call"), .string("frame/capture"), .string("cancel")]),
            "pid": .int(Int(ProcessInfo.processInfo.processIdentifier)),
            "bundle_id": .from(Bundle.main.bundleIdentifier),
            "mode": .string(mode),
            "permissions": [
                "accessibility": .bool(AXPermission.trusted),
                "screen_recording": .bool(CGPreflightScreenCaptureAccess()),
            ],
        ]
    }

    /// Handles one request line and returns the response line (without the trailing newline).
    public static func handle(line: String) async -> String {
        await handle(line: line, parsedRequest: nil, requestId: nil)
    }

    /// Handles one request line with an optional pre-parsed JSON object and request id so early
    /// cancellation can still reply with the original request id.
    static func handle(line: String, parsedRequest: JSONValue?, requestId: JSONValue?) async -> String {
        if Task.isCancelled {
            let resolvedId = requestId ?? parsedRequest?["id"] ?? (try? JSONValue.parse(line))?["id"] ?? .null
            return errorLine(id: resolvedId, code: "user_aborted", message: "request cancelled")
        }
        let request: JSONValue
        if let parsedRequest {
            request = parsedRequest
        } else {
            do {
                request = try JSONValue.parse(line)
            } catch {
                return errorLine(id: requestId ?? .null, code: "parse_error", message: "request is not valid JSON")
            }
        }
        let id = requestId ?? request["id"] ?? .null
        guard let method = request["method"]?.stringValue else {
            return errorLine(id: id, code: "invalid_request", message: "missing method")
        }
        if Task.isCancelled {
            return errorLine(id: id, code: "user_aborted", message: "request cancelled")
        }
        switch method {
        case "ping":
            return resultLine(id: id, ping())
        case "tools/list":
            return resultLine(id: id, ToolRegistry.listing)
        case "tools/call":
            guard let params = request["params"], let name = params["name"]?.stringValue else {
                return errorLine(id: id, code: "invalid_request", message: "tools/call needs params.name")
            }
            if Task.isCancelled {
                return errorLine(id: id, code: "user_aborted", message: "request cancelled")
            }
            let args = ToolArgs(json: params["arguments"])
            let start = DispatchTime.now().uptimeNanoseconds
            let result = await ToolExecutor.call(name, args)
            let elapsedMs = Int((DispatchTime.now().uptimeNanoseconds - start) / 1_000_000)
            logToolCall(name: name, elapsedMs: elapsedMs, result: result)
            return resultLine(id: id, result.toJSON())
        case "frame/capture":
            if Task.isCancelled {
                return errorLine(id: id, code: "user_aborted", message: "request cancelled")
            }
            do {
                return resultLine(id: id, try await FrameCapture.capture(ToolArgs(json: request["params"])))
            } catch let error as ToolError {
                return errorLine(id: id, code: error.code, message: error.message)
            } catch {
                return errorLine(id: id, code: "internal_error", message: "frame capture failed")
            }
        default:
            return errorLine(id: id, code: "method_not_found", message: "unknown method \(method)")
        }
    }

    /// Formats and emits one stderr log line for a tool call. Never logs arguments or result contents.
    static func logToolCall(name: String, elapsedMs: Int, result: ToolResult, now: Date = Date()) {
        let line = formatToolCallLog(name: name, elapsedMs: elapsedMs, isError: result.isError, errorCode: result.errorCode, now: now)
        logLock.lock()
        let sink = customLogSink
        logLock.unlock()
        if let sink {
            sink(line)
        } else {
            stderrWriter.write(line)
        }
    }

    static func formatToolCallLog(name: String, elapsedMs: Int, isError: Bool, errorCode: String?, now: Date = Date()) -> String {
        let ts = iso8601Timestamp(now)
        var line = "\(ts) tool=\(name) duration_ms=\(elapsedMs) isError=\(isError)"
        if let code = errorCode, !code.isEmpty {
            line += " errorCode=\(code)"
        }
        return line
    }

    private static func iso8601Timestamp(_ date: Date) -> String {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime]
        return f.string(from: date)
    }

    static func resultLine(id: JSONValue, _ result: JSONValue) -> String {
        JSONValue.object(["id": id, "result": result]).serialized()
    }

    static func errorLine(id: JSONValue, code: String, message: String) -> String {
        JSONValue.object(["id": id, "error": ["code": .string(code), "message": .string(message)]]).serialized()
    }
}

enum LineBufferError: Error, Equatable {
    case lineTooLong(limit: Int)
}

/// Splits a byte stream into newline-terminated lines.
final class LineBuffer {
    static let defaultMaxLineBytes = 8 * 1024 * 1024  // 8 MiB
    private var buffer = Data()

    func append(_ data: Data) -> [String] {
        buffer.append(data)
        var lines: [String] = []
        while let nl = buffer.firstIndex(of: 0x0A) {
            let lineData = buffer[buffer.startIndex ..< nl]
            buffer.removeSubrange(buffer.startIndex ... nl)
            if let s = String(data: lineData, encoding: .utf8) {
                let t = s.trimmingCharacters(in: .whitespacesAndNewlines)
                if !t.isEmpty { lines.append(t) }
            }
        }
        return lines
    }

    /// Bounded variant: throws `LineBufferError.lineTooLong` as soon as any line (complete or partial) exceeds
    /// `maxLineBytes` bytes without letting the internal buffer grow past the limit.
    func appendChecked(_ data: Data, maxLineBytes: Int = defaultMaxLineBytes) throws -> [String] {
        var lines: [String] = []
        var cursor = data.startIndex
        while let nl = data[cursor...].firstIndex(of: 0x0A) {
            let segLen = data.distance(from: cursor, to: nl)
            if buffer.count + segLen > maxLineBytes {
                buffer.removeAll()
                throw LineBufferError.lineTooLong(limit: maxLineBytes)
            }
            let lineData: Data
            if buffer.isEmpty {
                lineData = Data(data[cursor ..< nl])
            } else {
                var combined = buffer
                combined.append(data[cursor ..< nl])
                buffer.removeAll(keepingCapacity: true)
                lineData = combined
            }
            if let s = String(data: lineData, encoding: .utf8) {
                let t = s.trimmingCharacters(in: .whitespacesAndNewlines)
                if !t.isEmpty { lines.append(t) }
            }
            cursor = data.index(after: nl)
        }
        if cursor < data.endIndex {
            let remLen = data.distance(from: cursor, to: data.endIndex)
            if buffer.count + remLen > maxLineBytes {
                buffer.removeAll()
                throw LineBufferError.lineTooLong(limit: maxLineBytes)
            }
            buffer.append(data[cursor ..< data.endIndex])
        }
        return lines
    }

    /// Flushes any trailing line without a terminating newline (called on EOF).
    func flushRemainder() -> [String] {
        guard !buffer.isEmpty else { return [] }
        let rem = buffer
        buffer.removeAll()
        if let s = String(data: rem, encoding: .utf8) {
            let t = s.trimmingCharacters(in: .whitespacesAndNewlines)
            if !t.isEmpty { return [t] }
        }
        return []
    }

    func flushRemainderChecked(maxLineBytes: Int = defaultMaxLineBytes) throws -> [String] {
        if buffer.count > maxLineBytes {
            buffer.removeAll()
            throw LineBufferError.lineTooLong(limit: maxLineBytes)
        }
        return flushRemainder()
    }
}

/// Serializes writes of whole lines to one file descriptor.
/// Supports both synchronous writes (for CLI/MCP/stderr) and offloaded async writes on a dedicated serial queue
/// so slow clients never block Swift's cooperative thread pool.
final class LineWriter: @unchecked Sendable {
    private let fd: Int32
    private let stateLock = NSLock()
    private let ioLock = NSLock()
    private let writeQueue: DispatchQueue
    private var closed = false
    private var pendingAsyncWrites = 0
    private var pendingControlWrites = 0
    private var pendingEffectiveCancelWrites = 0

    init(fd: Int32) {
        self.fd = fd
        self.writeQueue = DispatchQueue(label: "nex-computer.writer.\(fd)")
    }

    /// Marks the writer closed so no further writes will be started. Never blocks on in-flight syscalls.
    func invalidate() {
        stateLock.lock()
        closed = true
        stateLock.unlock()
    }

    /// Waits for any queued async write operation to finish (call after `shutdown(fd, SHUT_RDWR)` so a blocked
    /// socket write unblocks immediately before `close(fd)`).
    func drainAsyncQueue() {
        writeQueue.sync {}
    }

    private var isClosed: Bool {
        stateLock.lock()
        defer { stateLock.unlock() }
        return closed
    }

    @discardableResult
    func write(_ line: String) -> Bool {
        if isClosed { return false }
        ioLock.lock()
        defer { ioLock.unlock() }
        if isClosed { return false }
        var data = Data(line.utf8)
        data.append(0x0A)
        return data.withUnsafeBytes { raw -> Bool in
            var off = 0
            while off < raw.count {
                if isClosed { return false }
                let n = Darwin.write(fd, raw.baseAddress!.advanced(by: off), raw.count - off)
                if n < 0 {
                    if errno == EINTR { continue }
                    return false
                }
                if n == 0 {
                    return false
                }
                off += n
            }
            return true
        }
    }

    private func reserveWriteSlot(maxPending: Int) -> Bool {
        stateLock.lock()
        defer { stateLock.unlock() }
        if closed || pendingAsyncWrites >= maxPending {
            return false
        }
        pendingAsyncWrites += 1
        return true
    }

    private func releaseWriteSlot() {
        stateLock.lock()
        pendingAsyncWrites -= 1
        stateLock.unlock()
    }

    private func reserveControlWriteSlot(maxPending: Int) -> Bool {
        stateLock.lock()
        defer { stateLock.unlock() }
        if closed || pendingControlWrites >= maxPending {
            return false
        }
        pendingControlWrites += 1
        return true
    }

    private func releaseControlWriteSlot() {
        stateLock.lock()
        pendingControlWrites -= 1
        stateLock.unlock()
    }

    private func reserveEffectiveCancelWriteSlot(maxPending: Int) -> Bool {
        stateLock.lock()
        defer { stateLock.unlock() }
        if closed || pendingEffectiveCancelWrites >= maxPending {
            return false
        }
        pendingEffectiveCancelWrites += 1
        return true
    }

    private func releaseEffectiveCancelWriteSlot() {
        stateLock.lock()
        pendingEffectiveCancelWrites -= 1
        stateLock.unlock()
    }

    /// Enqueues a write onto the dedicated serial queue with bounded queue depth so Swift tasks never block on I/O.
    func writeAsync(_ line: String, maxPending: Int = 64) async -> Bool {
        guard reserveWriteSlot(maxPending: maxPending) else {
            return false
        }

        return await withCheckedContinuation { (cont: CheckedContinuation<Bool, Never>) in
            writeQueue.async { [self] in
                let ok = self.write(line)
                self.releaseWriteSlot()
                cont.resume(returning: ok)
            }
        }
    }

    /// Best-effort fire-and-forget enqueue for immediate error responses (returns false if closed or saturated).
    func tryEnqueueWrite(_ line: String, maxPending: Int = 64, onFailure: (@Sendable () -> Void)? = nil) -> Bool {
        guard reserveWriteSlot(maxPending: maxPending) else {
            return false
        }

        writeQueue.async { [self] in
            let ok = self.write(line)
            self.releaseWriteSlot()
            if !ok {
                onFailure?()
            }
        }
        return true
    }

    /// Enqueues a control-plane response (such as `cancel`) with its own bounded queue capacity so saturated
    /// normal request writes cannot starve cancellation acknowledgements.
    func tryEnqueueControlWrite(
        _ line: String,
        maxPending: Int = 16,
        onComplete: (@Sendable (Bool) -> Void)? = nil
    ) -> Bool {
        guard reserveControlWriteSlot(maxPending: maxPending) else {
            return false
        }

        writeQueue.async { [self] in
            let ok = self.write(line)
            self.releaseControlWriteSlot()
            onComplete?(ok)
        }
        return true
    }

    /// Enqueues an effective `cancel` acknowledgement with capacity bounded independently from ineffective
    /// cancel traffic so saturated invalid-cancel slots cannot reject or disconnect emergency stops.
    func tryEnqueueEffectiveCancelWrite(
        _ line: String,
        maxPending: Int = 64,
        onComplete: (@Sendable (Bool) -> Void)? = nil
    ) -> Bool {
        guard reserveEffectiveCancelWriteSlot(maxPending: maxPending) else {
            return false
        }

        writeQueue.async { [self] in
            let ok = self.write(line)
            self.releaseEffectiveCancelWriteSlot()
            onComplete?(ok)
        }
        return true
    }
}
