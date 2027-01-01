import Foundation
import Observation

/// One bot's conversation: message window, live streaming text, draft and send/stop actions.
@MainActor @Observable
public final class ConversationStore {
    public let botID: String
    /// Oldest first, strictly increasing `seq`.
    public private(set) var messages: [AgentMessage] = [] {
        didSet { cachedTimeline = nil }
    }
    public func hideDeletedMessages(_ ids: Set<String>) {
        messages.removeAll { ids.contains($0.id) }
        if let focusedMessageID, ids.contains(focusedMessageID) { self.focusedMessageID = nil }
    }
    /// Compact topic cards (Feishu / forked / private topics) interleaved inline in the main timeline.
    public private(set) var topics: [FinanceTopic] = [] {
        didSet { cachedTimeline = nil }
    }
    /// Live partial replies, one per running task.
    public private(set) var streaming: [StreamingText] = [] {
        didSet {
            if streaming.isEmpty != oldValue.isEmpty { hasStreamingReplies = !streaming.isEmpty }
        }
    }
    /// Presence changes only at the edges of a stream. History and placeholders do not need each delta.
    public private(set) var hasStreamingReplies = false
    /// Optimistic user messages currently in flight so sends appear immediately in the transcript.
    public private(set) var optimisticMessages: [OptimisticMessage] = []
    var hasAcceptedOptimisticMessages: Bool { optimisticMessages.contains(where: \.accepted) }
    /// More history exists before ``messages``.first; call ``loadOlder()``.
    public private(set) var hasOlder = false
    public private(set) var isLoadingOlder = false
    /// A first page or a local preview is ready to display. Only loadedSync confirms a server page.
    public private(set) var isLoaded = false
    /// A search hit is being viewed: ``messages`` is the window around that message (up to 40 before, 60 from it), not the
    /// latest page. Older history, read receipts and "back to bottom" are off until ``WorkspaceStore/showLatest(botID:)``
    /// or a sent message ends the view.
    public internal(set) var focusedMessageID: String? {
        didSet {
            cachedTimeline = nil
        }
    }
    /// Earliest unread message captured when entering this conversation before read receipts advance.
    public private(set) var unreadAnchorID: String?
    /// Earliest unread topic card when the earliest unread item in the merged timeline is a topic.
    public private(set) var unreadTopicAnchorID: String?
    /// Increments whenever a fresh unread jump anchor is resolved, so views re-scroll even for cached conversations.
    public private(set) var unreadJumpRevision = 0
    /// Last send or load error text (Core's message).
    public private(set) var sendError: String?
    /// Structured delivery status for the latest send (distinguishing notSent, uncertain, and acceptedSyncFailed).
    public private(set) var sendStatus: ConversationSendStatus?
    public private(set) var isSending = false
    /// True while waiting for an external bot (e.g. Grok Bot / Muse) to reply after a recent user message.
    public private(set) var isWaitingExternalReply = false
    /// Workspace serial when Core accepted the latest send. The typing row stays until a later snapshot is published.
    @ObservationIgnored var sendAcceptedSerial: Int?
    /// Changes at send initiation, even when a fast request finishes in the same UI update.
    public private(set) var sendRevision = 0
    /// Composer text. Survives resets; discarded only when the session ends.
    public var draft = ""
    /// The background job the next send replies to (回复后台任务), set from a report card; nil sends to the main chat.
    public var replyJob: JobReplyTarget?
    /// Files attached to the next message (up to 5), in the order they were added. Survive resets like ``draft``.
    public private(set) var attachments: [PendingAttachment] = []
    /// At least one file is still uploading; ``send(text:)`` waits (returns false) until it finishes.
    public var isUploadingAttachments: Bool { attachments.contains { $0.isUploading } }
    /// Files that are uploaded and will be sent with the next message.
    public var readyAttachments: [ChatAttachment] { attachments.compactMap(\.attachment) }
    /// The composer can send: there is text or a ready file, nothing is uploading or sending.
    public var canSend: Bool {
        !isSending && !isUploadingAttachments && (!draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || !readyAttachments.isEmpty)
    }
    /// Set by the UI while this conversation is visible and the window/scene is active; enables read receipts.
    public var isActive = false {
        didSet {
            if isActive && !oldValue { triggerMarkReadIfNeeded() }
            if !isActive && oldValue { latencyTracker.invalidateAll() }
        }
    }

    @ObservationIgnored let workspace: WorkspaceStore
    @ObservationIgnored let latencyTracker = BotLatencyTracker()
    @ObservationIgnored var loadedSync: SyncIdentity?
    @ObservationIgnored private(set) var refreshFrom: Int?

    /// Kept through a privacy update and not read again yet.
    @ObservationIgnored private(set) var unverified = false

    func applyPrivacyUpdate(from previous: SyncIdentity, to next: SyncIdentity) {
        generation += 1
        isLoadingOlder = false
        let clean = messages.keeping(from: previous, to: next)
        if next.isCallRetention(after: previous) {
            if let index = messages.indices.first(where: { messages[$0] != clean[$0] }) {
                refreshFrom = min(refreshFrom ?? Int.max, messages[index].seq)
                messages = clean
            }
        } else if let first = messages.first?.seq {
            unverified = true
            // Any row may have changed, so the whole window is read again behind the current one.
            refreshFrom = min(refreshFrom ?? Int.max, first)
            if clean.count < messages.count {
                messages = clean
                // A short window that lost rows is filled from the latest page instead.
                if hasOlder && clean.count < 100 { loadedSync = nil }
            }
        }
        loadedSync?.privacyEpoch = next.privacyEpoch
    }

    /// The quiet reload never arrived, so content that may have been withdrawn leaves the screen.
    func dropUnverified() { if unverified { reset(keepAcceptedOptimistic: true) } }
    @ObservationIgnored private var generation = 0
    @ObservationIgnored private var readPosition = 0
    @ObservationIgnored var pendingUnreadReadSeq: Int?
    @ObservationIgnored var pendingUnreadTopicCount = 0
    @ObservationIgnored var awaitingFreshUnread = false
    /// Same text keeps the same clientId, so a retry after a network error is never a duplicate.
    @ObservationIgnored private(set) var pending: (text: String, attachmentIDs: [String], clientID: String)?
    @ObservationIgnored private var pendingDeltas: [(taskID: String, text: String)] = []
    @ObservationIgnored private var deltaLengths: [String: Int] = [:]
    @ObservationIgnored private var deltaFlushTask: Task<Void, Never>?
    @ObservationIgnored private var lastDeltaFlushAt: Date = .distantPast
    @ObservationIgnored private var uploads: [String: Task<ChatAttachment, Error>] = [:]
    @ObservationIgnored private var lastExternalSend: (sourceKey: String, sentAt: Date)?
    @ObservationIgnored private var externalWaitTask: Task<Void, Never>?
    @ObservationIgnored private var externalWaitDeadline: Date?
    private static let externalReplyWaitSeconds: TimeInterval = 180

    init(botID: String, workspace: WorkspaceStore) { self.botID = botID; self.workspace = workspace }

    @ObservationIgnored private var cachedTimeline: [ChatTimelineItem]?

    /// Private topics rendered chronologically inside the main chat transcript.
    public var inlineTopics: [FinanceTopic] { topics.filter { !$0.isExternalGroup } }

    /// External group chats (Feishu / WeCom groups) grouped for the right-hand inspector.
    public var externalGroups: [ExternalGroupChat] { FinanceTopic.groupExternalTopics(topics) }

    /// Replaces the bot's full topic catalog (used by workspace-level directory refreshes).
    public func setTopics(_ nextTopics: [FinanceTopic]) {
        if topics != nextTopics { topics = nextTopics }
    }

    /// Main timeline merging regular messages with inline private topic cards chronologically
    /// (mirroring `topicTimeline()` in `src/personal/FinanceTopics.tsx`).
    /// External group chats are excluded from the main timeline and shown in the inspector.
    public var timelineItems: [ChatTimelineItem] {
        // Read all three observed inputs even on hits. A new view can open a warm conversation.
        let messages = self.messages, topics = self.topics, focus = focusedMessageID
        if let cachedTimeline { return cachedTimeline }
        guard focus == nil, !topics.isEmpty else {
            let items = messages.map(ChatTimelineItem.message)
            cachedTimeline = items
            return items
        }
        let topicIDs = Set(topics.map(\.id))
        var items: [ChatTimelineItem] = messages
            .filter { msg in msg.conversationID.map { !topicIDs.contains($0) } ?? true }
            .map { .message($0) }
        items.append(contentsOf: inlineTopics.map { .topic($0) })
        items.sort { $0.timestampMs < $1.timestampMs }
        cachedTimeline = items
        return items
    }

    /// `timelineItems.isEmpty` without building the merged list on every render.
    public var timelineIsEmpty: Bool {
        if focusedMessageID != nil { return messages.isEmpty }
        if !inlineTopics.isEmpty { return false }
        if topics.isEmpty { return messages.isEmpty }
        let topicIDs = Set(topics.map(\.id))
        return !messages.contains { msg in msg.conversationID.map { !topicIDs.contains($0) } ?? true }
    }

    /// Task IDs currently executing inside sub-conversations (topics), excluded from main-chat typing dots.
    public var topicActiveTaskIDs: Set<String> {
        Set(topics.compactMap { $0.activeTask?.string("id") })
    }

    /// The bot's newest unfinished main-chat task, if any.
    public var activeTask: AgentTask? {
        let excluded = topicActiveTaskIDs
        return workspace.state?.unfinishedTasks(botID: botID).first { !$0.isExternalGroup && !excluded.contains($0.id) }
    }
    public var canStop: Bool { activeTask.map { $0.status != "cancelling" } ?? false }

    func prepareUnreadJump(readSeq: Int, mainUnread: Int = 1, topicUnread: Int = 0) {
        guard focusedMessageID == nil else { return }
        awaitingFreshUnread = false
        pendingUnreadReadSeq = mainUnread > 0 ? readSeq : nil
        pendingUnreadTopicCount = max(0, topicUnread)
        unreadAnchorID = nil
        unreadTopicAnchorID = nil
    }

    func prepareBottomEntry() {
        guard focusedMessageID == nil else { return }
        pendingUnreadReadSeq = nil
        pendingUnreadTopicCount = 0
        unreadAnchorID = nil
        unreadTopicAnchorID = nil
        awaitingFreshUnread = true
        unreadJumpRevision += 1
    }

    public func clearUnreadAnchor() {
        pendingUnreadReadSeq = nil
        pendingUnreadTopicCount = 0
        unreadAnchorID = nil
        unreadTopicAnchorID = nil
        awaitingFreshUnread = false
    }

    /// The create acknowledgement establishes an empty conversation. Leave
    /// loadedSync unset so opening it still fetches the first page normally.
    func showNewConversationPreview() {
        guard !isLoaded, loadedSync == nil, messages.isEmpty else { return }
        isLoaded = true
    }

    /// Shows cached messages immediately before the first Core sync returns without claiming an authoritative sync.
    func hydratePreview(_ history: [AgentMessage], hasOlder: Bool?) {
        guard messages.isEmpty, loadedSync == nil, !history.isEmpty else { return }
        messages = history
        isLoaded = true
        if let hasOlder { self.hasOlder = hasOlder }
        syncExternalReplyWait()
    }

    func commit(_ history: [AgentMessage], sync: SyncIdentity, streaming: [StreamingText], hasOlder: Bool?, topics nextTopics: [FinanceTopic]? = nil, preserveExistingIfEmpty: Bool = false) {
        flushPendingDeltasNow()
        let preservedHistory = preserveExistingIfEmpty && history.isEmpty && !messages.isEmpty
        let effectiveHistory = preservedHistory ? messages : history
        if !preservedHistory {
            if messages != history { messages = history }
            loadedSync = sync
            refreshFrom = nil
            unverified = false
        }
        // When `preservedHistory` is true, intentionally keep the prior `loadedSync` and `refreshFrom`
        // (do not advance the completed sync baseline on an unexpected empty snapshot) so a follow-up
        // refresh retries fetching the missing history.
        if !isLoaded { isLoaded = true }
        if let nextTopics, topics != nextTopics { topics = nextTopics }
        if (pendingUnreadReadSeq != nil || pendingUnreadTopicCount > 0), focusedMessageID == nil {
            let readSeq = pendingUnreadReadSeq
            let topicUnread = pendingUnreadTopicCount
            pendingUnreadReadSeq = nil
            pendingUnreadTopicCount = 0
            awaitingFreshUnread = false
            unreadAnchorID = nil
            unreadTopicAnchorID = nil
            for item in timelineItems {
                switch item {
                case .message(let m):
                    if let readSeq, m.seq > readSeq, m.role != "user",
                       !(m.row.string("source_key")?.hasPrefix("stock-history:") ?? false) {
                        unreadAnchorID = m.id
                    }
                case .topic(let t):
                    if topicUnread > 0, t.unread > 0 {
                        unreadTopicAnchorID = t.id
                    }
                }
                if unreadAnchorID != nil || unreadTopicAnchorID != nil { break }
            }
            unreadJumpRevision += 1
        } else {
            awaitingFreshUnread = false
        }
        let nextStreaming = remainingReplies(streaming, history: effectiveHistory)
        if self.streaming != nextStreaming { self.streaming = nextStreaming }
        // Snapshot streaming text is a replay/resync, never a fresh client first-visible delta.
        for item in nextStreaming {
            latencyTracker.invalidateTask(item.taskId)
        }
        deltaLengths = Dictionary(uniqueKeysWithValues: nextStreaming.map { ($0.taskId, $0.text.utf16.count) })
        if !optimisticMessages.isEmpty {
            let committedKeys = Set(effectiveHistory.compactMap { $0.row.string("source_key") })
            optimisticMessages.removeAll { item in
                !item.sourceKey.isEmpty && committedKeys.contains(item.sourceKey)
            }
        }
        if !preservedHistory, case .acceptedSyncFailed = sendStatus {
            sendStatus = nil
            sendError = nil
        }
        if !preservedHistory, let hasOlder, self.hasOlder != hasOlder { self.hasOlder = hasOlder }
        syncExternalReplyWait()
    }

    private func remainingReplies(_ streaming: [StreamingText], history: [AgentMessage]) -> [StreamingText] {
        // A normal snapshot has no partial text to reconcile against the full assistant history.
        guard !streaming.isEmpty else { return [] }
        let excludedTaskIDs = topicActiveTaskIDs
        let completedTaskIDs = Set((workspace.state?.tasks ?? []).filter { $0.botID == botID && !$0.isUnfinished }.map(\.id))
        let committedTaskIDs = Set(history.filter { $0.role == "assistant" }.compactMap(\.taskID))
        let committed = Set(history.filter { $0.role == "assistant" }.map { "\($0.taskID ?? "")\u{1}\($0.content.trimmingCharacters(in: .whitespacesAndNewlines))" })
        return streaming.filter { item in
            let trimmed = item.text.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !item.text.isEmpty, !excludedTaskIDs.contains(item.taskId) else { return false }
            if completedTaskIDs.contains(item.taskId) && committedTaskIDs.contains(item.taskId) { return false }
            return !committed.contains("\(item.taskId)\u{1}\(trimmed)")
        }
    }

    static func applyDelta(to replies: inout [StreamingText], taskID: String, offset: Int, text: String) -> Bool {
        if let index = replies.firstIndex(where: { $0.taskId == taskID }) {
            let length = replies[index].text.utf16.count
            if offset < length { return offset + text.utf16.count <= length }
            guard offset == length else { return false }
            replies[index].text += text
        } else {
            guard offset == 0 else { return false }
            replies.append(StreamingText(taskId: taskID, text: text))
        }
        return true
    }

    /// Coalesces rapid SSE deltas (~30fps, leading + trailing edge) so SwiftUI does not re-parse Markdown on every token frame.
    func appendLiveReply(taskID: String, offset: Int, text: String) -> Bool {
        let currentLength = deltaLengths[taskID] ?? streaming.first(where: { $0.taskId == taskID })?.text.utf16.count
        if let length = currentLength {
            if offset < length { return offset + text.utf16.count <= length }
            guard offset == length else { return false }
            deltaLengths[taskID] = length + text.utf16.count
        } else {
            guard offset == 0 else { return false }
            deltaLengths[taskID] = text.utf16.count
        }
        pendingDeltas.append((taskID: taskID, text: text))
        if deltaFlushTask == nil && Date().timeIntervalSince(lastDeltaFlushAt) >= 0.033 {
            flushPendingDeltasNow()
            return true
        }
        if deltaFlushTask == nil {
            deltaFlushTask = Task { [weak self] in
                try? await Task.sleep(for: .milliseconds(33))
                self?.flushPendingDeltasNow()
            }
        }
        return true
    }

    private func flushPendingDeltasNow() {
        deltaFlushTask?.cancel()
        deltaFlushTask = nil
        guard !pendingDeltas.isEmpty else { return }
        let batch = pendingDeltas
        pendingDeltas.removeAll(keepingCapacity: true)
        lastDeltaFlushAt = Date()
        var next = streaming
        for entry in batch {
            if let idx = next.firstIndex(where: { $0.taskId == entry.taskID }) {
                next[idx].text += entry.text
            } else {
                next.append(StreamingText(taskId: entry.taskID, text: entry.text))
            }
        }
        if streaming != next { streaming = next }
    }

    /// Invoked strictly by the foreground SwiftUI assistant body view after it mounts/updates
    /// with actual rendered body text (never on data mutation, placeholders, thinking/tool rows,
    /// snapshot replays, or background/inactive scenes).
    public func notifyAssistantBodyRendered(
        taskID: String?,
        text: String,
        role: String = "assistant",
        kind: String = "message",
        foreground: Bool = true,
        isPlaceholder: Bool = false,
        isThinking: Bool = false,
        isToolOnly: Bool = false
    ) {
        guard isActive, foreground, focusedMessageID == nil, latencyTracker.pendingCount > 0 else { return }
        if let sample = latencyTracker.observeVisible(
            taskID: taskID,
            text: text,
            role: role,
            kind: kind,
            foreground: true,
            isReplay: false,
            isPlaceholder: isPlaceholder,
            isThinking: isThinking,
            isToolOnly: isToolOnly
        ) {
            Task { [client = workspace.client] in await client.reportClientTiming(sample) }
        }
    }

    /// Invalidates all pending client latency timers (e.g. when app leaves foreground scene).
    public func invalidatePendingLatency() {
        latencyTracker.invalidateAll()
    }

    func syncExternalReplyWait() {
        guard let bot = workspace.bot(botID),
              bot.isExternalBot,
              bot.externalWakeStatus != "failed",
              bot.externalWakeStatus != "disabled",
              workspace.connection == .connected,
              focusedMessageID == nil,
              !hasStreamingReplies else {
            clearExternalReplyWait()
            return
        }
        let now = Date()
        let deadline: Date?
        if let latestOptimistic = optimisticMessages.last {
            deadline = latestOptimistic.createdAt.addingTimeInterval(Self.externalReplyWaitSeconds)
        } else if let lastTurn = messages.last(where: { $0.role == "user" || $0.role == "assistant" || $0.kind == "error" }),
                  lastTurn.role == "user" {
            if let sent = lastExternalSend, sent.sourceKey == lastTurn.sourceKey {
                deadline = sent.sentAt.addingTimeInterval(Self.externalReplyWaitSeconds)
            } else if let createdAt = lastTurn.createdAt {
                deadline = createdAt.addingTimeInterval(Self.externalReplyWaitSeconds)
            } else {
                deadline = nil
            }
        } else {
            deadline = nil
        }
        guard let deadline, deadline > now else {
            clearExternalReplyWait()
            return
        }
        if !isWaitingExternalReply { isWaitingExternalReply = true }
        if externalWaitDeadline != deadline || externalWaitTask == nil {
            externalWaitTask?.cancel()
            externalWaitDeadline = deadline
            let remaining = deadline.timeIntervalSince(now)
            externalWaitTask = Task { [weak self] in
                try? await Task.sleep(for: .seconds(remaining + 0.05))
                guard !Task.isCancelled else { return }
                self?.externalWaitTask = nil
                self?.externalWaitDeadline = nil
                self?.syncExternalReplyWait()
            }
        }
    }

    private func clearExternalReplyWait() {
        externalWaitTask?.cancel()
        externalWaitTask = nil
        externalWaitDeadline = nil
        if isWaitingExternalReply { isWaitingExternalReply = false }
    }

    func finishSending() {
        isSending = false
        sendAcceptedSerial = nil
        syncExternalReplyWait()
    }

    func reset(keepAcceptedOptimistic: Bool = false) {
        generation += 1
        latencyTracker.invalidateAll()
        deltaFlushTask?.cancel()
        deltaFlushTask = nil
        clearExternalReplyWait()
        pendingDeltas.removeAll()
        deltaLengths.removeAll()
        lastDeltaFlushAt = .distantPast
        messages = []; topics = []; streaming = []; hasOlder = false; isLoadingOlder = false; isLoaded = false
        optimisticMessages = keepAcceptedOptimistic ? optimisticMessages.filter(\.accepted) : []
        loadedSync = nil; refreshFrom = nil; unverified = false; readPosition = 0; pendingUnreadReadSeq = nil; pendingUnreadTopicCount = 0; unreadAnchorID = nil; unreadTopicAnchorID = nil; awaitingFreshUnread = false
    }

    func discardDraft() {
        for upload in uploads.values { upload.cancel() }
        uploads.removeAll()
        for attachment in attachments { cancelArchive(attachment) }
        draft = ""; attachments = []; optimisticMessages = []; pending = nil; sendError = nil; sendStatus = nil; replyJob = nil
    }

    /// Uploads a file for the next message. An empty or oversized file, or a sixth file, sets ``sendError``
    /// and adds nothing. A failed upload stays in ``attachments`` as `.failed` until retried or removed.
    public func addAttachment(name: String, data: Data) async {
        guard attachments.count < ChatAttachment.maxCount else { sendError = ChatAttachment.tooManyMessage; return }
        let link = AttachmentLink(id: "", name: name)
        let video = link.isVideo
        let maxBytes = ChatAttachment.maxBytes(forFileName: name)
        guard !data.isEmpty, data.count <= maxBytes else {
            sendError = ChatAttachment.tooLargeMessage(forFileName: name)
            return
        }
        sendError = nil
        let picture = link.isImage
        let local = PendingAttachment(id: UUID().uuidString, name: name, size: data.count, state: .uploading, preview: (picture || video) ? data : nil, payload: data, isVideo: video)
        attachments.append(local)
        await uploadPending(id: local.id, name: name, data: data)
    }

    /// Retries a previously failed attachment upload using its retained bytes.
    public func retryAttachment(_ attachment: PendingAttachment) async {
        guard !isSending, let data = attachment.payload,
              let index = attachments.firstIndex(where: { $0.id == attachment.id }),
              attachments[index].errorMessage != nil else { return }
        sendError = nil
        attachments[index].state = .uploading
        await uploadPending(id: attachment.id, name: attachment.name, data: data)
    }

    private func uploadPending(id: String, name: String, data: Data) async {
        let upload = Task { try await workspace.client.uploadAttachment(botID: botID, name: name, data: data, uploadID: id) }
        uploads[id] = upload
        defer { uploads[id] = nil }
        do {
            let uploaded = try await upload.value
            update(id, .ready(uploaded), clearPayload: true)
        } catch {
            guard attachments.contains(where: { $0.id == id }) else { return }
            update(id, .failed(workspace.report(error).message), clearPayload: false)
        }
    }

    /// Drops a pending file (uploaded files simply stay unreferenced on Core and expire).
    public func removeAttachment(_ attachment: PendingAttachment) {
        guard !isSending else { return }
        uploads.removeValue(forKey: attachment.id)?.cancel()
        cancelArchive(attachment)
        attachments.removeAll { $0.id == attachment.id }
    }

    private func cancelArchive(_ attachment: PendingAttachment) {
        guard attachment.attachment == nil, ChatAttachment.isArchiveFileName(attachment.name) else { return }
        Task { await workspace.client.cancelArchiveUpload(botID: botID, uploadID: attachment.id) }
    }

    private func update(_ id: String, _ state: PendingAttachment.State, clearPayload: Bool = false) {
        guard let i = attachments.firstIndex(where: { $0.id == id }) else { return }
        attachments[i].state = state
        if clearPayload { attachments[i].payload = nil }
    }

    /// Loads a cached or bounded page before the oldest visible message.
    public func loadOlder() async {
        guard hasOlder, focusedMessageID == nil, !isLoadingOlder, let oldest = messages.first, let sync = loadedSync else { return }
        let first = oldest.seq
        isLoadingOlder = true
        let gen = generation
        defer { if gen == generation { isLoadingOlder = false } }
        do {
            let scope = workspace.contentCacheScope
            let key = "history:" + botID + ":before:" + String(first)
            var cached: Feed?
            if let scope { cached = await LocalContentCache.shared.load(Feed.self, scope: scope, key: key) }
            guard gen == generation, scope == workspace.contentCacheScope else { return }
            let feed: Feed
            if let cached { feed = cached }
            else { feed = try await workspace.client.feed(bot: botID, before: first, at: oldest.row.int("created_at")) }
            guard gen == generation else { return }
            let validSync = cached != nil ? feed.sync.sameDurableStore(as: sync) : feed.sync.sameGeneration(as: sync)
            guard validSync else {
                let reference = workspace.pendingGeneration ?? workspace.sync
                let isStale = feed.sync.isOlder(than: sync)
                    || reference.map { feed.sync.isOlder(than: $0) } == true
                if cached == nil, workspace.pendingGeneration == nil, !isStale {
                    workspace.observeGeneration(feed.sync)
                }
                await workspace.refresh()
                return
            }
            messages = feed.messages.filter { $0.seq < first } + messages
            hasOlder = feed.hasOlder ?? (feed.messages.count >= 100)
            if cached == nil, let scope {
                let page = Feed(messages: feed.messages, sync: feed.sync, hasOlder: feed.hasOlder)
                Task { await LocalContentCache.shared.enqueue(page, scope: scope, key: key) }
            }
        } catch {
            guard gen == generation else { return }
            sendError = workspace.report(error).message
        }
    }

    /// Sends `text` (default: the draft) with the ready ``attachments``. The text may be empty when files are attached.
    /// Returns true when Core accepted it. On failure the draft and files stay and calling again with the same text and
    /// the same files reuses the same `clientId` and attachment ids, so a retry is never a duplicate. Files are cleared only
    /// after success. Returns false while a file is uploading. A `plain` send (the answer a card under a reply sends) is
    /// only the text, to the main chat, whatever files or job reply target the composer holds.
    @discardableResult
    public func send(text override: String? = nil, preserveWhitespace: Bool = false, plain: Bool = false, ask: TaskAskReply? = nil) async -> Bool {
        let submittedDraft = draft
        let plain = plain || ask != nil
        let raw = ask?.text ?? override ?? draft
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        let text = trimmed.isEmpty ? "" : (preserveWhitespace ? raw : trimmed)
        let submittedAttachments = plain ? [] : readyAttachments
        let ids = submittedAttachments.map(\.id)
        guard (!trimmed.isEmpty || !ids.isEmpty), !isSending, plain || !isUploadingAttachments else { return false }
        if !plain, let job = replyJob { return await reply(to: job, text: text, override: override, submittedDraft: submittedDraft) }
        let receiptKey = ask.map { "ask:\($0.id):\($0.action.rawValue)" } ?? text
        if pending?.text != receiptKey || pending?.attachmentIDs != ids { pending = (receiptKey, ids, UUID().uuidString) }
        let clientID = pending!.clientID
        if focusedMessageID != nil { workspace.leaveHistory(botID) }
        clearUnreadAnchor()
        sendRevision += 1
        isSending = true; sendError = nil; sendStatus = nil
        let sentAt = workspace.now()
        let sentAtMs = Int(sentAt.timeIntervalSince1970 * 1000)
        let previewText: String
        if !text.isEmpty {
            previewText = String(text.prefix(180))
        } else if !submittedAttachments.isEmpty {
            previewText = submittedAttachments.allSatisfy(\.isVideo) ? "视频" : "图片"
        } else {
            previewText = ""
        }
        let previousPreview = previewText.isEmpty ? nil : workspace.applyOptimisticLastMessage(botID: botID, content: previewText, createdAtMs: sentAtMs)
        if !text.isEmpty {
            optimisticMessages.append(OptimisticMessage(id: clientID, text: text, createdAt: sentAt, replyJobTitle: nil, sourceKey: "agent-input:\(botID):\(clientID)"))
        }
        do {
            latencyTracker.beginSubmit(clientID: clientID, botID: botID, foreground: isActive)
            let taskID = try await workspace.client.sendInputReturningTask(bot: botID, text: text, clientID: clientID, attachments: ids, ask: ask)
            latencyTracker.bindTask(clientID: clientID, taskID: taskID)
            if workspace.bot(botID)?.isExternalBot == true {
                lastExternalSend = (sourceKey: "agent-input:\(botID):\(clientID)", sentAt: Date())
            }
            if let index = optimisticMessages.firstIndex(where: { $0.id == clientID }) {
                optimisticMessages[index].accepted = true
            }
            syncExternalReplyWait()
            pending = nil
            attachments.removeAll { $0.attachment.map { ids.contains($0.id) } ?? false }
            if ask == nil && override == nil && draft == submittedDraft { draft = "" }
            // refresh() returns when its reload is superseded, before the snapshot that
            // contains this send is on screen. Keep the typing row and optimistic message until commit() observes source_key.
            workspace.noteAcceptedSend(self)
            let synced = await workspace.refresh()
            if !synced {
                finishSending()
                let msg = "消息已发送，同步暂失败，正在重新同步"
                sendStatus = .acceptedSyncFailed(msg)
                sendError = msg
            }
            return true
        } catch {
            latencyTracker.cancel(clientID: clientID)
            optimisticMessages.removeAll { $0.id == clientID }
            if let previousPreview {
                workspace.revertOptimisticLastMessage(botID: botID, expectedContent: previewText, expectedCreatedAtMs: sentAtMs, previous: previousPreview)
            }
            finishSending()
            let reported = workspace.report(error)
            sendStatus = reported.isDeliveryUncertain ? .uncertain(reported.message) : .notSent(reported.message)
            sendError = reported.message
            return false
        }
    }

    /// A direct reply to a background job: no attachments; the job gets it as input, not the main chat. On failure (a
    /// stopped job, say) the draft and the target stay; a retry of the same text reuses the same `clientId`.
    private func reply(to job: JobReplyTarget, text: String, override: String?, submittedDraft: String) async -> Bool {
        guard !text.isEmpty else { return false }
        guard attachments.isEmpty else { sendError = "回复后台任务时不能附带文件"; sendStatus = .notSent("回复后台任务时不能附带文件"); return false }
        if pending?.text != "job:\(job.id):\(text)" { pending = ("job:\(job.id):\(text)", [], UUID().uuidString) }
        let clientID = pending!.clientID
        if focusedMessageID != nil { workspace.leaveHistory(botID) }
        clearUnreadAnchor()
        sendRevision += 1
        isSending = true; sendError = nil; sendStatus = nil
        optimisticMessages.append(OptimisticMessage(id: clientID, text: text, createdAt: Date(), replyJobTitle: job.title, sourceKey: "job-input:\(job.id):\(clientID)"))
        do {
            try await workspace.client.jobInput(jobID: job.id, text: text, clientID: clientID)
            if let index = optimisticMessages.firstIndex(where: { $0.id == clientID }) {
                optimisticMessages[index].accepted = true
            }
            pending = nil; replyJob = nil
            if override == nil && draft == submittedDraft { draft = "" }
            workspace.noteAcceptedSend(self)
            let synced = await workspace.refresh()
            if !synced {
                finishSending()
                let msg = "消息已发送，同步暂失败，正在重新同步"
                sendStatus = .acceptedSyncFailed(msg)
                sendError = msg
            }
            return true
        } catch {
            latencyTracker.cancel(clientID: clientID)
            optimisticMessages.removeAll { $0.id == clientID }
            finishSending()
            let reported = workspace.report(error)
            sendStatus = reported.isDeliveryUncertain ? .uncertain(reported.message) : .notSent(reported.message)
            sendError = reported.message
            return false
        }
    }

    /// Downloads a sent file; see ``WorkspaceStore/downloadAttachment(id:)``.
    public func download(_ link: AttachmentLink) async throws -> (data: Data, filename: String) {
        try await workspace.downloadAttachment(id: link.id)
    }

    /// Deletes one image from a sent message. Text and other attachments stay; an image-only message disappears.
    public func deleteImage(_ link: AttachmentLink, messageID: String) async throws {
        try await workspace.client.deleteMessageImage(bot: botID, messageID: messageID, attachmentID: link.id)
        workspace.clearLocalAssets()
        await workspace.refresh()
    }

    /// Image bytes of a sent or generated picture, served by Core (clients never receive storage URLs).
    public func image(_ link: AttachmentLink) async throws -> Data {
        try await workspace.attachmentImage(id: link.id)
    }

    /// Local cached file URL of a sent or generated video, served by Core for playback and saving.
    public func video(_ link: AttachmentLink) async throws -> (url: URL, contentType: String?) {
        try await workspace.attachmentVideo(id: link.id, name: link.name)
    }

    /// Cancels the bot's unfinished main-chat task. Background jobs keep running; stop them from their card or the profile.
    public func stop() async {
        guard let task = activeTask else { return }
        do { try await workspace.client.cancel(task: task.id); await workspace.refresh() }
        catch { sendError = workspace.report(error).message }
    }

    struct PendingMarkRead {
        let through: Int
        let previousReadPosition: Int
        let generation: Int
    }

    /// Synchronously validates read gates, advances `readPosition`, and optimistically updates `workspace` unread state.
    @discardableResult
    func beginMarkReadIfNeeded(applyToState: Bool = true) -> PendingMarkRead? {
        guard isActive, focusedMessageID == nil, workspace.selectedBotID == botID,
              let through = messages.last?.seq, through > readPosition else { return nil }
        let previous = readPosition
        readPosition = through
        workspace.recordOptimisticMainRead(
            botID: botID,
            through: through,
            historySeq: workspace.state?.historySeq,
            messages: messages,
            applyToState: applyToState
        )
        workspace.onWithdrawNotifications?([], [botID])
        return PendingMarkRead(through: through, previousReadPosition: previous, generation: generation)
    }

    func finishMarkRead(_ pending: PendingMarkRead) async {
        do { try await workspace.client.markRead(bot: botID, seq: pending.through) }
        catch {
            if pending.generation == generation, readPosition == pending.through {
                readPosition = pending.previousReadPosition
            }
            workspace.clearOptimisticMainRead(botID: botID, through: pending.through)
            workspace.report(error)
        }
    }

    func triggerMarkReadIfNeeded() {
        guard let pending = beginMarkReadIfNeeded() else { return }
        Task { await finishMarkRead(pending) }
    }

    /// Posts the read position once per new last `seq`, only while ``isActive`` and selected.
    public func markReadIfNeeded() async {
        guard let pending = beginMarkReadIfNeeded() else { return }
        await finishMarkRead(pending)
    }
}

/// One entry in the main chat timeline: either a regular message or an inline Feishu/private topic card.
public enum ChatTimelineItem: Identifiable, Sendable {
    case message(AgentMessage)
    case topic(FinanceTopic)

    public var id: String {
        switch self {
        case .message(let m): return "msg:\(m.id)"
        case .topic(let t): return "topic:\(t.id)"
        }
    }

    public var timestampMs: Double {
        switch self {
        case .message(let m): return m.row.double("created_at") ?? 0
        case .topic(let t): return t.lastActivityAtMs
        }
    }

    public var createdAt: Date? {
        switch self {
        case .message(let m): return m.createdAt
        case .topic(let t): return t.lastActivityAt
        }
    }
}

/// The background job a composer reply goes to.
public struct JobReplyTarget: Sendable, Hashable {
    public let id: String
    public let title: String
    public init(id: String, title: String) { self.id = id; self.title = title }
}

/// Delivery state of the latest send in a ``ConversationStore``.
public enum ConversationSendStatus: Sendable, Equatable {
    /// Request failed before Core accepted it; draft and files stay editable for retry.
    case notSent(String)
    /// Connection dropped or timed out after sending; retrying reuses the same `clientId`.
    case uncertain(String)
    /// Core accepted the message, but the follow-up sync failed; optimistic bubble stays until sync recovers.
    case acceptedSyncFailed(String)

    public var message: String {
        switch self {
        case .notSent(let text), .uncertain(let text), .acceptedSyncFailed(let text): return text
        }
    }
}

/// An outgoing user message rendered optimistically before Core echoes it back in the feed.
public struct OptimisticMessage: Sendable, Hashable, Identifiable {
    public let id: String
    public let text: String
    public let createdAt: Date
    public let replyJobTitle: String?
    public let sourceKey: String
    public var accepted: Bool
    public init(id: String, text: String, createdAt: Date = Date(), replyJobTitle: String? = nil, sourceKey: String = "", accepted: Bool = false) {
        self.id = id; self.text = text; self.createdAt = createdAt; self.replyJobTitle = replyJobTitle; self.sourceKey = sourceKey; self.accepted = accepted
    }
}
