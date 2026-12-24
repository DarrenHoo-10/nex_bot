import Foundation

/// A directory list does not include the request frames that follow it.
/// Only the HTTP snapshot on this connection can establish an empty queue.
public struct WaitingConnection: Sendable {
    public private(set) var epoch = 0
    public private(set) var ready = false
    private(set) var updated: Set<CliSessionKey> = []
    private var resolved: Set<String> = []

    public init() {}

    public mutating func reset() {
        epoch &+= 1
        ready = false
        updated.removeAll()
        resolved.removeAll()
    }

    public mutating func beginSnapshot() -> Int {
        updated.removeAll()
        resolved.removeAll()
        return epoch
    }

    public mutating func receivedRequests(for key: CliSessionKey) {
        if !ready { updated.insert(key) }
    }

    mutating func receivedResolution(_ id: String) {
        if !ready { resolved.insert(id) }
    }

    /// Prefer newer per-session pushes to the in-flight HTTP response.
    public mutating func apply(_ snapshot: [CliRequest], epoch expected: Int, to requests: inout CliRequestStore) {
        guard expected == epoch, !ready else { return }
        let groups = Dictionary(grouping: snapshot.filter { !resolved.contains($0.id) }, by: \.key)
        for key in Set(requests.records.keys).union(groups.keys) where !updated.contains(key) {
            requests.setPending(key, groups[key] ?? [])
        }
        ready = true
        updated.removeAll()
        resolved.removeAll()
    }
}
