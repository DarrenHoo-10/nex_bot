import Foundation

/// Transport backend used by `MCPHandler` to forward `tools/list` and `tools/call` to the daemon.
public protocol MCPBackend: Sendable {
    func listTools() throws -> JSONValue
    func callTool(name: String, arguments: JSONValue) throws -> JSONValue
}

/// Default MCP backend communicating with the nex-computer Unix socket daemon (with optional auto-launch).
public struct SocketMCPBackend: MCPBackend {
    public let socketPath: String
    public let explicitSocket: Bool
    public let noLaunch: Bool

    public init(socketPath: String, explicitSocket: Bool, noLaunch: Bool) {
        self.socketPath = socketPath
        self.explicitSocket = explicitSocket
        self.noLaunch = noLaunch
    }

    public func listTools() throws -> JSONValue {
        try DaemonLauncher.ensureRunning(socketPath: socketPath, explicitSocket: explicitSocket, noLaunch: noLaunch)
        return try SocketClient.request(path: socketPath, method: "tools/list", timeout: 15)
    }

    public func callTool(name: String, arguments: JSONValue) throws -> JSONValue {
        try DaemonLauncher.ensureRunning(socketPath: socketPath, explicitSocket: explicitSocket, noLaunch: noLaunch)
        return try SocketClient.request(
            path: socketPath,
            method: "tools/call",
            params: ["name": .string(name), "arguments": arguments],
            timeout: 120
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
                let listing = try backend.listTools()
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
                let wireResult = try backend.callTool(name: name, arguments: arguments)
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

    private func errorResponse(id: JSONValue, code: Int, message: String) -> String {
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

/// Runs the line-delimited MCP JSON-RPC 2.0 loop over stdin/stdout until EOF.
public enum MCPServer {
    public static func run(backend: MCPBackend) -> Never {
        signal(SIGPIPE, SIG_IGN)
        let handler = MCPHandler(backend: backend)
        serve(inFD: STDIN_FILENO, outFD: STDOUT_FILENO, handler: handler)
        exit(0)
    }

    /// Synchronous read loop processing each incoming line in order to preserve request/response ordering.
    static func serve(inFD: Int32, outFD: Int32, handler: MCPHandler) {
        let writer = LineWriter(fd: outFD)
        let buffer = LineBuffer()
        var chunk = [UInt8](repeating: 0, count: 65536)

        func processLine(_ line: String) {
            let sem = DispatchSemaphore(value: 0)
            Task.detached {
                if let resp = await handler.handle(line: line) {
                    writer.write(resp)
                }
                sem.signal()
            }
            sem.wait()
        }

        while true {
            let n = read(inFD, &chunk, chunk.count)
            if n < 0 && errno == EINTR { continue }
            if n <= 0 { break }
            for line in buffer.append(Data(chunk[0 ..< n])) {
                processLine(line)
            }
        }
        for line in buffer.flushRemainder() {
            processLine(line)
        }
    }
}
