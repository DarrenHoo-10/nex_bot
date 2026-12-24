import Foundation
import Observation

/// One undo slot per signed-in workspace. Keep only IDs across view lifetimes.
/// A refresh started before a receipt must not resurrect that row.
@MainActor @Observable
public final class LibraryDeletions {
    public typealias Executor = @MainActor (_ id: String) -> (@MainActor @Sendable () async throws -> Void)

    public private(set) var pending: String?
    public private(set) var hidden = Set<String>()
    public private(set) var revision = 0
    public var failure: CoreError?
    @ObservationIgnored private var timer: Task<Void, Never>?
    @ObservationIgnored private var writes: [String: Task<Void, Never>] = [:]
    @ObservationIgnored private var draining: [UUID: Task<Void, Never>] = [:]
    @ObservationIgnored private var drainWaiters: [UUID: CheckedContinuation<Void, Never>] = [:]
    @ObservationIgnored private var generation = 0
    @ObservationIgnored private var executor: Executor?

    public var hasPendingWork: Bool {
        pending != nil || !hidden.isEmpty || !writes.isEmpty || !draining.isEmpty
    }

    public init(executor: Executor? = nil) {
        self.executor = executor
    }

    func configure(executor: @escaping Executor) {
        self.executor = executor
    }

    public func stage(id: String) {
        guard !hidden.contains(id) else { return }
        flush()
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
    }

    /// Drops state left over from a previous workspace generation while keeping
    /// already-flushed network tasks tracked for `drain()`.
    public func reset() {
        clearSlot()
        generation &+= 1
        writes.removeAll()
        hidden.removeAll()
        failure = nil
        revision += 1
    }

    public func flush() {
        guard let id = pending else { return }
        clearSlot()
        guard let makeOp = executor else {
            hidden.remove(id)
            revision += 1
            return
        }
        let op = makeOp(id)
        let gen = generation
        let token = UUID()
        let task = Task { [weak self] in
            var caught: Error?
            do { try await op() } catch { caught = error }
            guard let self else { return }
            self.draining[token] = nil
            self.notifyDrainWaitersIfIdle()
            guard self.generation == gen else { return }
            if let caught {
                let wrapped = CoreError.wrap(caught)
                if wrapped.status != 404 && wrapped.status != 410 {
                    self.hidden.remove(id)
                }
                self.failure = wrapped
            }
            self.writes[id] = nil
            self.revision += 1
        }
        writes[id] = task
        draining[token] = task
    }

    private func notifyDrainWaitersIfIdle() {
        guard draining.isEmpty, !drainWaiters.isEmpty else { return }
        let waiters = drainWaiters.values
        drainWaiters.removeAll()
        for continuation in waiters { continuation.resume() }
    }

    private func cancelDrainWaiter(_ id: UUID) {
        if let continuation = drainWaiters.removeValue(forKey: id) {
            continuation.resume()
        }
    }

    public func drain() async {
        flush()
        guard !draining.isEmpty else { return }
        let waiterID = UUID()
        await withTaskCancellationHandler {
            await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
                if draining.isEmpty || Task.isCancelled {
                    continuation.resume()
                } else {
                    drainWaiters[waiterID] = continuation
                }
            }
        } onCancel: {
            Task { @MainActor [weak self] in
                self?.cancelDrainWaiter(waiterID)
            }
        }
    }

    public func reconcile(_ feed: MemoryFeed, since version: Int) {
        guard version == revision, !hidden.isEmpty else { return }
        hidden = hidden.filter { $0 == pending || writes[$0] != nil }
    }
}
