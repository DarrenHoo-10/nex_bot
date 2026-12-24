import SwiftUI
import UniformTypeIdentifiers
import NexClientKit
#if os(macOS)
import AppKit
#else
import UIKit
#endif

private struct AgentStoredLaunchChoice: Codable, Equatable, Sendable {
    var model: String?
    var effort: String?
    var appliedModel: String?
    var appliedEffort: String?
    var isEmpty: Bool { model == nil && effort == nil && appliedModel == nil && appliedEffort == nil }
}

private struct AgentPersistedLaunchStore: Codable, Sendable {
    var order: [CliSessionKey] = []
    var items: [CliSessionKey: AgentStoredLaunchChoice] = [:]
}

/// Drafts survive switching between sessions; per-session model/effort choices also persist in UserDefaults.
@MainActor
enum AgentDrafts {
    private static let launchStorageKey = "nexagent.session.launchChoices"
    private static let maxStoredLaunchChoices = 200
    private static var suppressLaunchPersist = false
    private static var persistedLaunchStore: AgentPersistedLaunchStore = {
        guard let data = UserDefaults.standard.data(forKey: launchStorageKey),
              let decoded = try? JSONDecoder().decode(AgentPersistedLaunchStore.self, from: data) else {
            return AgentPersistedLaunchStore()
        }
        return decoded
    }()

    static var texts: [CliSessionKey: String] = [:]
    static var editedAt: [CliSessionKey: Date] = [:]
    static var skills: [CliSessionKey: String] = [:]
    static var images: [CliSessionKey: [CliImageUpload]] = [:]
    static var files: [CliSessionKey: [CliFileUpload]] = [:]
    static var textCards: [CliSessionKey: [PastedTextCard]] = [:]
    static var notes: [CliSessionKey: [CliNote]] = [:]
    static var goals: [CliSessionKey: String] = [:]
    static var models: [CliSessionKey: String] = persistedLaunchStore.items.compactMapValues(\.model) {
        didSet { persistDiff(oldValue, models) }
    }
    static var appliedModels: [CliSessionKey: String] = persistedLaunchStore.items.compactMapValues(\.appliedModel) {
        didSet { persistDiff(oldValue, appliedModels) }
    }
    static var efforts: [CliSessionKey: String] = persistedLaunchStore.items.compactMapValues(\.effort) {
        didSet { persistDiff(oldValue, efforts) }
    }
    static var appliedEfforts: [CliSessionKey: String] = persistedLaunchStore.items.compactMapValues(\.appliedEffort) {
        didSet { persistDiff(oldValue, appliedEfforts) }
    }
    /// The permission mode picked in the + menu, and whether the CLI still has to take it.
    static var permissions: [CliSessionKey: (mode: CliPermissionMode, pending: Bool)] = [:]

    private static func canonical(_ key: CliSessionKey) -> CliSessionKey {
        AgentSendStore.shared.canonicalKey(for: key)
    }

    static func recordLaunch(key: CliSessionKey, model: String, effort: String) {
        let k = canonical(key)
        suppressLaunchPersist = true
        if !model.isEmpty {
            models[k] = model
            appliedModels[k] = model
        }
        if !effort.isEmpty {
            efforts[k] = effort
            appliedEfforts[k] = effort
        }
        suppressLaunchPersist = false
        if stageLaunchKey(k) { flushLaunchStore() }
    }

    static func savedModel(for key: CliSessionKey, launchedFrom: CliSessionKey? = nil) -> String? {
        let k = canonical(key)
        if let value = models[k], !value.isEmpty { return value }
        if let launchedFrom, let value = models[canonical(launchedFrom)], !value.isEmpty { return value }
        return nil
    }

    static func savedEffort(for key: CliSessionKey, launchedFrom: CliSessionKey? = nil) -> String? {
        let k = canonical(key)
        if let value = efforts[k], !value.isEmpty { return value }
        if let launchedFrom, let value = efforts[canonical(launchedFrom)], !value.isEmpty { return value }
        return nil
    }

    private static func hasRawComposerContent(for key: CliSessionKey) -> Bool {
        !(texts[key] ?? "").isEmpty
            || !(skills[key] ?? "").isEmpty
            || !(images[key] ?? []).isEmpty
            || !(files[key] ?? []).isEmpty
            || !(textCards[key] ?? []).isEmpty
            || !(notes[key] ?? []).isEmpty
            || goals[key] != nil
    }

    static func hasComposerContent(for key: CliSessionKey) -> Bool {
        hasRawComposerContent(for: canonical(key))
    }

    /// Checks non-persistent editable draft fields (excluding Goal Mode, which persists across sends).
    static func hasEditableComposerPayload(for key: CliSessionKey) -> Bool {
        let k = canonical(key)
        return !(texts[k] ?? "").isEmpty
            || !(skills[k] ?? "").isEmpty
            || !(images[k] ?? []).isEmpty
            || !(files[k] ?? []).isEmpty
            || !(textCards[k] ?? []).isEmpty
            || !(notes[k] ?? []).isEmpty
    }

    /// Atomically publishes an entire window's composer snapshot to `AgentDrafts[canonical]`
    /// so concurrent edits across windows never interleave fields into a hybrid `B + X` draft.
    static func publishComposerSnapshot(
        for key: CliSessionKey,
        text: String,
        editedAt nextEditedAt: Date? = nil,
        skill: String,
        images nextImages: [CliImageUpload],
        files nextFiles: [CliFileUpload],
        cards nextCards: [PastedTextCard],
        notes nextNotes: [CliNote],
        goal nextGoal: String?
    ) {
        let k = canonical(key)
        let previousText = texts[k] ?? ""
        texts[k] = text.isEmpty ? nil : text
        if text.isEmpty {
            editedAt[k] = nil
        } else if let nextEditedAt {
            editedAt[k] = nextEditedAt
        } else if text != previousText || editedAt[k] == nil {
            editedAt[k] = Date()
        }
        skills[k] = skill.isEmpty ? nil : skill
        images[k] = nextImages.isEmpty ? nil : nextImages
        files[k] = nextFiles.isEmpty ? nil : nextFiles
        textCards[k] = nextCards.isEmpty ? nil : nextCards
        notes[k] = nextNotes.isEmpty ? nil : nextNotes
        goals[k] = nextGoal
    }

    static func clearComposerContent(for key: CliSessionKey, preserveGoal: Bool = true) {
        let k = canonical(key)
        texts[k] = nil
        editedAt[k] = nil
        skills[k] = nil
        images[k] = nil
        files[k] = nil
        textCards[k] = nil
        notes[k] = nil
        if !preserveGoal {
            goals[k] = nil
        }
    }

    static func composerFingerprint(for key: CliSessionKey) -> AgentSubmissionFingerprint {
        let k = canonical(key)
        let notesList = notes[k] ?? []
        let storedSkill = skills[k] ?? AgentSendStore.shared.existingState(for: k)?.restoredSkill ?? ""
        return AgentSubmissionFingerprint(
            rawDraft: texts[k] ?? "",
            skill: storedSkill,
            imageIDs: (images[k] ?? []).map(\.id),
            fileIDs: (files[k] ?? []).map(\.id),
            textCardIDs: (textCards[k] ?? []).map(\.id),
            noteIDs: notesList.map(\.id),
            noteBodies: notesList.map(\.body),
            goal: goals[k]
        )
    }

    static func clearTransientWorkspace() {
        texts.removeAll()
        editedAt.removeAll()
        skills.removeAll()
        images.removeAll()
        files.removeAll()
        textCards.removeAll()
        notes.removeAll()
        goals.removeAll()
        permissions.removeAll()
    }

    static func removeSession(_ key: CliSessionKey) {
        texts.removeValue(forKey: key)
        editedAt.removeValue(forKey: key)
        skills.removeValue(forKey: key)
        images.removeValue(forKey: key)
        files.removeValue(forKey: key)
        textCards.removeValue(forKey: key)
        notes.removeValue(forKey: key)
        goals.removeValue(forKey: key)
        permissions.removeValue(forKey: key)
    }

    /// What was typed while a session was being started follows it to the session it became.
    static func adopt(from launch: CliSessionKey?, to key: CliSessionKey) {
        guard let launch,
              let resolved = AgentSendStore.shared.resolveAdoptionKeys(from: launch, to: key) else { return }
        let canonicalSource = resolved.source
        let canonicalTarget = resolved.target
        guard canonicalSource != canonicalTarget else { return }

        let sourceStateSkill = AgentSendStore.shared.existingState(for: canonicalSource)?.restoredSkill ?? ""
        let targetStateSkill = AgentSendStore.shared.existingState(for: canonicalTarget)?.restoredSkill ?? ""
        let sourceHasDraft = hasRawComposerContent(for: canonicalSource) || !sourceStateSkill.isEmpty
        let targetHasDraft = hasRawComposerContent(for: canonicalTarget) || !targetStateSkill.isEmpty
        let migrateDraft = sourceHasDraft && !targetHasDraft

        func move<Value>(_ drafts: inout [CliSessionKey: Value]) {
            if let value = drafts.removeValue(forKey: canonicalSource), drafts[canonicalTarget] == nil {
                drafts[canonicalTarget] = value
            }
        }

        // Migrate all 8 composer draft fields atomically only when target has no draft (including skill & goal);
        // on conflict preserve both complete snapshots untouched so reverse rekey restores cleanly.
        if migrateDraft {
            texts[canonicalTarget] = texts.removeValue(forKey: canonicalSource)
            editedAt[canonicalTarget] = editedAt.removeValue(forKey: canonicalSource)
            let movedSkill = skills.removeValue(forKey: canonicalSource) ?? (sourceStateSkill.isEmpty ? nil : sourceStateSkill)
            skills[canonicalTarget] = movedSkill
            images[canonicalTarget] = images.removeValue(forKey: canonicalSource)
            files[canonicalTarget] = files.removeValue(forKey: canonicalSource)
            textCards[canonicalTarget] = textCards.removeValue(forKey: canonicalSource)
            notes[canonicalTarget] = notes.removeValue(forKey: canonicalSource)
            goals[canonicalTarget] = goals.removeValue(forKey: canonicalSource)
        }

        suppressLaunchPersist = true
        move(&models); move(&appliedModels); move(&efforts); move(&appliedEfforts); move(&permissions)
        suppressLaunchPersist = false
        let movedFrom = stageLaunchKey(canonicalSource)
        let movedTo = stageLaunchKey(canonicalTarget)
        if movedFrom || movedTo { flushLaunchStore() }

        AgentSendStore.shared.adoptResolved(
            from: canonicalSource,
            to: canonicalTarget,
            originalOldKey: launch,
            migrateRestoredSkill: migrateDraft
        )
    }

    private static func nonEmpty(_ value: String?) -> String? {
        guard let value, !value.isEmpty else { return nil }
        return value
    }

    private static func persistDiff(_ old: [CliSessionKey: String], _ current: [CliSessionKey: String]) {
        guard !suppressLaunchPersist else { return }
        var dirty = false
        for key in Set(old.keys).union(current.keys) where old[key] != current[key] {
            if stageLaunchKey(key) { dirty = true }
        }
        if dirty { flushLaunchStore() }
    }

    private static func stageLaunchKey(_ key: CliSessionKey) -> Bool {
        guard !CliLaunches.isLaunchKey(key) else { return false }
        let entry = AgentStoredLaunchChoice(
            model: nonEmpty(models[key]),
            effort: nonEmpty(efforts[key]),
            appliedModel: nonEmpty(appliedModels[key]),
            appliedEffort: nonEmpty(appliedEfforts[key])
        )
        let target: AgentStoredLaunchChoice? = entry.isEmpty ? nil : entry
        guard persistedLaunchStore.items[key] != target else { return false }
        persistedLaunchStore.order.removeAll { $0 == key }
        if let target {
            persistedLaunchStore.items[key] = target
            persistedLaunchStore.order.append(key)
            while persistedLaunchStore.order.count > maxStoredLaunchChoices {
                let evicted = persistedLaunchStore.order.removeFirst()
                persistedLaunchStore.items.removeValue(forKey: evicted)
            }
        } else {
            persistedLaunchStore.items.removeValue(forKey: key)
        }
        return true
    }

    private static func flushLaunchStore() {
        if let data = try? JSONEncoder().encode(persistedLaunchStore) {
            UserDefaults.standard.set(data, forKey: launchStorageKey)
        }
    }
}

/// The conversation column (transcript above the composer): the composer measures the room above it here.
private enum AgentConversationSpace {
    static let name = "agentConversation"
}

private enum AgentSidePaneMode: Hashable {
    case terminal
    case inspector
    case pastedText
    /// a file from a reply, tool row or the workspace (Web's file tab)
    case file
}

/// A message sent from this screen that the session's records do not hold yet: it shows at once, with the dots under it.
struct AgentPendingSend: Identifiable, Equatable {
    let id: UUID
    var text: String
    var pasteRanges: [CliPasteRange]?
    var localImages: [CliImageUpload]
    var uploading: Bool
    var queueSubmission: Bool
    var waitCancelled: Bool
    var outboxID: String?
    var knownQueueIDs: Set<String>
    var at: Int
    /// the items the transcript held when it was sent (or advanced past settled earlier pending turns)
    var known: Set<String>
    /// Highest server-side `item.ts` already in the transcript when sent (same clock domain as new items).
    var knownMaxTs: Int
    /// Whether the transcript had finished its initial load when the baseline was captured.
    var baselineLoaded: Bool
    /// Transcript epoch when the baseline was captured.
    var baselineEpoch: Int
    /// Confirmed absent from Core's live queue & anchors by an authoritative post-receipt refresh.
    var verifiedAbsentAfterReceipt: Bool
    /// Needs an authoritative post-receipt queue check (retained across transient failures / rev conflicts / reconnects).
    var needsAbsenceVerification: Bool
    /// Matched user ID of an earlier settled turn without a `turnId` whose trailing non-`.user` items may still arrive
    /// in subsequent batches before this prompt's own `.user` record appears.
    var priorUnfinishedTurnUserID: String?

    init(
        id: UUID = UUID(),
        text: String,
        pasteRanges: [CliPasteRange]? = nil,
        localImages: [CliImageUpload] = [],
        uploading: Bool = false,
        queueSubmission: Bool = false,
        waitCancelled: Bool = false,
        outboxID: String? = nil,
        knownQueueIDs: Set<String> = [],
        at: Int = Int(Date().timeIntervalSince1970 * 1000),
        known: Set<String>,
        knownMaxTs: Int = 0,
        baselineLoaded: Bool = true,
        baselineEpoch: Int = 0,
        verifiedAbsentAfterReceipt: Bool = false,
        needsAbsenceVerification: Bool = false,
        priorUnfinishedTurnUserID: String? = nil
    ) {
        self.id = id
        self.text = text
        self.pasteRanges = pasteRanges
        self.localImages = localImages
        self.uploading = uploading
        self.queueSubmission = queueSubmission
        self.waitCancelled = waitCancelled
        self.outboxID = outboxID
        self.knownQueueIDs = knownQueueIDs
        self.at = at
        self.known = known
        self.knownMaxTs = knownMaxTs
        self.baselineLoaded = baselineLoaded
        self.baselineEpoch = baselineEpoch
        self.verifiedAbsentAfterReceipt = verifiedAbsentAfterReceipt
        self.needsAbsenceVerification = needsAbsenceVerification
        self.priorUnfinishedTurnUserID = priorUnfinishedTurnUserID
    }

    private static let staleToleranceMs = 5_000

    private func tailSlice(in items: [CliItem], currentEpoch: Int? = nil) -> (slice: ArraySlice<CliItem>, anchored: Bool) {
        let lastKnown = items.lastIndex(where: { known.contains($0.id) })
        let baseStart = lastKnown.map { $0 + 1 } ?? 0
        let sameEpoch = currentEpoch.map { $0 == baselineEpoch } ?? true
        if sameEpoch,
           let priorUserID = priorUnfinishedTurnUserID,
           let priorIdx = items.lastIndex(where: { $0.id == priorUserID }) {
            let searchStart = priorIdx + 1
            if searchStart < items.count,
               let nextUserIdx = items[searchStart...].firstIndex(where: { $0.kind == .user }) {
                let start = max(baseStart, nextUserIdx)
                return (items[start...], true)
            }
            // Still receiving trailing non-`.user` chunks of the earlier unfinished turn; this prompt's turn has not started yet.
            return (items[items.count...], true)
        }
        guard let lastKnown else { return (items[...], false) }
        return (items[baseStart...], true)
    }

    fileprivate func isFreshItem(_ item: CliItem, anchored: Bool = false, currentEpoch: Int? = nil) -> Bool {
        guard !item.id.hasPrefix("pending:"), !known.contains(item.id) else { return false }
        let sameEpoch = currentEpoch.map { $0 == baselineEpoch } ?? true
        // Items strictly after the last known transcript anchor on the same epoch are new regardless of device/server clock skew.
        if sameEpoch && anchored { return true }
        // Only treat an empty baseline as authoritative on the same epoch when the first page had already loaded.
        if sameEpoch && baselineLoaded && known.isEmpty { return true }
        // Without a same-epoch anchor, a missing/zero timestamp can never prove freshness.
        guard item.ts > 0 else { return false }
        let baseline = knownMaxTs > 0 ? knownMaxTs : at
        let floor = baseline > Self.staleToleranceMs ? baseline - Self.staleToleranceMs : 0
        if floor > 0, item.ts < floor { return false }
        return true
    }

    fileprivate func matchesUserRecord(_ item: CliItem) -> Bool {
        guard item.kind == .user else { return false }
        if item.id == id.uuidString { return true }
        if let outboxID, !outboxID.isEmpty, item.id == outboxID { return true }
        let plain = text.trimmingCharacters(in: .whitespacesAndNewlines)
        let normalized = CliQueuedEntry.echoText(plain)
        guard !plain.isEmpty || !normalized.isEmpty else { return false }
        let rawText = item.text.trimmingCharacters(in: .whitespacesAndNewlines)
        let fullText = item.userMessageText.trimmingCharacters(in: .whitespacesAndNewlines)
        if !plain.isEmpty && (rawText == plain || fullText == plain) { return true }
        if !normalized.isEmpty {
            if CliQueuedEntry.echoText(rawText) == normalized { return true }
            if fullText != rawText && CliQueuedEntry.echoText(fullText) == normalized { return true }
        }
        return false
    }

    /// Whether this pending submission still needs a placeholder bubble (tail or inline) in the transcript.
    func needsRender(in items: [CliItem], currentEpoch: Int? = nil) -> Bool {
        uploading || waiting(in: items, currentEpoch: currentEpoch) || inlineIn(items, currentEpoch: currentEpoch)
    }

    /// Whether this direct submission should still route follow-up sends through the queue.
    func blocksDirectSend(in items: [CliItem], engine: CliEngine, currentEpoch: Int? = nil) -> Bool {
        !queueSubmission && !waitCancelled
            && (uploading || waiting(in: items, currentEpoch: currentEpoch) || awaitingAgent(in: items, engine: engine, currentEpoch: currentEpoch))
    }

    fileprivate func evaluateWaiting(
        in items: [CliItem],
        currentEpoch: Int? = nil,
        consumedUserIDs: Set<String> = []
    ) -> (isWaiting: Bool, matchedUserID: String?) {
        if uploading { return (true, nil) }
        let tail = tailSlice(in: items, currentEpoch: currentEpoch)
        for item in tail.slice where isFreshItem(item, anchored: tail.anchored, currentEpoch: currentEpoch) {
            if item.kind == .user {
                if !consumedUserIDs.contains(item.id) && matchesUserRecord(item) {
                    return (false, item.id)
                }
            } else if Self.isAgentRecord(item) {
                return (false, nil)
            }
        }
        return (true, nil)
    }

    /// Still waiting: no unconsumed new user item with its text, and nothing of the agent after it.
    func waiting(in items: [CliItem], currentEpoch: Int? = nil, consumedUserIDs: Set<String> = []) -> Bool {
        evaluateWaiting(in: items, currentEpoch: currentEpoch, consumedUserIDs: consumedUserIDs).isWaiting
    }

    func awaitingAgent(in items: [CliItem], engine: CliEngine, currentEpoch: Int? = nil) -> Bool {
        let tail = tailSlice(in: items, currentEpoch: currentEpoch)
        return !waitCancelled && !tail.slice.contains {
            isFreshItem($0, anchored: tail.anchored, currentEpoch: currentEpoch) && Self.endsLocalWait($0, engine: engine)
        }
    }

    // An idle discovery snapshot can label even a live Codex reasoning step as ended.
    fileprivate static func endsLocalWait(_ item: CliItem, engine: CliEngine) -> Bool {
        if engine == .codex {
            let info = item.turnInfo
            if info?.nativeComplete == true || info?.state == .aborted || info?.state == .failed { return true }
            if item.kind == .user && CliTranscript.isInterruptRecord(item.text) { return true }
            if item.kind == .notice && item.level == .error { return true }
            if item.kind == .assistant && (item.replyPhase == "final" || (item.turnId == nil && item.replyPhase == nil)) { return true }
            if item.kind == .turn && (item.phase == .aborted || (info == nil && item.phase == .ended)) { return true }
            // Older executors only expose the projected state.
            return info?.nativeComplete == nil && info?.state == .running
        }
        if isAgentRecord(item) { return true }
        if item.kind == .turn && item.phase != .started { return true }
        if item.kind == .user && CliTranscript.isInterruptRecord(item.text) { return true }
        guard let info = item.turnInfo else { return false }
        return info.state != .ended || info.hasDetails
    }

    fileprivate func evaluateInline(
        in items: [CliItem],
        currentEpoch: Int? = nil,
        consumedUserIDs: Set<String> = []
    ) -> (showInline: Bool, matchedUserID: String?) {
        guard !uploading, localImages.isEmpty else { return (false, nil) }
        var hasNewAgent = false
        var firstAgentTurnID: String?
        var precedingUserByTurnID: [String: String] = [:]
        var unmatchedPreAgentUserID: String?
        let tail = tailSlice(in: items, currentEpoch: currentEpoch)
        for item in tail.slice where isFreshItem(item, anchored: tail.anchored, currentEpoch: currentEpoch) {
            if item.kind == .user {
                if !hasNewAgent {
                    if !consumedUserIDs.contains(item.id) {
                        if matchesUserRecord(item) {
                            return (false, item.id)
                        }
                        if let turnId = item.turnId, !turnId.isEmpty {
                            if precedingUserByTurnID[turnId] == nil {
                                precedingUserByTurnID[turnId] = item.id
                            }
                        } else if unmatchedPreAgentUserID == nil {
                            unmatchedPreAgentUserID = item.id
                        }
                    }
                } else {
                    if !consumedUserIDs.contains(item.id),
                       let agentTurn = firstAgentTurnID, !agentTurn.isEmpty,
                       item.turnId == agentTurn {
                        return (false, item.id)
                    }
                    // Subsequent user message belongs to a later turn (even if text is identical): keep this prompt's inline bubble.
                    break
                }
            } else if Self.isAgentRecord(item) {
                if !hasNewAgent {
                    if let turnId = item.turnId, !turnId.isEmpty, let userID = precedingUserByTurnID[turnId] {
                        return (false, userID)
                    }
                    if (item.turnId == nil || item.turnId?.isEmpty == true), let userID = unmatchedPreAgentUserID {
                        return (false, userID)
                    }
                    hasNewAgent = true
                    firstAgentTurnID = item.turnId
                }
            }
        }
        return (hasNewAgent, nil)
    }

    /// Answered before this prompt's own user record appeared: show inline right before the new agent items,
    /// without letting a subsequent turn's user message B (even identical text) hide A's only user bubble.
    func inlineIn(_ items: [CliItem], currentEpoch: Int? = nil, consumedUserIDs: Set<String> = []) -> Bool {
        evaluateInline(in: items, currentEpoch: currentEpoch, consumedUserIDs: consumedUserIDs).showInline
    }

    fileprivate static func pruneSettledDirect(
        _ pending: inout [AgentPendingSend],
        items: [CliItem],
        engine: CliEngine,
        currentEpoch: Int? = nil,
        unfinishedTurnBoundary: inout AgentUnfinishedTurnBoundary?
    ) {
        if let existingBoundary = unfinishedTurnBoundary {
            if let currentEpoch, currentEpoch != existingBoundary.epoch {
                unfinishedTurnBoundary = nil
            } else if let priorIdx = items.lastIndex(where: { $0.id == existingBoundary.userID }),
                      priorIdx + 1 < items.count,
                      items[(priorIdx + 1)...].contains(where: { $0.kind == .user }) {
                unfinishedTurnBoundary = nil
            }
        }
        guard !pending.isEmpty else { return }
        var consumedWait = Set<String>()
        var consumedInline = Set<String>()
        var kept: [AgentPendingSend] = []
        kept.reserveCapacity(pending.count)
        var pendingCopy = pending
        var mutated = false

        for idx in pendingCopy.indices {
            var entry = pendingCopy[idx]
            if entry.queueSubmission {
                kept.append(entry)
                continue
            }
            let sameEpochForEntry = currentEpoch.map { $0 == entry.baselineEpoch } ?? true
            if sameEpochForEntry,
               let priorUserID = entry.priorUnfinishedTurnUserID,
               let priorIdx = items.lastIndex(where: { $0.id == priorUserID }) {
                let searchStart = priorIdx + 1
                if searchStart < items.count,
                   let nextUserIdx = items[searchStart...].firstIndex(where: { $0.kind == .user }) {
                    // Seal the finished prior turn's items into this entry's baseline now that the next `.user` arrived.
                    let priorPrefix = items[0..<nextUserIdx]
                    entry.known.formUnion(priorPrefix.map(\.id))
                    if let maxTs = priorPrefix.map(\.ts).max(), maxTs > entry.knownMaxTs {
                        entry.knownMaxTs = maxTs
                    }
                    entry.priorUnfinishedTurnUserID = nil
                    pendingCopy[idx] = entry
                    mutated = true
                }
            }
            let waitEval = entry.evaluateWaiting(in: items, currentEpoch: currentEpoch, consumedUserIDs: consumedWait)
            if let matched = waitEval.matchedUserID { consumedWait.insert(matched) }
            let inlineEval = entry.evaluateInline(in: items, currentEpoch: currentEpoch, consumedUserIDs: consumedInline)
            if let matched = inlineEval.matchedUserID { consumedInline.insert(matched) }
            let stillNeedsRender = entry.uploading || waitEval.isWaiting || inlineEval.showInline
            let stillAwaiting = entry.awaitingAgent(in: items, engine: engine, currentEpoch: currentEpoch)
            if stillNeedsRender || stillAwaiting {
                kept.append(entry)
                continue
            }

            // Advance the baseline of subsequent remaining entries (B) past this settled entry's (A) matched user row
            // and turn reply so removing A never lets B reclaim A's echo or end its wait early on A's reply.
            mutated = true
            guard sameEpochForEntry, !items.isEmpty else { continue }
            let tail = entry.tailSlice(in: items, currentEpoch: currentEpoch)
            let matchedUserID = waitEval.matchedUserID ?? inlineEval.matchedUserID
            var claimedEndIndex: Int?
            var unfinishedTurnUserIDToPropagate: String?
            if let matchedUserID,
               let userIdx = items.firstIndex(where: { $0.id == matchedUserID }) {
                claimedEndIndex = userIdx
                let userTurnID = items[userIdx].turnId
                let hasTurnID = (userTurnID?.isEmpty == false)
                var cursor = userIdx + 1
                let hasNextUserAhead = cursor < items.count && items[cursor...].contains { $0.kind == .user }
                while cursor < items.count {
                    let nextItem = items[cursor]
                    if nextItem.kind == .user {
                        // Never swallow a subsequent user prompt into remaining pending entries' `known` set.
                        break
                    }
                    if let ut = userTurnID, !ut.isEmpty, let nt = nextItem.turnId, !nt.isEmpty, nt != ut {
                        // Stop before another turn's reply so it is never absorbed into A's settled boundary.
                        break
                    }
                    if entry.isFreshItem(nextItem, anchored: tail.anchored, currentEpoch: currentEpoch) {
                        claimedEndIndex = cursor
                    }
                    cursor += 1
                }
                if !hasTurnID && !hasNextUserAhead {
                    // Absorb all currently-arrived trailing non-`.user` items of A's turn and persist A's user ID
                    // as an unfinished prior turn boundary both for remaining entries and any subsequent send B.
                    if items.count - 1 > (claimedEndIndex ?? userIdx) {
                        claimedEndIndex = items.count - 1
                    }
                    unfinishedTurnUserIDToPropagate = matchedUserID
                    unfinishedTurnBoundary = AgentUnfinishedTurnBoundary(epoch: entry.baselineEpoch, userID: matchedUserID)
                } else if hasNextUserAhead,
                          unfinishedTurnBoundary?.epoch == entry.baselineEpoch,
                          unfinishedTurnBoundary?.userID == matchedUserID {
                    unfinishedTurnBoundary = nil
                }
            } else if let endIdx = tail.slice.firstIndex(where: {
                entry.isFreshItem($0, anchored: tail.anchored, currentEpoch: currentEpoch)
                    && Self.endsLocalWait($0, engine: engine)
            }) {
                claimedEndIndex = endIdx
                let endTurnID = items[endIdx].turnId
                let startCursor = endIdx + 1
                let hasNextUserAhead = startCursor < items.count && items[startCursor...].contains { $0.kind == .user }
                if (endTurnID != nil && endTurnID?.isEmpty == false) || hasNextUserAhead {
                    var cursor = startCursor
                    while cursor < items.count {
                        let nextItem = items[cursor]
                        if nextItem.kind == .user { break }
                        if let et = endTurnID, !et.isEmpty, let nt = nextItem.turnId, !nt.isEmpty, nt != et {
                            break
                        }
                        claimedEndIndex = cursor
                        cursor += 1
                    }
                }
            }

            guard let endIndex = claimedEndIndex else { continue }
            let prefix = items[0...endIndex]
            let advancedIDs = Set(prefix.map(\.id))
            let advancedMaxTs = prefix.map(\.ts).max() ?? 0
            let nextIdx = idx + 1
            if nextIdx < pendingCopy.count {
                for j in nextIdx..<pendingCopy.count {
                    guard pendingCopy[j].baselineEpoch == entry.baselineEpoch else { continue }
                    pendingCopy[j].known.formUnion(advancedIDs)
                    if advancedMaxTs > pendingCopy[j].knownMaxTs {
                        pendingCopy[j].knownMaxTs = advancedMaxTs
                    }
                    if let unfinishedUserID = unfinishedTurnUserIDToPropagate {
                        pendingCopy[j].priorUnfinishedTurnUserID = unfinishedUserID
                    }
                }
            }
        }
        if mutated || kept.count != pending.count {
            pending = kept
        }
    }

    fileprivate static func hasActiveDirectSend(
        in pending: [AgentPendingSend],
        items: [CliItem],
        engine: CliEngine,
        currentEpoch: Int? = nil
    ) -> Bool {
        var consumedWait = Set<String>()
        for entry in pending where !entry.queueSubmission {
            let waitEval = entry.evaluateWaiting(in: items, currentEpoch: currentEpoch, consumedUserIDs: consumedWait)
            if let matched = waitEval.matchedUserID { consumedWait.insert(matched) }
            if !entry.waitCancelled
                && (entry.uploading || waitEval.isWaiting || entry.awaitingAgent(in: items, engine: engine, currentEpoch: currentEpoch)) {
                return true
            }
        }
        return false
    }

    func insertIndex(in merged: [CliItem], currentEpoch: Int? = nil) -> Int? {
        let tail = tailSlice(in: merged, currentEpoch: currentEpoch)
        for index in tail.slice.indices where isFreshItem(merged[index], anchored: tail.anchored, currentEpoch: currentEpoch) {
            return index
        }
        return nil
    }

    fileprivate static func isAgentRecord(_ item: CliItem) -> Bool {
        switch item.kind {
        case .user, .turn: return false
        case .notice: return !item.text.isEmpty
        default: return true
        }
    }
}

/// Identifies a composer payload so retries match exact drafts without mixing newer typing.
struct AgentSubmissionFingerprint: Equatable {
    let rawDraft: String
    let skill: String
    let imageIDs: [UUID]
    let fileIDs: [UUID]
    let textCardIDs: [UUID]
    let noteIDs: [String]
    let noteBodies: [String]
    let goal: String?
}

/// Retries reuse a request ID only when the delivery, payload and settings still match.
struct AgentSendRequestShape: Equatable {
    let key: CliSessionKey
    let queued: Bool
    let message: String
    var claudeSettings: CliClaudeSettings? = nil
}

/// Immutable/self-contained snapshot of a failed send so retries preserve idempotency IDs, cached uploads,
/// and first-attempt transcript baselines without overwriting newer typing in the composer.
struct AgentFailedSubmission: Equatable, Identifiable {
    var id: String { clientMessageId }
    let clientMessageId: String
    var requestId: String
    var lastSentShape: AgentSendRequestShape?
    var outboxID: String?
    var canReuseIdempotency: Bool
    var sendAttempted: Bool
    var errorMessage: String
    let rawDraft: String
    let originalEditedAt: Date?
    let skill: String
    let body: String
    let images: [CliImageUpload]
    let files: [CliFileUpload]
    let textCards: [PastedTextCard]
    var pasteRanges: [CliPasteRange]? = nil
    let notes: [CliNote]
    let goal: String?
    let preserveWhitespace: Bool
    let preview: String
    var resolvedMessage: String?
    var resolvedForKey: CliSessionKey?
    let known: Set<String>
    let knownMaxTs: Int
    let baselineLoaded: Bool
    let baselineEpoch: Int
    let at: Int
    let fingerprint: AgentSubmissionFingerprint
    var restoredIntoComposer: Bool
    var restoredDraftVersion: Int?
}

/// Cross-window composer synchronization directive tied to a globally monotonic `syncNonce`.
enum AgentComposerSyncDirective {
    case clearIfMatching(nonce: Int, expectedFingerprint: AgentSubmissionFingerprint)
    case clearDraftTextIfMatching(nonce: Int, expectedDraft: String)
    case restoreFromStore(nonce: Int)
}

/// Persisted takeover fork identity so retries reuse the same fork request/target instead of creating duplicate branches.
struct AgentPendingTakeoverFork: Equatable {
    let requestId: String
    var targetKey: CliSessionKey?
}

/// Persisted unfinished non-`turnId` prior turn boundary that survives `pruneIfIdle` until the next `.user` item arrives.
struct AgentUnfinishedTurnBoundary: Equatable {
    let epoch: Int
    let userID: String
}

/// Lightweight per-session draft version / clear / sync metadata decoupled from evictable `AgentSessionSendState`.
struct AgentDraftMetadata {
    var draftVersion: Int = 0
    var lastClearedFingerprint: AgentSubmissionFingerprint? = nil
    var lastSyncNonce: Int = 0
    var lastSyncDirective: AgentComposerSyncDirective? = nil
    var unfinishedTurnBoundary: AgentUnfinishedTurnBoundary? = nil
}

/// Per-session in-flight send, pending echo, error, and retry state shared across SwiftUI view reconstructions and rekeys.
@MainActor @Observable
final class AgentSessionSendState {
    let workspaceEpoch: Int
    var invalidated = false
    @ObservationIgnored var mergedInto: AgentSessionSendState? = nil
    var activeSendTokens: Set<UUID> = []
    var activeTakeoverTokens: Set<UUID> = []
    var sending: Bool { !activeSendTokens.isEmpty }
    var takingOver: Bool { !activeTakeoverTokens.isEmpty }
    var pending: [AgentPendingSend] = []
    var error = ""
    var failedSubmissions: [AgentFailedSubmission] = []
    var draftVersion = 0
    var syncNonce = 0
    var syncDirective: AgentComposerSyncDirective? = nil
    var restoredSkill: String? = nil
    var lastClearedFingerprint: AgentSubmissionFingerprint? = nil
    var activeQueueVerifyToken: UUID? = nil
    var pendingQueueReverify = false
    var pendingTakeoverFork: AgentPendingTakeoverFork? = nil

    init(
        workspaceEpoch: Int,
        draftVersion: Int = 0,
        syncNonce: Int = 0,
        syncDirective: AgentComposerSyncDirective? = nil,
        lastClearedFingerprint: AgentSubmissionFingerprint? = nil
    ) {
        self.workspaceEpoch = workspaceEpoch
        self.draftVersion = draftVersion
        self.syncNonce = syncNonce
        self.syncDirective = syncDirective
        self.lastClearedFingerprint = lastClearedFingerprint
    }

    var isIdle: Bool {
        activeSendTokens.isEmpty
            && activeTakeoverTokens.isEmpty
            && pending.isEmpty
            && failedSubmissions.isEmpty
            && error.isEmpty
            && (restoredSkill ?? "").isEmpty
            && activeQueueVerifyToken == nil
            && !pendingQueueReverify
            && pendingTakeoverFork == nil
    }

    func upsertFailedSubmission(_ submission: AgentFailedSubmission) {
        if let idx = failedSubmissions.firstIndex(where: { $0.clientMessageId == submission.clientMessageId }) {
            failedSubmissions[idx] = submission
        } else {
            failedSubmissions.append(submission)
        }
    }

    func removeFailedSubmission(clientMessageId: String) {
        failedSubmissions.removeAll { $0.clientMessageId == clientMessageId }
    }
}

/// Shared send-state registry keyed by `CliSessionKey`.
/// Never call `state(for:)` inside SwiftUI `body`; use read-only `existingState(for:)` for rendering.
@MainActor @Observable
final class AgentSendStore {
    static let shared = AgentSendStore()
    private(set) var workspaceEpoch: Int = 0
    private(set) var states: [CliSessionKey: AgentSessionSendState] = [:]
    private var aliases: [CliSessionKey: CliSessionKey] = [:]
    private var draftMeta: [CliSessionKey: AgentDraftMetadata] = [:]
    @ObservationIgnored private var draftVersionCounter: Int = 0
    @ObservationIgnored private var syncNonceCounter: Int = 0

    func nextSyncNonce() -> Int {
        syncNonceCounter &+= 1
        if syncNonceCounter == 0 { syncNonceCounter = 1 }
        return syncNonceCounter
    }

    func draftMetadata(for key: CliSessionKey) -> AgentDraftMetadata {
        let canonical = canonicalKey(for: key)
        return draftMeta[canonical] ?? AgentDraftMetadata()
    }

    @discardableResult
    func bumpDraftVersion(for key: CliSessionKey) -> Int {
        let canonical = canonicalKey(for: key)
        draftVersionCounter &+= 1
        if draftVersionCounter == 0 { draftVersionCounter = 1 }
        let nextVersion = draftVersionCounter
        var meta = draftMeta[canonical] ?? AgentDraftMetadata()
        meta.draftVersion = nextVersion
        draftMeta[canonical] = meta
        if let live = existingState(for: canonical) {
            live.draftVersion = nextVersion
        }
        return nextVersion
    }

    func recordClearedFingerprint(_ fingerprint: AgentSubmissionFingerprint?, for key: CliSessionKey) {
        let canonical = canonicalKey(for: key)
        var meta = draftMeta[canonical] ?? AgentDraftMetadata()
        meta.lastClearedFingerprint = fingerprint
        draftMeta[canonical] = meta
        if let live = existingState(for: canonical) {
            live.lastClearedFingerprint = fingerprint
        }
    }

    @discardableResult
    func emitSyncDirective(
        _ build: (Int) -> AgentComposerSyncDirective,
        for key: CliSessionKey,
        into targetState: AgentSessionSendState? = nil
    ) -> Int {
        let canonical = canonicalKey(for: key)
        let nonce = nextSyncNonce()
        let directive = build(nonce)
        var meta = draftMeta[canonical] ?? AgentDraftMetadata()
        meta.lastSyncNonce = nonce
        meta.lastSyncDirective = directive
        draftMeta[canonical] = meta
        let live = targetState.map(resolveLiveState) ?? existingState(for: canonical)
        if let live {
            live.syncDirective = directive
            live.syncNonce = nonce
        }
        return nonce
    }

    func canonicalKey(for key: CliSessionKey) -> CliSessionKey {
        var current = key
        var visited = Set<CliSessionKey>()
        while let next = aliases[current], visited.insert(current).inserted {
            current = next
        }
        return current
    }

    func resolveLiveState(_ state: AgentSessionSendState) -> AgentSessionSendState {
        var current = state
        var hops = 0
        while let next = current.mergedInto, hops < 16 {
            current = next
            hops += 1
        }
        return current
    }

    func isAliased(from oldKey: CliSessionKey, to newKey: CliSessionKey) -> Bool {
        aliases[oldKey] == canonicalKey(for: newKey)
    }

    func existingState(for key: CliSessionKey) -> AgentSessionSendState? {
        if let direct = states[key] { return resolveLiveState(direct) }
        let canonical = canonicalKey(for: key)
        guard canonical != key, let mapped = states[canonical] else { return nil }
        return resolveLiveState(mapped)
    }

    func state(for key: CliSessionKey) -> AgentSessionSendState {
        let canonical = canonicalKey(for: key)
        if let existing = states[canonical] {
            let live = resolveLiveState(existing)
            if live !== existing { states[canonical] = live }
            if canonical != key && states[key] !== live {
                states[key] = live
            }
            return live
        }
        if let existing = states[key] {
            let live = resolveLiveState(existing)
            states[canonical] = live
            if live !== existing { states[key] = live }
            return live
        }
        let meta = draftMeta[canonical] ?? AgentDraftMetadata()
        let created = AgentSessionSendState(
            workspaceEpoch: workspaceEpoch,
            draftVersion: meta.draftVersion,
            syncNonce: meta.lastSyncNonce,
            syncDirective: meta.lastSyncDirective,
            lastClearedFingerprint: meta.lastClearedFingerprint
        )
        states[canonical] = created
        if canonical != key {
            states[key] = created
        }
        return created
    }

    func isValid(_ state: AgentSessionSendState, expectedEpoch: Int) -> Bool {
        let live = resolveLiveState(state)
        return !live.invalidated && live.workspaceEpoch == expectedEpoch && workspaceEpoch == expectedEpoch
    }

    func releaseSendLock(_ token: UUID, sourceState: AgentSessionSendState, targetKey: CliSessionKey) {
        sourceState.activeSendTokens.remove(token)
        let liveSource = resolveLiveState(sourceState)
        if liveSource !== sourceState {
            liveSource.activeSendTokens.remove(token)
        }
        if let liveTarget = existingState(for: targetKey), liveTarget !== liveSource {
            liveTarget.activeSendTokens.remove(token)
        }
    }

    func releaseTakeoverLock(_ token: UUID, sourceState: AgentSessionSendState, targetKey: CliSessionKey?) {
        sourceState.activeTakeoverTokens.remove(token)
        let liveSource = resolveLiveState(sourceState)
        if liveSource !== sourceState {
            liveSource.activeTakeoverTokens.remove(token)
        }
        if let targetKey, let liveTarget = existingState(for: targetKey), liveTarget !== liveSource {
            liveTarget.activeTakeoverTokens.remove(token)
        }
    }

    /// Resolves `(canonicalSource, canonicalTarget)` for rekey adoption, handling idempotent repeats
    /// and reverse rekeys (e.g. `A -> B` followed by `B -> A`) without creating alias cycles or self-clears.
    func resolveAdoptionKeys(from oldKey: CliSessionKey, to newKey: CliSessionKey) -> (source: CliSessionKey, target: CliSessionKey)? {
        guard oldKey != newKey else { return nil }
        // Never allow a stale rekey from an already-superseded alias to pull a newer canonical session backward.
        guard aliases[oldKey] == nil else { return nil }
        let rawSource = canonicalKey(for: oldKey)
        var rawTarget = canonicalKey(for: newKey)
        if rawSource == rawTarget {
            // Only unwrap a reverse rekey when `oldKey` is the current canonical key and `newKey` was previously aliased to it.
            guard aliases[newKey] != nil else { return nil }
            let sharedState = states[rawSource]
            aliases.removeValue(forKey: newKey)
            if let mapped = states[newKey], mapped === sharedState {
                states.removeValue(forKey: newKey)
            }
            rawTarget = canonicalKey(for: newKey)
        }
        guard rawSource != rawTarget else { return nil }
        return (rawSource, rawTarget)
    }

    func adopt(from oldKey: CliSessionKey?, to newKey: CliSessionKey) {
        guard let oldKey, let resolved = resolveAdoptionKeys(from: oldKey, to: newKey) else { return }
        adoptResolved(from: resolved.source, to: resolved.target, originalOldKey: oldKey, migrateRestoredSkill: false)
    }

    func adoptResolved(
        from canonicalSource: CliSessionKey,
        to canonicalTarget: CliSessionKey,
        originalOldKey: CliSessionKey,
        migrateRestoredSkill: Bool
    ) {
        guard canonicalSource != canonicalTarget else { return }
        let source = states[canonicalSource].map(resolveLiveState)
        let existingTarget = states[canonicalTarget].map(resolveLiveState)

        let sourceMeta = draftMeta.removeValue(forKey: canonicalSource)
        let existingTargetMeta = draftMeta[canonicalTarget]
        let mergedVersion = max(
            sourceMeta?.draftVersion ?? 0,
            existingTargetMeta?.draftVersion ?? 0,
            source?.draftVersion ?? 0,
            existingTarget?.draftVersion ?? 0
        )
        if mergedVersion > draftVersionCounter {
            draftVersionCounter = mergedVersion
        }
        let mergedClearedFingerprint = existingTargetMeta?.lastClearedFingerprint
            ?? existingTarget?.lastClearedFingerprint
            ?? sourceMeta?.lastClearedFingerprint
            ?? source?.lastClearedFingerprint
        let targetNonce = existingTargetMeta?.lastSyncNonce ?? existingTarget?.syncNonce ?? 0
        let sourceNonce = sourceMeta?.lastSyncNonce ?? source?.syncNonce ?? 0
        let mergedSyncNonce: Int
        let mergedSyncDirective: AgentComposerSyncDirective?
        if sourceNonce > targetNonce {
            mergedSyncNonce = sourceNonce
            mergedSyncDirective = sourceMeta?.lastSyncDirective ?? source?.syncDirective
        } else {
            mergedSyncNonce = targetNonce
            mergedSyncDirective = existingTargetMeta?.lastSyncDirective ?? existingTarget?.syncDirective
        }
        let mergedUnfinishedTurnBoundary = existingTargetMeta?.unfinishedTurnBoundary
            ?? sourceMeta?.unfinishedTurnBoundary
        if sourceMeta != nil || existingTargetMeta != nil || mergedVersion > 0 || mergedClearedFingerprint != nil || mergedSyncNonce > 0 || mergedUnfinishedTurnBoundary != nil {
            draftMeta[canonicalTarget] = AgentDraftMetadata(
                draftVersion: mergedVersion,
                lastClearedFingerprint: mergedClearedFingerprint,
                lastSyncNonce: mergedSyncNonce,
                lastSyncDirective: mergedSyncDirective,
                unfinishedTurnBoundary: mergedUnfinishedTurnBoundary
            )
        }
        if let source, let target = existingTarget, source !== target {
            target.activeSendTokens.formUnion(source.activeSendTokens)
            target.activeTakeoverTokens.formUnion(source.activeTakeoverTokens)
            if !source.pending.isEmpty {
                let existingIDs = Set(target.pending.map(\.id))
                target.pending.append(contentsOf: source.pending.filter { !existingIDs.contains($0.id) })
            }
            for failed in source.failedSubmissions {
                target.upsertFailedSubmission(failed)
            }
            if target.error.isEmpty, !source.error.isEmpty {
                target.error = source.error
            }
            if target.pendingTakeoverFork == nil, let fork = source.pendingTakeoverFork {
                target.pendingTakeoverFork = fork
            }
            if source.activeQueueVerifyToken != nil || source.pendingQueueReverify {
                if target.activeQueueVerifyToken == nil, let token = source.activeQueueVerifyToken {
                    target.activeQueueVerifyToken = token
                }
                if source.pendingQueueReverify
                    || (source.activeQueueVerifyToken != nil && target.activeQueueVerifyToken != source.activeQueueVerifyToken) {
                    target.pendingQueueReverify = true
                }
            }
            target.draftVersion = mergedVersion
            target.lastClearedFingerprint = mergedClearedFingerprint
            if migrateRestoredSkill,
               (target.restoredSkill ?? "").isEmpty,
               let restored = source.restoredSkill, !restored.isEmpty {
                target.restoredSkill = restored
                emitSyncDirective({ .restoreFromStore(nonce: $0) }, for: canonicalTarget, into: target)
            }
            source.mergedInto = target
            states[canonicalSource] = target
            states[originalOldKey] = target
            for (k, v) in aliases where (v == canonicalSource || v == originalOldKey) && k != canonicalTarget {
                aliases[k] = canonicalTarget
                if states[k] != nil { states[k] = target }
            }
            source.activeSendTokens.removeAll()
            source.activeTakeoverTokens.removeAll()
            source.pending = []
            source.failedSubmissions = []
            source.error = ""
            source.pendingTakeoverFork = nil
            source.lastClearedFingerprint = nil
            source.activeQueueVerifyToken = nil
            source.pendingQueueReverify = false
            if migrateRestoredSkill {
                source.restoredSkill = nil
            }
        } else if let source {
            // Keep source/old keys and `canonicalTarget` aliased to the exact same state instance during rekey/refresh.
            if !migrateRestoredSkill {
                // Never leak source's restored skill into an existing conflicting draft on `canonicalTarget`.
                source.restoredSkill = AgentDrafts.skills[canonicalTarget]
            }
            source.draftVersion = mergedVersion
            source.lastClearedFingerprint = mergedClearedFingerprint
            states[canonicalTarget] = source
            states[canonicalSource] = source
            states[originalOldKey] = source
            for (k, v) in aliases where (v == canonicalSource || v == originalOldKey) && k != canonicalTarget {
                aliases[k] = canonicalTarget
                if states[k] != nil { states[k] = source }
            }
        } else if let target = existingTarget {
            target.draftVersion = mergedVersion
            target.lastClearedFingerprint = mergedClearedFingerprint
            states[canonicalSource] = target
            states[originalOldKey] = target
        }
        aliases[canonicalSource] = canonicalTarget
        if originalOldKey != canonicalTarget && originalOldKey != canonicalSource {
            aliases[originalOldKey] = canonicalTarget
        }
    }

    func resetWorkspace() {
        workspaceEpoch &+= 1
        for state in states.values {
            state.invalidated = true
            state.activeSendTokens.removeAll()
            state.activeTakeoverTokens.removeAll()
            state.pending = []
            state.failedSubmissions = []
            state.error = ""
            state.restoredSkill = nil
            state.syncDirective = nil
            state.lastClearedFingerprint = nil
            state.activeQueueVerifyToken = nil
            state.pendingQueueReverify = false
            state.pendingTakeoverFork = nil
        }
        states.removeAll()
        aliases.removeAll()
        draftMeta.removeAll()
    }

    func removeSession(_ key: CliSessionKey) {
        // Removing a migrated old-key alias must never invalidate the live target session's state or draft metadata.
        if aliases.removeValue(forKey: key) != nil {
            states.removeValue(forKey: key)
            return
        }
        let canonical = canonicalKey(for: key)
        if let state = states.removeValue(forKey: canonical) {
            let live = resolveLiveState(state)
            live.invalidated = true
            live.activeSendTokens.removeAll()
            live.activeTakeoverTokens.removeAll()
            live.pending = []
            live.failedSubmissions = []
            live.error = ""
            live.restoredSkill = nil
            live.syncDirective = nil
            live.lastClearedFingerprint = nil
            live.activeQueueVerifyToken = nil
            live.pendingQueueReverify = false
            live.pendingTakeoverFork = nil
        }
        draftMeta.removeValue(forKey: canonical)
        let staleAliases = aliases.filter { $0.value == canonical || $0.key == key }.map(\.key)
        for old in staleAliases {
            aliases.removeValue(forKey: old)
            states.removeValue(forKey: old)
            draftMeta.removeValue(forKey: old)
        }
    }

    /// Coalesced per-session authoritative verification for queued submissions not yet observed in live queue/anchors.
    /// Requests arriving while a verification is in flight set `pendingQueueReverify` and run a short-backoff follow-up
    /// after completion; lock ownership is released strictly by per-task token.
    func verifyPendingQueueSubmissions(for key: CliSessionKey, model: CliAgentsModel) {
        let initialCanonical = canonicalKey(for: key)
        guard let initialState = existingState(for: initialCanonical),
              !initialState.invalidated else { return }
        let hasCandidates = initialState.pending.contains {
            $0.queueSubmission && !$0.uploading
                && ($0.needsAbsenceVerification || (($0.outboxID?.isEmpty == false) && !$0.verifiedAbsentAfterReceipt))
        }
        guard hasCandidates else { return }
        if initialState.activeQueueVerifyToken != nil {
            initialState.pendingQueueReverify = true
            return
        }
        let expectedEpoch = workspaceEpoch
        let verifyToken = UUID()
        initialState.activeQueueVerifyToken = verifyToken
        initialState.pendingQueueReverify = false
        Task { @MainActor in
            var activeState = initialState
            var queriedKey = initialCanonical
            defer {
                let live = resolveLiveState(activeState)
                if activeState !== live && activeState.activeQueueVerifyToken == verifyToken {
                    activeState.activeQueueVerifyToken = nil
                }
                // Only the active token holder on `live` may release the lock, consume `pendingQueueReverify`, or schedule a follow-up.
                if live.activeQueueVerifyToken == verifyToken {
                    live.activeQueueVerifyToken = nil
                    let shouldReverify = live.pendingQueueReverify
                    live.pendingQueueReverify = false
                    let finalKey = canonicalKey(for: queriedKey)
                    let hasRemainingCandidates = live.pending.contains {
                        $0.queueSubmission && !$0.uploading
                            && ($0.needsAbsenceVerification || (($0.outboxID?.isEmpty == false) && !$0.verifiedAbsentAfterReceipt))
                    }
                    if shouldReverify
                        && isValid(live, expectedEpoch: expectedEpoch)
                        && existingState(for: finalKey) === live
                        && hasRemainingCandidates {
                        Task { @MainActor in
                            try? await Task.sleep(for: .milliseconds(250))
                            guard workspaceEpoch == expectedEpoch,
                                  isValid(live, expectedEpoch: expectedEpoch) else { return }
                            let nextKey = canonicalKey(for: finalKey)
                            guard existingState(for: nextKey) === live else { return }
                            verifyPendingQueueSubmissions(for: nextKey, model: model)
                        }
                    }
                }
            }
            for attemptIndex in 0..<2 {
                queriedKey = canonicalKey(for: queriedKey)
                activeState = resolveLiveState(activeState)
                guard isValid(activeState, expectedEpoch: expectedEpoch),
                      existingState(for: queriedKey) === activeState,
                      activeState.activeQueueVerifyToken == verifyToken else { return }
                let candidateIDs = Set(activeState.pending.compactMap { item -> UUID? in
                    guard item.queueSubmission, !item.uploading,
                          item.needsAbsenceVerification || ((item.outboxID?.isEmpty == false) && !item.verifiedAbsentAfterReceipt) else { return nil }
                    return item.id
                })
                guard !candidateIDs.isEmpty else { return }

                let revBefore = model.queueRevision[queriedKey] ?? 0
                let refreshed = await model.refreshQueueAuthoritative(queriedKey)
                activeState = resolveLiveState(activeState)
                let postKey = canonicalKey(for: queriedKey)
                guard isValid(activeState, expectedEpoch: expectedEpoch),
                      existingState(for: postKey) === activeState,
                      activeState.activeQueueVerifyToken == verifyToken else { return }

                if postKey != queriedKey {
                    // Rekeyed while refreshing `queriedKey`: never judge `postKey` absent from `queriedKey`'s snapshot; re-query `postKey`.
                    queriedKey = postKey
                    continue
                }

                let entries = model.queues[postKey]?.entries ?? []
                let anchors = model.queueAnchors[postKey]?.values.map(\.entry) ?? []
                let receipts = entries + anchors
                let clients = Set(receipts.compactMap(\.clientMessageId))
                let ids = Set(receipts.map(\.id))

                if !refreshed {
                    // Drop any entries already matched by a newer WS push that arrived during the GET;
                    // keep remaining entries marked for verification.
                    var remainingAfterMatch: [AgentPendingSend] = []
                    var stillNeedVerify = false
                    var mutated = false
                    for var item in activeState.pending {
                        if candidateIDs.contains(item.id), item.queueSubmission, !item.uploading {
                            if clients.contains(item.id.uuidString) || item.outboxID.map(ids.contains) == true {
                                mutated = true
                                continue
                            }
                            if !item.needsAbsenceVerification {
                                item.needsAbsenceVerification = true
                                mutated = true
                            }
                            stillNeedVerify = true
                        }
                        remainingAfterMatch.append(item)
                    }
                    if mutated { activeState.pending = remainingAfterMatch }
                    if stillNeedVerify && (model.queueRevision[postKey] ?? 0) != revBefore && attemptIndex == 0 {
                        continue
                    }
                    return
                }

                let loaded = model.transcript(postKey).loaded
                var next: [AgentPendingSend] = []
                var changed = false
                for var item in activeState.pending {
                    if candidateIDs.contains(item.id), item.queueSubmission, !item.uploading {
                        if clients.contains(item.id.uuidString) || item.outboxID.map(ids.contains) == true {
                            changed = true
                            continue
                        }
                        if loaded {
                            changed = true
                            continue
                        }
                        if !item.verifiedAbsentAfterReceipt || item.needsAbsenceVerification {
                            item.verifiedAbsentAfterReceipt = true
                            item.needsAbsenceVerification = false
                            changed = true
                        }
                    }
                    next.append(item)
                }
                if changed {
                    activeState.pending = next
                }
                return
            }
        }
    }

    func pruneSettledDirect(
        for key: CliSessionKey,
        in state: AgentSessionSendState,
        items: [CliItem],
        engine: CliEngine,
        currentEpoch: Int?
    ) {
        let canonical = canonicalKey(for: key)
        var boundary = draftMeta[canonical]?.unfinishedTurnBoundary
        AgentPendingSend.pruneSettledDirect(
            &state.pending,
            items: items,
            engine: engine,
            currentEpoch: currentEpoch,
            unfinishedTurnBoundary: &boundary
        )
        if boundary != draftMeta[canonical]?.unfinishedTurnBoundary {
            var meta = draftMeta[canonical] ?? AgentDraftMetadata()
            meta.unfinishedTurnBoundary = boundary
            draftMeta[canonical] = meta
        }
    }

    func activeUnfinishedTurnUserID(for key: CliSessionKey, items: [CliItem], epoch: Int) -> String? {
        let canonical = canonicalKey(for: key)
        guard let boundary = draftMeta[canonical]?.unfinishedTurnBoundary else { return nil }
        if boundary.epoch != epoch {
            draftMeta[canonical]?.unfinishedTurnBoundary = nil
            return nil
        }
        guard let priorIdx = items.lastIndex(where: { $0.id == boundary.userID }) else {
            return nil
        }
        let searchStart = priorIdx + 1
        if searchStart < items.count,
           items[searchStart...].contains(where: { $0.kind == .user }) {
            draftMeta[canonical]?.unfinishedTurnBoundary = nil
            return nil
        }
        return boundary.userID
    }

    func pruneIfIdle(for key: CliSessionKey, items: [CliItem], engine: CliEngine, currentEpoch: Int? = nil) {
        let canonical = canonicalKey(for: key)
        // Never let a stale old-key view prune a rekeyed canonical session with old transcript items.
        guard key == canonical else { return }
        // Seal any persisted unfinished-turn boundary once the epoch changes or a new `.user` item arrives,
        // even if `states[canonical]` was already evicted.
        if let boundary = draftMeta[canonical]?.unfinishedTurnBoundary {
            if let currentEpoch, currentEpoch != boundary.epoch {
                draftMeta[canonical]?.unfinishedTurnBoundary = nil
            } else if let priorIdx = items.lastIndex(where: { $0.id == boundary.userID }),
                      priorIdx + 1 < items.count,
                      items[(priorIdx + 1)...].contains(where: { $0.kind == .user }) {
                draftMeta[canonical]?.unfinishedTurnBoundary = nil
            }
        }
        guard let state = states[canonical] else { return }
        let live = resolveLiveState(state)
        // Never prune pending entries or evict state while a send or takeover is actively in flight.
        guard !live.sending && !live.takingOver else { return }
        pruneSettledDirect(for: canonical, in: live, items: items, engine: engine, currentEpoch: currentEpoch)
        guard live.isIdle else { return }
        states.removeValue(forKey: canonical)
        let staleAliases = aliases.filter { $0.value == canonical }.map(\.key)
        for old in staleAliases {
            aliases.removeValue(forKey: old)
            states.removeValue(forKey: old)
        }
    }
}

/// A stream revision changes with every token. Only a different turn or transcript epoch
/// invalidates the identity of a live prompt.
struct AgentRevisionTarget: Equatable {
    let key: CliSessionKey
    let epoch: Int
    let turnID: String
    let messageID: String

    init?(session: CliSession, transcript: CliAgentsModel.Transcript, last: CliConversationTurn?) {
        guard transcript.loaded, session.state == .running || session.state == .waiting,
              let last, last.showsProgress,
              !last.items.contains(where: { $0.kind == .notice && $0.level == .error }),
              let user = last.items.last(where: { $0.kind == .user && !$0.queued }),
              !user.id.isEmpty, !user.id.hasPrefix("guide:"), !user.id.hasPrefix("pending:") else { return nil }
        key = session.key
        epoch = transcript.epoch
        turnID = last.id
        messageID = user.id
    }
}

private extension CliSession {
    var managedProtocol: Bool {
        (engine == .agy && sendVia == "acp") || (engine == .zcode && sendVia == "host" && liveIn == .background)
    }
    /// External idle `agy` / `zcode` session without a host-only route; can be resumed into a managed process on send.
    var canTakeOverProtocol: Bool {
        (engine == .agy && sendVia != "acp") || (engine == .zcode && sendVia == nil)
    }
}

#if os(iOS)
/// The session title with Web's status chip under it. It sits in the centre, so a chip that comes and goes
/// never moves the buttons beside it.
private struct AgentNavigationTitle: View {
    let title: String
    let status: (text: String, tone: CliTone)?

    var body: some View {
        VStack(spacing: 1) {
            Text(title)
                .font(Theme.font(15, weight: .semibold))
                .foregroundStyle(Theme.nexAgentInk)
                .lineLimit(1)
                .truncationMode(.tail)
            if let status {
                CliChip(text: status.text, tone: status.tone)
            }
        }
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(.isHeader)
    }
}

private extension View {
    /// An opaque bar like the Bot chat. Under the translucent iOS 26 bar, scrolled cards showed through as blurred,
    /// moving shapes beside the back button that looked like toolbar controls.
    func agentSessionNavigationBar() -> some View {
        toolbarBackground(Theme.nexAgentCanvas, for: .navigationBar)
            .toolbarBackground(.visible, for: .navigationBar)
    }
}
#endif

private extension CliItem {
    var userMessageText: String {
        let paths = images.filter { $0.hasPrefix("/api/cli-agents/images/") && !text.contains($0) }
        return ([text] + paths).filter { !$0.isEmpty }.joined(separator: "\n")
    }

    var cleanUserMessageText: String {
        let cleanText = CliTranscript.stripLeadingMemoryContext(text)
        let paths = images.filter { $0.hasPrefix("/api/cli-agents/images/") && !cleanText.contains($0) }
        return ([cleanText] + paths).filter { !$0.isEmpty }.joined(separator: "\n")
    }
}

/// Owned above the lazy rows so a queue reconciliation or a stream reset cannot lose the edit.
@MainActor @Observable private final class AgentRevision {
    let target: AgentRevisionTarget
    let original: CliItem
    let attachments: String
    private let initialDraft: String
    var draft: String
    var expired = false
    var issue = ""
    private var attempt: (text: String, id: String)?

    init(target: AgentRevisionTarget, original: CliItem) {
        self.target = target
        self.original = original
        // Devices without file upload append inline text files after the prompt.
        let text = original.cleanUserMessageText
        let split = text.range(of: #"(?:^|\n\n)文件：[^\r\n]+\r?\n"#, options: .regularExpression)?.lowerBound ?? text.endIndex
        let inlineFiles = String(text[split...]).trimmingCharacters(in: .newlines)
        let (caption, images) = AgentImageMessage.contents(of: String(text[..<split]))
        let files = CliFileRefs.sentFiles(in: caption)
        var body = caption
        for file in files.reversed() { body.removeSubrange(file.range) }
        initialDraft = body.trimmingCharacters(in: .whitespacesAndNewlines)
        draft = initialDraft
        let media = images.map { "![\($0.name)](\($0.path))" }
        let references = media + files.map { String(caption[$0.range]) } + [inlineFiles]
        attachments = references.filter { !$0.isEmpty }.joined(separator: "\n\n")
    }

    var message: String {
        if draft == initialDraft { return original.cleanUserMessageText.trimmingCharacters(in: .whitespacesAndNewlines) }
        return [draft.trimmingCharacters(in: .whitespacesAndNewlines), attachments].filter { !$0.isEmpty }.joined(separator: "\n\n")
    }

    var validation: String? {
        if message.utf8.count > CoreClient.cliMaxSendBytes { return "内容太长" }
        if message.firstMatch(of: /^\/[\w-]+(?:\s|$)/) != nil { return "不能将消息改为命令" }
        return nil
    }

    func rejected(_ error: Error) {
        let failure = CoreError.wrap(error)
        if failure.code == "turn_changed" { expired = true; return }
        // A lost HTTP response can still mean the prompt was delivered. Reuse its ID on retry.
        if let status = failure.status, (400..<500).contains(status), failure.code != "unknown" { attempt = nil }
        issue = CliErrorText.text(for: failure, fallback: "重新生成失败")
    }

    func requestID(for message: String) -> String {
        if let attempt, attempt.text == message { return attempt.id }
        let id = UUID().uuidString
        attempt = (message, id)
        return id
    }
}

/// Kept out of the detail body: one more inline alert pushes its modifier chain past the type-checker budget.
private struct AgentGuidanceAlert: ViewModifier {
    @Binding var message: String?

    func body(content: Content) -> some View {
        content.alert("操作结果待确认", isPresented: Binding(get: { message != nil }, set: { if !$0 { message = nil } })) {
            Button("知道了", role: .cancel) { message = nil }
        } message: {
            Text(message ?? "")
        }
    }
}

/// Opens a CLI session inside the macOS floating panel (nil on iOS).
private struct AgentOpenFloatKey: EnvironmentKey {
    static var defaultValue: (@MainActor (CliSessionKey) -> Void)? { nil }
}

extension EnvironmentValues {
    var agentOpenFloat: (@MainActor (CliSessionKey) -> Void)? {
        get { self[AgentOpenFloatKey.self] }
        set { self[AgentOpenFloatKey.self] = newValue }
    }
}

/// Per-window mount state box so rekey navigation follows only the originating mounted window without touching main `selectedKey`.
@MainActor
private final class AgentDetailMountState {
    var mounted = false
    var activeKey: CliSessionKey = ""
}

/// The session chat, workspace inspector and persistent remote terminal.
@MainActor
private final class IOSContextAnchorCache {
    #if os(iOS)
    var composerTopY: CGFloat = 0
    #endif
}

private struct AgentIOSContextOverlay {
    #if os(iOS)
    let open: Binding<Bool>
    let anchorCache: IOSContextAnchorCache
    let composerTopY: Binding<CGFloat>
    let compactRequestNonce: Int
    #endif
}

struct AgentSessionDetail: View {
    #if os(macOS)
    @Environment(\.controlActiveState) private var controlActiveState
    @Environment(\.agentOpenFloat) private var agentOpenFloat
    #endif
    @State private var detailVisible = false
    @State private var mountState = AgentDetailMountState()
    @Environment(\.scenePhase) private var scenePhase
    let model: CliAgentsModel
    let workspace: WorkspaceStore
    let key: CliSessionKey
    var autoFocusComposer: Bool = false
    var compact: Bool = false
    let openAssistant: (String) -> Void
    /// The session continues under another key (or user navigates to a lead/worker session).
    let onKeyChange: (CliSessionKey) -> Void

    @State private var statsQuotas: CliStatsQuotasResponse?
    @State private var quotaReadFailed = false
    @State private var celebrateNonce = 0
    @State private var prevSessionState: CliSessionState?
    #if os(iOS)
    @Environment(Navigation.self) private var phoneNavigation: Navigation?
    @State private var phoneActionsOpen = false
    @State private var pendingPhoneAction: (() -> Void)?
    @State private var projectSessionsOpen = false
    @State private var teamSwitcher = AgentTeamSwitchState()
    @State private var contextPanelOpen = false
    @State private var contextAccountID: String?
    @State private var contextComposerTopY: CGFloat = 0
    @State private var contextAnchorCache = IOSContextAnchorCache()
    @State private var contextCompactRequestNonce = 0
    @State private var phoneBottomSafeInset: CGFloat = AgentSessionLayout.initialBottomSafeInset
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass
    #endif
    @State private var composerFocusBridge = IOSKeyboardDismissBridge()
    @State private var editingQueue: CliQueuedEntry?
    @State private var guides: [AgentGuide] = []
    @State private var revision: AgentRevision?
    @State private var branchingSession = false
    @State private var branchError: String?
    @State private var guidanceError: String?
    @State private var terminalError: String?
    @State private var executionTarget: CliAgentsModel.ExecutionTarget?
    @State private var transcriptScrollPillVisible = false
    @State private var sidePaneOverlayVisible = false

    private var sendState: AgentSessionSendState? { AgentSendStore.shared.existingState(for: key) }
    private var sending: Bool { sendState?.sending ?? false }
    private var takingOver: Bool { sendState?.takingOver ?? false }
    private var pending: [AgentPendingSend] { sendState?.pending ?? [] }

    private var pendingBinding: Binding<[AgentPendingSend]> {
        let targetKey = key
        return Binding(
            get: { AgentSendStore.shared.existingState(for: targetKey)?.pending ?? [] },
            set: { value in
                if !value.isEmpty || AgentSendStore.shared.existingState(for: targetKey) != nil {
                    AgentSendStore.shared.state(for: targetKey).pending = value
                }
            }
        )
    }

    private struct ReconcileToken: Equatable {
        let key: CliSessionKey
        let failedIDs: [String]
        let sending: Bool
        let matchedUserIDs: [String]
        let queueSignature: [String]
        let anchorSignature: [String]
    }

    private var reconcileToken: ReconcileToken {
        let canonical = AgentSendStore.shared.canonicalKey(for: key)
        guard let state = sendState, !state.invalidated else {
            return ReconcileToken(
                key: canonical,
                failedIDs: [],
                sending: false,
                matchedUserIDs: [],
                queueSignature: [],
                anchorSignature: []
            )
        }
        let reconcilable = state.failedSubmissions.filter { $0.canReuseIdempotency && $0.sendAttempted }
        guard !reconcilable.isEmpty else {
            return ReconcileToken(
                key: canonical,
                failedIDs: [],
                sending: state.sending,
                matchedUserIDs: [],
                queueSignature: [],
                anchorSignature: []
            )
        }
        var trackedIDs = Set<String>()
        var failedIDTokens: [String] = []
        failedIDTokens.reserveCapacity(reconcilable.count)
        for failed in reconcilable {
            trackedIDs.insert(failed.clientMessageId)
            if let outboxID = failed.outboxID, !outboxID.isEmpty {
                trackedIDs.insert(outboxID)
                failedIDTokens.append("\(failed.clientMessageId):\(outboxID)")
            } else {
                failedIDTokens.append(failed.clientMessageId)
            }
        }
        let t = model.transcript(key)
        let matchedUserIDs = t.items.compactMap { item -> String? in
            guard item.kind == .user, trackedIDs.contains(item.id) else { return nil }
            return item.id
        }
        let qState = model.queueState(for: key)
        let queueSig = (qState.queue?.entries ?? []).map {
            "\($0.id):\($0.status):\($0.clientMessageId ?? "")"
        }
        let anchorSig = qState.anchors.values.map {
            "\($0.entry.id):\($0.entry.status):\($0.entry.clientMessageId ?? "")"
        }.sorted()
        return ReconcileToken(
            key: canonical,
            failedIDs: failedIDTokens,
            sending: state.sending,
            matchedUserIDs: matchedUserIDs,
            queueSignature: queueSig,
            anchorSignature: anchorSig
        )
    }

    private func reconcileFailedSubmission(for targetKey: CliSessionKey) {
        let canonical = AgentSendStore.shared.canonicalKey(for: targetKey)
        guard let state = AgentSendStore.shared.existingState(for: canonical),
              !state.invalidated,
              !state.failedSubmissions.isEmpty else { return }

        let qState = model.queueState(for: targetKey)
        let liveEntries = qState.queue?.entries ?? []
        let anchorEntries = qState.anchors.values.map(\.entry)
        let receipts = liveEntries + anchorEntries
        let t = model.transcript(targetKey)
        let userItemIDs = Set(t.items.lazy.filter { $0.kind == .user }.map(\.id))

        var reconciledIDs: [String] = []
        var clearFingerprint: AgentSubmissionFingerprint?

        // Only authoritative ID matches may destructively clear a failed submission and its restored draft.
        for failed in state.failedSubmissions where failed.canReuseIdempotency && failed.sendAttempted {
            let matchedByQueueID = receipts.contains { entry in
                entry.clientMessageId == failed.clientMessageId
                    && entry.status != "withdrawn"
                    && entry.status != "failed"
            }
            let matchedByTranscriptID = userItemIDs.contains(failed.clientMessageId)
                || (failed.outboxID.map { !$0.isEmpty && userItemIDs.contains($0) } ?? false)

            if matchedByQueueID || matchedByTranscriptID {
                reconciledIDs.append(failed.clientMessageId)
                if failed.restoredIntoComposer,
                   let restoredVersion = failed.restoredDraftVersion,
                   state.draftVersion == restoredVersion {
                    clearFingerprint = failed.fingerprint
                }
            }
        }

        guard !reconciledIDs.isEmpty else { return }
        let removedSet = Set(reconciledIDs)
        state.failedSubmissions.removeAll { removedSet.contains($0.clientMessageId) }
        var emittedSync = false
        if let clearFingerprint, AgentDrafts.composerFingerprint(for: canonical) == clearFingerprint {
            AgentDrafts.clearComposerContent(for: canonical)
            state.restoredSkill = nil
            AgentSendStore.shared.recordClearedFingerprint(clearFingerprint, for: canonical)
            AgentSendStore.shared.emitSyncDirective(
                { .clearIfMatching(nonce: $0, expectedFingerprint: clearFingerprint) },
                for: canonical,
                into: state
            )
            emittedSync = true
        }
        if let session = model.session(for: targetKey) {
            if emittedSync {
                let capturedEpoch = AgentSendStore.shared.workspaceEpoch
                let pruneKey = targetKey
                let pruneEngine = session.engine
                Task { @MainActor in
                    try? await Task.sleep(for: .milliseconds(150))
                    guard AgentSendStore.shared.workspaceEpoch == capturedEpoch else { return }
                    let latest = model.transcript(pruneKey)
                    AgentSendStore.shared.pruneIfIdle(for: pruneKey, items: latest.items, engine: pruneEngine, currentEpoch: latest.epoch)
                }
            } else {
                AgentSendStore.shared.pruneIfIdle(for: targetKey, items: t.items, engine: session.engine, currentEpoch: t.epoch)
            }
        }
    }

    // Right side pane & Team panel state
    @State private var sidePaneOpen = false
    @State private var sidePaneMode: AgentSidePaneMode = .inspector
    /// The file shown in the side panel, and the panel it replaced (back to it on close).
    @State private var paneFile: AgentFileTarget?
    @State private var paneFileReturn: AgentSidePaneMode?
    /// Once opened for this session, the terminal view stays mounted (hidden when closed) so PTY survives tab/panel toggles.
    @State private var terminalMounted = false
    @State private var inspectorTab: AgentWorkbenchTab = .sideChats
    @State private var sessionInfoOpen = false
    @State private var notes: [CliNote] = []
    @State private var sideChatPrefill: String?
    @State private var sideChatQuote: String?
    @State private var selectionCoordinator = AgentSelectionCoordinator()
    @State private var previewingPastedCard: PastedTextCard?
    @State private var pastedCardAction: PastedCardAction?
    @State private var discussionFocusRequest = 0
    @State private var teamPanelOpen = false
    @State private var minimizedRequestID: String?
    @State private var confirmingCancelDispatch: CliAttentionDispatch?
    @State private var actionError = ""
    #if os(iOS)
    @State private var visibilityToken = UUID()
    #endif

    private var isVisiblyViewingSession: Bool {
        guard detailVisible, scenePhase == .active, model.selectedKey == key,
              !CliLaunches.isLaunchKey(key), session != nil else { return false }
        #if os(macOS)
        guard controlActiveState == .key else { return false }
        #else
        guard phoneNavigation == nil
                || (!phoneNavigation!.showMenu
                    && ((phoneNavigation!.rootTab == .agent && phoneNavigation!.path.isEmpty)
                        || phoneNavigation!.path.last == .agentSessions)),
              !projectSessionsOpen, !phoneActionsOpen, !teamSwitcher.coversDetail,
              usesSidePane || (executionTarget == nil && !sidePaneOpen && !teamPanelOpen && previewingPastedCard == nil) else { return false }
        #endif
        return true
    }

    private var visibleAttention: CliAttentionView? {
        guard isVisiblyViewingSession else { return nil }
        return model.attention(for: key)
    }

    #if os(iOS)
    private var visibleSessionKeysForNotifications: Set<CliSessionKey> {
        guard isVisiblyViewingSession else { return [] }
        var keys: Set<CliSessionKey> = [key]
        if resolvedKey != key { keys.insert(resolvedKey) }
        return keys
    }
    #endif

    /// A session being started shows as itself at once; the computer starts it in the background.
    private var resolvedKey: CliSessionKey { model.resolvedRekeyTarget(for: key) }
    private var launch: CliLaunch? { model.launches.first { $0.key == key } }
    private var session: CliSession? {
        if let direct = model.session(for: key), !model.isDeleted(direct) { return direct }
        if resolvedKey != key, let rekeyed = model.session(for: resolvedKey), !model.isDeleted(rekeyed) {
            return rekeyed
        }
        return launch.map(CliLaunches.row)
    }

    /// Web's header chip: a starting session's launch status, else 运行中 / 离线 / 已停止.
    private static func headerStatus(_ session: CliSession, launch: CliLaunch?) -> (text: String, tone: CliTone)? {
        let tone = CliSessions.tone(session)
        if let text = launch.flatMap(launchStatus) { return (text, tone) }
        guard tone == .running || tone == .offline || tone == .stopped else { return nil }
        return (CliSessions.statusLabel(session), tone)
    }

    private static func launchStatus(_ launch: CliLaunch) -> String? {
        switch launch.phase {
        case .starting, .sending, .sent: nil
        case .failed: launch.target == nil ? "未启动" : "发送失败"
        }
    }

    private static let lapsedRetryText = "刚才的请求过期了，我没来得及处理。请重新发起。"

    private func sendLapsedRetry(_ session: CliSession) {
        let retryText = Self.lapsedRetryText
        let viewKey = session.key
        let sourceKey = AgentSendStore.shared.canonicalKey(for: viewKey)
        let capturedEpoch = AgentSendStore.shared.workspaceEpoch
        let modelGen = model.workspaceGeneration
        let modelScope = model.currentWorkspaceScope
        let transcript = model.transcript(sourceKey)
        let existingItems = transcript.items
        let priorUnfinishedTurnUserID = AgentSendStore.shared.activeUnfinishedTurnUserID(
            for: sourceKey,
            items: existingItems,
            epoch: transcript.epoch
        )
        let entry = AgentPendingSend(
            text: retryText,
            localImages: [],
            uploading: false,
            queueSubmission: false,
            knownQueueIDs: [],
            known: Set(existingItems.map(\.id)),
            knownMaxTs: existingItems.map(\.ts).max() ?? 0,
            baselineLoaded: transcript.loaded,
            baselineEpoch: transcript.epoch,
            priorUnfinishedTurnUserID: priorUnfinishedTurnUserID
        )
        let lockToken = UUID()
        let initialState = AgentSendStore.shared.state(for: sourceKey)
        initialState.activeSendTokens.insert(lockToken)
        initialState.pending.append(entry)
        Task {
            var targetKey = sourceKey
            var baselineKey = sourceKey
            var activeState = initialState
            var sendDispatched = false
            defer {
                AgentSendStore.shared.releaseSendLock(lockToken, sourceState: activeState, targetKey: targetKey)
            }
            @MainActor func refreshPendingBaselineIfRekeyed(_ nextKey: CliSessionKey) {
                guard !sendDispatched, nextKey != baselineKey else { return }
                baselineKey = nextKey
                let nextTranscript = model.transcript(nextKey)
                let nextItems = nextTranscript.items
                let nextUnfinished = AgentSendStore.shared.activeUnfinishedTurnUserID(
                    for: nextKey,
                    items: nextItems,
                    epoch: nextTranscript.epoch
                )
                let live = AgentSendStore.shared.resolveLiveState(activeState)
                activeState = live
                if let idx = live.pending.firstIndex(where: { $0.id == entry.id }) {
                    live.pending[idx].known = Set(nextItems.map(\.id))
                    live.pending[idx].knownMaxTs = nextItems.map(\.ts).max() ?? 0
                    live.pending[idx].baselineLoaded = nextTranscript.loaded
                    live.pending[idx].baselineEpoch = nextTranscript.epoch
                    live.pending[idx].priorUnfinishedTurnUserID = nextUnfinished
                }
            }
            @MainActor func isLapsedAlive(for checkKey: CliSessionKey? = nil) -> Bool {
                let live = AgentSendStore.shared.resolveLiveState(activeState)
                activeState = live
                guard AgentSendStore.shared.isValid(live, expectedEpoch: capturedEpoch),
                      live.activeSendTokens.contains(lockToken),
                      model.activeClient(generation: modelGen, scope: modelScope) != nil else { return false }
                let currentCanonical = AgentSendStore.shared.canonicalKey(for: targetKey)
                if currentCanonical != targetKey {
                    let prev = targetKey
                    targetKey = currentCanonical
                    refreshPendingBaselineIfRekeyed(currentCanonical)
                    if mountState.mounted && (mountState.activeKey == viewKey || mountState.activeKey == prev) {
                        onKeyChange(currentCanonical)
                    }
                }
                let keyToCheck = checkKey ?? targetKey
                if let mapped = AgentSendStore.shared.existingState(for: keyToCheck) {
                    return mapped === live
                }
                return checkKey != nil && checkKey != targetKey && AgentSendStore.shared.existingState(for: targetKey) === live
            }
            do {
                guard isLapsedAlive() else { return }
                if session.state == .stopped {
                    let requestedKey = AgentSendStore.shared.canonicalKey(for: targetKey)
                    targetKey = requestedKey
                    let nextKey = try await model.continueSession(requestedKey)
                    let currentCanonical = AgentSendStore.shared.canonicalKey(for: requestedKey)
                    let checkKey: CliSessionKey? = (currentCanonical == requestedKey) ? nextKey : nil
                    guard isLapsedAlive(for: checkKey) else { return }
                    let postCanonical = AgentSendStore.shared.canonicalKey(for: requestedKey)
                    if postCanonical == requestedKey && nextKey != requestedKey {
                        AgentDrafts.adopt(from: requestedKey, to: nextKey)
                        targetKey = AgentSendStore.shared.canonicalKey(for: nextKey)
                    } else {
                        targetKey = postCanonical
                    }
                    activeState = AgentSendStore.shared.resolveLiveState(activeState)
                    refreshPendingBaselineIfRekeyed(targetKey)
                    if targetKey != viewKey && mountState.mounted && (mountState.activeKey == viewKey || mountState.activeKey == requestedKey) {
                        onKeyChange(targetKey)
                    }
                }
                guard isLapsedAlive(),
                      let liveClient = model.activeClient(generation: modelGen, scope: modelScope) else { return }
                refreshPendingBaselineIfRekeyed(targetKey)
                sendDispatched = true
                _ = try await liveClient.cliSend(
                    key: targetKey,
                    text: retryText,
                    clientMessageId: entry.id.uuidString,
                    requestId: UUID().uuidString
                )
            } catch {
                guard isLapsedAlive() else { return }
                activeState.pending.removeAll { $0.id == entry.id }
                if targetKey != sourceKey,
                   let sourceState = AgentSendStore.shared.existingState(for: sourceKey),
                   sourceState !== activeState {
                    sourceState.pending.removeAll { $0.id == entry.id }
                }
                actionError = CliErrorText.text(for: error, fallback: "发送失败")
            }
        }
    }

    private struct QueueVerifyTrigger: Equatable {
        let key: CliSessionKey
        let connected: Bool
        let revision: Int
    }

    private var queueVerifyTrigger: QueueVerifyTrigger {
        let canonical = AgentSendStore.shared.canonicalKey(for: key)
        return QueueVerifyTrigger(
            key: canonical,
            connected: model.connected,
            revision: model.queueState(for: canonical).revision
        )
    }

    private var detailBodyWithLifecycle: some View {
        Group {
            if let session {
                content(session)
            } else {
                Text("会话不存在").foregroundStyle(Theme.nexAgentMuted).frame(maxWidth: .infinity, maxHeight: .infinity)
                    .background(Theme.nexAgentCanvas)
            }
        }
        #if os(iOS)
        .toolbar(AgentSessionLayout.isPhone && session != nil && executionTarget == nil ? .hidden : .visible, for: .navigationBar)
        #endif
        .onAppear {
            detailVisible = true
            mountState.mounted = true
            mountState.activeKey = key
            model.openSession(key)
            AgentSendStore.shared.verifyPendingQueueSubmissions(for: key, model: model)
            consumePendingTerminal()
        }
        .onDisappear {
            detailVisible = false
            mountState.mounted = false
            #if os(iOS)
            contextPanelOpen = false
            composerFocusBridge.overlayOpen = false
            AgentNotifier.shared.setVisibleCliSession(id: visibilityToken, workspace: workspace, keys: [])
            #endif
            if let session {
                let t = model.transcript(key)
                AgentSendStore.shared.pruneIfIdle(for: key, items: t.items, engine: session.engine, currentEpoch: t.epoch)
            }
            model.closeSession(key)
        }
        .onChange(of: visibleAttention, initial: true) { _, view in
            if let view {
                #if os(macOS)
                model.markSeenIfNeeded(view, source: .desktopAuto)
                #else
                model.markSeenIfNeeded(view, source: .mobile)
                #endif
            }
        }
        #if os(iOS)
        .onChange(of: visibleSessionKeysForNotifications, initial: true) { _, keys in
            AgentNotifier.shared.setVisibleCliSession(id: visibilityToken, workspace: workspace, keys: keys)
        }
        #endif
        .onChange(of: key, initial: true) { _, nextKey in
            mountState.activeKey = nextKey
            AgentDrafts.adopt(from: model.launchedFrom[nextKey], to: nextKey)
            let canonicalNext = AgentSendStore.shared.canonicalKey(for: nextKey)
            notes = AgentDrafts.notes[canonicalNext] ?? []
            selectionCoordinator.syncNotes(notes)
        }
        .onChange(of: notes, initial: true) { _, currentNotes in
            selectionCoordinator.syncNotes(currentNotes)
        }
        .onChange(of: workspace.client.statsCache.generation) { _, _ in
            statsQuotas = nil
            quotaReadFailed = false
        }
        .task(id: "\(key)|\(scenePhase == .active)|\(workspace.client.statsCache.generation)") {
            guard scenePhase == .active, !workspace.client.statsCache.accessDenied else { return }
            await refreshQuotas()
            while !Task.isCancelled {
                do { try await Task.sleep(for: .seconds(60)) } catch { return }
                await refreshQuotas()
            }
        }
        .onChange(of: session?.state) { oldState, newState in
            let previous = oldState ?? prevSessionState
            prevSessionState = newState
            if previous == .running && newState == .idle {
                celebrateNonce += 1
                Task { await refreshQuotas() }
            }
        }
        .onChange(of: key) { previous, next in
            // Launch promotion retains this view's identity and does not fire onAppear again.
            model.closeSession(previous)
            model.openSession(next)
            AgentSendStore.shared.verifyPendingQueueSubmissions(for: next, model: model)
            editingQueue = nil
            revision = nil
            terminalMounted = false
            previewingPastedCard = nil
            pastedCardAction = nil
            if sidePaneMode == .terminal || sidePaneMode == .pastedText || sidePaneMode == .file {
                sidePaneOpen = false
            }
            paneFile = nil
            paneFileReturn = nil
            executionTarget = nil
            transcriptScrollPillVisible = false
            if inspectorTab == .execution {
                inspectorTab = .sideChats
                if sidePaneMode == .inspector { sidePaneOpen = false }
            }
            sessionInfoOpen = false
            teamPanelOpen = false
            #if os(iOS)
            contextPanelOpen = false
            #endif
            confirmingCancelDispatch = nil
            actionError = ""
            sideChatQuote = nil
            selectionCoordinator.dismissAll(clearNativeSelection: true)
            consumePendingTerminal()
        }
        .onChange(of: reconcileToken, initial: true) { _, _ in
            reconcileFailedSubmission(for: key)
        }
        .onChange(of: queueVerifyTrigger) { _, trigger in
            if trigger.connected {
                AgentSendStore.shared.verifyPendingQueueSubmissions(for: key, model: model)
            }
        }
        .onChange(of: session.map(CliSessions.canAttach)) { _, allowed in
            if allowed == false, sidePaneMode == .terminal {
                sidePaneOpen = false
                terminalMounted = false
            }
            consumePendingTerminal()
        }
        .onChange(of: model.pendingTerminalKey) { _, _ in
            consumePendingTerminal()
        }
    }

    var body: some View {
        detailBodyWithLifecycle
        .alert(
            "取消派活",
            isPresented: Binding(get: { confirmingCancelDispatch != nil }, set: { if !$0 { confirmingCancelDispatch = nil } }),
            presenting: confirmingCancelDispatch
        ) { dispatch in
            Button("取消", role: .cancel) { confirmingCancelDispatch = nil }
            Button("确认", role: .destructive) {
                confirmingCancelDispatch = nil
                performCancelDispatch(dispatch.id)
            }
        } message: { dispatch in
            let title = dispatch.title.isEmpty ? "当前派活" : dispatch.title
            Text("取消派活「\(title)」？")
        }
        #if os(iOS)
        .background {
            if executionTarget == nil && !sidePaneOpen && !sessionInfoOpen && !teamPanelOpen && !contextPanelOpen && !teamSwitcher.coversDetail && confirmingCancelDispatch == nil {
                Group {
                    Button("") { stepDetailSession(1) }
                        .keyboardShortcut(.downArrow, modifiers: [.option, .command])
                    Button("") { stepDetailSession(-1) }
                        .keyboardShortcut(.upArrow, modifiers: [.option, .command])
                }
                .opacity(0)
                .frame(width: 0, height: 0)
                .allowsHitTesting(false)
                .accessibilityHidden(true)
            }
        }
        #endif
        .modifier(AgentGuidanceAlert(message: $guidanceError))
        .alert("分支会话启动失败", isPresented: Binding(get: { branchError != nil }, set: { if !$0 { branchError = nil } })) {
            Button("知道了", role: .cancel) { branchError = nil }
        } message: {
            Text(branchError ?? "")
        }
        .alert("无法打开终端", isPresented: Binding(get: { terminalError != nil }, set: { if !$0 { terminalError = nil } })) {
            Button("知道了", role: .cancel) { terminalError = nil }
        } message: {
            Text(terminalError ?? "")
        }
    }

    #if os(iOS)
    private func phoneHeader(_ session: CliSession, teamRuns: [CliTeamRunView], attach: Bool) -> some View {
        let activeRun = teamRuns.first { $0.status.isLive }
        let hasHistory = teamRuns.contains { !$0.visibleWorkers.isEmpty }
        let teamLabel: String? = activeRun != nil ? "协作" : (hasHistory ? "协作记录" : nil)
        return AgentPhoneSessionHeader(
            title: model.displayTitle(for: session),
            status: Self.headerStatus(session, launch: launch)?.text,
            terminalVisible: attach && terminalMounted && sidePaneOpen && sidePaneMode == .terminal,
            terminalAvailable: attach || canMaterializeTerminal(session),
            teamLabel: teamLabel, teamOpen: teamPanelOpen, workspaceOpen: sessionInfoOpen,
            openSessions: {
                sessionInfoOpen = false
                teamPanelOpen = false
                projectSessionsOpen = true
            },
            selectTerminal: { terminal in
                sessionInfoOpen = false
                teamPanelOpen = false
                if terminal { openTerminalOrMaterialize(session, attach: attach) }
                else { sidePaneOpen = false }
            },
            toggleTeam: {
                sessionInfoOpen = false
                teamPanelOpen.toggle()
            },
            toggleWorkspace: {
                teamPanelOpen = false
                sessionInfoOpen.toggle()
            }
        )
    }

    @ViewBuilder private func compactPadTitle(_ session: CliSession) -> some View {
        if let phoneNavigation, !phoneNavigation.regularWidth {
            HStack(spacing: 0) {
                Button { phoneNavigation.selectTab(.bot) } label: {
                    PlushTabIcon(agent: false, size: 23, active: false)
                        .frame(width: 44, height: 44).contentShape(Rectangle())
                }
                .chatPress(.icon).accessibilityLabel("切换到 Bot")
                sessionTitle(session)
                    .padding(.horizontal, 10)
                    .background(Capsule().fill(Theme.card).shadow(color: .black.opacity(0.08), radius: 2, y: 1))
            }
            .padding(.trailing, 3)
            .background(Capsule().fill(Theme.secondary))
            .frame(maxWidth: 224)
        } else {
            sessionTitle(session)
        }
    }

    private func sessionTitle(_ session: CliSession) -> some View {
        Button { projectSessionsOpen = true } label: {
            VStack(spacing: 2) {
                HStack(spacing: 4) {
                    Text(model.displayTitle(for: session))
                        .font(Theme.font(15, weight: .semibold)).lineLimit(1).minimumScaleFactor(0.8)
                    Image(systemName: "chevron.down").font(.system(size: 9, weight: .semibold))
                }
                HStack(spacing: 4) {
                    Text(CliSessions.projectLabel(session) + " · " + session.engine.label)
                        .font(Theme.font(11.5)).foregroundStyle(Theme.muted).lineLimit(1)
                    if let status = Self.headerStatus(session, launch: launch) {
                        CliChip(text: status.text, tone: status.tone).fixedSize()
                    }
                }
            }
            .foregroundStyle(Theme.ink).frame(maxWidth: 208, minHeight: 40).contentShape(Rectangle())
        }
        .chatPress(.button)
        .accessibilityHint("切换同一项目的会话")
    }

    private func phoneActions(_ session: CliSession, hasTeam: Bool) -> some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 4) {
                Text(model.displayTitle(for: session)).font(Theme.font(18, weight: .semibold))
                    .lineLimit(2).padding(.bottom, 8)
                actionRow("工作区面板", "sidebar.right") { teamPanelOpen = false; sessionInfoOpen = true }
                if hasTeam { actionRow("协作", "network") { sessionInfoOpen = false; teamPanelOpen = true } }
                if let phoneNavigation, phoneNavigation.regularWidth {
                    Divider().padding(.vertical, 4)
                    actionRow("返回 Bot", "bubble.left.and.bubble.right") { phoneNavigation.selectTab(.bot) }
                }
            }
            .padding(24).foregroundStyle(Theme.ink)
        }
        .modifier(PhoneWorkspaceSheet())
    }

    private func performPendingPhoneAction() {
        let action = pendingPhoneAction
        pendingPhoneAction = nil
        action?()
    }

    private func actionRow(_ title: String, _ icon: String, perform: @escaping () -> Void) -> some View {
        Button {
            pendingPhoneAction = perform
            phoneActionsOpen = false
        } label: {
            HStack(spacing: 14) {
                Image(systemName: icon).frame(width: 22)
                Text(title)
                Spacer()
                Image(systemName: "chevron.right").font(.caption).foregroundStyle(Theme.muted)
            }
            .frame(minHeight: 48).contentShape(Rectangle())
        }
        .chatPress(.row)
    }
    #endif

    private func canMaterializeTerminal(_ session: CliSession) -> Bool {
        session.online && model.workbenchMeta(for: session.key)?.hasPendingHandoff == true && session.engine != .agy && session.engine != .zcode
    }

    private func consumePendingTerminal() {
        guard model.pendingTerminalKey == key else { return }
        if let session, CliSessions.canAttach(session) {
            model.pendingTerminalKey = nil
            openTerminalPane()
        }
    }

    private func openTerminalOrMaterialize(_ session: CliSession, attach: Bool) {
        if attach || !canMaterializeTerminal(session) {
            openTerminalPane()
            return
        }
        let requestedKey = AgentSendStore.shared.canonicalKey(for: session.key)
        let pendingPerm = AgentDrafts.permissions[requestedKey]?.pending == true ? AgentDrafts.permissions[requestedKey]?.mode : nil
        let pendingModel = AgentDrafts.models[requestedKey]
        let pendingEffort = AgentDrafts.efforts[requestedKey]
        Task {
            do {
                let res = try await model.materializeHandoff(requestedKey, effort: pendingEffort, model: pendingModel, permissions: pendingPerm)
                let finalKey = AgentSendStore.shared.canonicalKey(for: model.resolvedRekeyTarget(for: res.key))
                if AgentSendStore.shared.canonicalKey(for: requestedKey) == requestedKey && finalKey != requestedKey {
                    AgentDrafts.adopt(from: requestedKey, to: finalKey)
                }
                let canonicalRes = AgentSendStore.shared.canonicalKey(for: finalKey)
                if let pendingPerm, res.permissions == pendingPerm {
                    AgentDrafts.permissions[canonicalRes] = (pendingPerm, false)
                }
                if canonicalRes != key {
                    model.pendingTerminalKey = canonicalRes
                    onKeyChange(canonicalRes)
                } else {
                    model.pendingTerminalKey = canonicalRes
                    consumePendingTerminal()
                }
            } catch {
                terminalError = CliErrorText.text(for: error, fallback: "无法启动待交接终端")
            }
        }
    }

    private func openTerminalPane() {
        #if os(iOS)
        composerFocusBridge.dismiss(force: true)
        #endif
        terminalMounted = true
        sidePaneMode = .terminal
        sidePaneOpen = true
        sessionInfoOpen = false
        teamPanelOpen = false
    }

    private func openFilePane(_ target: AgentFileTarget) {
        if !(sidePaneOpen && sidePaneMode == .file) { paneFileReturn = sidePaneOpen ? sidePaneMode : nil }
        paneFile = target
        sidePaneMode = .file
        sidePaneOpen = true
        sessionInfoOpen = false
        teamPanelOpen = false
    }

    private func closeFilePane() {
        paneFile = nil
        if let back = paneFileReturn {
            sidePaneMode = back
            paneFileReturn = nil
        } else {
            sidePaneOpen = false
        }
    }

    /// macOS always, iPad at regular width: Web's right-hand panel instead of sheets and full-screen pages.
    private var usesSidePane: Bool {
        #if os(macOS)
        return true
        #else
        return horizontalSizeClass == .regular && UIDevice.current.userInterfaceIdiom != .phone
        #endif
    }

    private func performCancelDispatch(_ dispatchId: String) {
        Task {
            actionError = ""
            do { try await model.cancelDispatch(id: dispatchId) }
            catch { actionError = CliErrorText.text(for: error) }
        }
    }

    #if os(iOS)
    private func stepDetailSession(_ delta: Int) {
        let keys = model.visibleSessionKeys.isEmpty
            ? model.displaySessions.filter { !model.isDeleted($0) && !model.isSideSession($0) && !model.isArchived($0) }.map(\.key)
            : model.visibleSessionKeys
        guard let next = CliAttention.stepSession(visibleKeys: keys, selectedKey: key, delta: delta) else { return }
        onKeyChange(next)
    }
    #endif

    private func openInspector(_ tab: AgentWorkbenchTab) {
        inspectorTab = tab
        sidePaneMode = .inspector
        sidePaneOpen = true
        sessionInfoOpen = false
        teamPanelOpen = false
    }

    private func openPastedTextPreview(_ card: PastedTextCard) {
        previewingPastedCard = card
        guard usesSidePane else { return }
        sidePaneMode = .pastedText
        sidePaneOpen = true
        sessionInfoOpen = false
        teamPanelOpen = false
    }

    private func openExecution(_ target: CliAgentsModel.ExecutionTarget) {
        guard target.key == key, model.transcript(key).epoch == target.epoch else { return }
        executionTarget = target
        sessionInfoOpen = false
        teamPanelOpen = false
        if usesSidePane {
            openInspector(.execution)
        } else {
            sidePaneOpen = false
        }
    }

    private func refreshQuotas(force: Bool = false) async {
        let client = workspace.client
        let scope = client.statsCache.generation
        let page = try? await client.readStats(CliStatsQuery(tab: .quotas), force: force)
        guard !Task.isCancelled, scope == workspace.client.statsCache.generation else { return }
        if case .quotas(let quotas)? = page, quotas.error?.isEmpty != false {
            statsQuotas = quotas
            quotaReadFailed = false
        } else {
            // Keep the current login's sample and its timestamp on a transient failure.
            quotaReadFailed = true
        }
    }

    private func content(_ session: CliSession) -> some View {
        let attach = CliSessions.canAttach(session)
        let phoneTerminal = AgentSessionLayout.isPhone && attach && terminalMounted && sidePaneOpen && sidePaneMode == .terminal
        let launch = self.launch
        let launchFailure: String? = {
            guard let launch, case .failed(let reason) = launch.phase else { return nil }
            return reason
        }()
        let requestKey = launch?.target ?? key
        let cards = model.shownCards(requestKey)
        let dismissLapsed: () -> Void = {
            model.dismissRequests(requestKey, ids: cards.filter { model.cardState($0) == .expired }.map(\.view.id))
        }
        let pendingCards = cards.filter { model.cardState($0) == .pending }
        let teamRuns = model.teamPaneRuns(forLead: key)
        let workerBinding = model.workerBinding(for: key)
        let leadTitle: String = workerBinding.flatMap { b in
            model.session(for: b.run.leadKey).map { model.displayTitle(for: $0) } ?? b.run.title
        } ?? ""
        let sideCount = model.sideSessionCount(for: key)

        let canForkCliSession: Bool = {
            guard !CliLaunches.isLaunchKey(session.key),
                  !model.isTeamWorker(session),
                  CliSessions.deviceBlocker(model.device(session.deviceId), engine: session.engine) == nil,
                  model.device(session.deviceId)?.cliAgents?.forkEngines?.contains(session.engine) == true else {
                return false
            }
            if let parent = model.parentKey(of: session), model.workbenchMeta(for: parent)?.parent != nil {
                return false
            }
            return true
        }()

        #if os(iOS)
        let hideComposer = !usesSidePane && revision != nil
        let phoneTerminalVisible = !usesSidePane && attach && terminalMounted && sidePaneOpen && sidePaneMode == .terminal
        let phoneExecutionVisible = !usesSidePane && executionTarget != nil
        #endif
        let visibleCards: [CliRequestRecord] = pendingCards.isEmpty
            ? cards
            : [pendingCards[0]] + cards.filter { model.cardState($0) != .pending && $0.view.kind == .secretReveal }
        let activeModalCard: CliRequestRecord? = visibleCards.first { record in
            model.cardState(record) == .pending && record.view.kind != .secretFill && record.view.kind != .secretReveal
        }
        let inlineCards = visibleCards.filter { $0.view.id != activeModalCard?.view.id }
        let modalMinimized = activeModalCard.map { minimizedRequestID == $0.view.id } ?? false
        #if os(iOS)
        let contextPanelBlocked = sessionInfoOpen
            || teamPanelOpen
            || hideComposer
            || phoneTerminalVisible
            || phoneExecutionVisible
            || (activeModalCard != nil && !modalMinimized)
        let keyboardDismissBlocked = contextPanelOpen || contextPanelBlocked
        let companionsHidden = compact
            || !usesSidePane
            || hideComposer
            || phoneTerminalVisible
            || phoneExecutionVisible
            || sidePaneOverlayVisible
            || modalMinimized
            || transcriptScrollPillVisible
            || contextPanelOpen
        #else
        let keyboardDismissBlocked = sessionInfoOpen || teamPanelOpen
            || (activeModalCard != nil && !modalMinimized)
            || (!usesSidePane && (executionTarget != nil || (attach && terminalMounted && sidePaneOpen && sidePaneMode == .terminal)))
        let companionsHidden = compact
            || sidePaneOverlayVisible
            || modalMinimized
            || transcriptScrollPillVisible
        #endif
        let sessionTelemetry = AgentComposerTelemetrySnapshot.build(
            context: session.context,
            quotas: statsQuotas,
            quotaReadFailed: quotaReadFailed,
            quotaDenied: workspace.client.statsCache.accessDenied,
            isRunning: session.online && session.state == .running,
            engine: session.engine,
            deviceId: session.deviceId,
            sessionTelemetry: model.telemetry(for: key) ?? session.telemetry
        )

        #if os(iOS)
        let phoneExtendsBottomSafeArea = AgentSessionLayout.isPhone && !hideComposer
        let overlayBottomSafeInset: CGFloat = (phoneExtendsBottomSafeArea && phoneBottomSafeInset > 0 && phoneBottomSafeInset <= 44) ? phoneBottomSafeInset : 0
        let iosComposerBottomPadding: CGFloat = overlayBottomSafeInset > 0 ? 16 : 10
        let contextOverlay = AgentIOSContextOverlay(
            open: $contextPanelOpen,
            anchorCache: contextAnchorCache,
            composerTopY: $contextComposerTopY,
            compactRequestNonce: contextCompactRequestNonce
        )
        #else
        let overlayBottomSafeInset: CGFloat = 0
        let iosComposerBottomPadding: CGFloat = 10
        let contextOverlay = AgentIOSContextOverlay()
        #endif

        let conversationColumn = ZStack {
        VStack(spacing: 0) {
            #if os(macOS)
            if !compact {
                macHeader(session, attach: attach, teamRuns: teamRuns, sideCount: sideCount, status: launch.flatMap(Self.launchStatus))
            }
            #endif
            ZStack(alignment: .topTrailing) {
            VStack(spacing: 0) {
            if !CliLaunches.isLaunchKey(key), let view = model.attention(for: key), let dispatch = view.dispatch {
                AgentDispatchBar(
                    view: view,
                    dispatch: dispatch,
                    asked: pendingCards.count,
                    bots: workspace.state?.bots ?? [],
                    onOpenBot: openAssistant,
                    onCancelDispatch: { confirmingCancelDispatch = dispatch }
                )
            }
            if !actionError.isEmpty {
                HStack(spacing: 8) {
                    Text(actionError)
                        .font(.caption)
                        .foregroundStyle(Theme.danger)
                    Spacer(minLength: 4)
                    Button {
                        actionError = ""
                    } label: {
                        Image(systemName: "xmark")
                            .font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(Theme.nexAgentMuted)
                    }
                    .buttonStyle(.plain)
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 6)
                .background(Theme.nexAgentInset)
                .overlay(alignment: .bottom) { Rectangle().fill(Theme.nexAgentBorder).frame(height: 1) }
            }
            if let workerBinding {
                HStack(spacing: 0) {
                    AgentTeamWorkerBanner(
                        binding: workerBinding,
                        leadTitle: leadTitle,
                        session: session,
                        pendingCount: model.pendingCount(for: key),
                        onOpenLead: onKeyChange
                    )
                    #if os(iOS)
                    if !usesSidePane {
                        AgentTeamSwitcher(model: model, run: workerBinding.run, selectedKey: key, onSelect: onKeyChange, picker: $teamSwitcher)
                    }
                    #endif
                }
                #if os(iOS)
                .padding(.trailing, 6)
                .background(Theme.nexAgentInset)
                #endif
            }
            #if os(iOS)
            if !usesSidePane, workerBinding == nil, let run = teamRuns.first(where: { $0.status.isLive }) {
                AgentTeamSwitcher(model: model, run: run, selectedKey: key, onSelect: onKeyChange, picker: $teamSwitcher)
            }
            #endif
            AgentTranscript(
                model: model,
                session: session,
                openExecution: openExecution,
                executionVisible: sidePaneOpen && sidePaneMode == .inspector && inspectorTab == .execution,
                sessionGuides: $guides,
                editing: $editingQueue,
                sending: sending,
                engine: session.engine,
                active: session.state == .running || session.state == .waiting,
                running: session.state == .running,
                working: launchFailure == nil && session.online && session.state == .running ? "输出中" : nil,
                suppressWaiting: launchFailure != nil || !pendingCards.isEmpty,
                pending: pendingBinding,
                revision: $revision,
                scrollPillVisible: $transcriptScrollPillVisible,
                onSelectSession: { onKeyChange($0) },
                branching: branchingSession,
                branch: canForkCliSession ? { itemId in
                    guard !branchingSession else { return }
                    branchingSession = true
                    // the branch ends at this reply where the computer can cut a session; older ones carry it whole
                    let forkAt: CliForkPoint? = model.device(session.deviceId)?.cliAgents?.features.contains("forkAt") == true
                        ? CliForkPoint(itemId: itemId, turnId: model.transcript(key).items.first { $0.id == itemId }?.turnId)
                        : nil
                    Task {
                        defer { branchingSession = false }
                        do {
                            let forkedKey = try await model.forkWorkbenchSession(session, title: "", kind: .fork, requestId: UUID().uuidString, forkAt: forkAt)
                            onKeyChange(forkedKey)
                        } catch {
                            branchError = CliErrorText.text(for: error, fallback: "分支会话启动失败")
                        }
                    }
                } : nil,
                iosFocusBridge: composerFocusBridge,
                iosKeyboardDismissBlocked: keyboardDismissBlocked
            )
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .id(model.logicalSessionIdentity(for: key))
            .environment(\.agentSelectionCoordinator, selectionCoordinator)
            .onChange(of: workspace.cliTranslationState, initial: true) { _, settings in
                if let settings { model.applyTranslationEnabled(settings.version > 0 && settings.available, auto: settings.auto, version: settings.version) }
            }

            if !inlineCards.isEmpty {
                ScrollView {
                    VStack(spacing: 8) {
                        ForEach(inlineCards) { record in
                            AgentRequestCard(
                                model: model,
                                record: record,
                                queueCount: model.cardState(record) == .pending ? pendingCards.count : 1,
                                onDiscuss: { discussionFocusRequest += 1 },
                                onGuidanceError: { guidanceError = $0 },
                                onRetry: {
                                    dismissLapsed()
                                    sendLapsedRetry(session)
                                },
                                onDismiss: {
                                    model.dismissRequests(requestKey, ids: [record.view.id])
                                }
                            )
                        }
                    }
                    .frame(maxWidth: 740)
                    .frame(maxWidth: .infinity)
                    .padding(.horizontal, 14).padding(.vertical, 6)
                }
                .frame(maxHeight: 220)
            }

            if let activeModalCard, modalMinimized {
                AgentRequestMinimizedBar(
                    record: activeModalCard,
                    queueCount: pendingCards.count
                ) {
                    minimizedRequestID = nil
                }
                .frame(maxWidth: 740)
                .frame(maxWidth: .infinity)
                .padding(.horizontal, 14).padding(.vertical, 6)
            }

            if let launch, let launchFailure {
                VStack(alignment: .leading, spacing: 6) {
                    AgentByline(engine: launch.request.engine)
                    Text(launchFailure).font(.footnote).foregroundStyle(Theme.danger)
                    HStack(spacing: 10) {
                        Button("重试") { model.retryLaunch(launch.id) }.buttonStyle(ConversationActionButtonStyle())
                        Button("关闭") { model.dismissLaunch(launch.id) }.buttonStyle(ConversationActionButtonStyle(tone: .dark))
                    }
                }
                .frame(maxWidth: 740, alignment: .leading)
                .frame(maxWidth: .infinity)
                .padding(.horizontal, 14).padding(.vertical, 6)
            }

            AgentComposer(
                client: workspace.client,
                model: model,
                session: session,
                telemetry: sessionTelemetry,
                refreshQuotas: { await refreshQuotas(force: true) },
                celebrateNonce: celebrateNonce,
                autoFocus: autoFocusComposer,
                hideCompanions: companionsHidden,
                floating: compact,
                notes: $notes,
                guides: $guides,
                editingQueue: $editingQueue,
                previewingPastedCard: $previewingPastedCard,
                pastedCardAction: $pastedCardAction,
                onPreviewPastedCard: { openPastedTextPreview($0) },
                discussionFocusRequest: discussionFocusRequest,
                editingRevision: revision != nil,
                hasBlockingModal: activeModalCard != nil,
                onOpenInSide: !compact && CliSessions.deviceBlocker(model.device(session.deviceId), engine: session.engine) == nil ? { text in
                    sideChatPrefill = text
                    openInspector(.sideChats)
                } : nil,
                onWillSend: dismissLapsed,
                shouldFollowRekey: { fromKey in
                    mountState.mounted
                        && (mountState.activeKey == fromKey
                            || AgentSendStore.shared.canonicalKey(for: mountState.activeKey) == fromKey)
                },
                focusBridge: composerFocusBridge,
                contextOverlay: contextOverlay,
                iosBottomPadding: iosComposerBottomPadding,
                onKeyChange: { next in onKeyChange(next) }
            )
            .disabled(revision != nil)
            #if os(iOS)
            .frame(height: hideComposer ? 0 : nil)
            .layoutPriority(1)
            .allowsHitTesting(!hideComposer)
            .opacity(hideComposer ? 0 : 1)
            .accessibilityHidden(hideComposer)
            #endif
        }
        .background(Theme.nexAgentCanvas)
        .background(AgentCoordinateHostBridge(coordinator: selectionCoordinator))
        .coordinateSpace(.named(AgentConversationSpace.name))

            let canSideChat = !compact && CliSessions.deviceBlocker(model.device(session.deviceId), engine: session.engine) == nil
            AgentSelectionFloatingOverlay(
                coordinator: selectionCoordinator,
                notes: notes,
                canSide: canSideChat,
                onCopy: { quote in
                    copyAgentText(quote)
                },
                onSaveNote: { saved, blockID, context in
                    if let blockID, let start = saved.start, let end = saved.end, let context {
                        AgentNoteAnchorCache.shared.record(
                            AgentNoteAnchorRecord(blockID: blockID, start: start, end: end, context: context),
                            for: saved.id
                        )
                    }
                    if let idx = notes.firstIndex(where: { $0.id == saved.id }) {
                        notes[idx] = saved
                    } else {
                        notes.append(saved)
                    }
                    AgentNoteAnchorCache.shared.prune(keeping: Set(notes.map(\.id)))
                    discussionFocusRequest += 1
                },
                onDeleteNote: { noteID in
                    notes.removeAll { $0.id == noteID }
                    AgentNoteAnchorCache.shared.remove(noteID)
                    discussionFocusRequest += 1
                },
                onOpenSide: canSideChat ? { quote in
                    sideChatQuote = quote
                    openInspector(.sideChats)
                } : nil,
                bottomSafeInset: overlayBottomSafeInset
            )

            if !phoneTerminal {
                sessionPanels(session, teamRuns: teamRuns, attach: attach, bottomSafeInset: overlayBottomSafeInset)
            }
            #if os(iOS)
            if !phoneTerminal && !hideComposer && contextPanelOpen {
                floatingContextLayer(session: session, telemetry: sessionTelemetry)
            }
            #endif
            }
            // The iPhone file sheet must outlive the floating card that opened it.
            .agentFileLinks(model: model, key: key)
        }
        #if os(iOS)
        // Match Android's low bottom composer dock on iPhone by extending into the home-indicator
        // container safe area while keeping the `.keyboard` safe area intact.
        .ignoresSafeArea(phoneExtendsBottomSafeArea ? .container : [], edges: .bottom)
        #endif
        .animation(.easeOut(duration: 0.16), value: sessionInfoOpen)
        .animation(.easeOut(duration: 0.16), value: teamPanelOpen)
        #if os(iOS)
        .animation(.easeOut(duration: 0.16), value: contextPanelOpen)
        .onChange(of: contextPanelOpen) { _, open in
            composerFocusBridge.overlayOpen = open
            if open {
                sessionInfoOpen = false
                teamPanelOpen = false
                selectionCoordinator.dismissAll(clearNativeSelection: false)
                if contextComposerTopY != contextAnchorCache.composerTopY {
                    contextComposerTopY = contextAnchorCache.composerTopY
                }
            }
        }
        .onChange(of: contextPanelBlocked) { _, blocked in
            if blocked && contextPanelOpen {
                contextPanelOpen = false
            }
        }
        #endif

        if let activeModalCard, !modalMinimized {
            #if os(iOS)
            let modalAlignment: Alignment = .bottom
            #else
            let modalAlignment: Alignment = .center
            #endif
            ZStack(alignment: modalAlignment) {
                Color.black.opacity(0.42)
                    .ignoresSafeArea()
                    .onTapGesture { minimizedRequestID = activeModalCard.view.id }
                AgentRequestCard(
                    model: model,
                    record: activeModalCard,
                    queueCount: pendingCards.count,
                    isModal: true,
                    onDiscuss: {
                        minimizedRequestID = pendingCards.dropFirst().first?.view.id
                        discussionFocusRequest += 1
                    },
                    onGuidanceError: { guidanceError = $0 },
                    onMinimize: { minimizedRequestID = activeModalCard.view.id }
                )
                .id(activeModalCard.view.id)
                #if os(macOS)
                .frame(maxWidth: 560, maxHeight: 580)
                .padding(24)
                #else
                .frame(maxWidth: .infinity)
                #endif
            }
            .transition(.opacity)
        }
        }
        .animation(.easeOut(duration: 0.18), value: activeModalCard?.view.id)
        .animation(.easeOut(duration: 0.18), value: modalMinimized)

        let sidePaneVisible: Bool = {
            guard sidePaneOpen else { return false }
            switch sidePaneMode {
            case .terminal: return attach && terminalMounted
            case .inspector: return true
            case .pastedText: return previewingPastedCard != nil
            case .file: return paneFile != nil
            }
        }()
        #if os(macOS)
        return sidePaneLayout(conversationColumn, session: session, attach: attach, visible: !compact && sidePaneVisible)
        #else
        let regular = usesSidePane
        // iPhone swaps in a full page for execution details; iPad shows them in the side panel like the Mac.
        let pagedExecution = executionTarget != nil && !regular
        return Group {
            if regular {
                sidePaneLayout(conversationColumn, session: session, attach: attach, visible: sidePaneVisible)
            } else {
                VStack(spacing: 0) {
                    if AgentSessionLayout.isPhone && !pagedExecution {
                        phoneHeader(session, teamRuns: teamRuns, attach: attach)
                    }
                    phoneLayout(conversationColumn, session: session, attach: attach, teamRuns: teamRuns)
                        .onGeometryChange(for: CGFloat.self) { $0.safeAreaInsets.bottom } action: { inset in
                            guard AgentSessionLayout.isPhone else { return }
                            let rounded = inset.rounded()
                            if phoneBottomSafeInset != rounded { phoneBottomSafeInset = rounded }
                        }
                }
            }
        }
        .navigationTitle(pagedExecution ? "执行详情" : model.displayTitle(for: session))
        .navigationBarTitleDisplayMode(.inline)
        .navigationBarBackButtonHidden(pagedExecution)
        .agentSessionNavigationBar()
        .onChange(of: horizontalSizeClass) { _, size in
            // a file panel has no iPhone form; the workspace and pasted text fall back to their sheets
            if size != .regular && sidePaneMode == .file { sidePaneOpen = false; paneFile = nil; paneFileReturn = nil }
        }
        .toolbar {
            if !AgentSessionLayout.isPhone || pagedExecution {
                sessionToolbar(session, teamRuns: teamRuns, sideCount: sideCount, launch: launch, regular: regular, pagedExecution: pagedExecution)
            }
        }
        .sheet(isPresented: $projectSessionsOpen, onDismiss: performPendingPhoneAction) {
            ProjectSessionPicker(model: model, current: session) { target in
                projectSessionsOpen = false
                if target != key { onKeyChange(target) }
            }
        }
        .sheet(isPresented: $phoneActionsOpen, onDismiss: performPendingPhoneAction) {
            phoneActions(session, hasTeam: teamRuns.contains { $0.status.isLive || !$0.visibleWorkers.isEmpty })
        }
        .sheet(item: Binding(get: { regular ? nil : previewingPastedCard }, set: { previewingPastedCard = $0 })) { card in
            PastedTextPreviewPane(
                card: card,
                surface: .nexAgent,
                actionsDisabled: sending,
                onShowInInput: {
                    guard !sending else { return }
                    pastedCardAction = .expand(card.id)
                    previewingPastedCard = nil
                },
                onRemove: {
                    guard !sending else { return }
                    pastedCardAction = .remove(card.id)
                },
                onClose: { previewingPastedCard = nil }
            )
            .presentationDetents([.medium, .large])
            .presentationDragIndicator(.visible)
        }
        .sheet(isPresented: Binding(
            get: { !regular && sidePaneOpen && sidePaneMode == .inspector && inspectorTab == .sideChats },
            set: { if !$0 { sidePaneOpen = false } }
        )) {
            AgentWorkbenchInspector(
                model: model,
                session: session,
                tab: $inspectorTab,
                sideChatPrefill: $sideChatPrefill,
                sideChatQuote: $sideChatQuote,
                executionTarget: executionTarget,
                onClose: { sidePaneOpen = false }
            )
            .presentationDetents([.large])
            .presentationDragIndicator(.visible)
        }
        #endif
    }

    #if os(iOS)
    /// Kept out of `body` so the type checker sees one small builder: web order and icons, team popover on iPad.
    @ToolbarContentBuilder
    private func sessionToolbar(_ session: CliSession, teamRuns: [CliTeamRunView], sideCount: Int, launch: CliLaunch?,
                                regular: Bool, pagedExecution: Bool) -> some ToolbarContent {
        if pagedExecution {
            ToolbarItem(placement: .topBarLeading) {
                Button { executionTarget = nil } label: {
                    Label("返回对话", systemImage: "chevron.left")
                }
                .chatPress(.icon)
                .accessibilityLabel("返回对话")
            }
        } else if !regular {
            let attach = CliSessions.canAttach(session)
            let terminalVisible = attach && terminalMounted && sidePaneOpen && sidePaneMode == .terminal
            ToolbarItem(placement: .principal) {
                if terminalVisible {
                    VStack(spacing: 2) {
                        Text("远程终端").font(Theme.font(15, weight: .semibold))
                        Text(model.displayTitle(for: session)).font(Theme.font(11.5))
                            .foregroundStyle(Theme.muted).lineLimit(1)
                    }.frame(maxWidth: 192)
                } else {
                    compactPadTitle(session)
                }
            }
            ToolbarItemGroup(placement: .topBarTrailing) {
                if attach || canMaterializeTerminal(session) {
                    Button {
                        if terminalVisible { sidePaneOpen = false }
                        else { openTerminalOrMaterialize(session, attach: attach) }
                    } label: {
                        if terminalVisible {
                            Text("回到对话").font(Theme.font(14, weight: .medium)).foregroundStyle(Theme.ink)
                        } else {
                            Image(systemName: "terminal").font(.system(size: 16, weight: .medium))
                                .foregroundStyle(Theme.ink)
                        }
                    }
                    .chatPress(.icon)
                    .accessibilityLabel(terminalVisible ? "返回对话" : "打开远程终端")
                }
                if !terminalVisible {
                    Button { phoneActionsOpen = true } label: {
                        Image(systemName: "ellipsis").foregroundStyle(Theme.ink)
                    }
                    .chatPress(.icon).accessibilityLabel("会话操作")
                }
            }
        } else {
            ToolbarItem(placement: .principal) {
                AgentNavigationTitle(title: model.displayTitle(for: session), status: Self.headerStatus(session, launch: launch))
            }
            ToolbarItemGroup(placement: .topBarTrailing) {
                let activeRun = teamRuns.first(where: { $0.status.isLive })
                let visibleWorkers = activeRun?.visibleWorkers ?? []
                let hasVisibleHistory = teamRuns.contains { $0.id != activeRun?.id && !$0.visibleWorkers.isEmpty }
                // Web order and icons: 协作 · 侧聊 · Git 工作区. The workspace button is always present and
                // stays rightmost, so buttons that load later grow the group leftwards instead of pushing it around.
                // The remote terminal lives in the workspace panel, as on Web.
                if activeRun != nil || hasVisibleHistory {
                    Button {
                        sessionInfoOpen = false
                        teamPanelOpen.toggle()
                    } label: {
                        HStack(spacing: 4) {
                            LucideIcon(glyph: .network, size: 17)
                            if !visibleWorkers.isEmpty {
                                Text("\(visibleWorkers.count)").font(.caption.weight(.semibold)).monospacedDigit()
                            }
                        }
                        .foregroundStyle(activeRun != nil || teamPanelOpen ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                    }
                    .accessibilityLabel(activeRun != nil && !visibleWorkers.isEmpty ? "协作 \(visibleWorkers.count)" : "协作")
                    // iPad: Web's floating team card under the button
                    .popover(isPresented: Binding(get: { regular && teamPanelOpen }, set: { teamPanelOpen = $0 }), arrowEdge: .top) {
                        teamPanel(teamRuns)
                            .frame(width: 404, height: 480)
                    }
                }
                if sideCount > 0 && regular {
                    Button { openInspector(.sideChats) } label: {
                        HStack(spacing: 4) {
                            Image(systemName: "bubble.left")
                            Text("\(sideCount)").font(.caption.weight(.semibold)).monospacedDigit()
                        }
                        .foregroundStyle(Theme.nexAgentInk)
                    }
                    .accessibilityLabel("侧边会话 \(sideCount)")
                }
                Button {
                    teamPanelOpen = false
                    sessionInfoOpen.toggle()
                } label: {
                    Image(systemName: "list.bullet")
                        .foregroundStyle(sessionInfoOpen ? Theme.nexAgentAccent : Theme.nexAgentInk)
                }
                .accessibilityLabel("Git 工作区")
            }
        }
    }
    #endif

    @ViewBuilder private func sessionPanels(_ session: CliSession, teamRuns: [CliTeamRunView], attach: Bool, bottomSafeInset: CGFloat = 0) -> some View {
        if sessionInfoOpen {
            floatingWorkspaceLayer(compact: !usesSidePane, bottomSafeInset: bottomSafeInset) {
                AgentSessionInfoCard(
                    model: model,
                    session: session,
                    canOpenTerminal: attach || canMaterializeTerminal(session),
                    onOpenTerminal: {
                        sessionInfoOpen = false
                        openTerminalOrMaterialize(session, attach: attach)
                    },
                    onAfterOpenFile: { sessionInfoOpen = false }
                )
                .id(session.key)
            }
        }
        #if os(iOS)
        if !usesSidePane && teamPanelOpen {
            floatingWorkspaceLayer(compact: true, bottomSafeInset: bottomSafeInset) {
                teamPanel(teamRuns, embedded: true)
            }
        }
        #endif
    }

    /// Top-right floating workspace/team overlay matching Android & Web `.na-workspace-layer`.
    private func floatingWorkspaceLayer<Card: View>(compact: Bool, bottomSafeInset: CGFloat = 0, @ViewBuilder card: @escaping () -> Card) -> some View {
        let topInset: CGFloat = compact ? 8 : 12
        let trailingInset: CGFloat = compact ? 9 : 14
        let bottomInset = max(topInset, bottomSafeInset)
        return GeometryReader { geo in
            let cardWidth = min(354, max(220, geo.size.width - trailingInset * 2))
            let maxCardHeight = max(200, geo.size.height - topInset - bottomInset)
            ZStack(alignment: .topTrailing) {
                Color.black.opacity(0.001)
                    .contentShape(Rectangle())
                    .onTapGesture {
                        sessionInfoOpen = false
                        teamPanelOpen = false
                    }
                    .accessibilityHidden(true)

                card()
                    .frame(width: cardWidth)
                    // Decorate the measured card, not the available height below it.
                    .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                    .shadow(color: Color.black.opacity(0.10), radius: 18, y: 8)
                    .shadow(color: Color.black.opacity(0.05), radius: 3, y: 1)
                    .frame(maxHeight: maxCardHeight, alignment: .top)
                    .padding(.top, topInset)
                    .padding(.trailing, trailingInset)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topTrailing)
        }
        .background {
            Button("") {
                sessionInfoOpen = false
                teamPanelOpen = false
            }
            .keyboardShortcut(.escape, modifiers: [])
            .opacity(0)
            .frame(width: 0, height: 0)
            .allowsHitTesting(false)
            .accessibilityHidden(true)
        }
        .transition(.opacity.combined(with: .offset(y: -5)))
    }

    #if os(iOS)
    /// Bottom-right floating context window card rendered inside `conversationColumn`'s outer `ZStack`
    /// (matching `floatingWorkspaceLayer` and Web/Android), so it stays above the transcript `UIScrollView`,
    /// never overflows outside `composerCard`'s bounds, and scrolls cleanly when the keyboard is up.
    private func floatingContextLayer(session: CliSession, telemetry: AgentComposerTelemetrySnapshot?) -> some View {
        let horizontalInset: CGFloat = AgentSessionLayout.isPhone ? 9 : 16
        let topInset: CGFloat = 10
        let fallbackBottomInset: CGFloat = AgentSessionLayout.isPhone ? 120 : 108
        let supportsCompact = model.supportsCompact(session)
        let compactDisabled = sending || model.hasCompact(session.key)
        let savedModel = AgentDrafts.savedModel(for: session.key, launchedFrom: model.launchedFrom[session.key]) ?? ""
        let rawModel = savedModel.isEmpty ? (session.model ?? "") : savedModel
        let modelName: String? = rawModel.isEmpty ? nil : rawModel
        return GeometryReader { geo in
            let _ = contextComposerTopY
            let measuredTopY = contextAnchorCache.composerTopY
            let rawBottom: CGFloat = (measuredTopY > 0 && measuredTopY < geo.size.height)
                ? (geo.size.height - measuredTopY + 8)
                : fallbackBottomInset
            let bottomInset = min(max(rawBottom, 12), max(12, geo.size.height - topInset - 150))
            let cardWidth = min(ContextUsageSummary.panelWidth, max(0, geo.size.width - horizontalInset * 2))
            let maxCardHeight = max(140, geo.size.height - bottomInset - topInset)
            ZStack(alignment: .bottomTrailing) {
                Color.black.opacity(0.001)
                    .contentShape(Rectangle())
                    .onTapGesture {
                        withAnimation(.easeOut(duration: 0.16)) { contextPanelOpen = false }
                    }
                    .accessibilityHidden(true)

                AgentTelemetryPopover(
                    usage: session.context,
                    modelName: modelName,
                    telemetry: telemetry,
                    selectedAccountID: $contextAccountID,
                    refreshQuotas: { await refreshQuotas(force: true) },
                    contextTitle: supportsCompact && session.engine == .claude ? "压缩窗口" : "上下文窗口",
                    onCompact: supportsCompact ? {
                        contextPanelOpen = false
                        contextCompactRequestNonce &+= 1
                    } : nil,
                    compactDisabled: compactDisabled,
                    onClose: {
                        withAnimation(.easeOut(duration: 0.16)) { contextPanelOpen = false }
                    }
                )
                .frame(width: cardWidth)
                // Decorate the measured card, not the available space above it.
                .clipShape(RoundedRectangle(cornerRadius: 16, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 16, style: .continuous)
                        .strokeBorder(Theme.nexAgentBorderStrong)
                        .allowsHitTesting(false)
                )
                .shadow(color: .black.opacity(0.16), radius: 18, y: 8)
                .frame(maxHeight: maxCardHeight, alignment: .bottom)
                .padding(.bottom, bottomInset)
                .padding(.trailing, horizontalInset)
                .padding(.top, topInset)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottomTrailing)
        }
        .background {
            Button("") {
                withAnimation(.easeOut(duration: 0.16)) { contextPanelOpen = false }
            }
            .keyboardShortcut(.escape, modifiers: [])
            .opacity(0)
            .frame(width: 0, height: 0)
            .allowsHitTesting(false)
            .accessibilityHidden(true)
        }
        .transition(.opacity.combined(with: .scale(scale: 0.97, anchor: .bottomTrailing)))
    }

    private func teamPanel(_ teamRuns: [CliTeamRunView], embedded: Bool = false) -> some View {
        let liveRuns = model.liveTeamRuns(forLead: key)
        return AgentTeamPanel(
            runs: liveRuns.isEmpty ? teamRuns : liveRuns,
            selectedKey: key,
            onOpenSession: { next in teamPanelOpen = false; onKeyChange(next) },
            onPause: { try await model.pauseTeam($0) },
            onResume: { try await model.resumeTeam($0) },
            onCancel: { try await model.cancelTeam($0) },
            onStopWorker: { try await model.stopTeamWorker(runId: $0, workerName: $1) },
            onRetryWorker: { try await model.retryTeamWorker(runId: $0, workerName: $1) },
            permissionDetail: { model.permissionDetail($0, $1) },
            onAnswer: { try await model.answerTeamPermission(key: $0, id: $1, decision: $2) },
            deviceName: { model.device($0)?.name },
            embedded: embedded
        )
    }

    /// iPhone: execution details as their own page and the terminal full screen, both kept over the mounted chat.
    private func phoneLayout<Conversation: View>(_ conversation: Conversation, session: CliSession, attach: Bool,
                                                 teamRuns: [CliTeamRunView]) -> some View {
        let terminalVisible = attach && terminalMounted && sidePaneOpen && sidePaneMode == .terminal
        let terminalInteractive = terminalVisible && !(AgentSessionLayout.isPhone && (sessionInfoOpen || teamPanelOpen))
        return ZStack {
            conversation
                // Keep the chat, its scroll position, and its single live subscription mounted
                // behind the dedicated phone page. Returning does not reopen the session.
                .opacity(executionTarget == nil ? 1 : 0)
                .accessibilityHidden(executionTarget != nil || terminalVisible)
                .allowsHitTesting(executionTarget == nil && !terminalVisible)
                .disabled(executionTarget != nil || terminalVisible)

            if let executionTarget {
                AgentExecutionDetails(model: model, session: session, target: executionTarget)
                    .id(executionTarget)
                    .agentFileLinks(model: model, key: key)
            }

            // Switch the surface, never the PTY. A hidden terminal receives no input.
            if attach && terminalMounted {
                AgentTerminalPane(model: model, key: key, isVisible: terminalInteractive, onClose: { sidePaneOpen = false })
                    .background(Theme.nexAgentCanvas)
                    .opacity(terminalVisible ? 1 : 0)
                    .allowsHitTesting(terminalInteractive)
                    .accessibilityHidden(!terminalInteractive)
                    .overlay {
                        if AgentSessionLayout.isPhone && terminalVisible {
                            sessionPanels(session, teamRuns: teamRuns, attach: attach)
                        }
                    }
                    .agentFileLinks(model: model, key: key)
            }
        }
    }
    #endif

    /// Web's widths: the workspace about 312, the terminal about half, a file half up to 720. Under 900pt the
    /// panel slides over the chat like Web's 721–1150px drawer.
    private func sidePaneWidth(_ total: CGFloat, wide: Bool) -> CGFloat {
        let inspector: CGFloat = executionTarget == nil ? 312 : min(510, max(398, total * 0.38))
        switch sidePaneMode {
        case .terminal: return wide ? min(max(420, total * 0.48), 680) : min(total - 40, 560)
        case .pastedText: return wide ? min(max(340, total * 0.36), 520) : min(total - 40, 360)
        case .file: return wide ? min(max(420, total * 0.5), 720) : min(total - 40, 680)
        case .inspector: return wide ? inspector : min(total - 40, inspector)
        }
    }

    /// The chat with Web's right-hand panel (macOS, iPad). Files named anywhere in it open in the panel.
    private func sidePaneLayout<Conversation: View>(_ conversation: Conversation, session: CliSession, attach: Bool, visible: Bool) -> some View {
        GeometryReader { geo in
            let wide = geo.size.width >= 900
            let paneWidth = sidePaneWidth(geo.size.width, wide: wide)
            let showWidePane = wide && visible
            let showOverlay = !wide && visible
            ZStack(alignment: .trailing) {
                HStack(spacing: 0) {
                    conversation
                        .frame(maxWidth: .infinity, maxHeight: .infinity)

                    if showWidePane {
                        Rectangle().fill(Theme.nexAgentBorder).frame(width: 1)
                        Color.clear.frame(width: paneWidth)
                    }
                }

                if showOverlay {
                    Color.black.opacity(0.22)
                        .ignoresSafeArea()
                        .onTapGesture { sidePaneOpen = false }
                }

                // Single structural slot keeps AgentTerminalPane mounted across wide/narrow resizes and open/close toggles so PTY never drops.
                sidePaneContent(session, attach: attach, overlay: !wide)
                    .frame(width: paneWidth, height: geo.size.height)
                    .shadow(color: showOverlay ? .black.opacity(0.18) : .clear, radius: showOverlay ? 16 : 0, x: showOverlay ? -4 : 0)
                    .opacity(visible ? 1 : 0)
                    .allowsHitTesting(visible)
                    .accessibilityHidden(!visible)
            }
            .onChange(of: showOverlay, initial: true) { _, next in
                if sidePaneOverlayVisible != next { sidePaneOverlayVisible = next }
            }
            .onDisappear { sidePaneOverlayVisible = false }
        }
        .environment(\.agentFilePresenter, AgentFilePresenter { openFilePane($0) })
    }

    private func sidePaneContent(_ session: CliSession, attach: Bool, overlay: Bool) -> some View {
        ZStack {
            if attach && terminalMounted {
                VStack(spacing: 0) {
                    HStack(spacing: 6) {
                        Label("远程终端", systemImage: "terminal")
                            .font(Theme.font(13, weight: .semibold))
                            .foregroundStyle(Theme.nexAgentInk)
                        Spacer()
                        Button { sidePaneOpen = false } label: {
                            Image(systemName: "xmark").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted)
                                .frame(width: 24, height: 24).contentShape(Rectangle()).hitSlop()
                        }
                        .buttonStyle(.plain)
                        .help("收起右侧面板")
                    }
                    .padding(.horizontal, 12).padding(.vertical, 8)
                    .background(Theme.nexAgentSurface)
                    Divider().overlay(Theme.nexAgentBorder)
                    #if os(iOS)
                    AgentTerminalPane(model: model, key: key, isVisible: sidePaneOpen && sidePaneMode == .terminal,
                                      onClose: { sidePaneOpen = false })
                    #else
                    AgentTerminalPane(model: model, key: key, onClose: { sidePaneOpen = false })
                    #endif
                }
                .background(Theme.nexAgentCanvas)
                .opacity(sidePaneMode == .terminal ? 1 : 0)
                .allowsHitTesting(sidePaneMode == .terminal)
                .accessibilityHidden(sidePaneMode != .terminal)
            }

            if sidePaneOpen && sidePaneMode == .inspector {
                AgentWorkbenchInspector(
                    model: model,
                    session: session,
                    tab: $inspectorTab,
                    sideChatPrefill: $sideChatPrefill,
                    sideChatQuote: $sideChatQuote,
                    executionTarget: executionTarget,
                    onClose: { sidePaneOpen = false }
                )
            }

            if sidePaneOpen && sidePaneMode == .file, let paneFile {
                AgentFileViewer(model: model, target: paneFile, onClose: { closeFilePane() })
                    .id(paneFile.id)
                    .background(Theme.nexAgentCanvas)
            }

            if sidePaneOpen && sidePaneMode == .pastedText, let card = previewingPastedCard {
                PastedTextPreviewPane(
                    card: card,
                    surface: .nexAgent,
                    actionsDisabled: sending,
                    onShowInInput: {
                        guard !sending else { return }
                        pastedCardAction = .expand(card.id)
                        previewingPastedCard = nil
                        sidePaneOpen = false
                    },
                    onRemove: {
                        guard !sending else { return }
                        pastedCardAction = .remove(card.id)
                    },
                    onClose: {
                        previewingPastedCard = nil
                        sidePaneOpen = false
                    }
                )
            }
        }
    }

    #if os(macOS)
    /// `status` replaces the session's own state while it is being started.
    private func macHeader(_ session: CliSession, attach: Bool, teamRuns: [CliTeamRunView], sideCount: Int, status: String? = nil) -> some View {
        let tone = CliSessions.tone(session)
        let metaText = [agentName(session.engine), CliSessions.projectLabel(session), session.gitBranch ?? ""].filter { !$0.isEmpty }.joined(separator: " · ")
        let activeTeamRun = teamRuns.first { $0.status.isLive }
        let visibleActiveWorkers = activeTeamRun?.visibleWorkers ?? []
        let hasVisibleHistoryRuns = teamRuns.contains { $0.id != activeTeamRun?.id && !$0.visibleWorkers.isEmpty }
        let showTeamControl = activeTeamRun != nil || hasVisibleHistoryRuns
        let workerCount = visibleActiveWorkers.count
        let teamDotColor: Color? = activeTeamRun.flatMap { run in
            if run.limitHit != nil || (run.heldCount ?? 0) > 0 || visibleActiveWorkers.contains(where: { $0.status == .waiting }) { return Theme.approval }
            if run.status == .paused { return Theme.approval }
            if visibleActiveWorkers.contains(where: { $0.status.isWorking }) { return Theme.nexAgentAccent }
            return nil
        }

        return VStack(spacing: 0) {
            HStack(spacing: 10) {
                HStack(spacing: 8) {
                    AgentEngineIcon(engine: session.engine, tone: tone, size: 20)
                    Text(model.displayTitle(for: session))
                        .font(Theme.font(15, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentInk)
                        .lineLimit(1)
                }
                .help(metaText)
                if let branch = session.gitBranch, !branch.isEmpty {
                    Text(branch)
                        .font(Theme.font(11, weight: .medium))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .lineLimit(1)
                        .padding(.horizontal, 7).padding(.vertical, 2)
                        .background(Theme.nexAgentInset, in: Capsule())
                }
                Spacer(minLength: 8)
                if tone == .running || tone == .offline || tone == .stopped {
                    CliChip(text: status ?? CliSessions.statusLabel(session), tone: tone)
                }

                if showTeamControl {
                    Button {
                        sessionInfoOpen = false
                        teamPanelOpen.toggle()
                    } label: {
                        HStack(spacing: 5) {
                            LucideIcon(glyph: .network, size: 13)
                            Text(activeTeamRun != nil && workerCount > 0 ? "协作 \(workerCount)" : "协作")
                                .font(Theme.font(12, weight: .medium))
                            if let dot = teamDotColor {
                                Circle().fill(dot).frame(width: 6, height: 6)
                            }
                        }
                        .foregroundStyle(activeTeamRun != nil ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                        .padding(.horizontal, 9).padding(.vertical, 4)
                        .background(teamPanelOpen ? Theme.nexAgentSoft : Theme.nexAgentInset, in: Capsule())
                        .overlay(Capsule().strokeBorder(activeTeamRun != nil ? Theme.nexAgentAccent.opacity(0.3) : Theme.nexAgentBorder))
                    }
                    .buttonStyle(.plain)
                    .popover(isPresented: $teamPanelOpen, arrowEdge: .bottom) {
                        let liveRuns = model.liveTeamRuns(forLead: key)
                        AgentTeamPanel(
                            runs: liveRuns.isEmpty ? teamRuns : liveRuns,
                            selectedKey: key,
                            onOpenSession: { next in teamPanelOpen = false; onKeyChange(next) },
                            onPause: { try await model.pauseTeam($0) },
                            onResume: { try await model.resumeTeam($0) },
                            onCancel: { try await model.cancelTeam($0) },
                            onStopWorker: { try await model.stopTeamWorker(runId: $0, workerName: $1) },
                            onRetryWorker: { try await model.retryTeamWorker(runId: $0, workerName: $1) },
                            permissionDetail: { model.permissionDetail($0, $1) },
                            onAnswer: { try await model.answerTeamPermission(key: $0, id: $1, decision: $2) },
                            deviceName: { model.device($0)?.name }
                        )
                        .frame(width: 360, height: 420)
                    }
                }

                if sideCount > 0 {
                    Button { openInspector(.sideChats) } label: {
                        HStack(spacing: 4) {
                            Image(systemName: "bubble.left").font(.system(size: 11.5))
                            Text("\(sideCount)").font(Theme.font(11.5, weight: .medium))
                        }
                        .foregroundStyle(Theme.nexAgentMuted)
                        .padding(.horizontal, 8).padding(.vertical, 4)
                        .background(Theme.nexAgentInset, in: Capsule())
                    }
                    .buttonStyle(.plain)
                    .help("侧边会话 \(sideCount)")
                }

                if attach {
                    Button {
                        if sidePaneOpen && sidePaneMode == .terminal { sidePaneOpen = false }
                        else { openTerminalPane() }
                    } label: {
                        Image(systemName: "terminal")
                            .font(.system(size: 13))
                            .foregroundStyle(sidePaneOpen && sidePaneMode == .terminal ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                            .frame(width: 28, height: 28)
                            .background(sidePaneOpen && sidePaneMode == .terminal ? Theme.nexAgentSoft : .clear, in: RoundedRectangle(cornerRadius: 7))
                            .contentShape(Rectangle()).hitSlop()
                    }
                    .buttonStyle(.plain)
                    .help(sidePaneOpen && sidePaneMode == .terminal ? "收起远程终端" : "打开远程终端")
                    .accessibilityLabel("远程终端")
                }

                if let onOpenFloat = agentOpenFloat, !CliLaunches.isLaunchKey(key), !session.hidden, !model.isArchived(session) {
                    Button { onOpenFloat(key) } label: {
                        Image(systemName: "pip.enter")
                            .font(.system(size: 13.5))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .frame(width: 28, height: 28)
                            .contentShape(Rectangle()).hitSlop()
                    }
                    .buttonStyle(.plain)
                    .help("在悬浮窗中打开")
                    .accessibilityLabel("在悬浮窗中打开")
                }

                Button {
                    teamPanelOpen = false
                    sessionInfoOpen.toggle()
                } label: {
                    Image(systemName: "list.bullet")
                        .font(.system(size: 13.5))
                        .foregroundStyle(sessionInfoOpen ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                        .frame(width: 28, height: 28)
                        .background(sessionInfoOpen ? Theme.nexAgentSoft : .clear, in: RoundedRectangle(cornerRadius: 7))
                        .contentShape(Rectangle()).hitSlop()
                }
                .buttonStyle(.plain)
                .help(sessionInfoOpen ? "收起 Git 工作区" : "展开 Git 工作区")
                .accessibilityLabel("Git 工作区")
            }
            .workspaceHeaderRow()
            .background(Theme.nexAgentCanvas)
            Divider().overlay(Theme.nexAgentBorder)
        }
    }
    #endif

}

#if os(iOS)
/// The picker is created on demand. Project scans and sorting stay off the streaming render path.
private struct ProjectSessionPicker: View {
    let model: CliAgentsModel
    let current: CliSession
    let choose: (CliSessionKey) -> Void

    private var sessions: [CliSession] {
        let root = CliSessions.projectRoot(current)
        guard root != nil || !current.cwd.isEmpty else { return [current] }
        let removals = model.pendingRemovalKeys
        let peers = model.sessions.filter {
            $0.deviceId == current.deviceId && $0.key != current.key &&
            !model.isDeleted($0) && !model.isArchived($0) && !removals.contains($0.key) &&
            (root != nil ? CliSessions.projectRoot($0) == root : $0.cwd == current.cwd)
        }
        return [current] + peers.sorted {
            $0.lastActivityAt == $1.lastActivityAt ? $0.key < $1.key : $0.lastActivityAt > $1.lastActivityAt
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Image(systemName: "folder")
                Text(CliSessions.projectLabel(current)).lineLimit(1).truncationMode(.middle)
            }
            .font(Theme.font(18, weight: .semibold)).padding(.horizontal, 12).padding(.top, 24)
            PhoneSwitcherList(items: sessions, selected: current.id, prompt: "搜索会话、分支或引擎",
                              matches: { item, term in
                model.displayTitle(for: item).localizedStandardContains(term)
                    || item.gitBranch?.localizedStandardContains(term) == true
                    || item.engine.label.localizedStandardContains(term)
            }) { item in
                let active = item.key == current.key
                Button { choose(item.key) } label: {
                    HStack(spacing: 12) {
                        Circle().fill(item.online ? Theme.deviceOnline : Theme.offline)
                            .frame(width: 7, height: 7)
                        VStack(alignment: .leading, spacing: 4) {
                            Text(model.displayTitle(for: item)).font(Theme.font(15, weight: .medium)).lineLimit(1)
                            Text(item.engine.label + " · " + (item.online ? item.gitBranch ?? "在线" : "离线"))
                                .font(.caption).foregroundStyle(Theme.muted).lineLimit(1)
                        }
                        Spacer()
                        if active { Image(systemName: "checkmark").font(.subheadline.bold()) }
                    }
                    .padding(.horizontal, 14).frame(minHeight: 62)
                    .background(active ? Theme.secondary : Color.clear, in: RoundedRectangle(cornerRadius: 16))
                    .contentShape(Rectangle())
                }
                .chatPress(.row).accessibilityAddTraits(active ? .isSelected : [])
            }
        }
        .foregroundStyle(Theme.ink).padding(.horizontal, 14)
        .modifier(PhoneWorkspaceSheet())
    }
}
#endif

// MARK: Terminal (with FindBar, OSC 52, Mac shortcuts & Context Menu)

private struct AgentTerminalPane: View {
    let model: CliAgentsModel
    let key: CliSessionKey
    #if os(iOS)
    let isVisible: Bool
    #endif
    var onClose: (() -> Void)? = nil
    @Environment(\.colorScheme) private var colorScheme
    @AppStorage(CliTerminalPrefKeys.theme) private var themeRaw = CliTermThemeID.ink.rawValue
    @AppStorage(CliTerminalPrefKeys.fontSize) private var fontSize = CliTerminalPrefKeys.defaultFontSize
    @AppStorage(CliTerminalPrefKeys.cursorStyle) private var cursorStyleRaw = CliTermCursorStyle.block.rawValue
    @AppStorage(CliTerminalPrefKeys.cursorBlink) private var cursorBlink = true
    @AppStorage(CliTerminalPrefKeys.keyBar) private var showKeyBar = CliTerminalPrefKeys.defaultKeyBar
    @AppStorage(CliTerminalPrefKeys.optionAsMeta) private var optionAsMeta = true
    @AppStorage(CliTerminalPrefKeys.shortcuts) private var shortcutsJSON = ""

    @State private var controller: CliTerminalController?
    @State private var actions = CliTerminalActions()
    @State private var mods = CliTermModifiers()
    @State private var showSettings = false
    @State private var findOpen = false
    @State private var findQuery = ""
    @State private var findCaseSensitive = false
    @State private var findMatches: [CliTermSearchMatch] = []
    @State private var findIndex = 0
    @FocusState private var findFocused: Bool
    @State private var pickingFile = false
    @State private var uploadingText: String?
    @State private var dropping = false
    @State private var pendingPaste: String?
    @State private var toastText: String?
    @State private var toastError = false
    @State private var toastTask: Task<Void, Never>?

    private var inputEnabled: Bool {
        #if os(iOS)
        isVisible && controller?.key == key && controller?.status == .controlling
        #else
        controller?.status == .controlling
        #endif
    }

    private func canSend(to controller: CliTerminalController) -> Bool {
        #if os(iOS)
        guard self.controller === controller, actions.inputEnabled else { return false }
        #endif
        return controller.status == .controlling
    }

    private var style: CliTerminalStyle {
        #if os(iOS)
        let blink = cursorBlink && inputEnabled
        #else
        let blink = cursorBlink
        #endif
        return CliTerminalStyle(
            theme: CliTermThemeID.named(themeRaw),
            fontSize: CGFloat(fontSize),
            cursorStyle: CliTermCursorStyle.named(cursorStyleRaw),
            cursorBlink: blink,
            optionAsMeta: optionAsMeta,
            dark: colorScheme == .dark
        )
    }

    var body: some View {
        let palette = style.palette
        VStack(spacing: 0) {
            if let controller {
                toolbar(controller)
                if findOpen { findBar }
                GeometryReader { proxy in
                    #if os(macOS)
                    CliTerminalView(
                        controller: controller,
                        actions: actions,
                        width: proxy.size.width,
                        control: controller.wantsControl,
                        style: style,
                        transformInput: transformInput,
                        onClipboardCopy: { showToast("已通过终端复制到剪贴板") },
                        onOpenFind: { openFindBar() },
                        onPasteCommand: { pasteClipboard(controller) },
                        onCopyCommand: {
                            if actions.copySelection() { showToast("已复制到剪贴板") }
                        }
                    )
                    .id(ObjectIdentifier(controller))
                    .padding(6)
                    #else
                    CliTerminalView(
                        controller: controller,
                        actions: actions,
                        width: proxy.size.width,
                        control: controller.status == .controlling,
                        inputEnabled: inputEnabled,
                        style: style,
                        transformInput: transformInput,
                        onPinchFontSize: { next in fontSize = Double(next) },
                        onClipboardCopy: { showToast("已通过终端复制到剪贴板") }
                    )
                    .id(ObjectIdentifier(controller))
                    .padding(6)
                    #endif
                }
                .opacity(isStale(controller.status) ? 0.52 : 1)
                .saturation(isStale(controller.status) ? 0.45 : 1)
                .animation(.easeOut(duration: 0.2), value: controller.status)
                .overlay(alignment: .top) {
                    VStack(spacing: 6) {
                        banners(controller)
                    }
                    .padding(8)
                }
                .overlay(alignment: .bottom) {
                    if let toastText {
                        Text(toastText)
                            .font(.caption)
                            .foregroundStyle(toastError ? Theme.onDanger : .white)
                            .padding(.horizontal, 12).padding(.vertical, 6)
                            .background(toastError ? Theme.danger.opacity(0.95) : SwiftUI.Color.black.opacity(0.84), in: Capsule())
                            .padding(.bottom, 12)
                            .transition(.opacity)
                            .allowsHitTesting(false)
                    }
                }
                .background(SwiftUI.Color(hex: palette.background))
                .overlay {
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .strokeBorder(dropping ? Theme.nexAgentAccent : (palette.isDark ? SwiftUI.Color.white.opacity(0.08) : Theme.nexAgentBorder), lineWidth: dropping ? 2 : 1)
                }
                .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                .padding(.horizontal, 10)
                .padding(.bottom, showKeyBar ? 6 : 8)
                #if os(macOS)
                .onDrop(of: [.fileURL], isTargeted: $dropping) { providers in
                    handleFileDrop(providers, controller: controller)
                }
                #endif

                if showKeyBar {
                    CliTerminalKeyBar(
                        mods: $mods,
                        disabled: !inputEnabled,
                        isDark: palette.isDark,
                        shortcuts: CliTermShortcuts.decode(shortcutsJSON),
                        onSendKey: { sendKey($0, to: controller) },
                        onSendBare: { sendKey($0, to: controller) },
                        onTypeCommand: { text, run in
                            if canSend(to: controller) { controller.sendText(run ? text + "\r" : text) }
                        },
                        onCopy: {
                            if actions.copySelection() { showToast("已复制到剪贴板") }
                            else { showToast("请先选中终端文本", error: true) }
                        },
                        onPaste: { pasteClipboard(controller) },
                        onPickFile: { pickingFile = true },
                        onOpenSettings: { showSettings = true },
                        onToggleKeyboard: { actions.toggleKeyboard() }
                    )
                    #if os(iOS)
                    .disabled(!inputEnabled)
                    #endif
                    .padding(.horizontal, 10).padding(.bottom, 8)
                }
            } else {
                Text("正在连接").font(.footnote).foregroundStyle(Theme.nexAgentMuted).frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .onAppear { create() }
        .onChange(of: model.connected) { _, _ in create() }
        .onChange(of: model.streamRevision) { _, _ in create(replacing: true) }
        #if os(iOS)
        .onChange(of: inputEnabled) { _, enabled in
            if !enabled {
                findFocused = false
                mods = CliTermModifiers()
                pendingPaste = nil
            }
        }
        #endif
        .onChange(of: findQuery) { _, _ in recomputeFind(jumpToLast: true) }
        .onChange(of: findCaseSensitive) { _, _ in recomputeFind(jumpToLast: false) }
        .onDisappear {
            toastTask?.cancel()
            controller?.stop()
            model.attach(nil)
            controller = nil
        }
        .sheet(isPresented: $showSettings) {
            CliTerminalSettingsView()
        }
        .fileImporter(isPresented: $pickingFile, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
            guard let controller else { return }
            #if os(iOS)
            guard canSend(to: controller) else { return }
            #endif
            switch result {
            case .failure(let cause): showToast(cause.localizedDescription, error: true)
            case .success(let urls): Task { await uploadURLs(urls, controller: controller) }
            }
        }
        .alert("粘贴多行内容？", isPresented: Binding(get: { pendingPaste != nil }, set: { if !$0 { pendingPaste = nil } })) {
            Button("取消", role: .cancel) { pendingPaste = nil }
            Button("粘贴") {
                if let text = pendingPaste, let controller, canSend(to: controller) {
                    controller.sendInput(CliTermPaste.pasteData(text))
                }
                pendingPaste = nil
            }
        } message: {
            if let text = pendingPaste {
                Text("即将粘贴 \(CliTermPaste.lineCount(text)) 行内容到终端。")
            }
        }
    }

    private func openFindBar() {
        if let sel = actions.selectionText?.trimmingCharacters(in: .whitespacesAndNewlines),
           !sel.isEmpty, !sel.contains("\n"), !sel.contains("\r") {
            findQuery = String(sel.prefix(200))
        }
        findOpen = true
        recomputeFind(jumpToLast: true)
        findFocused = true
    }

    private func recomputeFind(jumpToLast: Bool) {
        findMatches = actions.findMatches(query: findQuery, caseSensitive: findCaseSensitive)
        if findMatches.isEmpty {
            findIndex = 0
        } else if jumpToLast {
            findIndex = findMatches.count - 1
        } else {
            findIndex = min(findIndex, findMatches.count - 1)
        }
    }

    private var findBar: some View {
        let label: String = findQuery.isEmpty ? "" : findMatches.isEmpty ? "无结果" : "\(findIndex + 1)/\(findMatches.count)"
        let currentLine = findMatches.indices.contains(findIndex) ? findMatches[findIndex].lineText : nil
        return VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 6) {
                Image(systemName: "magnifyingglass").font(.system(size: 11.5)).foregroundStyle(Theme.nexAgentMuted)
                TextField("在终端输出中查找…", text: $findQuery)
                    .textFieldStyle(.plain)
                    .font(Theme.font(12.5))
                    .focused($findFocused)
                    #if os(iOS)
                    .disabled(!inputEnabled)
                    #endif
                    .onSubmit {
                        if !findMatches.isEmpty { findIndex = (findIndex + 1) % findMatches.count }
                    }
                    #if os(macOS)
                    .onExitCommand { findOpen = false; actions.focus() }
                    #endif
                if !label.isEmpty {
                    Text(label).font(.system(size: 12, design: .monospaced)).foregroundStyle(findMatches.isEmpty ? Theme.danger : Theme.nexAgentMuted)
                }
                Button { findCaseSensitive.toggle() } label: {
                    Text("Aa").font(Theme.font(11, weight: .semibold))
                        .foregroundStyle(findCaseSensitive ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                        .padding(.horizontal, 5).padding(.vertical, 2)
                        .background(findCaseSensitive ? Theme.nexAgentSoft : .clear, in: RoundedRectangle(cornerRadius: 4))
                }
                .buttonStyle(.plain)
                .help("区分大小写")
                Button {
                    guard !findMatches.isEmpty else { return }
                    findIndex = (findIndex - 1 + findMatches.count) % findMatches.count
                } label: { Image(systemName: "chevron.up").font(.system(size: 11)) }
                .buttonStyle(.plain).foregroundStyle(Theme.nexAgentMuted).disabled(findMatches.isEmpty)
                Button {
                    guard !findMatches.isEmpty else { return }
                    findIndex = (findIndex + 1) % findMatches.count
                } label: { Image(systemName: "chevron.down").font(.system(size: 11)) }
                .buttonStyle(.plain).foregroundStyle(Theme.nexAgentMuted).disabled(findMatches.isEmpty)
                Button { findOpen = false; actions.focus() } label: {
                    Image(systemName: "xmark").font(.system(size: 11))
                }
                .buttonStyle(.plain).foregroundStyle(Theme.nexAgentMuted)
            }
            if let currentLine {
                HStack(spacing: 6) {
                    Text(currentLine).font(.system(size: 12, design: .monospaced)).foregroundStyle(Theme.nexAgentInk).lineLimit(1).truncationMode(.middle)
                    Spacer(minLength: 4)
                    Button("复制行") {
                        #if os(macOS)
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString(currentLine, forType: .string)
                        #else
                        UIPasteboard.general.string = currentLine
                        #endif
                        showToast("已复制匹配行")
                    }
                    .buttonStyle(.plain).font(Theme.font(10.5, weight: .medium)).foregroundStyle(Theme.nexAgentAccent)
                }
            }
        }
        .padding(.horizontal, 10).padding(.vertical, 6)
        .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(Theme.nexAgentBorder))
        .padding(.horizontal, 10).padding(.bottom, 6)
    }

    private func create(replacing: Bool = false) {
        guard replacing || controller == nil else { return }
        #if os(iOS)
        let mode = model.preferredTerminalMode(for: key)
        #else
        let mode: CliTermMode = controller?.wantsControl == false ? .observe : .control
        #endif
        if replacing {
            controller?.stop()
            model.attach(nil)
            controller = nil
        }
        guard let made = model.makeTerminal(key: key, mode: mode) else { return }
        controller = made
        model.attach(made)
    }

    private func isStale(_ status: CliTermStatus) -> Bool {
        status == .reconnecting || status == .closed
    }

    private func statusColor(_ status: CliTermStatus) -> SwiftUI.Color {
        switch status {
        case .controlling: Theme.success
        case .observing: Theme.brand
        case .connecting, .reconnecting: Theme.approval
        case .closed: Theme.danger
        }
    }

    private func toolbar(_ controller: CliTerminalController) -> some View {
        let mode = Binding<CliTermMode>(get: { controller.wantsControl ? .control : .observe }, set: { choice in
            #if os(iOS)
            model.setPreferredTerminalMode(choice, for: key)
            #endif
            controller.setMode(choice)
        })
        let status = controller.status
        let dims = controller.state.cols > 0 && controller.state.rows > 0 ? "\(controller.state.cols)×\(controller.state.rows)" : ""
        let tabs = PillTabs(items: [CliTermMode.control, .observe], title: { $0 == .control ? "控制" : "只看" }, selection: mode)
            .frame(maxWidth: 112)
        let info = HStack(spacing: 5) {
            Circle().fill(statusColor(status)).frame(width: 7, height: 7)
            Text(status.text).font(.caption).foregroundStyle(Theme.nexAgentMuted).lineLimit(1)
            if !dims.isEmpty {
                Text(dims).font(.system(size: 12, design: .monospaced)).foregroundStyle(Theme.nexAgentMuted.opacity(0.85))
                    .lineLimit(1)
            }
        }
        let tools = HStack(spacing: 3) {
            toolbarIcon("magnifyingglass", label: "查找 (⌘F)", active: findOpen) {
                if findOpen {
                    findOpen = false
                    actions.focus()
                } else {
                    openFindBar()
                }
            }
            #if os(iOS)
            .disabled(!inputEnabled && !findOpen)
            #endif
            toolbarIcon("keyboard", label: showKeyBar ? "隐藏快捷键栏" : "显示快捷键栏", active: showKeyBar) {
                showKeyBar.toggle()
            }
            #if os(iOS)
            .disabled(!inputEnabled)
            #endif
            toolbarIcon("slider.horizontal.3", label: "终端设置", active: showSettings) {
                showSettings = true
            }
            toolbarIcon("arrow.clockwise", label: "重新连接", active: false) {
                controller.reconnect()
            }
        }
        #if os(iOS)
        return ViewThatFits(in: .horizontal) {
            HStack(spacing: 4) {
                tabs
                info.fixedSize()
                Spacer(minLength: 0)
                tools
            }
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 2) {
                    tabs
                    Spacer(minLength: 0)
                    tools
                }
                info
            }
        }
        .padding(.horizontal, 8).padding(.vertical, 3)
        #else
        return HStack(spacing: 8) {
            tabs
            info
            Spacer(minLength: 4)
            tools
        }
        .padding(.horizontal, 10).padding(.vertical, 7)
        #endif
    }

    private func toolbarIcon(_ symbol: String, label: String, active: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(active ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                .frame(width: 28, height: 28)
                .background(active ? Theme.nexAgentSoft : SwiftUI.Color.clear, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                .contentShape(Rectangle()).hitSlop()
        }
        .chatPress(.icon)
        .help(label)
        .accessibilityLabel(label)
    }

    @ViewBuilder
    private func banners(_ controller: CliTerminalController) -> some View {
        let status = controller.status
        if status == .reconnecting {
            bannerRow("正在重新连接…", tone: .warn, button: "立即重试") { controller.reconnect() }
        }
        if status == .closed {
            let reason = controller.state.errorCode.flatMap { CliErrorText.byCode[$0] } ?? CliTermState.closeReasonText(controller.state.reason)
            bannerRow(reason.isEmpty ? "终端已断开" : reason, tone: .danger, button: "重新连接") { controller.reconnect() }
        }
        if status == .observing && controller.controlDeclined {
            bannerRow("暂未取得终端控制权", tone: .warn, button: "重新接管") {
                #if os(iOS)
                model.setPreferredTerminalMode(.control, for: key)
                #endif
                controller.reconnect(mode: .control)
            }
        }
        if let uploadingText {
            bannerRow(uploadingText, tone: .info, button: nil, action: nil)
        }
    }

    private enum BannerTone { case info, warn, danger }

    private func bannerRow(_ text: String, tone: BannerTone, button: String?, action: (() -> Void)?) -> some View {
        HStack(spacing: 8) {
            Text(text)
                .font(.caption)
                .foregroundStyle(tone == .danger ? Theme.danger : Theme.nexAgentInk)
                .lineLimit(1)
            Spacer(minLength: 4)
            if let button, let action {
                Button(button, action: action)
                    .font(.caption.weight(.medium))
                    .foregroundStyle(Theme.primaryForeground)
                    .padding(.horizontal, 9).padding(.vertical, 4)
                    .background(Theme.nexAgentSolid, in: RoundedRectangle(cornerRadius: ToneRadius.sm, style: .continuous))
                    .buttonStyle(.plain)
            }
        }
        .padding(.horizontal, 10).padding(.vertical, 6)
        .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 9, style: .continuous)
                .strokeBorder(tone == .danger ? Theme.danger.opacity(0.45) : tone == .warn ? Theme.approval.opacity(0.45) : Theme.nexAgentBorder)
        )
        .shadow(color: .black.opacity(0.18), radius: 8, y: 3)
    }

    private func sendKey(_ keyName: String, to controller: CliTerminalController) {
        guard canSend(to: controller) else { return }
        controller.sendKey(keyName, appCursor: actions.isAppCursor)
    }

    private func transformInput(_ raw: Data, _ appCursor: Bool) -> Data {
        guard mods.active else { return raw }
        if let keyName = CliTermKeyEncoder.keyName(for: raw),
           let encoded = CliTermKeyEncoder.encode(mods.apply(keyName), appCursor: appCursor) {
            mods.pressed()
            return encoded
        }
        if let str = String(data: raw, encoding: .utf8), str.count == 1, let ch = str.first {
            let mapped = mods.typed(ch)
            mods.pressed()
            if let key = mapped.key, let encoded = CliTermKeyEncoder.encode(key, appCursor: appCursor) { return encoded }
            if let text = mapped.text { return Data(text.utf8) }
        }
        return raw
    }

    private func pasteClipboard(_ controller: CliTerminalController) {
        guard canSend(to: controller) else {
            showToast("请先切换到控制模式", error: true)
            return
        }
        #if os(macOS)
        let pb = NSPasteboard.general
        if let urls = pb.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL], !urls.isEmpty {
            Task { await uploadURLs(urls, controller: controller) }
            return
        }
        if let text = pb.string(forType: .string), !text.isEmpty {
            submitPaste(text, controller: controller)
            return
        }
        if let png = pb.data(forType: .png) {
            Task { await uploadData([(name: "image.png", data: png)], controller: controller) }
            return
        }
        if let tiff = pb.data(forType: .tiff),
           let png = NSBitmapImageRep(data: tiff)?.representation(using: .png, properties: [:]) {
            Task { await uploadData([(name: "image.png", data: png)], controller: controller) }
            return
        }
        #else
        if let text = UIPasteboard.general.string, !text.isEmpty {
            submitPaste(text, controller: controller)
            return
        }
        if let img = UIPasteboard.general.image?.pngData() {
            Task { await uploadData([(name: "image.png", data: img)], controller: controller) }
            return
        }
        #endif
        showToast("剪贴板为空", error: true)
    }

    private func submitPaste(_ text: String, controller: CliTerminalController) {
        if CliTermPaste.lineCount(text) > 1 {
            pendingPaste = text
        } else {
            controller.sendInput(CliTermPaste.pasteData(text))
        }
    }

    #if os(macOS)
    private func handleFileDrop(_ providers: [NSItemProvider], controller: CliTerminalController) -> Bool {
        let matching = providers.filter { $0.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier) }
        guard !matching.isEmpty else { return false }
        let expected = matching.count
        let (stream, continuation) = AsyncStream<URL?>.makeStream()
        for provider in matching {
            provider.loadItem(forTypeIdentifier: UTType.fileURL.identifier, options: nil) { item, _ in
                if let data = item as? Data, let url = URL(dataRepresentation: data, relativeTo: nil) {
                    continuation.yield(url)
                } else if let url = item as? URL {
                    continuation.yield(url)
                } else {
                    continuation.yield(nil)
                }
            }
        }
        Task { @MainActor in
            var urls: [URL] = []
            var seen = 0
            for await url in stream {
                if let url { urls.append(url) }
                seen += 1
                if seen >= expected { break }
            }
            continuation.finish()
            if !urls.isEmpty { await uploadURLs(urls, controller: controller) }
        }
        return true
    }
    #endif

    private func uploadURLs(_ urls: [URL], controller: CliTerminalController) async {
        var files: [(name: String, data: Data)] = []
        for url in urls {
            let scoped = url.startAccessingSecurityScopedResource()
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            if let values = try? url.resourceValues(forKeys: [.isDirectoryKey, .fileSizeKey]) {
                if values.isDirectory == true { showToast("不支持直接上传文件夹", error: true); continue }
                if let size = values.fileSize, size > CoreClient.cliMaxAttachBytes { showToast("附件不能超过 8 MB", error: true); continue }
            }
            guard let data = try? Data(contentsOf: url, options: .mappedIfSafe), !data.isEmpty else {
                showToast("无法读取文件 \(url.lastPathComponent)", error: true)
                continue
            }
            files.append((name: url.lastPathComponent, data: data))
        }
        if !files.isEmpty { await uploadData(files, controller: controller) }
    }

    private func uploadData(_ files: [(name: String, data: Data)], controller: CliTerminalController) async {
        guard canSend(to: controller) else { showToast("请先切换到控制模式再上传文件", error: true); return }
        uploadingText = files.count == 1 ? "正在上传 \(files[0].name)…" : "正在上传 \(files[0].name) 等 \(files.count) 个文件…"
        defer { uploadingText = nil }
        var paths: [String] = []
        for file in files {
            do {
                let remotePath = try await model.attachTerminalFile(key, name: file.name, data: file.data)
                paths.append(remotePath)
            } catch {
                showToast("\(file.name) 上传失败：\(CliErrorText.text(for: error))", error: true)
            }
        }
        guard !paths.isEmpty else { return }
        guard canSend(to: controller) else { showToast("终端控制已结束，文件未填入", error: true); return }
        controller.sendInput(CliTermPaste.pasteData(CliTermPaste.pastedPaths(paths)))
    }

    private func showToast(_ text: String, error: Bool = false) {
        toastTask?.cancel()
        toastText = text
        toastError = error
        toastTask = Task {
            try? await Task.sleep(for: .seconds(2.4))
            guard !Task.isCancelled else { return }
            toastText = nil
        }
    }
}

// MARK: Transcript

struct AgentGuide: Equatable {
    let key: CliSessionKey
    let entry: CliQueuedEntry
    var id: String { entry.id }
    var text: String { entry.text }
    let at: Int
    let known: Set<String>
    let tail: CliItem?
    var continued: CliItem?
    var deliveryStatus = "claimed"

    static func preview(_ turn: CliConversationTurn?, _ guides: [Self]) -> String? {
        guard let turn, let text = turn.preview else { return nil }
        for guide in guides {
            if let tail = guide.continued ?? guide.tail, tail.turnId == turn.id,
               tail.text.trimmingCharacters(in: .whitespacesAndNewlines).hasPrefix(text) { return nil }
        }
        return text
    }

    static func capture(_ turn: CliConversationTurn?, id: String, at: Int, guides: [Self]) -> CliItem? {
        guard let turn, turn.showsProgress else { return nil }
        let segment = turn.items.suffix(from: (turn.items.lastIndex { $0.kind == .user } ?? -1) + 1)
        if let reply = segment.last(where: { $0.kind == .assistant && $0.replyPhase != "artifact" }) {
            return reply.replyPhase == nil ? reply : nil
        }
        guard turn.localDetails == nil, let text = preview(turn, guides) else { return nil }
        return CliItem(id: "guide-preview:" + id, ts: at, kind: .assistant, text: text, turnId: turn.id)
    }

    static func timeline(_ items: [CliItem], _ guides: [Self], turns: [CliConversationTurn]) -> [CliItem] {
        guard let first = guides.first else { return items }
        // A later operation can move the provisional reply into execution details.
        // Restore the longest captured prefix once, then split it at each guide below.
        let firstUser = items.firstIndex { $0.kind == .user && first.known.contains($0.id) } ?? 0
        let history = Set(items.prefix(firstUser).map(\.id))
        var sources = items
        for guide in guides.reversed() {
            guard var tail = guide.continued ?? guide.tail, !sources.contains(where: { $0.id == tail.id }),
                  let turn = turns.first(where: { $0.id == tail.turnId }) else { continue }
            if let recorded = sources.firstIndex(where: {
                $0.turnId == turn.id && $0.kind == .assistant && $0.replyPhase != "artifact"
                    && $0.text == tail.text && !guide.known.contains($0.id)
            }) {
                if sources[recorded].replyPhase == nil { sources[recorded].id = tail.id }
                continue
            }
            let index = sources.lastIndex { guide.known.contains($0.id) } ?? -1
            tail.turnInfo = nil
            sources.insert(tail, at: index + 1)
        }
        var echoes = Set<String>()
        var rows: [(item: CliItem, rank: Int)] = []
        for (index, guide) in guides.enumerated() {
            let text = CliQueuedEntry.echoText(guide.text)
            let echo = items.first { $0.kind == .user && !history.contains($0.id) && !guide.known.contains($0.id) && !echoes.contains($0.id)
                && !$0.id.hasPrefix("pending:") && CliQueuedEntry.echoText($0.text) == text }
            if let echo { echoes.insert(echo.id) }
            var row = echo ?? CliItem(id: "guide:" + guide.id, ts: guide.at, kind: .user, text: guide.text, pasteRanges: guide.entry.pasteRanges)
            row.id = "guide:" + guide.id
            row.ts = guide.at
            row.queued = false
            rows.append((row, 2 * index + 1))
        }
        for item in sources where !echoes.contains(item.id) {
            var rank = history.contains(item.id) ? 0 : 2 * (guides.firstIndex { $0.known.contains(item.id) || $0.tail?.id == item.id } ?? guides.count)
            guard item.kind == .assistant else { rows.append((item, rank)); continue }
            var prefix = ""
            var id = item.id
            var startAt = Int.min
            for (index, guide) in guides.enumerated() {
                guard let tail = guide.tail, tail.id == item.id else { continue }
                var part = tail
                if tail.text.hasPrefix(prefix) { part.text = String(tail.text.dropFirst(prefix.count)) }
                if !part.text.isEmpty {
                    part.id = id
                    part.ts = min(guide.at, max(startAt, tail.ts))
                    rows.append((part, rank))
                }
                prefix = tail.text
                id = "after-guide:" + guide.id
                startAt = guide.at
                rank = 2 * index + 2
            }
            if prefix.isEmpty { rows.append((item, rank)) }
            else if !prefix.hasPrefix(item.text) {
                var part = item
                part.id = id
                part.ts = max(item.ts, startAt)
                if item.text.hasPrefix(prefix) { part.text = String(item.text.dropFirst(prefix.count)) }
                rows.append((part, rank))
            }
        }
        // Keep native order between guide clicks, independently of the device clock.
        return rows.sorted { $0.rank < $1.rank }.map(\.item)
    }
}

/// One view-local snapshot. Rows contain only values, so a hit cannot capture a
/// stale execution callback, editor, translation verdict or selection binding.
@MainActor final class AgentPresentationCache {
    struct Footer: Equatable {
        let pages: [String]
        let duration: String?
        let target: CliAgentsModel.ExecutionTarget?
    }

    // Array copy-on-write during a tail replacement copies references, not every
    // historical CliBlock and queue payload. Published rows are immutable.
    final class DisplayRow: Identifiable, Equatable, Sendable {
        let id: String
        let byline: Bool
        let ts: Int?
        let block: CliBlock?
        let footer: Footer?
        let queuedEntry: CliQueuedEntry?
        let editingRevision: Bool
        let teamDispatch: CliTeamWorkerView?
        var queuedMessage: AgentQueuedMessage? { queuedEntry.map(AgentQueuedMessage.init) }

        init(id: String, byline: Bool, ts: Int?, block: CliBlock?, footer: Footer? = nil,
             queuedEntry: CliQueuedEntry? = nil, editingRevision: Bool = false,
             teamDispatch: CliTeamWorkerView? = nil) {
            self.id = id
            self.byline = byline
            self.ts = ts
            self.block = block
            self.footer = footer
            self.queuedEntry = queuedEntry
            self.editingRevision = editingRevision
            self.teamDispatch = teamDispatch
        }

        static func == (lhs: DisplayRow, rhs: DisplayRow) -> Bool {
            lhs === rhs || (lhs.id == rhs.id && lhs.byline == rhs.byline && lhs.ts == rhs.ts &&
                lhs.block == rhs.block && lhs.footer == rhs.footer && lhs.queuedEntry == rhs.queuedEntry &&
                lhs.editingRevision == rhs.editingRevision && lhs.teamDispatch == rhs.teamDispatch)
        }
    }

    struct Presentation {
        var rows: [DisplayRow]
        var queuedRows: [DisplayRow]?
        let turns: [AgentTimelineTurn]
        let turnIndices: [String: Int]
        let target: AgentRevisionTarget?
        let conclusions: Set<String>
        let translatable: Set<String>
        let seenAssistant: Bool
        var last: CliConversationTurn?
    }

    private struct Context: Equatable {
        let owner: ObjectIdentifier
        let key: CliSessionKey
        let epoch: Int
        let view: String?
        let loaded: Bool
        let state: CliSessionState
        let active: Bool
        let running: Bool
        let pendingCodexTurn: Bool
        let codex: Bool
        let direct: [AgentPendingSend]
        let guides: [AgentGuide]
        let entries: [CliQueuedEntry]
        let anchors: [String: CliAgentsModel.QueueAnchor]
        let more: Bool
        let runs: [CliTeamRunView]
    }

    private let timelineCache = AgentTimelineCache()
    private var context: Context?
    private var items: [CliItem] = []
    private var cached: Presentation?

    func presentation(_ t: CliAgentsModel.Transcript, owner: ObjectIdentifier, session: CliSession,
                      active: Bool, running: Bool, pendingCodexTurn: Bool, direct: [AgentPendingSend],
                      guides: [AgentGuide], entries: [CliQueuedEntry], anchors: [String: CliAgentsModel.QueueAnchor],
                      runs: [CliTeamRunView] = []) -> Presentation {
        let input = Context(owner: owner, key: session.key, epoch: t.epoch, view: t.view, loaded: t.loaded,
                            state: session.state, active: active, running: running, pendingCodexTurn: pendingCodexTurn, codex: session.engine == .codex,
                            direct: direct, guides: guides, entries: entries, anchors: anchors, more: t.more, runs: runs)
        if input == context, let cached {
            // Equal arrays normally share storage. Check the tail first on streaming frames.
            if items.last == t.items.last, items == t.items { return cached }
            if let updated = updatingReply(cached, items: t.items, context: input) {
                items = t.items
                self.cached = updated
                return updated
            }
        }
        let result = build(t, session: session, context: input)
        context = input
        items = t.items
        cached = result
        return result
    }

    private func updatingReply(_ prior: Presentation, items next: [CliItem], context: Context) -> Presentation? {
        // Guides split text into independently identified rows. A timestamp change
        // can also move an inline echo across the fresh-item threshold.
        guard let last = prior.last, let old = items.last,
              !context.guides.contains(where: { ($0.continued ?? $0.tail)?.turnId == last.id || $0.tail?.id == old.id }),
              let turn = CliTranscript.updatedLiveReply(last, previous: items, items: next, active: context.active),
              let reply = turn.items.last, let tail = prior.rows.last(where: { $0.teamDispatch == nil }),
              tail.id == reply.id,
              case .assistant = tail.block else { return nil }
        if old.ts != reply.ts, !context.runs.isEmpty || context.direct.contains(where: {
            $0.isFreshItem(old, currentEpoch: context.epoch) != $0.isFreshItem(reply, currentEpoch: context.epoch)
        }) {
            return nil
        }
        var result = prior
        let replacement = DisplayRow(id: reply.id, byline: tail.byline, ts: reply.ts > 0 ? reply.ts : nil,
                                     block: .assistant(reply), footer: context.loaded ? footer(for: turn, context: context) : nil)
        func replace(in rows: inout [DisplayRow]) {
            guard let index = rows.lastIndex(where: { $0.id == reply.id }) else { return }
            rows[index] = replacement
            if let first = turn.items.first, first.kind == .assistant, first.id != reply.id,
               first.turnInfo != last.items.first?.turnInfo,
               let header = rows.lastIndex(where: { $0.id == first.id }) {
                let row = rows[header]
                rows[header] = DisplayRow(id: row.id, byline: row.byline, ts: row.ts, block: .assistant(first), footer: row.footer)
            }
        }
        replace(in: &result.rows)
        if var queued = prior.queuedRows {
            if old.ts == reply.ts {
                replace(in: &queued)
                result.queuedRows = queued
            } else {
                result.queuedRows = rowsWithQueue(result.rows, items: next, context: context)
            }
        }
        result.last = turn
        return result
    }

    private func footer(for turn: CliConversationTurn, context: Context) -> Footer? {
        let pages = AgentFileTools.pages(for: turn)
        let canOpen = !turn.showsProgress && turn.info.hasDetails
        let duration = CliTranscript.formatWorkDuration(turn.info.durationMs)
        guard !pages.isEmpty || canOpen || (turn.conclusion != nil && duration != nil) else { return nil }
        let target = CliAgentsModel.ExecutionTarget(key: context.key, turnId: turn.id, epoch: context.epoch)
        return Footer(pages: pages, duration: duration, target: canOpen ? target : nil)
    }

    private func build(_ t: CliAgentsModel.Transcript, session: CliSession, context: Context) -> Presentation {
        let turns = CliTranscript.conversation(t.items, active: context.active)
        let target = AgentRevisionTarget(session: session, transcript: t, last: turns.last)
        var timeline: [CliItem] = []
        var footers: [String: Footer] = [:]
        var conclusions = Set<String>()
        for turn in turns {
            timeline.append(contentsOf: turn.items)
            guard t.loaded else { continue }
            let conclusion = turn.conclusion
            if let conclusion, !turn.showsProgress, conclusion.id != turn.info.provisionalId {
                conclusions.insert(conclusion.id)
            }
            if context.pendingCodexTurn && turn.id == turns.last?.id && conclusion == nil { continue }
            guard let footer = footer(for: turn, context: context) else { continue }
            let anchor = conclusion?.id ?? "footer:" + turn.id
            footers[anchor] = footer
            if conclusion == nil {
                // No answer to attach to (e.g. interruption or a file-only delivery).
                timeline.append(CliItem(id: anchor, ts: turn.info.endedAt ?? turn.items.last?.ts ?? turn.info.startedAt,
                                        kind: .turn, turnId: turn.id))
            }
        }
        var consumedInlineUsers = Set<String>()
        for entry in context.direct {
            let eval = entry.evaluateInline(in: t.items, currentEpoch: t.epoch, consumedUserIDs: consumedInlineUsers)
            if let matched = eval.matchedUserID {
                consumedInlineUsers.insert(matched)
            }
            if eval.showInline {
                let synthetic = CliItem(id: "pending:" + entry.id.uuidString, ts: entry.at, kind: .user, text: entry.text, pasteRanges: entry.pasteRanges)
                timeline.insert(synthetic, at: entry.insertIndex(in: timeline, currentEpoch: t.epoch) ?? timeline.count)
            }
        }
        timeline = AgentGuide.timeline(timeline, context.guides, turns: turns)
        var rows: [DisplayRow] = []
        var seenAssistant = false
        var currentTurn: String?
        var userBlocks: [CliBlock] = []
        let eligibleDispatches: [CliTeamWorkerView] = {
            let runs = context.runs
            guard !runs.isEmpty else { return [] }
            var seen = Set<String>()
            var out: [CliTeamWorkerView] = []
            for run in runs {
                for worker in run.visibleWorkers where worker.createdAt > 0 && seen.insert(worker.id).inserted {
                    out.append(worker)
                }
            }
            let sorted = out.sorted { $0.createdAt == $1.createdAt ? $0.id < $1.id : $0.createdAt < $1.createdAt }
            guard t.more, let firstTs = timeline.first(where: { $0.ts > 0 })?.ts else { return sorted }
            return sorted.filter { $0.createdAt >= firstTs }
        }()
        var dispatchIndex = 0
        func flushDispatches(before untilTs: Int?) {
            while dispatchIndex < eligibleDispatches.count {
                let worker = eligibleDispatches[dispatchIndex]
                if let untilTs, worker.createdAt >= untilTs { break }
                rows.append(DisplayRow(id: "team-dispatch:" + worker.id, byline: false, ts: worker.createdAt,
                                       block: nil, teamDispatch: worker))
                dispatchIndex += 1
            }
        }
        for item in timeline {
            if currentTurn != item.turnId {
                if item.ts > 0 { flushDispatches(before: item.ts) }
                currentTurn = item.turnId
                seenAssistant = false
            }
            let footer = footers[item.id]
            if item.kind == .turn {
                rows.append(DisplayRow(id: item.id, byline: false, ts: item.ts, block: nil, footer: footer))
                continue
            }
            guard var block = CliTranscript.group([item]).first else { continue }
            if case .user(var prompt) = block {
                // Revision and preview belong to the turn. They change on every chunk
                // even when the prompt, its attachments and its edit target do not.
                prompt.turnInfo = nil
                block = .user(prompt)
                seenAssistant = false
                userBlocks.append(block)
            }
            let byline = item.kind == .assistant && !seenAssistant
            if item.kind == .assistant { seenAssistant = true }
            rows.append(DisplayRow(id: block.id, byline: byline, ts: item.ts > 0 ? item.ts : nil,
                                   block: block, footer: footer))
        }
        flushDispatches(before: nil)
        let queuedRows = rowsWithQueue(rows, items: t.items, context: context)
        let translatable = t.loaded ? CliTranscript.translatableReplies(t.items, running: context.running) : []
        let resolvedTurns = timelineCache.resolve(from: userBlocks)
        return Presentation(rows: rows, queuedRows: queuedRows, turns: resolvedTurns.turns,
                            turnIndices: resolvedTurns.indices, target: target, conclusions: conclusions,
                            translatable: translatable,
                            seenAssistant: seenAssistant && currentTurn == turns.last?.id, last: turns.last)
    }

    private func rowsWithQueue(_ rows: [DisplayRow], items: [CliItem], context: Context) -> [DisplayRow]? {
        // A Codex question reply and a queued message may have the same text.
        // Keep the keyed tray independent and render only native transcript rows.
        guard !context.codex else { return nil }
        let anchors = context.anchors
        let entries = context.entries.filter {
            !$0.isHiddenInQueue && ($0.revisesMessageId == nil || $0.status == "pending" || $0.status == "failed")
        }
        guard !anchors.isEmpty || entries.contains(where: {
            $0.delivery == nil && ($0.status == "sent" || $0.status == "confirmed")
        }) else { return nil }
        let guided = Set(context.guides.map(\.id))
        let local = Set(context.direct.map(\.id.uuidString))
        var matchedEchoes = Set<String>()
        var replacedRows = Set<String>()
        var messages: [AgentQueuedMessage] = []
        let liveIDs = Set(entries.map(\.id))
        var candidates = entries + anchors.values.filter { !liveIDs.contains($0.entry.id) }.map(\.entry)
        var deliveredBlocks: [String: CliBlock] = [:]
        candidates.sort { ($0.seq ?? Int.max, $0.createdAt ?? Int.max) < ($1.seq ?? Int.max, $1.createdAt ?? Int.max) }
        let users = rows.compactMap { row -> CliItem? in
            guard case .user(let item) = row.block, !item.id.hasPrefix("guide:"), !item.id.hasPrefix("pending:") else { return nil }
            return item
        }
        let nativeUsers = Dictionary(grouping: users) { CliQueuedEntry.echoText($0.text) }
        let clockSkewBackMs = 15_000
        let clockSkewForwardMs = 120_000
        var deliveredCandidates: [(entry: CliQueuedEntry, anchor: CliAgentsModel.QueueAnchor?, message: AgentQueuedMessage)] = []
        for entry in candidates {
            guard !guided.contains(entry.id) else { continue }
            let anchor = anchors[entry.id]
            // Older queue snapshots have no delivery kind. For typed entries only
            // render a handoff observed here; a direct send from this page keeps its own bubble.
            if entry.delivery != nil, anchor == nil { continue }
            if let client = entry.clientMessageId, local.contains(client) { continue }
            // Applying settings, resuming and delivering all count as output, so a claimed entry is already here.
            let delivered = entry.status == "sent" || entry.status == "confirmed" || (anchor != nil && entry.status == "claimed")
            guard delivered else { continue }
            var message = AgentQueuedMessage(entry)
            if let handedOverAt = anchor?.observedDeliveredAt { message.at = handedOverAt }
            deliveredCandidates.append((entry: entry, anchor: anchor, message: message))
        }

        // Pass 1a: exact ID matches across all delivered entries first so boundary-less earlier entries cannot steal them.
        var matchedCandidateIndices = Set<Int>()
        for (idx, candidate) in deliveredCandidates.enumerated() {
            let entry = candidate.entry
            let available = (nativeUsers[CliQueuedEntry.echoText(entry.text)] ?? []).filter { !matchedEchoes.contains($0.id) }
            if var echo = available.first(where: { $0.id == entry.id })
                ?? users.first(where: { $0.id == entry.id && !matchedEchoes.contains($0.id) }) {
                matchedCandidateIndices.insert(idx)
                matchedEchoes.insert(echo.id)
                replacedRows.insert(echo.id)
                echo.queued = false
                deliveredBlocks[candidate.message.id] = .user(echo)
                messages.append(candidate.message)
            }
        }

        // Pass 1b: same-epoch reliable pre-claim tail-anchor matches across remaining delivered entries.
        var reliableBoundaryIndices = Set<Int>()
        for (idx, candidate) in deliveredCandidates.enumerated() where !matchedCandidateIndices.contains(idx) {
            let entry = candidate.entry
            guard let anchor = candidate.anchor, anchor.hasPriorBoundary, anchor.boundaryEpoch == context.epoch else { continue }
            let available = (nativeUsers[CliQueuedEntry.echoText(entry.text)] ?? []).filter {
                !matchedEchoes.contains($0.id) && !anchor.priorEchoIDs.contains($0.id)
            }
            let matched: CliItem?
            if let tailID = anchor.boundaryTailID {
                if let tailIdx = items.lastIndex(where: { $0.id == tailID }) {
                    reliableBoundaryIndices.insert(idx)
                    let postBoundaryIDs = Set(items[(tailIdx + 1)...].filter { $0.kind == .user }.map(\.id))
                    matched = available.first { postBoundaryIDs.contains($0.id) }
                } else {
                    matched = nil
                }
            } else {
                reliableBoundaryIndices.insert(idx)
                matched = available.first
            }
            if var echo = matched {
                matchedCandidateIndices.insert(idx)
                matchedEchoes.insert(echo.id)
                replacedRows.insert(echo.id)
                echo.queued = false
                deliveredBlocks[candidate.message.id] = .user(echo)
                messages.append(candidate.message)
            }
        }

        // Pass 2: remaining boundary-less entries use delivery-time window, then prefer an unconsumed native user row over double bubbles.
        for (idx, candidate) in deliveredCandidates.enumerated() where !matchedCandidateIndices.contains(idx) {
            // Entries with an intact same-epoch pre-claim boundary already proved no post-boundary echo exists yet;
            // never let older `loadOlder` history before the boundary suppress their synthetic bubble.
            if reliableBoundaryIndices.contains(idx) {
                messages.append(candidate.message)
                continue
            }
            let entry = candidate.entry
            let anchor = candidate.anchor
            let available = (nativeUsers[CliQueuedEntry.echoText(entry.text)] ?? []).filter {
                !matchedEchoes.contains($0.id) && anchor?.priorEchoIDs.contains($0.id) != true
            }
            let createdFloor: Int = {
                guard let created = entry.createdAt, created > clockSkewBackMs else { return 0 }
                return created - clockSkewBackMs
            }()
            var matched: CliItem?
            if let pivot = anchor?.observedDeliveredAt ?? entry.createdAt {
                let pivotFloor = pivot > clockSkewBackMs ? pivot - clockSkewBackMs : 0
                let lowerBound = max(pivotFloor, createdFloor)
                let upperBound = pivot + clockSkewForwardMs
                let windowed = available.filter {
                    $0.ts > 0 && $0.ts >= lowerBound && $0.ts <= upperBound
                }
                matched = windowed.min(by: { lhs, rhs in
                    let lhsDelta = abs(lhs.ts - pivot)
                    let rhsDelta = abs(rhs.ts - pivot)
                    if lhsDelta != rhsDelta { return lhsDelta < rhsDelta }
                    let lhsAfter = lhs.ts >= pivot
                    let rhsAfter = rhs.ts >= pivot
                    if lhsAfter != rhsAfter { return lhsAfter }
                    return lhs.ts < rhs.ts
                })
            }
            if var echo = matched {
                matchedEchoes.insert(echo.id)
                replacedRows.insert(echo.id)
                echo.queued = false
                deliveredBlocks[candidate.message.id] = .user(echo)
                messages.append(candidate.message)
                continue
            }
            if let nativeFallback = available.first {
                matchedEchoes.insert(nativeFallback.id)
                continue
            }
            messages.append(candidate.message)
        }
        guard !messages.isEmpty else { return nil }
        messages.sort { ($0.at, $0.entry?.seq ?? Int.max) < ($1.at, $1.entry?.seq ?? Int.max) }
        // A recorded message takes its record's place; the others follow what was there when they were handed over.
        var recorded: [String: AgentQueuedMessage] = [:]
        for message in messages {
            if let block = deliveredBlocks[message.id] { recorded[block.id] = message }
        }
        let unrecorded = messages.filter { deliveredBlocks[$0.id] == nil }
        var result: [DisplayRow] = []
        var cursor = 0
        func appendMessages(before ts: Int?) {
            while cursor < unrecorded.count, ts.map({ unrecorded[cursor].at < $0 }) ?? true {
                let message = unrecorded[cursor]
                result.append(DisplayRow(id: message.id, byline: false, ts: message.at, block: nil, queuedEntry: message.entry))
                cursor += 1
            }
        }
        let noticeTimes = Dictionary(items.filter { $0.kind == .notice || $0.kind == .turn }.map { ($0.id, $0.ts) }, uniquingKeysWith: { _, last in last })
        for row in rows {
            if let ts = row.ts ?? noticeTimes[row.id] { appendMessages(before: ts) }
            if let message = recorded[row.id] {
                result.append(DisplayRow(id: message.id, byline: false, ts: row.ts ?? message.at, block: deliveredBlocks[message.id]))
            } else if !replacedRows.contains(row.id) {
                result.append(row)
            }
        }
        appendMessages(before: nil)
        return result
    }
}

/// Non-observable reference box so scrolling visibility updates do not re-evaluate `AgentTranscript.body`
/// (the active turn lives in `AgentActiveTurn`, which only the timeline rail observes).
private final class AgentVisibleTurnsBox {
    var ids: Set<String> = []
}

private struct AgentTranscript: View {
    let model: CliAgentsModel
    let session: CliSession
    private var key: CliSessionKey { session.key }
    let openExecution: (CliAgentsModel.ExecutionTarget) -> Void
    let executionVisible: Bool
    @Binding var sessionGuides: [AgentGuide]
    private var guides: [AgentGuide] { sessionGuides.filter { $0.key == key } }
    @Binding var editing: CliQueuedEntry?
    let sending: Bool
    @State private var editedText = ""
    @State private var queueError = ""
    var engine: CliEngine = .claude
    var active = false
    var running = false
    var working: String?
    var suppressWaiting = false
    @Binding var pending: [AgentPendingSend]
    @Binding var revision: AgentRevision?
    @Binding var scrollPillVisible: Bool
    @State private var selectedMessageID: String?
    @State private var settledWaitID: String?
    @State private var lastRegenerated: AgentRevisionTarget?
    var onSelectSession: ((CliSessionKey) -> Void)?
    var branching = false
    var branch: ((String) -> Void)?
    let iosFocusBridge: IOSKeyboardDismissBridge
    var iosKeyboardDismissBlocked = false
    @State private var follow = TranscriptFollow()
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    private var followPaused: Bool { editing != nil || revision != nil || selectedMessageID != nil }
    @State private var visibleTurns = AgentVisibleTurnsBox()
    @State private var presentationCache = AgentPresentationCache()
    private typealias Presentation = AgentPresentationCache.Presentation
    private typealias DisplayRow = AgentPresentationCache.DisplayRow
    @State private var initialScrollSettled = false
    /// Read only by the timeline rail; keeping it out of this view's state stops scrolling from rebuilding the transcript.
    @State private var activeTurn = AgentActiveTurn()
    @State private var flashTurnID: String?
    @State private var flashTask: Task<Void, Never>?
    @State private var imageGallery: AgentImageGallerySelection?
    #if os(macOS)
    @Environment(\.controlActiveState) private var controlActiveState
    @State private var findOpen = false
    @State private var findQuery = ""
    @State private var findFocusTick = 0
    @State private var findSelectedID: String?
    @State private var findNavTick = 0
    #endif
    #if os(macOS)
    private static let turnSpacing: CGFloat = 18
    private static let padH: CGFloat = 24
    private static let padV: CGFloat = 16
    private static let timelineTrailingInset: CGFloat = 10
    private static func trailingPad(hasTimeline: Bool) -> CGFloat { padH }
    #else
    private static let turnSpacing: CGFloat = AgentSessionLayout.isPhone ? 24 : 14
    private static let padH: CGFloat = 16
    private static let padV: CGFloat = AgentSessionLayout.isPhone ? 18 : 12
    private static let timelineTrailingInset: CGFloat = 2
    private static func trailingPad(hasTimeline: Bool) -> CGFloat { hasTimeline ? (AgentSessionLayout.isPhone ? 24 : 26) : padH }
    #endif

    #if os(iOS)
    private var canDismissKeyboard: Bool {
        revision == nil && !iosKeyboardDismissBlocked
    }
    #endif

    var body: some View {
        let t = model.transcript(key)
        // A queue push may overtake the send receipt. Match only this session's outbox IDs.
        let qState = model.queueState(for: key)
        let queue = qState.queue
        let queueEntries = engine == .codex ? (queue?.entries ?? []) : []
        let queueIDs = Set(queueEntries.filter {
            !$0.isHiddenInQueue && ["pending", "claimed", "failed", "uncertain"].contains($0.status)
                && !($0.status == "claimed" && $0.delivery == "send")
        }.flatMap { [$0.id, $0.clientMessageId].compactMap { $0 } })
        let direct = pending.filter {
            !$0.queueSubmission && !queueIDs.contains($0.id.uuidString) && $0.outboxID.map(queueIDs.contains) != true
        }
        let sent: [AgentPendingSend] = {
            var consumed = Set<String>()
            var waitingItems: [AgentPendingSend] = []
            for entry in direct {
                let eval = entry.evaluateWaiting(in: t.items, currentEpoch: t.epoch, consumedUserIDs: consumed)
                if let matched = eval.matchedUserID {
                    consumed.insert(matched)
                }
                if eval.isWaiting {
                    waitingItems.append(entry)
                }
            }
            return waitingItems
        }()
        let rawEcho = model.echo(for: key)
        let echo = rawEcho.flatMap { launch in
            let recorded = t.items.contains { $0.kind == .user || (launch.nativeQueued && AgentPendingSend.isAgentRecord($0)) }
            return recorded ? nil : launch
        }
        let uploading = sent.contains(where: \.uploading)
        let waitID = direct.last?.id.uuidString ?? (rawEcho == nil ? nil : key)
        let suspended = suppressWaiting || !session.online || session.state == .waiting || !pendingRequests.isEmpty
            || (session.state == .stopped && !sending && echo == nil)
        let waitingForReply = direct.last?.awaitingAgent(in: t.items, engine: engine, currentEpoch: t.epoch)
            ?? (waitID != nil && !t.items.contains { AgentPendingSend.endsLocalWait($0, engine: engine) })
        let settledID = suspended || !waitingForReply ? waitID : nil
        let waiting = waitID != nil && waitID != settledWaitID && settledID == nil
        // Leave the previous turn's footer intact until this send has its own records.
        let hasDirectEcho = echo != nil || !sent.isEmpty
        let newTail = t.items.last.map { direct.last?.known.contains($0.id) != true } ?? false
        // While a newly sent message is still waiting in `hasDirectEcho`, keep the previous turn closed.
        let display = presentationCache.presentation(
            t, owner: ObjectIdentifier(model), session: session, active: active && !hasDirectEcho, running: running,
            pendingCodexTurn: engine == .codex && waiting && newTail, direct: direct, guides: guides,
            entries: queue?.entries ?? [], anchors: qState.anchors,
            runs: model.teamPaneRuns(forLead: key))
        let live = !hasDirectEcho && t.loaded && display.last?.showsProgress == true ? display.last : nil
        let displayList = displayRows(display.queuedRows ?? display.rows, epoch: t.epoch)
        let revisable = sent.isEmpty && echo == nil ? availableTarget(display.target, for: session) : nil
        let timelineTurns = display.turns
        let translatable = display.translatable
        let awaiting = waiting && live == nil
        // A message Core is handing over is output to the person who sent it, whatever happens underneath.
        let handed: CliQueuedEntry? = displayList.last(where: { $0.queuedEntry != nil })?.queuedEntry
        let handingOver: Bool = {
            guard let handed, !suppressWaiting, session.online, session.state != .waiting, pendingRequests.isEmpty else { return false }
            // An entry that already left the queue keeps its last status here, so ask the queue itself.
            return session.state == .running || queue?.entries.contains { $0.id == handed.id && $0.status == "claimed" } == true
        }()
        let working: String? = { () -> String? in
            if handingOver { return "输出中" }
            guard !suspended, !uploading, queue?.compactEntry?.status != "claimed" else { return nil }
            if awaiting { return "输出中" }
            guard session.state != .stopped else { return nil }
            if let live {
                if let activity = live.info.activity, !activity.isEmpty { return activity }
                // Never use the raw command, tool arguments, stdout or thinking as a status label.
                if let details = live.localDetails,
                   let tool = details.last(where: { (item: CliItem) in item.kind == .tool && item.status == .running }) {
                    return AgentToolKind.classify(tool.name).liveLabel
                }
                return "输出中"
            }
            return display.last == nil ? self.working : nil
        }()
        let liveTarget = live.map { CliAgentsModel.ExecutionTarget(key: key, turnId: $0.id, epoch: t.epoch) }
        let progress = working.map { label in
            AgentWorkingRow(engine: engine, label: label, byline: awaiting || handingOver || !display.seenAssistant,
                            preview: AgentGuide.preview(live, guides), openDetails: liveTarget.map { target in
                                { openExecution(target) }
                            })
        }
        let progressBefore = live != nil && echo == nil && sent.isEmpty ? firstTrailingPendingID(displayList) : nil
        #if os(macOS)
        let findMatches: [TranscriptSearchMatch] = findOpen ? TranscriptSearch.search(searchEntries(from: displayList), query: findQuery) : []
        let findIndex: Int = {
            guard !findMatches.isEmpty else { return 0 }
            if let findSelectedID, let existing = findMatches.firstIndex(where: { $0.id == findSelectedID }) {
                return existing
            }
            return findMatches.count - 1
        }()
        let activeFindMatch: TranscriptSearchMatch? = findMatches.indices.contains(findIndex) ? findMatches[findIndex] : nil
        let findMatchedScrollIDs = Set(findMatches.map(\.scrollID))
        #endif

        let lastAssistantItem: CliItem? = t.items.last(where: { $0.kind == .assistant })
        let lastItemCount: Int? = t.items.last?.text.utf8.count
        #if os(macOS)
        let activeFindScrollID: String? = findOpen ? activeFindMatch?.scrollID : nil
        let findScrollHits: Set<String> = findOpen ? findMatchedScrollIDs : []
        #else
        let activeFindScrollID: String? = nil
        let findScrollHits: Set<String> = []
        #endif

        let hasTranscriptContent = !(t.error != nil && displayList.isEmpty && t.items.isEmpty && echo == nil && sent.isEmpty)
            && !(!t.loaded && displayList.isEmpty && echo == nil && sent.isEmpty)
            && !(displayList.isEmpty && echo == nil && sent.isEmpty && working == nil && !t.more)
        let showsJumpButton = hasTranscriptContent && follow.showJump && !followPaused

        Group {
            if let error = t.error, displayList.isEmpty, t.items.isEmpty && echo == nil && sent.isEmpty {
                VStack(spacing: 8) {
                    Text(error).font(.footnote).foregroundStyle(Theme.danger)
                    Button("重试") { model.reloadTranscript(key) }.buttonStyle(.bordered)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                #if os(iOS)
                .contentShape(Rectangle())
                .iosDismissKeyboardOnTapAndSwipeDown(bridge: iosFocusBridge, enabled: canDismissKeyboard)
                #endif
            } else if !t.loaded && displayList.isEmpty && echo == nil && sent.isEmpty {
                Text("正在读取…").font(.footnote).foregroundStyle(Theme.nexAgentMuted).frame(maxWidth: .infinity, maxHeight: .infinity)
                #if os(iOS)
                .contentShape(Rectangle())
                .iosDismissKeyboardOnTapAndSwipeDown(bridge: iosFocusBridge, enabled: canDismissKeyboard)
                #endif
            } else if displayList.isEmpty && echo == nil && sent.isEmpty && working == nil && !t.more {
                Text("暂无记录").font(.footnote).foregroundStyle(Theme.nexAgentMuted).frame(maxWidth: .infinity, maxHeight: .infinity)
                #if os(iOS)
                .contentShape(Rectangle())
                .iosDismissKeyboardOnTapAndSwipeDown(bridge: iosFocusBridge, enabled: canDismissKeyboard)
                #endif
            } else {
                ScrollViewReader { proxy in
                    ZStack(alignment: .bottomTrailing) {
                        transcriptObservedScroll(
                            t: t,
                            display: display,
                            displayList: displayList,
                            echo: echo,
                            sent: sent,
                            queue: queue,
                            progress: progress,
                            progressBefore: progressBefore,
                            translatable: translatable,
                            revisable: revisable,
                            timelineTurns: timelineTurns,
                            working: working,
                            livePreview: live?.preview,
                            lastAssistantItem: lastAssistantItem,
                            lastItemCount: lastItemCount,
                            activeFindScrollID: activeFindScrollID,
                            findMatchedScrollIDs: findScrollHits,
                            proxy: proxy
                        )
                        #if os(macOS)
                        .onChange(of: "\(activeFindMatch?.id ?? "")|\(findNavTick)") { _, _ in
                            guard findOpen, let hit = activeFindMatch else { return }
                            follow.jump(
                                proxy, to: hit.scrollID, anchor: .center,
                                animation: reduceMotion ? nil : .easeOut(duration: 0.2))
                        }
                        #endif

                        if follow.showJump && !followPaused {
                            Button {
                                follow.latest(proxy, animation: reduceMotion ? nil : .easeOut(duration: 0.2))
                            } label: {
                                Image(systemName: "arrow.down")
                                    .font(.system(size: 13, weight: .semibold))
                                    .foregroundStyle(Theme.nexAgentInk)
                                    .frame(width: 34, height: 34).hitSlop()
                                    .background(Theme.nexAgentSurface, in: Circle())
                                    .overlay(Circle().strokeBorder(Theme.nexAgentBorderStrong))
                                    .shadow(color: .black.opacity(0.12), radius: 6, y: 2)
                                    #if os(iOS)
                                    .overlay(alignment: .topLeading) {
                                        if follow.unseen > 0 {
                                            Text(follow.unseen > 99 ? "99+" : String(follow.unseen))
                                                .font(.caption2.monospacedDigit()).foregroundStyle(Theme.primaryForeground)
                                                .padding(.horizontal, 5).background(Theme.primary, in: Capsule())
                                                .offset(x: -6, y: -4)
                                        }
                                    }
                                    #endif
                            }
                            .chatPress(.icon)
                            .padding(.trailing, 18).padding(.bottom, 12)
                            .accessibilityLabel(follow.unseen > 0 ? "\(follow.unseen) 条新消息，滚动到底部" : "滚动到底部")
                        }
                    }
                    .overlay(alignment: .trailing) {
                        AgentMessageTimeline(
                            sessionKey: key,
                            turns: timelineTurns,
                            turnIndices: display.turnIndices,
                            activeTurn: activeTurn
                        ) { turnID in
                            jumpToTurn(turnID, proxy: proxy)
                        }
                        .padding(.trailing, Self.timelineTrailingInset)
                    }
                    #if os(macOS)
                    .overlay(alignment: .topTrailing) {
                        if findOpen {
                            SessionFindBar(
                                query: $findQuery,
                                index: findIndex,
                                total: findMatches.count,
                                focusTrigger: findFocusTick,
                                activeSnippet: activeFindMatch?.snippet,
                                surface: .nexAgent,
                                hasOlder: t.more,
                                loadingOlder: t.loadingOlder,
                                onLoadOlder: { Task { await model.loadOlder(key) } },
                                onStep: { dir in
                                    guard !findMatches.isEmpty else { return }
                                    let next = (findIndex + dir + findMatches.count) % findMatches.count
                                    findSelectedID = findMatches[next].id
                                    findNavTick += 1
                                },
                                onClose: {
                                    findOpen = false
                                    findQuery = ""
                                    findSelectedID = nil
                                }
                            )
                            .padding(.top, 10)
                            .padding(.trailing, 16)
                        }
                    }
                    #endif
                }
            }
        }
        .onChange(of: showsJumpButton, initial: true) { _, next in
            if scrollPillVisible != next { scrollPillVisible = next }
        }
        .onDisappear { scrollPillVisible = false }
        .chatFeedback(.send, trigger: pending.map(\.id)) { old, ids in
            guard let id = ids.last else { return false }
            return !old.contains(id)
        }
        .onChange(of: settledID, initial: true) { _, id in
            if let id { settledWaitID = id }
        }
        .onChange(of: display.target) { _, target in
            if let revision, revision.target != target { revision.expired = true }
        }
        .onChange(of: t.epoch) { _, _ in
            initialScrollSettled = false
            selectedMessageID = nil
        }
        .onChange(of: queue, initial: true) { _, snapshot in
            let entries = snapshot?.entries ?? []
            settleSubmissions(entries)
        }
        .onChange(of: qState.revision, initial: true) { _, _ in
            settleSubmissions(queue?.entries ?? [])
        }
        .onChange(of: pending.compactMap(\.outboxID)) { _, _ in settleSubmissions(queue?.entries ?? []) }
        .onChange(of: pending.map(\.verifiedAbsentAfterReceipt)) { _, _ in settleSubmissions(queue?.entries ?? []) }
        .onChange(of: t.loaded) { _, loaded in
            if loaded { settleSubmissions(queue?.entries ?? []) }
        }
        .onChange(of: t.items.last?.id) { _, _ in
            settleSubmissions(queue?.entries ?? [])
            AgentSendStore.shared.pruneIfIdle(for: key, items: t.items, engine: engine, currentEpoch: t.epoch)
        }
        .onChange(of: key) { previous, next in
            if model.logicalSessionIdentity(for: previous) != model.logicalSessionIdentity(for: next) {
                visibleTurns.ids.removeAll()
                activeTurn.id = nil
            }
            flashTurnID = nil
            flashTask?.cancel()
            #if os(macOS)
            findOpen = false
            findQuery = ""
            findSelectedID = nil
            #endif
        }
        #if os(macOS)
        .onReceive(NotificationCenter.default.publisher(for: .nexSessionFind)) { _ in
            guard controlActiveState == .key, !executionVisible else { return }
            findOpen = true
            findFocusTick += 1
        }
        #endif
        .onDisappear { flashTask?.cancel() }
    }

    /// Several fields can change in the same stream frame. Follow the tail once per update.
    private struct FollowChange: Equatable {
        let rowID: String?
        let messageID: String?
        let working: String?
        let livePreview: String?
        let lastItemCount: Int?
        let lastSettled: Bool
    }

    @ViewBuilder
    private func transcriptObservedScroll(
        t: CliAgentsModel.Transcript,
        display: Presentation,
        displayList: [DisplayRow],
        echo: CliLaunchEcho?,
        sent: [AgentPendingSend],
        queue: CliSessionQueue?,
        progress: AgentWorkingRow?,
        progressBefore: String?,
        translatable: Set<String>,
        revisable: AgentRevisionTarget?,
        timelineTurns: [AgentTimelineTurn],
        working: String?,
        livePreview: String?,
        lastAssistantItem: CliItem?,
        lastItemCount: Int?,
        activeFindScrollID: String?,
        findMatchedScrollIDs: Set<String>,
        proxy: ScrollViewProxy
    ) -> some View {
        // A trailing dispatch card can keep the same identity as replies arrive above it.
        let messageID = display.rows.last(where: { $0.teamDispatch == nil })?.id
        transcriptScrollBase(
            t: t,
            display: display,
            displayList: displayList,
            echo: echo,
            sent: sent,
            queue: queue,
            progress: progress,
            progressBefore: progressBefore,
            translatable: translatable,
            revisable: revisable,
            timelineTurns: timelineTurns,
            activeFindScrollID: activeFindScrollID,
            findMatchedScrollIDs: findMatchedScrollIDs,
            proxy: proxy
        )
        .onChange(of: FollowChange(rowID: displayList.last?.id, messageID: messageID, working: working,
                                   livePreview: livePreview, lastItemCount: lastItemCount,
                                   lastSettled: lastAssistantItem.map { translatable.contains($0.id) } ?? false)) {
            follow.refreshIfNeeded(proxy)
        }
        .onChange(of: messageID) { previous, _ in
            if let previous { follow.received(newReplies(after: previous, in: display.rows)) }
        }
        .onChange(of: pending.map(\.id)) { old, ids in
            if let id = ids.last, !old.contains(id), editing == nil, revision == nil {
                selectedMessageID = nil
                follow.latest(proxy)
            }
        }
        .onChange(of: lastAssistantItem) { _, item in trackGuideStream(item) }
        .environment(\.openAgentImageGallery, AgentOpenImageGalleryAction { msgID, clickedPath, clickedData, clickedThumb in
            openSessionImageGallery(
                displayList: displayList,
                echo: echo,
                sent: sent,
                clickedMessageID: msgID,
                clickedPath: clickedPath,
                clickedData: clickedData,
                clickedThumbnail: clickedThumb
            )
        })
        .sheet(item: $imageGallery) { selection in
            AgentImageViewer(items: selection.items, initialIndex: selection.initialIndex)
        }
    }

    private func transcriptScrollBase(
        t: CliAgentsModel.Transcript,
        display: Presentation,
        displayList: [DisplayRow],
        echo: CliLaunchEcho?,
        sent: [AgentPendingSend],
        queue: CliSessionQueue?,
        progress: AgentWorkingRow?,
        progressBefore: String?,
        translatable: Set<String>,
        revisable: AgentRevisionTarget?,
        timelineTurns: [AgentTimelineTurn],
        activeFindScrollID: String?,
        findMatchedScrollIDs: Set<String>,
        proxy: ScrollViewProxy
    ) -> some View {
        let stack = transcriptStack(
            t: t,
            display: display,
            displayList: displayList,
            echo: echo,
            sent: sent,
            queue: queue,
            progress: progress,
            progressBefore: progressBefore,
            translatable: translatable,
            revisable: revisable,
            timelineTurns: timelineTurns,
            activeFindScrollID: activeFindScrollID,
            findMatchedScrollIDs: findMatchedScrollIDs,
            proxy: proxy
        )
        // Measure Markdown at its final width before the first bottom scroll. Give
        // short transcripts one viewport so offset and alignment don't stack.
        return GeometryReader { viewport in
            let trailing = Self.trailingPad(hasTimeline: timelineTurns.count >= 2)
            let columnWidth = floor(min(820, viewport.size.width - Self.padH - trailing))
            ScrollView {
                stack
                    .environment(\.markdownContainerWidth, columnWidth > 120 ? columnWidth : nil)
                    .frame(minHeight: viewport.size.height, alignment: .bottom)
                    #if os(iOS)
                    .contentShape(Rectangle())
                    #endif
            }
            .transcriptScroll(follow, proxy: proxy, paused: followPaused, anchorSizeChanges: true)
            #if os(iOS)
            .scrollDismissesKeyboard(.interactively)
            .iosDismissKeyboardOnTapAndSwipeDown(
                bridge: iosFocusBridge,
                enabled: canDismissKeyboard,
                trailingExclusion: timelineTurns.count >= 2 ? 26 : 0
            )
            #else
            .onTapGesture { selectedMessageID = nil }
            .onKeyPress(.escape) {
                guard selectedMessageID != nil else { return .ignored }
                selectedMessageID = nil
                return .handled
            }
            #endif
        }
        .onAppear {
            guard !followPaused, !follow.reading else { return }
            follow.refreshIfNeeded(proxy)
        }
        .task(id: "\(t.epoch)|\(t.loaded)|\(!displayList.isEmpty || echo != nil || !sent.isEmpty)") {
            await settleInitialScroll(proxy: proxy, loaded: t.loaded, hasContent: !displayList.isEmpty || echo != nil || !sent.isEmpty)
        }
        .onChange(of: lastRegenerated) { _, _ in
            selectedMessageID = nil
            follow.latest(proxy)
        }
        #if os(macOS)
        .onChange(of: selectedMessageID) { _, id in
            if let id, let row = displayList.first(where: { $0.block?.id == id }) { follow.reveal(proxy, id: row.id) }
        }
        #endif
        .onChange(of: revision?.target) { _, target in
            if target != nil { follow.reveal(proxy, id: "revision-editor", anchor: .center) }
        }
        .onChange(of: editing?.id) { _, id in
            if let id, let row = displayList.first(where: { $0.queuedEntry?.id == id }) {
                selectedMessageID = nil
                follow.reveal(proxy, id: row.id, anchor: .center)
            }
        }
    }

    private func settleInitialScroll(proxy: ScrollViewProxy, loaded: Bool, hasContent: Bool) async {
        guard hasContent, !follow.reading, !followPaused else { return }
        let generation = follow.generation
        let attempts = 4
        // Rely on the bottom anchor and observed geometry instead of fixed-delay sleeps.
        for _ in 0..<attempts {
            if !follow.atBottom {
                follow.refreshIfNeeded(proxy)
            }
            await follow.waitForFrame()
            // A gesture, search jump or edit owns the position from that point on.
            guard !Task.isCancelled, generation == follow.generation, !follow.reading, !followPaused else { return }
            if follow.hasMeasured && follow.atBottom { break }
        }
        if loaded && !initialScrollSettled { initialScrollSettled = true }
    }

    @ViewBuilder
    private func transcriptStack(
        t: CliAgentsModel.Transcript,
        display: Presentation,
        displayList: [DisplayRow],
        echo: CliLaunchEcho?,
        sent: [AgentPendingSend],
        queue: CliSessionQueue?,
        progress: AgentWorkingRow?,
        progressBefore: String?,
        translatable: Set<String>,
        revisable: AgentRevisionTarget?,
        timelineTurns: [AgentTimelineTurn],
        activeFindScrollID: String?,
        findMatchedScrollIDs: Set<String>,
        proxy: ScrollViewProxy
    ) -> some View {
        let turnIndices = display.turnIndices
        // On Mac the scroll target must include the bottom inset, otherwise
        // a successful scrollTo still measures 16 points away from the end.
        #if os(macOS)
        let targetInset = Self.padV
        #else
        let targetInset: CGFloat = 0
        #endif
        LazyVStack(alignment: .leading, spacing: Self.turnSpacing) {
            if t.more {
                Button(t.loadingOlder ? "正在读取…" : t.olderError == nil ? "加载更早的记录" : "重试加载更早的记录") {
                    let anchor = displayList.first?.id
                    let generation = follow.generation
                    Task {
                        await model.loadOlder(key)
                        let next = model.transcript(key)
                        if let anchor, !Task.isCancelled, generation == follow.generation,
                           next.epoch == t.epoch, next.items.first?.id != t.items.first?.id {
                            follow.jump(proxy, to: anchor, anchor: .top)
                        }
                    }
                }
                    .chatPress().font(.caption).foregroundStyle(Theme.nexAgentAccent).disabled(t.loadingOlder)
                    .frame(maxWidth: .infinity)
                    .onAppear {
                        if t.view == nil && t.olderError == nil && (initialScrollSettled || follow.reading) { Task { await model.loadOlder(key) } }
                    }
                if let error = t.olderError {
                    Text(error).font(.caption).foregroundStyle(Theme.danger)
                        .frame(maxWidth: .infinity)
                }
            }
            ForEach(displayList) { entry in
                let userTurnID: String? = {
                    if case .user(let item) = entry.block { return item.id }
                    return nil
                }()
                let isFindActive = activeFindScrollID == entry.id
                let isFindHit = !isFindActive && findMatchedScrollIDs.contains(entry.id)
                // Keep a single unconditional container so closing a live turn never
                // swaps view branches and destroys AgentReplyText translation state.
                VStack(alignment: .leading, spacing: 8) {
                    if entry.id == progressBefore { progress }
                    if let message = entry.queuedMessage { queuedBubble(message) }
                    if entry.byline { AgentByline(engine: engine, ts: entry.ts) }
                    rendered(entry, conclusions: display.conclusions, translatable: translatable,
                             loaded: t.loaded,
                             translate: t.loaded && t.translationEnabled && model.isSessionOpen(key),
                             autoTranslate: t.translationAuto, target: revisable)
                }
                .id(entry.id)
                .overlay {
                    if let userTurnID, flashTurnID == userTurnID {
                        RoundedRectangle(cornerRadius: 14, style: .continuous)
                            .strokeBorder(Theme.nexAgentAccent.opacity(0.65), lineWidth: 2)
                            .padding(-4)
                            .allowsHitTesting(false)
                    }
                    #if os(macOS)
                    if isFindActive {
                        RoundedRectangle(cornerRadius: 12, style: .continuous)
                            .strokeBorder(Color.orange.opacity(0.85), lineWidth: 2)
                            .background(Color.orange.opacity(0.08), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                            .padding(-5)
                            .allowsHitTesting(false)
                    } else if isFindHit {
                        RoundedRectangle(cornerRadius: 12, style: .continuous)
                            .strokeBorder(Color.orange.opacity(0.35), lineWidth: 1)
                            .padding(-4)
                            .allowsHitTesting(false)
                    }
                    #endif
                }
                .onAppear {
                    if let userTurnID, turnIndices[userTurnID] != nil, visibleTurns.ids.insert(userTurnID).inserted {
                        updateActiveTurn(using: turnIndices)
                    }
                }
                .onDisappear {
                    if let userTurnID, visibleTurns.ids.remove(userTurnID) != nil {
                        updateActiveTurn(using: turnIndices)
                    }
                }
            }
            if let echo { AgentEchoBubble(text: echo.text, pasteRanges: echo.pasteRanges, messageID: "echo", localImages: echo.localImages, loadImage: model.downloadImage, loadOriginalImage: model.downloadOriginalImage, loadVideo: model.downloadVideo) }
            ForEach(sent) { AgentEchoBubble(text: $0.text, pasteRanges: $0.pasteRanges, messageID: "sent:\($0.id.uuidString)", localImages: $0.localImages, loadImage: model.downloadImage, loadOriginalImage: model.downloadOriginalImage, loadVideo: model.downloadVideo) }
            if progressBefore == nil { progress }
            Color.clear.frame(height: 1 + targetInset).id(TranscriptFollow.bottom)
        }
        .frame(maxWidth: 820)
        .frame(maxWidth: .infinity)
        .padding(EdgeInsets(top: Self.padV, leading: Self.padH, bottom: Self.padV - targetInset, trailing: Self.trailingPad(hasTimeline: timelineTurns.count >= 2)))
        .transcriptContent(follow, proxy: proxy, anchorSizeChanges: true)
    }

    private var claudeInbox: Bool { session.engine == .claude && session.sendVia == "inbox" && model.device(session.deviceId)?.cliAgents?.features.contains("inboxSteer") == true }
    private var canSetOnSend: Bool { session.engine == .claude && session.liveIn == .nexbot && session.terminal != nil }
    private var pendingRequests: [CliRequestRecord] { model.cards(session.key).filter { model.cardState($0) == .pending } }
    private var steerQuestionId: String? {
        guard canSetOnSend, session.state == .running || session.state == .waiting else { return nil }
        let pending = pendingRequests
        guard pending.count == 1, let question = pending.first?.view,
              question.kind == .question, question.tool == "AskUserQuestion" else { return nil }
        return question.id
    }
    private var interruptWaiting: Bool { canSetOnSend && session.state == .waiting && pendingRequests.isEmpty }
    private var canSteer: Bool {
        guard session.online, !model.compactBlocksMessages(key) else { return false }
        if steerQuestionId != nil || interruptWaiting { return true }
        guard pendingRequests.isEmpty else { return false }
        guard session.state == .running else { return false }
        return (session.liveIn == .nexbot && session.terminal != nil) || session.managedProtocol || claudeInbox
    }
    private var steerLabel: String { steerQuestionId != nil ? "取消提问并引导" : interruptWaiting ? "中断并引导" : "引导本轮" }

    private func trackGuideStream(_ item: CliItem?) {
        guard let item, item.kind == .assistant, item.replyPhase == nil,
              let index = sessionGuides.lastIndex(where: { $0.key == key }),
              let last = sessionGuides[index].continued ?? sessionGuides[index].tail,
              item.id == last.id, !last.text.hasPrefix(item.text) else { return }
        sessionGuides[index].continued = item
    }

    private func steerQueuedEntry(_ entry: CliQueuedEntry) {
        guard !sending, canSteer, !entry.isHiddenInQueue else { return }
        let items = model.transcript(session.key).items
        let at = Int(Date().timeIntervalSince1970 * 1000)
        let turn = CliTranscript.conversation(items, active: active).last
        let guide = AgentGuide(key: session.key, entry: entry, at: at, known: Set(items.map(\.id)),
                               tail: AgentGuide.capture(turn, id: entry.id, at: at, guides: guides))
        let questionId = steerQuestionId
        let interrupt = interruptWaiting
        // Codex projects the actual user record. Never insert a second bubble from the queued text.
        if session.engine != .codex { sessionGuides.append(guide) }
        queueAction {
            do {
                let sent = try await model.steerQueued(entry, in: guide.key, questionId: questionId, interruptWaiting: interrupt)
                if sent.status == "pending" || sent.status == "failed" || sent.status == "uncertain" { sessionGuides.removeAll { $0.id == entry.id } }
                else if let at = sessionGuides.firstIndex(where: { $0.id == entry.id }) { sessionGuides[at].deliveryStatus = sent.status }
            } catch {
                sessionGuides.removeAll { $0.id == entry.id && $0.key == guide.key }
                throw error
            }
        }
    }

    private func queueAction(_ action: @escaping @MainActor () async throws -> Void) {
        let targetKey = AgentSendStore.shared.canonicalKey(for: key)
        let lockState = AgentSendStore.shared.state(for: targetKey)
        guard !lockState.sending else { return }
        let token = UUID()
        lockState.activeSendTokens.insert(token)
        queueError = ""
        Task {
            defer { AgentSendStore.shared.releaseSendLock(token, sourceState: lockState, targetKey: targetKey) }
            do { try await action() } catch { queueError = CliErrorText.text(for: error, fallback: "操作失败") }
        }
    }

    private func updateActiveTurn(using turnIndices: [String: Int]) {
        guard !turnIndices.isEmpty, !visibleTurns.ids.isEmpty else { return }
        var bestID: String?
        var bestIndex = Int.max
        for id in visibleTurns.ids {
            if let index = turnIndices[id], index < bestIndex {
                bestIndex = index
                bestID = id
            }
        }
        if let bestID, activeTurn.id != bestID {
            activeTurn.id = bestID
        }
    }

    private func jumpToTurn(_ turnID: String, proxy: ScrollViewProxy) {
        activeTurn.id = turnID
        follow.jump(proxy, to: turnID, anchor: .top, animation: reduceMotion ? nil : .easeOut(duration: 0.24))
        flashTask?.cancel()
        flashTurnID = turnID
        flashTask = Task {
            try? await Task.sleep(for: .milliseconds(1200))
            guard !Task.isCancelled else { return }
            if flashTurnID == turnID { flashTurnID = nil }
        }
    }

    private func newReplies(after previous: String, in rows: [DisplayRow]) -> Int {
        var count = 0
        for row in rows.reversed() {
            if row.id == previous { return count }
            if case .assistant = row.block { count += 1 }
        }
        return 0
    }

    // A guide or a new reply after a queued message starts a new stretch of output.
    private func firstTrailingPendingID(_ rows: [DisplayRow]) -> String? {
        var first: String?
        for row in rows.reversed() {
            guard row.queuedEntry?.status == "pending" else { break }
            first = row.id
        }
        return first
    }

    private func displayRows(_ rows: [DisplayRow], epoch: Int) -> [DisplayRow] {
        guard let revision, revision.target.key == key else { return rows }
        var result = rows
        let original = revision.original
        if epoch == revision.target.epoch, let index = result.firstIndex(where: { row in
            guard case .user(let item) = row.block else { return false }
            return item.id == original.id && item.turnId == original.turnId
        }) {
            let row = result[index]
            result[index] = DisplayRow(id: row.id, byline: row.byline, ts: row.ts, block: row.block,
                                       footer: row.footer, queuedEntry: row.queuedEntry, editingRevision: true)
        } else {
            // The stream can replace the page or even reuse an ID in a new epoch.
            // Keep the expired draft copyable without covering the new message.
            let index = result.firstIndex { ($0.ts ?? 0) > original.ts } ?? result.endIndex
            result.insert(DisplayRow(id: "edit:" + original.id, byline: false, ts: original.ts, block: nil, editingRevision: true), at: index)
        }
        return result
    }

    private func availableTarget(_ target: AgentRevisionTarget?, for session: CliSession) -> AgentRevisionTarget? {
        let currentQueue = model.queueState(for: key).queue
        guard let target, target.key == key, target != lastRegenerated, editing == nil,
              model.connected, model.isSessionOpen(key), session.online, !model.compactBlocksMessages(key),
              currentQueue?.paused != true,
              model.device(session.deviceId)?.cliAgents?.features.contains("regenerate") == true,
              (session.liveIn == .nexbot && session.terminal?.isEmpty == false) || session.sendVia == "daemon" ||
                  (session.engine == .claude && session.sendVia == "inbox") || session.managedProtocol,
              currentQueue?.entries.contains(where: {
                  $0.revisesMessageId == target.messageID && ["pending", "claimed", "uncertain"].contains($0.status)
              }) != true else { return nil }
        return target
    }

    private func regenerate(_ edit: AgentRevision) {
        let targetKey = AgentSendStore.shared.canonicalKey(for: key)
        let lockState = AgentSendStore.shared.state(for: targetKey)
        guard revision === edit, !lockState.sending, !edit.expired else { return }
        let message = edit.message
        guard !message.isEmpty, edit.validation == nil else { return }
        let token = UUID()
        lockState.activeSendTokens.insert(token)
        edit.issue = ""
        Task {
            defer { AgentSendStore.shared.releaseSendLock(token, sourceState: lockState, targetKey: targetKey) }
            // Re-read the live model, not the SwiftUI snapshot that rendered the button.
            guard revision === edit, !edit.expired, let current = model.sessions.first(where: { $0.key == key }) else { return }
            let transcript = model.transcript(key)
            let last = CliTranscript.conversation(transcript.items, active: current.state == .running || current.state == .waiting).last
            let target = AgentRevisionTarget(session: current, transcript: transcript, last: last)
            guard target == edit.target else { edit.expired = true; return }
            guard availableTarget(target, for: current) != nil else { edit.issue = "暂时无法重新生成"; return }
            do {
                try await model.send(key, text: message, revisesMessageId: edit.target.messageID,
                                     requestId: edit.requestID(for: message))
                guard revision === edit else { return }
                // The original turn and any work already done remain in native history.
                lastRegenerated = edit.target
                revision = nil
            } catch { edit.rejected(error) }
        }
    }

    private static func isLive(_ entry: CliQueuedEntry) -> Bool {
        ["pending", "claimed", "uncertain", "failed"].contains(entry.status)
    }

    private func settleSubmissions(_ entries: [CliQueuedEntry]) {
        guard !pending.isEmpty else { return }
        let t = model.transcript(key)
        let receipts = entries + model.queueState(for: key).anchors.values.map(\.entry)
        let clients = Set(receipts.compactMap(\.clientMessageId))
        let ids = Set(receipts.map(\.id))

        var next: [AgentPendingSend] = []
        var changed = false
        for item in pending {
            if item.queueSubmission {
                if clients.contains(item.id.uuidString) || item.outboxID.map(ids.contains) == true {
                    changed = true
                    continue
                }
                if !item.uploading, item.verifiedAbsentAfterReceipt, t.loaded {
                    // Authoritative post-receipt refresh confirmed this entry left Core's live queue & anchors;
                    // drop cleanly once the transcript is loaded.
                    changed = true
                    continue
                }
            }
            next.append(item)
        }
        if changed {
            pending = next
        }
    }

    /// Keep only delivered handoff bubbles in the transcript; active queued entries live in `AgentQueueTray` above the composer.
    private func queuedBubble(_ message: AgentQueuedMessage) -> some View {
        AgentQueuedBubble(message: message, model: model)
    }

    private func pausedQueue(_ queue: CliSessionQueue) -> some View {
        let reason = switch queue.pauseReason {
        case "stopped": "会话已停止，队列已暂停"
        case "uncertain", "failed": "发送失败，队列已暂停"
        case "device_offline": "电脑离线，队列已暂停"
        default: "队列已暂停"
        }
        return HStack(spacing: 6) {
            Text(reason).foregroundStyle(Theme.approval)
            Button("继续队列") { queueAction { try await model.resumeQueue(key) } }
                .buttonStyle(.plain).foregroundStyle(Theme.nexAgentAccent)
                .disabled(sending || revision != nil || !session.online)
        }
        .font(.caption).frame(maxWidth: .infinity, alignment: .trailing)
    }

    private func openSessionImageGallery(
        displayList: [DisplayRow],
        echo: CliLaunchEcho?,
        sent: [AgentPendingSend],
        clickedMessageID: String?,
        clickedPath: String,
        clickedData: Data,
        clickedThumbnail: CGImage
    ) {
        var galleryItems: [AgentGalleryImage] = []
        var matchIndex = -1
        let load = model.downloadImage
        let loadOriginal = model.downloadOriginalImage

        func appendImages(messageID: String, text: String, pasteRanges: [CliPasteRange]? = nil, localImages: [CliImageUpload] = []) {
            for local in localImages where !local.isVideo {
                let localPath = local.id.uuidString
                let isClicked = (clickedMessageID == nil || clickedMessageID == messageID) && localPath == clickedPath
                if isClicked && matchIndex < 0 { matchIndex = galleryItems.count }
                let bytes = local.data
                galleryItems.append(AgentGalleryImage(
                    id: "\(messageID):local:\(localPath)",
                    name: local.name,
                    path: localPath,
                    initialData: bytes,
                    initialThumbnail: isClicked ? clickedThumbnail : nil,
                    load: { _ in bytes }
                ))
            }
            let (_, images) = AgentImageMessage.contents(of: CliTranscript.stripLeadingMemoryContext(CliPasteRange.split(text, ranges: pasteRanges).text))
            for item in images where !ChatAttachment.isVideoFileName(item.name) {
                let isClicked = (clickedMessageID == nil || clickedMessageID == messageID) && item.path == clickedPath
                if isClicked && matchIndex < 0 { matchIndex = galleryItems.count }
                galleryItems.append(AgentGalleryImage(
                    id: "\(messageID):\(item.path)",
                    name: item.name,
                    path: item.path,
                    initialData: isClicked ? clickedData : nil,
                    initialThumbnail: isClicked ? clickedThumbnail : nil,
                    load: load,
                    loadOriginal: loadOriginal
                ))
            }
        }

        for row in displayList {
            if let queued = row.queuedMessage {
                appendImages(messageID: "queue:\(queued.id)", text: queued.text, pasteRanges: queued.pasteRanges, localImages: queued.localImages)
            }
            if let block = row.block {
                switch block {
                case .user(let item):
                    if CliTeamCard.parse(item.text) == nil {
                        appendImages(messageID: item.id, text: item.userMessageText, pasteRanges: item.pasteRanges)
                    }
                case .assistant(let item):
                    if CliTeamCard.parse(item.text) == nil {
                        appendImages(messageID: item.id, text: item.text)
                    }
                case .activity, .notice:
                    break
                }
            }
        }
        if let echo {
            appendImages(messageID: "echo", text: echo.text, pasteRanges: echo.pasteRanges, localImages: echo.localImages)
        }
        for pendingItem in sent {
            appendImages(messageID: "sent:\(pendingItem.id.uuidString)", text: pendingItem.text, pasteRanges: pendingItem.pasteRanges, localImages: pendingItem.localImages)
        }

        if galleryItems.isEmpty {
            galleryItems.append(AgentGalleryImage(
                id: "\(clickedMessageID ?? ""):\(clickedPath)",
                name: "图片",
                path: clickedPath,
                initialData: clickedData,
                initialThumbnail: clickedThumbnail,
                load: load,
                loadOriginal: loadOriginal
            ))
            matchIndex = 0
        } else if matchIndex < 0 {
            matchIndex = galleryItems.firstIndex { $0.path == clickedPath } ?? 0
        }
        imageGallery = AgentImageGallerySelection(items: galleryItems, initialIndex: matchIndex)
    }

    #if os(macOS)
    private func searchEntries(from displayList: [DisplayRow]) -> [TranscriptSearchEntry] {
        displayList.compactMap { row in
            guard let block = row.block else { return nil }
            let text: String
            switch block {
            case .user(let item): text = CliTranscript.stripLeadingMemoryContext(item.text)
            case .assistant(let item): text = item.text
            case .notice(_, _, let notice): text = notice
            case .activity: return nil
            }
            return TranscriptSearchEntry(id: block.id, scrollID: row.id, text: text)
        }
    }
    #endif

    @ViewBuilder
    private func rendered(_ row: DisplayRow, conclusions: Set<String>, translatable: Set<String>, loaded: Bool,
                          translate: Bool, autoTranslate: Bool, target: AgentRevisionTarget?) -> some View {
        let footer = row.footer.map { data in
            AgentTurnFooter(pages: data.pages, duration: data.duration, target: data.target, open: data.target.map { target in
                { openExecution(target) }
            })
        }
        if row.editingRevision, let edit = revision {
            AgentRevisionEditor(edit: edit, model: model, available: target == edit.target, sending: sending,
                                cancel: { if !sending { revision = nil } }, submit: { regenerate(edit) })
        } else if let worker = row.teamDispatch {
            AgentTeamMessageCard(
                card: CliTeamCard.dispatch(for: worker, leadEngine: engine),
                liveStatus: worker.status,
                onSelectSession: onSelectSession
            )
        } else if let block = row.block {
            messageBlock(block, conclusions: conclusions, translatable: translatable, loaded: loaded,
                         translate: translate, autoTranslate: autoTranslate, target: target, footer: footer)
                .id(block.id == row.id ? "content:" + block.id : block.id)
        } else if let footer { footer }
    }

    private func messageBlock(_ block: CliBlock, conclusions: Set<String>, translatable: Set<String>, loaded: Bool,
                              translate: Bool, autoTranslate: Bool, target: AgentRevisionTarget?, footer: AgentTurnFooter?) -> some View {
        let guide = guides.first { "guide:" + $0.id == block.id }
        let guideStatus: String? = guide.flatMap { guide -> String? in
            let state = model.queueState(for: key).queue?.entries.first { $0.id == guide.id }?.status
            if state == "failed" || state == "uncertain" || guide.deliveryStatus == "uncertain" { return "发送失败" }
            return ["sent", "confirmed"].contains(guide.deliveryStatus) ? "已引导本轮" : nil
        }
        let startRevision: (() -> Void)?
        if let target, case .user(let item) = block, !item.queued, item.id == target.messageID,
           revision == nil, !sending {
            startRevision = {
                guard !sending, editing == nil, revision == nil else { return }
                selectedMessageID = nil
                revision = AgentRevision(target: target, original: item)
            }
        } else { startRevision = nil }
        let canTranslate = translate && !block.id.hasPrefix("after-guide:") && !guides.contains(where: { $0.tail?.id == block.id })
        let settled = translatable.contains(block.id)
        let autoCore = canTranslate && autoTranslate
        let revisionTag: String? = startRevision != nil ? target.map { "\($0.key)|\($0.epoch)|\($0.turnID)|\($0.messageID)" } : nil
        return AgentBlockView(
            sessionKey: key,
            block: block,
            guideStatus: guideStatus,
            loadImage: model.downloadImage,
            loadOriginalImage: model.downloadOriginalImage,
            loadVideo: model.downloadVideo,
            translate: canTranslate ? { item, trigger in
                try await model.translateReplyOutcome(key, item: item, manual: trigger == .manual, settled: trigger == .settled)
            } : nil,
            persistedVerdict: autoCore ? model.transcript(key).translationVerdicts[block.id] : nil,
            translationVersion: model.translationVersion,
            autoTranslate: autoCore && settled,
            unsettledReply: autoCore && !settled && running,
            streamingReply: loaded && !settled && running,
            actions: conclusions.contains(block.id),
            selectedMessageID: $selectedMessageID,
            isSelected: selectedMessageID == block.id,
            revisionTag: revisionTag,
            startRevision: startRevision,
            onSelectSession: onSelectSession,
            branching: branching,
            branch: conclusions.contains(block.id) ? branch : nil,
            footer: footer
        )
        .equatable()
    }
}

@MainActor func copyAgentText(_ text: String) {
    #if os(macOS)
    NSPasteboard.general.clearContents()
    NSPasteboard.general.setString(text, forType: .string)
    #else
    UIPasteboard.general.string = text
    #endif
}

private struct AgentMessageActions: View {
    let text: String
    let startRevision: (() -> Void)?

    #if os(iOS)
    var body: some View {
        Button("复制", systemImage: "doc.on.doc") { copyAgentText(text) }
        if let startRevision {
            Button("编辑并重新生成", systemImage: "arrow.counterclockwise", action: startRevision)
        }
    }
    #else
    @State private var copied = false

    var body: some View {
        HStack(spacing: 0) {
            icon(copied ? "已复制" : "复制", copied ? "checkmark" : "doc.on.doc") {
                copyAgentText(text)
                copied = true
            }
            if let startRevision { icon("编辑并重新生成", "arrow.counterclockwise", startRevision) }
        }
        .foregroundStyle(Theme.nexAgentMuted)
        .task(id: copied) {
            guard copied else { return }
            try? await Task.sleep(for: .milliseconds(1500))
            if !Task.isCancelled { copied = false }
        }
    }

    private func icon(_ title: String, _ symbol: String, _ action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol).font(.system(size: 15))
                .frame(width: 28, height: 36)
                .contentShape(Rectangle())
        }
        .chatPress().help(title).accessibilityLabel(title)
    }
    #endif
}

private struct AgentRevisionEditor: View {
    @Bindable var edit: AgentRevision
    let model: CliAgentsModel
    let available: Bool
    let sending: Bool
    let cancel: () -> Void
    let submit: () -> Void
    @FocusState private var focused: Bool
    @State private var copied = false

    var body: some View {
        let validation = edit.validation
        let unavailable = edit.expired || !available
        let showOriginal = !sending && (unavailable || !edit.issue.isEmpty)
        VStack(alignment: .trailing, spacing: 8) {
            if showOriginal || !edit.attachments.isEmpty {
                AgentImageMessage(text: showOriginal ? edit.original.userMessageText : edit.attachments, linkSentFiles: true,
                                  load: model.downloadImage, loadOriginal: model.downloadOriginalImage, loadVideo: model.downloadVideo)
            }
            VStack(alignment: .leading, spacing: 8) {
                TextEditor(text: $edit.draft)
                    .font(Theme.font(15)).foregroundStyle(Theme.nexAgentInk)
                    .scrollContentBackground(.hidden).frame(height: 82)
                    .focused($focused).accessibilityLabel("编辑消息")
                    .disabled(sending || edit.expired)
                    .onAppear { if !unavailable && !sending { focused = true } }
                    .onChange(of: edit.draft) { _, _ in copied = false; edit.issue = "" }
                if !sending {
                    Group {
                        if edit.expired { Text("回复已结束或已换轮，仍可复制草稿。") }
                        else if !edit.issue.isEmpty { Text(edit.issue).foregroundStyle(Theme.danger) }
                        else if !available { Text("暂时无法重新生成，仍可复制草稿。") }
                        else if let validation { Text(validation).foregroundStyle(Theme.danger) }
                    }
                    .font(.caption).foregroundStyle(Theme.nexAgentMuted)
                }
                HStack(spacing: 12) {
                    Spacer(minLength: 0)
                    if showOriginal {
                        Button(copied ? "已复制" : "复制草稿") {
                            copyAgentText(edit.draft.isEmpty ? edit.attachments : edit.draft)
                            copied = true
                        }
                        .chatPress().foregroundStyle(Theme.nexAgentAccent)
                    }
                    Button("取消", action: cancel).chatPress().keyboardShortcut(.cancelAction).disabled(sending)
                    Button(action: submit) {
                        HStack(spacing: 4) {
                            if sending { ProgressView().controlSize(.mini) }
                            Text("重新生成")
                        }
                        .padding(.horizontal, 12).padding(.vertical, 7)
                        .foregroundStyle(Theme.nexAgentSurface)
                        .background(Theme.nexAgentInk, in: RoundedRectangle(cornerRadius: 8))
                    }
                    .chatPress()
                    .disabled(sending || unavailable || edit.message.isEmpty || validation != nil)
                }
                .font(Theme.font(14, weight: .medium)).foregroundStyle(Theme.nexAgentInk)
            }
            .padding(12)
            .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 14))
            .overlay(RoundedRectangle(cornerRadius: 14).strokeBorder(Theme.nexAgentAccent).allowsHitTesting(false))
            .frame(maxWidth: 420)
            .id("revision-editor")
        }
        .frame(maxWidth: .infinity, alignment: .trailing)
    }
}

private struct AgentReplyActionLabel: View {
    let title: String
    var symbol: String? = nil
    var busy = false
    var disclosure = false

    var body: some View {
        HStack(spacing: 4) {
            if busy {
                ProgressView().controlSize(.mini)
            } else if let symbol {
                #if os(iOS)
                Image(systemName: symbol).font(.footnote.weight(.medium))
                #else
                Image(systemName: symbol).font(.system(size: 11.5, weight: .medium))
                #endif
            }
            #if os(iOS)
            Text(title).fixedSize(horizontal: false, vertical: true)
            #else
            Text(title).lineLimit(1)
            #endif
            if disclosure { Image(systemName: "chevron.right").font(.system(size: 9, weight: .medium)) }
        }
        #if os(iOS)
        .font(.footnote)
        #else
        .font(Theme.font(12))
        #endif
        .padding(.horizontal, 4)
        #if os(macOS)
        .frame(minHeight: 24)
        #else
        .frame(minWidth: 44, minHeight: 44)
        #endif
        .contentShape(Rectangle())
    }
}

private struct AgentTurnFooter: View, Equatable {
    struct Identity: Equatable, Sendable {
        let pages: [String]
        let duration: String?
        let target: CliAgentsModel.ExecutionTarget?
        let hasOpen: Bool
    }

    let pages: [String]
    let duration: String?
    let open: (() -> Void)?
    let identity: Identity

    init(pages: [String], duration: String?, target: CliAgentsModel.ExecutionTarget? = nil, open: (() -> Void)?) {
        self.pages = pages
        self.duration = duration
        self.open = open
        self.identity = Identity(pages: pages, duration: duration, target: target, hasOpen: open != nil)
    }

    nonisolated static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.identity == rhs.identity
    }

    var body: some View {
        if !pages.isEmpty { AgentPageCards(paths: pages) }
        durationLink
    }

    @ViewBuilder var durationLink: some View {
        if let open {
            Button(action: open) {
                #if os(iOS)
                AgentReplyActionLabel(title: duration.map { "执行详情 · \($0)" } ?? "执行详情", disclosure: true)
                #else
                AgentReplyActionLabel(title: duration ?? "执行详情", disclosure: true)
                #endif
            }
            .foregroundStyle(Theme.nexAgentMuted).chatPress()
            .help("执行详情").accessibilityLabel(duration.map { $0 + "，执行详情" } ?? "执行详情")
        } else if let duration {
            AgentReplyActionLabel(title: duration).foregroundStyle(Theme.nexAgentMuted)
        }
    }
}

private enum AgentTranslateTrigger: Equatable { case auto, settled, manual }

private struct AgentBlockView: View, Equatable {
    let sessionKey: CliSessionKey
    let block: CliBlock
    let guideStatus: String?
    let loadImage: (String) async throws -> Data
    let loadOriginalImage: ((String) async throws -> (data: Data, contentType: String?))?
    let loadVideo: ((String, String) async throws -> (url: URL, contentType: String?))?
    let translate: (@MainActor (CliItem, AgentTranslateTrigger) async throws -> CliTranslationResponse)?
    let persistedVerdict: CliTranslationVerdict?
    let translationVersion: Int
    let autoTranslate: Bool
    let unsettledReply: Bool
    let streamingReply: Bool
    let actions: Bool
    @Binding var selectedMessageID: String?
    let isSelected: Bool
    let revisionTag: String?
    let startRevision: (() -> Void)?
    let onSelectSession: ((CliSessionKey) -> Void)?
    let branching: Bool
    let branch: ((String) -> Void)?
    let footer: AgentTurnFooter?
    private let hasTranslate: Bool
    private let hasOnSelectSession: Bool
    private let hasBranch: Bool
    private let footerIdentity: AgentTurnFooter.Identity?

    init(
        sessionKey: CliSessionKey,
        block: CliBlock,
        guideStatus: String? = nil,
        loadImage: @escaping (String) async throws -> Data,
        loadOriginalImage: ((String) async throws -> (data: Data, contentType: String?))? = nil,
        loadVideo: ((String, String) async throws -> (url: URL, contentType: String?))? = nil,
        translate: (@MainActor (CliItem, AgentTranslateTrigger) async throws -> CliTranslationResponse)?,
        persistedVerdict: CliTranslationVerdict? = nil,
        translationVersion: Int = 0,
        autoTranslate: Bool = false,
        unsettledReply: Bool = false,
        streamingReply: Bool = false,
        actions: Bool = true,
        selectedMessageID: Binding<String?>,
        isSelected: Bool,
        revisionTag: String? = nil,
        startRevision: (() -> Void)?,
        onSelectSession: ((CliSessionKey) -> Void)?,
        branching: Bool = false,
        branch: ((String) -> Void)?,
        footer: AgentTurnFooter? = nil
    ) {
        self.sessionKey = sessionKey
        self.block = block
        self.guideStatus = guideStatus
        self.loadImage = loadImage
        self.loadOriginalImage = loadOriginalImage
        self.loadVideo = loadVideo
        self.translate = translate
        self.persistedVerdict = persistedVerdict
        self.translationVersion = translationVersion
        self.autoTranslate = autoTranslate
        self.unsettledReply = unsettledReply
        self.streamingReply = streamingReply
        self.actions = actions
        self._selectedMessageID = selectedMessageID
        self.isSelected = isSelected
        self.revisionTag = revisionTag
        self.startRevision = startRevision
        self.onSelectSession = onSelectSession
        self.branching = branching
        self.branch = branch
        self.footer = footer
        self.hasTranslate = translate != nil
        self.hasOnSelectSession = onSelectSession != nil
        self.hasBranch = branch != nil
        self.footerIdentity = footer?.identity
    }

    nonisolated static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.sessionKey == rhs.sessionKey
            && lhs.block == rhs.block
            && lhs.guideStatus == rhs.guideStatus
            && lhs.persistedVerdict == rhs.persistedVerdict
            && lhs.translationVersion == rhs.translationVersion
            && lhs.autoTranslate == rhs.autoTranslate
            && lhs.unsettledReply == rhs.unsettledReply
            && lhs.streamingReply == rhs.streamingReply
            && lhs.actions == rhs.actions
            && lhs.isSelected == rhs.isSelected
            && lhs.revisionTag == rhs.revisionTag
            && lhs.branching == rhs.branching
            && lhs.hasTranslate == rhs.hasTranslate
            && lhs.hasOnSelectSession == rhs.hasOnSelectSession
            && lhs.hasBranch == rhs.hasBranch
            && lhs.footerIdentity == rhs.footerIdentity
    }

    var body: some View {
        switch block {
        case .user(let item):
            if item.pasteRanges == nil, let teamCard = CliTeamCard.parse(item.text) {
                AgentTeamMessageCard(card: teamCard, onSelectSession: onSelectSession)
            } else if item.id.hasPrefix("guide:") {
                AgentGuideMessageCard(
                    item: item,
                    status: guideStatus,
                    loadImage: loadImage,
                    loadOriginalImage: loadOriginalImage,
                    loadVideo: loadVideo
                )
            } else {
                let sent = !item.queued && !item.id.hasPrefix("pending:") && !item.id.hasPrefix("guide:")
                let recalledMemory = CliTranscript.parseLeadingMemoryContext(item.text).memory
                let text = item.userMessageText
                let cleanText = item.cleanUserMessageText
                let bubble = AgentImageMessage(text: text, pasteRanges: item.pasteRanges, linkSentFiles: sent, messageID: item.id, load: loadImage,
                                               loadOriginal: loadOriginalImage, loadVideo: loadVideo)
                    .environment(\.agentAnnotationMessageID, item.id)
                let userRow = HStack {
                    Spacer(minLength: 40)
                    VStack(alignment: .trailing, spacing: 2) {
                        if sent {
                            #if os(iOS)
                            bubble.contentShape(Rectangle())
                                .contextMenu {
                                    AgentMessageActions(text: cleanText, startRevision: startRevision)
                                }
                            #else
                            let selected = isSelected
                            let toggle = { selectedMessageID = selected ? nil : item.id }
                            // Keep preview links, media buttons and text selection inside the bubble interactive.
                            bubble
                                .chatActionTrigger(item.id, active: $selectedMessageID)
                                .focusable()
                                .onKeyPress(.return) { toggle(); return .handled }
                                .onKeyPress(.space) { toggle(); return .handled }
                            if selected {
                                AgentMessageActions(text: cleanText, startRevision: startRevision)
                            }
                            #endif
                        } else {
                            bubble
                        }
                        if let guideStatus { Text(guideStatus).font(.caption2).foregroundStyle(Theme.nexAgentMuted) }
                        if item.queued { Text("排队中").font(.caption2).foregroundStyle(Theme.nexAgentMuted) }
                    }
                }
                if let recalledMemory {
                    VStack(alignment: .leading, spacing: 10) {
                        userRow
                        AgentRecalledMemoryStrip(memory: recalledMemory)
                    }
                } else {
                    userRow
                }
            }
        case .assistant(let item):
            if let teamCard = CliTeamCard.parse(item.text) {
                AgentTeamMessageCard(card: teamCard, onSelectSession: onSelectSession)
                if let footer { footer }
            } else {
                AgentReplyText(
                    item: item, load: loadImage, loadOriginal: loadOriginalImage, loadVideo: loadVideo,
                    translate: translate, persistedVerdict: persistedVerdict, autoTranslate: autoTranslate,
                    unsettledReply: unsettledReply, streamingReply: streamingReply, actions: actions,
                    branching: branching, branch: branch, footer: footer
                )
                    .environment(\.agentAnnotationMessageID, item.id)
                    .id(translationVersion)
            }
        case .activity: EmptyView()
        case .notice(_, let level, let text):
            if level == .error {
                FailureNotice(text: text).frame(maxWidth: .infinity)
            } else {
                Text(text).font(.caption).foregroundStyle(Theme.nexAgentMuted).frame(maxWidth: .infinity, alignment: .center)
            }
        }
    }
}

/// Compact, lightweight mid-turn guidance echo card (`guide:<id>`) matching the NexAgent surface language.
private struct AgentGuideMessageCard: View {
    let item: CliItem
    let status: String?
    let loadImage: (String) async throws -> Data
    var loadOriginalImage: ((String) async throws -> (data: Data, contentType: String?))? = nil
    var loadVideo: ((String, String) async throws -> (url: URL, contentType: String?))? = nil

    private var isFailed: Bool { status == "发送失败" }

    private var accentColor: Color {
        if isFailed { return Theme.danger }
        return Theme.nexAgentAccent
    }

    private var statusColor: Color {
        if isFailed { return Theme.danger }
        return Theme.nexAgentMuted
    }

    private var borderColor: Color {
        if isFailed { return Theme.danger.opacity(0.32) }
        return Theme.nexAgentBorderStrong
    }

    private var symbol: String {
        if isFailed { return "exclamationmark.triangle.fill" }
        return "arrow.turn.down.right"
    }

    var body: some View {
        let text = item.userMessageText
        let shape = RoundedRectangle(cornerRadius: 12, style: .continuous)
        HStack(spacing: 0) {
            Spacer(minLength: 40)
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 6) {
                    HStack(spacing: 4) {
                        Image(systemName: symbol)
                            .font(.system(size: 10, weight: .semibold))
                        Text("引导")
                            .font(Theme.font(11, weight: .semibold))
                    }
                    .foregroundStyle(accentColor)
                    .padding(.horizontal, 7)
                    .padding(.vertical, 2)
                    .background(accentColor.opacity(0.12), in: Capsule())

                    if let status, !status.isEmpty {
                        Text(status)
                            .font(Theme.font(11, weight: .medium))
                            .foregroundStyle(statusColor)
                            .lineLimit(1)
                    }
                }

                if !text.isEmpty {
                    AgentImageMessage(
                        text: text,
                        pasteRanges: item.pasteRanges,
                        linkSentFiles: false,
                        messageID: item.id,
                        embedded: true,
                        load: loadImage,
                        loadOriginal: loadOriginalImage,
                        loadVideo: loadVideo
                    )
                    .environment(\.agentAnnotationMessageID, item.id)
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 8)
            .background(Theme.nexAgentSurface, in: shape)
            .overlay(shape.strokeBorder(borderColor, lineWidth: 1))
            .contextMenu {
                Button("复制", systemImage: "doc.on.doc") { copyAgentText(item.cleanUserMessageText) }
            }
            #if os(macOS)
            .frame(maxWidth: 460, alignment: .trailing)
            #endif
        }
    }
}

private struct AgentRecalledMemoryStrip: View {
    let memory: CliRecalledMemoryContext
    @State private var open = false
    @State private var showRaw = false

    private var triggerText: String {
        let count = memory.items.count
        let scope = memory.project.map { " · \($0)" } ?? ""
        if memory.mode == .index {
            return "项目记忆摘要 · \(count) 条\(scope)"
        }
        return "已召回 \(count) 条记忆\(scope)"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Button {
                withAnimation(.snappy(duration: 0.2)) { open.toggle() }
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "sparkles")
                        .font(.system(size: 12, weight: .medium))
                    Text(triggerText)
                        .font(Theme.font(12.5, weight: .medium))
                        .lineLimit(1)
                    #if os(macOS)
                    if memory.items.count == 1, !open, let first = memory.items.first {
                        Text("· \(first.title)")
                            .font(Theme.font(12.5))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .lineLimit(1)
                            .truncationMode(.tail)
                    }
                    #endif
                    Image(systemName: "chevron.right")
                        .font(.system(size: 10.5, weight: .semibold))
                        .rotationEffect(.degrees(open ? 90 : 0))
                        .opacity(0.7)
                }
                .foregroundStyle(open ? Theme.nexAgentInk : Theme.nexAgentMuted)
                .padding(.horizontal, 8)
                .padding(.vertical, 5)
                .background(
                    open ? Theme.nexAgentInset.opacity(0.65) : Color.clear,
                    in: RoundedRectangle(cornerRadius: 8, style: .continuous)
                )
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)

            if open {
                VStack(alignment: .leading, spacing: 0) {
                    headerBar
                    Divider().overlay(Theme.nexAgentBorder)
                    if showRaw {
                        ScrollView(.vertical) {
                            Text(memory.raw)
                                .font(.system(size: 11.5, design: .monospaced))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .textSelection(.enabled)
                                .padding(12)
                        }
                        .frame(maxHeight: 240)
                        .background(Theme.nexAgentInset.opacity(0.4))
                    } else {
                        VStack(alignment: .leading, spacing: 0) {
                            ForEach(Array(memory.items.enumerated()), id: \.offset) { index, item in
                                if index > 0 {
                                    Divider().overlay(Theme.nexAgentBorder)
                                }
                                AgentRecalledMemoryRow(item: item)
                            }
                        }
                    }
                }
                .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                        .strokeBorder(Theme.nexAgentBorder, lineWidth: 1)
                )
                .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var headerBar: some View {
        HStack(spacing: 7) {
            Image(systemName: "sparkles")
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(Theme.nexAgentMuted)
            Text(memory.heading)
                .font(Theme.font(12.5, weight: .semibold))
                .foregroundStyle(Theme.nexAgentInk)
            if let project = memory.project {
                Text(project)
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(Theme.nexAgentMuted)
                    .padding(.horizontal, 6)
                    .padding(.vertical, 2)
                    .background(Theme.nexAgentInk.opacity(0.07), in: RoundedRectangle(cornerRadius: 5, style: .continuous))
                    .lineLimit(1)
            }
            Spacer(minLength: 4)
            Button {
                showRaw.toggle()
            } label: {
                HStack(spacing: 4) {
                    Image(systemName: "chevron.left.forwardslash.chevron.right")
                        .font(.system(size: 10.5, weight: .medium))
                    Text(showRaw ? "结构化" : "原文")
                        .font(Theme.font(11.5, weight: .medium))
                }
                .foregroundStyle(showRaw ? Theme.nexAgentInk : Theme.nexAgentMuted)
                .padding(.horizontal, 7)
                .padding(.vertical, 3)
                .background(
                    showRaw ? Theme.nexAgentInset : Color.clear,
                    in: RoundedRectangle(cornerRadius: 6, style: .continuous)
                )
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 9)
        .background(Theme.nexAgentInset.opacity(0.42))
    }
}

private struct AgentRecalledMemoryRow: View {
    let item: CliRecalledMemoryItem
    @State private var copied = false

    private var badgeText: String {
        if let slug = item.kbSlug, !slug.isEmpty {
            return "知识库 · \(slug)"
        }
        return item.kindLabel
    }

    private var badgeForeground: Color {
        switch item.kind {
        case .decision: Theme.nexAgentCache
        case .rule: Theme.nexAgentWarn
        case .lesson: Theme.nexAgentDanger
        case .kb: Theme.nexAgentTPS
        case .fact, .observation: Theme.nexAgentMuted
        }
    }

    private var badgeBackground: Color {
        switch item.kind {
        case .decision: Theme.nexAgentCache.opacity(0.13)
        case .rule: Theme.nexAgentWarn.opacity(0.14)
        case .lesson: Theme.nexAgentDanger.opacity(0.12)
        case .kb: Theme.nexAgentTPS.opacity(0.13)
        case .fact, .observation: Theme.nexAgentInk.opacity(0.07)
        }
    }

    var body: some View {
        HStack(alignment: .top, spacing: 8) {
            VStack(alignment: .leading, spacing: 4) {
                Text(badgeText)
                    .font(Theme.font(11, weight: .semibold))
                    .foregroundStyle(badgeForeground)
                    .padding(.horizontal, 6.5)
                    .padding(.vertical, 2)
                    .background(badgeBackground, in: RoundedRectangle(cornerRadius: 5, style: .continuous))
                Text(item.title)
                    .font(Theme.font(13.5, weight: .medium))
                    .foregroundStyle(Theme.nexAgentInk)
                    .fixedSize(horizontal: false, vertical: true)
                    .textSelection(.enabled)
                if !item.snippet.isEmpty {
                    Text(item.snippet)
                        .font(Theme.font(12.5))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .fixedSize(horizontal: false, vertical: true)
                        .textSelection(.enabled)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)

            Button {
                let text = item.snippet.isEmpty ? item.title : "\(item.title)：\(item.snippet)"
                copyAgentText(text)
                copied = true
            } label: {
                Image(systemName: copied ? "checkmark" : "doc.on.doc")
                    .font(.system(size: 12, weight: .medium))
                    .foregroundStyle(copied ? Theme.success : Theme.nexAgentMuted)
                    .frame(width: 26, height: 26)
                    .contentShape(Rectangle()).hitSlop()
            }
            .buttonStyle(.plain)
            .help(copied ? "已复制" : "复制该条记忆")
            .accessibilityLabel(copied ? "已复制" : "复制该条记忆")
            .task(id: copied) {
                guard copied else { return }
                try? await Task.sleep(for: .milliseconds(1200))
                if !Task.isCancelled { copied = false }
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
    }
}

private struct AgentReplyText: View {
    let item: CliItem
    let load: (String) async throws -> Data
    var loadOriginal: ((String) async throws -> (data: Data, contentType: String?))? = nil
    var loadVideo: ((String, String) async throws -> (url: URL, contentType: String?))? = nil
    var translate: (@MainActor (CliItem, AgentTranslateTrigger) async throws -> CliTranslationResponse)?
    var persistedVerdict: CliTranslationVerdict? = nil
    var autoTranslate = false
    var unsettledReply = false
    var streamingReply = false
    var actions = true
    var branching = false
    var branch: ((String) -> Void)?
    var footer: AgentTurnFooter? = nil
    @Environment(\.scenePhase) private var scenePhase
    @State private var responseSource = ""
    @State private var response: CliTranslationResponse?
    @State private var originalSource = ""
    @State private var statusSource = ""
    @State private var status: TranslationStatus = .idle
    @State private var manualSource = ""
    @State private var manualAttempt = 0
    @State private var completedManualAttempt = 0
    @State private var copied = false

    private enum TranslationMode: Equatable { case none, auto, debounce, manual }
    private enum TranslationStatus: Equatable { case idle, working, failed, empty }
    private struct Request: Equatable {
        let source: String
        let mode: TranslationMode
        let attempt: Int

        static func == (lhs: Self, rhs: Self) -> Bool {
            lhs.mode == rhs.mode && lhs.attempt == rhs.attempt && lhs.source.utf8.elementsEqual(rhs.source.utf8)
        }
    }

    private var currentResponse: CliTranslationResponse? {
        translate != nil && responseSource.utf8.elementsEqual(item.text.utf8) ? response : nil
    }
    private var translation: String? {
        guard let text = currentResponse?.translation, !text.isEmpty, text != item.text else { return nil }
        return text
    }
    private var showingOriginal: Bool { originalSource == item.text }
    private var currentStatus: TranslationStatus { translate != nil && statusSource == item.text ? status : .idle }
    private var currentManualAttempt: Int { manualSource.utf8.elementsEqual(item.text.utf8) ? manualAttempt : 0 }
    private var displayedText: String { showingOriginal ? item.text : translation ?? item.text }
    private var resolvedOfferManual: Bool {
        if let outcome = currentResponse {
            if outcome.decision == "skip" { return false }
            if outcome.decision == "translate" { return outcome.offerManual == true }
            if outcome.offerManual == false { return false }
            return CliTranscript.canOfferManualTranslation(item.text)
        }
        guard !autoTranslate else { return false }
        if persistedVerdict?.skipsAutomaticTranslation(of: item.text, now: Int(Date().timeIntervalSince1970 * 1000)) == true { return false }
        return CliTranscript.canOfferManualTranslation(item.text)
    }
    private var taskMode: TranslationMode {
        guard translate != nil, scenePhase != .background else { return .none }
        if currentManualAttempt > 0 { return .manual }
        if autoTranslate { return .auto }
        return unsettledReply ? .debounce : .none
    }
    private var taskRequest: Request? {
        taskMode == .none ? nil : Request(source: item.text, mode: taskMode, attempt: currentManualAttempt)
    }

    private func triggerManual() {
        manualSource = item.text
        manualAttempt += 1
    }

    @ViewBuilder
    private var translationControl: some View {
        if translation != nil {
            Button {
                originalSource = showingOriginal ? "" : item.text
            } label: {
                AgentReplyActionLabel(title: showingOriginal ? "查看中文" : "查看原文", symbol: "globe")
            }
        } else if currentStatus == .working {
            AgentReplyActionLabel(title: "正在翻译…", busy: true)
        } else if currentStatus == .empty {
            AgentReplyActionLabel(title: "无需翻译")
        } else {
            Button(action: triggerManual) {
                AgentReplyActionLabel(title: currentStatus == .failed ? "重试翻译" : "翻译成中文", symbol: "globe")
            }
        }
    }

    @ViewBuilder
    private var conclusionActions: some View {
        Button {
            copyAgentText(displayedText)
            copied = true
            Task {
                try? await Task.sleep(for: .milliseconds(1500))
                copied = false
            }
        } label: {
            AgentReplyActionLabel(title: copied ? "已复制" : "复制", symbol: copied ? "checkmark" : "doc.on.doc")
                .foregroundStyle(copied ? Theme.nexAgentAccent : Theme.nexAgentMuted)
        }
        .help(copied ? "已复制" : "复制").accessibilityLabel("复制")
        if let branch {
            Button { branch(item.id) } label: {
                AgentReplyActionLabel(title: branching ? "分支中…" : "分支", symbol: "arrow.triangle.branch", busy: branching)
            }
            .disabled(branching)
            .help("分支到新会话").accessibilityLabel("分支到新会话")
        }
    }

    var body: some View {
        let showTranslation = translation != nil || currentStatus != .idle || (translate != nil && resolvedOfferManual)
        VStack(alignment: .leading, spacing: 4) {
            AgentImageMessage(
                text: displayedText, markdown: true, streaming: streamingReply, messageID: item.id,
                load: load, loadOriginal: loadOriginal, loadVideo: loadVideo
            )
            .frame(maxWidth: .infinity, alignment: .leading)
            if let pages = footer?.pages, !pages.isEmpty { AgentPageCards(paths: pages) }
            if actions || showTranslation || footer?.open != nil || footer?.duration != nil {
                OutlineFlow(spacing: 8) {
                    if showTranslation { translationControl }
                    if actions { conclusionActions }
                    if let footer { footer.durationLink }
                }
                .chatPress()
                .foregroundStyle(Theme.nexAgentMuted)
                .padding(.top, 3)
            }
        }
        .task(id: taskRequest) {
            if let request = taskRequest { await refreshTranslation(request) }
        }
    }

    private func refreshTranslation(_ request: Request) async {
        guard let translate else { return }
        let manual = request.mode == .manual
        let trigger: AgentTranslateTrigger = manual ? .manual : request.mode == .debounce ? .settled : .auto
        var retryAt: Int?
        if manual {
            guard request.attempt != completedManualAttempt else { return }
            statusSource = request.source
            status = .working
        } else {
            guard CliTranscript.hasEnglishCandidate(request.source) else { return }
            let now = Int(Date().timeIntervalSince1970 * 1000)
            if let tag = persistedVerdict, tag.skipsAutomaticTranslation(of: request.source, now: now) {
                response = nil
                guard let due = tag.retryAt else { return }
                retryAt = due
            } else if request.mode == .debounce {
                do { try await Task.sleep(for: .milliseconds(1500)) } catch { return }
            }
        }
        while !Task.isCancelled {
            if let due = retryAt {
                // Clock skew or an already-expired server deadline must not turn into a hot loop.
                let remaining = max(0, due) - Int(Date().timeIntervalSince1970 * 1000)
                let wait = remaining > 0 ? min(max(remaining, 1_000), 3_600_000) : 60_000
                do { try await Task.sleep(for: .milliseconds(wait)) } catch { return }
            }
            do {
                let outcome = try await translate(item, trigger)
                guard !Task.isCancelled else { return }
                responseSource = request.source
                response = outcome
                if manual {
                    completedManualAttempt = request.attempt
                    status = translation == nil ? .empty : .idle
                    return
                }
                guard let due = outcome.retryAt else { return }
                retryAt = due
            } catch {
                guard !Task.isCancelled else { return }
                if manual {
                    completedManualAttempt = request.attempt
                    status = .failed
                } else if retryAt != nil {
                    response = nil
                }
                return
            }
        }
    }
}

private enum AgentToolKind {
    case shell, read, edit, search, mcp, message, think, other

    static func classify(_ name: String) -> Self {
        let lower = name.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if lower == "agentmessage" || lower == "agent_message" { return .message }
        if lower.hasPrefix("mcp__") || lower.hasPrefix("mcp.") || lower.contains("mcp_") || lower.hasPrefix("connector.") { return .mcp }
        if lower.contains("bash") || lower.contains("shell") || lower.contains("exec") || lower.contains("terminal") || lower.contains("command") { return .shell }
        if lower.contains("edit") || lower.contains("write") || lower.contains("patch") || lower.contains("replace") || lower.contains("create") { return .edit }
        if lower.contains("read") || lower.contains("view") || lower.contains("cat") || lower == "ls" || lower.contains("list") || lower == "glob" { return .read }
        if lower.contains("grep") || lower.contains("search") || lower.contains("find") || lower.contains("web") || lower.contains("fetch") || lower.contains("ripgrep") { return .search }
        return .other
    }

    var stepLabel: String {
        switch self {
        case .shell: "运行"
        case .read: "读取"
        case .edit: "编辑"
        case .search: "搜索"
        case .message: "消息"
        case .think: "思考"
        case .mcp, .other: ""
        }
    }

    var isMonoChip: Bool {
        switch self {
        case .shell, .read, .edit, .search: true
        case .mcp, .message, .think, .other: false
        }
    }

    var symbol: String {
        switch self {
        case .shell: "terminal"
        case .read: "doc.text"
        case .edit: "pencil.line"
        case .search: "magnifyingglass"
        case .mcp: "powerplug"
        case .message: "bubble.left"
        case .think: "brain"
        case .other: "wrench"
        }
    }

    var liveLabel: String {
        switch self {
        case .shell: "正在运行命令"
        case .read: "正在读取文件"
        case .edit: "正在修改文件"
        case .search: "正在搜索内容"
        case .mcp: "正在调用外部工具"
        case .message: "正在处理协作者消息"
        case .think: "正在思考"
        case .other: "正在执行工具"
        }
    }

    var requestVerb: String {
        switch self {
        case .shell: "请求执行"
        case .edit: "修改文件"
        case .read: "读取文件"
        case .mcp: "调用外部工具"
        default: "请求操作"
        }
    }

    var cardHeader: String {
        switch self {
        case .shell: "Shell"
        case .read: "Read"
        case .edit: "Edit"
        case .search: "Search"
        case .mcp: "MCP"
        case .message: "协作者消息"
        case .think: "Thinking"
        case .other: "Tool"
        }
    }
}

#if os(iOS)
/// Shared by the read-only peek and execution log. The enclosing page owns scrolling.
struct AgentReadingBlock: View {
    let title: String
    let text: String
    var lines = 6
    var compact = false
    var code = false
    var isError = false
    var time: String? = nil
    var onExpand: (() -> Void)? = nil

    @State private var expanded = false
    @State private var wraps = false
    @State private var copied = false
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        // Bound layout work on every stream update, including very long unbroken lines.
        let prefix = text.prefix(compact ? 360 : 1024)
        let clipped = prefix.endIndex != text.endIndex
        let content = rendered(expanded || !clipped ? text : String(prefix) + "…")
        VStack(alignment: .leading, spacing: compact ? 4 : 0) {
            HStack(spacing: 6) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(verbatim: title)
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(isError ? Theme.danger : Theme.nexAgentInk)
                        .fixedSize(horizontal: false, vertical: true)
                    if let time {
                        Text(time).font(.caption).monospacedDigit().foregroundStyle(Theme.nexAgentMuted)
                    }
                }
                Spacer(minLength: 0)
                if !compact {
                    if expanded || clipped || wraps {
                        Button {
                            expanded.toggle()
                            if expanded { onExpand?() }
                        } label: {
                            HStack(spacing: 4) {
                                if !typeSize.isAccessibilitySize { Text(expanded ? "收起" : "展开") }
                                Image(systemName: expanded ? "chevron.up" : "chevron.down")
                            }
                            .font(.footnote.weight(.medium))
                            .frame(minWidth: 44, minHeight: 44)
                            .contentShape(Rectangle())
                        }
                        .accessibilityLabel((expanded ? "收起" : "展开") + title)
                    }
                    Button {
                        copyAgentText(text)
                        copied = true
                    } label: {
                        Image(systemName: copied ? "checkmark" : "doc.on.doc")
                            .font(.subheadline)
                            .foregroundStyle(copied ? Theme.success : Theme.nexAgentMuted)
                            .frame(minWidth: 44, minHeight: 44)
                            .contentShape(Rectangle())
                    }
                    .accessibilityLabel(copied ? "已复制" : "复制全文，" + title)
                    .task(id: copied) {
                        guard copied else { return }
                        try? await Task.sleep(for: .milliseconds(1500))
                        if !Task.isCancelled { copied = false }
                    }
                }
            }
            .buttonStyle(.plain)
            .foregroundStyle(Theme.nexAgentMuted)

            content
                .lineLimit(expanded ? nil : lines)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background {
                    if !compact && !expanded && !clipped {
                        // Measure at most one extra line. This catches soft wrapping at
                        // the actual width and font size without a full hidden log.
                        GeometryReader { bounds in
                            let height = bounds.size.height
                            content.lineLimit(lines + 1)
                                .fixedSize(horizontal: false, vertical: true)
                                .hidden()
                                .onGeometryChange(for: Bool.self) { $0.size.height > height + 0.5 } action: {
                                    wraps = $0
                                }
                        }
                    }
                }
                .lineSpacing(code ? 2 : 4)
                .foregroundStyle(isError ? Theme.danger : Theme.nexAgentInk)
                .textSelection(.enabled)
        }
    }

    private func rendered(_ source: String) -> Text {
        let mono = Font.system(.footnote, design: .monospaced)
        if code { return Text(verbatim: source).font(mono) }
        let font = compact ? Font.subheadline : .callout
        // Preserve literal line breaks, indentation and incomplete streamed fences.
        // Avoid mounting the full transcript's media, file or link handlers in a peek.
        let fence = "```"
        guard source.contains(fence) else { return Text(verbatim: source).font(font) }
        var result = AttributedString()
        for (index, piece) in source.components(separatedBy: fence).enumerated() {
            if index > 0 {
                var marker = AttributedString(fence)
                marker.font = mono
                marker.foregroundColor = Theme.nexAgentMuted
                result.append(marker)
            }
            var part = AttributedString(piece)
            part.font = index.isMultiple(of: 2) ? font : mono
            result.append(part)
        }
        return Text(result)
    }
}
#endif

/// Mounted only while the right-hand tab / phone page is visible. The model reads a
/// revisioned HTTP log; a classic Core's already-delivered records stay local instead.
struct AgentExecutionDetails: View {
    let model: CliAgentsModel
    let session: CliSession
    let target: CliAgentsModel.ExecutionTarget
    @State private var query = ""
    @State private var following = true
    @State private var olderAnchor: String?
    #if os(macOS)
    @Environment(\.controlActiveState) private var controlActiveState
    @FocusState private var searchFocused: Bool
    #endif

    private var legacy: [CliItem]? {
        let t = model.transcript(target.key)
        guard t.loaded, t.view == nil, t.epoch == target.epoch else { return nil }
        return CliTranscript.conversation(t.items, active: session.state == .running || session.state == .waiting)
            .first { $0.id == target.turnId }?.localDetails
    }

    var body: some View {
        let detail = model.executionDetail(target)
        let items = detail?.items ?? legacy ?? []
        let needle = query.trimmingCharacters(in: .whitespacesAndNewlines)
        let shown = items.filter { item in
            guard item.kind == .tool || (item.kind != .turn && !item.text.isEmpty) else { return false }
            return needle.isEmpty || [item.text, item.name, item.input, item.output ?? "", timestamp(item)].contains { $0.localizedCaseInsensitiveContains(needle) }
        }
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Image(systemName: "magnifyingglass").foregroundStyle(Theme.nexAgentMuted)
                TextField("搜索执行详情", text: $query).textFieldStyle(.plain)
                    #if os(macOS)
                    .focused($searchFocused)
                    .onReceive(NotificationCenter.default.publisher(for: .nexSessionFind)) { _ in
                        if controlActiveState == .key { searchFocused = true }
                    }
                    #endif
                if !query.isEmpty {
                    Button { query = "" } label: {
                        Image(systemName: "xmark.circle.fill")
                            #if os(iOS)
                            .frame(width: 44, height: 44).contentShape(Rectangle())
                            #endif
                    }
                        .buttonStyle(.plain).foregroundStyle(Theme.nexAgentMuted).accessibilityLabel("清空搜索")
                }
            }
            #if os(iOS)
            .font(.body).padding(.leading, 12).frame(minHeight: 46)
            #else
            .font(Theme.font(13)).padding(10)
            #endif
            .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 9))
            .padding(12)
            if let error = detail?.error {
                HStack {
                    Text(error).foregroundStyle(Theme.danger)
                    Button("重试") { model.retryDetails(target) }.disabled(detail?.loading == true)
                }.font(.caption).padding(.bottom, 8)
            }
            ScrollViewReader { proxy in
                GeometryReader { viewport in
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: 14) {
                            if detail?.more == true {
                                Button {
                                    following = false
                                    olderAnchor = shown.first?.id
                                    model.loadOlderDetails(target)
                                } label: {
                                    Text("加载更早的记录")
                                        #if os(iOS)
                                        .font(.subheadline)
                                        .frame(maxWidth: .infinity, minHeight: 44).contentShape(Rectangle())
                                        #endif
                                }
                                .buttonStyle(.plain).font(.caption).foregroundStyle(Theme.nexAgentAccent)
                                .frame(maxWidth: .infinity).disabled(detail?.loading == true)
                            }
                            if shown.isEmpty && detail?.error == nil {
                                if detail?.loading == true {
                                    ProgressView().controlSize(.small).frame(maxWidth: .infinity)
                                } else {
                                    Text(needle.isEmpty ? "暂无执行记录" : "没有匹配的记录")
                                        .font(.caption).foregroundStyle(Theme.nexAgentMuted).frame(maxWidth: .infinity)
                                }
                            }
                            ForEach(shown) { item in
                                record(item).id(item.id)
                            }
                            Color.clear.frame(height: 1).id("execution-bottom")
                        }
                        .padding(.horizontal, 14).padding(.vertical, 10)
                        .background(GeometryReader { geo in
                            Color.clear.onChange(of: geo.frame(in: .named("execution-log"))) { old, frame in
                                // A growing row changes the content height, not the user's scroll intent.
                                guard needle.isEmpty, olderAnchor == nil else { return }
                                #if os(iOS)
                                if frame.maxY <= viewport.size.height + 24 {
                                    following = true
                                    return
                                }
                                #endif
                                guard abs(frame.minY - old.minY) > 0.5 else { return }
                                following = frame.maxY <= viewport.size.height + 24
                            }
                        })
                    }
                    .coordinateSpace(name: "execution-log")
                    .modifier(InitialBottomScrollModifier())
                    #if os(iOS)
                    .scrollDismissesKeyboard(.interactively)
                    #endif
                    .onChange(of: detail?.revision) { _, _ in
                        if following && needle.isEmpty { proxy.scrollTo("execution-bottom", anchor: .bottom) }
                    }
                    .onChange(of: items.last) { _, _ in
                        if detail == nil && following && needle.isEmpty { proxy.scrollTo("execution-bottom", anchor: .bottom) }
                    }
                    .onChange(of: detail?.loading) { _, loading in
                        if loading != true, let anchor = olderAnchor {
                            olderAnchor = nil
                            if shown.contains(where: { $0.id == anchor }) { proxy.scrollTo(anchor, anchor: .top) }
                        }
                    }
                    .onChange(of: needle) { _, next in
                        if next.isEmpty && following { proxy.scrollTo("execution-bottom", anchor: .bottom) }
                        else if let first = shown.first { proxy.scrollTo(first.id, anchor: .top) }
                    }
                    .overlay(alignment: .bottomTrailing) {
                        if !following && needle.isEmpty && !shown.isEmpty {
                            Button {
                                following = true
                                proxy.scrollTo("execution-bottom", anchor: .bottom)
                            } label: {
                                Image(systemName: "arrow.down")
                                    #if os(iOS)
                                    .frame(width: 44, height: 44)
                                    #else
                                    .frame(width: 34, height: 34)
                                    #endif
                                    .background(Theme.nexAgentSurface, in: Circle())
                                    .overlay(Circle().strokeBorder(Theme.nexAgentBorderStrong))
                            }
                            .buttonStyle(.plain).padding(12).accessibilityLabel("回到最新记录")
                        }
                    }
                }
            }
        }
        .foregroundStyle(Theme.nexAgentInk)
        .background(Theme.nexAgentNav)
        .task(id: model.streamRevision) { model.openDetails(target) }
        .onDisappear { model.closeDetails(target) }
    }

    private func timestamp(_ item: CliItem) -> String {
        guard item.ts > 0 else { return "—" }
        return Date(timeIntervalSince1970: Double(item.ts) / 1000).formatted(
            .dateTime.hour(.twoDigits(amPM: .omitted)).minute(.twoDigits).second(.twoDigits)
        )
    }

    @ViewBuilder
    private func record(_ item: CliItem) -> some View {
        let time = timestamp(item)
        switch item.kind {
        case .tool:
            AgentToolRow(item: item, timeLabel: time, onExpand: { following = false }).equatable()
        #if os(iOS)
        default:
            let title = switch item.kind {
            case .user: "你"
            case .assistant: session.engine.label
            case .thinking: "思考"
            default: item.level == .error ? "错误" : "提示"
            }
            AgentReadingBlock(title: title, text: item.text, lines: item.kind == .thinking ? 1 : 6,
                              isError: item.level == .error, time: time, onExpand: { following = false })
        #else
        case .thinking:
            AgentThinkingRow(text: item.text, timeLabel: time)
        default:
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(time)
                    .font(.caption2)
                    .monospacedDigit()
                    .foregroundStyle(Theme.nexAgentMuted)
                Text(verbatim: item.text)
                    .font(Theme.font(13))
                    .lineSpacing(3)
                    .textSelection(.enabled)
                    .foregroundStyle(item.level == .error ? Theme.danger : Theme.nexAgentInk)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        #endif
        }
    }
}

#if os(macOS)
private struct AgentThinkingRow: View {
    let text: String
    let timeLabel: String
    @State private var expanded = false
    var body: some View {
        let preview = CliTranscript.toolSummary(text)
        VStack(alignment: .leading, spacing: 4) {
            Button { withAnimation(.easeOut(duration: 0.15)) { expanded.toggle() } } label: {
                HStack(spacing: 6) {
                    Image(systemName: "brain").font(.system(size: 11)).foregroundStyle(Theme.nexAgentMuted)
                    Text("思考").font(Theme.font(12, weight: .medium)).foregroundStyle(Theme.nexAgentInk)
                    Text(preview.isEmpty ? "思考过程" : preview)
                        .font(Theme.font(12)).foregroundStyle(Theme.nexAgentMuted).lineLimit(1)
                    Spacer(minLength: 4)
                    Text(timeLabel).font(.caption2).monospacedDigit().foregroundStyle(Theme.nexAgentMuted)
                    Image(systemName: "chevron.right").font(.system(size: 9, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentMuted.opacity(0.65))
                        .rotationEffect(.degrees(expanded ? 90 : 0))
                }
                .padding(.vertical, 3).contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            if expanded {
                Text(text).font(.caption).foregroundStyle(Theme.nexAgentMuted).textSelection(.enabled)
                    .padding(9)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.nexAgentBorder))
            }
        }
    }
}
#endif

private struct AgentToolRow: View, Equatable {
    let item: CliItem
    let timeLabel: String
    let onExpand: () -> Void
    @State private var open = false
    @Environment(\.agentOpenFile) private var openFile
    #if os(iOS)
    @Environment(\.dynamicTypeSize) private var typeSize
    #endif

    // The callback always pauses following in the same execution page. Keep unrelated
    // revisions from recomputing unchanged summaries and diffs in the lazy stack.
    nonisolated static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.item == rhs.item && lhs.timeLabel == rhs.timeLabel
    }

    private var kind: AgentToolKind { AgentToolKind.classify(item.name) }

    private func toggle() {
        #if os(iOS)
        open.toggle()
        if open { onExpand() }
        #else
        withAnimation(.easeOut(duration: 0.15)) { open.toggle() }
        #endif
    }

    /// A TodoWrite / update_plan call reads as its count, not as raw JSON (ported from `stepChip` in `ExecutionDetails.tsx`).
    private static func stepChip(_ line: String) -> String {
        guard line.range(of: #"^\{"(todos|plan)":\["#, options: .regularExpression) != nil else { return line }
        if let data = line.data(using: .utf8),
           let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
           let rows = (obj["todos"] ?? obj["plan"]) as? [Any] {
            return "\(rows.count) 项待办"
        }
        return "更新待办"
    }

    #if os(iOS)
    private func phoneHeading(_ title: String, summary: String?, diffs: CliToolDiffResult?) -> some View {
        let tint: Color = switch item.status {
        case .error: Theme.danger
        case .running: Theme.nexAgentInk
        case .ok: Theme.success
        }
        return Button(action: toggle) {
            HStack(spacing: 8) {
                Image(systemName: kind.symbol)
                    .font(.subheadline)
                    .foregroundStyle(item.status == .error ? Theme.danger : Theme.nexAgentMuted)
                    .frame(width: 22)
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 3) {
                    HStack(spacing: 6) {
                        Text(verbatim: title).font(.subheadline.weight(.semibold))
                            .lineLimit(typeSize.isAccessibilitySize ? 2 : 1)
                        Text(CliTranscript.toolStatusText(item.status))
                            .font(.caption.weight(.medium)).foregroundStyle(tint)
                            .layoutPriority(1)
                    }
                    if let summary, summary != title {
                        Text(verbatim: summary)
                            .font(kind.isMonoChip ? .system(.footnote, design: .monospaced) : .footnote)
                            .foregroundStyle(Theme.nexAgentMuted)
                            .lineLimit(1)
                            .truncationMode(kind == .edit || kind == .read ? .head : .tail)
                    }
                    if let diffs {
                        HStack(spacing: 5) {
                            Text("+\(diffs.files.reduce(0) { $0 + $1.added })").foregroundStyle(CodeBlockColors.add)
                            Text("−\(diffs.files.reduce(0) { $0 + $1.removed })").foregroundStyle(CodeBlockColors.del)
                        }
                        .font(.system(.caption, design: .monospaced))
                    }
                    if typeSize.isAccessibilitySize { phoneTime }
                }
                Spacer(minLength: 0)
                if !typeSize.isAccessibilitySize { phoneTime }
                Image(systemName: open ? "chevron.down" : "chevron.right")
                    .font(.caption.weight(.semibold)).foregroundStyle(Theme.nexAgentMuted)
                    .accessibilityHidden(true)
            }
            .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityValue(open ? "已展开" : "已收起")
    }

    private var phoneTime: some View {
        Text(timeLabel).font(.caption).monospacedDigit().foregroundStyle(Theme.nexAgentMuted)
    }

    private func fileButton(_ ref: CliFileRef, action: AgentOpenFileAction) -> some View {
        Button { action.open(ref) } label: {
            HStack(spacing: 6) {
                Text(verbatim: ref.path).font(.system(.footnote, design: .monospaced))
                    .lineLimit(open ? nil : 1).truncationMode(.head)
                    .multilineTextAlignment(.leading)
                Image(systemName: "arrow.up.right").font(.caption)
            }
            .foregroundStyle(Theme.nexAgentInk)
            .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("打开 \(ref.path)")
        .contextMenu {
            Button("复制链接", systemImage: "link") { copyAgentText(ref.path) }
        }
    }
    #else
    private var chevron: some View {
        Image(systemName: "chevron.right").font(.system(size: 9, weight: .semibold))
            .foregroundStyle(Theme.nexAgentMuted.opacity(0.65))
            .rotationEffect(.degrees(open ? 90 : 0))
    }

    @ViewBuilder
    private var leadingMark: some View {
        if item.status == .running {
            ProgressView()
                .controlSize(.mini)
                .frame(width: 13, height: 13)
        } else {
            Image(systemName: kind.symbol)
                .font(.system(size: 11))
                .foregroundStyle(item.status == .error ? Theme.danger : Theme.nexAgentMuted)
                .frame(width: 13)
        }
    }

    @ViewBuilder
    private func trailingMeta(diffs: CliToolDiffResult?) -> some View {
        if let diffs {
            let added = diffs.files.reduce(0) { $0 + $1.added }
            let removed = diffs.files.reduce(0) { $0 + $1.removed }
            HStack(spacing: 4) {
                Text("+\(added)").foregroundStyle(CodeBlockColors.add)
                if removed > 0 {
                    Text("−\(removed)").foregroundStyle(CodeBlockColors.del)
                }
            }
            .font(.system(size: 11, design: .monospaced))
            .monospacedDigit()
            .fixedSize()
        }
        if item.status == .error {
            Text("失败").font(.caption2).foregroundStyle(Theme.danger).fixedSize()
        } else if item.status == .running {
            Text("运行中").font(.caption2).foregroundStyle(Theme.nexAgentAccent).fixedSize()
        }
        Text(timeLabel)
            .font(.caption2)
            .monospacedDigit()
            .foregroundStyle(Theme.nexAgentMuted)
            .fixedSize()
        chevron
    }
    #endif

    var body: some View {
        let isMessage = kind == .message
        let trimmedInput = item.input.trimmingCharacters(in: .whitespacesAndNewlines)
        let sender = trimmedInput.isEmpty ? "协作者" : trimmedInput
        let backgroundTitle = isMessage ? nil : CliTranscript.backgroundTaskTitle(item)
        let rawLine: String = {
            if isMessage {
                let preview = CliTranscript.toolSummary(item.output ?? "")
                return preview.isEmpty ? sender : "\(sender) · \(preview)"
            }
            if let backgroundTitle { return backgroundTitle }
            let s = CliTranscript.toolSummary(trimmedInput)
            return s.isEmpty ? item.name : s
        }()
        let chipText = Self.stepChip(rawLine)
        let actionLabel = kind.stepLabel.isEmpty ? item.name : kind.stepLabel
        let diffs = kind == .edit ? CliToolEdits.toolDiffs(edits: item.edits, output: item.output) : nil
        // a read or edit names its file: the path opens the file viewer, the rest of the row toggles
        let lineFile = isMessage || backgroundTitle != nil || openFile == nil ? nil : AgentFileTools.file(tool: item.name, input: item.input)
        let inputFiles = !open || isMessage || openFile == nil ? nil : AgentFileTools.files(tool: item.name, input: item.input)

        #if os(iOS)
        VStack(alignment: .leading, spacing: 0) {
            phoneHeading(actionLabel, summary: lineFile == nil ? chipText : nil, diffs: diffs)
            if let lineFile, let openFile, inputFiles == nil {
                fileButton(lineFile, action: openFile)
            }
            if open {
                VStack(alignment: .leading, spacing: 6) {
                    if !isMessage {
                        Text(verbatim: item.name)
                            .font(.footnote.weight(.medium)).foregroundStyle(Theme.nexAgentMuted)
                            .textSelection(.enabled)
                        if let inputFiles, let openFile {
                            ForEach(Array(inputFiles.enumerated()), id: \.offset) { _, ref in
                                fileButton(ref, action: openFile)
                            }
                        } else if !trimmedInput.isEmpty, trimmedInput != lineFile?.path {
                            AgentReadingBlock(title: kind == .shell ? "命令" : "输入",
                                              text: item.input, lines: 4, code: true, onExpand: onExpand)
                        }
                        if let diffs {
                            ForEach(Array(diffs.files.enumerated()), id: \.offset) { index, file in
                                DiffBlockView(
                                    file: file,
                                    note: diffs.clipped && index == diffs.files.count - 1 ? "内容较长，只显示了前一部分" : nil
                                )
                            }
                        }
                    }
                    if let output = item.output, !output.isEmpty, !(diffs != nil && TextDiff.looksLikePatch(output)) {
                        AgentReadingBlock(title: isMessage ? "来自 \(sender)" : "输出", text: output,
                                          code: !isMessage, isError: item.status == .error, onExpand: onExpand)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(12)
                .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                .padding(.top, 4)
            }
        }
        #else
        VStack(alignment: .leading, spacing: 4) {
            if let lineFile, let openFile {
                HStack(spacing: 6) {
                    Button(action: toggle) {
                        HStack(spacing: 6) {
                            leadingMark
                            if !actionLabel.isEmpty {
                                Text(actionLabel)
                                    .font(Theme.font(12, weight: .medium))
                                    .foregroundStyle(Theme.nexAgentInk)
                                    .fixedSize()
                            }
                        }
                        .padding(.vertical, 3)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)

                    Button { openFile.open(lineFile) } label: {
                        Text(chipText)
                            .font(.system(size: 11.5, design: .monospaced))
                            .foregroundStyle(Theme.nexAgentAccent)
                            .lineLimit(1)
                            .truncationMode(.head)
                            .padding(.vertical, 3)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .help("打开 \(lineFile.path)")
                    .accessibilityLabel("打开 \(lineFile.path)")
                    #if os(macOS)
                    .contextMenu {
                        Button {
                            NSPasteboard.general.clearContents()
                            NSPasteboard.general.setString(lineFile.path, forType: .string)
                        } label: {
                            Label("复制链接", systemImage: "link")
                        }
                    }
                    #endif

                    Button(action: toggle) {
                        HStack(spacing: 6) {
                            Spacer(minLength: 4)
                            trailingMeta(diffs: diffs)
                        }
                        .padding(.vertical, 3)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(open ? "收起详情" : "展开详情")
                }
            } else {
                Button(action: toggle) {
                    HStack(spacing: 6) {
                        leadingMark
                        if !actionLabel.isEmpty {
                            Text(actionLabel)
                                .font(Theme.font(12, weight: .medium))
                                .foregroundStyle(Theme.nexAgentInk)
                                .fixedSize()
                        }
                        Text(chipText)
                            .font(kind.isMonoChip ? .system(size: 11.5, design: .monospaced) : Theme.font(12))
                            .foregroundStyle(open ? Theme.nexAgentInk : Theme.nexAgentMuted)
                            .lineLimit(1)
                            .truncationMode(kind == .read || kind == .edit ? .head : .tail)
                        Spacer(minLength: 4)
                        trailingMeta(diffs: diffs)
                    }
                    .padding(.vertical, 3)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }

            if open {
                VStack(alignment: .leading, spacing: 0) {
                    Text(isMessage ? "来自 \(sender)" : item.name)
                        .font(Theme.font(11, weight: .medium))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .padding(.horizontal, 10)
                        .padding(.vertical, 5)
                    Divider().overlay(Theme.nexAgentBorder)
                    if isMessage {
                        if let output = item.output, !output.isEmpty {
                            Text(output).font(Theme.font(12.5)).foregroundStyle(Theme.nexAgentInk)
                                .textSelection(.enabled)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(.horizontal, 10).padding(.vertical, 8)
                        }
                    } else {
                        VStack(alignment: .leading, spacing: 6) {
                            if !trimmedInput.isEmpty {
                                Text(kind == .shell ? "命令" : "输入").font(.caption2).foregroundStyle(Theme.nexAgentMuted)
                                    .padding(.horizontal, 10).padding(.top, 6)
                            }
                            if let inputFiles, let openFile {
                                // a Codex patch lists every changed path, one per line
                                VStack(alignment: .leading, spacing: 3) {
                                    ForEach(Array(inputFiles.enumerated()), id: \.offset) { _, ref in
                                        Button { openFile.open(ref) } label: {
                                            Text(verbatim: ref.path).font(.system(size: 12, design: .monospaced))
                                                .foregroundStyle(Theme.nexAgentAccent)
                                                .multilineTextAlignment(.leading)
                                        }
                                        .buttonStyle(.plain)
                                        .help("打开 \(ref.path)")
                                        #if os(macOS)
                                        .contextMenu {
                                            Button {
                                                NSPasteboard.general.clearContents()
                                                NSPasteboard.general.setString(ref.path, forType: .string)
                                            } label: {
                                                Label("复制链接", systemImage: "link")
                                            }
                                        }
                                        #endif
                                    }
                                }
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(.horizontal, 10).padding(.bottom, 4)
                            } else if !trimmedInput.isEmpty {
                                ToolCodeBlock(text: kind == .shell ? "$ " + trimmedInput : trimmedInput)
                                    .foregroundStyle(Theme.nexAgentInk)
                            }
                            if let diffs {
                                VStack(alignment: .leading, spacing: 8) {
                                    ForEach(Array(diffs.files.enumerated()), id: \.offset) { index, file in
                                        DiffBlockView(
                                            file: file,
                                            note: diffs.clipped && index == diffs.files.count - 1 ? "内容较长，只显示了前一部分" : nil
                                        )
                                    }
                                }
                                .padding(.horizontal, 8)
                                .padding(.vertical, 4)
                            }
                            if let output = item.output, !output.isEmpty, !(diffs != nil && TextDiff.looksLikePatch(output)) {
                                Text("输出").font(.caption2).foregroundStyle(Theme.nexAgentMuted).padding(.horizontal, 10)
                                ToolCodeBlock(text: output)
                                    .foregroundStyle(Theme.nexAgentMuted)
                            }
                        }
                        Divider().overlay(Theme.nexAgentBorder)
                        HStack(spacing: 4) {
                            Spacer()
                            Image(systemName: item.status == .error ? "xmark" : item.status == .running ? "clock" : "checkmark")
                                .font(.system(size: 10, weight: .semibold))
                            Text(item.status == .error ? "失败" : item.status == .running ? "运行中" : "成功")
                                .font(Theme.font(11))
                        }
                        .foregroundStyle(item.status == .error ? Theme.danger : item.status == .running ? Theme.nexAgentAccent : Theme.done)
                        .padding(.horizontal, 10).padding(.vertical, 5)
                    }
                }
                .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.nexAgentBorder))
            }
        }
        #endif
    }
}

// MARK: Requests — Floating Island

/// Request card type: long content ends in an ellipsis, and the phone uses a smaller size so more of it fits.
private enum AgentRequestType {
    #if os(iOS)
    static let questionLines = 4
    static let question: CGFloat = 12.5
    static let option: CGFloat = 12
    static let optionDetail: CGFloat = 11
    #else
    static let questionLines = 6
    static let question: CGFloat = 13.5
    static let option: CGFloat = 13
    static let optionDetail: CGFloat = 12
    #endif
}

struct AgentRequestMinimizedBar: View {
    let record: CliRequestRecord
    var queueCount = 1
    let onExpand: () -> Void

    private var summaryLabel: String {
        let request = record.view
        if request.kind == .question {
            let count = request.questions?.count ?? 0
            let prefix = count > 1 ? "Agent 提问 (\(count) 题)" : "Agent 提问"
            let title = request.questions?.first?.question ?? request.summary
            return title.isEmpty ? prefix : "\(prefix)：\(title)"
        }
        let verb = AgentToolKind.classify(request.tool).requestVerb
        return request.summary.isEmpty
            ? "待审批 · \(request.tool) \(verb)"
            : "待审批 · \(request.tool) \(verb)：\(request.summary)"
    }

    var body: some View {
        Button(action: onExpand) {
            HStack(spacing: 9) {
                Circle().fill(Theme.approval).frame(width: 8, height: 8)
                Text(summaryLabel)
                    .font(Theme.font(12.5, weight: .medium))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
                Spacer(minLength: 4)
                if queueCount > 1 {
                    Text("待审 1 / \(queueCount)")
                        .font(.system(size: 11, weight: .semibold, design: .monospaced))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .padding(.horizontal, 7).padding(.vertical, 2)
                        .background(Theme.nexAgentInset, in: Capsule())
                }
                Text("去处理")
                    .font(Theme.font(11.5, weight: .semibold))
                    .foregroundStyle(Theme.primaryForeground)
                    .padding(.horizontal, 10).padding(.vertical, 4)
                    .background(Theme.nexAgentSolid, in: Capsule())
            }
            .padding(.horizontal, 12).padding(.vertical, 9)
            .cardSurface(RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous), fill: Theme.nexAgentSurface)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("展开待处理请求：\(summaryLabel)")
    }
}

private struct RequestDetailItem: Identifiable {
    let id = UUID()
    let requestID: String
    let questionIndex: Int?
    let title: String
    let text: String
    let description: String?
    let mono: Bool
    let pickLabel: String?
}

struct AgentRequestCard: View {
    let model: CliAgentsModel
    let record: CliRequestRecord
    /// Total pending requests currently queued in this session (shows `待审 1 / N` when > 1).
    var queueCount = 1
    var isModal = false
    var onDiscuss: (() -> Void)? = nil
    var onGuidanceError: ((String) -> Void)? = nil
    var onMinimize: (() -> Void)? = nil
    var onRetry: (() -> Void)? = nil
    var onDismiss: (() -> Void)? = nil
    @State private var selection: CliRequestStore.Selection = [:]
    @State private var other: CliRequestStore.OtherAnswers = [:]
    @State private var step = 0
    @State private var steppingBack = false
    @State private var advanceTask: Task<Void, Never>?
    @State private var busy: CliDecision?
    @State private var busyAlways = false
    @State private var error = ""
    @State private var detailItem: RequestDetailItem?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    #if os(macOS)
    @State private var keyMonitor = ToneRequestKeyMonitor()
    #endif

    private static let optionLetters = Array("ABCDEFGHIJKLMNOPQRSTUVWXYZ")
    private var request: CliRequest { record.view }

    var body: some View {
        let state = model.cardState(record)
        let open = state == .pending
        Group {
            if (request.kind == .secretFill || request.kind == .secretReveal), let card = request.secret {
                SecretCardPanel(card: card, client: model.currentClient, compact: true)
            } else if state == .expired, let onRetry {
                lapsedCard(onRetry: onRetry, onDismiss: onDismiss)
            } else if !open {
                resolvedPill(state)
            } else if request.kind == .question {
                questionIsland
            } else {
                permissionIsland
            }
        }
        .chatFeedback(.confirmation, trigger: busy != nil) { _, started in started }
        .onChange(of: request.id) { _, _ in
            cancelPendingAdvance()
            step = 0
            steppingBack = false
            selection = [:]
            other = [:]
            error = ""
            detailItem = nil
            #if os(macOS)
            installKeyMonitor()
            #endif
        }
        .onDisappear {
            cancelPendingAdvance()
            #if os(macOS)
            keyMonitor.remove()
            #endif
        }
        #if os(macOS)
        .background(ToneRequestKeyWindow(monitor: keyMonitor))
        .onAppear { installKeyMonitor() }
        #endif
        .sheet(item: $detailItem) { item in
            requestDetailSheet(item)
        }
    }

    private func requestDetailSheet(_ item: RequestDetailItem) -> some View {
        let questions = request.questions ?? []
        let multiQ = questions.count > 1
        let targetIndex: Int? = {
            guard item.requestID == request.id, let idx = item.questionIndex, questions.indices.contains(idx) else { return nil }
            return idx
        }()
        let entry = targetIndex.map { questions[$0] }
        let validPickLabel: String? = {
            guard let pickLabel = item.pickLabel, let entry,
                  entry.options.contains(where: { $0.label == pickLabel }) else { return nil }
            return pickLabel
        }()
        return VStack(spacing: 0) {
            HStack(spacing: 10) {
                Text(item.title)
                    .font(Theme.font(14.5, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
                Spacer(minLength: 0)
                Button { detailItem = nil } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .frame(width: 28, height: 28).hitSlop()
                        .background(Theme.nexAgentInset, in: Circle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel("关闭")
            }
            .padding(.horizontal, 16).padding(.vertical, 12)
            Rectangle().fill(Theme.nexAgentBorder).frame(height: 1)

            ScrollView {
                VStack(alignment: .leading, spacing: 10) {
                    if item.mono {
                        Text(item.text)
                            .font(.system(size: 12.5, design: .monospaced))
                            .foregroundStyle(Theme.nexAgentInk)
                            .textSelection(.enabled)
                            .padding(12)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    } else {
                        Text(item.text)
                            .font(Theme.font(14.5))
                            .foregroundStyle(Theme.nexAgentInk)
                            .textSelection(.enabled)
                        if let desc = item.description, !desc.isEmpty {
                            Text(desc)
                                .font(Theme.font(13))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .textSelection(.enabled)
                        }
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(16)
            }

            if let pickLabel = validPickLabel, let targetIndex, let entry {
                Rectangle().fill(Theme.nexAgentBorder).frame(height: 1)
                HStack {
                    Spacer()
                    islandButton("选择此项", role: .primary, disabled: busy != nil) {
                        guard busy == nil, item.requestID == request.id else { return }
                        detailItem = nil
                        selectOption(label: pickLabel, at: targetIndex, question: entry, multiQ: multiQ, total: questions.count)
                    }
                    .disabled(busy != nil)
                }
                .padding(.horizontal, 16).padding(.vertical, 12)
            }
        }
        .background(Theme.nexAgentSurface)
        #if os(iOS)
        .presentationDetents([.medium, .large])
        .presentationDragIndicator(.hidden)
        #else
        .frame(minWidth: 380, idealWidth: 460, minHeight: 220, idealHeight: 340)
        #endif
    }

    private func lapsedCard(onRetry: @escaping () -> Void, onDismiss: (() -> Void)?) -> some View {
        let isQuestion = request.kind == .question
        let title: String = {
            if isQuestion {
                let joined = request.questions?.map(\.question).filter { !$0.isEmpty }.joined(separator: " / ") ?? ""
                if !joined.isEmpty { return joined }
                return request.summary.isEmpty ? "Agent 的提问" : request.summary
            }
            return "\(request.tool) · \(AgentToolKind.classify(request.tool).requestVerb)"
        }()
        let shape = RoundedRectangle(cornerRadius: 14, style: .continuous)
        return VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 6) {
                Image(systemName: "clock")
                    .font(.system(size: 12, weight: .medium))
                Text("已过期 · Agent 没等到你的回复")
                    .font(Theme.font(12, weight: .medium))
                Spacer(minLength: 0)
            }
            .foregroundStyle(Theme.approval)
            .padding(.horizontal, 14)
            .padding(.vertical, 7)
            .background(Theme.approvalSoft)

            VStack(alignment: .leading, spacing: 4) {
                Text(title)
                    .font(Theme.font(13.5, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
                if !isQuestion && !request.summary.isEmpty {
                    Text(request.summary)
                        .font(.system(size: 12, design: .monospaced))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .lineLimit(1)
                }
            }
            .padding(.horizontal, 14)
            .padding(.top, 10)
            .padding(.bottom, 4)

            HStack(spacing: 6) {
                Spacer(minLength: 0)
                if let onDismiss {
                    Button("忽略", action: onDismiss)
                        .font(Theme.font(12.5, weight: .medium))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .padding(.horizontal, 12)
                        .frame(height: 30)
                        .contentShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
                        .buttonStyle(.plain)
                }
                Button(action: onRetry) {
                    HStack(spacing: 5) {
                        Image(systemName: "arrow.counterclockwise")
                            .font(.system(size: 11.5, weight: .semibold))
                        Text("让它重试")
                            .font(Theme.font(12.5, weight: .medium))
                    }
                    .foregroundStyle(Theme.primaryForeground)
                    .padding(.horizontal, 12)
                    .frame(height: 30)
                    .background(Theme.nexAgentSolid, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
                    .contentShape(RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
                }
                .buttonStyle(TonePressStyle(.button))
            }
            .padding(.horizontal, 10)
            .padding(.top, 6)
            .padding(.bottom, 10)
        }
        .frame(maxWidth: 560, alignment: .leading)
        .clipShape(shape)
        .cardSurface(shape, fill: Theme.nexAgentSurface)
        .accessibilityLabel(isQuestion ? "已过期的提问" : "\(request.tool) 的权限请求已过期")
    }

    private func resolvedPill(_ state: CliCardState) -> some View {
        let isOK = state == .allowed || state == .always || state == .answered || state == .delivered
        let label = request.kind == .question
            ? (request.questions?.map(\.question).joined(separator: " / ") ?? (request.summary.isEmpty ? "提问" : request.summary))
            : request.tool
        return HStack(spacing: 8) {
            ZStack {
                Circle().fill(isOK ? Theme.brandSoft : Theme.nexAgentInset)
                if isOK {
                    Image(systemName: "checkmark")
                        .font(.system(size: 9.5, weight: .semibold))
                        .foregroundStyle(Theme.done)
                } else if state == .denied {
                    Image(systemName: "xmark")
                        .font(.system(size: 9, weight: .semibold))
                        .foregroundStyle(Theme.danger)
                } else {
                    Circle().fill(Theme.nexAgentMuted).frame(width: 5, height: 5)
                }
            }
            .frame(width: 18, height: 18)
            Text(label).font(Theme.font(12.5, weight: .medium)).foregroundStyle(Theme.nexAgentInk).lineLimit(1)
            Text("· \(state.text)").font(Theme.font(12.5)).foregroundStyle(Theme.nexAgentMuted)
        }
        .padding(.leading, 6).padding(.trailing, 14).padding(.vertical, 5)
        .raisedSurface(Capsule(), fill: Theme.nexAgentSurface)
    }

    @ViewBuilder
    private var queueBadge: some View {
        if queueCount > 1 {
            Text("待审 1 / \(queueCount)")
                .font(.system(size: 11, weight: .semibold, design: .monospaced))
                .foregroundStyle(Theme.nexAgentMuted)
                .padding(.horizontal, 7).padding(.vertical, 2)
                .background(Theme.nexAgentInset, in: Capsule())
                .overlay(Capsule().strokeBorder(Theme.nexAgentBorder))
        }
    }

    private var permissionIsland: some View {
        let diffs = CliToolEdits.permissionDiffs(tool: request.tool, detail: request.detail)
        let summary = request.tool == "permissions" ? (request.detail ?? request.summary) : request.summary
        let showSummaryDetail = summary.count > 64
        let bodyContent = VStack(alignment: .leading, spacing: 10) {
            if !isModal {
                HStack(spacing: 4) {
                    Text(request.tool).font(Theme.font(12, weight: .semibold)).foregroundStyle(Theme.nexAgentAccent)
                    Text("· \(AgentToolKind.classify(request.tool).requestVerb)").font(Theme.font(12)).foregroundStyle(Theme.nexAgentMuted)
                    queueBadge
                }
            }
            if let diffs, !diffs.isEmpty {
                VStack(alignment: .leading, spacing: 8) {
                    ForEach(Array(diffs.enumerated()), id: \.offset) { _, file in
                        DiffBlockView(file: file)
                    }
                }
            } else if !summary.isEmpty {
                HStack(alignment: .center, spacing: 8) {
                    Text(summary)
                        .font(.system(size: 12.5, design: .monospaced))
                        .foregroundStyle(Theme.nexAgentInk)
                        .lineLimit(3)
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, 12).padding(.vertical, 10)
                        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                    if showSummaryDetail {
                        Button("详情") {
                            detailItem = RequestDetailItem(
                                requestID: request.id,
                                questionIndex: nil,
                                title: "\(request.tool) 完整内容",
                                text: summary,
                                description: nil,
                                mono: true,
                                pickLabel: nil
                            )
                        }
                        .font(Theme.font(12, weight: .medium))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .padding(.horizontal, 11).padding(.vertical, 10)
                        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                        .buttonStyle(.plain)
                        .disabled(busy != nil)
                    }
                }
            }
            if let reason = request.reviewReason {
                Text("转人工：\(reason)").font(.caption).foregroundStyle(Theme.nexAgentMuted)
            }
            if !error.isEmpty { Text(error).font(.caption).foregroundStyle(Theme.danger) }
        }

        let actionBar = OutlineFlow(spacing: 4, trailing: true) {
            islandButton("先聊两句", role: .deny, spinning: busy == .discuss) { submit(.discuss) }
            islandButton("拒绝", role: .deny, keyHint: "Esc", spinning: busy == .deny) { submit(.deny) }
            if request.offersAlways {
                islandButton("总是", role: .secondary, spinning: busyAlways) { submit(.allow, always: true) }
                    .help("本会话总是允许")
                    .accessibilityLabel("本会话总是允许")
            }
            islandButton("允许", role: .primary, keyHint: "↩", spinning: busy == .allow && !busyAlways) { submit(.allow) }
        }
        .disabled(busy != nil)

        return Group {
            if isModal {
                modalFrame(
                    badge: "权限审批",
                    title: "\(request.tool) · \(AgentToolKind.classify(request.tool).requestVerb)",
                    body: { bodyContent },
                    footer: {
                        HStack {
                            Text("授权前不会执行").font(.caption).foregroundStyle(Theme.nexAgentMuted)
                                .fixedSize()
                            actionBar
                        }
                    }
                )
            } else {
                VStack(alignment: .leading, spacing: 10) {
                    bodyContent
                    actionBar
                }
                .padding(.horizontal, 16).padding(.vertical, 14)
                .cardSurface(RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous), fill: Theme.nexAgentSurface)
            }
        }
    }

    private func modalFrame<BodyContent: View, FooterContent: View>(
        badge: String?,
        title: String,
        @ViewBuilder body: () -> BodyContent,
        @ViewBuilder footer: () -> FooterContent
    ) -> some View {
        #if os(iOS)
        let shape = UnevenRoundedRectangle(topLeadingRadius: ToneRadius.xl, bottomLeadingRadius: 0, bottomTrailingRadius: 0, topTrailingRadius: ToneRadius.xl, style: .continuous)
        #else
        let shape = RoundedRectangle(cornerRadius: ToneRadius.xl, style: .continuous)
        #endif
        return VStack(spacing: 0) {
            #if os(iOS)
            Capsule()
                .fill(Theme.nexAgentBorderStrong)
                .frame(width: 36, height: 4)
                .padding(.top, 8)
            #endif
            HStack(spacing: 8) {
                if let badge, !badge.isEmpty {
                    Text(badge)
                        .font(.system(size: 11, weight: .semibold, design: .monospaced))
                        .foregroundStyle(Theme.nexAgentAccent)
                        .padding(.horizontal, 7).padding(.vertical, 2)
                        .background(Theme.nexAgentSoft, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                }
                Text(title)
                    .font(Theme.font(13.5, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
                queueBadge
                Spacer(minLength: 4)
                if let onMinimize {
                    Button("收起", action: onMinimize)
                        .font(Theme.font(12, weight: .medium))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .padding(.horizontal, 10).padding(.vertical, 5)
                        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                        .buttonStyle(.plain)
                }
            }
            .padding(.horizontal, 16).padding(.vertical, 11)
            Rectangle().fill(Theme.nexAgentBorder).frame(height: 1)

            ScrollView {
                body()
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 16).padding(.vertical, 14)
            }
            #if os(iOS)
            .frame(maxHeight: 420)
            #endif

            Rectangle().fill(Theme.nexAgentBorder).frame(height: 1)
            footer()
                .padding(.horizontal, 16).padding(.vertical, 11)
        }
        .cardSurface(shape, fill: Theme.nexAgentSurface)
        .shadow(color: Theme.shadowInk.opacity(0.14), radius: 22, y: 8)
    }

    private var questionIsland: some View {
        let questions = request.questions ?? []
        let multiQ = questions.count > 1
        let currentStep = min(step, max(0, questions.count - 1))
        let isFirst = currentStep == 0
        let isLast = currentStep >= questions.count - 1
        let entry = questions.indices.contains(currentStep) ? questions[currentStep] : nil
        let currentAnswered = entry.map { CliRequestStore.questionAnswered($0, index: currentStep, selection: selection, other: other) } ?? false
        let canAdvance = currentAnswered || (entry?.optional ?? false)
        let complete = CliRequestStore.answersComplete(questions, selection, other: other)
        let slideTransition: AnyTransition = reduceMotion
            ? .opacity
            : .asymmetric(
                insertion: .move(edge: steppingBack ? .top : .bottom).combined(with: .opacity),
                removal: .move(edge: steppingBack ? .bottom : .top).combined(with: .opacity)
            )
        let bodyContent = VStack(alignment: .leading, spacing: 12) {
            if let entry {
                questionSection(
                    currentStep,
                    entry,
                    multiQ: multiQ,
                    total: questions.count,
                    isLast: isLast,
                    canAdvance: canAdvance,
                    complete: complete
                )
                .id("q-\(request.id)-\(currentStep)")
                .transition(slideTransition)
            } else if !request.summary.isEmpty {
                Text(request.summary).font(.system(size: 12.5, design: .monospaced)).foregroundStyle(Theme.nexAgentInk)
            }
            if !error.isEmpty { Text(error).font(.caption).foregroundStyle(Theme.danger) }
        }
        .clipped()
        .animation(ToneAnimation.standard(reduceMotion: reduceMotion), value: currentStep)
        let footerBar = HStack {
            if multiQ && !isFirst {
                islandButton("上一题", role: .deny) { goToStep(currentStep - 1, total: questions.count) }
                    .disabled(busy != nil)
            }
            OutlineFlow(spacing: 4, trailing: true) {
                islandButton("先聊两句", role: .deny, spinning: busy == .discuss) { submit(.discuss) }
                islandButton("跳过", role: .deny, spinning: busy == .skip) { submit(.skip) }
                    .help("跳过，按你的判断继续")
                // Esc does not answer a question for the user, so this button carries no key hint.
                islandButton("拒绝", role: .deny, spinning: busy == .deny) { submit(.deny) }
                if multiQ && !isLast {
                    islandButton((entry?.optional == true && !currentAnswered) ? "跳过本题" : "下一题", role: .primary, disabled: !canAdvance, keyHint: "↩") {
                        goToStep(currentStep + 1, total: questions.count)
                    }
                    .disabled(!canAdvance)
                } else {
                    islandButton("提交", role: .primary, disabled: !complete, keyHint: "↩", spinning: busy == .allow) { submit(.allow) }
                        .disabled(!complete)
                }
            }
            .disabled(busy != nil)
        }
        return Group {
            if isModal {
                modalFrame(
                    badge: multiQ ? "\(currentStep + 1) / \(questions.count)" : entry?.header,
                    title: "Agent 提问",
                    body: { bodyContent },
                    footer: { footerBar }
                )
            } else {
                VStack(alignment: .leading, spacing: 12) {
                    bodyContent
                    footerBar
                }
                .padding(16)
                .cardSurface(RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous), fill: Theme.nexAgentSurface)
            }
        }
    }

    private func questionSection(
        _ index: Int,
        _ question: CliQuestion,
        multiQ: Bool,
        total: Int,
        isLast: Bool,
        canAdvance: Bool,
        complete: Bool
    ) -> some View {
        let chosen = selection[index] ?? []
        let otherOn = chosen.contains(CliRequestStore.otherChoice)
        let allowOther = request.tool != "TerminalPrompt" && question.allowOther
        let onTextSubmit = {
            guard busy == nil else { return }
            if multiQ && !isLast {
                if canAdvance { goToStep(index + 1, total: total) }
            } else if complete {
                submit(.allow)
            }
        }
        return VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                if !isModal && multiQ {
                    Text("\(index + 1) / \(total)")
                        .font(.system(size: 11, weight: .semibold, design: .monospaced))
                        .foregroundStyle(Theme.nexAgentAccent)
                        .padding(.horizontal, 6).padding(.vertical, 2)
                        .background(Theme.nexAgentSoft, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                }
                if (!isModal || multiQ), let header = question.header, !header.isEmpty {
                    Text(header)
                        .font(Theme.font(11, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentAccent)
                        .padding(.horizontal, 8).padding(.vertical, 2)
                        .background(Theme.nexAgentSoft, in: Capsule())
                }
                Text(question.question)
                    .font(Theme.font(AgentRequestType.question, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(isModal ? nil : AgentRequestType.questionLines)
                    .truncationMode(.tail)
                Spacer(minLength: 4)
                if question.optional { Text("可选").font(.caption2).foregroundStyle(Theme.nexAgentMuted) }
                if question.multiSelect { Text("可多选").font(.caption2).foregroundStyle(Theme.nexAgentMuted) }
                if !isModal { queueBadge }
            }

            if question.options.isEmpty {
                TextField(question.optional ? "输入回复（可选）…" : "输入回复…", text: otherBinding(index))
                    .textFieldStyle(.plain)
                    .font(Theme.font(13))
                    .padding(.horizontal, 10).padding(.vertical, 8)
                    .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                    .disabled(busy != nil)
                    .onSubmit(onTextSubmit)
            } else {
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(Array(question.options.enumerated()), id: \.element.label) { optIndex, option in
                        let on = chosen.contains(option.label)
                        let letter = optIndex < Self.optionLetters.count ? String(Self.optionLetters[optIndex]) : "\(optIndex + 1)"
                        let needsDetail = option.label.count > 26 || (option.description?.count ?? 0) > 26
                        HStack(alignment: .center, spacing: 8) {
                            Button {
                                selectOption(label: option.label, at: index, question: question, multiQ: multiQ, total: total)
                            } label: {
                                HStack(alignment: .center, spacing: 10) {
                                    optionBadge(selected: on, multi: question.multiSelect, marker: letter)
                                    VStack(alignment: .leading, spacing: 1) {
                                        Text(option.label)
                                            .font(Theme.font(AgentRequestType.option, weight: .medium))
                                            .foregroundStyle(Theme.nexAgentInk)
                                            .lineLimit(2)
                                        if let description = option.description, !description.isEmpty {
                                            Text(description)
                                                .font(Theme.font(AgentRequestType.optionDetail))
                                                .foregroundStyle(Theme.nexAgentMuted)
                                                .lineLimit(2)
                                        }
                                    }
                                    Spacer(minLength: 0)
                                }
                                .padding(.horizontal, 12).padding(.vertical, 9)
                                .background(on ? Theme.nexAgentSoft : Color.clear, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(on ? Theme.nexAgentAccent : Theme.nexAgentBorder))
                                .animation(ToneAnimation.standard(reduceMotion: reduceMotion), value: on)
                                .contentShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
                            }
                            #if os(iOS)
                            .chatPress(.row)
                            #else
                            .buttonStyle(TonePressStyle(.row))
                            #endif
                            .disabled(busy != nil)
                            .toneGlideItem(id: option.label, suppressed: busy != nil || on)

                            if needsDetail {
                                Button("详情") {
                                    cancelPendingAdvance()
                                    detailItem = RequestDetailItem(
                                        requestID: request.id,
                                        questionIndex: index,
                                        title: "选项 \(letter) 完整内容",
                                        text: option.label,
                                        description: option.description,
                                        mono: false,
                                        pickLabel: option.label
                                    )
                                }
                                .font(Theme.font(12, weight: .medium))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .padding(.horizontal, 11).padding(.vertical, 10)
                                .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                                #if os(iOS)
                                .chatPress(.row)
                                #else
                                .buttonStyle(TonePressStyle(.row))
                                #endif
                                .disabled(busy != nil)
                                .accessibilityLabel("查看选项 \(letter) 详情")
                            }
                        }
                    }

                    if allowOther {
                        VStack(alignment: .leading, spacing: 8) {
                            Button {
                                cancelPendingAdvance()
                                withAnimation(ToneAnimation.standard(reduceMotion: reduceMotion)) {
                                    selection = CliRequestStore.toggle(selection, index: index, label: CliRequestStore.otherChoice, multi: question.multiSelect)
                                }
                            } label: {
                                HStack(spacing: 10) {
                                    optionBadge(selected: otherOn, multi: question.multiSelect, marker: "…")
                                    Text(question.multiSelect ? "其他补充" : "其他（自定义输入）")
                                        .font(Theme.font(13, weight: .medium))
                                        .foregroundStyle(Theme.nexAgentInk)
                                    Spacer(minLength: 0)
                                }
                                .contentShape(Rectangle())
                            }
                            #if os(iOS)
                            .chatPress(.row)
                            #else
                            .buttonStyle(TonePressStyle(.row))
                            #endif
                            .disabled(busy != nil)

                            if otherOn {
                                TextField(question.multiSelect ? "输入补充内容…" : "输入自定义回复…", text: otherBinding(index))
                                    .textFieldStyle(.plain)
                                    .font(Theme.font(13))
                                    .padding(.horizontal, 10).padding(.vertical, 7)
                                    .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                                    .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                                    .padding(.leading, question.multiSelect ? 27 : 34)
                                    .disabled(busy != nil)
                                    .onSubmit(onTextSubmit)
                            }
                        }
                        .padding(.horizontal, 12).padding(.vertical, 9)
                        .background(otherOn ? Theme.nexAgentSoft : Color.clear, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(otherOn ? Theme.nexAgentAccent : Theme.nexAgentBorder))
                        .animation(ToneAnimation.standard(reduceMotion: reduceMotion), value: otherOn)
                        .toneGlideItem(id: "__other__", suppressed: busy != nil || otherOn)
                    }
                }
                .toneGlideContainer(fill: Theme.wash, cornerRadius: 14)
            }
        }
    }

    private func otherBinding(_ index: Int) -> Binding<String> {
        Binding(get: { other[index] ?? "" }, set: { other[index] = $0 })
    }

    @ViewBuilder
    private func optionBadge(selected: Bool, multi: Bool, marker: String) -> some View {
        if multi {
            ZStack {
                RoundedRectangle(cornerRadius: 5, style: .continuous)
                    .fill(selected ? Theme.nexAgentSolid : Color.clear)
                    .overlay(RoundedRectangle(cornerRadius: 5, style: .continuous).strokeBorder(selected ? Theme.nexAgentSolid : Theme.nexAgentBorderStrong, lineWidth: 1.5))
                if selected {
                    Image(systemName: "checkmark").font(.system(size: 10, weight: .semibold)).foregroundStyle(Theme.primaryForeground)
                        .transition(reduceMotion ? .opacity : .scale(scale: 0.5).combined(with: .opacity))
                }
            }
            .frame(width: 17, height: 17)
            .animation(ToneAnimation.tactile(reduceMotion: reduceMotion), value: selected)
        } else {
            ZStack {
                Circle().fill(selected ? Theme.nexAgentSolid : Theme.nexAgentInset)
                Text(selected ? "✓" : marker)
                    .font(.system(size: 11, weight: .semibold, design: .monospaced))
                    .foregroundStyle(selected ? Theme.primaryForeground : Theme.nexAgentMuted)
            }
            .frame(width: 24, height: 24)
            .animation(ToneAnimation.standard(reduceMotion: reduceMotion), value: selected)
        }
    }

    private enum IslandRole { case deny, secondary, primary }

    private func islandButton(
        _ title: String,
        role: IslandRole,
        disabled: Bool = false,
        keyHint: String? = nil,
        spinning: Bool = false,
        action: @escaping () -> Void
    ) -> some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        return Button(action: action) {
            HStack(spacing: 5) {
                Text(title)
                    .font(Theme.font(13, weight: role == .primary ? .semibold : .medium))
                #if os(macOS)
                if let keyHint {
                    Text(keyHint)
                        .font(Theme.font(11.5))
                        .opacity(0.55)
                }
                #endif
            }
            .foregroundStyle(role == .primary ? Theme.primaryForeground : role == .deny ? Theme.nexAgentMuted : Theme.nexAgentInk)
            .opacity(spinning ? 0 : 1)
            .overlay {
                if spinning {
                    ProgressView().controlSize(.small).scaleEffect(0.72)
                }
            }
            .padding(.horizontal, role == .primary ? 12 : 8)
            .frame(height: 32)
            .background(role == .primary ? Theme.primary : Color.clear, in: shape)
            .contentShape(shape)
            .chatHitTarget()
        }
        .buttonStyle(TonePressStyle(.button))
        .opacity(disabled ? 0.42 : 1)
    }

    #if os(macOS)
    private func installKeyMonitor() {
        keyMonitor.install { code in handleKey(code) }
    }

    /// The monitor has already checked the window, the focus and that this card is the only one listening there.
    private func handleKey(_ code: UInt16) -> Bool {
        guard model.cardState(record) == .pending,
              request.kind != .secretFill,
              request.kind != .secretReveal,
              detailItem == nil,
              busy == nil else {
            return false
        }
        let isReturn = code == 36 || code == 76
        if code == 53 {
            // Esc declines a permission; it never answers a question for the user (Web minimizes instead).
            guard request.kind != .question else { return false }
            submit(.deny)
            return true
        }
        guard isReturn else { return false }
        if request.kind == .question {
            let questions = request.questions ?? []
            let multiQ = questions.count > 1
            let currentStep = min(step, max(0, questions.count - 1))
            let isLast = currentStep >= questions.count - 1
            let entry = questions.indices.contains(currentStep) ? questions[currentStep] : nil
            let currentAnswered = entry.map { CliRequestStore.questionAnswered($0, index: currentStep, selection: selection, other: other) } ?? false
            let canAdvance = currentAnswered || (entry?.optional ?? false)
            if multiQ && !isLast {
                guard canAdvance else { return false }
                goToStep(currentStep + 1, total: questions.count)
                return true
            }
            guard CliRequestStore.answersComplete(questions, selection, other: other) else { return false }
            submit(.allow)
            return true
        }
        submit(.allow)
        return true
    }
    #endif

    private func cancelPendingAdvance() {
        advanceTask?.cancel()
        advanceTask = nil
    }

    private func goToStep(_ next: Int, total: Int) {
        cancelPendingAdvance()
        let clamped = max(0, min(total - 1, next))
        guard clamped != step else { return }
        steppingBack = clamped < step
        withAnimation(ToneAnimation.standard(reduceMotion: reduceMotion)) {
            step = clamped
        }
    }

    private func selectOption(label: String, at index: Int, question: CliQuestion, multiQ: Bool, total: Int) {
        guard busy == nil else { return }
        withAnimation(ToneAnimation.standard(reduceMotion: reduceMotion)) {
            selection = CliRequestStore.toggle(selection, index: index, label: label, multi: question.multiSelect)
        }
        if !question.multiSelect {
            if other[index]?.isEmpty == false { other[index] = "" }
            if multiQ && index < total - 1 {
                scheduleAutoAdvance(from: index, total: total)
            }
        }
    }

    private func scheduleAutoAdvance(from index: Int, total: Int) {
        cancelPendingAdvance()
        let target = min(total - 1, index + 1)
        guard target > index else { return }
        advanceTask = Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(360))
            guard !Task.isCancelled,
                  model.cardState(record) == .pending,
                  step == index,
                  busy == nil,
                  detailItem == nil else { return }
            steppingBack = false
            withAnimation(ToneAnimation.standard(reduceMotion: reduceMotion)) {
                step = target
            }
        }
    }

    private func submit(_ decision: CliDecision, always: Bool = false) {
        guard busy == nil else { return }
        cancelPendingAdvance()
        busy = decision
        busyAlways = always
        error = ""
        Task {
            do {
                try await model.answer(request, decision: decision, selection: selection, other: other, always: always)
                if decision == .discuss { onDiscuss?() }
            } catch {
                let message = CliAgentsModel.answerErrorText(error)
                self.error = message
                if (decision == .discuss || decision == .skip || request.tool == "request_user_input_async"), CoreError.wrap(error).code == "unknown" {
                    onGuidanceError?(message)
                }
            }
            busy = nil; busyAlways = false
        }
    }
}

// MARK: Composer (Direct stopped typing, Inset Queue + Withdraw, Goal Mode, Files, Notes, Slash Skills)

struct AgentCompactStatus: View {
    let model: CliAgentsModel
    let session: CliSession
    let entry: CliQueuedEntry
    @Binding var error: String
    @State private var changing = false

    var body: some View {
        HStack(spacing: 10) {
            switch entry.status {
            case "pending":
                Text("本轮结束后压缩")
                action("撤销")
            case "claimed":
                Text("正在压缩上下文…")
            case "failed":
                Text(FailureText.message(entry.errorMessage ?? "", fallback: "压缩失败"))
                action("重试", retry: true).disabled(!model.supportsCompact(session))
                action("取消")
            case "uncertain":
                Text("压缩失败")
                action("关闭")
            default: EmptyView()
            }
        }
        .font(.caption).foregroundStyle(Theme.nexAgentMuted)
        .lineLimit(1).buttonStyle(.plain).disabled(changing)
        .padding(.horizontal, 12).padding(.top, 6)
    }

    private func action(_ label: String, retry: Bool = false) -> some View {
        Button {
            guard !changing else { return }
            changing = true; error = ""
            Task {
                defer { changing = false }
                do {
                    if retry { try await model.compact(session, retry: entry) }
                    else { try await model.withdrawQueued(entry, in: session.key) }
                } catch { self.error = CliErrorText.text(for: error) }
            }
        } label: {
            Text(label).foregroundStyle(Theme.nexAgentAccent)
                #if os(iOS)
                .frame(minWidth: 44, minHeight: 44)
                #endif
                .contentShape(Rectangle())
        }
    }
}

private enum PastedCardAction: Equatable {
    case expand(UUID)
    case remove(UUID)
}

private struct AgentComposer: View {
    let client: CoreClient
    @StateObject private var dictation = DictationController(waitForFinalBeforeEditing: AgentSessionLayout.isPhone)
    @State private var dictationFailureID: UUID?
    private var dictating: Bool { dictation.isActive }

    private func dictationFailed(_ message: String) {
        if AgentSessionLayout.isPhone {
            dictationFailureID = UUID()
        } else {
            setSessionError(message, for: session.key)
        }
    }
    let model: CliAgentsModel
    let session: CliSession
    let telemetry: AgentComposerTelemetrySnapshot?
    let refreshQuotas: @MainActor () async -> Void
    let celebrateNonce: Int
    var autoFocus: Bool = false
    var hideCompanions: Bool = false
    var floating: Bool = false
    @Binding var notes: [CliNote]
    @Binding var guides: [AgentGuide]
    @Binding var editingQueue: CliQueuedEntry?
    @Binding var previewingPastedCard: PastedTextCard?
    @Binding var pastedCardAction: PastedCardAction?
    let onPreviewPastedCard: (PastedTextCard) -> Void
    let discussionFocusRequest: Int
    let editingRevision: Bool
    var hasBlockingModal: Bool = false
    var onOpenInSide: ((String) -> Void)? = nil
    var onWillSend: (() -> Void)? = nil
    let shouldFollowRekey: @MainActor (CliSessionKey) -> Bool
    let focusBridge: IOSKeyboardDismissBridge
    let contextOverlay: AgentIOSContextOverlay
    var iosBottomPadding: CGFloat = 10
    let onKeyChange: (CliSessionKey) -> Void

    @AppStorage(ComposerCompanionsPref.key) private var companionsRaw = "1"
    #if os(iOS)
    private var contextOpen: Bool {
        get { contextOverlay.open.wrappedValue }
        nonmutating set { contextOverlay.open.wrappedValue = newValue }
    }
    #endif
    @State private var localCelebrate = 0
    @State private var composerWideEnough = false
    @State private var editedQueueText = ""
    @State private var queueError = ""
    @State private var draft = ""
    @State private var textCards: [PastedTextCard] = []
    #if os(macOS)
    @State private var suppressPasteDetect = false
    #endif
    @State private var images: [CliImageUpload] = []
    @State private var files: [CliFileUpload] = []
    #if os(iOS)
    @State private var showPhotoTray = false
    #else
    @State private var showImageImporter = false
    #endif
    @State private var goal: String? = nil
    @State private var effort: String?
    @State private var chosenModel = ""
    @State private var hydratedKey: CliSessionKey?
    @State private var hydratedWorkspaceEpoch: Int = -1
    @State private var syncedKey: CliSessionKey?
    @State private var syncedDraft = ""
    @State private var syncedImages: [CliImageUpload] = []
    @State private var syncedFiles: [CliFileUpload] = []
    @State private var syncedTextCards: [PastedTextCard] = []
    @State private var syncedNotes: [CliNote] = []
    @State private var syncedSkill = ""
    @State private var syncedGoal: String? = nil
    @State private var lastObservedSyncNonce = 0
    @State private var lastLocalPublishedFingerprint: AgentSubmissionFingerprint? = nil
    @State private var lastLocalPublishedDraftVersion: Int? = nil
    @State private var showingSkills = false
    /// The picked skill as a removable chip (`/name`, Codex `$name`), sent ahead of the message as on Web.
    @State private var skill = ""
    @State private var skillQuery = ""
    @State private var slashSearch = false
    @State private var showingModels = false
    @State private var accountSwitcher = CliAccountSwitchController()
    @State private var showingNotesPopover = false
    @State private var editingNoteId: String?
    @State private var editingNoteBody = ""
    @State private var catalog = CliModelCatalog(models: [])
    @State private var catalogScope = ""
    @State private var catalogState: CliCatalogLoadState = .unloaded
    @State private var modelLoadGeneration = 0
    @State private var modelSelectionVersion = 0
    @State private var chosenModelFromUser = false
    @State private var userExplicitlySelectedDefaultModel = false
    @State private var loadingModels = false
    @State private var modelError = ""
    @State private var permission: (mode: CliPermissionMode, pending: Bool)?
    @Environment(\.scenePhase) private var scenePhase
    #if os(macOS)
    @Environment(\.controlActiveState) private var controlActiveState
    #else
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass
    #endif
    @State private var reportedDraftKey: CliSessionKey?
    @State private var draftRenewTask: Task<Void, Never>?
    @State private var draftEditNonce = 0
    #if os(iOS)
    @State private var composerFocused = false
    #else
    @FocusState private var composerFocused: Bool
    #endif
    @State private var composerInput = ComposerInput()
    @State private var dismissedSuggestionToken = ""

    private static let draftActiveWindow: TimeInterval = 30
    private static let draftRenewInterval: TimeInterval = 10

    private struct DraftPresenceState: Equatable {
        let key: CliSessionKey
        let nonempty: Bool
        let ready: Bool
        let visible: Bool
        let editNonce: Int
    }

    private var composerVisible: Bool {
        #if os(macOS)
        scenePhase == .active && controlActiveState == .key
        #else
        scenePhase == .active
        #endif
    }

    private var canonicalSessionKey: CliSessionKey { AgentSendStore.shared.canonicalKey(for: session.key) }
    private var sendState: AgentSessionSendState? { AgentSendStore.shared.existingState(for: session.key) }
    private var sending: Bool { sendState?.sending ?? false }
    private var takingOver: Bool { sendState?.takingOver ?? false }
    private var pending: [AgentPendingSend] { sendState?.pending ?? [] }
    private var error: String { sendState?.error ?? "" }
    private var failedSubmissions: [AgentFailedSubmission] { sendState?.failedSubmissions ?? [] }
    private var currentSyncNonce: Int { AgentSendStore.shared.draftMetadata(for: canonicalSessionKey).lastSyncNonce }

    private var errorBinding: Binding<String> {
        let targetKey = session.key
        return Binding(
            get: { AgentSendStore.shared.existingState(for: targetKey)?.error ?? "" },
            set: { value in
                if !value.isEmpty || AgentSendStore.shared.existingState(for: targetKey) != nil {
                    AgentSendStore.shared.state(for: targetKey).error = value
                }
            }
        )
    }

    private func setSessionError(_ message: String, for targetKey: CliSessionKey) {
        if !message.isEmpty || AgentSendStore.shared.existingState(for: targetKey) != nil {
            AgentSendStore.shared.state(for: targetKey).error = message
        }
    }

    private var currentFingerprint: AgentSubmissionFingerprint {
        AgentSubmissionFingerprint(
            rawDraft: draft,
            skill: skill,
            imageIDs: images.map(\.id),
            fileIDs: files.map(\.id),
            textCardIDs: textCards.map(\.id),
            noteIDs: notes.map(\.id),
            noteBodies: notes.map(\.body),
            goal: goal
        )
    }

    private var features: [String] { model.device(session.deviceId)?.cliAgents?.features ?? [] }
    private var deviceOnline: Bool { model.device(session.deviceId)?.online ?? session.online }
    private var canListModels: Bool { features.contains("models") }
    private var catalogInvalidationGen: Int {
        model.catalogInvalidationGeneration(deviceId: session.deviceId, engine: session.engine)
    }
    private var canSetOnResume: Bool { features.contains("launchOptions") }
    private var canListSkills: Bool { features.contains("skills") && (session.engine != .agy || session.sendVia == "acp") }
    private var supportsCompact: Bool { model.supportsCompact(session) }
    private var compactInstructions: String? {
        CliCompact.instructions(in: draft, engine: session.engine)
    }
    private var compactDisabled: Bool { sending || model.hasCompact(session.key) }
    private var canConfigureProtocol: Bool { (session.managedProtocol || session.canTakeOverProtocol) && session.state == .idle && canSetOnResume }
    private var composerMode: CliComposerMode { CliSessions.composerMode(session) }
    private var showsQueue: Bool {
        switch composerMode {
        case .blocked: false
        case .stopped(let hint): hint == nil
        case .send: true
        }
    }
    private var canStop: Bool {
        let queue = model.queueState(for: session.key).queue
        if queue?.compactEntry?.status == "claimed" { return false }
        // Core is still delivering a message. It refuses Stop until the session has taken it.
        if queue?.entries.contains(where: { !$0.isHiddenInQueue && $0.status == "claimed" && $0.delivery != "steer" }) == true { return false }
        if case .send(let running) = composerMode { return running }
        return false
    }
    private var activeAccountID: String? { model.workbenchMeta(for: session.key)?.activeAccountId ?? session.accountId }
    private var supportsAccounts: Bool {
        model.device(session.deviceId)?.cliAgents?.features.contains("accounts") == true
    }
    private var sessionAccounts: [CliAccountView] {
        supportsAccounts ? model.accounts(for: session.deviceId, engine: session.engine) : []
    }
    private var activeSessionAccount: CliAccountView? {
        resolveCliAccount(sessionAccounts, engine: session.engine, preferredId: activeAccountID)
    }
    private var currentCatalogScope: String { "\(session.deviceId)\n\(session.engine.rawValue)\n\(activeAccountID ?? "")" }
    private var activeCatalog: CliModelCatalog {
        if catalogScope == currentCatalogScope { return catalog }
        return model.cachedModels(deviceId: session.deviceId, engine: session.engine, accountId: activeAccountID) ?? CliModelCatalog(models: [])
    }
    private var activeCatalogState: CliCatalogLoadState {
        if catalogScope == currentCatalogScope { return catalogState }
        if let cached = model.cachedModels(deviceId: session.deviceId, engine: session.engine, accountId: activeAccountID),
           !cached.models.isEmpty {
            return .loadedNonEmpty
        }
        return .unloaded
    }
    private var effectiveEffort: String? {
        hydratedKey == session.key ? effort : (AgentDrafts.savedEffort(for: session.key, launchedFrom: model.launchedFrom[session.key]) ?? effort)
    }
    private var effectiveChosenModel: String {
        hydratedKey == session.key ? chosenModel : (AgentDrafts.savedModel(for: session.key, launchedFrom: model.launchedFrom[session.key]) ?? chosenModel)
    }
    private var isDynamicCatalogEngine: Bool { session.engine == .agy || session.engine == .zcode }
    private var isDynamicChosenModelConfirmedUnavailable: Bool {
        let modelId = effectiveChosenModel
        guard isDynamicCatalogEngine, !modelId.isEmpty else { return false }
        switch activeCatalogState {
        case .loadedNonEmpty:
            return !activeCatalog.models.contains(where: { $0.id == modelId })
        case .loadedEmpty:
            return true
        case .unloaded, .failed:
            return false
        }
    }
    private var isDynamicChosenModelOmitted: Bool {
        if isDynamicChosenModelConfirmedUnavailable { return true }
        let modelId = effectiveChosenModel
        guard isDynamicCatalogEngine, !modelId.isEmpty else { return false }
        let userPicked = hydratedKey == session.key && chosenModelFromUser
        switch activeCatalogState {
        case .unloaded, .failed:
            return !userPicked
        case .loadedNonEmpty, .loadedEmpty:
            return false
        }
    }
    private var outboundChosenModel: String {
        isDynamicChosenModelOmitted ? "" : effectiveChosenModel
    }
    private var outboundEffort: String? {
        guard let current = effectiveEffort, !current.isEmpty else { return nil }
        let targetModel = outboundChosenModel
        let validEfforts = offeredEfforts(for: targetModel)
        if isDynamicCatalogEngine {
            let userPicked = hydratedKey == session.key && chosenModelFromUser
            switch activeCatalogState {
            case .loadedNonEmpty:
                guard !validEfforts.isEmpty, validEfforts.contains(current) else { return nil }
            case .loadedEmpty:
                return nil
            case .unloaded, .failed:
                if !userPicked && isDynamicChosenModelOmitted { return nil }
                if !validEfforts.isEmpty && !validEfforts.contains(current) { return nil }
            }
        }
        return CliLaunches.resolveEffort(engine: session.engine, offered: validEfforts, preferred: current)
    }
    private var canSetOnSend: Bool { session.engine == .claude && session.liveIn == .nexbot && session.terminal != nil }
    private var runningModel: String { session.model?.trimmingCharacters(in: .whitespacesAndNewlines) ?? "" }
    private var fallbackModel: String { runningModel.isEmpty ? (activeCatalog.current ?? "") : runningModel }
    private func offeredEfforts(for modelId: String) -> [String] {
        let effectiveModel = modelId.isEmpty ? fallbackModel : modelId
        let explicit = activeCatalog.models.first { $0.id == effectiveModel }?.efforts
        if session.engine == .agy || session.engine == .zcode {
            return explicit ?? []
        }
        if let explicit, !explicit.isEmpty { return explicit }
        return CliLaunches.efforts[session.engine] ?? []
    }
    private var offered: [String] { offeredEfforts(for: effectiveChosenModel) }
    private func selectModel(_ nextModel: String) {
        if let reported = session.effort, effectiveEffort == AgentDrafts.appliedEfforts[canonicalSessionKey], effectiveEffort != reported {
            setEffort(reported)
        }
        modelSelectionVersion &+= 1
        chosenModel = nextModel
        chosenModelFromUser = true
        userExplicitlySelectedDefaultModel = nextModel.isEmpty
        let nextOffered = offeredEfforts(for: nextModel)
        if nextOffered.isEmpty {
            effort = nil
            AgentDrafts.efforts[canonicalSessionKey] = nil
        } else if session.engine == .agy || session.engine == .zcode {
            if !nextModel.isEmpty {
                let current = (effectiveEffort?.isEmpty == false ? effectiveEffort : nil)
                    ?? (session.effort?.isEmpty == false ? session.effort : nil)
                    ?? (activeCatalog.currentEffort?.isEmpty == false ? activeCatalog.currentEffort : nil)
                let calibrated = current.flatMap { CliLaunches.resolveEffort(engine: session.engine, offered: nextOffered, preferred: $0) }
                effort = calibrated
                AgentDrafts.efforts[canonicalSessionKey] = calibrated
            } else if let current = effectiveEffort, !current.isEmpty, !nextOffered.contains(current) {
                effort = nil
                AgentDrafts.efforts[canonicalSessionKey] = nil
            }
        } else if let current = effectiveEffort, !current.isEmpty, !nextOffered.contains(current) {
            let calibrated = CliLaunches.resolveEffort(engine: session.engine, offered: nextOffered, preferred: current)
            effort = calibrated
            AgentDrafts.efforts[canonicalSessionKey] = calibrated
        }
    }
    private var effortLevels: [String] { session.engine == .agy || session.engine == .zcode ? offered : CliLaunches.reasoningLevels }
    private var selectedEffort: String {
        if isDynamicCatalogEngine {
            return CliLaunches.dynamicSessionEffort(
                engine: session.engine,
                offered: offered,
                reported: session.effort,
                chosen: effectiveEffort,
                applied: AgentDrafts.appliedEfforts[canonicalSessionKey],
                catalogDefault: activeCatalog.currentEffort
            )
        }
        return CliLaunches.sessionEffort(reported: session.effort, chosen: effectiveEffort, applied: AgentDrafts.appliedEfforts[canonicalSessionKey])
    }

    private var effectivePermission: CliPermissionMode? {
        if permission?.pending == true { return permission?.mode }
        return session.permissions ?? permission?.mode
    }

    private var permissionChoice: AgentPermissionChoice? {
        let modes = CliPermissions.modes(engine: session.engine, features: features)
        guard !modes.isEmpty else { return nil }
        let takesNow = session.state == .stopped || session.managedProtocol || session.canTakeOverProtocol
        return AgentPermissionChoice(engine: session.engine, modes: modes, value: effectivePermission,
                                     pending: permission?.pending == true ? (takesNow ? "发送下一条消息时生效" : "会话下次启动时生效") : nil) { mode in
            let matchesActive: Bool
            if let active = session.permissions {
                matchesActive = (active == mode)
            } else {
                matchesActive = (permission?.pending != true && permission?.mode == mode)
            }
            let next = (mode, !matchesActive)
            permission = next
            AgentDrafts.permissions[canonicalSessionKey] = next
        }
    }
    private var pendingPermission: CliPermissionMode? { permission?.pending == true ? permission?.mode : nil }
    private func tookPermission(_ key: CliSessionKey, _ mode: CliPermissionMode) {
        let canonical = AgentSendStore.shared.canonicalKey(for: key)
        if hydratedKey.map({ AgentSendStore.shared.canonicalKey(for: $0) }) == canonical {
            permission = (mode, false)
        }
        AgentDrafts.permissions[canonical] = (mode, false)
    }

    private struct ComposerSnapshot {
        let goalBlocked: Bool
        let hasCompact: Bool
        let compactIssue: String?
        let hasPayload: Bool
        let tooLong: Bool
        let canSend: Bool
    }

    private var pastedCardStyle: PastedTextCardStyle {
        .compact
    }

    private func skillPrefix() -> String? {
        guard !skill.isEmpty else { return nil }
        // Claude's native inbox does not expand slash skills; ask for the Skill tool instead, as Web does.
        return session.engine == .claude && session.sendVia == "inbox"
            ? "请调用 Skill 工具使用「\(skill.dropFirst())」技能。" : skill
    }

    private func extraComposedBytes(skillPrefix: String?, goal: String?, hasGoal: Bool, limit: Int) -> (bytes: Int, parts: Int) {
        var bytes = 0
        var parts = 0
        if let skillPrefix, !skillPrefix.isEmpty {
            parts += 1
            bytes += PastedTextCard.cappedUTF8Count(of: skillPrefix, limit: limit)
            if bytes > limit { return (bytes, parts) }
        }
        if hasGoal, let goal {
            parts += 1
            let trimmed = goal.trimmingCharacters(in: .whitespacesAndNewlines)
            bytes += "当前目标：".utf8.count + PastedTextCard.cappedUTF8Count(of: trimmed, limit: limit)
            if bytes > limit { return (bytes, parts) }
        }
        let wrapper = "引用「」\n注释：".utf8.count
        for note in notes {
            parts += 1
            bytes += wrapper
                + PastedTextCard.cappedUTF8Count(of: note.quote, limit: limit)
                + PastedTextCard.cappedUTF8Count(of: note.body, limit: limit)
            if bytes > limit { return (bytes, parts) }
        }
        return (bytes, parts)
    }

    private func evaluateComposer() -> ComposerSnapshot {
        let hasDraft = PastedTextCard.hasNonWhitespace(draft)
        let hasGoal = goal.map(PastedTextCard.hasNonWhitespace) ?? false
        let goalBlocked = goal != nil && !hasGoal
        let compact = hasDraft ? compactInstructions : nil
        let isCompact = compact != nil
        let compactIssue: String?
        if let instructions = compact {
            if !textCards.isEmpty || !images.isEmpty || !files.isEmpty || !notes.isEmpty || goal != nil {
                compactIssue = "请单独发送压缩命令"
            } else {
                compactIssue = model.compactBlocker(session, instructions: instructions)
            }
        } else {
            compactIssue = nil
        }
        let hasPayload = !images.isEmpty || !files.isEmpty || !textCards.isEmpty
            || !skill.isEmpty || !notes.isEmpty || hasGoal || hasDraft
        let limit = CoreClient.cliMaxSendBytes
        let extra = extraComposedBytes(skillPrefix: skillPrefix(), goal: goal, hasGoal: hasGoal, limit: limit)
        let tooLong = PastedTextCard.exceedsUTF8Limit(
            extraBytes: extra.bytes,
            extraParts: extra.parts,
            draft: draft,
            hasDraft: hasDraft,
            cards: textCards,
            limit: limit
        )
        let canSend = !dictating && hasPayload && !PastedTextCard.isBareSlash(draft)
            && !goalBlocked && !tooLong && !sending && compactIssue == nil
            && !editingRevision
        return ComposerSnapshot(
            goalBlocked: goalBlocked,
            hasCompact: isCompact,
            compactIssue: compactIssue,
            hasPayload: hasPayload,
            tooLong: tooLong,
            canSend: canSend
        )
    }

    private var composedText: (String, [CliPasteRange]?) {
        let trimmedGoal = goal?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        var parts: [String] = []
        if let prefix = skillPrefix() {
            parts.append(prefix)
        }
        if !trimmedGoal.isEmpty { parts.append("当前目标：" + trimmedGoal) }
        let trimmed = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmed.isEmpty { parts.append(textCards.isEmpty ? trimmed : draft) }
        let ranges = PastedTextCard.ranges(after: parts, cards: textCards)
        for card in textCards {
            parts.append(card.text)
        }
        for n in notes {
            parts.append("引用「\(n.quote)」\n注释：\(n.body)")
        }
        return (parts.joined(separator: "\n\n"), ranges)
    }

    private func markProgrammaticDraftInsert() {
        if composerFocused {
            composerInput.finishComposing()
        }
        #if os(macOS)
        suppressPasteDetect = true
        #endif
    }

    private func setDraftProgrammatically(_ next: String) {
        if draft != next {
            markProgrammaticDraftInsert()
            draft = next
        }
    }

    private var currentSuggestion: CliSuggestion? {
        model.suggestions[session.key]
    }

    private var rawSuggestion: String {
        currentSuggestion?.text.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
    }

    private var suggestionToken: String {
        guard !rawSuggestion.isEmpty, let current = currentSuggestion else { return "" }
        return "\(session.key)\u{0}\(current.id ?? current.turnId ?? "")\u{0}\(rawSuggestion)"
    }

    private var activeSuggestion: String? {
        guard !rawSuggestion.isEmpty,
              dismissedSuggestionToken != suggestionToken,
              draft.isEmpty,
              textCards.isEmpty,
              images.isEmpty,
              files.isEmpty,
              skill.isEmpty,
              notes.isEmpty,
              goal == nil,
              !dictating,
              session.online,
              session.state != .running,
              !CliLaunches.isLaunchKey(session.key),
              !sending,
              !takingOver,
              !editingRevision,
              !model.compactBlocksMessages(session.key),
              trayPendingRequests.isEmpty,
              !hasBlockingModal else { return nil }
        if case .blocked = composerMode { return nil }
        return rawSuggestion
    }

    private func dismissSuggestion() {
        if !suggestionToken.isEmpty {
            dismissedSuggestionToken = suggestionToken
        }
        model.dismissSuggestion(for: session.key)
    }

    @discardableResult
    private func acceptSuggestion() -> Bool {
        guard let suggestion = activeSuggestion,
              draft.isEmpty,
              (AgentDrafts.texts[canonicalSessionKey] ?? "").isEmpty else { return false }
        setDraftProgrammatically(suggestion)
        dismissSuggestion()
        composerFocused = true
        return true
    }

    private func expandPastedCardToInput(_ card: PastedTextCard) {
        guard !sending else { return }
        guard textCards.contains(where: { $0.id == card.id }) else {
            if previewingPastedCard?.id == card.id { previewingPastedCard = nil }
            return
        }
        setDraftProgrammatically(PastedTextCard.appendToDraft(draft, cardText: card.text))
        textCards.removeAll { $0.id == card.id }
        if previewingPastedCard?.id == card.id { previewingPastedCard = nil }
        composerFocused = true
    }

    private func removePastedCard(_ card: PastedTextCard) {
        guard !sending else { return }
        textCards.removeAll { $0.id == card.id }
        if previewingPastedCard?.id == card.id { previewingPastedCard = nil }
    }

    @State private var pendingSettings: (key: CliSessionKey, id: String, change: CliClaudeSettings)?

    private func recordSettings(_ change: CliClaudeSettings, for key: CliSessionKey) {
        if let name = change.model {
            AgentDrafts.appliedModels[key] = name
            AgentDrafts.appliedEfforts[key] = nil
        }
        if let level = change.effort { AgentDrafts.appliedEfforts[key] = level }
        pendingSettings = nil
    }

    private func settleSettings() {
        guard let pendingSettings, pendingSettings.key == canonicalSessionKey,
              let row = queueSnapshot?.entries.first(where: { $0.id == pendingSettings.id }),
              row.status == "sent" || row.status == "confirmed" else { return }
        recordSettings(pendingSettings.change, for: pendingSettings.key)
    }

    private var queueSnapshot: CliSessionQueue? { model.queueState(for: session.key).queue }
    private var trayMessages: [AgentQueuedMessage] {
        let guided = Set(guides.filter { $0.key == session.key }.map(\.id))
        let liveEntries = (queueSnapshot?.entries ?? []).filter {
            !$0.isHiddenInQueue
                // Same as Web `isVisibleQueueEntry`: once Core takes a message it sits in the conversation.
                && ["pending", "uncertain", "failed"].contains($0.status)
                && !guided.contains($0.id)
        }
        var items = liveEntries.map(AgentQueuedMessage.init)
        if let editingQueue, !items.contains(where: { $0.entry?.id == editingQueue.id }) {
            items.append(AgentQueuedMessage(editingQueue))
        }
        let localQueue = pending.filter(\.queueSubmission)
        let known = queueSnapshot?.entries ?? []
        let matchedIDs = Set(known.compactMap(\.clientMessageId) + known.map(\.id))
        for local in localQueue {
            if matchedIDs.contains(local.id.uuidString) || (local.outboxID.map(matchedIDs.contains) == true) { continue }
            items.append(AgentQueuedMessage(local))
        }
        return items.sorted { ($0.at, $0.entry?.seq ?? Int.max) < ($1.at, $1.entry?.seq ?? Int.max) }
    }
    /// Core is delivering a message, so the next one queues behind it.
    private var handingOver: Bool {
        (queueSnapshot?.entries ?? []).contains { !$0.isHiddenInQueue && $0.status == "claimed" }
    }
    private var queuePausedNotice: Bool {
        guard let queue = queueSnapshot, queue.paused else { return false }
        if queue.compactEntry?.status == "uncertain" && queue.pauseReason == "uncertain" { return false }
        if queue.pauseReason == "uncertain" {
            return trayMessages.contains { $0.entry == nil || $0.entry?.status == "pending" } || queue.compactEntry?.status == "pending"
        }
        return !trayMessages.isEmpty || queue.compactEntry?.status == "pending"
    }
    private var hasQueueTray: Bool { !trayMessages.isEmpty || queuePausedNotice || !queueError.isEmpty }
    private var hasCompactStatus: Bool { model.queues[session.key]?.compactEntry != nil }
    private var showCompanions: Bool {
        !hideCompanions
            && ComposerCompanionsPref.isEnabled(raw: companionsRaw)
            && composerWideEnough
            && !hasQueueTray
            && !hasCompactStatus
    }

    private var trayPendingRequests: [CliRequestRecord] { model.cards(session.key).filter { model.cardState($0) == .pending } }
    private var traySteerQuestionId: String? {
        guard canSetOnSend, session.state == .running || session.state == .waiting else { return nil }
        guard trayPendingRequests.count == 1, let question = trayPendingRequests.first?.view,
              question.kind == .question, question.tool == "AskUserQuestion" else { return nil }
        return question.id
    }
    private var trayInterruptWaiting: Bool { canSetOnSend && session.state == .waiting && trayPendingRequests.isEmpty }
    private var trayCanSteer: Bool {
        guard session.online, !model.compactBlocksMessages(session.key), queueSnapshot?.paused != true else { return false }
        if traySteerQuestionId != nil || trayInterruptWaiting { return true }
        guard trayPendingRequests.isEmpty, session.state == .running else { return false }
        let claudeInbox = session.engine == .claude && session.sendVia == "inbox" && features.contains("inboxSteer")
        return (session.liveIn == .nexbot && session.terminal != nil) || session.managedProtocol || claudeInbox
    }
    private var traySteerLabel: String? {
        guard trayCanSteer else { return nil }
        return traySteerQuestionId != nil ? "取消提问并引导" : trayInterruptWaiting ? "中断并引导" : "引导"
    }

    private func runQueueAction(_ action: @escaping @MainActor () async throws -> Void) {
        let targetKey = canonicalSessionKey
        let state = AgentSendStore.shared.state(for: targetKey)
        guard !state.sending else { return }
        let lockToken = UUID()
        state.activeSendTokens.insert(lockToken)
        queueError = ""
        Task {
            defer { AgentSendStore.shared.releaseSendLock(lockToken, sourceState: state, targetKey: targetKey) }
            do { try await action() } catch { queueError = CliErrorText.text(for: error, fallback: "操作失败") }
        }
    }

    private func steerQueuedFromTray(_ entry: CliQueuedEntry) {
        guard !sending, trayCanSteer, !entry.isHiddenInQueue else { return }
        let items = model.transcript(session.key).items
        let at = Int(Date().timeIntervalSince1970 * 1000)
        let turn = CliTranscript.conversation(items, active: session.state == .running || session.state == .waiting).last
        let sessionGuides = guides.filter { $0.key == session.key }
        let guide = AgentGuide(
            key: session.key,
            entry: entry,
            at: at,
            known: Set(items.map(\.id)),
            tail: AgentGuide.capture(turn, id: entry.id, at: at, guides: sessionGuides)
        )
        let questionId = traySteerQuestionId
        let interrupt = trayInterruptWaiting
        if session.engine != .codex { guides.append(guide) }
        runQueueAction {
            do {
                let sent = try await model.steerQueued(entry, in: guide.key, questionId: questionId, interruptWaiting: interrupt)
                if sent.status == "pending" || sent.status == "failed" || sent.status == "uncertain" { guides.removeAll { $0.id == entry.id } }
                else if let index = guides.firstIndex(where: { $0.id == entry.id }) { guides[index].deliveryStatus = sent.status }
            } catch {
                guides.removeAll { $0.id == entry.id && $0.key == guide.key }
                throw error
            }
        }
    }

    private func retryQueuedFromTray(_ entry: CliQueuedEntry) {
        guard !sending, session.online, !entry.isHiddenInQueue else { return }
        let sourceKey = session.key
        let requestedKey = canonicalSessionKey
        let shouldContinue = session.state == .stopped || entry.errorCode == "stopped"
        runQueueAction {
            AgentSendStore.shared.existingState(for: requestedKey)?.error = ""
            var targetKey = requestedKey
            if shouldContinue {
                let nextKey = try await model.continueSession(requestedKey)
                let postCanonical = AgentSendStore.shared.canonicalKey(for: requestedKey)
                if postCanonical == requestedKey && nextKey != requestedKey {
                    AgentDrafts.adopt(from: requestedKey, to: nextKey)
                    targetKey = AgentSendStore.shared.canonicalKey(for: nextKey)
                } else {
                    targetKey = postCanonical
                }
            }
            try await model.editQueued(entry, text: entry.text)
            if editingQueue?.id == entry.id { editingQueue = nil }
            try await model.resumeQueue(targetKey)
            _ = await model.refreshQueueAuthoritative(targetKey)
            if targetKey != sourceKey && (shouldFollowRekey(sourceKey) || shouldFollowRekey(requestedKey)) {
                onKeyChange(targetKey)
            }
        }
    }

    private func resumeQueueFromTray() {
        let failedOnly = queueSnapshot?.pauseReason == "failed"
            && !trayMessages.contains { $0.entry == nil || $0.entry?.status == "pending" }
        if failedOnly, let headFailed = queueSnapshot?.entries.first(where: { !$0.isHiddenInQueue && $0.status == "failed" }) {
            retryQueuedFromTray(headFailed)
            return
        }
        let sourceKey = session.key
        let requestedKey = canonicalSessionKey
        let shouldContinue = session.state == .stopped
        runQueueAction {
            AgentSendStore.shared.existingState(for: requestedKey)?.error = ""
            var targetKey = requestedKey
            if shouldContinue {
                let nextKey = try await model.continueSession(requestedKey)
                let postCanonical = AgentSendStore.shared.canonicalKey(for: requestedKey)
                if postCanonical == requestedKey && nextKey != requestedKey {
                    AgentDrafts.adopt(from: requestedKey, to: nextKey)
                    targetKey = AgentSendStore.shared.canonicalKey(for: nextKey)
                } else {
                    targetKey = postCanonical
                }
            }
            try await model.resumeQueue(targetKey)
            _ = await model.refreshQueueAuthoritative(targetKey)
            if targetKey != sourceKey && (shouldFollowRekey(sourceKey) || shouldFollowRekey(requestedKey)) {
                onKeyChange(targetKey)
            }
        }
    }

    private var composerMainStack: some View {
        let state = evaluateComposer()
        return VStack(alignment: .leading, spacing: 6) {
            VStack(spacing: 0) {
                if hasQueueTray {
                    AgentQueueTray(
                        messages: trayMessages,
                        queue: queueSnapshot,
                        pausedNotice: queuePausedNotice,
                        online: session.online,
                        codex: session.engine == .codex,
                        sending: sending,
                        revisionActive: editingRevision,
                        editing: $editingQueue,
                        editedText: $editedQueueText,
                        queueError: $queueError,
                        steerLabel: traySteerLabel,
                        onSteer: { steerQueuedFromTray($0) },
                        onRetry: { retryQueuedFromTray($0) },
                        onSaveEdit: {
                            guard let original = editingQueue else { return }
                            let value = AgentQueuedMessage.composeEdit(draft: editedQueueText, original: original.text)
                            guard !value.isEmpty else { return }
                            guard CliCompact.instructions(in: value, engine: session.engine) == nil else {
                                queueError = "请在输入框单独发送压缩命令"
                                return
                            }
                            runQueueAction {
                                try await model.editQueued(original, text: value)
                                editingQueue = nil
                            }
                        },
                        onWithdraw: { target in
                            runQueueAction {
                                try await model.withdrawQueued(target, in: session.key)
                                if editingQueue?.id == target.id { editingQueue = nil }
                            }
                        },
                        onOpenInSide: onOpenInSide.map { openSide in
                            { target in
                                runQueueAction {
                                    try await model.withdrawQueued(target, in: session.key)
                                    if editingQueue?.id == target.id { editingQueue = nil }
                                    openSide(target.text)
                                }
                            }
                        },
                        onResume: {
                            resumeQueueFromTray()
                        }
                    )
                    .padding(.horizontal, 10)
                    #if os(macOS)
                    .padding(.bottom, -18)
                    #else
                    .padding(.bottom, -14)
                    #endif
                    .zIndex(1)
                }
                composerCard(running: canStop, stopped: session.state == .stopped, state: state)
                    #if os(iOS)
                    .iosKeyboardDismissScope(bridge: focusBridge)
                    .onGeometryChange(for: CGFloat.self) { $0.frame(in: .named(AgentConversationSpace.name)).minY } action: { value in
                        let rounded = value.rounded()
                        contextOverlay.anchorCache.composerTopY = rounded
                        if contextOpen, contextOverlay.composerTopY.wrappedValue != rounded {
                            contextOverlay.composerTopY.wrappedValue = rounded
                        }
                    }
                    #endif
                    .zIndex(2)
                #if os(iOS)
                if showPhotoTray {
                    InlinePhotoTray(
                        maxCount: max(0, ChatAttachment.maxCount - images.count),
                        disabled: sending || state.hasCompact,
                        onSend: { picked in
                            appendAndSendPickedPhotos(picked)
                        },
                        onError: { setSessionError($0, for: session.key) },
                        onClose: { showPhotoTray = false }
                    )
                    .padding(.top, 6)
                    .transition(.move(edge: .bottom).combined(with: .opacity))
                }
                #endif
            }
            let compactError = sending || model.hasCompact(session.key) ? nil : state.compactIssue
            let generalError = compactError ?? (error.isEmpty ? nil : error)
            let failedList = failedSubmissions
            if generalError != nil || !failedList.isEmpty {
                VStack(alignment: .leading, spacing: 4) {
                    if let generalError {
                        Text(generalError)
                            .font(.caption)
                            .foregroundStyle(Theme.danger)
                    }
                    ForEach(failedList) { failed in
                        let needsSummary = !failed.restoredIntoComposer || failed.fingerprint != currentFingerprint
                        let summary = needsSummary ? AgentQueuedMessage.previewText(failed.preview) : ""
                        HStack(spacing: 8) {
                            Text(summary.isEmpty ? failed.errorMessage : "\(failed.errorMessage)（\(summary)）")
                                .font(.caption)
                                .foregroundStyle(Theme.danger)
                                .lineLimit(2)
                            if !sending && !takingOver && !dictating && !editingRevision {
                                Button("重试") { retryFailedSubmission(id: failed.clientMessageId) }
                                    .font(.caption.weight(.medium))
                                    .buttonStyle(.plain)
                                    .foregroundStyle(Theme.nexAgentAccent)
                            }
                            if !sending && !takingOver {
                                Button("放弃") { dismissFailedSubmission(id: failed.clientMessageId) }
                                    .font(.caption)
                                    .buttonStyle(.plain)
                                    .foregroundStyle(Theme.nexAgentMuted)
                            }
                        }
                    }
                }
                .padding(.horizontal, 4)
            }
        }
        .frame(maxWidth: 820)
        .frame(maxWidth: .infinity)
        .onGeometryChange(for: Bool.self) { $0.size.width >= 380 } action: { next in
            if composerWideEnough != next { composerWideEnough = next }
        }
        #if os(macOS)
        .padding(.horizontal, 18).padding(.top, showCompanions ? 24 : 4).padding(.bottom, 14)
        #else
        .padding(.horizontal, AgentSessionLayout.isPhone ? 9 : 16)
        .padding(.top, showCompanions ? (AgentSessionLayout.isPhone ? 16 : 22) : 4)
        .padding(.bottom, AgentSessionLayout.isPhone ? iosBottomPadding : 10)
        #endif
    }

    private func syncComposerDraftFromStore(for targetKey: CliSessionKey, includeGoal: Bool = false) {
        let canonical = AgentSendStore.shared.canonicalKey(for: targetKey)
        let storedText = AgentDrafts.texts[canonical] ?? ""
        let storedImages = AgentDrafts.images[canonical] ?? []
        let storedFiles = AgentDrafts.files[canonical] ?? []
        let storedCards = AgentDrafts.textCards[canonical] ?? []
        let storedNotes = AgentDrafts.notes[canonical] ?? []
        let storedSkill = AgentDrafts.skills[canonical] ?? AgentSendStore.shared.existingState(for: canonical)?.restoredSkill ?? ""
        syncedKey = targetKey
        syncedDraft = storedText
        syncedImages = storedImages
        syncedFiles = storedFiles
        syncedTextCards = storedCards
        syncedNotes = storedNotes
        syncedSkill = storedSkill
        lastLocalPublishedFingerprint = nil
        lastLocalPublishedDraftVersion = nil
        if includeGoal {
            let storedGoal = AgentDrafts.goals[canonical]
            syncedGoal = storedGoal
            goal = storedGoal
        }
        setDraftProgrammatically(storedText)
        images = storedImages
        files = storedFiles
        textCards = storedCards
        notes = storedNotes
        skill = storedSkill
        if let previewId = previewingPastedCard?.id, !storedCards.contains(where: { $0.id == previewId }) {
            previewingPastedCard = nil
        }
    }

    private func publishLocalDraftSnapshot(previousText: String? = nil) {
        let canonical = canonicalSessionKey
        let previousCanonicalFP = AgentDrafts.hasComposerContent(for: canonical)
            ? AgentDrafts.composerFingerprint(for: canonical)
            : nil
        syncedKey = session.key
        syncedDraft = draft
        syncedImages = images
        syncedFiles = files
        syncedTextCards = textCards
        syncedNotes = notes
        syncedSkill = skill
        syncedGoal = goal
        let storedText = AgentDrafts.texts[canonical] ?? ""
        let nextEditedAt: Date? = {
            guard !draft.isEmpty else { return nil }
            if previousText != nil && draft != storedText { return Date() }
            return AgentDrafts.editedAt[canonical] ?? Date()
        }()
        AgentDrafts.publishComposerSnapshot(
            for: canonical,
            text: draft,
            editedAt: nextEditedAt,
            skill: skill,
            images: images,
            files: files,
            cards: textCards,
            notes: notes,
            goal: goal
        )
        if let previousText, draft != storedText {
            // Empty <-> non-empty flips `draftPresence.nonempty`; only bump the nonce to restart an expired renew task.
            let needsRenew = !draft.isEmpty && !previousText.isEmpty
                && (reportedDraftKey != session.key || draftRenewTask == nil)
                && model.hasAttention && model.connected
                && !CliLaunches.isLaunchKey(session.key) && composerVisible
            if needsRenew {
                draftEditNonce &+= 1
            }
        }
        if let existing = AgentSendStore.shared.existingState(for: canonical) {
            existing.restoredSkill = skill.isEmpty ? nil : skill
        } else if !skill.isEmpty {
            AgentSendStore.shared.state(for: canonical).restoredSkill = skill
        }
        let nextDraftVersion = AgentSendStore.shared.bumpDraftVersion(for: canonical)
        let publishedHasContent = !draft.isEmpty || !skill.isEmpty || !images.isEmpty
            || !files.isEmpty || !textCards.isEmpty || !notes.isEmpty || goal != nil
        if publishedHasContent {
            AgentSendStore.shared.recordClearedFingerprint(nil, for: canonical)
            lastLocalPublishedFingerprint = currentFingerprint
            lastLocalPublishedDraftVersion = nextDraftVersion
        } else {
            if let previousCanonicalFP {
                AgentSendStore.shared.recordClearedFingerprint(previousCanonicalFP, for: canonical)
            }
            lastLocalPublishedFingerprint = nil
            lastLocalPublishedDraftVersion = nil
        }
    }

    private func preserveLocalDraftIfSharedEmpty(for previousKey: CliSessionKey) {
        guard hydratedKey == previousKey,
              hydratedWorkspaceEpoch == AgentSendStore.shared.workspaceEpoch else { return }
        let canonical = AgentSendStore.shared.canonicalKey(for: model.resolvedRekeyTarget(for: previousKey))
        let hasLocalDraft = !draft.isEmpty || !skill.isEmpty || !images.isEmpty
            || !files.isEmpty || !textCards.isEmpty || !notes.isEmpty || goal != nil
        let meta = AgentSendStore.shared.draftMetadata(for: canonical)
        guard hasLocalDraft,
              !model.isSessionKeyDeleted(canonical),
              !AgentDrafts.hasComposerContent(for: canonical),
              AgentSendStore.shared.existingState(for: canonical)?.invalidated != true,
              let publishedFP = lastLocalPublishedFingerprint,
              publishedFP == currentFingerprint,
              let pubVer = lastLocalPublishedDraftVersion else { return }
        let blockedByPendingDirective: Bool = {
            guard meta.lastSyncNonce != lastObservedSyncNonce else { return false }
            switch meta.lastSyncDirective {
            case .clearIfMatching(_, let expectedFP):
                return expectedFP == publishedFP
            case .clearDraftTextIfMatching(_, let expectedDraft):
                return expectedDraft == draft
            case .restoreFromStore, nil:
                return false
            }
        }()
        guard !blockedByPendingDirective,
              meta.lastClearedFingerprint != publishedFP,
              meta.draftVersion > pubVer else { return }
        AgentDrafts.publishComposerSnapshot(
            for: canonical,
            text: draft,
            editedAt: draft.isEmpty ? nil : (AgentDrafts.editedAt[canonical] ?? Date()),
            skill: skill,
            images: images,
            files: files,
            cards: textCards,
            notes: notes,
            goal: goal
        )
        if let existing = AgentSendStore.shared.existingState(for: canonical) {
            existing.restoredSkill = skill.isEmpty ? nil : skill
        } else if !skill.isEmpty {
            AgentSendStore.shared.state(for: canonical).restoredSkill = skill
        }
        AgentSendStore.shared.recordClearedFingerprint(nil, for: canonical)
        AgentSendStore.shared.bumpDraftVersion(for: canonical)
        lastLocalPublishedFingerprint = nil
        lastLocalPublishedDraftVersion = nil
    }

    private var composerWithDraftObservers: some View {
        composerMainStack
        .onAppear {
            #if os(iOS)
            focusBridge.register(owner: composerInput, input: composerInput) {
                composerInput.cancelPendingFocus()
                composerFocused = false
            }
            #endif
            AgentDrafts.adopt(from: model.launchedFrom[session.key], to: session.key)
            let canonical = canonicalSessionKey
            let scope = currentCatalogScope
            if catalogScope != scope {
                let cached = model.cachedModels(deviceId: session.deviceId, engine: session.engine, accountId: activeAccountID)
                catalog = cached ?? CliModelCatalog(models: [])
                catalogScope = scope
                catalogState = (cached?.models.isEmpty == false) ? .loadedNonEmpty : .unloaded
            }
            syncComposerDraftFromStore(for: session.key, includeGoal: true)
            effort = AgentDrafts.efforts[canonical]
            chosenModel = AgentDrafts.models[canonical] ?? ""
            chosenModelFromUser = false
            userExplicitlySelectedDefaultModel = false
            modelSelectionVersion &+= 1
            permission = AgentDrafts.permissions[canonical]
            hydratedKey = session.key
            hydratedWorkspaceEpoch = AgentSendStore.shared.workspaceEpoch
            lastObservedSyncNonce = AgentSendStore.shared.draftMetadata(for: canonical).lastSyncNonce
            if autoFocus { composerFocused = true }
        }
        .onChange(of: session.key) { previousKey, nextKey in
            preserveLocalDraftIfSharedEmpty(for: previousKey)
            showingSkills = false
            dismissedSuggestionToken = ""
            #if os(iOS)
            contextOpen = false
            showPhotoTray = false
            #endif
            AgentDrafts.adopt(from: model.launchedFrom[nextKey], to: nextKey)
            let canonical = AgentSendStore.shared.canonicalKey(for: nextKey)
            syncComposerDraftFromStore(for: nextKey, includeGoal: true)
            effort = AgentDrafts.efforts[canonical]
            chosenModel = AgentDrafts.models[canonical] ?? ""
            chosenModelFromUser = false
            userExplicitlySelectedDefaultModel = false
            modelSelectionVersion &+= 1
            permission = AgentDrafts.permissions[canonical]
            hydratedKey = nextKey
            hydratedWorkspaceEpoch = AgentSendStore.shared.workspaceEpoch
            lastObservedSyncNonce = AgentSendStore.shared.draftMetadata(for: canonical).lastSyncNonce
        }
        .onChange(of: pastedCardAction) { _, requested in
            guard let requested else { return }
            pastedCardAction = nil
            guard !sending else { return }
            switch requested {
            case .expand(let id):
                if let card = textCards.first(where: { $0.id == id }) { expandPastedCardToInput(card) }
            case .remove(let id):
                if let card = textCards.first(where: { $0.id == id }) { removePastedCard(card) }
            }
        }
        .onChange(of: session.permissions) { _, active in
            if let active, permission?.pending == true, permission?.mode == active {
                tookPermission(session.key, active)
            }
        }
        .onChange(of: discussionFocusRequest) { _, _ in
            if !editingRevision { composerFocused = true }
        }
        .onChange(of: editingRevision) { _, editing in
            if editing { composerFocused = false }
        }
        .onChange(of: draft) { previous, text in
            guard hydratedKey == session.key else { return }
            let composing = composerFocused && composerInput.composing
            #if os(macOS)
            if suppressPasteDetect {
                suppressPasteDetect = false
            } else if !dictating, !composing, let pasted = PastedTextCard.detectInsertedPaste(old: previous, new: text) {
                suppressPasteDetect = true
                draft = previous
                textCards.append(PastedTextCard(text: pasted))
                return
            }
            #endif
            if syncedKey == session.key && text == syncedDraft {
                return
            }
            #if os(iOS)
            if composerFocused && contextOpen && text != previous {
                contextOpen = false
            }
            #endif
            publishLocalDraftSnapshot(previousText: previous)
            if !composing && (canListSkills || !session.commands.isEmpty) && previous.isEmpty && text.hasPrefix("/") &&
                text.prefix(130).count <= 129 && !text.contains(where: \.isWhitespace) && !showingSkills && composerFocused {
                slashSearch = true
                skillQuery = String(text.dropFirst())
                showingSkills = true
            }
        }
        .onChange(of: textCards) { _, value in
            guard hydratedKey == session.key else { return }
            if syncedKey == session.key && value == syncedTextCards { return }
            publishLocalDraftSnapshot()
        }
    }

    private var composerWithSendSyncObservers: some View {
        composerWithDraftObservers
        .onChange(of: currentSyncNonce) { _, nextNonce in
            guard hydratedKey == session.key, nextNonce > 0, nextNonce != lastObservedSyncNonce else { return }
            lastObservedSyncNonce = nextNonce
            let canonical = canonicalSessionKey
            let localEmpty = draft.isEmpty && images.isEmpty && files.isEmpty && textCards.isEmpty && notes.isEmpty && skill.isEmpty
                && (goal == nil || goal == AgentDrafts.goals[canonical])
            switch AgentSendStore.shared.draftMetadata(for: canonical).lastSyncDirective
                ?? AgentSendStore.shared.existingState(for: canonical)?.syncDirective {
            case .clearIfMatching(let nonce, let expectedFingerprint) where nonce == nextNonce:
                // Sibling window clear: only clear if this window's composer still holds the exact submitted payload.
                if currentFingerprint == expectedFingerprint {
                    syncedKey = session.key
                    syncedDraft = ""
                    syncedImages = []
                    syncedFiles = []
                    syncedTextCards = []
                    syncedNotes = []
                    syncedSkill = ""
                    lastLocalPublishedFingerprint = nil
                    lastLocalPublishedDraftVersion = nil
                    setDraftProgrammatically("")
                    skill = ""
                    images = []
                    files = []
                    textCards = []
                    previewingPastedCard = nil
                    notes = []
                }
            case .clearDraftTextIfMatching(let nonce, let expectedDraft) where nonce == nextNonce:
                if draft == expectedDraft {
                    syncedKey = session.key
                    syncedDraft = ""
                    lastLocalPublishedFingerprint = nil
                    lastLocalPublishedDraftVersion = nil
                    setDraftProgrammatically("")
                }
            case .restoreFromStore(let nonce) where nonce == nextNonce:
                // Failure restore must never overwrite unsaved concurrent typing D in a sibling window.
                if localEmpty {
                    syncComposerDraftFromStore(for: session.key)
                }
            default:
                if localEmpty {
                    syncComposerDraftFromStore(for: session.key)
                }
            }
        }
        .onChange(of: images) { _, value in
            guard hydratedKey == session.key else { return }
            if syncedKey == session.key && value == syncedImages { return }
            publishLocalDraftSnapshot()
        }
        .onChange(of: files) { _, value in
            guard hydratedKey == session.key else { return }
            if syncedKey == session.key && value == syncedFiles { return }
            publishLocalDraftSnapshot()
        }
        .onChange(of: notes) { _, value in
            guard hydratedKey == session.key else { return }
            if syncedKey == session.key && value == syncedNotes { return }
            publishLocalDraftSnapshot()
        }
        .onChange(of: skill) { _, value in
            guard hydratedKey == session.key else { return }
            if syncedKey == session.key && value == syncedSkill { return }
            publishLocalDraftSnapshot()
        }
        .onChange(of: goal) { _, value in
            guard hydratedKey == session.key else { return }
            if syncedKey == session.key && value == syncedGoal { return }
            publishLocalDraftSnapshot()
        }
    }

    var body: some View {
        let draftPresence = DraftPresenceState(
            key: session.key,
            nonempty: !draft.isEmpty,
            ready: model.hasAttention && model.connected && !CliLaunches.isLaunchKey(session.key),
            visible: composerVisible,
            editNonce: draftEditNonce
        )
        composerWithSendSyncObservers
        .onChange(of: queueSnapshot?.entries.map { "\($0.id):\($0.status)" } ?? []) { _, _ in
            settleSettings()
            guard let entries = queueSnapshot?.entries, !guides.isEmpty else { return }
            let dropped = Set(entries.filter { $0.status == "uncertain" || $0.status == "withdrawn" }.map(\.id))
            if !dropped.isEmpty {
                guides.removeAll { $0.key == session.key && dropped.contains($0.id) }
            }
        }
        .onChange(of: chosenModel) { _, name in
            guard hydratedKey == session.key else { return }
            AgentDrafts.models[canonicalSessionKey] = name.isEmpty ? nil : name
        }
        .onChange(of: notes.isEmpty) { _, empty in
            if empty {
                showingNotesPopover = false
                editingNoteId = nil
            }
        }
        .sheet(isPresented: $showingSkills) {
            ChatSkillPicker(
                load: {
                    guard canListSkills else { return [] }
                    let rows = try await model.skills(deviceId: session.deviceId, engine: session.engine, cwd: session.cwd, key: session.key)
                    return slashSearch ? rows : rows.filter { !$0.isCommand }
                },
                initialQuery: skillQuery,
                slash: slashSearch,
                commands: session.commands
            ) { picked in
                if picked.isCommand {
                    // a command is the message itself
                    setDraftProgrammatically(picked.adding(to: slashSearch ? "" : draft, engine: session.engine))
                } else {
                    skill = (session.engine == .codex ? "$" : "/") + picked.name
                    if slashSearch { setDraftProgrammatically("") }
                }
                skillQuery = ""
                composerFocused = true
            }
        }
        .modifier(CliAccountSwitchDialogsModifier(controller: accountSwitcher, model: model, session: session) { msg in
            setSessionError(msg, for: session.key)
        })
        .task(id: "\(session.deviceId)\n\(session.engine.rawValue)\n\(canSetOnResume || canSetOnSend)\n\(activeAccountID ?? "")\n\(session.online)\n\(deviceOnline)\n\(canListModels)\n\(catalogInvalidationGen)") {
            await reloadModels()
        }
        .onChange(of: draftPresence, initial: true) { _, state in
            syncDraftPresence(state)
        }
        #if os(iOS)
        .onChange(of: contextOverlay.compactRequestNonce) { _, _ in
            Task { await requestCompact() }
        }
        #endif
        .onDisappear {
            #if os(iOS)
            focusBridge.unregister(owner: composerInput)
            #endif
            preserveLocalDraftIfSharedEmpty(for: session.key)
            clearDraftPresence(sendFalse: model.hasAttention && model.connected)
        }
    }

    private var contextPanel: Binding<Bool>? {
        #if os(iOS)
        return contextOverlay.open
        #else
        return nil
        #endif
    }

    #if os(iOS)
    /// Anchored to the model chip like Web's menu: a popover on iPad, a sheet on iPhone.
    private var modelOptions: some View {
        let regular = horizontalSizeClass == .regular
        let canSwitchAccounts = sessionAccounts.count > 1
        return AgentComposerModelOptions(
            catalog: activeCatalog,
            model: Binding(get: { chosenModel }, set: { selectModel($0) }),
            fallback: fallbackModel,
            hasRunningModel: !runningModel.isEmpty,
            dynamicCatalog: isDynamicCatalogEngine,
            catalogState: activeCatalogState,
            levels: effortLevels,
            selection: selectedEffort,
            chooseEffort: setEffort,
            isPopover: regular,
            loading: loadingModels,
            error: modelError,
            disabled: modelPickerDisabled,
            note: modelPickerNote,
            onRetry: { Task { await reloadModels() } },
            accounts: canSwitchAccounts ? sessionAccounts : [],
            activeAccount: canSwitchAccounts ? activeSessionAccount : nil,
            onSwitchAccount: canSwitchAccounts ? { acc in
                Task {
                    await accountSwitcher.switchAccount(model: model, sessionKey: session.key, to: acc) { msg in
                        setSessionError(msg, for: session.key)
                    }
                }
            } : nil,
            onManageAccounts: canSwitchAccounts ? { accountSwitcher.managing = true } : nil
        )
    }
    #endif

    private func syncDraftPresence(_ state: DraftPresenceState) {
        let canonical = AgentSendStore.shared.canonicalKey(for: state.key)
        let remaining: TimeInterval = {
            guard state.ready, state.nonempty, state.visible,
                  let editedAt = AgentDrafts.editedAt[canonical] else { return 0 }
            return Self.draftActiveWindow - Date().timeIntervalSince(editedAt)
        }()
        if let previous = reportedDraftKey, previous != state.key || remaining <= 0 {
            clearDraftPresence(sendFalse: model.hasAttention && model.connected)
        }
        guard remaining > 0 else { return }
        if reportedDraftKey == state.key, draftRenewTask != nil { return }
        let targetKey = state.key
        reportedDraftKey = targetKey
        let client = self.client
        draftRenewTask?.cancel()
        draftRenewTask = Task {
            while !Task.isCancelled {
                let liveCanonical = AgentSendStore.shared.canonicalKey(for: targetKey)
                let left = Self.draftActiveWindow - Date().timeIntervalSince(AgentDrafts.editedAt[liveCanonical] ?? .distantPast)
                if left <= 0 {
                    if reportedDraftKey == targetKey {
                        reportedDraftKey = nil
                        draftRenewTask = nil
                        if model.hasAttention && model.connected {
                            _ = try? await client.reportDraft(key: targetKey, active: false)
                        }
                    }
                    return
                }
                _ = try? await client.reportDraft(key: targetKey, active: true)
                let waitSec = min(Self.draftRenewInterval, left)
                do { try await Task.sleep(for: .seconds(waitSec)) } catch { return }
            }
        }
    }

    private func clearDraftPresence(sendFalse: Bool) {
        draftRenewTask?.cancel()
        draftRenewTask = nil
        guard let previous = reportedDraftKey else { return }
        reportedDraftKey = nil
        guard sendFalse else { return }
        let client = self.client
        Task { _ = try? await client.reportDraft(key: previous, active: false) }
    }

    private func composerCard(running: Bool, stopped: Bool, state: ComposerSnapshot) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            if let entry = model.queueState(for: session.key).queue?.compactEntry {
                AgentCompactStatus(model: model, session: session, entry: entry, error: errorBinding).disabled(sending)
            }
            // 1. Attachments first, as on Web: pasted text cards, images and videos, files
            if !textCards.isEmpty || !images.isEmpty || !files.isEmpty {
                VStack(alignment: .leading, spacing: 6) {
                    PastedTextCardStrip(
                        cards: textCards,
                        surface: .nexAgent,
                        style: pastedCardStyle,
                        selectedID: previewingPastedCard?.id,
                        disabled: sending,
                        onPreview: onPreviewPastedCard,
                        onShowInInput: expandPastedCardToInput,
                        onRemove: removePastedCard
                    )
                    AgentImageDrafts(images: $images)
                    if !files.isEmpty {
                        ScrollView(.horizontal, showsIndicators: false) {
                            HStack(spacing: 6) {
                                ForEach(files) { file in
                                    HStack(spacing: 5) {
                                        Image(systemName: "paperclip").font(.system(size: 11)).foregroundStyle(Theme.nexAgentMuted)
                                        Text(file.name).font(Theme.font(11.5)).foregroundStyle(Theme.nexAgentInk).lineLimit(1)
                                        Button { files.removeAll { $0.id == file.id } } label: {
                                            Image(systemName: "xmark").font(.system(size: 9.5, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted)
                                        }
                                        .chatPress()
                                        .accessibilityLabel("移除附件")
                                    }
                                    .padding(.horizontal, 8).padding(.vertical, 5)
                                    .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                                }
                            }
                        }
                    }
                }
                .padding(.horizontal, 12).padding(.top, 8)
            }

            // 2. Goal Mode inset bar
            if let currentGoal = goal {
                HStack(spacing: 8) {
                    Image(systemName: "target").font(.system(size: 13)).foregroundStyle(Theme.nexAgentAccent)
                    Text("目标").font(Theme.font(12, weight: .semibold)).foregroundStyle(Theme.nexAgentAccent)
                    TextField("想持续完成什么？", text: Binding(get: { currentGoal }, set: { goal = $0 }))
                        .textFieldStyle(.plain)
                        .font(Theme.font(12.5))
                    Button { goal = nil } label: {
                        Image(systemName: "xmark").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted)
                    }
                    .chatPress()
                    .accessibilityLabel("退出目标模式")
                }
                .padding(.horizontal, 10).padding(.vertical, 6)
                .background(Theme.nexAgentSoft, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                .padding(.horizontal, 10).padding(.top, 8)
            }

            // 3. Skill and notes chips right above the text, as on Web
            if !skill.isEmpty || !notes.isEmpty {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 6) {
                        if !skill.isEmpty {
                            Button { skill = "" } label: {
                                HStack(spacing: 5) {
                                    Text(skill).font(Theme.font(12.5, weight: .medium)).lineLimit(1)
                                    Image(systemName: "xmark").font(.system(size: 9.5, weight: .semibold))
                                }
                                .foregroundStyle(Theme.nexAgentAccent)
                                .padding(.horizontal, 10).frame(height: 28)
                                .background(Theme.nexAgentSoft, in: Capsule())
                                .contentShape(Capsule())
                            }
                            .chatPress()
                            .accessibilityLabel("移除技能 \(skill)")
                        }
                        if !notes.isEmpty {
                            HStack(spacing: 3) {
                                Button {
                                    editingNoteId = nil
                                    showingNotesPopover.toggle()
                                } label: {
                                    Label("\(notes.count) 条注释", systemImage: "text.bubble")
                                        .font(Theme.font(12.5, weight: .medium))
                                }
                                .popover(isPresented: $showingNotesPopover, arrowEdge: .bottom) { composerNotesPopover }
                                Button {
                                    clearComposerNotes()
                                } label: {
                                    Image(systemName: "xmark.circle.fill").frame(width: 26, height: 26).hitSlop()
                                }
                                .accessibilityLabel("清除待发送注释")
                                .help("清除待发送注释")
                            }
                            .chatPress()
                            .padding(.leading, 10).padding(.trailing, 2)
                            .background(Theme.nexAgentSurface, in: Capsule())
                            .overlay(Capsule().strokeBorder(Theme.nexAgentBorderStrong).allowsHitTesting(false))
                        }
                    }
                }
                .padding(.horizontal, 12).padding(.top, 8)
            }

            // Text input + action bar (morphs inline during voice dictation)
            DictationComposerMorph(controller: dictation, accent: Theme.nexAgentAccent, canSend: !sending && !state.tooLong, floating: floating) {
                VStack(spacing: 0) {
                    #if os(iOS)
                    IOSComposerTextView(
                        prompt: activeSuggestion == nil ? (stopped ? "输入消息以继续会话…" : "发消息，或输入 / 选择命令和技能") : "",
                        text: $draft,
                        isFocused: $composerFocused,
                        input: composerInput,
                        fontSize: AgentSessionLayout.isPhone ? 15 : 14,
                        lineLimitRange: (AgentSessionLayout.isPhone || activeSuggestion != nil) ? 2...6 : 1...6,
                        minimumHeight: AgentSessionLayout.isPhone ? 48 : 24,
                        onSubmit: {
                            if !dictating && !composerInput.composing { triggerSend() }
                        },
                        onTab: {
                            guard !showingSkills && !composerInput.composing else { return false }
                            return acceptSuggestion()
                        },
                        onEscape: {
                            guard activeSuggestion != nil && !showingSkills && !composerInput.composing else { return false }
                            dismissSuggestion()
                            return true
                        },
                        onPasteLongText: { longText in
                            textCards.append(PastedTextCard(text: longText))
                            return true
                        },
                        onPasteImage: { data, name in
                            var err = AgentSendStore.shared.existingState(for: session.key)?.error ?? ""
                            AgentComposerAdd.append(name: name, bytes: data, to: &images, error: &err)
                            setSessionError(err, for: session.key)
                        }
                    )
                        .padding(.horizontal, AgentSessionLayout.isPhone ? 18 : 14)
                        .padding(.top, AgentSessionLayout.isPhone ? 14 : 10)
                        .padding(.bottom, AgentSessionLayout.isPhone ? 2 : 10)
                        .overlay(alignment: .topLeading) {
                            if composerFocused, let suggestion = activeSuggestion {
                                HStack(alignment: .top, spacing: 8) {
                                    Text(suggestion)
                                        .font(Theme.font(AgentSessionLayout.isPhone ? 15 : 14))
                                        .foregroundStyle(Theme.nexAgentMuted.opacity(0.78))
                                        .lineLimit(2)
                                        .truncationMode(.tail)
                                        .multilineTextAlignment(.leading)
                                        .allowsHitTesting(false)
                                    Spacer(minLength: 4)
                                    Button {
                                        _ = acceptSuggestion()
                                    } label: {
                                        Text("Tab")
                                            .font(.system(size: 11.5, weight: .medium))
                                            .foregroundStyle(Theme.nexAgentMuted)
                                            .padding(.horizontal, 9)
                                            .frame(minWidth: 40, minHeight: 26)
                                            .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                                            .overlay(
                                                RoundedRectangle(cornerRadius: 7, style: .continuous)
                                                    .strokeBorder(Theme.nexAgentBorder)
                                            )
                                    }
                                    .buttonStyle(.plain)
                                    .accessibilityLabel("填入下一步建议")
                                }
                                .padding(.horizontal, AgentSessionLayout.isPhone ? 18 : 14)
                                .padding(.top, AgentSessionLayout.isPhone ? 14 : 10)
                                .padding(.bottom, AgentSessionLayout.isPhone ? 2 : 10)
                            }
                        }
                        .layoutPriority(1)
                        // typing closes the context card, as a click outside does on Web
                        .onChange(of: composerFocused) { _, focused in
                            if focused {
                                contextOpen = false
                                showPhotoTray = false
                            }
                        }
                        .dictationHoldField(
                            controller: dictation,
                            client: client,
                            draft: $draft,
                            focused: composerFocused,
                            disabled: sending || state.hasCompact,
                            suggestion: activeSuggestion,
                            onAcceptSuggestion: { _ = acceptSuggestion() },
                            keepPlaceholder: AgentSessionLayout.isPhone,
                            onTapToType: { composerFocused = true },
                            onSend: { triggerSend() },
                            onInsert: markProgrammaticDraftInsert,
                            onError: dictationFailed
                        )
                    #else
                    ChatComposerField(
                        prompt: activeSuggestion == nil ? (stopped ? "输入消息以继续会话…" : "发消息，或输入 / 选择命令和技能") : "",
                        text: $draft, focus: $composerFocused, input: composerInput,
                        minHeight: activeSuggestion != nil ? 42 : 24
                    )
                        .overlay(alignment: .topLeading) {
                            if let suggestion = activeSuggestion {
                                HStack(alignment: .top, spacing: 8) {
                                    Text(suggestion)
                                        .font(Theme.font(14.5))
                                        .foregroundStyle(Theme.nexAgentMuted.opacity(0.78))
                                        .lineLimit(2)
                                        .truncationMode(.tail)
                                        .multilineTextAlignment(.leading)
                                        .allowsHitTesting(false)
                                    Button {
                                        _ = acceptSuggestion()
                                    } label: {
                                        Text("Tab")
                                            .font(.system(size: 11, weight: .medium))
                                            .foregroundStyle(Theme.nexAgentMuted)
                                            .padding(.horizontal, 6)
                                            .frame(height: 20)
                                            .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 5, style: .continuous))
                                            .overlay(
                                                RoundedRectangle(cornerRadius: 5, style: .continuous)
                                                    .strokeBorder(Theme.nexAgentBorder)
                                            )
                                    }
                                    .buttonStyle(.plain)
                                    .help("按 Tab 填入建议")
                                    .accessibilityLabel("填入下一步建议")
                                    Spacer(minLength: 0)
                                }
                                .padding(.horizontal, 17).padding(.top, 14).padding(.bottom, 10)
                            }
                        }
                        .onSubmit {
                            if !composerInput.composing { triggerSend() }
                        }
                        .onKeyPress(.return, phases: .down) { press in
                            guard draft.isEmpty, !notes.isEmpty, press.modifiers.isEmpty, state.canSend,
                                  !composerInput.composing else { return .ignored }
                            triggerSend()
                            return .handled
                        }
                        .agentMacSuggestionKeys(
                            active: activeSuggestion != nil && composerFocused && draft.isEmpty && !showingSkills && !composerInput.composing,
                            onTab: {
                                guard !showingSkills && !composerInput.composing else { return false }
                                return acceptSuggestion()
                            },
                            onEscape: {
                                guard activeSuggestion != nil && !showingSkills && !composerInput.composing else { return false }
                                dismissSuggestion()
                                return true
                            }
                        )
                        .dictationHoldField(
                            controller: dictation,
                            client: client,
                            draft: $draft,
                            focused: composerFocused,
                            disabled: sending || state.hasCompact,
                            onTapToType: { composerFocused = true },
                            onSend: { triggerSend() },
                            onInsert: markProgrammaticDraftInsert,
                            onError: { setSessionError($0, for: session.key) }
                        )
                        .agentImagePaste(active: composerFocused, images: $images, error: errorBinding) { longText in
                            textCards.append(PastedTextCard(text: longText))
                        }
                    #endif

                    HStack(spacing: 2) {
                        AgentComposerAdd(
                            images: $images,
                            files: $files,
                            error: errorBinding,
                            openSkills: canListSkills && session.engine != .agy ? { slashSearch = false; skillQuery = ""; showingSkills = true } : nil,
                            goalActive: goal != nil,
                            onToggleGoal: { goal = (goal == nil ? "" : nil) },
                            permissions: permissionChoice
                        )
                        .disabled(state.hasCompact)
                        // model beside the add button, as on Web, Windows and Android
                        modelChip
                            #if os(iOS)
                            .popover(isPresented: $showingModels, arrowEdge: .bottom) { modelOptions }
                            #endif
                        if state.tooLong { Text("内容太长").font(.caption).foregroundStyle(Theme.danger) }
                        Spacer(minLength: 8)
                        AgentTelemetryControl(
                            usage: session.context,
                            modelName: effectiveChosenModel.isEmpty ? session.model : effectiveChosenModel,
                            telemetry: telemetry,
                            onPulse: { localCelebrate += 1 },
                            refreshQuotas: refreshQuotas,
                            contextTitle: supportsCompact && session.engine == .claude ? "压缩窗口" : "上下文窗口",
                            onCompact: supportsCompact ? { Task { await requestCompact() } } : nil,
                            compactDisabled: compactDisabled,
                            onPhoto: {
                                #if os(iOS)
                                contextOpen = false
                                if !showPhotoTray {
                                    composerInput.cancelPendingFocus()
                                    composerFocused = false
                                }
                                withAnimation(.easeOut(duration: 0.16)) {
                                    showPhotoTray.toggle()
                                }
                                #else
                                showImageImporter = true
                                #endif
                            },
                            photoActive: {
                                #if os(iOS)
                                showPhotoTray
                                #else
                                false
                                #endif
                            }(),
                            photoDisabled: sending || state.hasCompact,
                            panel: contextPanel
                        )
                        .id(session.key)
                        DictationButton(controller: dictation, client: client, draft: $draft, disabled: sending || state.hasCompact,
                                        floating: floating,
                                        onSend: { triggerSend() },
                                        onInsert: markProgrammaticDraftInsert, onError: dictationFailed)
                            .id(session.key)
                        let showStop = running && !sending && !state.hasPayload
                        let sendMode: ComposerSendButton.Mode = showStop
                            ? .stop
                            : (state.canSend ? .ready : .disabled)
                        ComposerSendButton(
                            mode: sendMode,
                            helpText: showStop ? "停止" : "发送 (Return)",
                            accessibilityLabelText: showStop ? "停止" : "发送"
                        ) {
                            if showStop { Task { await interrupt() } }
                            else { triggerSend() }
                        }
                        #if os(macOS)
                        .padding(.leading, 4)
                        #endif
                    }
                    #if os(iOS)
                    .padding(.horizontal, AgentSessionLayout.isPhone ? 10 : 5)
                    .padding(.bottom, AgentSessionLayout.isPhone ? 4 : 3)
                    #else
                    .padding(.horizontal, 10).padding(.bottom, 9)
                    #endif
                }
            }
        }
        .messageComposerSurface(focused: composerFocused, dictation: dictation)
        .onChange(of: session.key) {
            dictation.cancel()
            dictationFailureID = nil
        }
        #if os(iOS)
        .onChange(of: dictating) { _, active in if active { dictationFailureID = nil } }
        .overlay(alignment: .top) {
            if let failure = dictationFailureID {
                let message = "语音识别失败"
                Text(message)
                    .font(Theme.font(13, weight: .medium))
                    .foregroundStyle(Theme.onInk)
                    .padding(.horizontal, 14).padding(.vertical, 8)
                    .background(Theme.ink, in: Capsule())
                    .offset(y: -54)
                    .allowsHitTesting(false)
                    .task(id: failure) {
                        UIAccessibility.post(notification: .announcement, argument: message)
                        do { try await Task.sleep(for: .seconds(2)) } catch { return }
                        if dictationFailureID == failure { dictationFailureID = nil }
                    }
            }
        }
        #endif
        .overlay(alignment: .topTrailing) {
            if showCompanions {
                AgentPixelCompanions(running: running, celebrateNonce: celebrateNonce + localCelebrate)
                    .offset(x: -18, y: -24)
            }
        }
        #if os(macOS)
        .fileImporter(
            isPresented: $showImageImporter,
            allowedContentTypes: [.image],
            allowsMultipleSelection: true
        ) { result in
            switch result {
            case .failure(let cause):
                setSessionError(cause.localizedDescription, for: session.key)
            case .success(let urls):
                var importError = ""
                AgentComposerAdd.importImages(urls, to: &images, error: &importError)
                if !importError.isEmpty { setSessionError(importError, for: session.key) }
            }
        }
        #endif
    }

    #if os(iOS)
    private func appendAndSendPickedPhotos(_ picked: [InlinePickedPhoto]) {
        guard !picked.isEmpty else { return }
        var added = false
        for photo in picked {
            guard images.count < ChatAttachment.maxCount else {
                setSessionError("最多添加 5 张图片", for: session.key)
                break
            }
            images.append(.init(name: photo.name, data: photo.data))
            added = true
        }
        if added {
            publishLocalDraftSnapshot()
            triggerSend()
        }
    }
    #endif

    private var composerNotesPopover: some View {
        let rows = VStack(alignment: .leading, spacing: 0) {
            Button("清除待发送注释") { clearComposerNotes() }
                .padding(.horizontal, 16).padding(.top, 10)
            ForEach(Array(notes.enumerated()), id: \.element.id) { index, note in
                if index > 0 {
                    Divider().overlay(Theme.nexAgentBorder)
                }
                HStack(alignment: .top, spacing: 10) {
                    Text("\(index + 1).")
                        .font(Theme.font(13, weight: .medium).monospacedDigit())
                        .foregroundStyle(Theme.nexAgentMuted)
                        .frame(minWidth: 18, alignment: .leading)
                    VStack(alignment: .leading, spacing: 2) {
                        Text("所选文本:")
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.nexAgentMuted)
                        Text(note.quote)
                            .font(Theme.font(13.5))
                            .foregroundStyle(Theme.nexAgentInk)
                            .lineLimit(4)
                        Text("用户评论:")
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .padding(.top, 8)
                        if editingNoteId == note.id {
                            HStack(spacing: 6) {
                                TextField("编辑注释", text: $editingNoteBody)
                                    .textFieldStyle(.plain)
                                    .font(Theme.font(13))
                                    .padding(.horizontal, 8)
                                    .padding(.vertical, 5)
                                    .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.nexAgentBorderStrong))
                                    .onSubmit { saveEditedNote(note) }
                                Button {
                                    saveEditedNote(note)
                                } label: {
                                    Image(systemName: "checkmark")
                                        .font(.system(size: 11, weight: .bold))
                                        .foregroundStyle(Theme.nexAgentSurface)
                                        .frame(width: 24, height: 24).hitSlop()
                                        .background(Theme.nexAgentInk, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                                }
                                .buttonStyle(.plain)
                                .disabled(editingNoteBody.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                                .accessibilityLabel("保存注释")
                                Button {
                                    editingNoteId = nil
                                } label: {
                                    Image(systemName: "xmark")
                                        .font(.system(size: 11, weight: .medium))
                                        .foregroundStyle(Theme.nexAgentMuted)
                                        .frame(width: 24, height: 24).hitSlop()
                                }
                                .buttonStyle(.plain)
                                .accessibilityLabel("取消编辑")
                            }
                            .padding(.top, 2)
                        } else {
                            Text(note.body)
                                .font(Theme.font(13.5))
                                .foregroundStyle(Theme.nexAgentInk)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    HStack(spacing: 4) {
                        Button {
                            if editingNoteId == note.id {
                                editingNoteId = nil
                            } else {
                                editingNoteId = note.id
                                editingNoteBody = note.body
                            }
                        } label: {
                            Image(systemName: "pencil")
                                .font(.system(size: 13))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .frame(width: 26, height: 26)
                        }
                        .buttonStyle(.plain)
                        .help("编辑")
                        .accessibilityLabel("编辑注释 \(index + 1)")
                        Button {
                            deletePopoverNote(note)
                        } label: {
                            Image(systemName: "trash")
                                .font(.system(size: 13))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .frame(width: 26, height: 26).hitSlop()
                        }
                        .buttonStyle(.plain)
                        .help("删除")
                        .accessibilityLabel("删除注释 \(index + 1)")
                    }
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 14)
            }
        }
        return ViewThatFits(in: .vertical) {
            rows.fixedSize(horizontal: false, vertical: true)
            ScrollView { rows }
        }
        .frame(minWidth: 308, idealWidth: 360, maxWidth: 392)
        .frame(maxHeight: 360)
        .background(Theme.nexAgentSurface)
        .presentationCompactAdaptation(.popover)
    }

    private func saveEditedNote(_ note: CliNote) {
        let trimmed = editingNoteBody.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        if let idx = notes.firstIndex(where: { $0.id == note.id }) {
            notes[idx].body = trimmed
        }
        editingNoteId = nil
        showingNotesPopover = false
        composerFocused = true
    }

    private func clearComposerNotes() {
        notes = []
        showingNotesPopover = false
        editingNoteId = nil
    }

    private func deletePopoverNote(_ note: CliNote) {
        notes.removeAll { $0.id == note.id }
        if editingNoteId == note.id { editingNoteId = nil }
        if notes.isEmpty { showingNotesPopover = false }
    }

    private var modelTitle: String {
        let id = effectiveChosenModel.isEmpty ? fallbackModel : effectiveChosenModel
        guard !id.isEmpty else { return "默认模型" }
        return CliLaunches.modelDisplayLabel(activeCatalog.models, id: id)
    }

    private var modelChipBlocked: Bool {
        (session.engine == .agy || session.engine == .zcode) && session.state != .stopped && !canConfigureProtocol
    }

    private var modelChipBlockedNote: String {
        if !canSetOnResume {
            if model.device(session.deviceId)?.cliAgents == nil {
                return deviceOnline ? "正在同步电脑能力…" : "电脑当前离线"
            }
            return "电脑端版本过旧，升级后可用"
        }
        return (session.managedProtocol || session.canTakeOverProtocol) ? "会话空闲时可更改模型" : "当前无法更改模型"
    }

    private var modelPickerDisabled: Bool {
        (!canSetOnResume && !canSetOnSend) || modelChipBlocked
    }

    private var modelPickerNote: String {
        if modelChipBlocked { return modelChipBlockedNote }
        if !canSetOnResume && !canSetOnSend {
            if model.device(session.deviceId)?.cliAgents == nil {
                return deviceOnline ? "正在同步电脑能力…" : "电脑当前离线"
            }
            return "电脑端版本过旧，升级后可用"
        }
        return ""
    }

    private func reloadModels() async {
        modelLoadGeneration &+= 1
        let generation = modelLoadGeneration
        guard canSetOnResume || canSetOnSend || canListModels else {
            loadingModels = false
            return
        }
        let targetDevice = session.deviceId
        let targetEngine = session.engine
        let targetAccount = activeAccountID
        let scope = "\(targetDevice)\n\(targetEngine.rawValue)\n\(targetAccount ?? "")"
        if catalogScope != scope {
            let cached = model.cachedModels(deviceId: targetDevice, engine: targetEngine, accountId: targetAccount)
            catalog = cached ?? CliModelCatalog(models: [])
            catalogScope = scope
            catalogState = (cached?.models.isEmpty == false) ? .loadedNonEmpty : .unloaded
        }
        let previousError = modelError
        loadingModels = true
        modelError = ""
        defer {
            if modelLoadGeneration == generation && session.deviceId == targetDevice && session.engine == targetEngine && activeAccountID == targetAccount {
                loadingModels = false
            }
        }
        do {
            let options = try await model.loadModels(deviceId: targetDevice, engine: targetEngine, accountId: targetAccount)
            guard !Task.isCancelled, modelLoadGeneration == generation,
                  session.deviceId == targetDevice, session.engine == targetEngine, activeAccountID == targetAccount else { return }
            catalog = options
            catalogScope = scope
            catalogState = options.models.isEmpty ? .loadedEmpty : .loadedNonEmpty
            modelError = ""
            if isDynamicCatalogEngine && !chosenModel.isEmpty
                && (options.models.isEmpty || !options.models.contains(where: { $0.id == chosenModel })) {
                chosenModelFromUser = false
            }
        } catch {
            if error is CancellationError || CoreError.wrap(error).kind == .cancelled || Task.isCancelled {
                if modelLoadGeneration == generation && session.deviceId == targetDevice && session.engine == targetEngine && activeAccountID == targetAccount && modelError.isEmpty {
                    modelError = previousError
                }
                return
            }
            guard modelLoadGeneration == generation,
                  session.deviceId == targetDevice, session.engine == targetEngine, activeAccountID == targetAccount else { return }
            if catalogScope != scope || catalog.models.isEmpty {
                catalog = CliModelCatalog(models: CliLaunches.fallbackModels[targetEngine] ?? [])
                catalogScope = scope
            }
            catalogState = .failed
            modelError = CliErrorText.text(for: error, fallback: "获取模型失败")
        }
    }

    private func retryModelsIfNeeded() {
        guard !loadingModels, canSetOnResume || canSetOnSend || canListModels,
              !modelError.isEmpty || activeCatalog.models.isEmpty || activeCatalogState == .loadedEmpty || activeCatalogState == .failed else { return }
        loadingModels = true
        Task { await reloadModels() }
    }

    private var canChangeEffort: Bool {
        (canSetOnSend || canConfigureProtocol || (session.state == .stopped && canSetOnResume)) && !effortLevels.isEmpty
    }

    @ViewBuilder private var modelChip: some View {
        let canSwitchAccounts = sessionAccounts.count > 1
        if modelPickerDisabled && !canSwitchAccounts {
            #if os(iOS)
            Button {
                showingModels.toggle()
                if showingModels { retryModelsIfNeeded() }
            } label: { modelChipLabel(interactive: false) }
                .chatPress()
                .accessibilityLabel("模型设置").accessibilityValue(modelPickerNote)
            #else
            MaxWidthCap(maxWidth: 260) {
                ComposerModelTriggerLabel(title: modelTitle, interactive: false)
            }
            .help(modelPickerNote)
            .accessibilityLabel("模型设置").accessibilityValue(modelPickerNote)
            #endif
        } else {
            #if os(iOS)
            Button {
                showingModels.toggle()
                if showingModels { retryModelsIfNeeded() }
            } label: { modelChipLabel(interactive: !modelPickerDisabled || canSwitchAccounts) }
                .chatPress()
                .accessibilityLabel("模型设置").accessibilityValue(modelPickerDisabled ? modelPickerNote : modelTitle)
            #else
            let effortText = (!modelPickerDisabled && canChangeEffort && !selectedEffort.isEmpty) ? CliLaunches.effortLabel(selectedEffort) : nil
            MaxWidthCap(maxWidth: 280) {
                Button {
                    showingModels.toggle()
                    if showingModels { retryModelsIfNeeded() }
                } label: {
                    ComposerModelTriggerLabel(title: modelTitle, effort: effortText, open: showingModels)
                }
                .buttonStyle(.plain)
                .popover(isPresented: $showingModels, arrowEdge: .bottom) {
                    AgentMacModelPopover(
                        catalog: activeCatalog,
                        selection: Binding(get: { chosenModel }, set: { selectModel($0) }),
                        fallback: fallbackModel,
                        levels: (!modelPickerDisabled && canChangeEffort) ? effortLevels : [],
                        selectedEffort: selectedEffort,
                        chooseEffort: setEffort,
                        onDismiss: { showingModels = false },
                        loading: loadingModels,
                        error: modelError,
                        disabled: modelPickerDisabled,
                        note: modelPickerNote,
                        onRetry: { Task { await reloadModels() } },
                        accounts: canSwitchAccounts ? sessionAccounts : [],
                        activeAccount: canSwitchAccounts ? activeSessionAccount : nil,
                        onSwitchAccount: canSwitchAccounts ? { acc in
                            Task {
                                await accountSwitcher.switchAccount(model: model, sessionKey: session.key, to: acc) { msg in
                                    setSessionError(msg, for: session.key)
                                }
                            }
                        } : nil,
                        onManageAccounts: canSwitchAccounts ? { accountSwitcher.managing = true } : nil
                    )
                }
            }
            .help(modelPickerDisabled ? modelPickerNote : (effortText.map { "\(modelTitle) · \($0)" } ?? modelTitle))
            .accessibilityLabel("模型设置")
            .accessibilityValue(modelPickerDisabled ? modelPickerNote : (effortText.map { "\(modelTitle) \($0)" } ?? modelTitle))
            #endif
        }
    }

    #if os(iOS)
    private func modelChipLabel(interactive: Bool) -> some View {
        HStack(spacing: 4) {
            Text(modelTitle).font(Theme.font(13, weight: .medium)).foregroundStyle(Theme.nexAgentInk.opacity(interactive ? 0.78 : 0.45))
                .lineLimit(1).truncationMode(.tail)
            // Keep the selected effort visible on iPhone and iPad, matching Mac and Web.
            if !modelPickerDisabled && interactive && canChangeEffort && !selectedEffort.isEmpty {
                Text(CliLaunches.effortLabel(selectedEffort))
                    .font(Theme.font(12.5))
                    .foregroundStyle(Theme.nexAgentMuted)
                    .fixedSize(horizontal: true, vertical: false)
                    .layoutPriority(1)
            }
            if !AgentSessionLayout.isPhone && interactive && (canSetOnResume || canSetOnSend || sessionAccounts.count > 1) {
                Image(systemName: "chevron.down").font(.system(size: 8.5, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted)
            }
        }
        .frame(maxWidth: horizontalSizeClass == .regular ? 240 : 180, alignment: .leading)
        .padding(.horizontal, 8)
        .frame(height: 34)
        .background(showingModels ? Theme.wash : .clear, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
        .contentShape(RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
    }
    #endif

    private func setEffort(_ level: String) {
        modelSelectionVersion &+= 1
        if let reported = session.effort { AgentDrafts.appliedEfforts[canonicalSessionKey] = reported }
        let value = level.isEmpty ? nil : level
        effort = value
        AgentDrafts.efforts[canonicalSessionKey] = value
    }

    private struct RekeyedDuringUploadError: Error {}

    private func uploadFiles(
        _ list: [CliFileUpload],
        to uploadKey: CliSessionKey,
        clientProvider: @MainActor () throws -> CoreClient,
        isAlive: @MainActor () -> Bool
    ) async throws -> [String] {
        guard !list.isEmpty else { return [] }
        let supportsAttach = features.contains("attach")
        var refs: [String] = []
        for file in list {
            guard isAlive() else { throw CancellationError() }
            guard AgentSendStore.shared.canonicalKey(for: uploadKey) == uploadKey else {
                throw RekeyedDuringUploadError()
            }
            if supportsAttach {
                let liveClient = try clientProvider()
                let path: String
                do {
                    path = try await liveClient.cliAttachFile(key: uploadKey, name: file.name, data: file.data)
                } catch {
                    guard isAlive() else { throw CancellationError() }
                    if AgentSendStore.shared.canonicalKey(for: uploadKey) != uploadKey {
                        throw RekeyedDuringUploadError()
                    }
                    throw error
                }
                guard isAlive() else { throw CancellationError() }
                guard AgentSendStore.shared.canonicalKey(for: uploadKey) == uploadKey else {
                    throw RekeyedDuringUploadError()
                }
                refs.append("附件：\(file.name)\n\(path)")
            } else {
                if file.data.count <= CoreClient.cliMaxSendBytes,
                   let text = String(data: file.data, encoding: .utf8),
                   !text.unicodeScalars.contains(where: { ($0.value <= 0x08) || ($0.value >= 0x0E && $0.value <= 0x1F) }) {
                    refs.append("文件：\(file.name)\n\(text)")
                } else {
                    throw CoreError(kind: .http, message: "目前只能附加小型文本文件")
                }
            }
        }
        return refs
    }

    private static func sendWithScopedClient(
        _ client: CoreClient,
        key: CliSessionKey,
        text: String,
        clientMessageId: String? = nil,
        requestId: String? = nil,
        preserveWhitespace: Bool = false,
        pasteRanges: [CliPasteRange]? = nil,
        claudeSettings: CliClaudeSettings? = nil
    ) async throws -> CliSendResult? {
        let payload = preserveWhitespace ? text : text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !payload.isEmpty else { return nil }
        guard payload.utf8.count <= CoreClient.cliMaxSendBytes else {
            throw CoreError(kind: .http, message: CliErrorText.byCode["too_large"] ?? "内容太长", status: 400, code: "too_large")
        }
        return try await client.cliSend(key: key, text: payload, clientMessageId: clientMessageId, requestId: requestId, claudeSettings: claudeSettings, pasteRanges: pasteRanges)
    }

    private static func storeDrafts(
        for key: CliSessionKey,
        text: String,
        editedAt: Date? = nil,
        skill: String = "",
        images: [CliImageUpload],
        files: [CliFileUpload],
        cards: [PastedTextCard],
        notes: [CliNote]
    ) {
        let canonical = AgentSendStore.shared.canonicalKey(for: key)
        AgentDrafts.texts[canonical] = text.isEmpty ? nil : text
        AgentDrafts.editedAt[canonical] = text.isEmpty ? nil : (editedAt ?? AgentDrafts.editedAt[canonical] ?? Date())
        AgentDrafts.skills[canonical] = skill.isEmpty ? nil : skill
        AgentDrafts.images[canonical] = images.isEmpty ? nil : images
        AgentDrafts.files[canonical] = files.isEmpty ? nil : files
        AgentDrafts.textCards[canonical] = cards.isEmpty ? nil : cards
        AgentDrafts.notes[canonical] = notes.isEmpty ? nil : notes
    }

    private struct AgentSubmissionAttempt {
        let workspaceEpoch: Int
        let workspaceGeneration: Int
        let workspaceScope: String?
        let viewKey: CliSessionKey
        let sourceKey: CliSessionKey
        let clientMessageId: String
        var requestId: String
        var lastSentShape: AgentSendRequestShape?
        let rawDraft: String
        let originalEditedAt: Date?
        let skill: String
        let body: String
        let images: [CliImageUpload]
        let files: [CliFileUpload]
        let textCards: [PastedTextCard]
        let notes: [CliNote]
        let goal: String?
        let preserveWhitespace: Bool
        let preview: String
        var resolvedMessage: String?
        var resolvedForKey: CliSessionKey?
        var known: Set<String>
        var knownMaxTs: Int
        var baselineLoaded: Bool
        var baselineEpoch: Int
        let at: Int
        let fingerprint: AgentSubmissionFingerprint
        let ownsComposerDraft: Bool
        var clearedDraftVersion: Int
        var sendAttempted: Bool = false
    }

    private static func applySendReceipt(
        _ receipt: CliSendResult?,
        entryId: UUID,
        targetKey: CliSessionKey,
        engine: CliEngine,
        model: CliAgentsModel,
        in sendState: AgentSessionSendState
    ) {
        guard let receipt else {
            sendState.pending.removeAll { $0.id == entryId }
            return
        }
        if receipt.enqueued {
            let liveEntries = model.queues[targetKey]?.entries ?? []
            let anchorEntries = model.queueAnchors[targetKey]?.values.map(\.entry) ?? []
            let receipts = liveEntries + anchorEntries
            let entryCID = entryId.uuidString
            let outboxID = receipt.messageId
            let alreadyTracked = receipts.contains { existing in
                existing.clientMessageId == entryCID
                    || (outboxID.map { !$0.isEmpty && existing.id == $0 } ?? false)
            }
            if alreadyTracked {
                sendState.pending.removeAll { $0.id == entryId }
                return
            }
            if let index = sendState.pending.firstIndex(where: { $0.id == entryId }) {
                sendState.pending[index].queueSubmission = true
                sendState.pending[index].outboxID = outboxID
                sendState.pending[index].verifiedAbsentAfterReceipt = false
                sendState.pending[index].needsAbsenceVerification = true
            }
            // Never drop based on an unrelated `queueRevision` bump; run coalesced authoritative verification
            // (and retain `needsAbsenceVerification` across transient failures for automatic retry on reconnect/update).
            AgentSendStore.shared.verifyPendingQueueSubmissions(for: targetKey, model: model)
        } else if receipt.dispatched {
            if let index = sendState.pending.firstIndex(where: { $0.id == entryId }) {
                sendState.pending[index].queueSubmission = false
                sendState.pending[index].outboxID = receipt.messageId
                sendState.pending[index].verifiedAbsentAfterReceipt = false
                sendState.pending[index].needsAbsenceVerification = false
                if receipt.held == true {
                    sendState.pending[index].waitCancelled = true
                }
            }
            if receipt.held == true {
                sendState.error = CliSendResult.heldNote
            }
        } else {
            // Terminal or non-dispatched/non-enqueued receipt (e.g. failed, withdrawn, uncertain, or Codex rejection).
            sendState.pending.removeAll { $0.id == entryId }
            if sendState.error.isEmpty {
                if let detail = receipt.failureMessage {
                    sendState.error = "发送失败：\(detail)"
                } else {
                    sendState.error = engine == .codex ? "消息未能投递，请查看会话状态" : "消息未能投递，请查看队列或会话状态"
                }
            }
        }
    }

    @discardableResult
    private func clearComposerForSubmission(
        sourceKey: CliSessionKey,
        sendState: AgentSessionSendState,
        submittedFingerprint: AgentSubmissionFingerprint
    ) -> Bool {
        let canonical = AgentSendStore.shared.canonicalKey(for: sourceKey)
        syncedKey = session.key
        syncedDraft = ""
        syncedImages = []
        syncedFiles = []
        syncedTextCards = []
        syncedNotes = []
        syncedSkill = ""
        lastLocalPublishedFingerprint = nil
        lastLocalPublishedDraftVersion = nil
        setDraftProgrammatically("")
        skill = ""
        images = []
        files = []
        textCards = []
        previewingPastedCard = nil
        notes = []

        // Only clear shared `AgentDrafts` and broadcast sibling clear when the shared snapshot still matches this submission;
        // if another window (e.g. macOS floating panel) already replaced the shared snapshot with D, preserve D intact.
        guard AgentDrafts.composerFingerprint(for: canonical) == submittedFingerprint else {
            return false
        }
        sendState.restoredSkill = nil
        AgentSendStore.shared.recordClearedFingerprint(submittedFingerprint, for: canonical)
        Self.storeDrafts(for: canonical, text: "", skill: "", images: [], files: [], cards: [], notes: [])
        let nonce = AgentSendStore.shared.emitSyncDirective(
            { .clearIfMatching(nonce: $0, expectedFingerprint: submittedFingerprint) },
            for: canonical,
            into: sendState
        )
        lastObservedSyncNonce = nonce
        return true
    }

    /// Only a successful slash submission consumes text. A popover action never owns the draft.
    private func requestCompact(
        instructions: String? = nil,
        alreadyLocked: Bool = false,
        lockToken: UUID? = nil,
        sourceKey: CliSessionKey? = nil,
        submittedDraft: String? = nil,
        workspaceEpoch: Int? = nil
    ) async {
        let targetKey = AgentSendStore.shared.canonicalKey(for: sourceKey ?? session.key)
        guard supportsCompact, alreadyLocked || !compactDisabled else { return }
        let capturedEpoch = workspaceEpoch ?? AgentSendStore.shared.workspaceEpoch
        let modelWorkspaceGeneration = model.workspaceGeneration
        let modelWorkspaceScope = model.currentWorkspaceScope
        let submitted: String? = instructions == nil ? nil : (submittedDraft ?? draft)
        let state = AgentSendStore.shared.state(for: targetKey)
        var ownLockToken: UUID?
        let effectiveToken: UUID
        if let lockToken, alreadyLocked {
            effectiveToken = lockToken
        } else {
            let token = UUID()
            ownLockToken = token
            effectiveToken = token
            state.activeSendTokens.insert(token)
            state.error = ""
        }
        defer {
            if let ownLockToken {
                AgentSendStore.shared.releaseSendLock(ownLockToken, sourceState: state, targetKey: targetKey)
            }
        }
        func isCompactAlive() -> Bool {
            let live = AgentSendStore.shared.resolveLiveState(state)
            let liveKey = AgentSendStore.shared.canonicalKey(for: targetKey)
            return AgentSendStore.shared.isValid(live, expectedEpoch: capturedEpoch)
                && model.activeClient(generation: modelWorkspaceGeneration, scope: modelWorkspaceScope) != nil
                && AgentSendStore.shared.existingState(for: liveKey) === live
                && live.activeSendTokens.contains(effectiveToken)
        }
        do {
            guard isCompactAlive() else { return }
            var liveKey = AgentSendStore.shared.canonicalKey(for: targetKey)
            var compactSession = model.sessions.first(where: { $0.key == liveKey })
                ?? (session.key == liveKey ? session : nil)
            if compactSession == nil {
                await model.refresh()
                guard isCompactAlive() else { return }
                liveKey = AgentSendStore.shared.canonicalKey(for: liveKey)
                compactSession = model.sessions.first(where: { $0.key == liveKey })
                    ?? (session.key == liveKey ? session : nil)
            }
            guard let compactSession else {
                let live = AgentSendStore.shared.resolveLiveState(state)
                live.error = "正在同步新会话，请稍后重试压缩"
                return
            }
            try await model.compact(compactSession, instructions: instructions ?? "")
            guard isCompactAlive() else { return }
            let liveTargetKey = AgentSendStore.shared.canonicalKey(for: targetKey)
            let live = AgentSendStore.shared.resolveLiveState(state)
            if let submitted {
                var emittedNonce: Int?
                if AgentDrafts.texts[liveTargetKey] == submitted {
                    let previousFP = AgentDrafts.hasComposerContent(for: liveTargetKey)
                        ? AgentDrafts.composerFingerprint(for: liveTargetKey)
                        : nil
                    AgentDrafts.texts[liveTargetKey] = nil
                    AgentDrafts.editedAt[liveTargetKey] = nil
                    if !AgentDrafts.hasComposerContent(for: liveTargetKey), let previousFP {
                        AgentSendStore.shared.recordClearedFingerprint(previousFP, for: liveTargetKey)
                    }
                    let nonce = AgentSendStore.shared.emitSyncDirective(
                        { .clearDraftTextIfMatching(nonce: $0, expectedDraft: submitted) },
                        for: liveTargetKey,
                        into: live
                    )
                    emittedNonce = nonce
                }
                if hydratedKey.map({ AgentSendStore.shared.canonicalKey(for: $0) }) == liveTargetKey && draft == submitted {
                    syncedKey = session.key
                    syncedDraft = ""
                    lastLocalPublishedFingerprint = nil
                    lastLocalPublishedDraftVersion = nil
                    setDraftProgrammatically("")
                    if let emittedNonce { lastObservedSyncNonce = emittedNonce }
                }
            }
        } catch {
            guard isCompactAlive() else { return }
            let live = AgentSendStore.shared.resolveLiveState(state)
            live.error = CliErrorText.text(for: error, fallback: "没能压缩上下文")
        }
    }

    private func dismissFailedSubmission(id: String) {
        guard !sending, !takingOver else { return }
        let canonical = canonicalSessionKey
        guard let state = AgentSendStore.shared.existingState(for: canonical) else { return }
        let dismissed = state.failedSubmissions.first { $0.clientMessageId == id }
        state.removeFailedSubmission(clientMessageId: id)
        var emittedSync = false
        if let failed = dismissed,
           failed.restoredIntoComposer,
           let restoredVersion = failed.restoredDraftVersion,
           state.draftVersion == restoredVersion,
           currentFingerprint == failed.fingerprint {
            emittedSync = clearComposerForSubmission(
                sourceKey: canonical,
                sendState: state,
                submittedFingerprint: failed.fingerprint
            )
        }
        if emittedSync {
            let capturedEpoch = AgentSendStore.shared.workspaceEpoch
            let pruneKey = canonical
            let pruneEngine = session.engine
            Task { @MainActor in
                try? await Task.sleep(for: .milliseconds(150))
                guard AgentSendStore.shared.workspaceEpoch == capturedEpoch else { return }
                let latest = model.transcript(pruneKey)
                AgentSendStore.shared.pruneIfIdle(for: pruneKey, items: latest.items, engine: pruneEngine, currentEpoch: latest.epoch)
            }
        } else {
            let t = model.transcript(canonical)
            AgentSendStore.shared.pruneIfIdle(for: canonical, items: t.items, engine: session.engine, currentEpoch: t.epoch)
        }
    }

    private func retryFailedSubmission(id: String) {
        guard !sending, !takingOver, !dictating, !editingRevision else { return }
        guard let failed = AgentSendStore.shared.existingState(for: canonicalSessionKey)?.failedSubmissions.first(where: { $0.clientMessageId == id }) else {
            return
        }
        // Only clear the composer when the restored draft has not been edited; never send or clobber a newer draft B.
        let clearComposer = failed.restoredIntoComposer && failed.fingerprint == currentFingerprint
        submitFailedSnapshot(failed, clearComposer: clearComposer)
    }

    /// Synchronous single-flight send gate: locks and optimistically clears the box on the same turn
    /// (matching Web `Composer.tsx`) so double Return/taps cannot fire twice and in-flight view changes never resurrect drafts.
    private func triggerSend() {
        guard !sending, !takingOver else { return }
        if composerFocused {
            composerInput.finishComposing()
        }
        // Consume any pending cross-window clear directive matching this box before submitting,
        // so a sibling window cannot double-send a draft already consumed in another window.
        let preSendCanonical = canonicalSessionKey
        let preSendMeta = AgentSendStore.shared.draftMetadata(for: preSendCanonical)
        if hydratedKey == session.key,
           preSendMeta.lastSyncNonce > 0,
           preSendMeta.lastSyncNonce != lastObservedSyncNonce {
            switch preSendMeta.lastSyncDirective {
            case .clearIfMatching(let nonce, let expectedFingerprint) where nonce == preSendMeta.lastSyncNonce:
                if currentFingerprint == expectedFingerprint {
                    lastObservedSyncNonce = nonce
                    syncedKey = session.key
                    syncedDraft = ""
                    syncedImages = []
                    syncedFiles = []
                    syncedTextCards = []
                    syncedNotes = []
                    syncedSkill = ""
                    lastLocalPublishedFingerprint = nil
                    lastLocalPublishedDraftVersion = nil
                    setDraftProgrammatically("")
                    skill = ""
                    images = []
                    files = []
                    textCards = []
                    previewingPastedCard = nil
                    notes = []
                    return
                }
            case .clearDraftTextIfMatching(let nonce, let expectedDraft) where nonce == preSendMeta.lastSyncNonce:
                if draft == expectedDraft {
                    lastObservedSyncNonce = nonce
                    syncedKey = session.key
                    syncedDraft = ""
                    lastLocalPublishedFingerprint = nil
                    lastLocalPublishedDraftVersion = nil
                    setDraftProgrammatically("")
                    return
                }
            default:
                break
            }
        }
        let state = evaluateComposer()
        guard state.canSend else { return }
        #if os(iOS)
        contextOpen = false
        #endif
        onWillSend?()
        dismissSuggestion()
        if state.hasCompact, let instructions = compactInstructions {
            let sourceKey = canonicalSessionKey
            let submittedDraft = draft
            let capturedEpoch = AgentSendStore.shared.workspaceEpoch
            let lockToken = UUID()
            let sendState = AgentSendStore.shared.state(for: sourceKey)
            sendState.activeSendTokens.insert(lockToken)
            sendState.error = ""
            Task {
                defer {
                    AgentSendStore.shared.releaseSendLock(lockToken, sourceState: sendState, targetKey: sourceKey)
                }
                await requestCompact(
                    instructions: instructions,
                    alreadyLocked: true,
                    lockToken: lockToken,
                    sourceKey: sourceKey,
                    submittedDraft: submittedDraft,
                    workspaceEpoch: capturedEpoch
                )
            }
            return
        }

        let viewKey = session.key
        let sourceKey = canonicalSessionKey
        let modelWorkspaceGeneration = model.workspaceGeneration
        let modelWorkspaceScope = model.currentWorkspaceScope
        let fingerprint = currentFingerprint
        if let matchedFailed = AgentSendStore.shared.existingState(for: sourceKey)?.failedSubmissions.last(where: { $0.fingerprint == fingerprint }) {
            submitFailedSnapshot(matchedFailed, clearComposer: true)
            return
        }

        let keepKeyboard = composerFocused
        let rawDraft = draft
        let originalEditedAt = AgentDrafts.editedAt[sourceKey] ?? (rawDraft.isEmpty ? nil : Date())
        let submittedSkill = skill
        let (submittedBody, pasteRanges) = composedText
        guard submittedBody.utf8.count <= CoreClient.cliMaxSendBytes else {
            setSessionError("内容和附件内容超过可发送长度", for: sourceKey)
            return
        }
        let submittedImages = images
        let submittedFiles = files
        let submittedTextCards = textCards
        let submittedNotes = notes
        let submittedGoal = goal
        let preserveWS = !submittedTextCards.isEmpty
        let wasStopped = session.state == .stopped
        let canDispatchQueued = showsQueue
        let compactPending = model.compactBlocksMessages(sourceKey)
        let currentTranscript = model.transcript(sourceKey)
        let currentItems = currentTranscript.items
        let capturedEpoch = AgentSendStore.shared.workspaceEpoch
        let lockToken = UUID()
        let sendState = AgentSendStore.shared.state(for: sourceKey)

        // Prune previously settled direct echoes 1-to-1 without removing inline placeholders that are still the only user bubble.
        AgentSendStore.shared.pruneSettledDirect(for: sourceKey, in: sendState, items: currentItems, engine: session.engine, currentEpoch: currentTranscript.epoch)
        let hasActiveDirect = AgentPendingSend.hasActiveDirectSend(in: sendState.pending, items: currentItems, engine: session.engine, currentEpoch: currentTranscript.epoch)
        let queued = canDispatchQueued && !wasStopped
            && (compactPending || session.state == .running || session.state == .waiting || !trayMessages.isEmpty || handingOver || hasActiveDirect)
            && ((session.liveIn == .nexbot && session.terminal != nil) || (session.engine == .claude && session.sendVia == "inbox") || session.managedProtocol)

        let preview = ([CliLaunches.messagePreview(submittedBody, images: submittedImages, preserveWhitespace: preserveWS)]
            + submittedFiles.map { "附件：" + $0.name })
            .filter { !$0.isEmpty }.joined(separator: "\n")
        let entryUUID = UUID()
        let clientMessageId = entryUUID.uuidString
        let requestId = UUID().uuidString
        let known = Set(currentItems.map(\.id))
        let knownMaxTs = currentItems.map(\.ts).max() ?? 0
        let sentAt = Int(Date().timeIntervalSince1970 * 1000)
        let priorUnfinishedUserID = AgentSendStore.shared.activeUnfinishedTurnUserID(
            for: sourceKey,
            items: currentItems,
            epoch: currentTranscript.epoch
        )
        let entry = AgentPendingSend(
            id: entryUUID,
            text: preview,
            pasteRanges: pasteRanges,
            localImages: submittedImages.filter { !$0.isVideo },
            uploading: !submittedImages.isEmpty || !submittedFiles.isEmpty,
            queueSubmission: queued,
            knownQueueIDs: queued ? Set(model.queues[sourceKey]?.entries.map(\.id) ?? []) : [],
            at: sentAt,
            known: known,
            knownMaxTs: knownMaxTs,
            baselineLoaded: currentTranscript.loaded,
            baselineEpoch: currentTranscript.epoch,
            priorUnfinishedTurnUserID: priorUnfinishedUserID
        )
        sendState.pending.append(entry)
        sendState.activeSendTokens.insert(lockToken)
        sendState.error = ""
        // Sending a new draft B never clears unrelated failed submissions in `sendState.failedSubmissions`.

        // Clear local box immediately; clear shared draft only if no sibling window has modified it to D.
        let ownsComposerDraft = clearComposerForSubmission(sourceKey: sourceKey, sendState: sendState, submittedFingerprint: fingerprint)
        let clearedDraftVersion = sendState.draftVersion
        if keepKeyboard { composerFocused = true }

        let attempt = AgentSubmissionAttempt(
            workspaceEpoch: capturedEpoch,
            workspaceGeneration: modelWorkspaceGeneration,
            workspaceScope: modelWorkspaceScope,
            viewKey: viewKey,
            sourceKey: sourceKey,
            clientMessageId: clientMessageId,
            requestId: requestId,
            lastSentShape: nil,
            rawDraft: rawDraft,
            originalEditedAt: originalEditedAt,
            skill: submittedSkill,
            body: submittedBody,
            images: submittedImages,
            files: submittedFiles,
            textCards: submittedTextCards,
            notes: submittedNotes,
            goal: submittedGoal,
            preserveWhitespace: preserveWS,
            preview: preview,
            resolvedMessage: nil,
            resolvedForKey: nil,
            known: known,
            knownMaxTs: knownMaxTs,
            baselineLoaded: currentTranscript.loaded,
            baselineEpoch: currentTranscript.epoch,
            at: sentAt,
            fingerprint: fingerprint,
            ownsComposerDraft: ownsComposerDraft,
            clearedDraftVersion: clearedDraftVersion,
            sendAttempted: false
        )

        Task {
            await performSend(
                attempt: attempt,
                entry: entry,
                initialSendState: sendState,
                lockToken: lockToken,
                wasStopped: wasStopped,
                canDispatchQueued: canDispatchQueued,
                queued: queued
            )
        }
    }

    private func submitFailedSnapshot(_ failed: AgentFailedSubmission, clearComposer: Bool) {
        guard !sending, !takingOver else { return }
        if clearComposer && composerFocused {
            composerInput.finishComposing()
        }
        #if os(iOS)
        contextOpen = false
        #endif
        onWillSend?()

        let viewKey = session.key
        let sourceKey = canonicalSessionKey
        let modelWorkspaceGeneration = model.workspaceGeneration
        let modelWorkspaceScope = model.currentWorkspaceScope
        let keepKeyboard = clearComposer && composerFocused
        let wasStopped = session.state == .stopped
        let canDispatchQueued = showsQueue
        let compactPending = model.compactBlocksMessages(sourceKey)
        let currentTranscript = model.transcript(sourceKey)
        let currentItems = currentTranscript.items
        let capturedEpoch = AgentSendStore.shared.workspaceEpoch
        let lockToken = UUID()
        let sendState = AgentSendStore.shared.state(for: sourceKey)

        AgentSendStore.shared.pruneSettledDirect(for: sourceKey, in: sendState, items: currentItems, engine: session.engine, currentEpoch: currentTranscript.epoch)
        let hasActiveDirect = AgentPendingSend.hasActiveDirectSend(in: sendState.pending, items: currentItems, engine: session.engine, currentEpoch: currentTranscript.epoch)
        let queued = canDispatchQueued && !wasStopped
            && (compactPending || session.state == .running || session.state == .waiting || !trayMessages.isEmpty || handingOver || hasActiveDirect)
            && ((session.liveIn == .nexbot && session.terminal != nil) || (session.engine == .claude && session.sendVia == "inbox") || session.managedProtocol)

        let reuse = failed.canReuseIdempotency
        let clientMessageId = reuse ? failed.clientMessageId : UUID().uuidString
        let requestId = reuse ? failed.requestId : UUID().uuidString
        let lastSentShape = reuse ? failed.lastSentShape : nil
        let entryUUID = UUID(uuidString: clientMessageId) ?? UUID()
        let known = reuse ? failed.known : Set(currentItems.map(\.id))
        let knownMaxTs = reuse ? failed.knownMaxTs : (currentItems.map(\.ts).max() ?? 0)
        let baselineLoaded = reuse ? failed.baselineLoaded : currentTranscript.loaded
        let baselineEpoch = reuse ? failed.baselineEpoch : currentTranscript.epoch
        let sentAt = reuse ? failed.at : Int(Date().timeIntervalSince1970 * 1000)
        let resolvedMessage = reuse ? failed.resolvedMessage : nil
        let resolvedForKey = reuse ? failed.resolvedForKey : nil
        let priorSendAttempted = reuse ? failed.sendAttempted : false
        let hasCachedUpload = !wasStopped && resolvedMessage != nil && resolvedForKey == sourceKey
        let priorUnfinishedUserID = (baselineEpoch == currentTranscript.epoch)
            ? AgentSendStore.shared.activeUnfinishedTurnUserID(for: sourceKey, items: currentItems, epoch: baselineEpoch)
            : nil

        let entry = AgentPendingSend(
            id: entryUUID,
            text: hasCachedUpload ? (resolvedMessage ?? failed.preview) : failed.preview,
            pasteRanges: failed.pasteRanges,
            localImages: hasCachedUpload ? [] : failed.images.filter { !$0.isVideo },
            uploading: !hasCachedUpload && (!failed.images.isEmpty || !failed.files.isEmpty),
            queueSubmission: queued,
            knownQueueIDs: queued ? Set(model.queues[sourceKey]?.entries.map(\.id) ?? []) : [],
            at: sentAt,
            known: known,
            knownMaxTs: knownMaxTs,
            baselineLoaded: baselineLoaded,
            baselineEpoch: baselineEpoch,
            priorUnfinishedTurnUserID: priorUnfinishedUserID
        )
        sendState.pending.append(entry)
        sendState.activeSendTokens.insert(lockToken)
        sendState.error = ""
        // Temporarily remove only this failed item while retrying; preserve all other failed items intact.
        sendState.removeFailedSubmission(clientMessageId: failed.clientMessageId)

        var ownsComposerDraft = false
        if clearComposer {
            ownsComposerDraft = clearComposerForSubmission(sourceKey: sourceKey, sendState: sendState, submittedFingerprint: failed.fingerprint)
            if keepKeyboard { composerFocused = true }
        }
        let clearedDraftVersion = sendState.draftVersion

        let attempt = AgentSubmissionAttempt(
            workspaceEpoch: capturedEpoch,
            workspaceGeneration: modelWorkspaceGeneration,
            workspaceScope: modelWorkspaceScope,
            viewKey: viewKey,
            sourceKey: sourceKey,
            clientMessageId: clientMessageId,
            requestId: requestId,
            lastSentShape: lastSentShape,
            rawDraft: failed.rawDraft,
            originalEditedAt: failed.originalEditedAt,
            skill: failed.skill,
            body: failed.body,
            images: failed.images,
            files: failed.files,
            textCards: failed.textCards,
            notes: failed.notes,
            goal: failed.goal,
            preserveWhitespace: failed.preserveWhitespace,
            preview: failed.preview,
            resolvedMessage: resolvedMessage,
            resolvedForKey: resolvedForKey,
            known: known,
            knownMaxTs: knownMaxTs,
            baselineLoaded: baselineLoaded,
            baselineEpoch: baselineEpoch,
            at: sentAt,
            fingerprint: failed.fingerprint,
            ownsComposerDraft: ownsComposerDraft,
            clearedDraftVersion: clearedDraftVersion,
            sendAttempted: priorSendAttempted
        )

        Task {
            await performSend(
                attempt: attempt,
                entry: entry,
                initialSendState: sendState,
                lockToken: lockToken,
                wasStopped: wasStopped,
                canDispatchQueued: canDispatchQueued,
                queued: queued
            )
        }
    }

    private func performSend(
        attempt initialAttempt: AgentSubmissionAttempt,
        entry: AgentPendingSend,
        initialSendState: AgentSessionSendState,
        lockToken: UUID,
        wasStopped: Bool,
        canDispatchQueued: Bool,
        queued: Bool
    ) async {
        var attempt = initialAttempt
        let sourceKey = attempt.sourceKey
        let capturedEpoch = attempt.workspaceEpoch
        let hadPriorUncertainAttempt = attempt.sendAttempted
        var dispatchedThisAttempt = false
        var usedDirectStrategy = false
        var targetKey = sourceKey
        var activeSendState = initialSendState
        var lastNavigatedKey: CliSessionKey?
        defer {
            let live = AgentSendStore.shared.resolveLiveState(activeSendState)
            AgentSendStore.shared.releaseSendLock(lockToken, sourceState: live, targetKey: targetKey)
            if activeSendState !== live {
                activeSendState.activeSendTokens.remove(lockToken)
            }
            if initialSendState !== live && initialSendState !== activeSendState {
                AgentSendStore.shared.releaseSendLock(lockToken, sourceState: initialSendState, targetKey: sourceKey)
            }
        }

        func followRekeyIfMounted(from prevKey: CliSessionKey, to nextKey: CliSessionKey) {
            if lastNavigatedKey != nextKey
                && (shouldFollowRekey(prevKey) || shouldFollowRekey(attempt.viewKey) || (lastNavigatedKey.map(shouldFollowRekey) ?? false)) {
                lastNavigatedKey = nextKey
                onKeyChange(nextKey)
            }
        }

        @discardableResult
        func syncCanonicalTargetKey() -> Bool {
            let prevState = activeSendState
            let live = AgentSendStore.shared.resolveLiveState(prevState)
            activeSendState = live
            let currentCanonical = AgentSendStore.shared.canonicalKey(for: targetKey)
            if live !== prevState {
                let targetHasConflictingDraft = AgentDrafts.hasEditableComposerPayload(for: currentCanonical)
                    || (AgentDrafts.goals[currentCanonical] != nil && AgentDrafts.goals[currentCanonical] != attempt.goal)
                    || !(live.restoredSkill ?? "").isEmpty
                attempt.clearedDraftVersion = targetHasConflictingDraft
                    ? live.draftVersion &- 1
                    : live.draftVersion
            }
            guard currentCanonical != targetKey else { return false }
            let prevKey = targetKey
            targetKey = currentCanonical
            followRekeyIfMounted(from: prevKey, to: currentCanonical)
            if !attempt.sendAttempted {
                if attempt.resolvedForKey != currentCanonical {
                    attempt.resolvedMessage = nil
                    attempt.resolvedForKey = nil
                }
                let nextTranscript = model.transcript(currentCanonical)
                let nextItems = nextTranscript.items
                attempt.known = Set(nextItems.map(\.id))
                attempt.knownMaxTs = nextItems.map(\.ts).max() ?? 0
                attempt.baselineLoaded = nextTranscript.loaded
                attempt.baselineEpoch = nextTranscript.epoch
                let nextUnfinished = AgentSendStore.shared.activeUnfinishedTurnUserID(
                    for: currentCanonical,
                    items: nextItems,
                    epoch: nextTranscript.epoch
                )
                if let idx = activeSendState.pending.firstIndex(where: { $0.id == entry.id }) {
                    activeSendState.pending[idx].known = attempt.known
                    activeSendState.pending[idx].knownMaxTs = attempt.knownMaxTs
                    activeSendState.pending[idx].baselineLoaded = attempt.baselineLoaded
                    activeSendState.pending[idx].baselineEpoch = attempt.baselineEpoch
                    activeSendState.pending[idx].priorUnfinishedTurnUserID = nextUnfinished
                }
            }
            return true
        }

        func isAttemptAlive(for checkKey: CliSessionKey? = nil) -> Bool {
            _ = syncCanonicalTargetKey()
            let live = AgentSendStore.shared.resolveLiveState(activeSendState)
            activeSendState = live
            guard AgentSendStore.shared.isValid(live, expectedEpoch: capturedEpoch),
                  model.activeClient(generation: attempt.workspaceGeneration, scope: attempt.workspaceScope) != nil,
                  live.activeSendTokens.contains(lockToken) else { return false }
            let keyToCheck = checkKey ?? targetKey
            if let mapped = AgentSendStore.shared.existingState(for: keyToCheck) {
                return mapped === live
            }
            // Allow an un-adopted freshly returned `continued.key` only while `targetKey` itself is still live and owned by `live`.
            return checkKey != nil
                && checkKey != targetKey
                && AgentSendStore.shared.existingState(for: targetKey) === live
        }

        func activeScopedClient() throws -> CoreClient {
            guard isAttemptAlive(),
                  let liveClient = model.activeClient(generation: attempt.workspaceGeneration, scope: attempt.workspaceScope) else {
                throw CancellationError()
            }
            return liveClient
        }

        func handleRekeyIfNeeded(requestedKey: CliSessionKey, returnedKey: CliSessionKey, stateBeforeContinue: AgentSessionSendState) {
            let currentCanonical = AgentSendStore.shared.canonicalKey(for: requestedKey)
            let returnedCanonical = AgentSendStore.shared.canonicalKey(for: returnedKey)
            if returnedCanonical == currentCanonical {
                // Already converged (e.g. `continueSessionDetailed` adopted `A -> B`, or `A -> B -> C` completed before stale `B` returned).
                let prev = targetKey
                targetKey = currentCanonical
                if currentCanonical != prev || currentCanonical != requestedKey {
                    followRekeyIfMounted(from: requestedKey, to: currentCanonical)
                }
                return
            }
            if currentCanonical != requestedKey {
                // External workbench event already moved `requestedKey` to a newer canonical key `C` while `/continue` was in flight.
                // Never adopt `C` backward to the stale `returnedKey`.
                let prev = targetKey
                targetKey = currentCanonical
                if currentCanonical != prev || currentCanonical != requestedKey {
                    followRekeyIfMounted(from: requestedKey, to: currentCanonical)
                }
                return
            }
            guard returnedKey != requestedKey else { return }
            let stateBeforeAdopt = activeSendState
            AgentDrafts.adopt(from: requestedKey, to: returnedKey)
            let canonicalNext = AgentSendStore.shared.canonicalKey(for: returnedKey)
            guard canonicalNext != requestedKey else { return }
            targetKey = canonicalNext
            let live = AgentSendStore.shared.resolveLiveState(activeSendState)
            activeSendState = live
            if live !== stateBeforeAdopt && live !== stateBeforeContinue {
                let targetHasConflictingDraft = AgentDrafts.hasEditableComposerPayload(for: canonicalNext)
                    || (AgentDrafts.goals[canonicalNext] != nil && AgentDrafts.goals[canonicalNext] != attempt.goal)
                    || !(live.restoredSkill ?? "").isEmpty
                attempt.clearedDraftVersion = targetHasConflictingDraft
                    ? live.draftVersion &- 1
                    : live.draftVersion
            }
            if !attempt.sendAttempted {
                if attempt.resolvedForKey != canonicalNext {
                    attempt.resolvedMessage = nil
                    attempt.resolvedForKey = nil
                }
                let nextTranscript = model.transcript(canonicalNext)
                let nextItems = nextTranscript.items
                attempt.known = Set(nextItems.map(\.id))
                attempt.knownMaxTs = nextItems.map(\.ts).max() ?? 0
                attempt.baselineLoaded = nextTranscript.loaded
                attempt.baselineEpoch = nextTranscript.epoch
                let nextUnfinished = AgentSendStore.shared.activeUnfinishedTurnUserID(
                    for: canonicalNext,
                    items: nextItems,
                    epoch: nextTranscript.epoch
                )
                if let idx = live.pending.firstIndex(where: { $0.id == entry.id }) {
                    live.pending[idx].known = attempt.known
                    live.pending[idx].knownMaxTs = attempt.knownMaxTs
                    live.pending[idx].baselineLoaded = attempt.baselineLoaded
                    live.pending[idx].baselineEpoch = attempt.baselineEpoch
                    live.pending[idx].priorUnfinishedTurnUserID = nextUnfinished
                }
            }
            followRekeyIfMounted(from: requestedKey, to: canonicalNext)
        }

        // First-line liveness gate before any continuation, cache hit, upload, or network call.
        guard isAttemptAlive() else { return }

        var deferredUnavailableCleanup: (submittedKey: CliSessionKey, version: Int, chosenModel: String, effort: String?, clearEffort: Bool)?
        do {
            // Phase 1: run all session continuation/configuration calls BEFORE uploading attachments so any rekey settles first.
            if wasStopped {
                guard isAttemptAlive() else { return }
                let requestedKey = targetKey
                let submittedKey = session.key
                let canonicalSubmitted = AgentSendStore.shared.canonicalKey(for: submittedKey)
                let submittedSelectionVersion = modelSelectionVersion
                let submittedChosenModel = chosenModel
                let submittedEffort = effort
                let confirmedUnavailableDynamicModel = isDynamicChosenModelConfirmedUnavailable
                let stateBefore = activeSendState
                let activeModel = outboundChosenModel
                let level = canSetOnResume ? outboundEffort : nil
                let requestedModel = canSetOnResume && !activeModel.isEmpty ? activeModel : nil
                let mode = pendingPermission
                let continued = try await model.continueSessionDetailed(requestedKey, effort: level, model: requestedModel, permissions: mode)
                let checkKey: CliSessionKey? = (AgentSendStore.shared.canonicalKey(for: requestedKey) == requestedKey) ? continued.key : nil
                guard isAttemptAlive(for: checkKey) else { return }
                handleRekeyIfNeeded(requestedKey: requestedKey, returnedKey: continued.key, stateBeforeContinue: stateBefore)
                let canonicalTarget = AgentSendStore.shared.canonicalKey(for: targetKey)
                let selectionUnchanged = session.key == submittedKey
                    && modelSelectionVersion == submittedSelectionVersion
                    && chosenModel == submittedChosenModel
                    && effort == submittedEffort
                let stillConfirmedUnavailable = confirmedUnavailableDynamicModel && isDynamicChosenModelConfirmedUnavailable
                if stillConfirmedUnavailable && selectionUnchanged {
                    chosenModel = ""
                    chosenModelFromUser = false
                    userExplicitlySelectedDefaultModel = false
                    AgentDrafts.models[canonicalSubmitted] = nil
                    AgentDrafts.models[canonicalTarget] = nil
                    if level == nil {
                        effort = nil
                        AgentDrafts.efforts[canonicalSubmitted] = nil
                        AgentDrafts.efforts[canonicalTarget] = nil
                    }
                }
                if continued.pendingHandoff != true {
                    if let mode { tookPermission(canonicalTarget, mode) }
                    if let level {
                        AgentDrafts.appliedEfforts[canonicalTarget] = level
                        if selectionUnchanged { AgentDrafts.efforts[canonicalTarget] = level }
                    } else if stillConfirmedUnavailable && selectionUnchanged {
                        AgentDrafts.appliedEfforts[canonicalSubmitted] = nil
                        AgentDrafts.appliedEfforts[canonicalTarget] = nil
                    }
                    if let requestedModel {
                        AgentDrafts.appliedModels[canonicalTarget] = requestedModel
                        if selectionUnchanged { AgentDrafts.models[canonicalTarget] = requestedModel }
                    } else if stillConfirmedUnavailable && selectionUnchanged {
                        AgentDrafts.appliedModels[canonicalSubmitted] = nil
                        AgentDrafts.appliedModels[canonicalTarget] = nil
                    }
                    if userExplicitlySelectedDefaultModel && selectionUnchanged {
                        userExplicitlySelectedDefaultModel = false
                    }
                }
                if let g = attempt.goal,
                   AgentDrafts.goals[canonicalTarget] == nil,
                   activeSendState.draftVersion == attempt.clearedDraftVersion {
                    AgentDrafts.goals[canonicalTarget] = g
                }
            }

            if ((canDispatchQueued && session.managedProtocol) || session.canTakeOverProtocol) && !wasStopped && canConfigureProtocol {
                guard isAttemptAlive() else { return }
                let canonicalTarget = AgentSendStore.shared.canonicalKey(for: targetKey)
                let submittedKey = session.key
                let canonicalSubmitted = AgentSendStore.shared.canonicalKey(for: submittedKey)
                let submittedSelectionVersion = modelSelectionVersion
                let submittedChosenModel = chosenModel
                let submittedEffort = effort
                let previousModel = AgentDrafts.appliedModels[canonicalTarget]
                let omittedDynamicModel = isDynamicChosenModelOmitted
                let confirmedUnavailableDynamicModel = isDynamicChosenModelConfirmedUnavailable
                let activeModel = outboundChosenModel
                let requestedModel: String?
                if !activeModel.isEmpty {
                    requestedModel = activeModel
                } else if !omittedDynamicModel && userExplicitlySelectedDefaultModel && previousModel != nil {
                    requestedModel = activeCatalog.current
                } else {
                    requestedModel = nil
                }
                let level = outboundEffort
                let mode = pendingPermission
                if (requestedModel != nil && requestedModel != previousModel) || (level != nil && level != AgentDrafts.appliedEfforts[canonicalTarget]) || mode != nil {
                    guard isAttemptAlive() else { return }
                    let requestedKey = targetKey
                    let stateBefore = activeSendState
                    let continued = try await model.continueSessionDetailed(requestedKey, effort: level, model: requestedModel, permissions: mode)
                    let checkKey: CliSessionKey? = (AgentSendStore.shared.canonicalKey(for: requestedKey) == requestedKey) ? continued.key : nil
                    guard isAttemptAlive(for: checkKey) else { return }
                    handleRekeyIfNeeded(requestedKey: requestedKey, returnedKey: continued.key, stateBeforeContinue: stateBefore)
                    let updatedCanonical = AgentSendStore.shared.canonicalKey(for: targetKey)
                    let selectionUnchanged = session.key == submittedKey
                        && modelSelectionVersion == submittedSelectionVersion
                        && chosenModel == submittedChosenModel
                        && effort == submittedEffort
                    let stillConfirmedUnavailable = confirmedUnavailableDynamicModel && isDynamicChosenModelConfirmedUnavailable
                    if stillConfirmedUnavailable && selectionUnchanged {
                        chosenModel = ""
                        chosenModelFromUser = false
                        userExplicitlySelectedDefaultModel = false
                        AgentDrafts.models[canonicalSubmitted] = nil
                        AgentDrafts.models[updatedCanonical] = nil
                        if level == nil {
                            effort = nil
                            AgentDrafts.efforts[canonicalSubmitted] = nil
                            AgentDrafts.efforts[updatedCanonical] = nil
                        }
                    }
                    if continued.pendingHandoff != true {
                        if let requestedModel {
                            AgentDrafts.appliedModels[updatedCanonical] = requestedModel
                        } else if stillConfirmedUnavailable && selectionUnchanged {
                            AgentDrafts.appliedModels[canonicalSubmitted] = nil
                            AgentDrafts.appliedModels[updatedCanonical] = nil
                        }
                        if let level {
                            AgentDrafts.appliedEfforts[updatedCanonical] = level
                        } else if stillConfirmedUnavailable && selectionUnchanged {
                            AgentDrafts.appliedEfforts[canonicalSubmitted] = nil
                            AgentDrafts.appliedEfforts[updatedCanonical] = nil
                        }
                        if let mode { tookPermission(updatedCanonical, mode) }
                        if userExplicitlySelectedDefaultModel && selectionUnchanged {
                            userExplicitlySelectedDefaultModel = false
                        }
                    }
                } else if confirmedUnavailableDynamicModel {
                    deferredUnavailableCleanup = (submittedKey, submittedSelectionVersion, submittedChosenModel, submittedEffort, level == nil)
                }
            }
            var claudeSettings: CliClaudeSettings?
            if canDispatchQueued && !wasStopped && canSetOnSend {
                guard isAttemptAlive() else { return }
                let canonicalTarget = AgentSendStore.shared.canonicalKey(for: targetKey)
                let applied = AgentDrafts.appliedModels[canonicalTarget]
                let activeModel = effectiveChosenModel
                let wanted = activeModel.isEmpty ? (applied == nil ? nil : activeCatalog.current) : activeModel
                let needModel = wanted != nil && wanted != applied
                let appliedEffort = AgentDrafts.appliedEfforts[canonicalTarget]
                let resolvedEffort = outboundEffort
                let needEffort = resolvedEffort != nil && (needModel || (effectiveEffort != appliedEffort && resolvedEffort != appliedEffort))
                if model.workbenchMeta[targetKey]?.hasPendingHandoff == true && (needModel || needEffort || pendingPermission != nil) {
                    guard isAttemptAlive() else { return }
                    let requestedKey = targetKey
                    let stateBefore = activeSendState
                    let continued = try await model.continueSessionDetailed(
                        requestedKey,
                        effort: needEffort ? resolvedEffort : nil,
                        model: needModel ? wanted : nil,
                        permissions: pendingPermission
                    )
                    let checkKey: CliSessionKey? = (AgentSendStore.shared.canonicalKey(for: requestedKey) == requestedKey) ? continued.key : nil
                    guard isAttemptAlive(for: checkKey) else { return }
                    handleRekeyIfNeeded(requestedKey: requestedKey, returnedKey: continued.key, stateBeforeContinue: stateBefore)
                    let updatedCanonical = AgentSendStore.shared.canonicalKey(for: targetKey)
                    if continued.pendingHandoff != true {
                        if let wanted, needModel { AgentDrafts.appliedModels[updatedCanonical] = wanted }
                        if let level = resolvedEffort, needEffort { AgentDrafts.appliedEfforts[updatedCanonical] = level }
                        if let mode = pendingPermission { tookPermission(updatedCanonical, mode) }
                    }
                } else if needModel || needEffort {
                    guard features.contains("claudeSettings") else {
                        throw CoreError(kind: .http, message: "电脑端版本过旧，升级后可用")
                    }
                    claudeSettings = CliClaudeSettings(model: needModel ? wanted : nil, effort: needEffort ? resolvedEffort : nil)
                }
            }

            // Phase 2: prepare media/files against the canonical `targetKey`; if an external WS rekey moves `targetKey`
            // during upload, re-prepare against the new `targetKey` (up to 2 attempts) so attachments and send target match.
            var preparedMessage: String?
            for prepareAttempt in 0..<2 {
                guard isAttemptAlive() else { return }
                let uploadKey = targetKey
                if let cached = attempt.resolvedMessage, attempt.resolvedForKey == uploadKey {
                    preparedMessage = cached
                    break
                }
                do {
                    let withImages = try await model.imageMessage(uploadKey, text: attempt.body, images: attempt.images, preserveWhitespace: attempt.preserveWhitespace)
                    guard isAttemptAlive() else { return }
                    if targetKey != uploadKey { continue }
                    let fileRefs = try await uploadFiles(
                        attempt.files,
                        to: uploadKey,
                        clientProvider: { try activeScopedClient() },
                        isAlive: { isAttemptAlive() }
                    )
                    guard isAttemptAlive() else { return }
                    if targetKey != uploadKey { continue }
                    let built = ([withImages] + fileRefs).filter { !$0.isEmpty }.joined(separator: "\n\n")
                    guard built.utf8.count <= CoreClient.cliMaxSendBytes else {
                        throw CoreError(kind: .http, message: "消息和附件内容超过可发送长度", status: 400, code: "too_large")
                    }
                    attempt.resolvedMessage = built
                    attempt.resolvedForKey = uploadKey
                    preparedMessage = built
                    break
                } catch is RekeyedDuringUploadError {
                    guard isAttemptAlive() else { return }
                    continue
                } catch {
                    guard isAttemptAlive() else { return }
                    if targetKey != uploadKey && prepareAttempt == 0 {
                        continue
                    }
                    throw error
                }
            }
            guard let message = preparedMessage else {
                throw CoreError(kind: .http, message: "会话已切换，请重试发送")
            }

            // Phase 3: dispatch with stable `clientMessageId`, shape-matched `requestId`, and freshest workspace-scoped client.
            let liveClient = try activeScopedClient()
            // Another client may have requested compaction while these files were uploaded.
            let compactNow = model.compactBlocksMessages(targetKey)
            let strategy = CliSessions.sendStrategy(for: session, queued: queued, compactBlocks: compactNow)
            let useQueue = (strategy == .workbenchQueue)
            let liveState = activeSendState
            if let index = liveState.pending.firstIndex(where: { $0.id == entry.id }) {
                liveState.pending[index].text = message
                liveState.pending[index].localImages = []
                liveState.pending[index].uploading = false
                liveState.pending[index].queueSubmission = useQueue
            }

            if message.trimmingCharacters(in: .whitespacesAndNewlines).range(of: #"^/(?:model|effort)[ \t]+\S+\z"#, options: [.regularExpression, .caseInsensitive]) != nil {
                claudeSettings = nil
            }
            let receipt: CliSendResult?
            switch strategy {
            case .workbenchQueue:
                let shape = AgentSendRequestShape(key: targetKey, queued: true, message: message, claudeSettings: claudeSettings)
                if attempt.lastSentShape != shape {
                    attempt.requestId = UUID().uuidString
                    attempt.lastSentShape = shape
                }
                dispatchedThisAttempt = true
                attempt.sendAttempted = true
                receipt = try await liveClient.cliEnqueue(
                    key: targetKey,
                    text: message,
                    clientMessageId: attempt.clientMessageId,
                    requestId: attempt.requestId,
                    claudeSettings: claudeSettings, pasteRanges: entry.pasteRanges
                )
            case .workbenchSend:
                let shape = AgentSendRequestShape(key: targetKey, queued: false, message: message, claudeSettings: claudeSettings)
                if attempt.lastSentShape != shape {
                    attempt.requestId = UUID().uuidString
                    attempt.lastSentShape = shape
                }
                dispatchedThisAttempt = true
                attempt.sendAttempted = true
                receipt = try await Self.sendWithScopedClient(
                    liveClient,
                    key: targetKey,
                    text: message,
                    clientMessageId: attempt.clientMessageId,
                    requestId: attempt.requestId,
                    preserveWhitespace: attempt.preserveWhitespace,
                    pasteRanges: entry.pasteRanges,
                    claudeSettings: claudeSettings
                )
            case .direct:
                claudeSettings = nil
                usedDirectStrategy = true
                dispatchedThisAttempt = true
                attempt.sendAttempted = true
                receipt = try await Self.sendWithScopedClient(
                    liveClient,
                    key: targetKey,
                    text: message,
                    clientMessageId: nil,
                    requestId: nil,
                    preserveWhitespace: attempt.preserveWhitespace,
                    pasteRanges: entry.pasteRanges
                )
            }
            guard isAttemptAlive() else { return }
            if let change = claudeSettings, let receipt {
                let key = AgentSendStore.shared.canonicalKey(for: targetKey)
                if receipt.dispatched {
                    recordSettings(change, for: key)
                } else if let id = receipt.messageId {
                    if change.model != nil { AgentDrafts.appliedModels[key] = nil }
                    AgentDrafts.appliedEfforts[key] = nil
                    pendingSettings = (key, id, change)
                    settleSettings()
                }
            }
            if let cleanup = deferredUnavailableCleanup {
                let selectionUnchanged = session.key == cleanup.submittedKey
                    && modelSelectionVersion == cleanup.version
                    && chosenModel == cleanup.chosenModel
                    && effort == cleanup.effort
                if selectionUnchanged && isDynamicChosenModelConfirmedUnavailable {
                    let canonicalSubmitted = AgentSendStore.shared.canonicalKey(for: cleanup.submittedKey)
                    let canonicalTarget = AgentSendStore.shared.canonicalKey(for: targetKey)
                    chosenModel = ""
                    chosenModelFromUser = false
                    userExplicitlySelectedDefaultModel = false
                    AgentDrafts.models[canonicalSubmitted] = nil
                    AgentDrafts.models[canonicalTarget] = nil
                    AgentDrafts.appliedModels[canonicalSubmitted] = nil
                    AgentDrafts.appliedModels[canonicalTarget] = nil
                    if cleanup.clearEffort {
                        effort = nil
                        AgentDrafts.efforts[canonicalSubmitted] = nil
                        AgentDrafts.efforts[canonicalTarget] = nil
                        AgentDrafts.appliedEfforts[canonicalSubmitted] = nil
                        AgentDrafts.appliedEfforts[canonicalTarget] = nil
                    }
                }
            }
            Self.applySendReceipt(
                receipt,
                entryId: entry.id,
                targetKey: targetKey,
                engine: session.engine,
                model: model,
                in: activeSendState
            )
            if receipt?.dispatched == false {
                _ = await model.refreshQueueAuthoritative(targetKey)
                guard isAttemptAlive() else { return }
            }
            if targetKey != sourceKey {
                followRekeyIfMounted(from: sourceKey, to: targetKey)
            }
        } catch {
            guard isAttemptAlive() else { return }
            let liveState = activeSendState
            liveState.pending.removeAll { $0.id == entry.id }
            if targetKey != sourceKey,
               let sourceState = AgentSendStore.shared.existingState(for: sourceKey),
               sourceState !== liveState {
                sourceState.pending.removeAll { $0.id == entry.id }
            }
            let wrapped = CoreError.wrap(error)
            let status = wrapped.status
            let is4xx = status.map { (400..<500).contains($0) } ?? false
            let isConflict = status == 409
            let canReuseIdempotency: Bool
            if usedDirectStrategy && !hadPriorUncertainAttempt {
                canReuseIdempotency = false
            } else if isConflict {
                // 409 conflict: preserve `clientMessageId` for dedup, clear `lastSentShape` so next retry mints a fresh `requestId`.
                canReuseIdempotency = true
                attempt.lastSentShape = nil
            } else if !dispatchedThisAttempt && hadPriorUncertainAttempt {
                // Preparation failure on a retry must never discard an earlier uncertain delivery's `clientMessageId`.
                canReuseIdempotency = true
            } else if wrapped.code == "too_large" {
                canReuseIdempotency = false
            } else if hadPriorUncertainAttempt {
                canReuseIdempotency = true
            } else {
                canReuseIdempotency = !is4xx
            }
            let effectiveSendAttempted = hadPriorUncertainAttempt || dispatchedThisAttempt
            let canonicalTarget = AgentSendStore.shared.canonicalKey(for: targetKey)

            // Pre-reconcile against authoritative queue/anchors before recording a failure or restoring a draft.
            if effectiveSendAttempted && canReuseIdempotency {
                let liveEntries = model.queues[canonicalTarget]?.entries ?? []
                let anchorEntries = model.queueAnchors[canonicalTarget]?.values.map(\.entry) ?? []
                let matchedInQueue = (liveEntries + anchorEntries).contains { existing in
                    existing.clientMessageId == attempt.clientMessageId
                        && existing.status != "withdrawn"
                        && existing.status != "failed"
                }
                if matchedInQueue {
                    if targetKey != sourceKey {
                        followRekeyIfMounted(from: sourceKey, to: targetKey)
                    }
                    return
                }
            }

            let composerBoxEmptyForTarget = hydratedKey.map { AgentSendStore.shared.canonicalKey(for: $0) } != canonicalTarget
                || (draft.isEmpty && images.isEmpty && files.isEmpty && textCards.isEmpty && notes.isEmpty && skill.isEmpty)
            let canRestore = attempt.ownsComposerDraft
                && liveState.draftVersion == attempt.clearedDraftVersion
                && !AgentDrafts.hasEditableComposerPayload(for: canonicalTarget)
                && AgentDrafts.goals[canonicalTarget] == attempt.goal
                && (liveState.restoredSkill ?? "").isEmpty
                && composerBoxEmptyForTarget
            if canRestore {
                Self.storeDrafts(
                    for: canonicalTarget,
                    text: attempt.rawDraft,
                    editedAt: attempt.originalEditedAt,
                    skill: attempt.skill,
                    images: attempt.images,
                    files: attempt.files,
                    cards: attempt.textCards,
                    notes: attempt.notes
                )
                liveState.restoredSkill = attempt.skill.isEmpty ? nil : attempt.skill
                AgentSendStore.shared.recordClearedFingerprint(nil, for: canonicalTarget)
                AgentSendStore.shared.emitSyncDirective(
                    { .restoreFromStore(nonce: $0) },
                    for: canonicalTarget,
                    into: liveState
                )
            }
            let errorMessage = CliErrorText.text(for: error, fallback: "没能发送")
            liveState.upsertFailedSubmission(AgentFailedSubmission(
                clientMessageId: attempt.clientMessageId,
                requestId: attempt.requestId,
                lastSentShape: canReuseIdempotency ? attempt.lastSentShape : nil,
                outboxID: nil,
                canReuseIdempotency: canReuseIdempotency,
                sendAttempted: effectiveSendAttempted,
                errorMessage: errorMessage,
                rawDraft: attempt.rawDraft,
                originalEditedAt: attempt.originalEditedAt,
                skill: attempt.skill,
                body: attempt.body,
                images: attempt.images,
                files: attempt.files,
                textCards: attempt.textCards,
                pasteRanges: entry.pasteRanges,
                notes: attempt.notes,
                goal: attempt.goal,
                preserveWhitespace: attempt.preserveWhitespace,
                preview: attempt.preview,
                resolvedMessage: canReuseIdempotency ? attempt.resolvedMessage : nil,
                resolvedForKey: canReuseIdempotency ? attempt.resolvedForKey : nil,
                known: attempt.known,
                knownMaxTs: attempt.knownMaxTs,
                baselineLoaded: attempt.baselineLoaded,
                baselineEpoch: attempt.baselineEpoch,
                at: attempt.at,
                fingerprint: attempt.fingerprint,
                restoredIntoComposer: canRestore,
                restoredDraftVersion: canRestore ? liveState.draftVersion : nil
            ))
            if effectiveSendAttempted && canReuseIdempotency {
                let refreshKey = canonicalTarget
                Task { @MainActor in
                    _ = await model.refreshQueueAuthoritative(refreshKey)
                }
            }
            if targetKey != sourceKey {
                followRekeyIfMounted(from: sourceKey, to: targetKey)
            }
        }
    }

    private func interrupt() async {
        let targetKey = canonicalSessionKey
        let capturedEpoch = AgentSendStore.shared.workspaceEpoch
        let modelWorkspaceGeneration = model.workspaceGeneration
        let modelWorkspaceScope = model.currentWorkspaceScope
        let state = AgentSendStore.shared.state(for: targetKey)
        state.error = ""
        let interrupted = state.pending.last(where: { !$0.queueSubmission })?.id
        func isInterruptAlive() -> Bool {
            let live = AgentSendStore.shared.resolveLiveState(state)
            let liveKey = AgentSendStore.shared.canonicalKey(for: targetKey)
            return AgentSendStore.shared.isValid(live, expectedEpoch: capturedEpoch)
                && model.activeClient(generation: modelWorkspaceGeneration, scope: modelWorkspaceScope) != nil
                && AgentSendStore.shared.existingState(for: liveKey) === live
        }
        do {
            guard isInterruptAlive(),
                  let liveClient = model.activeClient(generation: modelWorkspaceGeneration, scope: modelWorkspaceScope) else { return }
            let liveKey = AgentSendStore.shared.canonicalKey(for: targetKey)
            try await liveClient.cliInterrupt(key: liveKey, requestId: UUID().uuidString)
            guard isInterruptAlive() else { return }
            let live = AgentSendStore.shared.resolveLiveState(state)
            if let interrupted,
               let index = live.pending.firstIndex(where: { $0.id == interrupted }) {
                live.pending[index].waitCancelled = true
            }
        } catch {
            guard isInterruptAlive() else { return }
            let live = AgentSendStore.shared.resolveLiveState(state)
            live.error = CliErrorText.text(for: error)
        }
    }
}

#if os(macOS)
@MainActor
private final class AgentSuggestionKeyMonitorBox {
    var active = false
    weak var hostView: NSView?
    private weak var observedWindow: NSWindow?
    private var windowObservers: [NSObjectProtocol] = []
    private var onTab: (@MainActor () -> Bool)?
    private var onEscape: (@MainActor () -> Bool)?
    private var token: Any?

    func update(
        hostView: NSView?,
        active: Bool,
        onTab: @escaping @MainActor () -> Bool,
        onEscape: @escaping @MainActor () -> Bool
    ) {
        self.hostView = hostView
        self.active = active
        if active {
            self.onTab = onTab
            self.onEscape = onEscape
        } else {
            self.onTab = nil
            self.onEscape = nil
        }
        bindWindowObservers(to: hostView?.window)
        syncMonitor()
    }

    func handleWindowChange(for view: NSView) {
        self.hostView = view
        let detached = observedWindow != nil && view.window == nil
        bindWindowObservers(to: view.window)
        if detached {
            uninstall(clearCallbacks: true)
        } else {
            syncMonitor()
        }
    }

    func teardown() {
        active = false
        hostView = nil
        removeWindowObservers()
        uninstall(clearCallbacks: true)
    }

    private func bindWindowObservers(to window: NSWindow?) {
        guard observedWindow !== window else { return }
        removeWindowObservers()
        observedWindow = window
        guard let window else { return }
        let names: [Notification.Name] = [
            NSWindow.didBecomeKeyNotification,
            NSWindow.didResignKeyNotification,
            NSWindow.willBeginSheetNotification,
            NSWindow.didEndSheetNotification,
            NSWindow.willCloseNotification,
        ]
        windowObservers = names.map { name in
            NotificationCenter.default.addObserver(forName: name, object: window, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated {
                    guard let self else { return }
                    if name == NSWindow.willCloseNotification {
                        self.removeWindowObservers()
                        self.uninstall(clearCallbacks: true)
                    } else if name == NSWindow.didResignKeyNotification || name == NSWindow.willBeginSheetNotification {
                        self.uninstall(clearCallbacks: false)
                    } else {
                        self.syncMonitor()
                    }
                }
            }
        }
    }

    private func removeWindowObservers() {
        for observer in windowObservers {
            NotificationCenter.default.removeObserver(observer)
        }
        windowObservers.removeAll()
        observedWindow = nil
    }

    private func syncMonitor() {
        guard active else {
            uninstall(clearCallbacks: true)
            return
        }
        guard onTab != nil,
              onEscape != nil,
              let hostView,
              let window = hostView.window,
              window.isKeyWindow,
              window.attachedSheet == nil,
              !hostView.isHiddenOrHasHiddenAncestor else {
            uninstall(clearCallbacks: false)
            return
        }
        install()
    }

    private func install() {
        guard token == nil else { return }
        token = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            let code = event.keyCode
            guard code == 48 || code == 53, !event.isARepeat else { return event }
            let flags = event.modifierFlags.intersection([.shift, .control, .option, .command])
            guard flags.isEmpty else { return event }
            let handled = MainActor.assumeIsolated { () -> Bool in
                guard let self, self.active,
                      let hostView = self.hostView,
                      let hostWindow = hostView.window,
                      let eventWindow = event.window,
                      hostWindow === eventWindow,
                      hostWindow.isKeyWindow,
                      hostWindow.attachedSheet == nil,
                      !hostView.isHiddenOrHasHiddenAncestor else { return false }
                guard let textView = hostWindow.firstResponder as? NSTextView,
                      textView.window === hostWindow,
                      textView.string.isEmpty,
                      !textView.hasMarkedText() else { return false }
                if let client = hostWindow.firstResponder as? any NSTextInputClient, client.hasMarkedText() {
                    return false
                }
                let hostRect = hostView.convert(hostView.bounds, to: nil)
                let visibleRect = textView.visibleRect.isEmpty ? textView.bounds : textView.visibleRect
                let responderRect = textView.convert(visibleRect, to: nil)
                let center = CGPoint(x: responderRect.midX, y: responderRect.midY)
                guard !hostRect.isEmpty, hostRect.insetBy(dx: -4, dy: -4).contains(center) else { return false }
                if code == 48 { return self.onTab?() ?? false }
                if code == 53 { return self.onEscape?() ?? false }
                return false
            }
            return handled ? nil : event
        }
    }

    private func uninstall(clearCallbacks: Bool) {
        if let token { NSEvent.removeMonitor(token) }
        token = nil
        if clearCallbacks {
            onTab = nil
            onEscape = nil
        }
    }
}

private struct AgentSuggestionKeyWindowReader: NSViewRepresentable {
    let box: AgentSuggestionKeyMonitorBox
    let active: Bool
    let onTab: @MainActor () -> Bool
    let onEscape: @MainActor () -> Bool

    func makeNSView(context: Context) -> Reader {
        let view = Reader()
        view.box = box
        box.update(hostView: view, active: active, onTab: onTab, onEscape: onEscape)
        return view
    }

    func updateNSView(_ nsView: Reader, context: Context) {
        nsView.box = box
        box.update(hostView: nsView, active: active, onTab: onTab, onEscape: onEscape)
    }

    static func dismantleNSView(_ nsView: Reader, coordinator: ()) {
        nsView.box?.teardown()
        nsView.box = nil
    }

    final class Reader: NSView {
        weak var box: AgentSuggestionKeyMonitorBox?
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            box?.handleWindowChange(for: self)
        }
    }
}

private struct AgentMacSuggestionKeyModifier: ViewModifier {
    let active: Bool
    let onTab: @MainActor () -> Bool
    let onEscape: @MainActor () -> Bool
    @State private var box = AgentSuggestionKeyMonitorBox()

    func body(content: Content) -> some View {
        content
            .background(
                AgentSuggestionKeyWindowReader(box: box, active: active, onTab: onTab, onEscape: onEscape)
                    .allowsHitTesting(false)
            )
            .onDisappear {
                box.teardown()
            }
    }
}

private extension View {
    func agentMacSuggestionKeys(
        active: Bool,
        onTab: @escaping @MainActor () -> Bool,
        onEscape: @escaping @MainActor () -> Bool
    ) -> some View {
        modifier(AgentMacSuggestionKeyModifier(active: active, onTab: onTab, onEscape: onEscape))
    }
}
#endif

/// How full the session's context is: a ring that fills with the share of the window the last request used (amber from
/// 70%, red from 90%); dashed while nothing is known. Tapping shows the numbers.
struct AgentContextRing: View {
    let usage: CliContextUsage?
    @State private var open = false

    private var color: Color {
        switch CliContext.level(usage) {
        case .full: Color(hex: 0xC2410C)
        case .high: Theme.approval
        default: Theme.success
        }
    }

    var body: some View {
        Button { open.toggle() } label: {
            ZStack {
                if let share = CliContext.share(usage) {
                    Circle().stroke(Theme.nexAgentBorder, lineWidth: 2.2)
                    Circle().trim(from: 0, to: min(1, max(0.04, share))).stroke(color, style: StrokeStyle(lineWidth: 2.2, lineCap: .round)).rotationEffect(.degrees(-90))
                } else {
                    Circle().stroke(Theme.nexAgentMuted, style: StrokeStyle(lineWidth: 1.4, dash: [2, 2]))
                }
            }
            .frame(width: 16, height: 16).padding(5).contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(CliContext.summary(usage))
        .accessibilityLabel(CliContext.summary(usage))
        .popover(isPresented: $open, arrowEdge: .bottom) {
            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Text("上下文").font(Theme.font(13, weight: .semibold)).foregroundStyle(Theme.nexAgentInk)
                    Spacer()
                    if let share = CliContext.share(usage) { Text("\(Int((share * 100).rounded()))%").font(Theme.font(15, weight: .semibold)).monospacedDigit() }
                }
                if let share = CliContext.share(usage) {
                    GeometryReader { geo in
                        ZStack(alignment: .leading) {
                            Capsule().fill(Theme.nexAgentInset)
                            Capsule().fill(color).frame(width: max(4, geo.size.width * min(1, share)))
                        }
                    }
                    .frame(height: 6)
                }
                Text(detail).font(.caption).foregroundStyle(Theme.nexAgentMuted).monospacedDigit()
            }
            .padding(14).frame(width: 240)
            .background(Theme.nexAgentSurface)
            #if os(iOS)
            .presentationCompactAdaptation(.popover)
            #endif
        }
    }

    private var detail: String {
        guard let usage else { return "暂无记录" }
        guard let window = usage.window else { return "已用 \(CliContext.tokens(usage.used)) tokens" }
        return "已用 \(CliContext.tokens(usage.used)) / \(CliContext.tokens(window)) tokens"
    }
}

/// Starts long transcripts scrolled to the bottom on iOS 18+/macOS 15+ without pushing short conversations to the bottom edge.
private struct InitialBottomScrollModifier: ViewModifier {
    func body(content: Content) -> some View {
        if #available(iOS 18.0, macOS 15.0, *) {
            content.defaultScrollAnchor(.bottom, for: .initialOffset)
        } else {
            content
        }
    }
}
