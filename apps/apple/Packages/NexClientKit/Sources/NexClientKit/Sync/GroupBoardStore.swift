import Foundation
import Observation

/// Outcome of one board mutation attempted through ``GroupBoardStore``.
public enum GroupBoardWriteResult: Equatable, Sendable {
    case succeeded(GroupBoardEntry?)
    case conflict
    case notFound
    case unsupported
    case failed
}

/// Coalesced reader and version-checked writer for one group's shared status board.
@MainActor @Observable
public final class GroupBoardStore {
    public private(set) var groupID: String
    public private(set) var target: GroupBoardTarget = .group
    public private(set) var includeClosed = false

    public private(set) var entries: [GroupBoardEntry] = []
    public private(set) var boardSeq = 0
    public private(set) var works: [GroupBoardWork] = []
    public private(set) var hasLoadedCurrentScope = false
    public private(set) var knownSupported = false
    public private(set) var loading = false
    public private(set) var refreshing = false
    public private(set) var unsupported = false
    public private(set) var pollingPaused = false
    public private(set) var loadError = ""
    public private(set) var missingWork = false
    public private(set) var actionError = ""
    public private(set) var creatingBusy = false
    public private(set) var busyEntryID: String?
    public private(set) var updatingWork = false
    public let labels: GroupBoardLabels

    @ObservationIgnored private var mutationKey = GroupBoardMutationKey()
    @ObservationIgnored private var workMutationKey = GroupBoardMutationKey()
    @ObservationIgnored private var workRevision: UInt64 = 0
    @ObservationIgnored private var lastWorkRefresh = Date.distantPast
    @ObservationIgnored private var queryGeneration: UInt64 = 0
    @ObservationIgnored private var inFlight: (generation: UInt64, task: Task<Void, Never>)?
    @ObservationIgnored private var queued: (client: CoreClient, explicit: Bool)?

    public init(groupID: String, labels: GroupBoardLabels = .zh) {
        self.groupID = groupID
        self.labels = labels
    }

    public var isMutating: Bool {
        creatingBusy || busyEntryID != nil || updatingWork
    }

    public var activeCount: Int {
        entries.filter(\.isActive).count
    }

    /// Deduplicated linked works, preserving the selected work only while it is still valid.
    public var scopeWorks: [GroupBoardWork] {
        var result: [GroupBoardWork] = []
        var seen = Set<String>()
        for work in works where seen.insert(work.id).inserted {
            result.append(work)
        }
        if !missingWork, let selectedWorkID = target.workID, !seen.contains(selectedWorkID) {
            result.append(GroupBoardWork(id: selectedWorkID, title: ""))
        }
        return result
    }

    public var currentWork: GroupBoardWork? {
        guard let workID = target.workID, !missingWork else { return nil }
        return works.first { $0.id == workID }
    }

    public var currentScopeTitle: String {
        guard let selectedWorkID = target.workID else { return labels.groupScope }
        return currentWork?.displayTitle(labels: labels) ?? labels.workOptionFallback(selectedWorkID)
    }

    public func reset(groupID: String) {
        cancelPending()
        queryGeneration &+= 1
        self.groupID = groupID
        target = .group
        includeClosed = false
        entries = []
        boardSeq = 0
        works = []
        hasLoadedCurrentScope = false
        knownSupported = false
        loading = false
        refreshing = false
        unsupported = false
        pollingPaused = false
        loadError = ""
        missingWork = false
        actionError = ""
        creatingBusy = false
        busyEntryID = nil
        updatingWork = false
        workMutationKey.reset()
        mutationKey.reset()
    }

    public func selectTarget(_ next: GroupBoardTarget) {
        guard !isMutating, next != target else { return }
        cancelPending()
        queryGeneration &+= 1
        target = next
        workMutationKey.reset()
        entries = []
        boardSeq = 0
        hasLoadedCurrentScope = false
        loading = true
        pollingPaused = false
        loadError = ""
        missingWork = false
        actionError = ""
        mutationKey.reset()
    }

    public func setIncludeClosed(_ next: Bool) {
        guard !isMutating, next != includeClosed else { return }
        cancelPending()
        queryGeneration &+= 1
        includeClosed = next
        if !hasLoadedCurrentScope {
            loading = true
        }
        loadError = ""
        actionError = ""
    }

    public func clearActionError() {
        actionError = ""
    }

    public func setValidationError(_ message: String) {
        actionError = message
    }

    public func resetMutationKey() {
        mutationKey.reset()
    }

    public func cancelPending() {
        inFlight?.task.cancel()
        inFlight = nil
        queued = nil
        refreshing = false
    }

    /// Loads the full current snapshot for the active scope, coalescing concurrent triggers.
    public func load(client: CoreClient, explicit: Bool = false) async {
        guard !groupID.isEmpty else { return }
        if !explicit && (unsupported || pollingPaused) { return }
        if explicit {
            unsupported = false
            pollingPaused = false
        }
        if let running = inFlight, running.generation == queryGeneration {
            queued = (client, explicit || (queued?.explicit ?? false))
            await running.task.value
            return
        }

        var nextClient = client
        var nextExplicit = explicit

        while true {
            guard !groupID.isEmpty else { return }
            if !nextExplicit && (unsupported || pollingPaused) { return }
            if nextExplicit {
                unsupported = false
                pollingPaused = false
            }

            let requestClient = nextClient
            let gen = queryGeneration
            let gid = groupID
            let currentTarget = target
            let closed = includeClosed
            // Also pick up status-only changes from another device when history is quiet.
            let refreshWorks = currentWork?.status != nil && (nextExplicit || Date().timeIntervalSince(lastWorkRefresh) >= 15)
            refreshing = true
            if !hasLoadedCurrentScope {
                loading = true
            }

            let task = Task { @MainActor in
                do {
                    let page = try await requestClient.listGroupBoard(
                        groupID: gid,
                        target: currentTarget,
                        afterSeq: nil,
                        includeClosed: closed
                    )
                    guard !Task.isCancelled, self.queryGeneration == gen else { return }
                    self.knownSupported = true
                    self.unsupported = false
                    self.pollingPaused = false
                    self.loadError = ""
                    self.missingWork = false
                    self.boardSeq = page.boardSeq
                    let nextEntries = GroupBoard.mergeList(page, into: [], includeClosed: closed, incremental: false)
                    if self.entries != nextEntries {
                        self.entries = nextEntries
                    }
                    self.hasLoadedCurrentScope = true
                    self.loading = false
                    if currentTarget == .group || refreshWorks {
                        // Only full group snapshots carry work metadata. Never mix their
                        // entries or board sequence into the selected work board.
                        let revision = self.workRevision
                        let groupPage: GroupBoardListResponse
                        if currentTarget == .group {
                            groupPage = page
                        } else {
                            groupPage = try await requestClient.listGroupBoard(groupID: gid)
                        }
                        guard !Task.isCancelled, self.queryGeneration == gen, self.workRevision == revision else { return }
                        self.lastWorkRefresh = Date()
                        let nextWorks = groupPage.works ?? []
                        if self.works != nextWorks { self.works = nextWorks }
                    }
                } catch {
                    guard !Task.isCancelled, self.queryGeneration == gen else { return }
                    let core = CoreError.wrap(error)
                    guard !core.isCancellation else { return }
                    self.loading = false
                    if GroupBoard.isUnsupportedError(core, scope: currentTarget.scope, knownSupported: self.knownSupported) {
                        self.entries = []
                        self.works = []
                        self.boardSeq = 0
                        self.hasLoadedCurrentScope = false
                        self.unsupported = true
                        self.pollingPaused = true
                        self.loadError = ""
                        self.actionError = ""
                        self.missingWork = false
                        self.mutationKey.reset()
                    } else if currentTarget.scope == .work
                        && GroupBoard.isNotFoundError(core, scope: .work, knownSupported: self.knownSupported) {
                        self.entries = []
                        self.boardSeq = 0
                        self.hasLoadedCurrentScope = false
                        if let workID = currentTarget.workID {
                            self.works.removeAll { $0.id == workID }
                        }
                        self.missingWork = true
                        self.pollingPaused = true
                        self.actionError = ""
                        self.mutationKey.reset()
                        self.loadError = GroupBoard.loadErrorText(
                            core,
                            scope: currentTarget.scope,
                            knownSupported: self.knownSupported,
                            labels: self.labels
                        )
                    } else {
                        self.missingWork = false
                        if core.status == 401 || core.status == 403 || core.status == 404 {
                            self.entries = []
                            self.works = []
                            self.boardSeq = 0
                            self.hasLoadedCurrentScope = false
                            self.actionError = ""
                            self.pollingPaused = true
                            self.mutationKey.reset()
                        }
                        self.loadError = GroupBoard.loadErrorText(
                            core,
                            scope: currentTarget.scope,
                            knownSupported: self.knownSupported,
                            labels: self.labels
                        )
                    }
                }
            }
            inFlight = (gen, task)
            await task.value
            if inFlight?.generation == gen {
                inFlight = nil
                refreshing = false
            }
            guard let pending = queued, queryGeneration == gen, !Task.isCancelled else { break }
            queued = nil
            nextClient = pending.client
            nextExplicit = pending.explicit
        }
    }

    /// Match the menu's original work even if a native menu outlives a scope change.
    public func updateWork(client: CoreClient, workID: String, status: GroupWorkStatus) async {
        guard !groupID.isEmpty, !isMutating, hasLoadedCurrentScope, !unsupported,
              let work = currentWork, work.id == workID, let current = work.status,
              current != status, GroupWorkStatus.ownerChoices.contains(status) else { return }
        let gen = queryGeneration
        let clientID = workMutationKey.clientID(for: "\(status.rawValue):\(workID)")
        updatingWork = true
        actionError = ""
        defer {
            if queryGeneration == gen { updatingWork = false }
        }
        do {
            try await client.updateGroupWork(groupID: groupID, workID: workID, status: status, clientID: clientID)
            guard queryGeneration == gen else { return }
            workMutationKey.reset()
            // Invalidate only older work metadata, leaving the entry refresh intact.
            workRevision &+= 1
            if let index = works.firstIndex(where: { $0.id == workID }) {
                works[index].status = status
            }
        } catch {
            guard queryGeneration == gen else { return }
            let core = CoreError.wrap(error)
            guard !core.isCancellation else { return }
            if !core.isDeliveryUncertain, let code = core.status, (400..<500).contains(code) {
                workMutationKey.reset()
            }
            // A missing /work endpoint must not disable /board/list or /board/write.
            if GroupBoard.isUnsupportedError(core) {
                actionError = labels.workUnsupported
            } else {
                actionError = core.kind == .decoding || core.message.isEmpty ? labels.workUpdateFailed : core.message
                if core.status == 404 || core.status == 409 {
                    await load(client: client, explicit: true)
                }
            }
        }
    }

    /// Executes one board write with an idempotent `clientId` and automatically refreshes on success, conflict, or 404.
    @discardableResult
    public func write(client: CoreClient, action: GroupBoardWriteAction) async -> GroupBoardWriteResult {
        guard !groupID.isEmpty, !isMutating else { return .failed }
        let gen = queryGeneration
        let gid = groupID
        let currentTarget = target
        let closed = includeClosed
        let signature = action.idempotencySignature(groupID: gid, target: currentTarget)
        let clientID = mutationKey.clientID(for: signature)

        actionError = ""
        if case .post = action {
            creatingBusy = true
        } else {
            busyEntryID = action.targetEntryID ?? ""
        }
        defer {
            if queryGeneration == gen {
                creatingBusy = false
                busyEntryID = nil
            }
        }

        do {
            let response = try await client.writeGroupBoard(
                groupID: gid,
                target: currentTarget,
                clientID: clientID,
                action: action
            )
            guard queryGeneration == gen else { return .succeeded(response.entry) }
            knownSupported = true
            mutationKey.reset()
            boardSeq = max(boardSeq, response.boardSeq)
            let nextEntries = GroupBoard.applyWrite(response, action: action, to: entries, includeClosed: closed)
            if entries != nextEntries {
                entries = nextEntries
            }
            hasLoadedCurrentScope = true
            await load(client: client, explicit: true)
            return .succeeded(response.entry)
        } catch {
            guard queryGeneration == gen else { return .failed }
            let core = CoreError.wrap(error)
            guard !core.isCancellation else { return .failed }
            if GroupBoard.isUnsupportedError(core, scope: currentTarget.scope, knownSupported: knownSupported) {
                entries = []
                boardSeq = 0
                hasLoadedCurrentScope = false
                unsupported = true
                pollingPaused = true
                actionError = ""
                mutationKey.reset()
                return .unsupported
            }
            if GroupBoard.isConflictError(core) {
                mutationKey.reset()
                actionError = GroupBoard.writeErrorText(
                    core,
                    scope: currentTarget.scope,
                    knownSupported: knownSupported,
                    labels: labels
                )
                await load(client: client, explicit: true)
                return .conflict
            }
            if GroupBoard.isNotFoundError(core, scope: currentTarget.scope, knownSupported: knownSupported) {
                mutationKey.reset()
                actionError = GroupBoard.writeErrorText(
                    core,
                    scope: currentTarget.scope,
                    knownSupported: knownSupported,
                    labels: labels
                )
                await load(client: client, explicit: true)
                return .notFound
            }
            if !core.isDeliveryUncertain, let status = core.status, (400..<500).contains(status), status != 408 {
                mutationKey.reset()
            }
            actionError = GroupBoard.writeErrorText(
                core,
                scope: currentTarget.scope,
                knownSupported: knownSupported,
                labels: labels
            )
            return .failed
        }
    }
}
