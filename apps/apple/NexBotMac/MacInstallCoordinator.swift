import AppKit
import Darwin
import Foundation
import NexClientKit

/// Keeps the Mac client on one writable installation.
/// A copy launched from a read-only installer image or through App Translocation never starts normally. It installs
/// itself atomically when no NexBot is installed, or hands a newer build to the installed copy's `AppUpdater`, which
/// performs the verified handoff, background drain, atomic swap and rollback. Installed bundles are never replaced here.
enum MacInstallCoordinator {
    struct LaunchContext: Sendable {
        let runningBundle: URL
        let originalBundle: URL?
        let translocated: Bool
        let onReadOnlyVolume: Bool
        var needsRelocation: Bool { translocated || onReadOnlyVolume }
    }

    struct BundleVersion: Sendable, Equatable {
        let short: String
        let build: String
    }

    struct HandOff: Sendable {
        let target: URL
        let installerVolumes: [URL]
        let warning: String?
    }

    enum Plan: Sendable {
        case continueRunning
        case handOff(HandOff)
        case failed(String)
    }

    struct PendingLocalUpdate: Sendable {
        let app: URL
        let version: String
    }

    private struct PendingRequest: Codable {
        var app: String
        var version: String
        var build: String
        var target: String
        var createdAt: Double
    }

    private enum FreshInstall {
        case installed(URL)
        case occupied
        case failed(String)
    }

    private static let appName = "NexBot.app"
    private static let requestFileName = "request.json"
    static let launchContext = makeLaunchContext()

    /// True when this GUI process must not register its bundle or start normally until the install handoff decides.
    static var defersNormalLaunch: Bool {
        let options = LaunchOptions.current
        return !options.fixture && !options.daemonAgent && launchContext.needsRelocation
    }

    /// Any writable, non-translocated location can be updated in place, including `~/Applications`.
    static func isUpdatableInstall(_ bundleURL: URL) -> Bool {
        let url = normalized(bundleURL)
        return !translocationState(of: url).translocated && !isOnReadOnlyVolume(url)
    }

    // MARK: - Launch handoff

    @MainActor
    static func runDeferredLaunch() async -> Bool {
        let plan = await Task.detached(priority: .userInitiated) { MacInstallCoordinator.makePlan() }.value
        switch plan {
        case .continueRunning:
            return true
        case .failed(let message):
            showAlert(title: "无法完成 NexBot 安装", message: message)
            return true
        case .handOff(let handOff):
            if let warning = handOff.warning {
                showAlert(title: "无法准备 NexBot 更新", message: warning)
            }
            if let error = await openInstalledApp(handOff.target) {
                showAlert(title: "无法打开已安装的 NexBot", message: error)
                return true
            }
            scheduleInstallerDetach(volumes: detachableVolumes(handOff.installerVolumes))
            TerminationCoordinator.shared.requestQuit(reason: .appUpdateInstall)
            return false
        }
    }

    static func makePlan() -> Plan {
        guard defersNormalLaunch else { return .continueRunning }
        let context = launchContext
        let source = context.runningBundle
        guard let bundleIdentifier = Bundle.main.bundleIdentifier,
              bundleID(at: source) == bundleIdentifier,
              let sourceVersion = versionInfo(at: source) else {
            return .failed("当前应用包不是有效的 NexBot 安装包")
        }

        if let original = context.originalBundle, !isOnReadOnlyVolume(original), bundleID(at: original) == bundleIdentifier {
            do {
                try removeQuarantine(at: original)
            } catch {
                return .failed("无法解除 NexBot 的隔离标记：" + describe(error))
            }
            return .handOff(HandOff(target: original, installerVolumes: [], warning: nil))
        }

        var volumes: [URL] = []
        let located = context.originalBundle ?? source
        if located.path.hasPrefix("/Volumes/"), let volume = volumeURL(of: located) {
            volumes.append(volume)
        }
        for volume in installerVolumes(bundleIdentifier: bundleIdentifier) where !volumes.contains(where: { $0.path == volume.path }) {
            volumes.append(volume)
        }

        if let existing = existingInstall(bundleIdentifier: bundleIdentifier) {
            return handOffToExisting(existing, source: source, sourceVersion: sourceVersion, bundleIdentifier: bundleIdentifier, volumes: volumes)
        }
        switch installFresh(source: source, version: sourceVersion, bundleIdentifier: bundleIdentifier) {
        case .installed(let target):
            return .handOff(HandOff(target: target, installerVolumes: volumes, warning: nil))
        case .occupied:
            if let existing = existingInstall(bundleIdentifier: bundleIdentifier) {
                return handOffToExisting(existing, source: source, sourceVersion: sourceVersion, bundleIdentifier: bundleIdentifier, volumes: volumes)
            }
            return .failed("应用程序目录中已有其他应用占用 NexBot.app")
        case .failed(let message):
            return .failed(message)
        }
    }

    private static func handOffToExisting(
        _ existing: URL,
        source: URL,
        sourceVersion: BundleVersion,
        bundleIdentifier: String,
        volumes: [URL]
    ) -> Plan {
        if let installed = versionInfo(at: existing), compare(installed, sourceVersion) != .orderedAscending {
            return .handOff(HandOff(target: existing, installerVolumes: volumes, warning: nil))
        }
        do {
            try stageLocalUpdate(from: source, version: sourceVersion, bundleIdentifier: bundleIdentifier, target: existing)
            return .handOff(HandOff(target: existing, installerVolumes: volumes, warning: nil))
        } catch {
            return .handOff(HandOff(target: existing, installerVolumes: [], warning: describe(error)))
        }
    }

    @MainActor
    private static func openInstalledApp(_ target: URL) async -> String? {
        let selfPID = ProcessInfo.processInfo.processIdentifier
        let targetPath = normalized(target).path
        let running = NSRunningApplication.runningApplications(withBundleIdentifier: Bundle.main.bundleIdentifier ?? "").first { app in
            guard app.processIdentifier != selfPID, app.activationPolicy == .regular, let url = app.bundleURL else { return false }
            return normalized(url).path == targetPath
        }
        if let running {
            _ = running.activate(options: [.activateAllWindows])
            return nil
        }
        let configuration = NSWorkspace.OpenConfiguration()
        configuration.activates = true
        configuration.createsNewApplicationInstance = true
        return await withCheckedContinuation { continuation in
            NSWorkspace.shared.openApplication(at: target, configuration: configuration) { app, error in
                continuation.resume(returning: app == nil ? (error?.localizedDescription ?? "未知错误") : nil)
            }
        }
    }

    @MainActor
    private static func detachableVolumes(_ volumes: [URL]) -> [URL] {
        let selfPID = ProcessInfo.processInfo.processIdentifier
        let busy = NSRunningApplication.runningApplications(withBundleIdentifier: Bundle.main.bundleIdentifier ?? "")
            .filter { $0.processIdentifier != selfPID }
            .compactMap { $0.bundleURL.map { normalized($0).path } }
        return volumes.filter { volume in
            let prefix = volume.path.hasSuffix("/") ? volume.path : volume.path + "/"
            return !busy.contains { $0.hasPrefix(prefix) }
        }
    }

    /// Waits for this process to exit, then detaches installer images without `-force`, so a busy image stays mounted.
    private static func scheduleInstallerDetach(volumes: [URL]) {
        guard !volumes.isEmpty else { return }
        let script = """
        pid="$1"; shift
        waited=0
        while kill -0 "$pid" 2>/dev/null; do
          waited=$((waited + 1))
          [ "$waited" -ge 600 ] && exit 0
          /bin/sleep 0.2
        done
        for volume in "$@"; do
          attempt=0
          while [ -d "$volume" ] && [ "$attempt" -lt 5 ]; do
            /usr/bin/hdiutil detach -quiet "$volume" >/dev/null 2>&1 && break
            attempt=$((attempt + 1))
            /bin/sleep 1
          done
        done
        """
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/sh")
        process.arguments = ["-c", script, "nexbot-installer-detach", String(ProcessInfo.processInfo.processIdentifier)] + volumes.map(\.path)
        process.currentDirectoryURL = URL(fileURLWithPath: "/", isDirectory: true)
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        try? process.run()
    }

    @MainActor
    private static func showAlert(title: String, message: String) {
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = title
        alert.informativeText = message
        alert.addButton(withTitle: "确定")
        alert.runModal()
    }

    // MARK: - Local update handed to the installed copy

    /// Consumes a newer build staged by an installer launch for this installation. The caller installs it through
    /// `AppUpdater.install()`, which re-verifies signature, identity and runtime manifest before the atomic swap.
    static func takePendingLocalUpdate(installedBundle: URL) -> PendingLocalUpdate? {
        guard let root = pendingUpdateRoot(create: false) else { return nil }
        var adoptedDir: URL?
        defer { removeStalePendingCopies(in: root, keeping: adoptedDir) }
        let requestURL = root.appendingPathComponent(requestFileName)
        guard let data = try? Data(contentsOf: requestURL) else { return nil }
        try? FileManager.default.removeItem(at: requestURL)
        guard let request = try? JSONDecoder().decode(PendingRequest.self, from: data) else { return nil }

        let app = URL(fileURLWithPath: request.app, isDirectory: true).standardizedFileURL
        let stagedDir = app.deletingLastPathComponent()
        guard app.lastPathComponent == appName,
              stagedDir.deletingLastPathComponent().path == root.standardizedFileURL.path,
              normalized(URL(fileURLWithPath: request.target)).path == normalized(installedBundle).path,
              let bundleIdentifier = Bundle.main.bundleIdentifier,
              bundleID(at: app) == bundleIdentifier,
              let staged = versionInfo(at: app),
              staged.short == request.version, staged.build == request.build,
              let running = runningVersion(),
              compare(staged, running) == .orderedDescending
        else { return nil }
        adoptedDir = stagedDir
        return PendingLocalUpdate(app: app, version: staged.short)
    }

    private static func stageLocalUpdate(from source: URL, version: BundleVersion, bundleIdentifier: String, target: URL) throws {
        guard let root = pendingUpdateRoot(create: true) else {
            throw CoreError(kind: .unsupported, message: "无法定位新版本暂存目录")
        }
        let fm = FileManager.default
        let dir = root.appendingPathComponent(UUID().uuidString.lowercased(), isDirectory: true)
        try fm.createDirectory(at: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        do {
            let staged = dir.appendingPathComponent(appName, isDirectory: true)
            try copyVerifiedBundle(from: source, to: staged, version: version, bundleIdentifier: bundleIdentifier)
            let request = PendingRequest(
                app: staged.path,
                version: version.short,
                build: version.build,
                target: normalized(target).path,
                createdAt: Date().timeIntervalSince1970
            )
            try JSONEncoder().encode(request).write(to: root.appendingPathComponent(requestFileName), options: .atomic)
        } catch {
            try? fm.removeItem(at: dir)
            throw error
        }
    }

    /// `.noindex` keeps staged bundles out of Spotlight and the "Open With" list.
    private static func pendingUpdateRoot(create: Bool) -> URL? {
        guard let support = try? FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: create) else {
            return nil
        }
        let root = support.appendingPathComponent("NexBot/pending-install.noindex", isDirectory: true)
        if create {
            try? FileManager.default.createDirectory(at: root, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        }
        return FileManager.default.fileExists(atPath: root.path) ? root : nil
    }

    private static func removeStalePendingCopies(in root: URL, keeping: URL?) {
        let fm = FileManager.default
        let keys: [URLResourceKey] = [.isDirectoryKey, .contentModificationDateKey]
        guard let entries = try? fm.contentsOfDirectory(at: root, includingPropertiesForKeys: keys) else { return }
        let cutoff = Date().addingTimeInterval(-300)
        let keptPath = keeping?.standardizedFileURL.path
        for entry in entries {
            let values = try? entry.resourceValues(forKeys: Set(keys))
            guard values?.isDirectory == true, entry.standardizedFileURL.path != keptPath else { continue }
            if let modified = values?.contentModificationDate, modified > cutoff { continue }
            try? fm.removeItem(at: entry)
        }
    }

    // MARK: - Fresh install

    private static func installLocations() -> [URL] {
        [
            URL(fileURLWithPath: "/Applications", isDirectory: true).appendingPathComponent(appName, isDirectory: true),
            FileManager.default.homeDirectoryForCurrentUser
                .appendingPathComponent("Applications", isDirectory: true)
                .appendingPathComponent(appName, isDirectory: true),
        ]
    }

    private static func existingInstall(bundleIdentifier: String) -> URL? {
        installLocations().first { bundleID(at: $0) == bundleIdentifier && !isOnReadOnlyVolume($0) }
    }

    /// Copies into a same-volume staging folder, verifies, then publishes with `RENAME_EXCL` so nothing is overwritten.
    private static func installFresh(source: URL, version: BundleVersion, bundleIdentifier: String) -> FreshInstall {
        let fm = FileManager.default
        var lastError: String?
        for target in installLocations() {
            let parent = target.deletingLastPathComponent()
            guard !fm.fileExists(atPath: target.path) else { continue }
            let staging = parent.appendingPathComponent(".NexBot-installing-\(UUID().uuidString.lowercased()).noindex", isDirectory: true)
            do {
                if !fm.fileExists(atPath: parent.path) {
                    guard parent.path != "/Applications" else { continue }
                    try fm.createDirectory(at: parent, withIntermediateDirectories: true)
                }
                guard fm.isWritableFile(atPath: parent.path) else { continue }
                try fm.createDirectory(at: staging, withIntermediateDirectories: false)
                defer { try? fm.removeItem(at: staging) }
                let staged = staging.appendingPathComponent(appName, isDirectory: true)
                try copyVerifiedBundle(from: source, to: staged, version: version, bundleIdentifier: bundleIdentifier)
                let rc = staged.path.withCString { from in
                    target.path.withCString { to in
                        Darwin.renamex_np(from, to, UInt32(RENAME_EXCL))
                    }
                }
                if rc == 0 { return .installed(target) }
                let err = errno
                if err == EEXIST { return .occupied }
                lastError = "无法移入应用程序目录 (\(err))"
            } catch {
                lastError = describe(error)
            }
        }
        if let lastError { return .failed("无法自动安装 NexBot：" + lastError) }
        return .occupied
    }

    private static func copyVerifiedBundle(from source: URL, to destination: URL, version: BundleVersion, bundleIdentifier: String) throws {
        try runTool("/usr/bin/ditto", [source.path, destination.path])
        try removeQuarantine(at: destination)
        guard bundleID(at: destination) == bundleIdentifier, versionInfo(at: destination) == version else {
            throw CoreError(kind: .unsupported, message: "复制后的应用包校验失败")
        }
        try runTool("/usr/bin/codesign", ["--verify", "--deep", "--strict", destination.path])
    }

    /// The bundle root must be cleared, or the relaunched copy is translocated again. Nested items are best effort.
    private static func removeQuarantine(at bundle: URL) throws {
        if removexattr(bundle.path, "com.apple.quarantine", XATTR_NOFOLLOW) != 0 {
            let err = errno
            guard err == ENOATTR else {
                throw CoreError(kind: .unsupported, message: "无法解除隔离标记 (\(err))")
            }
        }
        guard let items = FileManager.default.enumerator(at: bundle, includingPropertiesForKeys: nil) else { return }
        for case let item as URL in items {
            _ = removexattr(item.path, "com.apple.quarantine", XATTR_NOFOLLOW)
        }
    }

    // MARK: - Installer images

    /// Mounted disk images under `/Volumes` whose root holds this app.
    private static func installerVolumes(bundleIdentifier: String) -> [URL] {
        guard let data = try? runTool("/usr/bin/hdiutil", ["info", "-plist"], captureOutput: true),
              let plist = try? PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any],
              let images = plist["images"] as? [[String: Any]] else { return [] }
        var volumes: [URL] = []
        for image in images {
            for entity in image["system-entities"] as? [[String: Any]] ?? [] {
                guard let mountPoint = entity["mount-point"] as? String, mountPoint.hasPrefix("/Volumes/") else { continue }
                let volume = URL(fileURLWithPath: mountPoint, isDirectory: true).standardizedFileURL
                guard bundleID(at: volume.appendingPathComponent(appName, isDirectory: true)) == bundleIdentifier,
                      !volumes.contains(where: { $0.path == volume.path }) else { continue }
                volumes.append(volume)
            }
        }
        return volumes
    }

    // MARK: - Location and version helpers

    private static func makeLaunchContext() -> LaunchContext {
        let running = normalized(Bundle.main.bundleURL)
        let state = translocationState(of: running)
        return LaunchContext(
            runningBundle: running,
            originalBundle: state.original,
            translocated: state.translocated,
            onReadOnlyVolume: isOnReadOnlyVolume(state.original ?? running)
        )
    }

    private static func translocationState(of url: URL) -> (translocated: Bool, original: URL?) {
        typealias IsTranslocatedURL = @convention(c) (CFURL, UnsafeMutablePointer<Bool>, UnsafeMutableRawPointer?) -> UInt8
        typealias CreateOriginalPath = @convention(c) (CFURL, UnsafeMutableRawPointer?) -> Unmanaged<CFURL>?
        if let security = dlopen("/System/Library/Frameworks/Security.framework/Security", RTLD_LAZY) {
            defer { dlclose(security) }
            if let isSymbol = dlsym(security, "SecTranslocateIsTranslocatedURL") {
                let isTranslocatedURL = unsafeBitCast(isSymbol, to: IsTranslocatedURL.self)
                var translocated = false
                if isTranslocatedURL(url as CFURL, &translocated, nil) != 0 {
                    guard translocated else { return (false, nil) }
                    if let originalSymbol = dlsym(security, "SecTranslocateCreateOriginalPathForURL") {
                        let createOriginalPath = unsafeBitCast(originalSymbol, to: CreateOriginalPath.self)
                        if let original = createOriginalPath(url as CFURL, nil)?.takeRetainedValue() {
                            return (true, normalized(original as URL))
                        }
                    }
                    return (true, nil)
                }
            }
        }
        return (url.path.contains("/AppTranslocation/"), nil)
    }

    private static func isOnReadOnlyVolume(_ url: URL) -> Bool {
        (try? url.resourceValues(forKeys: [.volumeIsReadOnlyKey]))?.volumeIsReadOnly ?? false
    }

    private static func volumeURL(of url: URL) -> URL? {
        (try? url.resourceValues(forKeys: [.volumeURLKey]))?.volume?.standardizedFileURL
    }

    private static func normalized(_ url: URL) -> URL {
        url.resolvingSymlinksInPath().standardizedFileURL
    }

    private static func bundleID(at app: URL) -> String? {
        guard let info = NSDictionary(contentsOf: app.appendingPathComponent("Contents/Info.plist")) else { return nil }
        return info["CFBundleIdentifier"] as? String
    }

    private static func versionInfo(at app: URL) -> BundleVersion? {
        guard let info = NSDictionary(contentsOf: app.appendingPathComponent("Contents/Info.plist")) else { return nil }
        return bundleVersion(short: info["CFBundleShortVersionString"], build: info["CFBundleVersion"])
    }

    private static func runningVersion() -> BundleVersion? {
        let info = Bundle.main.infoDictionary ?? [:]
        return bundleVersion(short: info["CFBundleShortVersionString"], build: info["CFBundleVersion"])
    }

    private static func bundleVersion(short: Any?, build: Any?) -> BundleVersion? {
        let shortValue = (short as? String)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        guard !shortValue.isEmpty else { return nil }
        let buildValue = (build as? String)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return BundleVersion(short: shortValue, build: buildValue)
    }

    static func compare(_ lhs: BundleVersion, _ rhs: BundleVersion) -> ComparisonResult {
        let short = compareVersionStrings(lhs.short, rhs.short)
        return short == .orderedSame ? compareVersionStrings(lhs.build, rhs.build) : short
    }

    private static func compareVersionStrings(_ lhs: String, _ rhs: String) -> ComparisonResult {
        let left = numericComponents(lhs)
        let right = numericComponents(rhs)
        for index in 0 ..< max(left.count, right.count) {
            let a = index < left.count ? left[index] : 0
            let b = index < right.count ? right[index] : 0
            if a != b { return a < b ? .orderedAscending : .orderedDescending }
        }
        return .orderedSame
    }

    private static func numericComponents(_ version: String) -> [Int] {
        version.split(separator: ".").map { part in
            Int(part.prefix { $0.isASCII && $0.isNumber }) ?? 0
        }
    }

    private static func describe(_ error: Error) -> String {
        (error as? CoreError)?.message ?? error.localizedDescription
    }

    @discardableResult
    private static func runTool(_ path: String, _ arguments: [String], captureOutput: Bool = false) throws -> Data {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: path)
        process.arguments = arguments
        process.currentDirectoryURL = URL(fileURLWithPath: "/", isDirectory: true)
        process.standardInput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        let pipe = Pipe()
        process.standardOutput = captureOutput ? pipe : FileHandle.nullDevice
        try process.run()
        let data = captureOutput ? pipe.fileHandleForReading.readDataToEndOfFile() : Data()
        process.waitUntilExit()
        guard process.terminationStatus == 0 else {
            throw CoreError(kind: .unsupported, message: "\(URL(fileURLWithPath: path).lastPathComponent) 执行失败 (\(process.terminationStatus))")
        }
        return data
    }
}

/// Holds normal startup (registration, handoff recovery, sign-in) until an installer launch has been resolved.
@MainActor
final class MacLaunchGate {
    static let shared = MacLaunchGate()
    private var started = false
    private var decision: Bool?
    private var waiters: [CheckedContinuation<Bool, Never>] = []

    func start() {
        guard !started else { return }
        started = true
        guard MacInstallCoordinator.defersNormalLaunch else {
            resolve(true)
            return
        }
        Task { @MainActor in
            resolve(await MacInstallCoordinator.runDeferredLaunch())
        }
    }

    func waitForNormalLaunch() async -> Bool {
        guard MacInstallCoordinator.defersNormalLaunch else { return true }
        if let decision { return decision }
        return await withCheckedContinuation { waiters.append($0) }
    }

    private func resolve(_ allowed: Bool) {
        guard decision == nil else { return }
        decision = allowed
        let pending = waiters
        waiters = []
        for waiter in pending { waiter.resume(returning: allowed) }
    }
}
