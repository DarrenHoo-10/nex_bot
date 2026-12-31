import SwiftUI
import AppKit
import NexClientKit

struct ConversationView: View {
    let workspace: WorkspaceStore
    let botID: String
    let collaboration: CollaborationPresentation
    var showsInspectorToggle = true
    @Environment(UIState.self) private var ui
    @Environment(ContactPreferences.self) private var preferences
    @Environment(\.controlActiveState) private var activeState
    @Environment(\.scenePhase) private var scenePhase
    @State private var modelChooserOpen = false
    @State private var switchingAssistant = false
    @State private var dropTargeted = false
    @State private var memoryBaseline: [String: String]?
    @State private var memoryNotice: MemoryUpdateNotice?
    @State private var memoryDetail: MemoryUpdateNotice?
    @State private var imagePreview: ChatImagePreview?
    @State private var videoPreview: ChatVideoPreview?
    @State private var messageSelection: Set<String>?
    @State private var scrollPillVisible = false
    @State private var computerPreviewTarget: ComputerPreviewMacTarget?

    private var openTopicID: String? { ui.openTopics[botID] }

    private var dropHighlight: some View {
        RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.brand, style: StrokeStyle(lineWidth: 2, dash: [6, 4]))
            .background(Theme.brand.opacity(0.05)).padding(8).allowsHitTesting(false)
            .overlay { Label("松开以添加文件", systemImage: "paperclip").font(Theme.font(13, weight: .medium)).foregroundStyle(Theme.brand) }
    }

    private var conversation: ConversationStore { workspace.conversation(for: botID) }
    private var bot: Bot? { workspace.bot(botID) }
    private var modelBanner: ModelBanner? {
        workspace.state.flatMap { ToolLabels.modelBanner(for: $0.resolvedModelStatus(forBotID: botID)) }
    }
    private var isActive: Bool { activeState == .key && scenePhase == .active }
    private var isMainChatActive: Bool { isActive && openTopicID == nil }
    private var pendingApprovals: [Approval] { workspace.approvals.filter { $0.botID == botID && !$0.isPlanProposal && !$0.isExternalGroup } }
    private var activeComputerTask: AgentTask? { workspace.state?.activeComputerTask(botID: botID) }

    /// `version:updated_at` of every memory this agent can see; a change makes the 已更新记忆 pill appear.
    private var memorySignatures: [String: String] {
        Dictionary((workspace.state?.memories(botID: botID) ?? []).map { ($0.id, "\($0.version):\($0.row.string("updated_at") ?? "")") }, uniquingKeysWith: { a, _ in a })
    }

    @ViewBuilder
    private func conversationStack(_ conv: ConversationStore) -> some View {
        VStack(spacing: 0) {
            header
            if let banner = modelBanner { noModelBanner(banner) }
            if let wakeNotice = bot?.externalWakeNotice { externalWakeBanner(wakeNotice) }
            if let topicID = openTopicID {
                FinanceTopicsView(
                    workspace: workspace,
                    botID: botID,
                    conversationID: topicID,
                    embeddedInChat: true,
                    onBackToChat: { ui.closeTopic(botID: botID) },
                    onSelectTopic: { ui.openTopic(botID: botID, topicID: $0) }
                )
                .id(topicID)
            } else {
                MessageList(
                    workspace: workspace,
                    conversation: conv,
                    bot: bot,
                    isActive: isMainChatActive,
                    hasPendingApprovals: !pendingApprovals.isEmpty,
                    messageSelection: $messageSelection,
                    scrollPillVisible: $scrollPillVisible,
                    onOpenImage: { imagePreview = $0 },
                    onOpenVideo: { videoPreview = $0 },
                    onOpenTopic: { ui.openTopic(botID: botID, topicID: $0) }
                )
                if messageSelection == nil {
                    CollaborationDock(workspace: workspace, conversation: conv)
                        .frame(maxWidth: Theme.readingWidth).padding(.horizontal, 10)
                }
                conversationFooter(conv)
            }
        }
    }

    @ViewBuilder
    private func conversationFooter(_ conv: ConversationStore) -> some View {
        VStack(spacing: 10) {
            if let task = activeComputerTask, let deviceID = task.computerDeviceId {
                let deviceName = task.computerDeviceName ?? workspace.state?.deviceName(for: deviceID) ?? "电脑"
                let devicePlatform = task.computerDevicePlatform ?? workspace.state?.devicePlatform(for: deviceID)
                let phrase = task.phrase.trimmingCharacters(in: .whitespacesAndNewlines)
                ComputerPreviewEntryBar(
                    deviceName: deviceName,
                    subtitle: phrase.isEmpty ? "点按查看实时画面" : phrase
                ) {
                    computerPreviewTarget = ComputerPreviewMacTarget(
                        taskID: task.id,
                        deviceID: deviceID,
                        deviceName: deviceName,
                        devicePlatform: devicePlatform
                    )
                }
            }
            if let approvalError = workspace.approvalError(for: botID), !approvalError.isEmpty {
                HStack(spacing: 8) {
                    Text(approvalError)
                        .font(Theme.font(12))
                        .foregroundStyle(Theme.danger)
                    Spacer(minLength: 4)
                    Button {
                        workspace.clearApprovalError(for: botID)
                    } label: {
                        Image(systemName: "xmark")
                            .font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(Theme.muted)
                    }
                    .buttonStyle(.plain)
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
                .background(Theme.secondary, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
            }
            ForEach(pendingApprovals) { approval in
                let jobTitle = workspace.state?.jobs.first(where: { $0.taskID == approval.taskID })?.title
                ApprovalCard(
                    workspace: workspace,
                    approval: approval,
                    jobTitle: jobTitle,
                    isKeyboardPrimary: approval.id == pendingApprovals.first?.id,
                    onDiscuss: {
                        guard workspace.selectedBotID == botID, ui.page == .conversation, openTopicID == nil else { return }
                        ui.composerFocusTick += 1
                    }
                )
            }
            ForEach(workspace.state?.peersAwaitingApproval(for: botID) ?? [], id: \.self) { peerID in waitingLine(peerID) }
            if messageSelection != nil {
                ChatSelectionBar(workspace: workspace, botID: botID, selection: $messageSelection, onDelete: conv.hideDeletedMessages)
            } else {
                Composer(workspace: workspace, conversation: conv, bot: bot, onOpenImage: { imagePreview = $0 }, onOpenVideo: { videoPreview = $0 }, hideCompanions: scrollPillVisible)
            }
        }
        .frame(maxWidth: Theme.readingWidth)
        .padding(.horizontal, 10).padding(.top, 4).padding(.bottom, 14)
        .frame(maxWidth: .infinity)
    }

    private func conversationWithOverlays(_ conv: ConversationStore) -> some View {
        conversationStack(conv)
            .modifier(CollaborationHost(workspace: workspace, conversation: conv, presentation: collaboration))
            .overlay { if dropTargeted { dropHighlight } }
            .overlay { if let imagePreview { ChatImageViewer(preview: imagePreview) { self.imagePreview = nil } } }
            .overlay { if let videoPreview { ChatVideoViewer(preview: videoPreview) { self.videoPreview = nil } } }
            .dropDestination(for: URL.self) { urls, _ in
                guard openTopicID == nil, bot != nil, !conv.isSending, workspace.connection == .connected else { return false }
                Task { await conv.addFiles(urls.filter(\.isFileURL)) }
                return true
            } isTargeted: { dropTargeted = $0 }
    }

    private func conversationWithStateTracking(_ conv: ConversationStore) -> some View {
        conversationWithOverlays(conv)
            .onChange(of: botID) {
                messageSelection = nil
                scrollPillVisible = false
                computerPreviewTarget = nil
                memoryNotice = nil
                memoryDetail = nil
                memoryBaseline = memorySignatures
            }
            .onChange(of: openTopicID) {
                collaboration.close()
                messageSelection = nil
                scrollPillVisible = false
            }
            .onChange(of: modelBanner) { _, next in if next == nil { modelChooserOpen = false } }
            .onChange(of: workspace.state == nil) { _, isNil in if isNil { computerPreviewTarget = nil } }
            .onChange(of: memorySignatures, initial: true) { _, new in trackMemory(new) }
            .onDisappear {
                conv.isActive = false
                if collaboration.target?.item.scope == .bot(botID) { collaboration.close() }
            }
    }

    private func conversationWithReadTracking(_ conv: ConversationStore) -> some View {
        conversationWithStateTracking(conv)
            // Read receipts: only while this main chat is visible and the window is key.
            .onChange(of: isMainChatActive, initial: true) { conv.isActive = isMainChatActive }
            .onChange(of: workspace.selectedBotID) { _, selected in
                if isMainChatActive, selected == botID {
                    conv.isActive = true
                    Task { await conv.markReadIfNeeded() }
                }
            }
            .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
                if isMainChatActive {
                    conv.isActive = true
                    Task { await conv.markReadIfNeeded() }
                }
            }
            .onReceive(NotificationCenter.default.publisher(for: NSWindow.didBecomeKeyNotification)) { _ in
                if isMainChatActive {
                    conv.isActive = true
                    Task { await conv.markReadIfNeeded() }
                }
            }
            .onChange(of: conv.messages.last?.seq) { Task { await conv.markReadIfNeeded() } }
    }

    var body: some View {
        let conv = conversation
        conversationWithReadTracking(conv)
            .sheet(item: Bindable(AgentUI.shared).job) { JobDetailView(workspace: workspace, jobID: $0.id) }
            .sheet(item: $memoryDetail) { target in
                MemoryUpdateDetailView(
                    workspace: workspace,
                    notice: target,
                    onClose: {
                        if memoryNotice?.id == target.id { memoryNotice = nil }
                        memoryDetail = nil
                    },
                    onEdit: { memory in
                        if memoryNotice?.id == target.id { memoryNotice = nil }
                        memoryDetail = nil
                        AgentUI.shared.editMemory(botID: botID, existing: memory)
                    }
                )
                .id("\(target.id)|\(target.fromVersion)|\(target.toVersion)")
                .frame(minWidth: 520, idealWidth: 660, minHeight: 360, idealHeight: 520)
            }
            .sheet(item: $computerPreviewTarget) { target in
                ComputerPreviewMacViewer(
                    workspace: workspace,
                    taskID: target.taskID,
                    deviceID: target.deviceID,
                    deviceName: target.deviceName,
                    devicePlatform: target.devicePlatform
                ) {
                    computerPreviewTarget = nil
                }
                .id(target.id)
                .frame(minWidth: 720, idealWidth: 980, minHeight: 480, idealHeight: 680)
            }
    }

    private func trackMemory(_ new: [String: String]) {
        guard let baseline = memoryBaseline else {
            if workspace.state != nil { memoryBaseline = new }
            return
        }
        if let changed = (workspace.state?.memories(botID: botID) ?? []).first(where: { baseline[$0.id] != new[$0.id] }) {
            let fromVersion = MemoryUpdateNotice.fromVersion(in: baseline[changed.id], toVersion: changed.version)
            memoryNotice = MemoryUpdateNotice(
                id: changed.id,
                title: changed.title,
                fromVersion: memoryNotice?.id == changed.id ? (memoryNotice?.fromVersion ?? fromVersion) : fromVersion,
                toVersion: changed.version
            )
        }
        memoryBaseline = new
    }

    // MARK: Header

    /// The floating capsule switches conversations. The inspector has its own toggle on the right.
    private var header: some View {
        ZStack {
            HStack(spacing: 8) {
                Spacer(minLength: 0)
                if let notice = memoryNotice {
                    Button { memoryDetail = notice } label: {
                        HStack(spacing: 5) {
                            Image(systemName: "sparkles").font(.system(size: 10))
                            Text("已更新记忆：\(notice.title)").font(Theme.font(11.5)).lineLimit(1)
                            Image(systemName: "chevron.right").font(.system(size: 8.5, weight: .semibold)).opacity(0.65)
                        }
                        .foregroundStyle(Theme.identityAccent).padding(.leading, 12).padding(.trailing, 9).frame(height: 28)
                        .glass(Capsule(), strong: true, lift: .card).frame(maxWidth: 260)
                        .contentShape(Capsule())
                    }
                    .buttonStyle(TonePressStyle(.button))
                    .help("查看更新详情")
                    .accessibilityLabel("已更新记忆：\(notice.title)")
                    .accessibilityHint("点按查看更新详情")
                }
                if showsInspectorToggle {
                    let hasOpenJobs = !(workspace.state?.badgeOpenJobs(botID: botID).isEmpty ?? true)
                    RoundGlassButton(symbol: "sidebar.right", label: ui.inspectorVisible ? "收起助手详情" : "助手详情", selected: ui.inspectorVisible, badgeDot: hasOpenJobs) { ui.inspectorVisible.toggle() }
                }
            }

            Button { switchingAssistant.toggle() } label: {
                HStack(spacing: 7) {
                    if let bot { AgentAvatar(appearance: workspace.appearance(bot), size: 30) }
                    Text(bot?.name ?? "NexBot").font(Theme.font(15, weight: .semibold)).foregroundStyle(Theme.foreground).lineLimit(1)
                }
                .padding(.leading, 5).padding(.trailing, 12).padding(.vertical, 4)
                .background(switchingAssistant ? Theme.wash : .clear, in: Capsule())
                .contentShape(Capsule())
            }
            .buttonStyle(TonePressStyle(.button))
            .help("切换助手").accessibilityLabel("\(bot?.name ?? "助手")，切换助手")
            .popover(isPresented: $switchingAssistant, arrowEdge: .bottom) {
                AssistantSwitcher(workspace: workspace, selectedID: botID) { id in
                    switchingAssistant = false
                    ui.closeTopic(botID: id)
                    if id != botID { workspace.select(id) }
                }
            }
        }
        .workspaceHeaderRow()
    }

    private func noModelBanner(_ banner: ModelBanner) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 10) {
                Text(banner.message).font(Theme.font(12)).foregroundStyle(Theme.foreground)
                Button { modelChooserOpen.toggle() } label: {
                    Text(banner.actionLabel).font(Theme.font(11, weight: .medium)).foregroundStyle(Theme.primaryForeground)
                        .padding(.horizontal, 10).frame(height: 24)
                        .background(Theme.primary, in: RoundedRectangle(cornerRadius: 7, style: .continuous)).contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                Spacer()
            }
            if modelChooserOpen {
                ScrollView { SettingsModelPane(workspace: workspace).padding(16) }
                    .frame(maxHeight: 360)
            }
        }
        .padding(.horizontal, 16).padding(.vertical, 10)
        .background(Theme.approvalSoft, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .padding(.bottom, 8)
    }

    private func externalWakeBanner(_ text: String) -> some View {
        HStack(spacing: 8) {
            Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(Theme.danger)
            Text(text).font(Theme.font(12)).foregroundStyle(Theme.foreground).lineLimit(2)
            Spacer()
        }
        .padding(.horizontal, 16).padding(.vertical, 10)
        .background(Theme.approvalSoft, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .padding(.bottom, 8)
    }

    // MARK: Approval and task lines

    private func waitingLine(_ peerID: String) -> some View {
        HStack(spacing: 8) {
            Circle().fill(Theme.approval).frame(width: 6, height: 6)
            Text("\(workspace.bot(peerID)?.name ?? "同伴") 等待你的批准").font(Theme.font(11)).foregroundStyle(Theme.muted)
            Spacer()
            Button { ui.closeTopic(botID: peerID); workspace.select(peerID) } label: {
                Text("前往处理").font(Theme.font(11)).foregroundStyle(Theme.brand).contentShape(Rectangle())
            }
            .buttonStyle(.plain)
        }
        .padding(.horizontal, 4)
    }


}

// MARK: - No agents

/// The welcome shown when the account has no agent yet.
struct NoAgentsWelcome: View {
    var body: some View {
        VStack(spacing: 14) {
            BrandMark(size: 64)
            Text("创建你的第一个助手").font(Theme.font(22, weight: .semibold))
            Button { AgentUI.shared.createAgent() } label: {
                HStack(spacing: 6) {
                    Image(systemName: "plus").font(.system(size: 12, weight: .semibold))
                    Text("创建助手").font(Theme.font(13, weight: .semibold))
                }
                .foregroundStyle(Theme.primaryForeground).padding(.horizontal, 18).frame(height: 38)
                .background(Theme.primary, in: RoundedRectangle(cornerRadius: 10, style: .continuous)).contentShape(Rectangle())
            }
            .buttonStyle(.plain)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

// MARK: - Messages

private struct MessageList: View {
    let workspace: WorkspaceStore
    let conversation: ConversationStore
    let bot: Bot?
    let isActive: Bool
    let hasPendingApprovals: Bool
    @Binding var messageSelection: Set<String>?
    @Binding var scrollPillVisible: Bool
    @State private var actionMessageID: String?
    let onOpenImage: (ChatImagePreview) -> Void
    var onOpenGallery: ((AttachmentLink, NSImage, Data?) -> Void)? = nil
    let onOpenVideo: (ChatVideoPreview) -> Void
    let onOpenTopic: (String) -> Void
    @Environment(UIState.self) private var ui
    @Environment(ContactPreferences.self) private var preferences
    @AppStorage("nexbot.onboarding.hidden") private var onboardingHidden = false
    @State private var atBottom = true
    @State private var unseenCount = 0
    @State private var lastObservedSeq = 0
    @State private var findOpen = false
    @State private var findQuery = ""
    @State private var findFocusTick = 0
    @State private var findSelectedID: String?
    @State private var findNavTick = 0
    /// False until a freshly loaded transcript has been placed at its end. Until then the
    /// top row must not page in older history: on a cold start the lazy stack first lays
    /// out from the top, and loading older messages there left the view on unmeasured rows.
    @State private var settled = false
    @State private var expandHold = false
    @State private var scrollCoalescer = BotScrollCoalescer()
    @State private var streamHandoff = MarkdownStreamHandoff()
    @Environment(\.colorScheme) private var scheme

    private var botID: String { conversation.botID }
    private func livePlans(from botPlans: [NexBotPlan]) -> [NexBotPlan] {
        let stateTasks = workspace.state?.tasks ?? []
        var list = botPlans.filter { plan in
            guard plan.isLive else { return false }
            if stateTasks.first(where: { $0.id == plan.taskID })?.isExternalGroup == true { return false }
            if let approvalID = plan.approvalID, workspace.approvals.first(where: { $0.id == approvalID })?.isExternalGroup == true { return false }
            return true
        }
        let covered = Set(list.compactMap(\.approvalID))
        for approval in workspace.approvals where approval.botID == botID && approval.isPlanProposal && !approval.isExternalGroup && !covered.contains(approval.id) {
            if let fallback = NexBotPlan.fromApproval(approval) { list.append(fallback) }
        }
        return list
    }
    private func visibleTasks() -> [AgentTask] {
        let excluded = conversation.topicActiveTaskIDs
        return (workspace.state?.unfinishedTasks(botID: botID) ?? []).filter { !$0.isExternalGroup && !excluded.contains($0.id) }
    }
    private var focusedID: String? { conversation.focusedMessageID }

    /// Changes when a search-result view finishes loading, so the target is scrolled to once per opening and not on each poll.
    private var focusKey: String { "\(focusedID ?? "")|\(conversation.isLoaded)" }
    private var loadKey: String { "\(botID)|\(conversation.isLoaded)|\(conversation.unreadJumpRevision)" }

    private func livePlansKey(_ livePlans: [NexBotPlan]) -> String {
        livePlans.map { "\($0.id):\($0.status.rawValue):\($0.doneCount):\($0.currentStepNumber)" }.joined(separator: ",")
    }

    /// Centers the searched message. Row heights are estimated until laid out, so the jump is repeated once they are known.
    private func scrollToFocused(_ proxy: ScrollViewProxy) async {
        guard let id = focusedID, conversation.isLoaded else { return }
        expandHold = false
        scrollCoalescer.cancel()
        for delay in [50, 300] {
            try? await Task.sleep(for: .milliseconds(delay))
            guard !Task.isCancelled, conversation.messages.contains(where: { $0.id == id }) else { return }
            scrollCoalescer.cancel()
            proxy.scrollTo("msg:\(id)", anchor: .center)
        }
    }

    /// Scrolls to the earliest unread message or unread topic card when entering an unread chat, otherwise stays at the end.
    private func settleAtBottom(_ proxy: ScrollViewProxy) async {
        settled = false
        expandHold = false
        scrollCoalescer.cancel()
        guard conversation.isLoaded else { return }
        if focusedID == nil {
            if let unreadID = conversation.unreadAnchorID,
               conversation.messages.contains(where: { $0.id == unreadID }) {
                atBottom = false
                await Task.yield()
                guard !Task.isCancelled else { return }
                scrollCoalescer.cancel()
                proxy.scrollTo("msg:\(unreadID)", anchor: .top)
            } else if let unreadTopicID = conversation.unreadTopicAnchorID,
                      conversation.topics.contains(where: { $0.id == unreadTopicID }) {
                atBottom = false
                await Task.yield()
                guard !Task.isCancelled else { return }
                scrollCoalescer.cancel()
                proxy.scrollTo("topic:\(unreadTopicID)", anchor: .top)
            } else {
                atBottom = true
                await Task.yield()
                guard !Task.isCancelled, atBottom else { return }
                scrollCoalescer.markScrolled()
                proxy.scrollTo("bottom", anchor: .bottom)
            }
        }
        settled = true
    }

    var body: some View {
        let items = conversation.timelineItems
        let indexed = items.indices.lazy.map { (offset: $0, element: items[$0]) }
        let showsScrollPill = (!atBottom && !items.isEmpty) || focusedID != nil
        let botPlans = workspace.state?.plans(botID: botID) ?? []
        let livePlans = livePlans(from: botPlans)
        let primaryPlanID = hasPendingApprovals ? nil : livePlans.first {
            $0.status == .waiting && $0.approvalID != nil && $0.argumentHash != nil
        }?.id
        let tasks = visibleTasks()
        let latestUserJobSeq: [String: Int] = conversation.messages.reduce(into: [:]) { result, message in
            guard message.isFromUser, let jobID = message.jobID else { return }
            result[jobID] = max(result[jobID] ?? 0, message.seq)
        }
        let nextAskAnswers: [String: String] = {
            var result: [String: String] = [:]
            var nextUser: String? = conversation.optimisticMessages.first?.text
            for item in items.reversed() {
                guard case .message(let message) = item else { continue }
                if message.isFromUser {
                    nextUser = message.content
                } else if !message.asks.isEmpty, let nextUser {
                    result[message.id] = nextUser
                }
            }
            return result
        }()
        let endedByTaskID: [String: NexBotPlan] = Dictionary(
            botPlans.filter { !$0.isLive }.map { ($0.taskID, $0) },
            uniquingKeysWith: { _, latest in latest }
        )
        let planBeforeMessageID: [String: NexBotPlan] = {
            var result: [String: NexBotPlan] = [:]
            guard !endedByTaskID.isEmpty else { return result }
            var placed: Set<String> = []
            for item in items {
                if case .message(let m) = item, m.role == "assistant", let taskID = m.taskID,
                   let plan = endedByTaskID[taskID], !placed.contains(taskID) {
                    placed.insert(taskID)
                    result[m.id] = plan
                    if placed.count == endedByTaskID.count { break }
                }
            }
            return result
        }()
        let findMatches: [TranscriptSearchMatch] = findOpen ? TranscriptSearch.search(searchEntries(from: items), query: findQuery) : []
        let findIndex: Int = {
            guard !findMatches.isEmpty else { return 0 }
            if let findSelectedID, let existing = findMatches.firstIndex(where: { $0.id == findSelectedID }) {
                return existing
            }
            return findMatches.count - 1
        }()
        let activeFindMatch: TranscriptSearchMatch? = findMatches.indices.contains(findIndex) ? findMatches[findIndex] : nil
        let findMatchedIDs = Set(findMatches.map(\.scrollID))

        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 0) {
                    if focusedID != nil {
                        HStack {
                            Spacer()
                            Button("返回最新消息") { workspace.showLatest(botID: botID) }.buttonStyle(.link)
                            Spacer()
                        }
                        .padding(.bottom, 8)
                    } else if conversation.hasOlder {
                        HStack {
                            Spacer()
                            if conversation.isLoadingOlder { ProgressView().controlSize(.small) }
                            else { Button("加载更早的消息") { loadOlder(proxy) }.buttonStyle(.link) }
                            Spacer()
                        }
                        .onAppear { if settled { loadOlder(proxy) } }
                        .id("older")
                    }
                    ForEach(indexed, id: \.element.id) { index, item in
                        // Keep a single child per ID so LazyVStack can skip offscreen rows,
                        // including conditional date dividers, when opening a long chat.
                        VStack(alignment: .leading, spacing: 0) {
                            let previous = index > 0 ? items[index - 1] : nil
                            let next = index + 1 < items.count ? items[index + 1] : nil
                            let isFindActive = findOpen && activeFindMatch?.scrollID == item.id
                            let isFindHit = findOpen && !isFindActive && findMatchedIDs.contains(item.id)
                            if let date = item.createdAt, Self.startsDay(date, after: previous?.createdAt) {
                                DayDivider(label: TimeFormat.dayLabel(date))
                            }
                            switch item {
                            case .message(let message):
                                let previousMsg: AgentMessage? = {
                                    if case .message(let m) = previous { return m }
                                    return nil
                                }()
                                let nextMsg: AgentMessage? = {
                                    if case .message(let m) = next { return m }
                                    return nil
                                }()
                                let joined = MessageGrouping.joins(previousMsg, message)
                                let hasJobReply: Bool = {
                                    guard message.isJobReport, let jobID = message.jobID else { return false }
                                    return latestUserJobSeq[jobID].map { $0 > message.seq } ?? false
                                }()
                                let askAnswer = nextAskAnswers[message.id]
                                VStack(alignment: .leading, spacing: 0) {
                                    if focusedID == nil && message.id == conversation.unreadAnchorID {
                                        UnreadDivider()
                                    }
                                    if let endedPlan = planBeforeMessageID[message.id] {
                                        NexBotPlanCard(plan: endedPlan)
                                            .padding(.leading, 34).padding(.trailing, 34).padding(.top, 14)
                                    }
                                    MessageRow(message: message, bot: bot, workspace: workspace, actionMessageID: $actionMessageID, joined: joined,
                                               groupEnd: MessageGrouping.ends(message, next: nextMsg), hasJobReply: hasJobReply, askAnswer: askAnswer,
                                               onOpenImage: onOpenImage,
                                               onOpenGallery: { clickedLink, clickedImage, clickedData in
                                                   openConversationGallery(messageID: message.id, link: clickedLink, image: clickedImage, data: clickedData)
                                               },
                                               onOpenVideo: onOpenVideo)
                                        .overlay {
                                            if message.id == focusedID {
                                                RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.primary, lineWidth: 2)
                                                    .padding(-6).allowsHitTesting(false)
                                            } else if isFindActive {
                                                RoundedRectangle(cornerRadius: 12, style: .continuous)
                                                    .strokeBorder(Color.orange.opacity(0.85), lineWidth: 2)
                                                    .background(Color.orange.opacity(0.08), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                                                    .padding(-5).allowsHitTesting(false)
                                            } else if isFindHit {
                                                RoundedRectangle(cornerRadius: 12, style: .continuous)
                                                    .strokeBorder(Color.orange.opacity(0.35), lineWidth: 1)
                                                    .padding(-4).allowsHitTesting(false)
                                            }
                                        }
                                        .modifier(OptionalChatSelectable(enabled: message.secretCard == nil, id: message.id, selection: $messageSelection))
                                        .padding(.top, joined ? 4 : 14)
                                }
                                .id(item.id)
                            case .topic(let topic):
                                VStack(alignment: .leading, spacing: 0) {
                                    if focusedID == nil && topic.id == conversation.unreadTopicAnchorID {
                                        UnreadDivider()
                                    }
                                    InlineTopicBubble(
                                        topic: topic,
                                        fontSize: 14,
                                        highlighted: focusedID == nil && topic.id == conversation.unreadTopicAnchorID
                                    ) {
                                        onOpenTopic(topic.id)
                                    }
                                    .overlay {
                                        if isFindActive {
                                            RoundedRectangle(cornerRadius: 12, style: .continuous)
                                                .strokeBorder(Color.orange.opacity(0.85), lineWidth: 2)
                                                .padding(-4).allowsHitTesting(false)
                                        } else if isFindHit {
                                            RoundedRectangle(cornerRadius: 12, style: .continuous)
                                                .strokeBorder(Color.orange.opacity(0.35), lineWidth: 1)
                                                .padding(-3).allowsHitTesting(false)
                                        }
                                    }
                                    .padding(.top, 14)
                                }
                                .id(item.id)
                            }
                        }
                    }
                    ForEach(conversation.optimisticMessages) { optimistic in
                        VStack(alignment: .trailing, spacing: 4) {
                            if let title = optimistic.replyJobTitle {
                                Text("回复后台任务：\(title)").font(Theme.font(11)).foregroundStyle(Theme.muted)
                            }
                            ChatMarkdown(source: optimistic.text, hug: true)
                                .equatable()
                                .environment(\.chatInk, Theme.onUserBubble).environment(\.chatOnAccent, true)
                                .padding(.horizontal, 16).padding(.vertical, 9)
                                .background(Theme.userBubble, in: Bubble.user)
                                .opacity(0.8)
                            Text(optimistic.accepted ? "已发送，等待同步…" : "发送中…").font(Theme.font(10.5)).foregroundStyle(Theme.muted).padding(.horizontal, 4)
                        }
                        .padding(.leading, 56).padding(.top, 14)
                        .frame(maxWidth: .infinity, alignment: .trailing)
                    }
                    BotStreamingRows(workspace: workspace, conversation: conversation, bot: bot, livePlans: livePlans)
                    ForEach(livePlans) { plan in
                        NexBotPlanCard(
                            plan: plan,
                            onDecide: { allow in
                                guard let approvalID = plan.approvalID, let hash = plan.argumentHash else { return }
                                try await workspace.decideApproval(id: approvalID, hash: hash, allow: allow)
                            },
                            onStop: {
                                try await workspace.cancelTask(plan.taskID)
                            },
                            isKeyboardPrimary: plan.id == primaryPlanID
                        )
                        .padding(.leading, 34).padding(.trailing, 34).padding(.top, 14)
                    }
                    BotProcessingRow(workspace: workspace, conversation: conversation, bot: bot, livePlans: livePlans, tasks: tasks)
                    if let error = conversation.sendError {
                        HStack(spacing: 8) {
                            Label(error, systemImage: "exclamationmark.triangle.fill")
                                .font(Theme.font(12)).foregroundStyle(Theme.danger).textSelection(.enabled)
                            if case .acceptedSyncFailed = conversation.sendStatus {
                                Button("重新同步") { Task { await workspace.refresh() } }
                                    .buttonStyle(.link)
                                    .font(Theme.font(12, weight: .medium))
                            } else if conversation.sendStatus != nil && conversation.canSend {
                                Button("重试") { Task { await conversation.send() } }
                                    .buttonStyle(.link)
                                    .font(Theme.font(12, weight: .medium))
                            }
                        }
                    }
                    Color.clear.frame(height: 1).id("bottom")
                        .onAppear { atBottom = true; unseenCount = 0; expandHold = false }
                        .onDisappear { atBottom = false; scrollCoalescer.cancel() }
                }
                .frame(maxWidth: Theme.readingWidth)
                .padding(.horizontal, 10).padding(.top, 12).padding(.bottom, 20)
                .frame(maxWidth: .infinity)
            }
            .modifier(BotScrollAnchorModifier(anchorSize: atBottom && !expandHold) { exact in
                let rechecking = scrollCoalescer.recordMeasuredBottom(exact)
                if exact && expandHold && !rechecking {
                    expandHold = false
                    if !atBottom {
                        atBottom = true
                        unseenCount = 0
                    }
                }
            })
            .environment(\.markdownStreamHandoff, streamHandoff)
            .environment(\.transcriptContentResize) { handleContentResize($0) }
            .onTapGesture { actionMessageID = nil }
            .onChange(of: messageSelection != nil) { actionMessageID = nil }
            .onChange(of: isActive) { actionMessageID = nil }
            .onChange(of: actionMessageID) {
                if actionMessageID != nil && atBottom && focusedID == nil {
                    scrollCoalescer.markScrolled()
                    proxy.scrollTo("bottom", anchor: .bottom)
                }
            }
            // The transcript fades out at both edges instead of ending in a hard line.
            .mask {
                VStack(spacing: 0) {
                    LinearGradient(colors: [.clear, .black], startPoint: .top, endPoint: .bottom).frame(height: 22)
                    Rectangle()
                    LinearGradient(colors: [.black, .clear], startPoint: .top, endPoint: .bottom).frame(height: 26)
                }
            }
            .overlay {
                BotEmptyOverlay(workspace: workspace, conversation: conversation, livePlans: livePlans, tasks: tasks) {
                    welcome
                }
            }
            .modifier(ChatTextSelection(
                scope: botID,
                selectingMessages: messageSelection != nil,
                notes: Binding(
                    get: { AgentUI.shared.notes[botID] ?? [] },
                    set: { AgentUI.shared.notes[botID] = $0.isEmpty ? nil : $0 }
                )
            ) {
                actionMessageID = nil
                ui.composerFocusTick += 1
            })
            .overlay(alignment: .bottomTrailing) {
                if showsScrollPill {
                    let showBadge = focusedID == nil && unseenCount > 0
                    Button {
                        if focusedID != nil { workspace.showLatest(botID: botID) }
                        else {
                            atBottom = true
                            unseenCount = 0
                            expandHold = false
                            scrollCoalescer.markScrolled()
                            withAnimation(.easeOut(duration: 0.2)) { proxy.scrollTo("bottom", anchor: .bottom) }
                        }
                    } label: {
                        HStack(spacing: 5) {
                            Image(systemName: "arrow.down").font(.system(size: 12.5, weight: .semibold))
                                .foregroundStyle(showBadge ? Theme.primaryForeground : Theme.brand)
                            Text(focusedID != nil ? "返回最新消息" : (showBadge ? "\(unseenCount) 条新消息" : "回到底部"))
                                .font(Theme.font(12.5, weight: showBadge ? .semibold : .medium))
                                .foregroundStyle(showBadge ? Theme.primaryForeground : Theme.foreground)
                        }
                        .padding(.horizontal, 12).frame(height: 34)
                        .background {
                            if showBadge { Capsule().fill(Theme.primary) }
                        }
                        .modifier(OptionalGlassCapsule(enabled: !showBadge))
                        .contentShape(Capsule())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(focusedID != nil ? "返回最新消息" : (showBadge ? "\(unseenCount) 条新消息" : "回到底部"))
                    .padding(.trailing, 14).padding(.bottom, 10)
                }
            }
            .overlay(alignment: .topTrailing) {
                if findOpen {
                    SessionFindBar(
                        query: $findQuery,
                        index: findIndex,
                        total: findMatches.count,
                        focusTrigger: findFocusTick,
                        activeSnippet: activeFindMatch?.snippet,
                        surface: .chat,
                        hasOlder: focusedID == nil && conversation.hasOlder,
                        loadingOlder: conversation.isLoadingOlder,
                        onLoadOlder: { loadOlder(proxy) },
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
            .onChange(of: "\(activeFindMatch?.id ?? "")|\(findNavTick)") { _, _ in
                guard findOpen, let hit = activeFindMatch else { return }
                atBottom = false
                expandHold = false
                scrollCoalescer.cancel()
                withAnimation(.easeOut(duration: 0.2)) {
                    proxy.scrollTo(hit.scrollID, anchor: .center)
                }
            }
            .modifier(CollaborationJump { id in
                atBottom = false
                expandHold = false
                scrollCoalescer.cancel()
                proxy.scrollTo(id, anchor: .center)
            })
            .onChange(of: showsScrollPill, initial: true) { _, next in
                if scrollPillVisible != next { scrollPillVisible = next }
            }
            .onDisappear { scrollPillVisible = false }
            .onChange(of: botID) { _, _ in
                actionMessageID = nil
                findOpen = false
                findQuery = ""
                findSelectedID = nil
                expandHold = false
                scrollCoalescer.cancel()
                streamHandoff.clear()
            }
            .onReceive(NotificationCenter.default.publisher(for: .nexSessionFind)) { _ in
                guard isActive else { return }
                findOpen = true
                findFocusTick += 1
            }
            .onChange(of: conversation.messages.last?.seq) { _, nextSeq in
                guard let nextSeq else { return }
                if lastObservedSeq > 0 && nextSeq > lastObservedSeq && !atBottom && focusedID == nil {
                    let added = conversation.messages.filter { $0.seq > lastObservedSeq && !$0.isFromUser }.count
                    if added > 0 { unseenCount += added }
                }
                lastObservedSeq = max(lastObservedSeq, nextSeq)
            }
            .modifier(BotFollowObserver(
                workspace: workspace,
                conversation: conversation,
                livePlans: livePlans,
                livePlansKey: livePlansKey(livePlans),
                tasks: tasks,
                streamHandoff: streamHandoff
            ) {
                guard focusedID == nil, atBottom, !expandHold else { return }
                scrollCoalescer.schedule(proxy) { atBottom && !expandHold && focusedID == nil }
            })
            .onChange(of: conversation.sendRevision) {
                actionMessageID = nil
                atBottom = true
                unseenCount = 0
                expandHold = false
                scrollCoalescer.markScrolled()
                proxy.scrollTo("bottom", anchor: .bottom)
            }
            .onDisappear {
                expandHold = false
                scrollCoalescer.cancel()
                streamHandoff.clear()
            }
            .task(id: loadKey) {
                lastObservedSeq = conversation.messages.last?.seq ?? 0
                unseenCount = 0
                await settleAtBottom(proxy)
            }
            .task(id: focusKey) { await scrollToFocused(proxy) }
        }
        .chatFileLinks { AgentUI.shared.reader = (botID, $0) }
    }

    private func openConversationGallery(messageID: String, link: AttachmentLink, image: NSImage, data: Data?) {
        var galleryItems: [ChatImagePreviewItem] = []
        var matchIndex = -1
        for msg in conversation.messages {
            if msg.isJobStart || msg.secretCard != nil || msg.role == "system" { continue }
            if let dir = msg.a2aDirection, ["sent", "returned", "received", "replied"].contains(dir) { continue }
            let links: [AttachmentLink] = msg.isFromUser
                ? AttachmentLink.parse(msg.content).links.filter(\.isImage)
                : AttachmentLink.embeddedImages(msg.content).filter(\.isImage)
            for itemLink in links {
                let isClicked = msg.id == messageID && itemLink.id == link.id
                if isClicked && matchIndex < 0 { matchIndex = galleryItems.count }
                let itemName = itemLink.name.contains(".") ? itemLink.name : itemLink.name + ".png"
                let conv = conversation
                let msgID = msg.id
                var loadAction: (@MainActor () async throws -> (image: NSImage, animationData: Data?))? = nil
                if !isClicked {
                    loadAction = { @MainActor in
                        let bytes = try await conv.image(itemLink)
                        guard let loaded = NSImage(data: bytes) else { throw ImageViewerError.unreadable }
                        return (image: loaded, animationData: bytes as Data?)
                    }
                }
                galleryItems.append(ChatImagePreviewItem(
                    id: "\(msgID):\(itemLink.id)",
                    initialImage: isClicked ? image : nil,
                    initialAnimationData: isClicked ? data : nil,
                    load: loadAction,
                    copyData: {
                        if let original = try? await conv.download(itemLink) { return original.data }
                        if isClicked { return data }
                        return try? await conv.image(itemLink)
                    },
                    save: {
                        let original = try await conv.download(itemLink)
                        let suggested = original.filename == "attachment" ? itemName : original.filename
                        _ = try FilePanels.save(original.data, suggested: suggested)
                    },
                    delete: {
                        try await conv.deleteImage(itemLink, messageID: msgID)
                    }
                ))
            }
        }
        if galleryItems.isEmpty {
            let itemName = link.name.contains(".") ? link.name : link.name + ".png"
            let conv = conversation
            onOpenImage(ChatImagePreview(image: image, animationData: data, copyData: {
                if let original = try? await conv.download(link) { return original.data }
                return data
            }, save: {
                let original = try await conv.download(link)
                let suggested = original.filename == "attachment" ? itemName : original.filename
                _ = try FilePanels.save(original.data, suggested: suggested)
            }, delete: {
                try await conv.deleteImage(link, messageID: messageID)
            }))
        } else {
            onOpenImage(ChatImagePreview(items: galleryItems, initialIndex: max(0, matchIndex)))
        }
    }

    // MARK: Search

    private func searchEntries(from items: [ChatTimelineItem]) -> [TranscriptSearchEntry] {
        var out: [TranscriptSearchEntry] = []
        for item in items {
            switch item {
            case .message(let message):
                let trimmed = message.content.trimmingCharacters(in: .whitespacesAndNewlines)
                if !trimmed.isEmpty {
                    out.append(TranscriptSearchEntry(id: item.id, scrollID: item.id, text: message.content))
                }
            case .topic(let topic):
                let text = [topic.title, topic.lastAssistantPreview].filter { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }.joined(separator: "\n")
                if !text.isEmpty {
                    out.append(TranscriptSearchEntry(id: item.id, scrollID: item.id, text: text))
                }
            }
        }
        return out
    }

    // MARK: Welcome

    private var welcome: some View {
        let peers = workspace.bots.filter { $0.id != botID }
        let instructions = bot?.instructions ?? ""
        let steps = onboardingHidden ? [] : (workspace.state?.pendingOnboardingSteps(forBotID: botID) ?? [])
        return ScrollView {
            VStack(spacing: 12) {
                if let bot { AgentAvatar(appearance: workspace.appearance(bot), state: workspace.companionState(botID), size: steps.isEmpty ? 84 : 68, animated: preferences.motionEnabled) }
                if steps.isEmpty {
                    Text("长期陪伴，随时开始").font(Theme.font(11, weight: .medium)).foregroundStyle(Theme.brand)
                        .padding(.horizontal, 12).padding(.vertical, 4).background(Theme.brandSoft, in: Capsule())
                }
                Text(bot?.name ?? "").font(Theme.font(22, weight: .semibold))
                Text(instructions.isEmpty ? "我是你的专属智能同伴。你可以直接向我提问、安排定时任务，或输入 @ 让我与团队其他成员协作。" : instructions)
                    .font(Theme.font(13)).foregroundStyle(Theme.foreground).multilineTextAlignment(.center).lineLimit(steps.isEmpty ? 6 : 2).frame(maxWidth: 460)
                if steps.isEmpty {
                    Text("直接发消息，让我帮你安排任务。").font(Theme.font(11)).foregroundStyle(Theme.muted)
                    HStack(spacing: 8) {
                        chip("sparkles", "添加长期记忆") { AgentUI.shared.editMemory(botID: botID) }
                        if let peer = peers.first {
                            chip("at", "让 \(peer.name) 协作") { conversation.draft = "@\(peer.name) "; ui.composerFocusTick += 1 }
                        }
                    }
                    .padding(.top, 4)
                } else {
                    OnboardingChecklist(steps: steps, dismiss: { onboardingHidden = true }) {
                        ui.composerFocusTick += 1
                    }
                    .padding(.top, 8)
                }
            }
            .frame(maxWidth: .infinity)
            .padding(.horizontal, 24)
            .padding(.vertical, 24)
        }
        .defaultScrollAnchor(.center)
    }

    private func chip(_ symbol: String, _ title: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 6) {
                Image(systemName: symbol).font(.system(size: 11))
                Text(title).font(Theme.font(12))
            }
            .foregroundStyle(Theme.foreground).padding(.horizontal, 12).frame(height: 30)
            .background(Theme.card, in: Capsule()).overlay(Capsule().strokeBorder(Theme.border)).contentShape(Capsule())
        }
        .buttonStyle(.plain)
    }

    private func handleContentResize(_ kind: TranscriptContentResize) {
        switch kind {
        case .expand:
            guard atBottom, focusedID == nil else { return }
            scrollCoalescer.cancel()
            expandHold = true
            scrollCoalescer.scheduleResizeRecheck({ stillAtBottom in
                if stillAtBottom {
                    expandHold = false
                } else if atBottom {
                    atBottom = false
                }
            }, fallbackAtBottom: { atBottom })
        case .collapse:
            guard expandHold || !atBottom else { return }
            scrollCoalescer.scheduleResizeRecheck({ stillAtBottom in
                if stillAtBottom {
                    expandHold = false
                    if !atBottom {
                        atBottom = true
                        unseenCount = 0
                    }
                }
            }, fallbackAtBottom: { atBottom })
        }
    }

    private func loadOlder(_ proxy: ScrollViewProxy) {
        guard conversation.hasOlder, !conversation.isLoadingOlder, let firstID = conversation.messages.first?.id else { return }
        let anchor = "msg:\(firstID)"
        expandHold = false
        scrollCoalescer.cancel()
        Task {
            await conversation.loadOlder()
            scrollCoalescer.cancel()
            proxy.scrollTo(anchor, anchor: .top)
        }
    }

    private static func startsDay(_ date: Date, after previous: Date?) -> Bool {
        guard let previous else { return true }
        return !Calendar.current.isDate(previous, inSameDayAs: date)
    }
}

private struct OnboardingChecklist: View {
    let steps: [OnboardingStep]
    let dismiss: () -> Void
    let write: () -> Void
    @Environment(UIState.self) private var ui
    @State private var hoveredStep: OnboardingStep?

    var body: some View {
        let total = OnboardingStep.allCases.count
        let completed = total - steps.count
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Text("开始使用").font(Theme.font(13, weight: .semibold)).accessibilityAddTraits(.isHeader)
                Text("已完成 \(completed)/\(total)").font(Theme.font(12).monospacedDigit()).foregroundStyle(Theme.muted)
                Spacer()
                Button("不再显示", action: dismiss)
                    .buttonStyle(.plain)
                    .font(Theme.font(12))
                    .foregroundStyle(Theme.muted)
            }
            .padding(.horizontal, 16).padding(.vertical, 11)
            ForEach(steps, id: \.self) { step in
                Rectangle().fill(Theme.border).frame(height: 1)
                row(for: step)
            }
        }
        .foregroundStyle(Theme.foreground)
        .frame(maxWidth: 440)
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.border))
        .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
    }

    @ViewBuilder private func row(for step: OnboardingStep) -> some View {
        switch step {
        case .model:
            row(step, title: "连接模型", icon: "sparkles", detail: "选好模型服务，填入密钥。", action: "去连接") { ui.openSettings(.model) }
        case .firstMessage:
            row(step, title: "和它说第一句话", icon: "bubble.left", detail: "问个问题，或告诉它你的偏好。", action: "写一句", run: write)
        case .computer:
            row(step, title: "接入电脑", icon: "desktopcomputer", detail: "在 Agent 页查看电脑上的会话。", optional: true, action: "去接入") { ui.openSettings(.devices) }
        case .feishu:
            row(step, title: "连接飞书", icon: "paperplane", detail: "在飞书里也能找到你的助手。", optional: true, action: "去连接") { ui.openSettings(.connectors) }
        }
    }

    private func row(_ step: OnboardingStep, title: String, icon: String, detail: String, optional: Bool = false, action: String, run: @escaping () -> Void) -> some View {
        let hovered = hoveredStep == step
        return Button(action: run) {
            HStack(spacing: 12) {
                Image(systemName: icon).font(.system(size: 14, weight: .medium))
                    .foregroundStyle(Theme.muted)
                    .frame(width: 20).accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 6) {
                        Text(title).font(Theme.font(13.5, weight: .medium)).foregroundStyle(Theme.foreground)
                        if optional { Text("可选").font(Theme.font(11)).foregroundStyle(Theme.muted) }
                    }
                    Text(detail).font(Theme.font(12)).foregroundStyle(Theme.muted).lineLimit(2)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                Text(action)
                    .font(Theme.font(12, weight: .medium))
                    .foregroundStyle(Theme.foreground)
                    .padding(.horizontal, 10).frame(height: 28)
                    .background(hovered ? Theme.wash : .clear, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.borderStrong))
            }
            .padding(.horizontal, 16).padding(.vertical, 10)
            .background(hovered ? Theme.wash : .clear)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { isHovered in
            if isHovered { hoveredStep = step }
            else if hoveredStep == step { hoveredStep = nil }
        }
    }
}

private struct DayDivider: View {
    let label: String
    var body: some View {
        Text(label).font(Theme.font(11, weight: .medium).monospacedDigit()).foregroundStyle(Theme.muted)
            .frame(maxWidth: .infinity).padding(.top, 18).padding(.bottom, 4)
    }
}

private struct UnreadDivider: View {
    var body: some View {
        HStack(spacing: 10) {
            Rectangle().fill(Theme.brand.opacity(0.24)).frame(height: 1)
            Text("以下为未读消息")
                .font(Theme.font(11.5, weight: .medium))
                .foregroundStyle(Theme.brand)
                .padding(.horizontal, 10).padding(.vertical, 3)
                .background(Theme.brandSoft, in: Capsule())
                .overlay(Capsule().strokeBorder(Theme.brand.opacity(0.22), lineWidth: 1))
            Rectangle().fill(Theme.brand.opacity(0.24)).frame(height: 1)
        }
        .padding(.top, 16).padding(.bottom, 4)
        .accessibilityLabel("以下为未读消息")
    }
}

/// Layout of an assistant reply: the avatar on the last message of a group (an empty gutter before it) and the body.
private struct AssistantFrame<Content: View>: View {
    let workspace: WorkspaceStore
    let bot: Bot?
    var showAvatar: Bool
    /// Raises the avatar above the time row so it sits beside the bubble.
    var avatarLift: CGFloat = 22
    var state: CompanionState = .idle
    @ViewBuilder let content: () -> Content
    @Environment(UIState.self) private var ui

    var body: some View {
        HStack(alignment: .bottom, spacing: 8) {
            if showAvatar, let bot {
                if bot.isExternalBot {
                    ExternalBotDeviceMenu(workspace: workspace, botID: bot.id, onOpenDevices: { ui.openSettings(.devices) }) {
                        AgentAvatar(appearance: workspace.appearance(bot), state: state, size: 26)
                    }
                    .help(bot.externalLinkedDeviceID != nil ? "唤醒或管理云电脑" : "查看连接状态")
                    .padding(.bottom, avatarLift)
                } else {
                    AgentAvatar(appearance: workspace.appearance(bot), state: state, size: 26).padding(.bottom, avatarLift)
                }
            } else {
                Color.clear.frame(width: 26, height: 1)
            }
            content()
        }
        .padding(.trailing, 34)
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

private struct MessageRow: View {
    let message: AgentMessage
    let bot: Bot?
    let workspace: WorkspaceStore
    @Binding var actionMessageID: String?
    /// Continues the previous reply's group: a small gap and no avatar above it.
    var joined = false
    /// Last message of its group: it carries the avatar and the time.
    var groupEnd = true
    var hasJobReply = false
    var askAnswer: String? = nil
    let onOpenImage: (ChatImagePreview) -> Void
    var onOpenGallery: ((AttachmentLink, NSImage, Data?) -> Void)? = nil
    let onOpenVideo: (ChatVideoPreview) -> Void
    @Environment(UIState.self) private var ui
    @Environment(\.colorScheme) private var scheme
    @Environment(\.scenePhase) private var scenePhase
    @State private var copied = false

    private var peer: Bot? { workspace.bot(message.a2aPeerID ?? message.senderBotID ?? "") }
    private var botID: String { bot?.id ?? "" }
    private var accentHex: UInt32 { bot.map { workspace.appearance($0).accentHex } ?? Theme.defaultAccent }
    private var actionsVisible: Bool { canAct && (actionMessageID == message.id || AgentUI.shared.alwaysShowActions) }

    var body: some View {
        let todos = message.todos
        if todos.isEmpty {
            messageBody
        } else {
            VStack(alignment: .leading, spacing: 6) {
                messageBody
                TodoCardView(workspace: workspace, entries: todos).padding(.leading, 34)
            }
        }
    }

    @ViewBuilder private var messageBody: some View {
        if let split = message.split {
            JobSplitCard(split: split, workspace: workspace, appearance: bot.map { workspace.appearance($0) } ?? .plush(.blue),
                         actions: JobSplitActions(details: { AgentUI.shared.job = JobSheetItem(id: $0) }, reply: replyTo, quote: { text in
                             AgentUI.shared.quotes[botID] = QuoteDraft(author: bot?.name ?? "助手", text: text)
                             ui.composerFocusTick += 1
                         }, openBot: { ui.closeTopic(botID: $0); workspace.select($0) }))
        } else if let kept = message.keptBotID.flatMap({ workspace.bot($0) }) {
            KeptBotCard(kept: kept, from: bot.map { workspace.appearance($0) } ?? .plush(.blue), to: workspace.appearance(kept), at: message.createdAt) {
                ui.closeTopic(botID: kept.id); workspace.select(kept.id)
            }
        } else if message.isJobStart {
            JobMarkerView(message: message, job: message.jobID.flatMap { workspace.state?.job($0) }) { openJob() }
        } else if message.isCliDispatch {
            BotDispatchRow(message: message, workspace: workspace, reply: { item in
                AgentUI.shared.quotes[item.botId] = QuoteDraft(author: bot?.name ?? "助手", text: item.quoteText)
                ui.composerFocusTick += 1
            }, open: { AgentNotifier.shared.onOpenCliSession?($0) })
        } else if message.isJobReport {
            AssistantFrame(workspace: workspace, bot: bot, showAvatar: true) {
                VStack(alignment: .leading, spacing: 4) {
                    JobReportCard(message: message, workspace: workspace, open: openJob, reply: replyTo, hasReply: hasJobReply) {
                        let media = AttachmentLink.embeddedImages(message.content)
                        if !media.isEmpty {
                            VStack(alignment: .leading, spacing: 8) {
                                ForEach(media) { link in
                                    mediaThumbnail(link)
                                }
                            }
                        }
                    }
                    meta
                }
            }
        } else if let direction = message.a2aDirection, ["sent", "returned", "received"].contains(direction) {
            marker(direction)
        } else if message.a2aDirection == "replied", message.role == "assistant" {
            repliedCard
        } else if let secretCard = message.secretCard {
            AssistantFrame(workspace: workspace, bot: bot, showAvatar: true) {
                VStack(alignment: .leading, spacing: 4) {
                    SecretCardPanel(
                        card: secretCard,
                        client: workspace.client,
                        onChanged: { Task { await workspace.refresh() } },
                        onOpenVault: { ui.openSecretsVault($0) }
                    )
                    meta
                }
            }
        } else if message.role == "system" {
            VStack(alignment: .leading) {
                if !message.streamProgress.isEmpty { MoreContent { MarkdownText(source: message.streamProgress) } }
                if message.kind == "error" {
                    FailureNotice(text: message.content).frame(maxWidth: .infinity)
                } else {
                    Text(message.content).font(Theme.font(12)).foregroundStyle(Theme.muted)
                        .frame(maxWidth: .infinity).textSelection(.enabled)
                    if message.sourceKey.hasPrefix("knowledge-reminder:"), message.content != "[已遗忘]" {
                        KnowledgeReminderLink(workspace: workspace)
                    }
                }
            }
        } else if message.isFromUser {
            userRow
        } else if message.role == "assistant" {
            AssistantFrame(workspace: workspace, bot: bot, showAvatar: groupEnd) { assistantBody }
        } else {
            assistantBody
                .padding(.leading, 34).padding(.trailing, 34)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    @ViewBuilder private func mediaQueueView(_ media: [AttachmentLink], trailing: Bool) -> some View {
        let videos = media.filter(\.isVideo)
        let photos = media.filter(\.isImage)
        if !videos.isEmpty {
            VStack(alignment: trailing ? .trailing : .leading, spacing: 8) {
                ForEach(videos) { link in mediaThumbnail(link) }
            }
        }
        if !photos.isEmpty {
            ScrollView(.horizontal, showsIndicators: false) {
                LazyHStack(spacing: 8) {
                    ForEach(photos) { link in
                        mediaThumbnail(link)
                            .frame(width: 68, height: 68)
                            .clipped()
                            .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                    }
                }
                .padding(.vertical, 2)
            }
            .fixedSize(horizontal: photos.count <= 4, vertical: false)
        }
    }

    @ViewBuilder private func mediaThumbnail(_ link: AttachmentLink) -> some View {
        if link.isVideo {
            VideoAttachmentThumbnail(link: link, conversation: workspace.conversation(for: botID), messageID: message.id, onOpen: onOpenVideo)
        } else {
            AttachmentThumbnail(link: link, conversation: workspace.conversation(for: botID), messageID: message.id, onOpen: onOpenImage, onOpenGallery: onOpenGallery)
        }
    }

    // MARK: User

    private var userRow: some View {
        let parsed = AttachmentLink.parse(message.content)
        let parsedAnn = CliTranscript.parseSentAnnotations(parsed.body)
        let bodyText = parsedAnn.annotations.isEmpty ? parsed.body : parsedAnn.text
        let media = parsed.links.filter(\.isMedia), files = parsed.links.filter { !$0.isMedia }
        return VStack(alignment: .trailing, spacing: 6) {
            if message.jobID != nil {
                Text("回复后台任务：\(message.jobID.flatMap { workspace.state?.job($0)?.title } ?? message.jobTitle)").font(Theme.font(11)).foregroundStyle(Theme.muted)
            }
            if !bodyText.isEmpty {
                ChatMarkdown(source: bodyText, hug: true)
                    .equatable()
                    .environment(\.agentAnnotationMessageID, message.id)
                    .environment(\.chatInk, Theme.onUserBubble).environment(\.chatOnAccent, true)
                    .padding(.horizontal, 16).padding(.vertical, 9)
                    .background(Theme.userBubble, in: Bubble.user)
                    .chatActionTrigger(message.id, active: $actionMessageID)
            }
            if !media.isEmpty {
                mediaQueueView(media, trailing: true)
            }
            ForEach(files) { link in
                AttachmentCard(link: link, conversation: workspace.conversation(for: botID))
            }
            if !parsedAnn.annotations.isEmpty {
                ChatSentAnnotationsPill(annotations: parsedAnn.annotations)
            }
            if actionsVisible { meta }
        }
        .padding(.leading, 56)
        .frame(maxWidth: .infinity, alignment: .trailing)
    }

    // MARK: Assistant and peer

    private var assistantBody: some View {
        let steps = message.toolSteps
        let content = message.content
        let asks = message.asks
        return VStack(alignment: .leading, spacing: 4) {
            if message.role == "peer" {
                HStack(spacing: 6) {
                    if let peer { AgentAvatar(appearance: workspace.appearance(peer), size: 22) }
                    Text("\(peer?.name ?? "助手") · \(message.kind == "request" ? "发来任务" : "返回结果")").font(Theme.font(11.5, weight: .semibold)).foregroundStyle(Theme.muted)
                }
                .padding(.leading, 4)
            }
            if !message.streamProgress.isEmpty || !steps.isEmpty {
                MoreContent(durationMs: workDurationMs(steps: steps, endedAt: message.createdAt)) {
                    if !message.streamProgress.isEmpty {
                        let firstLine = message.streamProgress.split(whereSeparator: \.isNewline).first.map(String.init) ?? ""
                        NexBotThinkingSection(preview: firstLine, initiallyOpen: false) {
                            MarkdownText(source: message.streamProgress)
                        }
                    }
                    if !steps.isEmpty {
                        NexBotToolStepsList(workspace: workspace, steps: steps) { path in
                            AgentUI.shared.previewFile(path, botID: botID)
                        }
                    }
                }
            }
            if let screenStep = steps.last(where: \.screen) {
                AgentScreenView(
                    workspace: workspace,
                    step: screenStep,
                    live: steps.contains { $0.status == "executing" || $0.status == "running" }
                ) { data, _ in
                    guard let image = NSImage(data: data) else { return }
                    let filename = screenStep.toolName == "device.phone" ? "手机画面.png" : "电脑画面.png"
                    onOpenImage(ChatImagePreview(
                        image: image,
                        animationData: data,
                        copyData: { data },
                        save: { _ = try FilePanels.save(data, suggested: filename) }
                    ))
                }
            }
            if !content.isEmpty {
                if message.kind == "error" {
                    FailureNotice(text: content)
                        .chatActionTrigger(message.id, active: $actionMessageID)
                } else {
                    let media = AttachmentLink.embeddedImages(content)
                    // Markdown indentation and blank lines inside code must survive the streaming handoff.
                    let body = message.role == "assistant" && media.isEmpty ? content : AttachmentLink.stripped(content)
                    if !body.allSatisfy(\.isWhitespace) {
                        replyCard(body)
                            .environment(\.agentAnnotationMessageID, message.id)
                            .chatActionTrigger(message.id, active: $actionMessageID)
                    }
                    if !media.isEmpty {
                        mediaQueueView(media, trailing: false)
                    }
                }
            }
            if message.role == "assistant", let refs = message.references {
                MessageReferencesView(
                    references: refs,
                    onOpenLibrary: { ui.openLibrary(itemID: $0) },
                    onOpenAttachment: { id, name in AgentUI.shared.previewAttachment(id: id, name: name, botID: botID) }
                )
            }
            if message.role == "assistant", !asks.isEmpty {
                AskCardsView(
                    asks: asks,
                    answer: askAnswer,
                    busy: workspace.conversation(for: botID).isSending,
                    onAnswer: { text in await workspace.conversation(for: botID).send(text: text, plain: true) },
                    onConnect: { ui.openSettings(for: $0) }
                )
            }
            if message.role != "assistant" || groupEnd || actionsVisible { meta }
        }
    }

    private enum ReplyStyle {
        case bubble
        case document([String])
    }

    private static let replyStyles = BoundedValueCache<UTF8StringKey, ReplyStyle>(
        countLimit: 192, maxEntryCost: 200_000, maxTotalCost: 1_500_000
    )

    private static func replyStyle(_ body: String) -> ReplyStyle {
        let key = UTF8StringKey(body)
        if let cached = replyStyles.get(key) { return cached }
        let layout = ReplyLayout.of(body)
        let style: ReplyStyle = layout.document ? .document(layout.headings ? ReplyLayout.outline(body) : []) : .bubble
        replyStyles.set(style, for: key, cost: body.utf8.count)
        return style
    }

    /// A long reply (headings, or many lines) becomes a document card; anything else a card bubble.
    @ViewBuilder private func replyCard(_ body: String) -> some View {
        let taskID = message.role == "assistant" ? message.taskID : nil
        let isRenderableAssistantBody = message.role == "assistant" && message.kind != "error" && message.kind != "system"
        let notifyRendered = {
            guard isRenderableAssistantBody, let taskID, !body.isEmpty else { return }
            let conv = workspace.conversation(for: message.botID)
            let isForeground = scenePhase == .active
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    conv.notifyAssistantBodyRendered(
                        taskID: taskID,
                        text: body,
                        role: message.role,
                        kind: message.kind,
                        foreground: isForeground
                    )
                }
            }
        }
        if message.role == "assistant", case .document(let outline) = Self.replyStyle(body) {
            DocumentCard(outline: outline, tail: groupEnd) {
                ChatMarkdown(source: body, handoffTaskID: taskID).equatable()
                    .onAppear(perform: notifyRendered)
                    .onChange(of: body) { _, _ in notifyRendered() }
            }
        } else {
            ChatMarkdown(source: body, hug: true, handoffTaskID: taskID)
                .equatable()
                .onAppear(perform: notifyRendered)
                .onChange(of: body) { _, _ in notifyRendered() }
                .padding(.horizontal, 16).padding(.vertical, 10)
                .background(Theme.assistantBubble, in: Bubble.assistant(tail: groupEnd && message.role == "assistant"))
        }
    }

    private var canAct: Bool { ["user", "assistant", "peer"].contains(message.role) && message.secretCard == nil }

    private var actions: some View {
        HStack(spacing: 10) {
            Button(action: quote) {
                HStack(spacing: 3) { Image(systemName: "arrowshape.turn.up.left").font(.system(size: 9)); Text("引用") }.contentShape(Rectangle())
            }
            .buttonStyle(.plain).help("引用回复")
            Button(action: copy) {
                HStack(spacing: 3) {
                    Image(systemName: copied ? "checkmark" : "doc.on.doc").font(.system(size: 9))
                    Text(copied ? "已复制" : "复制")
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain).help("复制内容")
        }
        .font(Theme.font(11)).foregroundStyle(Theme.muted)
    }

    private var meta: some View {
        HStack(spacing: 10) {
            if !message.isFromUser, groupEnd || message.role != "assistant", let at = message.createdAt { Text(TimeFormat.formatShortTime(at)).font(Theme.font(10.5).monospacedDigit()).help(TimeFormat.formatTime(at)) }
            if actionsVisible { actions }
        }
        .font(Theme.font(10.5)).foregroundStyle(Theme.muted)
        .padding(.horizontal, 4).frame(minHeight: 18)
    }

    private func openJob() { if let id = message.jobID { AgentUI.shared.job = JobSheetItem(id: id) } }

    /// 回复 on a job's question: the composer's next send goes to that job.
    private func replyTo(_ job: Job) {
        AgentUI.shared.quotes[botID] = nil
        workspace.conversation(for: botID).replyJob = JobReplyTarget(id: job.id, title: job.title)
        ui.composerFocusTick += 1
    }

    private func quote() {
        actionMessageID = nil
        AgentUI.shared.quotes[botID] = QuoteDraft(author: senderLabel(message, bot: bot, workspace: workspace), text: message.content)
        ui.composerFocusTick += 1
    }

    private func copy() {
        AgentUI.shared.copyToPasteboard(message.content)
        copied = true
        Task { try? await Task.sleep(for: .seconds(1.8)); copied = false }
    }

    // MARK: A2A

    private func marker(_ direction: String) -> some View {
        HStack(spacing: 8) {
            Text(direction == "received" ? "消息来自" : "已发消息给").font(Theme.font(12)).foregroundStyle(Theme.muted)
            Button { if let peer { ui.closeTopic(botID: peer.id); workspace.select(peer.id) } } label: {
                HStack(spacing: 6) {
                    if let peer { AgentAvatar(appearance: workspace.appearance(peer), size: 20) }
                    Text(peer?.name ?? "助手").font(Theme.font(12, weight: .medium)).foregroundStyle(Theme.foreground)
                }
                .padding(.horizontal, 8).padding(.vertical, 3)
                .background(Theme.wash, in: Capsule()).contentShape(Capsule())
            }
            .buttonStyle(.plain).disabled(peer == nil).accessibilityLabel("打开 \(peer?.name ?? "助手") 的消息")
            if let at = message.createdAt {
                Text(TimeFormat.formatTime(at)).font(Theme.font(10)).foregroundStyle(Theme.muted)
                    .help(at.formatted(date: .numeric, time: .standard))
            }
        }
        .frame(maxWidth: .infinity)
    }

    private var repliedCard: some View {
        AssistantFrame(workspace: workspace, bot: bot, showAvatar: true) {
            VStack(alignment: .leading, spacing: 4) {
                Text(bot?.name ?? "助手").font(Theme.font(11.5, weight: .semibold)).foregroundStyle(Theme.muted).padding(.leading, 4)
                FoldedReply(
                    content: message.content,
                    recipient: peer?.name ?? "助手",
                    pending: false,
                    handoffTaskID: message.role == "assistant" ? message.taskID : nil
                )
                if let at = message.createdAt { Text(TimeFormat.formatTime(at)).font(Theme.font(10.5)).foregroundStyle(Theme.muted).padding(.horizontal, 4) }
            }
        }
    }
}

/// "已回复给{peer} · 展开" folded block of an agent-to-agent reply.
private struct FoldedReply: View {
    let content: String
    let recipient: String
    let pending: Bool
    var handoffTaskID: String? = nil
    @Environment(\.markdownStreamHandoff) private var streamHandoff
    @State private var open: Bool?

    var body: some View {
        let handedOpen = !pending && open == nil && handoffTaskID.map {
            streamHandoff?.peekFoldedOpen(taskID: $0, source: content) == true
        } == true
        let isOpen = open ?? handedOpen
        if pending, isOpen, let tid = handoffTaskID {
            streamHandoff?.recordFolded(taskID: tid, source: content, open: true)
        }
        return VStack(alignment: .leading, spacing: 8) {
            Button {
                let next = !isOpen
                open = next
                if pending, let tid = handoffTaskID {
                    streamHandoff?.recordFolded(taskID: tid, source: content, open: next)
                }
            } label: {
                HStack(spacing: 6) {
                    Text("\(pending ? "正在回复给" : "已回复给")\(recipient)").font(Theme.font(12, weight: .medium))
                    Text("·")
                    Text(isOpen ? "收起" : "展开")
                    Image(systemName: "chevron.down").font(.system(size: 9, weight: .semibold)).rotationEffect(.degrees(isOpen ? 180 : 0))
                }
                .font(Theme.font(12)).foregroundStyle(Theme.foreground).contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            if isOpen { ChatMarkdown(source: content, pending: pending, handoffTaskID: handoffTaskID).equatable() }
        }
        .padding(.horizontal, 14).padding(.vertical, 10).frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .onAppear {
            if !pending, open == nil, let tid = handoffTaskID,
               streamHandoff?.claimFoldedOpen(taskID: tid, source: content) == true {
                open = true
            }
        }
    }
}

private struct StreamingReply: View {
    let workspace: WorkspaceStore
    let conversation: ConversationStore
    let bot: Bot?
    let stream: NexClientKit.StreamingText
    var showStatus = true
    @Environment(\.scenePhase) private var scenePhase

    private func notifyStreamingBodyRendered(_ renderedText: String) {
        let taskID = stream.taskId
        let conv = conversation
        let isForeground = scenePhase == .active
        DispatchQueue.main.async {
            MainActor.assumeIsolated {
                conv.notifyAssistantBodyRendered(
                    taskID: taskID,
                    text: renderedText,
                    role: "assistant",
                    kind: "message",
                    foreground: isForeground
                )
            }
        }
    }

    var body: some View {
        let link = workspace.state?.delegations.first { $0.childTaskID == stream.taskId }
        let peer = link.flatMap { workspace.bot($0.senderBotID) }
        Group {
            if link != nil {
                AssistantFrame(workspace: workspace, bot: bot, showAvatar: true, avatarLift: 0, state: bot.map { workspace.companionState($0.id) } ?? .idle) {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(bot?.name ?? "助手").font(Theme.font(11.5, weight: .semibold)).foregroundStyle(Theme.muted).padding(.leading, 4)
                        FoldedReply(content: stream.text, recipient: peer?.name ?? "助手", pending: true, handoffTaskID: stream.taskId)
                    }
                }
            } else {
                AssistantFrame(workspace: workspace, bot: bot, showAvatar: true, state: bot.map { workspace.companionState($0.id) } ?? .idle) {
                    VStack(alignment: .leading, spacing: 4) {
                        ChatMarkdown(source: stream.text, hug: true, pending: true, handoffTaskID: stream.taskId)
                            .equatable()
                            .onAppear { notifyStreamingBodyRendered(stream.text) }
                            .onChange(of: stream.text) { _, next in notifyStreamingBodyRendered(next) }
                            .padding(.horizontal, 16).padding(.vertical, 10)
                            .background(Theme.assistantBubble, in: Bubble.assistant(tail: true))
                        if showStatus {
                            HStack(spacing: 8) {
                                Text("正在回复…").font(Theme.font(11)).foregroundStyle(Theme.muted)
                                TypingDots()
                            }
                            .padding(.horizontal, 6)
                        }
                    }
                }
            }
        }
        .padding(.top, 14)
        .accessibilityIdentifier("streaming-bubble")
    }
}

/// Subtle three-dot typing indicator.
private struct TypingDots: View {
    var body: some View {
        TimelineView(.animation(minimumInterval: 0.2)) { context in
            let phase = Int(context.date.timeIntervalSinceReferenceDate / 0.35) % 3
            HStack(spacing: 4) {
                ForEach(0..<3, id: \.self) { i in
                    Circle().fill(Theme.muted).frame(width: 5, height: 5).opacity(i == phase ? 1 : 0.35)
                }
            }
        }
    }
}

@MainActor private func isBotProcessing(
    workspace: WorkspaceStore,
    conversation: ConversationStore,
    bot: Bot?,
    livePlans: [NexBotPlan],
    tasks: [AgentTask]
) -> Bool {
    let externalWaiting = bot?.isExternalBot == true
        && bot?.externalWakeStatus != "failed"
        && bot?.externalWakeStatus != "disabled"
        && conversation.isWaitingExternalReply
    return workspace.connection == .connected && !conversation.hasStreamingReplies && livePlans.isEmpty
        && (conversation.isSending || externalWaiting || tasks.contains { ["queued", "running", "cancelling"].contains($0.status) })
}

private struct BotScrollAnchorModifier: ViewModifier {
    let anchorSize: Bool
    let onMeasuredBottom: (Bool) -> Void

    func body(content: Content) -> some View {
        if #available(macOS 15, *) {
            content
                .defaultScrollAnchor(.bottom, for: .initialOffset)
                .defaultScrollAnchor(.bottom, for: .alignment)
                .defaultScrollAnchor(anchorSize ? .bottom : nil, for: .sizeChanges)
                .onScrollGeometryChange(for: Bool.self) { geo in
                    let visible = geo.containerSize.height - geo.contentInsets.bottom
                    return geo.contentSize.height - geo.contentOffset.y - visible <= 1
                } action: { _, exactAtBottom in
                    onMeasuredBottom(exactAtBottom)
                }
        } else {
            content.defaultScrollAnchor(anchorSize ? .bottom : nil)
        }
    }
}

/// Coalesces repeated automatic bottom-follow scrolls to at most once per display frame.
@MainActor private final class BotScrollCoalescer {
    private var task: Task<Void, Never>?
    private var resizeTask: Task<Void, Never>?
    private var lastScrollAt: ContinuousClock.Instant?
    private var pendingProxy: ScrollViewProxy?
    private var shouldScroll: (@MainActor () -> Bool)?
    private var hasMeasuredBottom = false
    private var exactAtBottom = true
    private var measureEpoch: UInt64 = 0

    func recordMeasuredBottom(_ value: Bool) -> Bool {
        hasMeasuredBottom = true
        exactAtBottom = value
        measureEpoch &+= 1
        return resizeTask != nil
    }

    func scheduleResizeRecheck(
        _ finish: @escaping @MainActor (Bool) -> Void,
        fallbackAtBottom: @escaping @MainActor () -> Bool
    ) {
        resizeTask?.cancel()
        let startEpoch = measureEpoch
        resizeTask = Task { @MainActor [weak self] in
            let interval = max(Duration.milliseconds(16), TranscriptFollow.macFrameInterval)
            for step in 0..<6 {
                do { try await Task.sleep(for: interval, clock: .continuous) } catch { return }
                guard let self, !Task.isCancelled else { return }
                if self.hasMeasuredBottom, (self.measureEpoch != startEpoch || step == 5) {
                    self.resizeTask = nil
                    finish(self.exactAtBottom)
                    return
                }
            }
            guard let self, !Task.isCancelled else { return }
            self.resizeTask = nil
            finish(self.hasMeasuredBottom ? self.exactAtBottom : fallbackAtBottom())
        }
    }

    func schedule(_ proxy: ScrollViewProxy, shouldScroll: @escaping @MainActor () -> Bool) {
        pendingProxy = proxy
        self.shouldScroll = shouldScroll
        guard task == nil else { return }
        let delay: Duration
        if let last = lastScrollAt {
            let elapsed = last.duration(to: .now)
            let interval = TranscriptFollow.macFrameInterval
            delay = elapsed < interval ? interval - elapsed : .zero
        } else {
            delay = .zero
        }
        task = Task { @MainActor [weak self] in
            if delay > .zero {
                do { try await Task.sleep(for: delay, clock: .continuous) } catch { return }
            } else {
                await Task.yield()
            }
            guard !Task.isCancelled, let self else { return }
            self.task = nil
            let target = self.pendingProxy
            let check = self.shouldScroll
            self.pendingProxy = nil
            self.shouldScroll = nil
            guard let target, check?() == true else { return }
            self.lastScrollAt = .now
            target.scrollTo("bottom", anchor: .bottom)
        }
    }

    func cancel() {
        task?.cancel()
        task = nil
        resizeTask?.cancel()
        resizeTask = nil
        pendingProxy = nil
        shouldScroll = nil
    }

    func markScrolled() {
        cancel()
        lastScrollAt = .now
    }
}

/// Keeps streaming text reads out of `MessageList.body` so deltas do not rebuild historical rows.
private struct BotStreamingRows: View {
    let workspace: WorkspaceStore
    let conversation: ConversationStore
    let bot: Bot?
    let livePlans: [NexBotPlan]

    var body: some View {
        ForEach(conversation.streaming, id: \.taskId) { stream in
            StreamingReply(workspace: workspace, conversation: conversation, bot: bot, stream: stream, showStatus: !livePlans.contains(where: { $0.taskID == stream.taskId }))
        }
    }
}

private struct BotProcessingRow: View {
    let workspace: WorkspaceStore
    let conversation: ConversationStore
    let bot: Bot?
    let livePlans: [NexBotPlan]
    let tasks: [AgentTask]

    var body: some View {
        if isBotProcessing(workspace: workspace, conversation: conversation, bot: bot, livePlans: livePlans, tasks: tasks) {
            NexBotThinkingRow(
                bot: bot, bots: workspace.bots,
                phrase: tasks.isEmpty ? (conversation.isSending ? "正在发送…" : "等待回复…") : ToolLabels.taskPhrase(tasks.first)
            )
            .padding(.top, 14)
        }
    }
}

private struct BotEmptyOverlay<Welcome: View>: View {
    let workspace: WorkspaceStore
    let conversation: ConversationStore
    let livePlans: [NexBotPlan]
    let tasks: [AgentTask]
    @ViewBuilder let welcome: () -> Welcome

    var body: some View {
        if !conversation.isLoaded {
            VStack(spacing: 10) {
                ProgressView().controlSize(.large)
                Text("正在载入历史会话…").font(Theme.font(12)).foregroundStyle(Theme.muted)
            }
        } else if conversation.timelineIsEmpty && conversation.optimisticMessages.isEmpty
                    && !conversation.hasStreamingReplies && livePlans.isEmpty
                    && !isBotProcessing(workspace: workspace, conversation: conversation, bot: workspace.bot(conversation.botID), livePlans: livePlans, tasks: tasks) {
            welcome()
        }
    }
}

private struct BotFollowObserver: ViewModifier {
    let workspace: WorkspaceStore
    let conversation: ConversationStore
    let livePlans: [NexBotPlan]
    let livePlansKey: String
    let tasks: [AgentTask]
    let streamHandoff: MarkdownStreamHandoff
    let onTailChange: () -> Void

    private struct Trigger: Equatable {
        let lastSeq: Int
        let topicCount: Int
        let optimisticCount: Int
        let streamingCount: Int
        let streamingBytes: Int
        let approvalCount: Int
        let livePlansKey: String
        let activeTaskID: String
        let processing: Bool
    }

    func body(content: Content) -> some View {
        let streaming = conversation.streaming
        let bytes = streaming.reduce(0) { $0 + $1.text.utf8.count }
        let trigger = Trigger(
            lastSeq: conversation.messages.last?.seq ?? 0,
            topicCount: conversation.topics.count,
            optimisticCount: conversation.optimisticMessages.count,
            streamingCount: streaming.count,
            streamingBytes: bytes,
            approvalCount: workspace.approvals.count,
            livePlansKey: livePlansKey,
            activeTaskID: tasks.first?.id ?? "",
            processing: isBotProcessing(workspace: workspace, conversation: conversation, bot: workspace.bot(conversation.botID), livePlans: livePlans, tasks: tasks)
        )
        content
            .onChange(of: trigger) { onTailChange() }
            .onChange(of: streaming.map(\.taskId)) { _, ids in
                streamHandoff.syncActiveTasks(Set(ids))
            }
    }
}

private struct OptionalGlassCapsule: ViewModifier {
    let enabled: Bool
    @ViewBuilder func body(content: Content) -> some View {
        if enabled { content.glass(Capsule(), strong: true, lift: .card) }
        else { content.shadow(color: Theme.shadowInk.opacity(0.20), radius: 8, y: 4) }
    }
}

fileprivate extension String {
    var nilIfEmpty: String? { isEmpty ? nil : self }
}
