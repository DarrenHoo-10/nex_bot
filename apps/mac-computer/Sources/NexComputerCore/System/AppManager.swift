import AppKit
import Foundation

/// Snapshot of a live process used as input to `AppCatalog.merge`.
public struct RunningAppRecord: Equatable, Sendable {
    public let name: String
    public let bundleId: String?
    public let pid: Int
    public let active: Bool
    public let launchPath: String?
    public let isRegular: Bool

    public init(name: String, bundleId: String?, pid: Int, active: Bool, launchPath: String?, isRegular: Bool) {
        self.name = name
        self.bundleId = bundleId
        self.pid = pid
        self.active = active
        self.launchPath = launchPath
        self.isRegular = isRegular
    }
}

/// Metadata of an installed `.app` bundle on disk.
public struct InstalledAppRecord: Equatable, Sendable {
    public let name: String
    public let bundleId: String?
    public let launchPath: String

    public init(name: String, bundleId: String?, launchPath: String) {
        self.name = name
        self.bundleId = bundleId
        self.launchPath = launchPath
    }
}

/// Unified entry returned by `list_apps`.
public struct AppEntry: Equatable, Sendable {
    public let name: String
    public let bundleId: String?
    public let pid: Int
    public let running: Bool
    public let active: Bool
    public let launchPath: String?
    public let kind: String

    public init(name: String, bundleId: String?, pid: Int, running: Bool, active: Bool, launchPath: String?, kind: String = "desktop") {
        self.name = name
        self.bundleId = bundleId
        self.pid = pid
        self.running = running
        self.active = active
        self.launchPath = launchPath
        self.kind = kind
    }

    public var json: JSONValue {
        var obj: [String: JSONValue] = [
            "name": .string(name),
            "pid": .int(pid),
            "running": .bool(running),
            "active": .bool(active),
            "kind": .string(kind),
        ]
        if let bundleId, !bundleId.isEmpty {
            obj["bundle_id"] = .string(bundleId)
        }
        if let launchPath, !launchPath.isEmpty {
            obj["launch_path"] = .string(launchPath)
        }
        return .object(obj)
    }

    public var textLine: String {
        let state = active ? "active" : (running ? "running" : "stopped")
        var parts = ["pid=\(pid)", "[\(state)]", name]
        if let bundleId, !bundleId.isEmpty {
            parts.append("(\(bundleId))")
        }
        if let launchPath, !launchPath.isEmpty {
            parts.append(launchPath)
        }
        return parts.joined(separator: " ")
    }
}

public enum AppCatalog {
    public static func defaultSearchDirectories(homeDirectory: String = NSHomeDirectory()) -> [String] {
        [
            "/Applications",
            "/Applications/Utilities",
            "/System/Applications",
            "/System/Applications/Utilities",
            (homeDirectory as NSString).appendingPathComponent("Applications"),
        ]
    }

    private static func normalizedPath(_ path: String?) -> String? {
        guard let path, !path.isEmpty else { return nil }
        return URL(fileURLWithPath: path).standardizedFileURL.path.lowercased()
    }

    private static func normalizedBundleId(_ id: String?) -> String? {
        guard let id, !id.isEmpty else { return nil }
        return id.lowercased()
    }

    /// Pure merge & deduplication logic for `list_apps`:
    /// - Keeps all live regular apps (supports multiple instances with distinct pids).
    /// - Fills in missing `launchPath` from installed bundles when available.
    /// - Adds installed bundles not already covered by regular running entries; if an installed bundle is currently
    ///   running as a non-regular (accessory/menu-bar) process, reflects its live pid.
    /// - Deduplicates installed bundles by normalized bundle_id and normalized path.
    /// - Orders running apps first (active first), then stopped apps, alphabetically by name.
    public static func merge(running: [RunningAppRecord], installed: [InstalledAppRecord]) -> [AppEntry] {
        var installedByBundle: [String: InstalledAppRecord] = [:]
        var installedByPath: [String: InstalledAppRecord] = [:]
        for app in installed {
            if let bid = normalizedBundleId(app.bundleId), installedByBundle[bid] == nil {
                installedByBundle[bid] = app
            }
            if let p = normalizedPath(app.launchPath), installedByPath[p] == nil {
                installedByPath[p] = app
            }
        }

        var allRunningByBundle: [String: RunningAppRecord] = [:]
        var allRunningByPath: [String: RunningAppRecord] = [:]
        for proc in running where proc.pid > 0 {
            if let bid = normalizedBundleId(proc.bundleId), allRunningByBundle[bid] == nil {
                allRunningByBundle[bid] = proc
            }
            if let p = normalizedPath(proc.launchPath), allRunningByPath[p] == nil {
                allRunningByPath[p] = proc
            }
        }

        var entries: [AppEntry] = []
        var seenBundleIds: Set<String> = []
        var seenPaths: Set<String> = []
        var seenPids: Set<Int> = []

        for proc in running where proc.isRegular && proc.pid > 0 {
            if seenPids.contains(proc.pid) { continue }
            seenPids.insert(proc.pid)

            let bid = normalizedBundleId(proc.bundleId)
            let normPath = normalizedPath(proc.launchPath)
            let matchedInstalled = (bid.flatMap { installedByBundle[$0] }) ?? (normPath.flatMap { installedByPath[$0] })
            let resolvedPath = proc.launchPath ?? matchedInstalled?.launchPath
            let resolvedName = proc.name.isEmpty ? (matchedInstalled?.name ?? "pid:\(proc.pid)") : proc.name

            entries.append(AppEntry(
                name: resolvedName,
                bundleId: proc.bundleId ?? matchedInstalled?.bundleId,
                pid: proc.pid,
                running: true,
                active: proc.active,
                launchPath: resolvedPath
            ))
            if let bid { seenBundleIds.insert(bid) }
            if let p = normalizedPath(resolvedPath) { seenPaths.insert(p) }
            if let p = normPath { seenPaths.insert(p) }
        }

        for app in installed {
            let bid = normalizedBundleId(app.bundleId)
            let normPath = normalizedPath(app.launchPath)
            if let bid, seenBundleIds.contains(bid) { continue }
            if let normPath, seenPaths.contains(normPath) { continue }

            let live = (bid.flatMap { allRunningByBundle[$0] }) ?? (normPath.flatMap { allRunningByPath[$0] })
            if let live, !seenPids.contains(live.pid) {
                seenPids.insert(live.pid)
                entries.append(AppEntry(
                    name: app.name.isEmpty ? live.name : app.name,
                    bundleId: app.bundleId ?? live.bundleId,
                    pid: live.pid,
                    running: true,
                    active: live.active,
                    launchPath: app.launchPath
                ))
            } else {
                entries.append(AppEntry(
                    name: app.name,
                    bundleId: app.bundleId,
                    pid: 0,
                    running: false,
                    active: false,
                    launchPath: app.launchPath
                ))
            }
            if let bid { seenBundleIds.insert(bid) }
            if let normPath { seenPaths.insert(normPath) }
        }

        return entries.sorted { a, b in
            if a.running != b.running { return a.running && !b.running }
            if a.active != b.active { return a.active && !b.active }
            let cmp = a.name.localizedCaseInsensitiveCompare(b.name)
            if cmp != .orderedSame { return cmp == .orderedAscending }
            if a.pid != b.pid { return a.pid < b.pid }
            return (a.launchPath ?? "") < (b.launchPath ?? "")
        }
    }

    public static func scanInstalledApps(directories: [String] = defaultSearchDirectories()) -> [InstalledAppRecord] {
        let fm = FileManager.default
        var results: [InstalledAppRecord] = []
        for dir in directories {
            var isDir: ObjCBool = false
            guard fm.fileExists(atPath: dir, isDirectory: &isDir), isDir.boolValue else { continue }
            guard let items = try? fm.contentsOfDirectory(
                at: URL(fileURLWithPath: dir),
                includingPropertiesForKeys: [.isDirectoryKey],
                options: [.skipsHiddenFiles]
            ) else { continue }
            for url in items where url.pathExtension.lowercased() == "app" {
                let bundle = Bundle(url: url)
                let bundleId = bundle?.bundleIdentifier
                let displayName = (bundle?.object(forInfoDictionaryKey: "CFBundleDisplayName") as? String)
                    .flatMap { $0.isEmpty ? nil : $0 }
                let bundleName = (bundle?.object(forInfoDictionaryKey: "CFBundleName") as? String)
                    .flatMap { $0.isEmpty ? nil : $0 }
                let fallback = url.deletingPathExtension().lastPathComponent
                let name = displayName ?? bundleName ?? fallback
                results.append(InstalledAppRecord(name: name, bundleId: bundleId, launchPath: url.path))
            }
        }
        return results
    }

    public static func listApps() async -> [AppEntry] {
        let running: [RunningAppRecord] = await MainActor.run {
            let frontPid = NSWorkspace.shared.frontmostApplication?.processIdentifier
            return NSWorkspace.shared.runningApplications.compactMap { app in
                guard !app.isTerminated, app.processIdentifier > 0 else { return nil }
                let isFront = app.isActive || (frontPid != nil && app.processIdentifier == frontPid)
                return RunningAppRecord(
                    name: app.localizedName ?? "",
                    bundleId: app.bundleIdentifier,
                    pid: Int(app.processIdentifier),
                    active: isFront,
                    launchPath: app.bundleURL?.path,
                    isRegular: app.activationPolicy == .regular
                )
            }
        }
        let installed = scanInstalledApps()
        return merge(running: running, installed: installed)
    }

    /// Validates `urls` passed to `launch_app`: allows only `http`/`https` URLs and existing local file/folder paths.
    public static func validateLaunchURLs(
        _ raw: [String],
        fileExists: (String) -> Bool = { FileManager.default.fileExists(atPath: $0) }
    ) throws -> [URL] {
        var out: [URL] = []
        for item in raw {
            let trimmed = item.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmed.isEmpty else {
                throw ToolError.invalid("urls must not contain empty strings")
            }
            let lower = trimmed.lowercased()
            if lower.hasPrefix("http://") || lower.hasPrefix("https://") {
                guard let url = URL(string: trimmed), let host = url.host, !host.isEmpty else {
                    throw ToolError.invalid("invalid http(s) URL: \(trimmed)")
                }
                out.append(url)
                continue
            }
            if lower.hasPrefix("file://") {
                guard let components = URLComponents(string: trimmed),
                      components.scheme?.lowercased() == "file",
                      components.user == nil,
                      components.password == nil,
                      components.port == nil,
                      components.query == nil,
                      components.fragment == nil
                else {
                    throw ToolError.invalid("invalid file URL: \(trimmed)")
                }
                let host = components.host ?? ""
                guard host.isEmpty || host.lowercased() == "localhost" else {
                    throw ToolError.invalid("file URL must not specify a remote host: \(trimmed)")
                }
                let path = components.path
                guard path.hasPrefix("/"), !path.contains("\0") else {
                    throw ToolError.invalid("invalid local file URL path: \(trimmed)")
                }
                let localURL = URL(fileURLWithPath: path).standardizedFileURL
                guard localURL.isFileURL, fileExists(localURL.path) else {
                    throw ToolError.invalid("local path does not exist: \(localURL.path)")
                }
                out.append(localURL)
                continue
            }
            if hasOtherURLScheme(trimmed) {
                throw ToolError.invalid("unsupported URL scheme in '\(trimmed)'; only http, https, and existing local paths are allowed")
            }
            let expanded = (trimmed as NSString).expandingTildeInPath
            guard !expanded.contains("\0") else {
                throw ToolError.invalid("invalid local path: \(trimmed)")
            }
            let localURL = URL(fileURLWithPath: expanded).standardizedFileURL
            guard localURL.isFileURL, fileExists(localURL.path) else {
                throw ToolError.invalid("local path does not exist: \(trimmed)")
            }
            out.append(localURL)
        }
        return out
    }

    private static func hasOtherURLScheme(_ s: String) -> Bool {
        guard let colon = s.firstIndex(of: ":") else { return false }
        let prefix = s[..<colon]
        guard let first = prefix.first, first.isLetter else { return false }
        return prefix.allSatisfy { $0.isLetter || $0.isNumber || $0 == "+" || $0 == "-" || $0 == "." }
    }
}

public enum AppLauncherTool {
    struct LaunchedProcessInfo {
        let pid: pid_t
        let bundleId: String?
        let name: String
        let isTerminated: () -> Bool
    }

    /// Checks `checkBeforeOpen` and immediately starts the LaunchServices open request in the same `MainActor`
    /// synchronous turn (via `withCheckedThrowingContinuation`), leaving no cross-executor scheduling gap.
    @MainActor
    static func invokeOpenOnMain<App>(
        checkBeforeOpen: () throws -> Void,
        startOpen: (@escaping (Result<App, Error>) -> Void) -> Void
    ) async throws -> App {
        try await withCheckedThrowingContinuation { continuation in
            do {
                try checkBeforeOpen()
            } catch {
                continuation.resume(throwing: error)
                return
            }
            startOpen { result in
                continuation.resume(with: result)
            }
        }
    }

    /// Rejects protected targets before invoking LaunchServices (`completion: 1`).
    /// Covers resolved/requested bundle IDs (including `creates_new_application_instance` and URL paths)
    /// as well as protected running PIDs when an existing instance would be reused.
    static func assertLaunchTargetNotProtected(
        requestedBundleId: String?,
        resolvedBundleId: String?,
        existingInstance: LaunchedProcessInfo?,
        willReuseExistingInstance: Bool,
        isProtectedBundleID: (String?) -> Bool = Apps.isProtectedBundleID,
        isProtectedPID: (pid_t) -> Bool = Apps.isProtectedPID
    ) throws {
        if isProtectedBundleID(requestedBundleId) || isProtectedBundleID(resolvedBundleId) {
            throw Apps.selfTargetError()
        }
        if willReuseExistingInstance, let existing = existingInstance {
            if isProtectedBundleID(existing.bundleId) || isProtectedPID(existing.pid) {
                throw Apps.selfTargetError()
            }
        }
    }

    /// Rejects a protected target discovered only after LaunchServices already executed (`completion: 2`).
    static func assertLaunchedProcessNotProtected(
        launched: LaunchedProcessInfo,
        resolvedBundleId: String?,
        selfActivationSuppressed: Bool?,
        isProtectedBundleID: (String?) -> Bool = Apps.isProtectedBundleID,
        isProtectedPID: (pid_t) -> Bool = Apps.isProtectedPID
    ) throws {
        if isProtectedBundleID(launched.bundleId) || isProtectedPID(launched.pid) {
            var structured: [String: JSONValue] = [
                "pid": .int(Int(launched.pid)),
                "bundle_id": .from(launched.bundleId ?? resolvedBundleId),
                "name": .string(launched.name),
                "already_running": .bool(false),
            ]
            if let selfActivationSuppressed {
                structured["self_activation_suppressed"] = .bool(selfActivationSuppressed)
            }
            throw ToolError(
                "self_target",
                "nex-computer does not operate NexBot or its own process",
                structured: .object(structured),
                completion: 2
            )
        }
    }

    public static func launch(
        bundleId: String?,
        name: String?,
        path: String?,
        urls: [String]?,
        createsNewInstance: Bool
    ) async throws -> ToolResult {
        let ticket = try ExecutionContext.activeWriteTicket()
        return try await runLaunch(
            bundleId: bundleId,
            name: name,
            path: path,
            urls: urls,
            createsNewInstance: createsNewInstance,
            resolveApp: { try await resolveApplication(bundleId: $0, name: $1, path: $2) },
            findRunningApp: { bid, url, explicit in
                guard let app = await findRunning(bundleId: bid, appURL: url, explicitPath: explicit) else { return nil }
                return LaunchedProcessInfo(
                    pid: app.processIdentifier,
                    bundleId: app.bundleIdentifier,
                    name: app.localizedName ?? url.deletingPathExtension().lastPathComponent,
                    isTerminated: { app.isTerminated }
                )
            },
            hasOtherCopyRunning: { bid, url in
                await hasRunningWithSameBundleIdAtDifferentPath(bundleId: bid, appURL: url)
            },
            currentFrontmostPid: {
                await MainActor.run { Apps.frontmost?.processIdentifier }
            },
            openApp: { url, validatedURLs, createsNew, checkBeforeOpen in
                let config = NSWorkspace.OpenConfiguration()
                config.activates = false
                config.hides = false
                config.createsNewApplicationInstance = createsNew
                let launchedApp: NSRunningApplication
                do {
                    launchedApp = try await invokeOpenOnMain(checkBeforeOpen: checkBeforeOpen) { finish in
                        let completion: (NSRunningApplication?, Error?) -> Void = { app, error in
                            if let app {
                                finish(.success(app))
                            } else if let error {
                                finish(.failure(error))
                            } else {
                                finish(.failure(ToolError(
                                    "internal_error",
                                    "failed to launch \(url.deletingPathExtension().lastPathComponent): no running application returned"
                                )))
                            }
                        }
                        if validatedURLs.isEmpty {
                            NSWorkspace.shared.openApplication(at: url, configuration: config, completionHandler: completion)
                        } else {
                            NSWorkspace.shared.open(validatedURLs, withApplicationAt: url, configuration: config, completionHandler: completion)
                        }
                    }
                } catch let err as ToolError {
                    throw err
                } catch {
                    throw ToolError("internal_error", "failed to launch \(url.deletingPathExtension().lastPathComponent): \(error.localizedDescription)")
                }
                return LaunchedProcessInfo(
                    pid: launchedApp.processIdentifier,
                    bundleId: launchedApp.bundleIdentifier,
                    name: launchedApp.localizedName ?? url.deletingPathExtension().lastPathComponent,
                    isTerminated: { launchedApp.isTerminated }
                )
            },
            windowsForPid: { appWindows(pid: $0) },
            restorePriorFront: { prior, launchedPid in
                let stolen = await MainActor.run { () -> Bool in
                    guard Apps.frontmost?.processIdentifier == launchedPid else { return false }
                    if let priorApp = Apps.running(pid: prior), !priorApp.isTerminated {
                        priorApp.activate()
                    }
                    return true
                }
                guard stolen else { return nil }
                try? await Task.sleep(nanoseconds: 50_000_000)
                return await MainActor.run { Apps.frontmost?.processIdentifier != launchedPid }
            },
            windowWaitTimeoutSec: 8.0,
            pollIntervalNs: 100_000_000,
            settleDelayNs: 150_000_000,
            sleep: { try await Task.sleep(nanoseconds: $0) },
            checkTicket: { afterSideEffect, message, structured in
                try ExecutionContext.checkWriteTicket(
                    ticket,
                    afterSideEffect: afterSideEffect,
                    message: message,
                    structured: structured
                )
            },
            hasProtectedRunningInstance: { bid, url, explicit in
                await hasProtectedRunning(bundleId: bid, appURL: url, explicitPath: explicit)
            }
        )
    }

    static func runLaunch(
        bundleId: String?,
        name: String?,
        path: String?,
        urls: [String]?,
        createsNewInstance: Bool,
        validateURLs: ([String]) throws -> [URL] = { try AppCatalog.validateLaunchURLs($0) },
        resolveApp: (String?, String?, String?) async throws -> ResolvedApp,
        findRunningApp: (String?, URL, Bool) async -> LaunchedProcessInfo?,
        hasOtherCopyRunning: (String, URL) async -> Bool,
        currentFrontmostPid: () async -> pid_t?,
        openApp: (URL, [URL], Bool, @escaping () throws -> Void) async throws -> LaunchedProcessInfo,
        windowsForPid: (pid_t) -> [WindowInfo],
        restorePriorFront: (pid_t, pid_t) async -> Bool?,
        windowWaitTimeoutSec: TimeInterval = 8.0,
        pollIntervalNs: UInt64 = 100_000_000,
        settleDelayNs: UInt64 = 150_000_000,
        sleep: (UInt64) async throws -> Void = { try await Task.sleep(nanoseconds: $0) },
        checkTicket: @escaping (Bool, String?, JSONValue?) throws -> Void,
        isProtectedBundleID: (String?) -> Bool = Apps.isProtectedBundleID,
        isProtectedPID: (pid_t) -> Bool = Apps.isProtectedPID,
        hasProtectedRunningInstance: ((String?, URL, Bool) async -> Bool)? = nil
    ) async throws -> ToolResult {
        try checkTicket(false, nil, nil)
        let validatedURLs = try validateURLs(urls ?? [])
        try checkTicket(false, nil, nil)
        let resolved = try await resolveApp(bundleId, name, path)
        try checkTicket(false, nil, nil)

        // Check resolved/requested bundle ID before any LaunchServices call (including createsNewInstance and URLs).
        try assertLaunchTargetNotProtected(
            requestedBundleId: bundleId,
            resolvedBundleId: resolved.bundleId,
            existingInstance: nil,
            willReuseExistingInstance: false,
            isProtectedBundleID: isProtectedBundleID,
            isProtectedPID: isProtectedPID
        )

        let existingRunning: LaunchedProcessInfo?
        if !createsNewInstance {
            existingRunning = await findRunningApp(resolved.bundleId, resolved.url, resolved.explicitPath)
        } else {
            existingRunning = nil
        }

        // When an explicit .app path was requested and another copy with the same bundle ID is already running at
        // a different path, force a new instance so LaunchServices launches the requested bundle copy.
        let forceNewForExplicitPath: Bool
        if resolved.explicitPath && !createsNewInstance, let bid = resolved.bundleId, !bid.isEmpty {
            let matchingPathRunning = existingRunning != nil
            let otherCopyRunning = await hasOtherCopyRunning(bid, resolved.url)
            forceNewForExplicitPath = !matchingPathRunning && otherCopyRunning
        } else {
            forceNewForExplicitPath = false
        }

        let willReuseExisting = !createsNewInstance && !forceNewForExplicitPath
        try assertLaunchTargetNotProtected(
            requestedBundleId: bundleId,
            resolvedBundleId: resolved.bundleId,
            existingInstance: existingRunning,
            willReuseExistingInstance: willReuseExisting,
            isProtectedBundleID: isProtectedBundleID,
            isProtectedPID: isProtectedPID
        )
        if willReuseExisting, let hasProtectedRunningInstance,
           await hasProtectedRunningInstance(resolved.bundleId, resolved.url, resolved.explicitPath)
        {
            throw Apps.selfTargetError()
        }

        // If already running and neither new instance nor URLs were requested, return its windows directly.
        if !createsNewInstance && validatedURLs.isEmpty, let running = existingRunning {
            try checkTicket(false, nil, nil)
            let windows = windowsForPid(running.pid)
            try checkTicket(false, nil, nil)
            return formatLaunchResult(
                pid: running.pid,
                bundleId: running.bundleId ?? resolved.bundleId,
                name: running.name,
                windows: windows,
                alreadyRunning: true,
                selfActivationSuppressed: nil
            )
        }

        try checkTicket(false, nil, nil)

        let priorFrontPid = await currentFrontmostPid()
        try checkTicket(false, nil, nil)

        let launchedApp = try await openApp(
            resolved.url,
            validatedURLs,
            createsNewInstance || forceNewForExplicitPath,
            { try checkTicket(false, nil, nil) }
        )

        let pid = launchedApp.pid

        var suppressed: Bool? = nil
        func checkAndRestorePriorFront() async {
            guard let prior = priorFrontPid, prior != pid else { return }
            if let restored = await restorePriorFront(prior, pid) {
                suppressed = restored
            }
        }

        if isProtectedBundleID(launchedApp.bundleId) || isProtectedPID(pid) {
            await checkAndRestorePriorFront()
            try assertLaunchedProcessNotProtected(
                launched: launchedApp,
                resolvedBundleId: resolved.bundleId,
                selfActivationSuppressed: suppressed,
                isProtectedBundleID: isProtectedBundleID,
                isProtectedPID: isProtectedPID
            )
        }

        func abortAfterLaunch(_ message: String) async throws -> Never {
            await checkAndRestorePriorFront()
            var structured: [String: JSONValue] = [
                "pid": .int(Int(pid)),
                "bundle_id": .from(launchedApp.bundleId ?? resolved.bundleId),
                "name": .string(launchedApp.name),
                "already_running": .bool(false),
            ]
            if let suppressed {
                structured["self_activation_suppressed"] = .bool(suppressed)
            }
            throw ToolError("user_aborted", message, structured: .object(structured), completion: 2)
        }

        do {
            try checkTicket(true, nil, nil)
        } catch {
            try await abortAfterLaunch("launch cancelled after starting \(resolved.name)")
        }

        // Wait up to `windowWaitTimeoutSec` for the first window to appear.
        let deadline = Date().addingTimeInterval(windowWaitTimeoutSec)
        var windows = windowsForPid(pid)
        while windows.isEmpty && Date() < deadline {
            do {
                try checkTicket(true, nil, nil)
            } catch {
                try await abortAfterLaunch("launch cancelled while waiting for \(resolved.name) window")
            }
            await checkAndRestorePriorFront()
            if launchedApp.isTerminated() { break }
            do {
                try await sleep(pollIntervalNs)
            } catch {
                try await abortAfterLaunch("launch cancelled while waiting for \(resolved.name) window")
            }
            do {
                try checkTicket(true, nil, nil)
            } catch {
                try await abortAfterLaunch("launch cancelled while waiting for \(resolved.name) window")
            }
            windows = windowsForPid(pid)
        }

        // Brief settle check in case the app self-activates right as its first window appears.
        do {
            try checkTicket(true, nil, nil)
        } catch {
            try await abortAfterLaunch("launch cancelled while waiting for \(resolved.name) window")
        }
        if settleDelayNs > 0 {
            do {
                try await sleep(settleDelayNs)
            } catch {
                try await abortAfterLaunch("launch cancelled while waiting for \(resolved.name) window")
            }
        }
        do {
            try checkTicket(true, nil, nil)
        } catch {
            try await abortAfterLaunch("launch cancelled while waiting for \(resolved.name) window")
        }
        await checkAndRestorePriorFront()
        windows = windowsForPid(pid)
        do {
            try checkTicket(true, nil, nil)
        } catch {
            try await abortAfterLaunch("launch cancelled after starting \(resolved.name)")
        }

        return formatLaunchResult(
            pid: pid,
            bundleId: launchedApp.bundleId ?? resolved.bundleId,
            name: launchedApp.name,
            windows: windows,
            alreadyRunning: false,
            selfActivationSuppressed: suppressed
        )
    }

    struct ResolvedApp {
        let url: URL
        let bundleId: String?
        let name: String
        let explicitPath: Bool
    }

    struct RunningAppMatchCandidate: Equatable, Sendable {
        let pid: pid_t
        let bundleId: String?
        let bundlePath: String?
        let isTerminated: Bool
    }

    static func canonicalBundlePath(_ path: String) -> String {
        URL(fileURLWithPath: path).resolvingSymlinksInPath().standardizedFileURL.path
    }

    /// Selects a matching live running app instance.
    /// - When `explicitPath` is true, matches strictly by canonical bundle path and never falls back to a different
    ///   app bundle sharing the same bundle ID.
    /// - When `explicitPath` is false, prefers an exact canonical bundle path match first, then matches by bundle ID.
    static func selectRunningApp(
        from running: [RunningAppMatchCandidate],
        bundleId: String?,
        appPath: String,
        explicitPath: Bool,
        canonicalize: (String) -> String = canonicalBundlePath
    ) -> RunningAppMatchCandidate? {
        let live = running.filter { !$0.isTerminated && $0.pid > 0 }
        let targetCanonical = canonicalize(appPath)

        if let byPath = live.first(where: { candidate in
            guard let path = candidate.bundlePath, !path.isEmpty else { return false }
            return canonicalize(path) == targetCanonical
        }) {
            return byPath
        }

        if explicitPath {
            return nil
        }

        if let bid = bundleId, !bid.isEmpty {
            if let byBundle = live.first(where: { $0.bundleId?.caseInsensitiveCompare(bid) == .orderedSame }) {
                return byBundle
            }
        }
        return nil
    }

    private static func resolveApplication(bundleId: String?, name: String?, path: String?) async throws -> ResolvedApp {
        let fm = FileManager.default
        if let bid = bundleId?.trimmingCharacters(in: .whitespacesAndNewlines), !bid.isEmpty {
            if let url = NSWorkspace.shared.urlForApplication(withBundleIdentifier: bid) {
                return makeResolved(url: url, fallbackBundleId: bid, explicitPath: false)
            }
            if let match = AppCatalog.scanInstalledApps().first(where: { $0.bundleId?.caseInsensitiveCompare(bid) == .orderedSame }) {
                return makeResolved(url: URL(fileURLWithPath: match.launchPath), fallbackBundleId: bid, explicitPath: false)
            }
            throw ToolError.invalid("no application found for bundle_id '\(bid)'")
        }

        if let rawPath = path?.trimmingCharacters(in: .whitespacesAndNewlines), !rawPath.isEmpty {
            let expanded = (rawPath as NSString).expandingTildeInPath
            guard fm.fileExists(atPath: expanded) else {
                throw ToolError.invalid("application path does not exist: \(rawPath)")
            }
            return makeResolved(url: URL(fileURLWithPath: expanded).standardizedFileURL, fallbackBundleId: nil, explicitPath: true)
        }

        if let rawName = name?.trimmingCharacters(in: .whitespacesAndNewlines), !rawName.isEmpty {
            let expanded = (rawName as NSString).expandingTildeInPath
            if (rawName.hasPrefix("/") || rawName.hasPrefix("~") || rawName.lowercased().hasSuffix(".app")),
               fm.fileExists(atPath: expanded)
            {
                return makeResolved(url: URL(fileURLWithPath: expanded).standardizedFileURL, fallbackBundleId: nil, explicitPath: true)
            }
            if let url = NSWorkspace.shared.urlForApplication(withBundleIdentifier: rawName) {
                return makeResolved(url: url, fallbackBundleId: rawName, explicitPath: false)
            }
            // Match running regular apps first, then installed apps.
            let runningURL: URL? = await MainActor.run {
                NSWorkspace.shared.runningApplications.first {
                    !$0.isTerminated && $0.activationPolicy == .regular
                        && $0.localizedName?.caseInsensitiveCompare(rawName) == .orderedSame
                }?.bundleURL
            }
            if let url = runningURL {
                return makeResolved(url: url, fallbackBundleId: nil, explicitPath: false)
            }
            let installed = AppCatalog.scanInstalledApps()
            if let exact = installed.first(where: { $0.name.caseInsensitiveCompare(rawName) == .orderedSame }) {
                return makeResolved(url: URL(fileURLWithPath: exact.launchPath), fallbackBundleId: exact.bundleId, explicitPath: false)
            }
            let targetFilename = rawName.lowercased().hasSuffix(".app") ? rawName : "\(rawName).app"
            for dir in AppCatalog.defaultSearchDirectories() {
                let candidate = (dir as NSString).appendingPathComponent(targetFilename)
                if fm.fileExists(atPath: candidate) {
                    return makeResolved(url: URL(fileURLWithPath: candidate), fallbackBundleId: nil, explicitPath: false)
                }
            }
            throw ToolError.invalid("no application found matching name '\(rawName)'")
        }

        throw ToolError.invalid("provide one of bundle_id, name, path, or launch_path")
    }

    private static func makeResolved(url: URL, fallbackBundleId: String?, explicitPath: Bool) -> ResolvedApp {
        let bundle = Bundle(url: url)
        let bid = bundle?.bundleIdentifier ?? fallbackBundleId
        let display = (bundle?.object(forInfoDictionaryKey: "CFBundleDisplayName") as? String)
            .flatMap { $0.isEmpty ? nil : $0 }
        let bname = (bundle?.object(forInfoDictionaryKey: "CFBundleName") as? String)
            .flatMap { $0.isEmpty ? nil : $0 }
        let name = display ?? bname ?? url.deletingPathExtension().lastPathComponent
        return ResolvedApp(url: url, bundleId: bid, name: name, explicitPath: explicitPath)
    }

    private static func findRunning(bundleId: String?, appURL: URL, explicitPath: Bool) async -> NSRunningApplication? {
        let matchedPid: pid_t? = await MainActor.run {
            let candidates = NSWorkspace.shared.runningApplications.map { app in
                RunningAppMatchCandidate(
                    pid: app.processIdentifier,
                    bundleId: app.bundleIdentifier,
                    bundlePath: app.bundleURL?.path,
                    isTerminated: app.isTerminated
                )
            }
            return selectRunningApp(
                from: candidates,
                bundleId: bundleId,
                appPath: appURL.path,
                explicitPath: explicitPath
            )?.pid
        }
        guard let pid = matchedPid else { return nil }
        return await MainActor.run {
            NSWorkspace.shared.runningApplications.first { !$0.isTerminated && $0.processIdentifier == pid }
        }
    }

    private static func hasProtectedRunning(bundleId: String?, appURL: URL, explicitPath: Bool) async -> Bool {
        let protectedPIDs = Apps.protectedPIDs()
        let targetCanonical = canonicalBundlePath(appURL.path)
        return await MainActor.run {
            NSWorkspace.shared.runningApplications.contains { app in
                guard !app.isTerminated, app.processIdentifier > 1 else { return false }
                let matchesPath = app.bundleURL?.path.isEmpty == false
                    && canonicalBundlePath(app.bundleURL!.path) == targetCanonical
                let matchesBundle = !explicitPath
                    && bundleId?.isEmpty == false
                    && app.bundleIdentifier?.caseInsensitiveCompare(bundleId!) == .orderedSame
                guard matchesPath || matchesBundle else { return false }
                return protectedPIDs.contains(app.processIdentifier) || Apps.isProtectedBundleID(app.bundleIdentifier)
            }
        }
    }

    private static func hasRunningWithSameBundleIdAtDifferentPath(bundleId: String, appURL: URL) async -> Bool {
        let targetCanonical = canonicalBundlePath(appURL.path)
        return await MainActor.run {
            NSWorkspace.shared.runningApplications.contains { app in
                guard !app.isTerminated,
                      app.bundleIdentifier?.caseInsensitiveCompare(bundleId) == .orderedSame
                else { return false }
                guard let path = app.bundleURL?.path, !path.isEmpty else { return true }
                return canonicalBundlePath(path) != targetCanonical
            }
        }
    }

    private static func appWindows(pid: pid_t) -> [WindowInfo] {
        let all = WindowList.list(onScreenOnly: false, pid: pid)
        let normal = all.filter { $0.layer == 0 && $0.bounds.width >= 20 && $0.bounds.height >= 20 }
        return normal.isEmpty ? all.filter { $0.layer == 0 } : normal
    }

    private static func formatLaunchResult(
        pid: pid_t,
        bundleId: String?,
        name: String,
        windows: [WindowInfo],
        alreadyRunning: Bool,
        selfActivationSuppressed: Bool?
    ) -> ToolResult {
        let winJSON: [JSONValue] = windows.map { w in
            [
                "pid": .int(Int(w.pid)),
                "window_id": .int(Int(w.windowId)),
                "title": .string(w.title),
                "bounds": .rect(w.bounds),
                "is_on_screen": .bool(w.isOnScreen),
            ]
        }
        var structured: [String: JSONValue] = [
            "pid": .int(Int(pid)),
            "bundle_id": .from(bundleId),
            "name": .string(name),
            "windows": .array(winJSON),
            "already_running": .bool(alreadyRunning),
            "launch_state": .string(windows.isEmpty ? "running_no_window" : "ready"),
        ]
        if let suppressed = selfActivationSuppressed {
            structured["self_activation_suppressed"] = .bool(suppressed)
        }
        let verb = alreadyRunning ? "already running" : "launched"
        let winSummary: String
        if let first = windows.first {
            winSummary = "\(windows.count) window(s), first id=\(first.windowId) \"\(first.title)\""
        } else {
            winSummary = "no windows yet"
        }
        return .ok("\(verb) \(name) pid=\(pid) (\(winSummary))", structured: .object(structured))
    }
}
