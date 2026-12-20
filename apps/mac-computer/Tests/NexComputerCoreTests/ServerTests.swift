import Darwin
import XCTest
@testable import NexComputerCore

private final class SyncFlag: @unchecked Sendable {
    private let lock = NSLock()
    private var _value = false

    var value: Bool {
        get { lock.lock(); defer { lock.unlock() }; return _value }
        set { lock.lock(); _value = newValue; lock.unlock() }
    }
}

private final class SyncCounter: @unchecked Sendable {
    private let lock = NSLock()
    private var _value = 0

    func increment() -> Int {
        lock.lock()
        defer { lock.unlock() }
        _value += 1
        return _value
    }

    var value: Int {
        lock.lock()
        defer { lock.unlock() }
        return _value
    }
}

private struct MockMCPBackend: MCPBackend {
    var listResult: Result<JSONValue, Error> = .success(["tools": [["name": "get_screen_size", "description": "Screen", "inputSchema": ["type": "object"]]]])
    var callHandler: @Sendable (String, JSONValue) throws -> JSONValue = { name, _ in
        ToolResult.ok("ok:\(name)", structured: ["tool": .string(name)]).toJSON()
    }

    func listTools() throws -> JSONValue {
        try listResult.get()
    }

    func callTool(name: String, arguments: JSONValue) throws -> JSONValue {
        try callHandler(name, arguments)
    }
}

private final class LogCapture: @unchecked Sendable {
    private let lock = NSLock()
    private var items: [String] = []

    func append(_ line: String) {
        lock.lock()
        items.append(line)
        lock.unlock()
    }

    var lines: [String] {
        lock.lock()
        defer { lock.unlock() }
        return items
    }
}

final class ServerTests: XCTestCase {
    // MARK: Wire.handle

    func testWireHandlePing() async throws {
        let respStr = await Wire.handle(line: #"{"id":1,"method":"ping"}"#)
        let resp = try JSONValue.parse(respStr)
        XCTAssertEqual(resp["id"]?.intValue, 1)
        XCTAssertNil(resp["error"])
        XCTAssertEqual(resp["result"]?["version"]?.stringValue, NexComputer.version)
        XCTAssertEqual(resp["result"]?["protocol_version"]?.intValue, 1)
        let capabilities = (resp["result"]?["capabilities"]?.arrayValue ?? []).compactMap { $0.stringValue }
        XCTAssertTrue(capabilities.contains("frame/capture"), "\(capabilities)")
        XCTAssertEqual(capabilities, ["tools/list", "tools/call", "frame/capture", "cancel"])
        XCTAssertNotNil(resp["result"]?["pid"]?.intValue)
        XCTAssertNotNil(resp["result"]?["permissions"]?["accessibility"]?.boolValue)
    }

    func testWireHandleToolsList() async throws {
        let respStr = await Wire.handle(line: #"{"id":"req-2","method":"tools/list"}"#)
        let resp = try JSONValue.parse(respStr)
        XCTAssertEqual(resp["id"]?.stringValue, "req-2")
        XCTAssertNil(resp["error"])
        let tools = resp["result"]?["tools"]?.arrayValue ?? []
        XCTAssertTrue(tools.contains(where: { $0["name"]?.stringValue == "get_screen_size" }))
    }

    func testWireHandleUnknownMethod() async throws {
        let respStr = await Wire.handle(line: #"{"id":3,"method":"does/not/exist"}"#)
        let resp = try JSONValue.parse(respStr)
        XCTAssertEqual(resp["id"]?.intValue, 3)
        XCTAssertEqual(resp["error"]?["code"]?.stringValue, "method_not_found")
    }

    func testFrameCaptureValidatesArgumentsAndStaysOutOfToolsList() async throws {
        for params in [
            "{}",
            #"{"window_id":"x"}"#,
            #"{"window_id":1}"#,
            #"{"pid":1}"#,
            #"{"pid":0,"window_id":1}"#,
            #"{"pid":-1,"window_id":1}"#,
            #"{"pid":2147483648,"window_id":1}"#,
            #"{"pid":1,"window_id":0}"#,
            #"{"pid":1,"window_id":-1}"#,
            #"{"pid":1,"window_id":4294967296}"#,
            #"{"pid":1,"window_id":1,"max_dimension":1.5}"#,
            #"{"window_id":1,"max_dimension":1.5}"#,
            #"{"display_id":-1}"#,
            #"{"display_id":1}"#,
            #"{"pid":1,"window_id":1,"display_id":1}"#,
        ] {
            let resp = try JSONValue.parse(await Wire.handle(line: #"{"id":5,"method":"frame/capture","params":"# + params + "}"))
            XCTAssertEqual(resp["id"]?.intValue, 5)
            XCTAssertEqual(resp["error"]?["code"]?.stringValue, "invalid_arguments", params)
        }
        let selfPid = Int(ProcessInfo.processInfo.processIdentifier)
        let selfResp = try JSONValue.parse(await Wire.handle(line: #"{"id":5,"method":"frame/capture","params":{"pid":\#(selfPid),"window_id":1}}"#))
        XCTAssertEqual(selfResp["id"]?.intValue, 5)
        XCTAssertEqual(selfResp["error"]?["code"]?.stringValue, "self_target")
        let list = try JSONValue.parse(await Wire.handle(line: #"{"id":6,"method":"tools/list"}"#))
        let names = (list["result"]?["tools"]?.arrayValue ?? []).compactMap { $0["name"]?.stringValue }
        XCTAssertFalse(names.contains("frame/capture"))
        XCTAssertTrue(names.contains("get_window_state"))
    }

    func testWireHandleBadJSON() async throws {
        let respStr = await Wire.handle(line: #"{not valid json"#)
        let resp = try JSONValue.parse(respStr)
        XCTAssertEqual(resp["id"], .null)
        XCTAssertEqual(resp["error"]?["code"]?.stringValue, "parse_error")
    }

    func testWireHandleLogsToolCallWithoutArgsOrResultContent() async throws {
        let capture = LogCapture()
        Wire.setLogSink { capture.append($0) }
        defer { Wire.setLogSink(nil) }

        let secretArg = "SUPER_SECRET_ARG_VALUE_999"
        let req = #"{"id":7,"method":"tools/call","params":{"name":"nonexistent_tool","arguments":{"secret":"\#(secretArg)"}}}"#
        let respStr = await Wire.handle(line: req)
        let resp = try JSONValue.parse(respStr)
        XCTAssertEqual(resp["result"]?["isError"]?.boolValue, true)
        XCTAssertEqual(resp["result"]?["errorCode"]?.stringValue, "unknown_tool")

        XCTAssertEqual(capture.lines.count, 1)
        let logLine = capture.lines[0]
        XCTAssertTrue(logLine.contains("tool=nonexistent_tool"))
        XCTAssertTrue(logLine.contains("duration_ms="))
        XCTAssertTrue(logLine.contains("isError=true"))
        XCTAssertTrue(logLine.contains("errorCode=unknown_tool"))
        XCTAssertFalse(logLine.contains(secretArg), "tool call log must never include argument content")
    }

    // MARK: MCPHandler

    func testMCPInitializeVersionNegotiation() async throws {
        let handler = MCPHandler(backend: MockMCPBackend())

        for supported in ["2025-06-18", "2025-03-26", "2024-11-05"] {
            let line = #"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"\#(supported)"}}"#
            let rawResp = await handler.handle(line: line)
            let respStr = try XCTUnwrap(rawResp)
            let resp = try JSONValue.parse(respStr)
            XCTAssertEqual(resp["jsonrpc"]?.stringValue, "2.0")
            XCTAssertEqual(resp["result"]?["protocolVersion"]?.stringValue, supported)
            XCTAssertEqual(resp["result"]?["serverInfo"]?["name"]?.stringValue, "nex-computer")
            XCTAssertEqual(resp["result"]?["serverInfo"]?["version"]?.stringValue, NexComputer.version)
            XCTAssertNotNil(resp["result"]?["capabilities"]?["tools"]?.objectValue)
        }

        // Unsupported version falls back to 2025-06-18
        let fallbackLine = #"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}"#
        let rawFallback = await handler.handle(line: fallbackLine)
        let fallbackStr = try XCTUnwrap(rawFallback)
        let fallbackResp = try JSONValue.parse(fallbackStr)
        XCTAssertEqual(fallbackResp["result"]?["protocolVersion"]?.stringValue, "2025-06-18")
    }

    func testMCPNotificationsIgnoredAndPing() async throws {
        let handler = MCPHandler(backend: MockMCPBackend())

        // Notifications have no `id` and must produce no response.
        let n1 = await handler.handle(line: #"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
        XCTAssertNil(n1)
        let n2 = await handler.handle(line: #"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}"#)
        XCTAssertNil(n2)

        let rawPing = await handler.handle(line: #"{"jsonrpc":"2.0","id":"p1","method":"ping"}"#)
        let pingStr = try XCTUnwrap(rawPing)
        let ping = try JSONValue.parse(pingStr)
        XCTAssertEqual(ping["id"]?.stringValue, "p1")
        XCTAssertEqual(ping["result"], .object([:]))
    }

    func testMCPToolsList() async throws {
        let handler = MCPHandler(backend: MockMCPBackend())
        let rawResp = await handler.handle(line: #"{"jsonrpc":"2.0","id":10,"method":"tools/list"}"#)
        let respStr = try XCTUnwrap(rawResp)
        let resp = try JSONValue.parse(respStr)
        XCTAssertEqual(resp["id"]?.intValue, 10)
        let tools = resp["result"]?["tools"]?.arrayValue
        XCTAssertEqual(tools?.count, 1)
        XCTAssertEqual(tools?.first?["name"]?.stringValue, "get_screen_size")
    }

    func testMCPToolsCallResultMappingWithImagesAndStructured() async throws {
        let backend = MockMCPBackend(callHandler: { _, _ in
            ToolResult(
                text: "captured window",
                images: [
                    ToolImage(mimeType: "image/jpeg", data: Data([0xFF, 0xD8])),
                    ToolImage(mimeType: "image/png", data: Data([0x89, 0x50])),
                ],
                structured: ["width": 800, "height": 600],
                isError: false
            ).toJSON()
        })
        let handler = MCPHandler(backend: backend)

        let req = #"{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"get_window_state","arguments":{"pid":1}}}"#
        let rawResp = await handler.handle(line: req)
        let respStr = try XCTUnwrap(rawResp)
        let resp = try JSONValue.parse(respStr)
        let result = try XCTUnwrap(resp["result"]?.objectValue)
        XCTAssertEqual(result["isError"]?.boolValue, false)
        XCTAssertEqual(result["structuredContent"]?["width"]?.intValue, 800)

        let content = try XCTUnwrap(result["content"]?.arrayValue)
        XCTAssertEqual(content.count, 3)
        XCTAssertEqual(content[0]["type"]?.stringValue, "text")
        XCTAssertEqual(content[0]["text"]?.stringValue, "captured window")
        XCTAssertEqual(content[1]["type"]?.stringValue, "image")
        XCTAssertEqual(content[1]["mimeType"]?.stringValue, "image/jpeg")
        XCTAssertEqual(content[1]["data"]?.stringValue, Data([0xFF, 0xD8]).base64EncodedString())
        XCTAssertEqual(content[2]["type"]?.stringValue, "image")
        XCTAssertEqual(content[2]["mimeType"]?.stringValue, "image/png")

        // structuredContent always carries `completion` (retry safety), even without a structured object.
        let nonObjMapped = MCPHandler.mapToolResult(ToolResult(text: "list", structured: [1, 2, 3]).toJSON())
        XCTAssertEqual(nonObjMapped["structuredContent"], ["completion": 1])
        let nullMapped = MCPHandler.mapToolResult(ToolResult(text: "plain", structured: nil).toJSON())
        XCTAssertEqual(nullMapped["structuredContent"], ["completion": 1])
        var unknown = ToolResult(text: "partly typed", structured: ["via": "pid-events"])
        unknown.completion = 2
        XCTAssertEqual(MCPHandler.mapToolResult(unknown.toJSON())["structuredContent"]?["completion"]?.intValue, 2)
    }

    func testMCPUnknownMethodAndParseError() async throws {
        let handler = MCPHandler(backend: MockMCPBackend())

        let rawUnknown = await handler.handle(line: #"{"jsonrpc":"2.0","id":30,"method":"resources/list"}"#)
        let unknownStr = try XCTUnwrap(rawUnknown)
        let unknown = try JSONValue.parse(unknownStr)
        XCTAssertEqual(unknown["id"]?.intValue, 30)
        XCTAssertEqual(unknown["error"]?["code"]?.intValue, -32601)

        let rawBad = await handler.handle(line: "not-json")
        let badStr = try XCTUnwrap(rawBad)
        let bad = try JSONValue.parse(badStr)
        XCTAssertEqual(bad["error"]?["code"]?.intValue, -32700)
    }

    func testMCPDaemonUnreachableReturnsIsErrorResult() async throws {
        let backend = MockMCPBackend(callHandler: { _, _ in
            throw ToolError("daemon_unreachable", "no nex-computer daemon at /tmp/missing.sock")
        })
        let handler = MCPHandler(backend: backend)

        let req = #"{"jsonrpc":"2.0","id":40,"method":"tools/call","params":{"name":"get_screen_size","arguments":{}}}"#
        let rawResp = await handler.handle(line: req)
        let respStr = try XCTUnwrap(rawResp)
        let resp = try JSONValue.parse(respStr)
        // Must be a valid JSON-RPC result with isError:true rather than crashing or breaking MCP transport.
        XCTAssertNil(resp["error"])
        XCTAssertEqual(resp["result"]?["isError"]?.boolValue, true)
        XCTAssertEqual(resp["result"]?["structuredContent"]?["error_code"]?.stringValue, "daemon_unreachable")
        let text = resp["result"]?["content"]?.arrayValue?.first?["text"]?.stringValue ?? ""
        XCTAssertTrue(text.contains("daemon_unreachable"))
    }

    // MARK: DaemonLauncher.locateApp

    func testLocateAppPriorityOrder() {
        let home = "/Users/tester"
        let envApp = "/custom/NexComputer.app"
        let userApp = "/Users/tester/Applications/NexComputer.app"
        let sysApp = "/Applications/NexComputer.app"
        let embeddedApp = "/opt/dev/NexComputer.app"
        let embeddedExec = "/opt/dev/NexComputer.app/Contents/MacOS/nex-computer"

        // 1. Executable inside .app wins over everything (including symlinked CLI binary)
        let fromSymlink = DaemonLauncher.locateApp(
            executablePath: "/Users/tester/.local/bin/nex-computer",
            environment: ["NEX_COMPUTER_APP": envApp],
            homeDirectory: home,
            resolveSymlinks: { _ in embeddedExec },
            fileExists: { [embeddedApp, envApp, userApp, sysApp].contains($0) }
        )
        XCTAssertEqual(fromSymlink, embeddedApp)

        // 2. NEX_COMPUTER_APP wins when executable is standalone
        let fromEnv = DaemonLauncher.locateApp(
            executablePath: "/usr/local/bin/nex-computer",
            environment: ["NEX_COMPUTER_APP": envApp],
            homeDirectory: home,
            resolveSymlinks: { $0 },
            fileExists: { [envApp, userApp, sysApp].contains($0) }
        )
        XCTAssertEqual(fromEnv, envApp)

        // 3. ~/Applications/NexComputer.app wins when NEX_COMPUTER_APP is unset or missing
        let fromUser = DaemonLauncher.locateApp(
            executablePath: "/usr/local/bin/nex-computer",
            environment: ["NEX_COMPUTER_APP": "/does/not/exist.app"],
            homeDirectory: home,
            resolveSymlinks: { $0 },
            fileExists: { [userApp, sysApp].contains($0) }
        )
        XCTAssertEqual(fromUser, userApp)

        // 4. /Applications/NexComputer.app fallback
        let fromSystem = DaemonLauncher.locateApp(
            executablePath: "/usr/local/bin/nex-computer",
            environment: [:],
            homeDirectory: home,
            resolveSymlinks: { $0 },
            fileExists: { $0 == sysApp }
        )
        XCTAssertEqual(fromSystem, sysApp)

        // 5. None exists -> nil
        let noneFound = DaemonLauncher.locateApp(
            executablePath: "/usr/local/bin/nex-computer",
            environment: [:],
            homeDirectory: home,
            resolveSymlinks: { $0 },
            fileExists: { _ in false }
        )
        XCTAssertNil(noneFound)
    }

    func testParseCodeSignOutput() {
        let signed = DaemonLauncher.parseCodeSignOutput("""
        Executable=/Users/fan/Applications/NexComputer.app/Contents/MacOS/nex-computer
        Identifier=cn.nexorai.nexbot.computer
        Format=app bundle with Mach-O thin (arm64)
        Authority=NexComputer Dev Signing
        """)
        XCTAssertEqual(signed.identifier, "cn.nexorai.nexbot.computer")
        XCTAssertEqual(signed.authorities, ["NexComputer Dev Signing"])
        XCTAssertFalse(signed.isAdHoc)

        let adhoc = DaemonLauncher.parseCodeSignOutput("""
        Executable=/tmp/NexComputer.app/Contents/MacOS/nex-computer
        Identifier=cn.nexorai.nexbot.computer
        Signature=adhoc
        """)
        XCTAssertEqual(adhoc.identifier, "cn.nexorai.nexbot.computer")
        XCTAssertTrue(adhoc.isAdHoc)
    }

    // MARK: Helpers for SocketServer / StdioServer tests

    private func makeShortTempDir(mode: mode_t = 0o700) throws -> URL {
        // Keep path short so sockaddr_un.sun_path (104-byte limit on macOS) is never exceeded.
        let base = FileManager.default.temporaryDirectory
        let dir = base.appendingPathComponent("nc-\(UUID().uuidString.prefix(8))")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        XCTAssertEqual(chmod(dir.path, mode), 0)
        return dir
    }

    private func fileMode(_ path: String) -> mode_t? {
        var st = stat()
        guard lstat(path, &st) == 0 else { return nil }
        return st.st_mode & 0o777
    }

    // MARK: #10 Socket path, directory permissions, and dev/inode checks

    func testSocketServerRefusesToOverwriteRegularFileAndSymlink() throws {
        let dir = try makeShortTempDir(mode: 0o700)
        defer { try? FileManager.default.removeItem(at: dir) }

        // 1. Regular file at socket path -> refused, file untouched.
        let regPath = dir.appendingPathComponent("data.txt").path
        try Data("precious-data".utf8).write(to: URL(fileURLWithPath: regPath))
        let srvReg = SocketServer(path: regPath, defaultDirectory: dir.appendingPathComponent("other").path)
        XCTAssertThrowsError(try srvReg.start()) { error in
            XCTAssertEqual((error as? ToolError)?.code, "socket_failed")
        }
        XCTAssertEqual(try String(contentsOfFile: regPath, encoding: .utf8), "precious-data")

        // 2. Symlink at socket path -> refused, symlink untouched.
        let linkPath = dir.appendingPathComponent("link.sock").path
        XCTAssertEqual(symlink(regPath, linkPath), 0)
        let srvLink = SocketServer(path: linkPath, defaultDirectory: dir.appendingPathComponent("other").path)
        XCTAssertThrowsError(try srvLink.start()) { error in
            XCTAssertEqual((error as? ToolError)?.code, "socket_failed")
        }
        var linkStat = stat()
        XCTAssertEqual(lstat(linkPath, &linkStat), 0)
        XCTAssertEqual(linkStat.st_mode & S_IFMT, S_IFLNK)
    }

    func testSocketServerDirectoryPermissionPolicy() throws {
        let root = try makeShortTempDir(mode: 0o700)
        defer { try? FileManager.default.removeItem(at: root) }

        // 1. Default directory gets enforced to 0700.
        let defDir = root.appendingPathComponent("def")
        try FileManager.default.createDirectory(at: defDir, withIntermediateDirectories: true)
        XCTAssertEqual(chmod(defDir.path, 0o755), 0)
        let defSock = defDir.appendingPathComponent("d.sock").path
        let defSrv = SocketServer(path: defSock, defaultDirectory: defDir.path)
        try defSrv.start()
        defer { defSrv.shutdown(timeout: 1.0) }
        XCTAssertEqual(fileMode(defDir.path), 0o700)
        XCTAssertEqual(fileMode(defSock), 0o600)

        // 2. Custom directory with 0755 (owned by current user, not group/other writable): allowed, NOT chmodded to 0700.
        let custom755 = root.appendingPathComponent("c755")
        try FileManager.default.createDirectory(at: custom755, withIntermediateDirectories: true)
        XCTAssertEqual(chmod(custom755.path, 0o755), 0)
        let customSock = custom755.appendingPathComponent("c.sock").path
        let customSrv = SocketServer(path: customSock, defaultDirectory: defDir.path)
        try customSrv.start()
        defer { customSrv.shutdown(timeout: 1.0) }
        XCTAssertEqual(fileMode(custom755.path), 0o755, "custom directory permissions must not be modified")
        XCTAssertEqual(fileMode(customSock), 0o600)

        // 3. Custom directory writable by group (0775) -> refused, permissions untouched.
        let custom775 = root.appendingPathComponent("c775")
        try FileManager.default.createDirectory(at: custom775, withIntermediateDirectories: true)
        XCTAssertEqual(chmod(custom775.path, 0o775), 0)
        let srv775 = SocketServer(path: custom775.appendingPathComponent("x.sock").path, defaultDirectory: defDir.path)
        XCTAssertThrowsError(try srv775.start()) { error in
            XCTAssertEqual((error as? ToolError)?.code, "socket_failed")
        }
        XCTAssertEqual(fileMode(custom775.path), 0o775)

        // 4. Custom directory writable by others (0777) -> refused, permissions untouched.
        let custom777 = root.appendingPathComponent("c777")
        try FileManager.default.createDirectory(at: custom777, withIntermediateDirectories: true)
        XCTAssertEqual(chmod(custom777.path, 0o777), 0)
        let srv777 = SocketServer(path: custom777.appendingPathComponent("y.sock").path, defaultDirectory: defDir.path)
        XCTAssertThrowsError(try srv777.start()) { error in
            XCTAssertEqual((error as? ToolError)?.code, "socket_failed")
        }
        XCTAssertEqual(fileMode(custom777.path), 0o777)

        // 5. Shared /tmp directory -> refused.
        let tmpSrv = SocketServer(path: "/tmp/nc-\(UUID().uuidString.prefix(8)).sock", defaultDirectory: defDir.path)
        XCTAssertThrowsError(try tmpSrv.start()) { error in
            XCTAssertEqual((error as? ToolError)?.code, "socket_failed")
        }
    }

    func testSocketServerRemovesStaleSocketAndVerifiesInodeOnExit() throws {
        let dir = try makeShortTempDir(mode: 0o700)
        defer { try? FileManager.default.removeItem(at: dir) }

        // Create a stale Unix socket file (bound then closed without unlinking).
        let sockPath = dir.appendingPathComponent("s.sock").path
        let staleFD = socket(AF_UNIX, SOCK_STREAM, 0)
        XCTAssertGreaterThanOrEqual(staleFD, 0)
        var addr = try SocketClient.address(sockPath)
        let bound = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.bind(staleFD, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        XCTAssertEqual(bound, 0)
        close(staleFD)

        // Server should replace the stale socket and serve requests.
        let srv = SocketServer(path: sockPath, defaultDirectory: dir.appendingPathComponent("def").path)
        try srv.start()
        let pingRes = try SocketClient.request(path: sockPath, method: "ping", timeout: 2)
        XCTAssertEqual(pingRes["version"]?.stringValue, NexComputer.version)

        // Starting a second server on the live socket must fail with socket_in_use.
        let srv2 = SocketServer(path: sockPath, defaultDirectory: dir.appendingPathComponent("def").path)
        XCTAssertThrowsError(try srv2.start()) { error in
            XCTAssertEqual((error as? ToolError)?.code, "socket_in_use")
        }

        // Replace the socket path with a brand-new regular file (different inode) before stopping srv.
        XCTAssertEqual(unlink(sockPath), 0)
        try Data("replaced".utf8).write(to: URL(fileURLWithPath: sockPath))
        srv.shutdown(timeout: 1.0)
        // Shutdown must NOT delete the replacement node because dev/inode/type no longer match!
        XCTAssertTrue(FileManager.default.fileExists(atPath: sockPath))
        XCTAssertEqual(try String(contentsOfFile: sockPath, encoding: .utf8), "replaced")
    }

    /// Regression: accepted sockets inherit O_NONBLOCK on macOS; responses larger than the socket buffer
    /// must still arrive whole (tools/list is well over 8 KB).
    func testSocketServerDeliversResponsesLargerThanSocketBuffer() throws {
        let dir = try makeShortTempDir(mode: 0o700)
        defer { try? FileManager.default.removeItem(at: dir) }
        let sockPath = dir.appendingPathComponent("big.sock").path
        let srv = SocketServer(path: sockPath, defaultDirectory: dir.appendingPathComponent("def").path)
        try srv.start()
        defer { srv.shutdown(timeout: 1.0) }
        let size = ToolRegistry.listing.serialized().utf8.count
        XCTAssertGreaterThan(size, 16 * 1024)
        for _ in 0..<3 {
            let listed = try SocketClient.request(path: sockPath, method: "tools/list", timeout: 5)
            XCTAssertEqual(listed["tools"]?.arrayValue?.count, ToolRegistry.all.count)
        }
    }

    // MARK: #11 Task cancellation on disconnect & graceful shutdown (SocketServer + StdioServer)

    func testSocketServerCancelsInFlightTaskOnClientDisconnect() throws {
        let dir = try makeShortTempDir(mode: 0o700)
        defer { try? FileManager.default.removeItem(at: dir) }
        let sockPath = dir.appendingPathComponent("cancel.sock").path

        let started = DispatchSemaphore(value: 0)
        let cancelled = DispatchSemaphore(value: 0)
        let sawCancel = SyncFlag()

        let srv = SocketServer(
            path: sockPath,
            defaultDirectory: dir.appendingPathComponent("def").path,
            requestHandler: { _ in
                started.signal()
                do {
                    try await Task.sleep(nanoseconds: 10_000_000_000)
                } catch {
                    sawCancel.value = true
                    cancelled.signal()
                }
                return #"{"id":1,"result":{}}"#
            }
        )
        try srv.start()
        defer { srv.shutdown(timeout: 1.0) }

        let clientFD = try XCTUnwrap(SocketClient.connect(path: sockPath))
        XCTAssertTrue(LineWriter(fd: clientFD).write(#"{"id":1,"method":"ping"}"#))
        XCTAssertEqual(started.wait(timeout: .now() + 2.0), .success)

        // Simulate client timeout / abrupt disconnect.
        close(clientFD)
        XCTAssertEqual(cancelled.wait(timeout: .now() + 2.0), .success)
        XCTAssertTrue(sawCancel.value)
    }

    func testCancelStopsOneRequestAndStillAnswersIt() throws {
        let dir = try makeShortTempDir(mode: 0o700)
        defer { try? FileManager.default.removeItem(at: dir) }
        let sockPath = dir.appendingPathComponent("one.sock").path
        let started = DispatchSemaphore(value: 0)
        let srv = SocketServer(
            path: sockPath,
            defaultDirectory: dir.appendingPathComponent("def").path,
            requestHandler: { line in
                let id = (try? JSONValue.parse(line))?["id"]?.intValue ?? 0
                started.signal()
                let stopped = (try? await Task.sleep(nanoseconds: 10_000_000_000)) == nil
                return #"{"id":\#(id),"result":{"stopped":\#(stopped)}}"#
            }
        )
        try srv.start()
        defer { srv.shutdown(timeout: 1.0) }

        let fd = try XCTUnwrap(SocketClient.connect(path: sockPath))
        defer { close(fd) }
        var timeout = timeval(tv_sec: 5, tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, socklen_t(MemoryLayout<timeval>.size))
        let writer = LineWriter(fd: fd)
        XCTAssertTrue(writer.write(#"{"id":7,"method":"tools/call","params":{"name":"click"}}"#))
        XCTAssertTrue(writer.write(#"{"id":9,"method":"tools/call","params":{"name":"click"}}"#))
        XCTAssertEqual(started.wait(timeout: .now() + 2.0), .success)
        XCTAssertEqual(started.wait(timeout: .now() + 2.0), .success)
        XCTAssertTrue(writer.write(#"{"id":8,"method":"cancel","params":{"id":7}}"#))

        var buffer = [UInt8](), lines: [JSONValue] = []
        var chunk = [UInt8](repeating: 0, count: 4096)
        while lines.count < 2 {
            let n = read(fd, &chunk, chunk.count)
            guard n > 0 else { break }
            buffer += chunk[0..<n]
            while let nl = buffer.firstIndex(of: 10) {
                lines.append(try JSONValue.parse(String(decoding: buffer[..<nl], as: UTF8.self)))
                buffer.removeSubrange(...nl)
            }
        }
        let byId = Dictionary(lines.map { ($0["id"]?.intValue ?? -1, $0) }, uniquingKeysWith: { a, _ in a })
        XCTAssertEqual(byId[8]?["result"]?["cancelled"], .bool(true))
        XCTAssertEqual(byId[7]?["result"]?["stopped"], .bool(true))
        XCTAssertNil(byId[9], "the other request keeps running")
    }

    func testSocketServerGracefulShutdownWaitsForCleanupAndBoundsStuckTasks() throws {
        let dir = try makeShortTempDir(mode: 0o700)
        defer { try? FileManager.default.removeItem(at: dir) }

        // 1. Task that honors cancellation and does brief MainActor cleanup during shutdown (even when called on main thread).
        let sockPath1 = dir.appendingPathComponent("grace1.sock").path
        let started1 = DispatchSemaphore(value: 0)
        let cleanupCompleted = SyncFlag()
        let srv1 = SocketServer(
            path: sockPath1,
            defaultDirectory: dir.appendingPathComponent("def").path,
            requestHandler: { _ in
                started1.signal()
                do {
                    try await Task.sleep(nanoseconds: 10_000_000_000)
                } catch {
                    try? await Task.sleep(nanoseconds: 40_000_000)
                    await MainActor.run {
                        cleanupCompleted.value = true
                    }
                }
                return #"{"id":1,"result":{}}"#
            }
        )
        try srv1.start()
        let fd1 = try XCTUnwrap(SocketClient.connect(path: sockPath1))
        defer { close(fd1) }
        XCTAssertTrue(LineWriter(fd: fd1).write(#"{"id":1,"method":"ping"}"#))
        XCTAssertEqual(started1.wait(timeout: .now() + 2.0), .success)

        let t0 = Date()
        srv1.shutdown(timeout: 2.0)
        let elapsed1 = Date().timeIntervalSince(t0)
        XCTAssertTrue(cleanupCompleted.value, "graceful shutdown must wait for cancellation cleanup to finish")
        XCTAssertLessThan(elapsed1, 1.5)
        XCTAssertFalse(FileManager.default.fileExists(atPath: sockPath1), "normal shutdown must unlink own socket")

        // 2. Uninterruptible task -> shutdown returns promptly at timeout instead of hanging.
        let sockPath2 = dir.appendingPathComponent("grace2.sock").path
        let started2 = DispatchSemaphore(value: 0)
        let releaseStuck = DispatchSemaphore(value: 0)
        defer { releaseStuck.signal() }
        let srv2 = SocketServer(
            path: sockPath2,
            defaultDirectory: dir.appendingPathComponent("def").path,
            requestHandler: { _ in
                started2.signal()
                await withCheckedContinuation { (cont: CheckedContinuation<Void, Never>) in
                    DispatchQueue.global().async {
                        _ = releaseStuck.wait(timeout: .now() + 5.0)
                        cont.resume()
                    }
                }
                return #"{"id":1,"result":{}}"#
            }
        )
        try srv2.start()
        let fd2 = try XCTUnwrap(SocketClient.connect(path: sockPath2))
        defer { close(fd2) }
        XCTAssertTrue(LineWriter(fd: fd2).write(#"{"id":1,"method":"ping"}"#))
        XCTAssertEqual(started2.wait(timeout: .now() + 2.0), .success)

        let t1 = Date()
        srv2.shutdown(timeout: 0.25)
        let elapsed2 = Date().timeIntervalSince(t1)
        XCTAssertGreaterThanOrEqual(elapsed2, 0.2)
        XCTAssertLessThan(elapsed2, 1.2)
    }

    func testStdioServerCancelsOnEOFAndSupportsGracefulShutdown() throws {
        // 1. Natural EOF cancels in-flight task and waits for cleanup before invoking onEOF.
        var inPipe: [Int32] = [-1, -1]
        var outPipe: [Int32] = [-1, -1]
        XCTAssertEqual(pipe(&inPipe), 0)
        XCTAssertEqual(pipe(&outPipe), 0)
        defer {
            close(inPipe[0])
            close(outPipe[0])
            close(outPipe[1])
        }

        let started = DispatchSemaphore(value: 0)
        let eofCalled = DispatchSemaphore(value: 0)
        let cleanedBeforeEOF = SyncFlag()
        let cleaned = SyncFlag()

        _ = StdioServer.startSession(
            inFD: inPipe[0],
            outFD: outPipe[1],
            disconnectGraceSeconds: 1.5,
            handler: { _ in
                started.signal()
                do {
                    try await Task.sleep(nanoseconds: 10_000_000_000)
                } catch {
                    try? await Task.sleep(nanoseconds: 40_000_000)
                    cleaned.value = true
                }
                return #"{"id":1,"result":{}}"#
            },
            onEOF: {
                cleanedBeforeEOF.value = cleaned.value
                eofCalled.signal()
            }
        )

        XCTAssertTrue(LineWriter(fd: inPipe[1]).write(#"{"id":1,"method":"ping"}"#))
        XCTAssertEqual(started.wait(timeout: .now() + 2.0), .success)
        close(inPipe[1])  // Simulate parent exit (stdin EOF).
        XCTAssertEqual(eofCalled.wait(timeout: .now() + 2.0), .success)
        XCTAssertTrue(cleanedBeforeEOF.value, "EOF teardown must wait for cancelled task cleanup before exiting")

        // 2. StdioServer.shutdown(timeout:) cancels task, waits for cleanup, and suppresses onEOF.
        var inPipe2: [Int32] = [-1, -1]
        var outPipe2: [Int32] = [-1, -1]
        XCTAssertEqual(pipe(&inPipe2), 0)
        XCTAssertEqual(pipe(&outPipe2), 0)
        defer {
            close(inPipe2[0])
            close(inPipe2[1])
            close(outPipe2[0])
            close(outPipe2[1])
        }

        let started2 = DispatchSemaphore(value: 0)
        let cleaned2 = SyncFlag()
        let eofUnexpected = SyncFlag()

        _ = StdioServer.startSession(
            inFD: inPipe2[0],
            outFD: outPipe2[1],
            handler: { _ in
                started2.signal()
                do {
                    try await Task.sleep(nanoseconds: 10_000_000_000)
                } catch {
                    cleaned2.value = true
                }
                return #"{"id":2,"result":{}}"#
            },
            onEOF: {
                eofUnexpected.value = true
            }
        )

        XCTAssertTrue(LineWriter(fd: inPipe2[1]).write(#"{"id":2,"method":"ping"}"#))
        XCTAssertEqual(started2.wait(timeout: .now() + 2.0), .success)
        StdioServer.shutdown(timeout: 1.5)
        XCTAssertTrue(cleaned2.value)
        XCTAssertFalse(eofUnexpected.value, "explicit StdioServer.shutdown must not invoke onEOF/exit(0)")
    }

    // MARK: #18 Resource bounds (line length, max connections, max in-flight, accept error recovery)

    func testLineBufferBoundedCheck() throws {
        let buf = LineBuffer()
        // Multiple short lines in one chunk whose sum exceeds limit are allowed as long as each line <= limit.
        let chunk = Data("{\"a\":1}\n{\"a\":2}\n{\"a\":3}\n".utf8)
        let parsed = try buf.appendChecked(chunk, maxLineBytes: 10)
        XCTAssertEqual(parsed, ["{\"a\":1}", "{\"a\":2}", "{\"a\":3}"])

        // Partial line without newline exceeding limit throws immediately.
        let buf2 = LineBuffer()
        XCTAssertThrowsError(try buf2.appendChecked(Data(repeating: 0x61, count: 17), maxLineBytes: 16)) { error in
            XCTAssertEqual(error as? LineBufferError, .lineTooLong(limit: 16))
        }
    }

    func testSocketServerDisconnectsOversizedLineAndEnforcesConnectionAndInFlightCaps() throws {
        let dir = try makeShortTempDir(mode: 0o700)
        defer { try? FileManager.default.removeItem(at: dir) }

        // 1. Oversized line disconnects offending client while server stays healthy for other clients.
        let sockLine = dir.appendingPathComponent("line.sock").path
        let srvLine = SocketServer(
            path: sockLine,
            defaultDirectory: dir.appendingPathComponent("def").path,
            maxLineBytes: 128
        )
        try srvLine.start()
        defer { srvLine.shutdown(timeout: 1.0) }

        let badFD = try XCTUnwrap(SocketClient.connect(path: sockLine))
        defer { close(badFD) }
        var tv = SocketClient.makeTimeval(2.0)
        setsockopt(badFD, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
        let oversized = Data(repeating: 0x41, count: 256)
        _ = oversized.withUnsafeBytes { Darwin.write(badFD, $0.baseAddress!, $0.count) }
        var readBuf = [UInt8](repeating: 0, count: 64)
        let n = read(badFD, &readBuf, readBuf.count)
        XCTAssertEqual(n, 0, "server must close connection when line length limit is exceeded")

        let pingAfter = try SocketClient.request(path: sockLine, method: "ping", timeout: 2.0)
        XCTAssertEqual(pingAfter["version"]?.stringValue, NexComputer.version)

        // 2. Max connections cap (2): 3rd connection rejected while 2 are open; works again after freeing one.
        let sockCap = dir.appendingPathComponent("cap.sock").path
        let srvCap = SocketServer(
            path: sockCap,
            defaultDirectory: dir.appendingPathComponent("def").path,
            maxConnections: 2
        )
        try srvCap.start()
        defer { srvCap.shutdown(timeout: 1.0) }

        let c1 = try XCTUnwrap(SocketClient.connect(path: sockCap))
        var c1Open = true
        let c2 = try XCTUnwrap(SocketClient.connect(path: sockCap))
        defer {
            if c1Open { close(c1) }
            close(c2)
        }

        // Wait until server registers both connections.
        let deadline = Date().addingTimeInterval(2.0)
        while srvCap.activeConnectionCount < 2 && Date() < deadline {
            Thread.sleep(forTimeInterval: 0.01)
        }
        XCTAssertEqual(srvCap.activeConnectionCount, 2)

        XCTAssertThrowsError(try SocketClient.request(path: sockCap, method: "ping", timeout: 1.0))

        // Close c1 and verify a new client can connect and ping.
        close(c1)
        c1Open = false
        let freeDeadline = Date().addingTimeInterval(2.0)
        while srvCap.activeConnectionCount >= 2 && Date() < freeDeadline {
            Thread.sleep(forTimeInterval: 0.01)
        }
        let okAfterFree = try SocketClient.request(path: sockCap, method: "ping", timeout: 2.0)
        XCTAssertEqual(okAfterFree["version"]?.stringValue, NexComputer.version)

        // 3. Max in-flight requests per connection (2): 3rd concurrent request gets too_many_requests error.
        let sockInf = dir.appendingPathComponent("inf.sock").path
        let releaseHandlers = DispatchSemaphore(value: 0)
        let enteredCount = SyncCounter()
        let twoEntered = DispatchSemaphore(value: 0)
        let srvInf = SocketServer(
            path: sockInf,
            defaultDirectory: dir.appendingPathComponent("def").path,
            maxInFlightPerConnection: 2,
            requestHandler: { line in
                if enteredCount.increment() == 2 {
                    twoEntered.signal()
                }
                let id = (try? JSONValue.parse(line))?["id"] ?? .null
                try? await Task.sleep(nanoseconds: 5_000_000_000)
                return Wire.resultLine(id: id, ["ok": .bool(true)])
            }
        )
        try srvInf.start()
        defer {
            releaseHandlers.signal()
            srvInf.shutdown(timeout: 1.0)
        }

        let infFD = try XCTUnwrap(SocketClient.connect(path: sockInf))
        defer { close(infFD) }
        var infTV = SocketClient.makeTimeval(2.0)
        setsockopt(infFD, SOL_SOCKET, SO_RCVTIMEO, &infTV, socklen_t(MemoryLayout<timeval>.size))
        let infWriter = LineWriter(fd: infFD)
        XCTAssertTrue(infWriter.write(#"{"id":1,"method":"ping"}"#))
        XCTAssertTrue(infWriter.write(#"{"id":2,"method":"ping"}"#))
        XCTAssertEqual(twoEntered.wait(timeout: .now() + 2.0), .success)

        // 3rd request while 2 are in-flight must get immediate too_many_requests error.
        XCTAssertTrue(infWriter.write(#"{"id":3,"method":"ping"}"#))
        let respLines = LineBuffer()
        var respBuf = [UInt8](repeating: 0, count: 4096)
        var gotLine: String?
        while gotLine == nil {
            let rn = read(infFD, &respBuf, respBuf.count)
            XCTAssertGreaterThan(rn, 0)
            gotLine = respLines.append(Data(respBuf[0 ..< rn])).first
        }
        let errObj = try JSONValue.parse(try XCTUnwrap(gotLine))
        XCTAssertEqual(errObj["id"]?.intValue, 3)
        XCTAssertEqual(errObj["error"]?["code"]?.stringValue, "too_many_requests")
        XCTAssertEqual(enteredCount.value, 2)
    }

    func testRecoverableAcceptErrorClassification() {
        XCTAssertTrue(SocketServer.isRecoverableAcceptError(EINTR))
        XCTAssertTrue(SocketServer.isRecoverableAcceptError(EAGAIN))
        XCTAssertTrue(SocketServer.isRecoverableAcceptError(ECONNABORTED))
        XCTAssertTrue(SocketServer.isRecoverableAcceptError(EMFILE))
        XCTAssertTrue(SocketServer.isRecoverableAcceptError(ENFILE))
        XCTAssertTrue(SocketServer.isRecoverableAcceptError(ENOBUFS))
        XCTAssertTrue(SocketServer.isRecoverableAcceptError(ENOMEM))

        XCTAssertFalse(SocketServer.isRecoverableAcceptError(EBADF))
        XCTAssertFalse(SocketServer.isRecoverableAcceptError(EINVAL))
        XCTAssertFalse(SocketServer.isRecoverableAcceptError(ENOTSOCK))
    }

    func testAsyncShutdownVariantsForSocketAndStdio() async throws {
        let dir = try makeShortTempDir(mode: 0o700)
        defer { try? FileManager.default.removeItem(at: dir) }

        let sockPath = dir.appendingPathComponent("async.sock").path
        let started = DispatchSemaphore(value: 0)
        let cleaned = SyncFlag()
        let srv = SocketServer(
            path: sockPath,
            defaultDirectory: dir.appendingPathComponent("def").path,
            requestHandler: { _ in
                started.signal()
                do {
                    try await Task.sleep(nanoseconds: 10_000_000_000)
                } catch {
                    cleaned.value = true
                }
                return #"{"id":1,"result":{}}"#
            }
        )
        try srv.start()
        let fd = try XCTUnwrap(SocketClient.connect(path: sockPath))
        defer { close(fd) }
        XCTAssertTrue(LineWriter(fd: fd).write(#"{"id":1,"method":"ping"}"#))
        XCTAssertEqual(started.wait(timeout: .now() + 2.0), .success)

        await srv.shutdownAsync(timeout: 2.0)
        XCTAssertTrue(cleaned.value)
        XCTAssertFalse(FileManager.default.fileExists(atPath: sockPath))

        var inPipe: [Int32] = [-1, -1]
        var outPipe: [Int32] = [-1, -1]
        XCTAssertEqual(pipe(&inPipe), 0)
        XCTAssertEqual(pipe(&outPipe), 0)
        defer {
            close(inPipe[0]); close(inPipe[1])
            close(outPipe[0]); close(outPipe[1])
        }
        let stdioStarted = DispatchSemaphore(value: 0)
        let stdioCleaned = SyncFlag()
        let eofCalled = SyncFlag()
        _ = StdioServer.startSession(
            inFD: inPipe[0],
            outFD: outPipe[1],
            handler: { _ in
                stdioStarted.signal()
                do {
                    try await Task.sleep(nanoseconds: 10_000_000_000)
                } catch {
                    stdioCleaned.value = true
                }
                return #"{"id":1,"result":{}}"#
            },
            onEOF: { eofCalled.value = true }
        )
        XCTAssertTrue(LineWriter(fd: inPipe[1]).write(#"{"id":1,"method":"ping"}"#))
        XCTAssertEqual(stdioStarted.wait(timeout: .now() + 2.0), .success)

        await StdioServer.shutdownAsync(timeout: 2.0)
        XCTAssertTrue(stdioCleaned.value)
        XCTAssertFalse(eofCalled.value)
    }
}
