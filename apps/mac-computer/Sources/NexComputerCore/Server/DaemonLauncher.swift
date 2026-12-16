import Foundation

public struct CodeSignSummary: Equatable, Sendable {
    public let identifier: String?
    public let authorities: [String]
    public let signature: String?
    public let isAdHoc: Bool
    public let rawError: String?

    public var summaryLine: String {
        if let rawError { return "unsigned or unreadable (\(rawError))" }
        var parts: [String] = []
        if let identifier { parts.append("id=\(identifier)") }
        if !authorities.isEmpty {
            parts.append("authority=\(authorities.joined(separator: " / "))")
        } else if let signature {
            parts.append("signature=\(signature)")
        }
        if isAdHoc && !parts.contains(where: { $0.contains("adhoc") }) {
            parts.append("adhoc")
        }
        return parts.isEmpty ? "unknown" : parts.joined(separator: ", ")
    }
}

/// Locates `NexComputer.app` and launches the standalone daemon via LaunchServices (`open -n -g -a <app> --args serve`).
public enum DaemonLauncher {
    /// Resolution order (per spec):
    /// 1. Enclosing `.app` bundle of the current executable (after resolving symlinks).
    /// 2. `NEX_COMPUTER_APP` environment variable.
    /// 3. `~/Applications/NexComputer.app`.
    /// 4. `/Applications/NexComputer.app`.
    public static func locateApp(
        executablePath: String = Bundle.main.executablePath ?? CommandLine.arguments[0],
        environment: [String: String] = ProcessInfo.processInfo.environment,
        homeDirectory: String = NSHomeDirectory(),
        resolveSymlinks: (String) -> String = { URL(fileURLWithPath: $0).resolvingSymlinksInPath().path },
        fileExists: (String) -> Bool = { FileManager.default.fileExists(atPath: $0) }
    ) -> String? {
        let resolvedExec = resolveSymlinks(executablePath)
        if let bundlePath = enclosingAppBundle(for: resolvedExec), fileExists(bundlePath) {
            return bundlePath
        }
        if let bundlePath = enclosingAppBundle(for: executablePath), fileExists(bundlePath) {
            return bundlePath
        }

        if let envPath = environment["NEX_COMPUTER_APP"]?.trimmingCharacters(in: .whitespacesAndNewlines), !envPath.isEmpty {
            let expanded = (envPath as NSString).expandingTildeInPath
            if fileExists(expanded) {
                return expanded
            }
        }

        let userApp = (homeDirectory as NSString).appendingPathComponent("Applications/NexComputer.app")
        if fileExists(userApp) {
            return userApp
        }

        let systemApp = "/Applications/NexComputer.app"
        if fileExists(systemApp) {
            return systemApp
        }

        return nil
    }

    /// Extracts `/path/to/Foo.app` from `/path/to/Foo.app/Contents/MacOS/nex-computer`.
    public static func enclosingAppBundle(for executablePath: String) -> String? {
        let url = URL(fileURLWithPath: executablePath).standardizedFileURL
        let components = url.pathComponents
        guard components.count >= 4 else { return nil }
        for i in stride(from: components.count - 3, through: 1, by: -1) {
            if components[i].lowercased().hasSuffix(".app"),
               i + 2 < components.count,
               components[i + 1] == "Contents",
               components[i + 2] == "MacOS"
            {
                let prefix = components[0 ... i]
                return NSString.path(withComponents: Array(prefix))
            }
        }
        return nil
    }

    /// Ensures a daemon is listening on `socketPath`. Launches `NexComputer.app` via LaunchServices only when
    /// using the default socket (`explicitSocket == false`) and `noLaunch == false`.
    public static func ensureRunning(
        socketPath: String,
        explicitSocket: Bool,
        noLaunch: Bool,
        timeoutSeconds: TimeInterval = 8.0
    ) throws {
        if SocketClient.isAlive(path: socketPath) { return }
        if explicitSocket || noLaunch { return }

        guard let appPath = locateApp() else {
            throw ToolError(
                "daemon_unreachable",
                "no nex-computer daemon running at \(socketPath) and NexComputer.app was not found (run scripts/install.sh or set NEX_COMPUTER_APP)"
            )
        }

        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: "/usr/bin/open")
        // -n: a running instance on another socket would otherwise be activated and `serve` dropped.
        proc.arguments = ["-n", "-g", "-a", appPath, "--args", "serve"]
        proc.standardOutput = FileHandle.nullDevice
        let errPipe = Pipe()
        proc.standardError = errPipe
        do {
            try proc.run()
            proc.waitUntilExit()
        } catch {
            throw ToolError("daemon_unreachable", "failed to run /usr/bin/open for \(appPath): \(error.localizedDescription)")
        }

        if proc.terminationStatus != 0 {
            let errText = String(data: errPipe.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8)?
                .trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            throw ToolError("daemon_unreachable", "open -n -g -a \(appPath) exited \(proc.terminationStatus): \(errText)")
        }

        let deadline = Date().addingTimeInterval(timeoutSeconds)
        while Date() < deadline {
            if SocketClient.isAlive(path: socketPath) { return }
            Thread.sleep(forTimeInterval: 0.1)
        }
        throw ToolError(
            "daemon_unreachable",
            "launched \(appPath) via LaunchServices, but daemon did not answer at \(socketPath) within \(Int(timeoutSeconds))s"
        )
    }

    /// Runs `codesign -dv` on `appPath` and extracts a concise summary.
    public static func inspectCodeSign(appPath: String) -> CodeSignSummary {
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: "/usr/bin/codesign")
        proc.arguments = ["-dvv", appPath]
        proc.standardOutput = FileHandle.nullDevice
        let errPipe = Pipe()
        proc.standardError = errPipe
        do {
            try proc.run()
            proc.waitUntilExit()
        } catch {
            return CodeSignSummary(identifier: nil, authorities: [], signature: nil, isAdHoc: false, rawError: error.localizedDescription)
        }
        let text = String(data: errPipe.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8) ?? ""
        if proc.terminationStatus != 0 {
            let firstLine = text.split(separator: "\n").first.map(String.init) ?? "codesign exit \(proc.terminationStatus)"
            return CodeSignSummary(identifier: nil, authorities: [], signature: nil, isAdHoc: false, rawError: firstLine)
        }
        return parseCodeSignOutput(text)
    }

    public static func parseCodeSignOutput(_ output: String) -> CodeSignSummary {
        var identifier: String?
        var authorities: [String] = []
        var signature: String?
        for rawLine in output.split(separator: "\n") {
            let line = rawLine.trimmingCharacters(in: .whitespaces)
            if line.hasPrefix("Identifier=") {
                identifier = String(line.dropFirst("Identifier=".count))
            } else if line.hasPrefix("Authority=") {
                authorities.append(String(line.dropFirst("Authority=".count)))
            } else if line.hasPrefix("Signature=") {
                signature = String(line.dropFirst("Signature=".count))
            }
        }
        let isAdHoc = signature?.lowercased() == "adhoc" || (authorities.isEmpty && signature != nil)
        return CodeSignSummary(identifier: identifier, authorities: authorities, signature: signature, isAdHoc: isAdHoc, rawError: nil)
    }
}
