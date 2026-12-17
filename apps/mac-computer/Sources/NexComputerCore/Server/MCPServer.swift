import Darwin
import Foundation

/// Transport backend used by `MCPHandler` to forward `tools/list` and `tools/call` to the daemon.
public protocol MCPBackend: Sendable {
    func listTools() throws -> JSONValue
    func callTool(name: String, arguments: JSONValue) throws -> JSONValue
    func listToolsAsync() async throws -> JSONValue
    func callToolAsync(name: String, arguments: JSONValue) async throws -> JSONValue
}

public extension MCPBackend {
    func listToolsAsync() async throws -> JSONValue {
        if Task.isCancelled {
            throw ToolError("user_aborted", "request cancelled")
        }
        return try await withCheckedThrowingContinuation { cont in
            DispatchQueue.global(qos: .userInitiated).async {
                do {
                    cont.resume(returning: try self.listTools())
                } catch {
                    cont.resume(throwing: error)
                }
            }
        }
    }

    func callToolAsync(name: String, arguments: JSONValue) async throws -> JSONValue {
        if Task.isCancelled {
            throw ToolError("user_aborted", "request cancelled")
        }
        return try await withCheckedThrowingContinuation { cont in
            DispatchQueue.global(qos: .userInitiated).async {
                do {
                    cont.resume(returning: try self.callTool(name: name, arguments: arguments))
                } catch {
                    cont.resume(throwing: error)
                }
            }
        }
    }
}

/// Default MCP backend communicating with the nex-computer Unix socket daemon (with optional auto-launch).
public struct SocketMCPBackend: MCPBackend {
    public let socketPath: String
    public let explicitSocket: Bool
    public let noLaunch: Bool
    public let maxResponseLineBytes: Int

    public init(
        socketPath: String,
        explicitSocket: Bool,
        noLaunch: Bool,
        maxResponseLineBytes: Int = SocketClient.defaultMaxResponseLineBytes
    ) {
        self.socketPath = socketPath
        self.explicitSocket = explicitSocket
        self.noLaunch = noLaunch
        self.maxResponseLineBytes = max(64, maxResponseLineBytes)
    }

    public func listTools() throws -> JSONValue {
        try DaemonLauncher.ensureRunning(socketPath: socketPath, explicitSocket: explicitSocket, noLaunch: noLaunch)
        return try SocketClient.request(
            path: socketPath,
            method: "tools/list",
            timeout: 15,
            maxResponseLineBytes: maxResponseLineBytes
        )
    }

    public func callTool(name: String, arguments: JSONValue) throws -> JSONValue {
        try DaemonLauncher.ensureRunning(socketPath: socketPath, explicitSocket: explicitSocket, noLaunch: noLaunch)
        return try SocketClient.request(
            path: socketPath,
            method: "tools/call",
            params: ["name": .string(name), "arguments": arguments],
            timeout: 120,
            maxResponseLineBytes: maxResponseLineBytes
        )
    }

    public func listToolsAsync() async throws -> JSONValue {
        try await DaemonLauncher.ensureRunningAsync(socketPath: socketPath, explicitSocket: explicitSocket, noLaunch: noLaunch)
        return try await SocketClient.requestAsync(
            path: socketPath,
            method: "tools/list",
            timeout: 15,
            maxResponseLineBytes: maxResponseLineBytes
        )
    }

    public func callToolAsync(name: String, arguments: JSONValue) async throws -> JSONValue {
        try await DaemonLauncher.ensureRunningAsync(socketPath: socketPath, explicitSocket: explicitSocket, noLaunch: noLaunch)
        return try await SocketClient.requestAsync(
            path: socketPath,
            method: "tools/call",
            params: ["name": .string(name), "arguments": arguments],
            timeout: 120,
            maxResponseLineBytes: maxResponseLineBytes
        )
    }
}

/// JSON-RPC 2.0 MCP message handler (line-delimited over stdio).
public struct MCPHandler: Sendable {
    public static let supportedProtocolVersions: [String] = ["2025-06-18", "2025-03-26", "2024-11-05"]
    public static let defaultProtocolVersion: String = "2025-06-18"

    public let backend: MCPBackend

    public init(backend: MCPBackend) {
        self.backend = backend
    }

    /// Processes one line of JSON-RPC 2.0 input. Returns `nil` for notifications (no response should be emitted).
    public func handle(line: String) async -> String? {
        let parsed: JSONValue
        do {
            parsed = try JSONValue.parse(line)
        } catch {
            return errorResponse(id: .null, code: -32700, message: "Parse error")
        }

        guard let obj = parsed.objectValue else {
            return errorResponse(id: .null, code: -32600, message: "Invalid Request")
        }

        // JSON-RPC 2.0 notification: no `id` member -> ignore silently.
        guard let id = obj["id"] else {
            return nil
        }

        return await handleRequestObject(obj, id: id)
    }

    func handleRequestObject(_ obj: [String: JSONValue], id: JSONValue) async -> String {
        guard let method = obj["method"]?.stringValue else {
            return errorResponse(id: id, code: -32600, message: "Invalid Request: missing method")
        }

        switch method {
        case "initialize":
            let requested = obj["params"]?["protocolVersion"]?.stringValue
            let negotiated = (requested != nil && Self.supportedProtocolVersions.contains(requested!))
                ? requested!
                : Self.defaultProtocolVersion
            let result: JSONValue = [
                "protocolVersion": .string(negotiated),
                "capabilities": ["tools": [:]],
                "serverInfo": ["name": "nex-computer", "version": .string(NexComputer.version)],
            ]
            return resultResponse(id: id, result: result)

        case "ping":
            return resultResponse(id: id, result: [:])

        case "tools/list":
            do {
                let listing = try await backend.listToolsAsync()
                if let tools = listing["tools"]?.arrayValue {
                    return resultResponse(id: id, result: ["tools": .array(tools)])
                }
                return resultResponse(id: id, result: listing)
            } catch {
                return errorResponse(id: id, code: -32000, message: "\(error)")
            }

        case "tools/call":
            guard let params = obj["params"]?.objectValue, let name = params["name"]?.stringValue, !name.isEmpty else {
                return errorResponse(id: id, code: -32602, message: "Invalid params: tools/call requires params.name")
            }
            let arguments: JSONValue
            if let rawArgs = params["arguments"], !rawArgs.isNull {
                guard case .object = rawArgs else {
                    return errorResponse(id: id, code: -32602, message: "Invalid params: arguments must be an object")
                }
                arguments = rawArgs
            } else {
                arguments = [:]
            }
            do {
                let wireResult = try await backend.callToolAsync(name: name, arguments: arguments)
                let unknown = ToolRegistry.spec(name)?.isWrite ?? true
                try SocketClient.validateToolCallResult(wireResult, completionOnError: unknown ? 2 : 1)
                return resultResponse(id: id, result: Self.mapToolResult(wireResult))
            } catch {
                // The request may already have reached the daemon: for write tools the outcome is unknown.
                let unknown = ToolRegistry.spec(name)?.isWrite ?? true
                let code = (error as? ToolError)?.code ?? "daemon_unreachable"
                let message = (error as? ToolError)?.message ?? error.localizedDescription
                let mcpErr: JSONValue = [
                    "content": [["type": "text", "text": .string("\(code): \(message)" +
                        (unknown ? " (outcome unknown: observe again before retrying)" : ""))]],
                    "structuredContent": ["error_code": .string(code), "completion": .int(unknown ? 2 : 1)],
                    "isError": .bool(true),
                ]
                return resultResponse(id: id, result: mcpErr)
            }

        default:
            return errorResponse(id: id, code: -32601, message: "Method not found: \(method)")
        }
    }

    /// Maps nex-computer's wire `ToolResult.toJSON()` into an MCP CallToolResult.
    public static func mapToolResult(_ wireResult: JSONValue) -> JSONValue {
        let text = wireResult["text"]?.stringValue ?? ""
        var content: [JSONValue] = [
            ["type": "text", "text": .string(text)],
        ]
        for img in wireResult["images"]?.arrayValue ?? [] {
            guard let data = img["dataBase64"]?.stringValue else { continue }
            let mime = img["mimeType"]?.stringValue ?? "image/jpeg"
            content.append([
                "type": "image",
                "data": .string(data),
                "mimeType": .string(mime),
            ])
        }

        let isError = wireResult["isError"]?.boolValue ?? false
        var out: [String: JSONValue] = [
            "content": .array(content),
            "isError": .bool(isError),
        ]
        // `completion` (1 = done or refused before any input, 2 = outcome unknown) tells the caller whether a
        // retry is safe, so it travels in structuredContent even when the tool returned no structured object.
        var structured = wireResult["structured"]?.objectValue ?? [:]
        structured["completion"] = .int(wireResult["completion"]?.intValue ?? 1)
        out["structuredContent"] = .object(structured)
        return .object(out)
    }

    private func resultResponse(id: JSONValue, result: JSONValue) -> String {
        JSONValue.object([
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        ]).serialized()
    }

    func errorResponse(id: JSONValue, code: Int, message: String) -> String {
        JSONValue.object([
            "jsonrpc": "2.0",
            "id": id,
            "error": [
                "code": .int(code),
                "message": .string(message),
            ],
        ]).serialized()
    }
}

/// Manages one MCP stdio session with decoupled read and execution paths so `notifications/cancelled`
/// and stdin EOF cancel in-flight backend tasks immediately, and enforces bounded input line length.
final class MCPSession: @unchecked Sendable {
    private struct RequestEntry {
        let taskId: UUID
        let requestIdKey: String?
        var task: Task<Void, Never>?
        var cancelled: Bool
    }

    private let inFD: Int32
    private let outFD: Int32
    private let handler: MCPHandler
    private let maxLineBytes: Int
    private let maxInFlight: Int
    private let disconnectGraceSeconds: TimeInterval
    private let writer: LineWriter
    private let wakeReadFD: Int32

    private let lock = NSLock()
    private let wakeLock = NSLock()
    private var wakeWriteFD: Int32
    private var stopping = false
    private var entries: [UUID: RequestEntry] = [:]
    private var requestTasks: [String: UUID] = [:]
    private let tasksGroup = DispatchGroup()

    init?(
        inFD: Int32,
        outFD: Int32,
        handler: MCPHandler,
        maxLineBytes: Int = MCPServer.defaultMaxLineBytes,
        maxInFlight: Int = MCPServer.defaultMaxInFlight,
        disconnectGraceSeconds: TimeInterval = MCPServer.defaultDisconnectGraceSeconds
    ) {
        guard let wakePipe = SocketServer.makeWakePipe() else { return nil }
        self.inFD = inFD
        self.outFD = outFD
        self.handler = handler
        self.maxLineBytes = max(64, maxLineBytes)
        self.maxInFlight = max(1, maxInFlight)
        self.disconnectGraceSeconds = max(0, disconnectGraceSeconds)
        self.writer = LineWriter(fd: outFD)
        self.wakeReadFD = wakePipe.readFD
        self.wakeWriteFD = wakePipe.writeFD
    }

    private var isStopping: Bool {
        lock.lock()
        defer { lock.unlock() }
        return stopping
    }

    private func signalAndCloseWakeWriteOnce() {
        wakeLock.lock()
        defer { wakeLock.unlock() }
        let wfd = wakeWriteFD
        guard wfd >= 0 else { return }
        wakeWriteFD = -1
        var byte: UInt8 = 1
        _ = Darwin.write(wfd, &byte, 1)
        close(wfd)
    }

    @discardableResult
    private func markStopping() -> [Task<Void, Never>] {
        lock.lock()
        let firstStop = !stopping
        stopping = true
        let active = firstStop ? entries.values.compactMap(\.task) : []
        lock.unlock()

        guard firstStop else { return [] }
        signalAndCloseWakeWriteOnce()
        return active
    }

    func requestShutdown() {
        let tasks = markStopping()
        for task in tasks {
            task.cancel()
        }
    }

    private func cancelInFlightRequest(targetId: JSONValue?) {
        guard let targetId, targetId != .null else { return }
        let key = targetId.serialized()
        lock.lock()
        let taskToCancel: Task<Void, Never>?
        if let taskId = requestTasks[key], var entry = entries[taskId], !entry.cancelled {
            entry.cancelled = true
            entries[taskId] = entry
            taskToCancel = entry.task
        } else {
            taskToCancel = nil
        }
        lock.unlock()
        taskToCancel?.cancel()
    }

    private func shouldExecute(_ taskId: UUID) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard !stopping, let entry = entries[taskId] else { return false }
        return !entry.cancelled && !Task.isCancelled
    }

    private func shouldEmitResponse(_ taskId: UUID) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard !stopping, let entry = entries[taskId] else { return false }
        return !entry.cancelled && !Task.isCancelled
    }

    private func taskFinished(_ taskId: UUID) {
        lock.lock()
        if let entry = entries.removeValue(forKey: taskId), let key = entry.requestIdKey {
            if requestTasks[key] == taskId {
                requestTasks.removeValue(forKey: key)
            }
        }
        lock.unlock()
        tasksGroup.leave()
    }

    private func dispatchLine(_ line: String) -> Bool {
        if isStopping { return false }

        let parsed: JSONValue
        do {
            parsed = try JSONValue.parse(line)
        } catch {
            let err = handler.errorResponse(id: .null, code: -32700, message: "Parse error")
            return writer.tryEnqueueWrite(err, maxPending: max(maxInFlight * 2, 16)) { [weak self] in
                self?.requestShutdown()
            }
        }

        guard let obj = parsed.objectValue else {
            let err = handler.errorResponse(id: .null, code: -32600, message: "Invalid Request")
            return writer.tryEnqueueWrite(err, maxPending: max(maxInFlight * 2, 16)) { [weak self] in
                self?.requestShutdown()
            }
        }

        // JSON-RPC 2.0 notification (no `id`): handle `notifications/cancelled` inline without taking a request slot.
        guard let id = obj["id"] else {
            if obj["method"]?.stringValue == "notifications/cancelled" {
                let targetId = obj["params"]?["requestId"]
                cancelInFlightRequest(targetId: targetId)
            }
            return true
        }

        let idKey: String? = (id == .null) ? nil : id.serialized()
        lock.lock()
        if stopping {
            lock.unlock()
            return false
        }
        if let idKey, requestTasks[idKey] != nil {
            lock.unlock()
            let err = handler.errorResponse(
                id: id,
                code: -32600,
                message: "Invalid Request: duplicate in-flight request id \(idKey)"
            )
            return writer.tryEnqueueWrite(err, maxPending: max(maxInFlight * 2, 16)) { [weak self] in
                self?.requestShutdown()
            }
        }
        if entries.count >= maxInFlight {
            lock.unlock()
            let err = handler.errorResponse(
                id: id,
                code: -32000,
                message: "Too many in-flight requests (limit \(maxInFlight))"
            )
            return writer.tryEnqueueWrite(err, maxPending: max(maxInFlight * 2, 16)) { [weak self] in
                self?.requestShutdown()
            }
        }

        let taskId = UUID()
        entries[taskId] = RequestEntry(taskId: taskId, requestIdKey: idKey, task: nil, cancelled: false)
        if let idKey {
            requestTasks[idKey] = taskId
        }
        tasksGroup.enter()
        let task = Task.detached { [weak self, handler = self.handler] in
            defer { self?.taskFinished(taskId) }
            guard let self, self.shouldExecute(taskId) else { return }
            let response = await handler.handleRequestObject(obj, id: id)
            guard self.shouldEmitResponse(taskId) else { return }
            let wrote = await self.writer.writeAsync(response, maxPending: max(self.maxInFlight * 2, 16))
            if !wrote {
                self.requestShutdown()
            }
        }
        entries[taskId]?.task = task
        lock.unlock()
        return true
    }

    func run() {
        let buffer = LineBuffer()
        var chunk = [UInt8](repeating: 0, count: 65536)

        while !isStopping {
            var fds = [
                pollfd(fd: inFD, events: Int16(POLLIN), revents: 0),
                pollfd(fd: wakeReadFD, events: Int16(POLLIN), revents: 0),
            ]
            let pr = poll(&fds, 2, -1)
            if pr < 0 {
                if errno == EINTR { continue }
                break
            }
            if (fds[1].revents & Int16(POLLIN | POLLHUP | POLLERR)) != 0 || isStopping {
                break
            }
            if (fds[0].revents & Int16(POLLNVAL)) != 0 {
                break
            }
            if (fds[0].revents & Int16(POLLIN | POLLHUP | POLLERR)) == 0 {
                continue
            }

            let n = read(inFD, &chunk, chunk.count)
            if n < 0 {
                if errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK { continue }
                break
            }
            if n == 0 {
                break
            }

            let parsedLines: [String]
            do {
                parsedLines = try buffer.appendChecked(Data(chunk[0 ..< n]), maxLineBytes: maxLineBytes)
            } catch LineBufferError.lineTooLong(let limit) {
                let tasksToCancel = markStopping()
                for task in tasksToCancel {
                    task.cancel()
                }
                let err = handler.errorResponse(
                    id: .null,
                    code: -32600,
                    message: "Invalid Request: input line exceeded limit (\(limit) bytes)"
                )
                _ = writer.write(err)
                break
            } catch {
                break
            }

            var keepReading = true
            for line in parsedLines {
                if !dispatchLine(line) {
                    keepReading = false
                    break
                }
            }
            if !keepReading { break }
        }

        // Teardown: cancel every remaining in-flight request (e.g. on stdin EOF or oversized line)
        // and wait up to `disconnectGraceSeconds` so forwarded Wire `cancel` messages complete cleanly.
        let tasksToCancel = markStopping()
        for task in tasksToCancel {
            task.cancel()
        }
        signalAndCloseWakeWriteOnce()
        close(wakeReadFD)

        _ = tasksGroup.wait(timeout: .now() + disconnectGraceSeconds)
        writer.invalidate()
        writer.drainAsyncQueue()
    }
}

/// Runs the line-delimited MCP JSON-RPC 2.0 loop over stdin/stdout until EOF.
public enum MCPServer {
    /// Reuses `LineBuffer.defaultMaxLineBytes` (8 MiB), matching the socket/stdio wire request line cap.
    public static let defaultMaxLineBytes = LineBuffer.defaultMaxLineBytes
    public static let defaultMaxInFlight = SocketServer.defaultMaxInFlightPerConnection
    public static let defaultDisconnectGraceSeconds = SocketServer.defaultShutdownTimeoutSeconds

    public static func run(backend: MCPBackend) -> Never {
        signal(SIGPIPE, SIG_IGN)
        let handler = MCPHandler(backend: backend)
        guard let session = MCPSession(inFD: STDIN_FILENO, outFD: STDOUT_FILENO, handler: handler) else {
            exit(1)
        }
        signal(SIGTERM, SIG_IGN)
        signal(SIGINT, SIG_IGN)
        var sources: [DispatchSourceSignal] = []
        for sig in [SIGTERM, SIGINT] {
            let source = DispatchSource.makeSignalSource(signal: sig, queue: .global(qos: .userInitiated))
            source.setEventHandler {
                session.requestShutdown()
            }
            source.resume()
            sources.append(source)
        }
        session.run()
        withExtendedLifetime(sources) {}
        exit(0)
    }

    /// Runs an MCP session over the given file descriptors with decoupled read and execution paths.
    static func serve(
        inFD: Int32,
        outFD: Int32,
        handler: MCPHandler,
        maxLineBytes: Int = defaultMaxLineBytes,
        maxInFlight: Int = defaultMaxInFlight,
        disconnectGraceSeconds: TimeInterval = defaultDisconnectGraceSeconds
    ) {
        guard let session = MCPSession(
            inFD: inFD,
            outFD: outFD,
            handler: handler,
            maxLineBytes: maxLineBytes,
            maxInFlight: maxInFlight,
            disconnectGraceSeconds: disconnectGraceSeconds
        ) else {
            return
        }
        session.run()
    }
}
