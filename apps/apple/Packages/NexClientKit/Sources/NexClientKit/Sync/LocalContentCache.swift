import CryptoKit
import Foundation

actor LocalContentCache {
    static let shared = LocalContentCache()
    private static let maxNexAgentSessions = 200
    private static let maxPendingWrites = 48
    private static let touchInterval: TimeInterval = 60
    private static let agentDirName = "na"
    private struct PendingWrite: Sendable {
        var key: String
        var scope: String
        var encode: @Sendable () throws -> Data
    }

    private let manager = FileManager()
    private let root: URL?
    private let managesLegacyCaches: Bool
    private var active: String?
    private var retainedAgentScope: String?
    private var pending: [PendingWrite] = []
    private var protectedSessions = Set<String>()
    private var draining = false
    private var clean = false

    init(root: URL? = nil) {
        managesLegacyCaches = root == nil
        self.root = root ?? FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first?
            .appendingPathComponent("NexBot", isDirectory: true)
            .appendingPathComponent("PrivateContent-v1", isDirectory: true)
    }

    nonisolated static func digest(_ value: String) -> String {
        SHA256.hash(data: Data(value.utf8)).map { String(format: "%02x", $0) }.joined()
    }

    private nonisolated static func nexAgentSessionKey(for key: String) -> String? {
        if key.hasPrefix("cli-tail:") { return String(key.dropFirst(9)) }
        if key.hasPrefix("cli-older:") {
            let rest = key.dropFirst(10)
            guard let sep = rest.firstIndex(of: ":"), sep > rest.startIndex else { return nil }
            return String(rest[..<sep]).removingPercentEncoding
        }
        return nil
    }

    func authorize(_ scope: String, cleanup shouldClean: Bool = true, retainedAgentScope: String? = nil) {
        guard scope.utf8.count == 64, scope.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }), active != scope else { return }
        active = scope
        self.retainedAgentScope = retainedAgentScope
        pending.removeAll()
        protectedSessions.removeAll()
        if shouldClean {
            clean = true
            schedule()
        }
    }

    // Only NexAgent's independent directory and transcripts survive a tool-retention rotation.
    // Never read the old directory, or accept its token for Bot history and attachments.
    private func storageScope(_ scope: String, key: String) -> String? {
        if active == scope { return scope }
        guard scope == retainedAgentScope, key == "cli-dir" || Self.nexAgentSessionKey(for: key) != nil else { return nil }
        return active
    }

    /// False when `scope` is not (or not yet) the authorized one and nothing was stored.
    @discardableResult
    func setProtectedSessions(scope: String, keys: [String]) -> Bool {
        guard active == scope || retainedAgentScope == scope else { return false }
        protectedSessions = Set(keys.map(Self.digest))
        return true
    }

    func clear(_ scope: String) {
        guard active == scope else { return }
        active = nil
        retainedAgentScope = nil
        pending.removeAll()
        protectedSessions.removeAll()
        clean = true
        schedule()
    }

    func remove(scope: String, key: String) {
        guard let scope = storageScope(scope, key: key), let url = file(scope, key) else { return }
        pending.removeAll { $0.scope == scope && $0.key == key }
        try? manager.removeItem(at: url)
    }

    func removeAgentSession(scope: String, sessionKey: String) {
        guard let scope = storageScope(scope, key: "cli-tail:" + sessionKey) else { return }
        pending.removeAll { $0.scope == scope && Self.nexAgentSessionKey(for: $0.key) == sessionKey }
        if let dir = agentSessionFolder(scope, sessionKey) {
            try? manager.removeItem(at: dir)
        }
    }

    func load<T: Codable & Sendable>(_ type: T.Type, scope: String, key: String) -> T? {
        guard let scope = storageScope(scope, key: key), let file = file(scope, key),
              let data = try? Data(contentsOf: file),
              let decoded = try? JSONDecoder().decode(type, from: data) else { return nil }
        if Self.nexAgentSessionKey(for: key) != nil {
            touchSessionDir(file.deletingLastPathComponent(), force: false)
        }
        return decoded
    }

    func enqueue<T: Codable & Sendable>(_ value: T, scope: String, key: String) {
        guard let scope = storageScope(scope, key: key) else { return }
        pending.removeAll { $0.key == key }
        pending.append(PendingWrite(key: key, scope: scope, encode: { try JSONEncoder().encode(value) }))
        if pending.count > Self.maxPendingWrites { pending.removeFirst() }
        schedule()
    }

    private func schedule() {
        guard !draining else { return }
        draining = true
        Task { await drain() }
    }

    private func drain() async {
        while clean || !pending.isEmpty {
            try? await Task.sleep(for: .milliseconds(250))
            if clean {
                clean = false
                purgeOtherScopes()
            }
            if !pending.isEmpty {
                let write = pending.removeFirst()
                if write.scope == active, let data = try? write.encode(),
                   let file = file(write.scope, write.key) {
                    var dir = file.deletingLastPathComponent()
                    try? manager.createDirectory(at: dir, withIntermediateDirectories: true)
                    var values = URLResourceValues()
                    values.isExcludedFromBackup = true
                    try? dir.setResourceValues(values)
                    try? data.write(to: file, options: .atomic)
                    if Self.nexAgentSessionKey(for: write.key) != nil {
                        touchSessionDir(dir, force: true)
                        trimAgentSessions(dir.deletingLastPathComponent())
                    }
                }
            }
        }
        draining = false
    }

    private func agentSessionFolder(_ scope: String, _ sessionKey: String) -> URL? {
        root?.appendingPathComponent(scope, isDirectory: true)
            .appendingPathComponent(Self.agentDirName, isDirectory: true)
            .appendingPathComponent(Self.digest(sessionKey), isDirectory: true)
    }

    private func file(_ scope: String, _ key: String) -> URL? {
        if let sessionKey = Self.nexAgentSessionKey(for: key) {
            return agentSessionFolder(scope, sessionKey)?.appendingPathComponent(Self.digest(key))
        }
        return root?.appendingPathComponent(scope, isDirectory: true)
            .appendingPathComponent(Self.digest(key))
    }

    private func touchSessionDir(_ dir: URL, force: Bool) {
        let now = Date()
        if !force, let date = (try? dir.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate,
           now.timeIntervalSince(date) < Self.touchInterval {
            return
        }
        try? manager.setAttributes([.modificationDate: now], ofItemAtPath: dir.path)
    }

    private func purgeOtherScopes() {
        // Also purge disk image preview caches whenever the active privacy scope changes or logs out.
        if managesLegacyCaches, let caches = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first {
            let legacyImages = caches.appendingPathComponent("message-images", isDirectory: true)
            try? manager.removeItem(at: legacyImages)
            let cachedVideos = caches.appendingPathComponent("message-videos", isDirectory: true)
            try? manager.removeItem(at: cachedVideos)
            let legacyPrivate = caches.appendingPathComponent("NexBot", isDirectory: true)
                .appendingPathComponent("PrivateContent-v1", isDirectory: true)
            try? manager.removeItem(at: legacyPrivate)
        }
        guard let root, let folders = try? manager.contentsOfDirectory(at: root, includingPropertiesForKeys: nil) else { return }
        for folder in folders where folder.lastPathComponent != active { try? manager.removeItem(at: folder) }
    }

    private func trimAgentSessions(_ agentRoot: URL) {
        let keys: Set<URLResourceKey> = [.contentModificationDateKey, .isDirectoryKey]
        guard let folders = try? manager.contentsOfDirectory(at: agentRoot, includingPropertiesForKeys: Array(keys)) else { return }
        let entries = folders.compactMap { url -> (URL, Date, Bool)? in
            guard let values = try? url.resourceValues(forKeys: keys), values.isDirectory == true else { return nil }
            let date = values.contentModificationDate ?? .distantPast
            return (url, date, protectedSessions.contains(url.lastPathComponent))
        }
        guard entries.count > Self.maxNexAgentSessions else { return }
        let ranked = entries.sorted { lhs, rhs in
            if lhs.2 != rhs.2 { return lhs.2 }
            return lhs.1 > rhs.1
        }
        for entry in ranked.dropFirst(Self.maxNexAgentSessions) {
            try? manager.removeItem(at: entry.0)
        }
    }
}
