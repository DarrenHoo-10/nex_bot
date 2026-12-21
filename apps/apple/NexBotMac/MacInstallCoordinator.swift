import AppKit
import Foundation

/// Keeps the Mac client on one writable installation path.
/// Release DMGs are launchable, but they are read-only volumes and cannot be update targets.
enum MacInstallCoordinator {
    enum Outcome {
        case continueRunning
        case relaunch(URL)
        case failed(String)
    }

    static let canonicalURL = URL(fileURLWithPath: "/Applications/NexBot.app", isDirectory: true)
    private static let bundleIdentifier = "cn.nexorai.nexbot.mac"

    static func adoptReadOnlyInstallIfNeeded() -> Outcome {
        let options = LaunchOptions.current
        guard !options.fixture, !options.daemonAgent else { return .continueRunning }

        let source = Bundle.main.bundleURL.resolvingSymlinksInPath().standardizedFileURL
        guard isDMGInstall(source) else { return .continueRunning }
        guard let sourceVersion = shortVersion(at: source), bundleID(at: source) == Self.bundleIdentifier else {
            return .failed("当前应用包不是有效的 NexBot 安装包")
        }

        if FileManager.default.fileExists(atPath: canonicalURL.path),
           let installedID = bundleID(at: canonicalURL), installedID != Self.bundleIdentifier {
            return .failed("应用程序目录中已有其他应用占用 NexBot.app")
        }

        do {
            if let installedVersion = shortVersion(at: canonicalURL), compareVersions(installedVersion, sourceVersion) >= 0 {
                cleanupInstallerArtifacts()
                return .relaunch(canonicalURL)
            }

            let fm = FileManager.default
            let staging = canonicalURL.deletingLastPathComponent()
                .appendingPathComponent(".NexBot-installing-" + UUID().uuidString + ".app", isDirectory: true)
            defer { try? fm.removeItem(at: staging) }

            try fm.copyItem(at: source, to: staging)
            if fm.fileExists(atPath: canonicalURL.path) {
                try fm.trashItem(at: canonicalURL, resultingItemURL: nil)
            }
            try fm.moveItem(at: staging, to: canonicalURL)
            guard shortVersion(at: canonicalURL) == sourceVersion else {
                return .failed("NexBot 已复制，但安装版本校验失败")
            }
            cleanupInstallerArtifacts()
            return .relaunch(canonicalURL)
        } catch {
            return .failed("无法自动安装 NexBot：" + error.localizedDescription)
        }
    }

    static func isCanonicalInstall(_ bundleURL: URL) -> Bool {
        bundleURL.resolvingSymlinksInPath().standardizedFileURL.path == canonicalURL.path
    }

    private static func isDMGInstall(_ url: URL) -> Bool {
        let path = url.path
        return path.hasPrefix("/Volumes/") && url.lastPathComponent == "NexBot.app"
    }

    private static func bundleID(at app: URL) -> String? {
        guard let info = NSDictionary(contentsOf: app.appendingPathComponent("Contents/Info.plist")) else { return nil }
        return info["CFBundleIdentifier"] as? String
    }

    private static func shortVersion(at app: URL) -> String? {
        guard let info = NSDictionary(contentsOf: app.appendingPathComponent("Contents/Info.plist")) else { return nil }
        let value = info["CFBundleShortVersionString"] as? String
        let trimmed = value?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return trimmed.isEmpty ? nil : trimmed
    }

    private static func compareVersions(_ lhs: String, _ rhs: String) -> ComparisonResult {
        let left = lhs.split(separator: ".").map { Int($0) ?? 0 }
        let right = rhs.split(separator: ".").map { Int($0) ?? 0 }
        for index in 0 ..< max(left.count, right.count) {
            let a = index < left.count ? left[index] : 0
            let b = index < right.count ? right[index] : 0
            if a != b { return a < b ? .orderedAscending : .orderedDescending }
        }
        return .orderedSame
    }

    private static func cleanupInstallerArtifacts() {
        for mount in mountedNexBotDMGs() {
            scheduleDetach(mount)
        }
        let downloads = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask)[0]
        let files = (try? FileManager.default.contentsOfDirectory(at: downloads, includingPropertiesForKeys: nil)) ?? []
        for file in files where file.lastPathComponent.hasPrefix("NexBot-") && file.pathExtension.lowercased() == "dmg" {
            try? FileManager.default.trashItem(at: file, resultingItemURL: nil)
        }
    }

    private static func mountedNexBotDMGs() -> [String] {
        let process = Process()
        let output = Pipe()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/hdiutil")
        process.arguments = ["info"]
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        guard (try? process.run()) != nil else { return [] }
        process.waitUntilExit()
        guard let text = String(data: output.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8) else { return [] }

        var imagePath: String?
        var mounts: [String] = []
        for line in text.split(separator: "\n", omittingEmptySubsequences: true).map(String.init) {
            if line.hasPrefix("image-path") {
                imagePath = line.split(separator: ":", maxSplits: 1).last.map { $0.trimmingCharacters(in: .whitespaces) }
                continue
            }
            guard line.hasPrefix("/dev/disk"),
                  let imagePath,
                  URL(fileURLWithPath: imagePath).lastPathComponent.hasPrefix("NexBot-") else { continue }
            guard let mountStart = line.range(of: "/Volumes/NexBot") else { continue }
            let mount = String(line[mountStart.lowerBound...]).trimmingCharacters(in: .whitespacesAndNewlines)
            guard !mount.isEmpty else { continue }
            if !mounts.contains(mount) { mounts.append(mount) }
        }
        return mounts
    }

    private static func scheduleDetach(_ mount: String) {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/sh")
        process.arguments = ["-c", "sleep 1; /usr/bin/hdiutil detach -quiet -- \"$1\" 2>/dev/null || /usr/bin/hdiutil detach -force -quiet -- \"$1\" 2>/dev/null", "NexBot", mount]
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        try? process.run()
    }
}
