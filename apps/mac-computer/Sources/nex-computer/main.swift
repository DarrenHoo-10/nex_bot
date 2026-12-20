import AppKit
import NexComputerCore

// nex-computer — NexBot's macOS computer-use driver.
//
//   nex-computer                                    (launched by LaunchServices) same as `serve`
//   nex-computer serve [--socket P] [--pid-file F]
//   nex-computer stdio                              embedded transport (NexBot): wire protocol on stdin/stdout
//   nex-computer mcp [--socket P] [--no-launch]     MCP JSON-RPC 2.0 server over stdio
//   nex-computer call [--socket P] [--no-launch] [--json] <tool> [<args-json> | -]
//   nex-computer list-tools [--socket P] [--no-launch]
//   nex-computer describe [--json] <tool>
//   nex-computer ping [--socket P] [--no-launch]
//   nex-computer doctor [--socket P]
//   nex-computer version

func fail(_ message: String, code: Int32 = 1) -> Never {
    FileHandle.standardError.write(Data("nex-computer: \(message)\n".utf8))
    exit(code)
}

func option(_ name: String, in args: inout [String]) -> String? {
    guard let i = args.firstIndex(of: name) else { return nil }
    guard i + 1 < args.count else { fail("\(name) needs a value", code: 2) }
    let v = args[i + 1]
    args.removeSubrange(i ... i + 1)
    return v
}

func flag(_ name: String, in args: inout [String]) -> Bool {
    guard let i = args.firstIndex(of: name) else { return false }
    args.remove(at: i)
    return true
}

func printUsage() {
    let text = """
    nex-computer \(NexComputer.version) — macOS computer-use driver

    Usage:
      nex-computer                                    LaunchServices entry (same as serve on default socket)
      nex-computer serve [--socket P] [--pid-file F]  Run Unix socket daemon
      nex-computer stdio                              Run embedded line-delimited wire protocol on stdio
      nex-computer mcp [--socket P] [--no-launch]     Run MCP JSON-RPC 2.0 server over stdio
      nex-computer call [--socket P] [--no-launch] [--json] <tool> [<args-json> | -]
      nex-computer list-tools [--socket P] [--no-launch]
      nex-computer describe [--json] <tool>           Show tool description and JSON schema
      nex-computer ping [--socket P] [--no-launch]    Check daemon health
      nex-computer doctor [--socket P]                Diagnose daemon, app signature, and permissions
      nex-computer version                            Print version
    """
    print(text)
}

/// Runs the AppKit main loop as a faceless accessory process (needed for event taps and AppKit APIs).
func runApp() -> Never {
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    app.run()
    exit(0)
}

nonisolated(unsafe) var servingServer: SocketServer?
nonisolated(unsafe) var signalSources: [DispatchSourceSignal] = []

/// SIGTERM/SIGINT: stop taking requests, cancel in-flight tools (so drags release and focus is restored),
/// wait up to 2 s, then exit. Runs off the main queue so tools finishing on the main actor are not blocked.
func installSignalHandlers(_ shutdown: @escaping () -> Void) {
    signal(SIGTERM, SIG_IGN)
    signal(SIGINT, SIG_IGN)
    for sig in [SIGTERM, SIGINT] {
        let source = DispatchSource.makeSignalSource(signal: sig, queue: .global(qos: .userInitiated))
        source.setEventHandler {
            shutdown()
            exit(0)
        }
        source.resume()
        signalSources.append(source)
    }
}

func runDoctor(socketPath: String) {
    var fixes: [String] = []
    print("version: \(NexComputer.version)")

    let appPath = DaemonLauncher.locateApp()
    if let appPath {
        print("app: \(appPath)")
        let sig = DaemonLauncher.inspectCodeSign(appPath: appPath)
        print("codesign: \(sig.summaryLine)")
        if let rawErr = sig.rawError {
            fixes.append("App 签名无效（\(rawErr)）：请使用 scripts/bundle.sh 重新打包签名。")
        } else if sig.isAdHoc {
            fixes.append("当前为 ad-hoc 签名，重编译后 macOS 授权可能失效；建议使用 NEXCOMP_SIGN_IDENTITY 固定证书重签。")
        }
    } else {
        print("app: not found")
        fixes.append("未找到 NexComputer.app：请运行 scripts/install.sh 安装，或设置环境变量 NEX_COMPUTER_APP。")
    }

    do {
        let ping = try SocketClient.request(path: socketPath, method: "ping", timeout: 3)
        let pid = ping["pid"]?.intValue ?? 0
        let mode = ping["mode"]?.stringValue ?? "unknown"
        let bundleId = ping["bundle_id"]?.stringValue ?? "none"
        print("daemon: running (pid=\(pid), mode=\(mode), bundle_id=\(bundleId), socket=\(socketPath))")

        var ax = ping["permissions"]?["accessibility"]?.boolValue ?? false
        var sr = ping["permissions"]?["screen_recording"]?.boolValue ?? false
        var capturable: Bool? = nil
        var probeErr: String? = nil

        if let permRes = try? SocketClient.request(
            path: socketPath,
            method: "tools/call",
            params: ["name": "check_permissions", "arguments": ["prompt": false]],
            timeout: 8
        ), let structured = permRes["structured"] {
            ax = structured["accessibility"]?.boolValue ?? ax
            sr = structured["screen_recording"]?.boolValue ?? sr
            capturable = structured["screen_recording_capturable"]?.boolValue
            probeErr = structured["screen_recording_probe_error"]?.stringValue
        }

        print("permissions.accessibility: \(ax ? "granted" : "MISSING")")
        print("permissions.screen_recording: \(sr ? "granted" : "MISSING")")
        if let capturable {
            var line = "permissions.screen_recording_capturable: \(capturable ? "ok" : "MISSING")"
            if let probeErr, !capturable { line += " (\(probeErr))" }
            print(line)
        }

        if !ax {
            fixes.append("缺少辅助功能权限：在「系统设置 → 隐私与安全性 → 辅助功能」中开启 NexComputer.app。")
        }
        if !sr || capturable == false {
            fixes.append("缺少录屏权限或无法截屏：在「系统设置 → 隐私与安全性 → 录屏与系统录音」中开启 NexComputer.app，开启后重启守护进程。")
        }
    } catch {
        print("daemon: not running (socket=\(socketPath))")
        print("permissions: unknown (daemon not running; macOS grants belong to NexComputer.app)")
        if let appPath {
            fixes.append("守护进程未运行：执行 `open -n -g -a \"\(appPath)\" --args serve` 启动，或运行 `nex-computer ping` 自动拉起。")
        } else {
            fixes.append("守护进程未运行：先安装 NexComputer.app，再运行 `nex-computer ping` 自动拉起。")
        }
    }

    if fixes.isEmpty {
        print("status: ok")
    } else {
        print("status: action needed")
        for (idx, fix) in fixes.enumerated() {
            print("fix \(idx + 1): \(fix)")
        }
    }
}

var argv = Array(CommandLine.arguments.dropFirst()).filter { !$0.hasPrefix("-psn_") }
let command = argv.isEmpty ? "serve" : argv.removeFirst()

switch command {
case "serve":
    let explicitSocket = option("--socket", in: &argv)
    let socketPath = explicitSocket ?? Wire.defaultSocketPath
    let pidFile = option("--pid-file", in: &argv)
    signal(SIGPIPE, SIG_IGN)
    let server = SocketServer(path: socketPath)
    do {
        try server.start()
    } catch let err as ToolError where err.code == "socket_in_use" && explicitSocket == nil {
        // Default socket already has a live daemon (e.g. duplicate LaunchServices / auto-launch): exit quietly.
        exit(0)
    } catch {
        fail("\(error)")
    }
    if let pidFile {
        try? "\(ProcessInfo.processInfo.processIdentifier)\n".write(toFile: pidFile, atomically: true, encoding: .utf8)
    }
    servingServer = server
    atexit { servingServer?.cleanupSocket() }  // removes the socket only if it is still the one we bound
    installSignalHandlers { server.shutdown(timeout: 2.0) }
    InputGuard.shared.start()  // double-Esc emergency stop for write tools
    FileHandle.standardError.write(Data("nex-computer \(NexComputer.version) serving \(socketPath)\n".utf8))
    runApp()

case "stdio":
    signal(SIGPIPE, SIG_IGN)
    StdioServer.start()
    installSignalHandlers { StdioServer.shutdown(timeout: 2.0) }
    InputGuard.shared.start()
    runApp()

case "mcp":
    let rawSocket = option("--socket", in: &argv)
    let noLaunch = flag("--no-launch", in: &argv)
    let socketPath = rawSocket ?? Wire.defaultSocketPath
    let backend = SocketMCPBackend(socketPath: socketPath, explicitSocket: rawSocket != nil, noLaunch: noLaunch)
    MCPServer.run(backend: backend)

case "call":
    let rawSocket = option("--socket", in: &argv)
    let noLaunch = flag("--no-launch", in: &argv)
    let rawJSON = flag("--json", in: &argv)
    let socketPath = rawSocket ?? Wire.defaultSocketPath
    guard !argv.isEmpty else { fail("usage: nex-computer call [--socket P] [--no-launch] [--json] <tool> [<args-json> | -]", code: 2) }
    let tool = argv.removeFirst()
    var argText = argv.first ?? "{}"
    if argText == "-" { argText = String(data: FileHandle.standardInput.readDataToEndOfFile(), encoding: .utf8) ?? "{}" }
    let args: JSONValue
    do { args = try JSONValue.parse(argText) } catch { fail("arguments are not valid JSON", code: 2) }
    do {
        try DaemonLauncher.ensureRunning(socketPath: socketPath, explicitSocket: rawSocket != nil, noLaunch: noLaunch)
        let result = try SocketClient.request(
            path: socketPath,
            method: "tools/call",
            params: ["name": .string(tool), "arguments": args]
        )
        if rawJSON {
            print(result.serialized())
        } else {
            print(result["text"]?.stringValue ?? "")
            if result["completion"]?.intValue == 2 {
                print("completion: unknown (input may have been partly delivered; observe again before retrying)")
            }
            if let s = result["structured"], !s.isNull { print(s.serialized(pretty: true)) }
            for (i, img) in (result["images"]?.arrayValue ?? []).enumerated() {
                guard let b64 = img["dataBase64"]?.stringValue, let data = Data(base64Encoded: b64) else { continue }
                let ext = img["mimeType"]?.stringValue == "image/png" ? "png" : "jpg"
                let dir = FileManager.default.temporaryDirectory.appendingPathComponent("nex-computer")
                try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
                let url = dir.appendingPathComponent("\(tool)-\(Int(Date().timeIntervalSince1970 * 1000))-\(i).\(ext)")
                try? data.write(to: url)
                print("image: \(url.path)")
            }
        }
        exit(result["isError"]?.boolValue == true ? 3 : 0)
    } catch {
        fail("\(error)")
    }

case "list-tools":
    let rawSocket = option("--socket", in: &argv)
    let noLaunch = flag("--no-launch", in: &argv)
    let socketPath = rawSocket ?? Wire.defaultSocketPath
    do {
        try DaemonLauncher.ensureRunning(socketPath: socketPath, explicitSocket: rawSocket != nil, noLaunch: noLaunch)
        let r = try SocketClient.request(path: socketPath, method: "tools/list")
        print(r.serialized(pretty: true))
    } catch { fail("\(error)") }

case "describe":
    let rawJSON = flag("--json", in: &argv)
    guard let name = argv.first, !name.isEmpty else {
        fail("usage: nex-computer describe [--json] <tool>", code: 2)
    }
    guard let spec = ToolRegistry.spec(name) else {
        let names = ToolRegistry.all.map(\.name).joined(separator: ", ")
        fail("unknown tool '\(name)'. available: \(names)", code: 2)
    }
    if rawJSON {
        print(spec.listing.serialized(pretty: true))
    } else {
        print("name: \(spec.name)")
        print("mode: \(spec.isWrite ? "write" : "read")")
        print("description:\n\(spec.description)")
        print("\ninputSchema:\n\(spec.inputSchema.serialized(pretty: true))")
    }

case "ping":
    let rawSocket = option("--socket", in: &argv)
    let noLaunch = flag("--no-launch", in: &argv)
    let socketPath = rawSocket ?? Wire.defaultSocketPath
    do {
        try DaemonLauncher.ensureRunning(socketPath: socketPath, explicitSocket: rawSocket != nil, noLaunch: noLaunch)
        let r = try SocketClient.request(path: socketPath, method: "ping", timeout: 5)
        print(r.serialized(pretty: true))
    } catch { fail("\(error)") }

case "doctor":
    let rawSocket = option("--socket", in: &argv)
    let socketPath = rawSocket ?? Wire.defaultSocketPath
    runDoctor(socketPath: socketPath)

case "version", "--version":
    print("nex-computer \(NexComputer.version)")

case "help", "--help", "-h":
    printUsage()

default:
    fail("unknown command \(command)", code: 2)
}
