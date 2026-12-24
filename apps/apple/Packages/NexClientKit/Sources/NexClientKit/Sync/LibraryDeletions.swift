import Foundation
import Observation

/// One undo slot per signed-in workspace. Keep only IDs across view lifetimes.
/// A refresh started before a receipt must not resurrect that row.
@MainActor @Observable
public final class LibraryDeletions {
    public private(set) var pending: String?
    public private(set) var hidden = Set<String>()
    public private(set) var revision = 0
    public var failure: CoreError?
    @ObservationIgnored private var timer: Task<Void, Never>?
    @ObservationIgnored private var writes: [String: Task<Void, Never>] = [:]
    @ObservationIgnored private var client: CoreClient?

    public func stage(id: String, client: CoreClient) {
        guard !hidden.contains(id) else { return }
        flush()
        self.client = client
        pending = id
        hidden.insert(id)
        timer = Task { [weak self] in
            do { try await Task.sleep(for: .seconds(5)) } catch { return }
            self?.flush()
        }
    }

    public func undo() {
        guard let pending else { return }
        hidden.remove(pending)
        clearSlot()
    }

    private func clearSlot() {
        timer?.cancel()
        timer = nil
        pending = nil
        client = nil
    }

    public func flush() {
        guard let id = pending, let client else { return }
        clearSlot()
        writes[id] = Task {
            do { try await client.deleteLibraryMemory(id: id) }
            catch {
                hidden.remove(id)
                failure = CoreError.wrap(error)
            }
            writes[id] = nil
            revision += 1
        }
    }

    public func drain() async {
        flush()
        for write in Array(writes.values) { await write.value }
    }

    public func reconcile(_ feed: MemoryFeed, since version: Int) {
        guard version == revision, !hidden.isEmpty else { return }
        let ids = Set(feed.items.map(\.id))
        hidden = hidden.filter { $0 == pending || writes[$0] != nil || ids.contains($0) }
    }
}
