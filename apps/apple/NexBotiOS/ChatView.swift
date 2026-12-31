import SwiftUI
import NexClientKit

/// Persists queued inline annotations per assistant while switching chats on iOS.
@MainActor
private enum IOSChatNoteDrafts {
    static var notes: [String: [CliNote]] = [:]
}

struct ChatView: View {
    let workspace: WorkspaceStore
    let botID: String
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.horizontalSizeClass) private var sizeClass
    @Environment(Navigation.self) private var nav
    @State private var errorText: String?
    @State private var quote: QuoteDraft?
    @State private var notes: [CliNote] = []
    @State private var modelChooserOpen = false
    @State private var modelForm = ModelForm(config: nil)
    @State private var composerMenu: ComposerMenu?
    // IOSComposerTextView manages first responder through a plain binding.
    @State private var composerFocused = false
    @State private var keyboardDismissGuard = IOSKeyboardDismissBridge()
    @AppStorage("nexbot.onboarding.hidden") private var onboardingHidden = false
    @State private var displayedSteps: [OnboardingStep]?
    @State private var showMemory = false
    @State private var switchingAssistant = false
    @State private var follow = TranscriptFollow()
    @State private var knownMemories: [String: String]?
    @State private var memoryNotice: MemoryUpdateNotice?
    @State private var memoryDetail: MemoryUpdateNotice?
    @State private var editingMemory: Memory?
    @State private var pendingEditMemory: Memory?
    @State private var jobSheet: JobSheetItem?
    /// iPad: the file open beside the chat, as on Web; iPhone pushes the file page.
    @State private var reader: ChatFileTarget?
    @State private var messageSelection: Set<String>?
    @State private var inlineCardInputFocused = false

    private var openTopicID: String? { nav.openTopics[botID] }
    @State private var imagePreview: ImagePreview?
    @State private var computerPreviewTarget: ComputerPreviewSessionTarget?
    #if DEBUG
    @State private var debugComputerPill = false
    #endif
    @State private var dismissedPromptIDs: Set<String> = []
    @State private var sheetError: String?
    @State private var promptPresented = false
    @State private var armedPlan: String?
    @State private var focusAfterPrompt = false

    private enum PendingPrompt: Identifiable, Equatable {
        case plan(String)
        case approval(String)

        var id: String {
            switch self {
            case .plan(let id): "plan:\(id)"
            case .approval(let id): "approval:\(id)"
            }
        }
    }

    private var isPhone: Bool { sizeClass != .regular || UIDevice.current.userInterfaceIdiom == .phone }

    /// The search hit being viewed; the window around it replaces the latest messages.
    private var focusedID: String? { conversation.focusedMessageID }
    /// Changes when a search-result view finishes loading, so the target is scrolled to once per opening and not on each poll.
    private var focusKey: String { "\(focusedID ?? "")|\(conversation.isLoaded)" }
    /// Changes when a conversation finishes loading or resolves a fresh earliest-unread anchor.
    private var unreadKey: String { "\(botID)|\(conversation.isLoaded)|\(conversation.unreadJumpRevision)" }

    private var conversation: ConversationStore { workspace.conversation(for: botID) }
    private var bot: Bot? { workspace.bot(botID) }
    // A parked chat may still receive scene changes. Only the visible route
    // can show an approval or advance this conversation's read position.
    private var isTopChat: Bool {
        guard nav.rootTab == .bot, openTopicID == nil else { return false }
        if nav.isSplit { return nav.path.isEmpty && workspace.selectedBotID == botID }
        return nav.path.last == .chat(botID)
    }
    private var isMainChatActive: Bool {
        isTopChat && scenePhase == .active && !showMemory && memoryDetail == nil && editingMemory == nil && jobSheet == nil && imagePreview == nil
            && (isPhone || !switchingAssistant) && !promptPresented && !modelChooserOpen && computerPreviewTarget == nil
    }
    private var approvals: [Approval] { workspace.approvals.filter { $0.botID == botID && (AgentSessionLayout.isPhone || !$0.isPlanProposal) && !$0.isExternalGroup } }
    private var botPlans: [NexBotPlan] { workspace.state?.plans(botID: botID) ?? [] }
    private var livePlans: [NexBotPlan] {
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
    private var livePlansKey: String {
        livePlans.map { "\($0.id):\($0.status.rawValue):\($0.doneCount):\($0.currentStepNumber)" }.joined(separator: ",")
    }
    private var pendingPrompts: [PendingPrompt] {
        let plans = livePlans.filter { !AgentSessionLayout.isPhone && $0.status == .waiting }.map { PendingPrompt.plan($0.id) }
        let requests = approvals.filter { approval in
            guard AgentSessionLayout.isPhone else { return true }
            return !CliBoardWaitingSnooze.isSnoozed(WaitingItem(approval).board, in: nav.inbox.snoozed, now: PhoneWaitingInbox.now)
        }
        return plans + requests.map { .approval($0.id) }
    }
    private var pendingPromptIDs: [String] { pendingPrompts.map(\.id) }
    private var activeSheetPrompt: PendingPrompt? {
        guard isPhone, isTopChat, messageSelection == nil,
              !showMemory, memoryDetail == nil, editingMemory == nil, jobSheet == nil, imagePreview == nil, computerPreviewTarget == nil, !switchingAssistant else { return nil }
        return pendingPrompts.first { !dismissedPromptIDs.contains($0.id) }
    }
    private var phoneApprovals: [WaitingItem] {
        guard case .approval = activeSheetPrompt else { return [] }
        return approvals.filter { !dismissedPromptIDs.contains(PendingPrompt.approval($0.id).id) }.map(WaitingItem.init)
    }

    private var activeSheetPromptBinding: Binding<PendingPrompt?> {
        Binding(
            get: {
                if UIDevice.current.userInterfaceIdiom == .phone, case .approval = activeSheetPrompt { return nil }
                return activeSheetPrompt
            },
            set: { next in
                if next == nil, activeSheetPrompt != nil {
                    dismissedPromptIDs.formUnion(pendingPromptIDs)
                }
            }
        )
    }
    private var tasks: [AgentTask] {
        let excluded = conversation.topicActiveTaskIDs
        return (workspace.state?.unfinishedTasks(botID: botID) ?? []).filter { !$0.isExternalGroup && !excluded.contains($0.id) }
    }
    private var externalWaiting: Bool {
        guard let bot, bot.isExternalBot, bot.externalWakeStatus != "failed", bot.externalWakeStatus != "disabled" else { return false }
        return conversation.isWaitingExternalReply
    }
    private var processing: Bool {
        workspace.connection == .connected && !conversation.hasStreamingReplies && approvals.isEmpty && livePlans.isEmpty
            && (conversation.isSending || externalWaiting || tasks.contains { ["queued", "running", "cancelling"].contains($0.status) })
    }
    private var modelBanner: ModelBanner? {
        workspace.state.flatMap { ToolLabels.modelBanner(for: $0.resolvedModelStatus(forBotID: botID)) }
    }
    private var firstPeer: Bot? { workspace.bots.first { $0.id != botID } }
    private var memorySignature: [String: String] {
        Dictionary(uniqueKeysWithValues: (workspace.state?.memories(botID: botID) ?? []).map { ($0.id, "\($0.version):\($0.updatedAt?.timeIntervalSince1970 ?? 0)") })
    }

    private struct ComputerBannerInfo: Equatable {
        let taskID: String
        let deviceID: String?
        let deviceName: String
        let devicePlatform: String?
        let subtitle: String
        let isDemo: Bool
    }

    private var activeComputerBanner: ComputerBannerInfo? {
        if let task = workspace.state?.activeComputerTask(botID: botID),
           let deviceID = task.computerDeviceId {
            let deviceName = task.computerDeviceName ?? workspace.state?.deviceName(for: deviceID) ?? "电脑"
            let devicePlatform = task.computerDevicePlatform ?? workspace.state?.devicePlatform(for: deviceID)
            let phrase = task.phrase.trimmingCharacters(in: .whitespacesAndNewlines)
            return ComputerBannerInfo(
                taskID: task.id,
                deviceID: deviceID,
                deviceName: deviceName,
                devicePlatform: devicePlatform,
                subtitle: phrase.isEmpty ? "点按查看实时画面" : phrase,
                isDemo: false
            )
        }
        #if DEBUG
        if debugComputerPill {
            return ComputerBannerInfo(
                taskID: "debug-computer-pill",
                deviceID: "debug-mac-mini",
                deviceName: "Fan 的 Mac mini",
                devicePlatform: "macos",
                subtitle: "正在操作电脑界面",
                isDemo: true
            )
        }
        #endif
        return nil
    }

    var body: some View {
        let conv = conversation
        chatShell(conv)
            .errorAlert($errorText)
            .sheet(isPresented: $showMemory) { MemoryEditorSheet(workspace: workspace, botID: botID) }
            .sheet(item: $editingMemory) { memory in MemoryEditorSheet(workspace: workspace, botID: botID, existing: memory) }
            .sheet(item: $memoryDetail, onDismiss: {
                if let pending = pendingEditMemory {
                    pendingEditMemory = nil
                    editingMemory = pending
                }
            }) { target in
                MemoryUpdateDetailView(
                    workspace: workspace,
                    notice: target,
                    onClose: {
                        if memoryNotice?.id == target.id { memoryNotice = nil }
                        memoryDetail = nil
                    },
                    onEdit: { memory in
                        if memoryNotice?.id == target.id { memoryNotice = nil }
                        pendingEditMemory = memory
                        memoryDetail = nil
                    }
                )
                .id("\(target.id)|\(target.fromVersion)|\(target.toVersion)")
                .presentationDetents([.medium, .large])
                .presentationDragIndicator(.visible)
                .presentationCornerRadius(IOSToneRadius.xl)
            }
            .sheet(item: $jobSheet) {
                JobDetailView(workspace: workspace, jobID: $0.id)
                    .presentationDetents([.medium, .large])
                    .presentationDragIndicator(.visible)
                    .presentationCornerRadius(IOSToneRadius.xl)
            }
            .fullScreenCover(item: $imagePreview) { preview in NativeImageViewer(preview: preview) }
            .onAppear {
                if nav.rootTab == .bot && (nav.isSplit || nav.path.last == .chat(botID)) {
                    workspace.select(botID)
                }
                conv.isActive = isMainChatActive
                if knownMemories == nil && workspace.state != nil { knownMemories = memorySignature }
            }
            .onDisappear {
                conv.isActive = false
                // Only clear selection when actually popping out of this chat on compact width, not in iPad split mode or when pushing AgentDetailView.
                if nav.rootTab == .bot && isPhone && workspace.selectedBotID == botID && !nav.path.contains(.chat(botID)) && !nav.path.contains(.agentDetail(botID)) {
                    workspace.select(nil)
                }
            }
            .onChange(of: isMainChatActive) { conv.isActive = isMainChatActive }
            .onChange(of: workspace.selectedBotID) { _, selected in
                if isMainChatActive, selected == botID {
                    conv.isActive = true
                    Task { await conv.markReadIfNeeded() }
                }
            }
            .onChange(of: scenePhase) { _, next in
                if next == .active, isMainChatActive {
                    conv.isActive = true
                    Task { await conv.markReadIfNeeded() }
                }
            }
            .onChange(of: conv.messages.last?.seq) { Task { await conv.markReadIfNeeded() } }
            .onChange(of: memorySignature) { _, signature in
                guard workspace.state != nil else { return }
                if let known = knownMemories,
                   let changed = workspace.state?.memories(botID: botID).first(where: { known[$0.id] != signature[$0.id] }) {
                    let fromVersion = MemoryUpdateNotice.fromVersion(in: known[changed.id], toVersion: changed.version)
                    memoryNotice = MemoryUpdateNotice(
                        id: changed.id,
                        title: changed.title,
                        fromVersion: memoryNotice?.id == changed.id ? (memoryNotice?.fromVersion ?? fromVersion) : fromVersion,
                        toVersion: changed.version
                    )
                }
                knownMemories = signature
            }
            .debugCommand { command, arg in
                switch command {
                case "quote": if let m = conv.messages.last(where: { ["assistant", "user", "peer"].contains($0.role) && !$0.content.isEmpty }) {
                    quote = QuoteDraft(author: m.role == "user" ? "我" : (bot?.name ?? "助手"), text: m.content)
                }
                case "filechip": openFile(arg)
                case "toolstep": if let step = conv.messages.reversed().compactMap({ $0.toolSteps.last }).first { Task { await openStep(step) } }
                case "chatmemory": showMemory = true
                case "computer-pill":
                    #if DEBUG
                    let flag = arg.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
                    withAnimation(.easeOut(duration: 0.2)) { debugComputerPill = (flag != "off") }
                    #endif
                case "computer-demo":
                    #if DEBUG
                    let mode = arg.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
                    if mode == "close" {
                        computerPreviewTarget = nil
                    } else {
                        computerPreviewTarget = .demo(ComputerPreviewDemoPreset.fromCommandArgument(mode))
                    }
                    #endif
                case "computer-open":
                    // Same as tapping 「查看」 on the live entry bar (fixture runs cannot tap the simulator).
                    if let banner = activeComputerBanner, !banner.isDemo {
                        computerPreviewTarget = .live(
                            taskID: banner.taskID,
                            deviceID: banner.deviceID,
                            deviceName: banner.deviceName,
                            devicePlatform: banner.devicePlatform
                        )
                    }
                default: break
                }
            }
    }

    private func focusComposerFromWelcome() {
        keyboardDismissGuard.suppressBriefly()
        composerFocused = true
    }

    private func chatShell(_ conv: ConversationStore) -> some View {
        Group {
            if let topicID = openTopicID {
                FinanceTopicsView(
                    workspace: workspace,
                    botID: botID,
                    conversationID: topicID,
                    embeddedInChat: true,
                    onBackToChat: { nav.closeTopic(botID: botID) },
                    onSelectTopic: { nav.openTopic(botID: botID, topicID: $0) }
                )
                .id(topicID)
            } else {
                HStack(spacing: 0) {
                    VStack(spacing: 0) {
                        topInsetBar
                        // The empty page has no bottom anchor. Keep the composer mounted
                        // while the first message replaces it with a live transcript.
                        if conv.isLoaded && conv.timelineIsEmpty && conv.optimisticMessages.isEmpty
                            && !conv.hasStreamingReplies && livePlans.isEmpty && !processing {
                            GeometryReader { area in
                                ScrollView {
                                    welcome
                                        .padding(.horizontal, 18)
                                        .frame(minHeight: area.size.height)
                                        .contentShape(Rectangle())
                                }
                                .scrollBounceBehavior(.basedOnSize)
                                .scrollDismissesKeyboard(.interactively)
                                .iosDismissKeyboardOnTapAndSwipeDown(
                                    bridge: keyboardDismissGuard,
                                    enabled: composerMenu == nil && messageSelection == nil
                                ) {
                                    composerFocused = false
                                }
                                .overlay {
                                    if composerMenu != nil {
                                        Color.black.opacity(0.001).onTapGesture { composerMenu = nil }
                                    }
                                }
                            }
                        } else {
                            transcriptReader(conv)
                        }
                        if messageSelection == nil {
                            CollaborationDock(workspace: workspace, conversation: conv)
                                .padding(.horizontal, 12).background(Theme.canvas)
                        }
                        bottomInsetBar(conv)
                            .iosKeyboardDismissScope(bridge: keyboardDismissGuard)
                            .background(Theme.canvas.ignoresSafeArea(edges: .bottom))
                    }
                    .chatFileLinks { openFileTarget($0) }
                    if !isPhone, let reader {
                        Rectangle().fill(Theme.hairline).frame(width: 0.5).ignoresSafeArea(edges: .bottom)
                        // Web's file reader column: clamp(320px, 40vw, 720px)
                        ChatFileReader(workspace: workspace, botID: botID, target: reader) { self.reader = nil }
                            .id(reader)
                            .containerRelativeFrame(.horizontal) { width, _ in min(max(320, width * 0.4), 720) }
                            .background(Theme.canvas.ignoresSafeArea(edges: .bottom))
                    }
                }
            }
        }
        .modifier(CollaborationHost(workspace: workspace, conversation: conv))
        .onChange(of: isPhone) { _, compact in
            switchingAssistant = false
            // A parked chat must never push its reader onto another tab's stack.
            if compact, let open = reader {
                reader = nil
                if isTopChat { nav.push(.file(bot: botID, target: open)) }
            }
        }
        .background(Theme.canvas.ignoresSafeArea())
        .modifier(PhoneAssistantMenu(workspace: workspace, botID: botID, nav: isPhone ? nav : nil, isPresented: $switchingAssistant))
        .navigationBarTitleDisplayMode(.inline)
        .toolbarRole(.editor)
        .toolbarBackground(Theme.canvas, for: .navigationBar)
        .toolbarBackground(.visible, for: .navigationBar)
        .overlay {
            if UIDevice.current.userInterfaceIdiom == .phone, isTopChat {
                ConversationWaitingOverlay(agents: nav.agents, workspace: workspace, candidates: phoneApprovals) { _, discuss in
                    dismissedPromptIDs.formUnion(pendingPromptIDs)
                    if discuss { nav.composerFocusBotID = botID }
                }
                .id(botID)
            }
        }
        .sheet(item: activeSheetPromptBinding, onDismiss: {
            promptPresented = false
            if focusAfterPrompt {
                focusAfterPrompt = false
                nav.composerFocusBotID = botID
            }
        }) { prompt in
            pendingPromptSheet(prompt)
                .disabled(AgentSessionLayout.isPhone && armedPlan != prompt.id)
                .task(id: prompt.id) {
                    guard AgentSessionLayout.isPhone else { return }
                    armedPlan = nil
                    try? await Task.sleep(for: .milliseconds(500))
                    if !Task.isCancelled { armedPlan = prompt.id }
                }
                .onAppear { promptPresented = true }
                .onDisappear { armedPlan = nil }
        }
        .onChange(of: pendingPromptIDs) { _, ids in
            dismissedPromptIDs.formIntersection(ids)
        }
        .onChange(of: activeSheetPrompt) { _, _ in
            sheetError = nil
        }
        .onChange(of: modelBanner) { _, next in
            if next == nil { modelChooserOpen = false }
        }
        .toolbar { chatToolbarContent }
    }

    @ToolbarContentBuilder
    private var chatToolbarContent: some ToolbarContent {
        ToolbarItemGroup(placement: .topBarTrailing) {
            detailToolbarButton
        }
        ToolbarItem(placement: .principal) {
            if isPhone {
                PhoneWorkspaceSwitch(
                    active: .bot, agentWaiting: workspace.state?.cliAgents?.badge ?? 0,
                    assistant: bot, selectAssistant: { switchingAssistant = true }
                ) { nav.selectTab($0) }
                .frame(maxWidth: 230)
            } else { titleView }
        }
    }

    private var detailToolbarButton: some View {
        let hasOpenJobs = !(workspace.state?.badgeOpenJobs(botID: botID).isEmpty ?? true)
        return Button { nav.openAgentDetail(botID) } label: {
            Image(systemName: "sidebar.right")
                .font(.system(size: 16, weight: .medium))
                .foregroundStyle(Theme.foreground)
                .frame(width: 34, height: 34).hitSlop()
                .overlay(alignment: .topTrailing) {
                    if hasOpenJobs {
                        Circle()
                            .fill(Theme.brand)
                            .frame(width: 7, height: 7)
                            .overlay(Circle().stroke(Theme.canvas, lineWidth: 1.5))
                            .offset(x: -4, y: 5)
                    }
                }
                .contentShape(RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous))
        }
        .chatPress(.icon)
        .accessibilityLabel("助手详情")
    }

    @ViewBuilder
    private func pendingPromptSheet(_ prompt: PendingPrompt) -> some View {
        switch prompt {
        case .plan(let id):
            if let plan = livePlans.first(where: { $0.id == id && $0.status == .waiting }) {
                IOSTonePromptSheet(title: "计划审批", subtitle: bot?.name) {
                    NexBotPlanCard(
                        plan: plan,
                        onDecide: { allow in
                            guard let approvalID = plan.approvalID, let hash = plan.argumentHash else { return }
                            try await workspace.decideApproval(id: approvalID, hash: hash, allow: allow)
                        },
                        onStop: {
                            try await workspace.cancelTask(plan.taskID)
                        }
                    )
                }
            }
        case .approval(let id):
            if let approval = approvals.first(where: { $0.id == id }) {
                let jobTitle = workspace.state?.jobs.first(where: { $0.taskID == approval.taskID })?.title
                IOSTonePromptSheet(title: "待你批准", subtitle: bot?.name, errorText: sheetError) {
                    ApprovalCard(approval: approval, botName: bot?.name ?? "", jobTitle: jobTitle, embeddedInSheet: true) { decision in
                        await decide(approval, decision: decision, inSheet: true)
                    }
                }
            }
        }
    }

    private var topInsetBar: some View {
        VStack(spacing: 0) {
            if let notice = workspace.notice { NoticeBanner(text: notice) }
            if let approvalError = workspace.approvalError(for: botID), !approvalError.isEmpty {
                HStack(spacing: 8) {
                    Text(approvalError)
                        .font(Theme.font(12.5))
                        .foregroundStyle(Theme.danger)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    Button {
                        workspace.clearApprovalError(for: botID)
                    } label: {
                        Image(systemName: "xmark")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(Theme.muted)
                    }
                    .buttonStyle(.plain)
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 8)
                .background(Theme.secondary)
            }
            if let banner = modelBanner { noModelBanner(banner) }
            if let wakeNotice = bot?.externalWakeNotice { externalWakeBanner(wakeNotice) }
            if let notice = memoryNotice { memoryPill(notice) }
        }
    }

    private func bottomInsetBar(_ conv: ConversationStore) -> some View {
        let collapsedPrompt = isPhone && activeSheetPrompt == nil ? pendingPrompts.first : nil
        return VStack(spacing: 6) {
            if activeComputerBanner != nil || collapsedPrompt != nil || (!isPhone && !approvals.isEmpty) || !delegatedPeers.isEmpty {
                VStack(spacing: 8) {
                    if let banner = activeComputerBanner {
                        ComputerPreviewEntryBar(deviceName: banner.deviceName, subtitle: banner.subtitle) {
                            if banner.isDemo {
                                computerPreviewTarget = .demo(.live)
                            } else {
                                computerPreviewTarget = .live(
                                    taskID: banner.taskID,
                                    deviceID: banner.deviceID,
                                    deviceName: banner.deviceName,
                                    devicePlatform: banner.devicePlatform
                                )
                            }
                        }
                        .transition(.move(edge: .bottom).combined(with: .opacity))
                    }
                    if let collapsedPrompt {
                        collapsedPromptBar(collapsedPrompt, total: pendingPrompts.count)
                    } else if !isPhone {
                        ForEach(approvals) { approval in
                            let jobTitle = workspace.state?.jobs.first(where: { $0.taskID == approval.taskID })?.title
                            ApprovalCard(approval: approval, botName: bot?.name ?? "", jobTitle: jobTitle) { decision in
                                await decide(approval, decision: decision, inSheet: false)
                            }
                        }
                    }
                    ForEach(delegatedPeers, id: \.self) { peerID in delegatedLine(peerID) }
                }
                .padding(.horizontal, 12).padding(.top, 4)
                .transition(.move(edge: .bottom).combined(with: .opacity))
            }
            if messageSelection != nil {
                ChatSelectionBar(workspace: workspace, botID: botID, selection: $messageSelection, onDelete: conv.hideDeletedMessages)
            } else if !(isPhone && inlineCardInputFocused) {
                let scrollPillVisible = (follow.showJump && !conv.timelineIsEmpty) || focusedID != nil
                ComposerView(workspace: workspace, botID: botID, conversation: conv, botName: bot?.name ?? "助手",
                             quote: $quote, notes: $notes, menu: $composerMenu, composerFocused: $composerFocused,
                             hideCompanions: scrollPillVisible || !isTopChat || computerPreviewTarget != nil)
            }
        }
        .animation(.easeOut(duration: 0.2), value: activeComputerBanner?.taskID)
        .fullScreenCover(item: $computerPreviewTarget) { target in
            Group {
                switch target.mode {
                case .live(let taskID, let deviceID, let deviceName, let devicePlatform):
                    ComputerPreviewViewer(
                        workspace: workspace,
                        taskID: taskID,
                        deviceID: deviceID,
                        deviceName: deviceName,
                        devicePlatform: devicePlatform,
                        onDismiss: { computerPreviewTarget = nil }
                    )
                case .demo(let preset):
                    ComputerPreviewViewer(
                        demo: preset,
                        onDismiss: { computerPreviewTarget = nil }
                    )
                }
            }
            .id(target.id)
        }
        .onAppear {
            notes = IOSChatNoteDrafts.notes[botID] ?? []
        }
        .onChange(of: botID) { _, next in
            messageSelection = nil
            inlineCardInputFocused = false
            quote = nil
            notes = IOSChatNoteDrafts.notes[next] ?? []
            dismissedPromptIDs = []
            sheetError = nil
            closeChatOverlays()
        }
        .onChange(of: notes) { _, value in
            IOSChatNoteDrafts.notes[botID] = value.isEmpty ? nil : value
        }
        .onChange(of: isTopChat) { _, visible in
            if !visible {
                computerPreviewTarget = nil
                switchingAssistant = false
                inlineCardInputFocused = false
            }
        }
        .onChange(of: workspace.agentWorkspaceScope) { old, _ in
            if old != nil { closeChatOverlays() }
        }
        .onChange(of: workspace.state == nil) { _, isNil in if isNil { closeChatOverlays() } }
        .onChange(of: openTopicID) {
            messageSelection = nil
            inlineCardInputFocused = false
        }
    }

    private func closeChatOverlays() {
        computerPreviewTarget = nil
        switchingAssistant = false
        reader = nil
        imagePreview = nil
    }

    private func collapsedPromptBar(_ prompt: PendingPrompt, total: Int) -> some View {
        let icon: String
        let label: String
        switch prompt {
        case .plan(let id):
            icon = "checklist"
            label = livePlans.first(where: { $0.id == id })?.title ?? "计划等你批准"
        case .approval(let id):
            icon = "checkmark.shield"
            let item = approvals.first(where: { $0.id == id })
            label = item?.rememberLabel ?? item?.title ?? "待你批准"
        }
        return Button {
            sheetError = nil
            dismissedPromptIDs.removeAll()
        } label: {
            HStack(spacing: 10) {
                Image(systemName: icon)
                    .font(.system(size: 15, weight: .medium))
                    .foregroundStyle(Theme.brand)
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 1) {
                    Text(label)
                        .font(Theme.font(13.5, weight: .semibold))
                        .foregroundStyle(Theme.foreground)
                        .lineLimit(1)
                    if total > 1 {
                        Text("共 \(total) 项等你处理")
                            .font(Theme.font(12).monospacedDigit())
                            .foregroundStyle(Theme.muted)
                    }
                }
                Spacer(minLength: 8)
                Text("去处理")
                    .font(Theme.font(13, weight: .semibold))
                    .foregroundStyle(Theme.primaryForeground)
                    .padding(.horizontal, 12)
                    .frame(height: 30)
                    .background(Theme.primary, in: RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous))
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 10)
            .iosToneFloatingSurface(radius: IOSToneRadius.lg)
            .contentShape(RoundedRectangle(cornerRadius: IOSToneRadius.lg, style: .continuous))
        }
        .iosTonePress(.row)
        .accessibilityLabel("\(label)，去处理")
    }

    /// Approvals and the live computer entry both change the bottom bar's height; one key keeps the modifier chain short enough to type-check.
    private var bottomBarKey: String { "\(approvals.count)|\(activeComputerBanner?.taskID ?? "")" }

    private func transcriptReader(_ conv: ConversationStore) -> some View {
        ScrollViewReader { proxy in
            transcriptScroll(conv, proxy: proxy)
                .onChange(of: conv.messages.last?.seq) { _, nextSeq in
                    guard let nextSeq, focusedID == nil else { return }
                    follow.received(through: nextSeq) { previous in
                        conv.messages.reversed().prefix { $0.seq > previous }.filter { !$0.isFromUser }.count
                    }
                }
                .task(id: PrepareKey(first: conv.messages.first?.seq, last: conv.messages.last?.seq)) {
                    // Newest first: rows above the screen are parsed before they are scrolled to.
                    await ReplyPresentation.prepare(conv.messages.reversed().lazy.filter { !$0.isFromUser }.prefix(60).map(\.content))
                }
                .modifier(ChatFollowChanges(conversation: conv, bottomBar: bottomBarKey, plans: livePlansKey,
                                            processing: processing) {
                    follow.refresh(proxy)
                })
                .chatFeedback(.send, trigger: conv.sendRevision)
                .onChange(of: conv.sendRevision) { follow.latest(proxy) }
                .task(id: unreadKey) { applyUnreadScroll(conv, proxy: proxy) }
                .task(id: focusKey) { await scrollToFocused(proxy) }
                .modifier(CollaborationJump { follow.jump(proxy, to: $0, anchor: .center, animation: reduceMotion ? nil : .easeOut(duration: 0.2)) })
                .debugCommand { command, arg in
                    switch command {
                    case "scroll":
                        if arg == "top", let first = conv.messages.first {
                            follow.jump(proxy, to: conv.hasOlder ? "older" : "msg:\(first.id)", anchor: .top)
                        } else {
                            scrollToBottom(proxy)
                        }
                    case "loadolder": Task { await loadOlder(conv, proxy) }
                    case "latest": workspace.showLatest(botID: botID)
                    default: break
                    }
                }
        }
    }

    private func transcriptScroll(_ conv: ConversationStore, proxy: ScrollViewProxy) -> some View {
        GeometryReader { area in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 0) {
                    transcriptHeader(conv, proxy: proxy)
                    transcriptRows(conv)
                    optimisticRows(conv)
                    ChatStreamingRows(conversation: conv) { part in
                        StreamingRow(text: part.text, taskID: part.taskId, conversation: conv, replyingTo: replyingTo(taskID: part.taskId), workspace: workspace, bot: bot, showStatus: !livePlans.contains(where: { $0.taskID == part.taskId })).padding(.top, 14)
                    }
                    ForEach(livePlans) { plan in
                        if isPhone && plan.status == .waiting {
                            IOSWaitingPlanSummary(plan: plan) {
                                sheetError = nil
                                if AgentSessionLayout.isPhone, let id = plan.approvalID {
                                    nav.inbox.restore("approval:" + id)
                                    dismissedPromptIDs.remove(PendingPrompt.approval(id).id)
                                } else {
                                    dismissedPromptIDs.remove(PendingPrompt.plan(plan.id).id)
                                }
                            }
                            .padding(.leading, 34).padding(.trailing, 28).padding(.top, 14)
                        } else {
                            NexBotPlanCard(
                                plan: plan,
                                onDecide: { allow in
                                    guard let approvalID = plan.approvalID, let hash = plan.argumentHash else { return }
                                    try await workspace.decideApproval(id: approvalID, hash: hash, allow: allow)
                                },
                                onStop: {
                                    try await workspace.cancelTask(plan.taskID)
                                },
                                onError: { errorText = $0 }
                            )
                            .padding(.leading, 34).padding(.trailing, 28).padding(.top, 14)
                        }
                    }
                    if processing {
                        let phrase = tasks.first?.phrase ?? (conversation.isSending ? "正在发送…" : "等待回复…")
                        NexBotThinkingRow(bot: bot, bots: workspace.bots, phrase: phrase.isEmpty ? "正在处理…" : phrase)
                            .padding(.top, 14)
                    }
                    Color.clear.frame(height: 1).id(TranscriptFollow.bottom)
                }
                .padding(.horizontal, 12).padding(.top, 4).padding(.bottom, 16)
                .transcriptContent(follow, proxy: proxy, anchorSizeChanges: true)
                .frame(minHeight: area.size.height, alignment: .bottom)
                .contentShape(Rectangle())
            }
            .scrollDismissesKeyboard(.interactively)
            .transcriptScroll(
                follow, proxy: proxy,
                paused: focusedID != nil || messageSelection != nil,
                anchorSizeChanges: true
            )
            .iosDismissKeyboardOnTapAndSwipeDown(
                bridge: keyboardDismissGuard,
                enabled: composerMenu == nil && messageSelection == nil
            ) {
                composerFocused = false
            }
        }
        .overlay {
            if composerMenu != nil { Color.black.opacity(0.001).onTapGesture { composerMenu = nil } }
        }
        .overlay {
            if !conv.isLoaded {
                VStack(spacing: 8) {
                    ProgressView()
                    Text("正在载入历史会话…").font(.footnote).foregroundStyle(Theme.muted)
                }
            }
        }
        .overlay(alignment: .bottomTrailing) { jumpToBottomButton(conv, proxy: proxy) }
        .modifier(ChatTextSelection(scope: botID, selectingMessages: messageSelection != nil, notes: $notes) {
            composerFocused = true
        })
    }

    private func openConversationGallery(conv: ConversationStore, messageID: String, link: AttachmentLink, image: UIImage, data: Data?) {
        var galleryItems: [ImagePreviewItem] = []
        var matchIndex = -1
        for msg in conv.messages {
            if msg.isJobStart || msg.secretCard != nil || msg.role == "system" { continue }
            if let dir = msg.a2aDirection, ["sent", "returned", "received", "replied"].contains(dir) { continue }
            let links: [AttachmentLink] = msg.isFromUser
                ? AttachmentLink.parse(msg.content).links.filter(\.isImage)
                : AttachmentLink.embeddedImages(msg.content).filter(\.isImage)
            for itemLink in links {
                let isClicked = msg.id == messageID && itemLink.id == link.id
                if isClicked && matchIndex < 0 { matchIndex = galleryItems.count }
                let msgID = msg.id
                let ws = workspace
                var loadAction: (@MainActor () async throws -> (image: UIImage, animationData: Data?))? = nil
                if !isClicked {
                    loadAction = { @MainActor in
                        let bytes = try await ws.attachmentImage(id: itemLink.id)
                        guard let loaded = UIImage(data: bytes) else { throw ImageViewerError.unreadable }
                        let anim: Data? = bytes.starts(with: [0x47, 0x49, 0x46]) ? bytes : nil
                        return (image: loaded, animationData: anim)
                    }
                }
                galleryItems.append(ImagePreviewItem(
                    id: "\(msgID):\(itemLink.id)",
                    initialImage: isClicked ? image : nil,
                    initialAnimationData: isClicked ? data : nil,
                    load: loadAction,
                    copyData: {
                        if let file = try? await ws.downloadAttachment(id: itemLink.id) { return file.data }
                        if isClicked { return data }
                        return try? await ws.attachmentImage(id: itemLink.id)
                    },
                    prepareSave: {
                        let file = try await ws.downloadAttachment(id: itemLink.id)
                        let name = file.filename == "attachment" ? (itemLink.picture ? itemLink.name + ".png" : itemLink.name) : file.filename
                        return try TempFiles.write(file.data, name: name)
                    },
                    onDelete: {
                        try await conv.deleteImage(itemLink, messageID: msgID)
                    }
                ))
            }
        }
        if galleryItems.isEmpty {
            let ws = workspace
            imagePreview = ImagePreview(image: image, animationData: data, copyData: {
                if let file = try? await ws.downloadAttachment(id: link.id) { return file.data }
                return data
            }, prepareSave: {
                let file = try await ws.downloadAttachment(id: link.id)
                let name = file.filename == "attachment" ? (link.picture ? link.name + ".png" : link.name) : file.filename
                return try TempFiles.write(file.data, name: name)
            }, onDelete: {
                try await conv.deleteImage(link, messageID: messageID)
            })
        } else {
            imagePreview = ImagePreview(items: galleryItems, initialIndex: max(0, matchIndex))
        }
    }

    @ViewBuilder
    private func transcriptHeader(_ conv: ConversationStore, proxy: ScrollViewProxy) -> some View {
        if focusedID != nil {
            Button { workspace.showLatest(botID: botID) } label: {
                Text("返回最新消息").font(.footnote.weight(.medium)).foregroundStyle(Theme.brand)
                    .frame(maxWidth: .infinity).padding(.vertical, 6)
            }
            .chatPress()
        } else if conv.hasOlder {
            Button { Task { await loadOlder(conv, proxy) } } label: {
                HStack(spacing: 6) {
                    if conv.isLoadingOlder { ProgressView().controlSize(.small) }
                    Text("加载更早的消息").font(.footnote.weight(.medium))
                }
                .foregroundStyle(Theme.muted).frame(maxWidth: .infinity).padding(.vertical, 6)
            }
            .chatPress().disabled(conv.isLoadingOlder).id("older")
        }
    }

    @ViewBuilder
    private func transcriptRows(_ conv: ConversationStore) -> some View {
        let items = conv.timelineItems
        let endedByTaskID: [String: NexBotPlan] = Dictionary(
            botPlans.filter { !$0.isLive }.map { ($0.taskID, $0) },
            uniquingKeysWith: { _, latest in latest }
        )
        let planBeforeMessageID: [String: NexBotPlan] = {
            guard !endedByTaskID.isEmpty else { return [:] }
            var result: [String: NexBotPlan] = [:]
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
        // One pass for the rows that depend on a later message, instead of a search per row.
        let replies = LaterReplies(messages: conv.messages, optimistic: conv.optimisticMessages)
        ForEach(items.indices.lazy.map { (offset: $0, element: items[$0]) }, id: \.element.id) { index, item in
            // One stable child per timeline item lets LazyVStack defer the offscreen
            // rows, including rows that sometimes have a date divider.
            VStack(alignment: .leading, spacing: 0) {
                let previous = index > 0 ? items[index - 1] : nil
                let next = index + 1 < items.count ? items[index + 1] : nil
                if let date = item.createdAt,
                   index == 0 || !Calendar.current.isDate(date, inSameDayAs: previous?.createdAt ?? .distantPast) {
                    DateDivider(date: date)
                }
                let endedPlan: NexBotPlan? = {
                    if case .message(let m) = item { return planBeforeMessageID[m.id] }
                    return nil
                }()
                timelineRow(item, previous: previous, next: next, conv: conv, endedPlan: endedPlan, replies: replies)
            }
            .id(item.id)
        }
    }

    @ViewBuilder
    private func timelineRow(_ item: ChatTimelineItem, previous: ChatTimelineItem?, next: ChatTimelineItem?, conv: ConversationStore, endedPlan: NexBotPlan?, replies: LaterReplies) -> some View {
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
            let hasJobReply: Bool = {
                guard message.isJobReport, let jobID = message.jobID, let reply = replies.lastJobReply[jobID] else { return false }
                return reply > message.seq
            }()
            let askAnswer = replies.askAnswers[message.id]
            VStack(alignment: .leading, spacing: 0) {
                if focusedID == nil && message.id == conv.unreadAnchorID {
                    UnreadDivider()
                }
                if let endedPlan {
                    NexBotPlanCard(plan: endedPlan)
                        .padding(.leading, 34).padding(.trailing, 28).padding(.top, 14)
                }
                let row = MessageRow(message: message, workspace: workspace, botName: bot?.name ?? "助手", bot: bot,
                           groupEnd: MessageGrouping.ends(message, next: nextMsg),
                           hasJobReply: hasJobReply,
                           askAnswer: askAnswer,
                           onOpenImage: { msgID, link, image, data in
                               openConversationGallery(conv: conv, messageID: msgID, link: link, image: image, data: data)
                           },
                           onOpenScreen: { data, label in
                               guard let uiImage = UIImage(data: data) else { return }
                               let filename = label.hasPrefix("手机画面") ? "手机画面.png" : "电脑画面.png"
                               imagePreview = ImagePreview(
                                   image: uiImage,
                                   animationData: data,
                                   copyData: { data },
                                   prepareSave: { try TempFiles.write(data, name: filename) }
                               )
                           },
                           onOpenLibrary: { nav.openLibrary(itemID: $0) },
                           onOpenAttachment: { id, name in openFileTarget(.attachment(AttachmentLink(id: id, name: name))) },
                           onAnswerAsk: { text in await conv.send(text: text, plain: true) },
                           onAskReply: { reply in
                               let sent = await conv.send(ask: reply)
                               if sent && reply.action == .discuss { nav.composerFocusBotID = botID }
                           },
                           onConnectAsk: { nav.openSettings(for: $0) },
                           onQuote: { author, text in quote = QuoteDraft(author: author, text: text) },
                           onReplyCollaboration: { item in
                               quote = QuoteDraft(author: bot?.name ?? "助手", text: item.quoteText)
                               nav.composerFocusBotID = botID
                           },
                           onOpenStep: { step in Task { await openStep(step) } },
                           onOpenFile: { path in openFile(path) },
                           onOpenPeer: { nav.openChat($0) },
                           onOpenJob: { jobSheet = JobSheetItem(id: $0) },
                           onReplyJob: { job in quote = nil; conv.replyJob = JobReplyTarget(id: job.id, title: job.title) },
                           onOpenSecretVault: { nav.openSecretsVault($0) },
                           onInlineInputFocusChange: { inlineCardInputFocused = $0 },
                           onOpenDevices: { nav.openDevices() })
                let decoratedRow = row
                    .overlay {
                        if message.id == focusedID {
                            RoundedRectangle(cornerRadius: IOSToneRadius.lg, style: .continuous).strokeBorder(Theme.brand, lineWidth: 2)
                                .padding(-6).allowsHitTesting(false)
                        }
                    }
                Group {
                    if message.secretCard != nil {
                        decoratedRow
                    } else {
                        decoratedRow.chatSelectable(message.id, selection: $messageSelection) { row.messageActions }
                    }
                }
                .padding(.top, MessageGrouping.joins(previousMsg, message) ? 4 : 14)
            }
        case .topic(let topic):
            VStack(alignment: .leading, spacing: 0) {
                if focusedID == nil && topic.id == conv.unreadTopicAnchorID {
                    UnreadDivider()
                }
                InlineTopicBubble(
                    topic: topic,
                    fontSize: 15,
                    highlighted: focusedID == nil && topic.id == conv.unreadTopicAnchorID
                ) {
                    nav.openTopic(botID: botID, topicID: topic.id)
                }
                .padding(.top, 14)
            }
        }
    }

    @ViewBuilder
    private func optimisticRows(_ conv: ConversationStore) -> some View {
        ForEach(conv.optimisticMessages) { optimistic in
            VStack(alignment: .trailing, spacing: 4) {
                if let title = optimistic.replyJobTitle {
                    Text("回复后台任务：\(title)").font(.caption).foregroundStyle(Theme.muted)
                }
                ChatMarkdown(source: optimistic.text, hug: true)
                    .environment(\.chatInk, Theme.onUserBubble).environment(\.chatOnAccent, true)
                    .foregroundStyle(Theme.onUserBubble)
                    .padding(.horizontal, 16).padding(.vertical, 9)
                    .background(Theme.userBubble, in: IOSToneBubble.user)
                    .opacity(0.75)
                Text(optimistic.accepted ? "已发送，等待同步…" : "发送中…").font(.caption2).foregroundStyle(Theme.muted).padding(.horizontal, 4)
            }
            .padding(.leading, 56).padding(.top, 14)
            .frame(maxWidth: .infinity, alignment: .trailing)
            .transition(reduceMotion ? .opacity : .opacity.combined(with: .offset(y: 6)))
        }
    }

    @ViewBuilder
    private func jumpToBottomButton(_ conv: ConversationStore, proxy: ScrollViewProxy) -> some View {
        if !(isPhone && inlineCardInputFocused) && ((follow.showJump && !conv.timelineIsEmpty) || focusedID != nil) {
            let showBadge = focusedID == nil && follow.unseen > 0
            Button {
                if focusedID != nil { workspace.showLatest(botID: botID) }
                else { scrollToBottom(proxy) }
            } label: {
                HStack(spacing: 5) {
                    Image(systemName: "arrow.down").font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(showBadge ? Theme.primaryForeground : Theme.foreground)
                    Text(focusedID != nil ? "返回最新消息" : (showBadge ? "\(follow.unseen) 条新消息" : "回到底部"))
                        .font(Theme.font(12.5, weight: showBadge ? .semibold : .medium).monospacedDigit())
                        .foregroundStyle(showBadge ? Theme.primaryForeground : Theme.foreground)
                }
                .padding(.horizontal, 12).frame(height: 34)
                .modifier(OptionalFloatingCapsule(floating: !showBadge))
            }
            .chatPress(.button)
            .accessibilityLabel(focusedID != nil ? "返回最新消息" : (showBadge ? "\(follow.unseen) 条新消息" : "回到底部"))
            .padding(.trailing, 14).padding(.bottom, 10)
            .transition(reduceMotion ? .opacity : .opacity.combined(with: .scale(scale: 0.94)))
        }
    }

    private func applyUnreadScroll(_ conv: ConversationStore, proxy: ScrollViewProxy) {
        guard !Task.isCancelled, conv.isLoaded, focusedID == nil else { return }
        follow.beginHistory(through: conv.messages.last?.seq ?? 0)
        if let id = conv.unreadAnchorID, conv.messages.contains(where: { $0.id == id }) {
            follow.jump(proxy, to: "msg:\(id)", anchor: .top, unread: true)
        } else if let id = conv.unreadTopicAnchorID, conv.topics.contains(where: { $0.id == id }) {
            follow.jump(proxy, to: "topic:\(id)", anchor: .top, unread: true)
        } else {
            follow.latest(proxy)
        }
    }

    /// Recenter after lazy row heights settle, unless the reader has taken over.
    private func scrollToFocused(_ proxy: ScrollViewProxy) async {
        guard let id = focusedID, conversation.isLoaded else { return }
        var generation = follow.generation
        for delay in [50, 300] {
            try? await Task.sleep(for: .milliseconds(delay))
            guard !Task.isCancelled, generation == follow.generation, focusedID == id,
                conversation.messages.contains(where: { $0.id == id })
            else { return }
            follow.jump(proxy, to: "msg:\(id)", anchor: .center)
            generation = follow.generation
        }
    }

    // MARK: Header

    /// The compact flat title opens the assistant switcher.
    private var titleView: some View {
        Button { switchingAssistant.toggle() } label: {
            HStack(spacing: 6) {
                if let bot { AgentAvatar(appearance: workspace.appearance(of: bot), size: 24) }
                nameText
                Image(systemName: "chevron.down")
                    .font(.system(size: 10, weight: .medium))
                    .foregroundStyle(Theme.muted)
            }
            .padding(.horizontal, 8).padding(.vertical, 5)
            .contentShape(RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous))
        }
        .chatPress(.button)
        .accessibilityLabel("\(bot?.name ?? "助手")，切换助手")
        .popover(isPresented: $switchingAssistant, arrowEdge: .top) {
            AssistantSwitcher(workspace: workspace, selectedID: botID) { id in
                switchingAssistant = false
                if id != botID { nav.openChat(id) }
                else { nav.closeTopic(botID: id) }
            }
            .frame(minWidth: 260, minHeight: 220)
            .presentationCompactAdaptation(.popover)
        }
    }

    private var nameText: some View {
        Text(bot?.name ?? "会话")
            .font(Theme.font(14, weight: .semibold))
            .foregroundStyle(Theme.foreground)
            .lineLimit(1)
    }

    // MARK: Banners

    private func noModelBanner(_ banner: ModelBanner) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 8) {
                Image(systemName: "exclamationmark.circle").foregroundStyle(Theme.approval)
                Text(banner.message).font(.footnote).lineLimit(2)
                Spacer(minLength: 4)
                Button(banner.actionLabel) { modelChooserOpen.toggle() }.buttonStyle(PillButtonStyle(primary: true))
            }
            if modelChooserOpen {
                ScrollView { SettingsModelView(workspace: workspace, form: modelForm).padding(14) }
                    .frame(maxHeight: 320)
            }
        }
        .padding(.horizontal, 14).padding(.vertical, 10)
        .background(Theme.approvalSoft, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .padding(.horizontal, 12).padding(.vertical, 4)
    }

    private func externalWakeBanner(_ text: String) -> some View {
        HStack(spacing: 8) {
            Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(Theme.danger)
            Text(text).font(.footnote).foregroundStyle(Theme.foreground).lineLimit(2)
            Spacer(minLength: 4)
        }
        .padding(.horizontal, 14).padding(.vertical, 10)
        .background(Theme.approvalSoft, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .padding(.horizontal, 12).padding(.vertical, 4)
    }

    private func memoryPill(_ notice: MemoryUpdateNotice) -> some View {
        Button { memoryDetail = notice } label: {
            HStack(spacing: 5) {
                Image(systemName: "sparkles").font(.footnote.weight(.medium))
                Text("已更新记忆：\(notice.title)").font(.footnote.weight(.medium)).lineLimit(1)
                Image(systemName: "chevron.right").font(.system(size: 10, weight: .semibold)).opacity(0.65)
            }
            .padding(.leading, 12).padding(.trailing, 10).padding(.vertical, 6)
            .iosToneFloatingSurface(Capsule())
        }
        .chatPress(.button).foregroundStyle(Theme.brandInk)
        .accessibilityLabel("已更新记忆：\(notice.title)")
        .accessibilityHint("点按查看更新详情")
        .frame(maxWidth: .infinity).padding(.vertical, 6)
    }

    // MARK: Transcript parts

    private var welcome: some View {
        let steps = onboardingHidden ? [] : (workspace.state?.pendingOnboardingSteps(forBotID: botID) ?? [])
        let displayed = onboardingHidden ? [] : displayedSteps ?? steps
        let compact = isPhone && !displayed.isEmpty
        return VStack(spacing: 10) {
            if let bot {
                let size: CGFloat = compact ? 68 : 86
                workspace.avatar(of: bot, size: size, animated: true)
                    .padding(14).background(Theme.secondary, in: Circle())
                    .padding(8).overlay(Circle().stroke(Theme.border, lineWidth: 1))
                    .padding(.bottom, 8)
            }
            Text(bot?.name ?? "").font(Theme.font(23, weight: .semibold))
            if let summary = bot?.instructions.nonEmpty {
                Text(summary).font(Theme.font(14)).foregroundStyle(Theme.muted)
                    .lineSpacing(4).multilineTextAlignment(.center).lineLimit(compact ? 2 : 4)
            }
            if displayed.isEmpty {
                FlowLayout(spacing: 8) {
                    Chip(title: "添加长期记忆", icon: "sparkles") { showMemory = true }
                    if let peer = firstPeer {
                        Chip(title: "让 \(peer.name) 协作", icon: "person.2") {
                            conversation.draft = "@\(peer.name) " + conversation.draft
                            focusComposerFromWelcome()
                        }
                    }
                }
                .frame(maxWidth: .infinity).padding(.top, 12)
            } else {
                OnboardingChecklist(steps: steps, displayed: displayed, dismiss: { onboardingHidden = true }, write: focusComposerFromWelcome)
                    .padding(.top, 16)
            }
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 18)
        .task(id: steps) {
            // The model remains authoritative. Retain a completed row only long
            // enough to draw the check, including the last one in the card.
            let before = displayedSteps ?? steps
            if !reduceMotion, !onboardingHidden, before.contains(where: { !steps.contains($0) }) {
                do { try await Task.sleep(for: .milliseconds(380)) } catch { return }
                withAnimation(.easeOut(duration: 0.18)) { displayedSteps = steps }
            } else {
                displayedSteps = steps
            }
        }
        .onDisappear { displayedSteps = nil }
    }

    /// Peers whose work reachable from this agent's tasks waits for approval.
    private var delegatedPeers: [String] { workspace.state?.peersAwaitingApproval(for: botID) ?? [] }

    private func delegatedLine(_ peerID: String) -> some View {
        HStack(spacing: 8) {
            Image(systemName: "hourglass").foregroundStyle(Theme.approval)
            Text("\(workspace.bot(peerID)?.name ?? "同伴") 等待你的批准").font(.footnote)
            Spacer()
            Button("前往处理") { nav.openChat(peerID) }.buttonStyle(PillButtonStyle())
        }
        .padding(12).frame(maxWidth: .infinity, alignment: .leading).cardStyle(radius: IOSToneRadius.lg, stroke: Theme.approval.opacity(0.45))
    }

    /// The peer an agent-to-agent child task replies to (the delegation's sender), if the task is one.
    private func replyingTo(taskID: String) -> String? {
        guard let d = workspace.state?.delegations.first(where: { $0.childTaskID == taskID && $0.receiverBotID == botID }) else { return nil }
        return workspace.bot(d.senderBotID)?.name ?? "同伴助手"
    }

    // MARK: Actions

    private func scrollToBottom(_ proxy: ScrollViewProxy) {
        follow.latest(proxy, animation: reduceMotion ? nil : IOSToneMotion.standard)
    }

    private func loadOlder(_ conv: ConversationStore, _ proxy: ScrollViewProxy) async {
        guard let first = conv.messages.first else { return }
        let generation = follow.generation
        await conv.loadOlder()
        guard !Task.isCancelled, follow.generation == generation, focusedID == nil,
            conv.messages.first?.id != first.id, conv.messages.contains(where: { $0.id == first.id })
        else { return }
        follow.jump(proxy, to: "msg:\(first.id)", anchor: .top)
    }

    private func decide(_ approval: Approval, decision: ToolApprovalDecision, inSheet: Bool) async {
        if decision == .discuss {
            dismissedPromptIDs.formUnion(pendingPromptIDs)
            if promptPresented { focusAfterPrompt = true }
            else { nav.composerFocusBotID = botID }
        }
        if inSheet { sheetError = nil }
        let store = workspace
        Task {
            try? await store.decide(approval, decision: decision)
        }
    }

    private func openFile(_ path: String) {
        openFileTarget(.path(CliFileRefs.parse(path, loose: true) ?? CliFileRef(path: path)))
    }

    private func openFileTarget(_ target: ChatFileTarget) {
        if !isPhone { reader = target } else { nav.push(.file(bot: botID, target: target)) }
    }

    /// A tool step: `device.read` opens its file, others the call preview (local fallback when unavailable).
    private func openStep(_ step: ToolStep) async {
        if step.toolName == "device.read", !step.summary.isEmpty { openFile(step.summary); return }
        do { show(try await workspace.previewTool(callID: step.id)) } catch { show(.fallback(step: step)) }
    }

    private func show(_ item: PreviewItem) {
        PreviewCenter.shared.items[botID] = item
        nav.openAgentDetail(botID, tab: .work)
    }
}

private struct OnboardingChecklist: View {
    let steps: [OnboardingStep]
    let displayed: [OnboardingStep]
    let dismiss: () -> Void
    let write: () -> Void
    @Environment(Navigation.self) private var nav
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.dynamicTypeSize) private var typeSize
    @Environment(\.colorScheme) private var colors

    var body: some View {
        let total = OnboardingStep.allCases.count
        let completed = total - steps.count
        VStack(spacing: 4) {
            HStack(spacing: 8) {
                Text("开始使用").font(.subheadline.weight(.semibold)).accessibilityAddTraits(.isHeader)
                Text("\(completed)/\(total)")
                    .font(.caption.weight(.semibold).monospacedDigit())
                    .foregroundStyle(Theme.brandInk)
                    .padding(.horizontal, 8).padding(.vertical, 2)
                    .background(Theme.brandSoft, in: Capsule())
                    .accessibilityLabel("已完成 \(completed) 项，共 \(total) 项")
                Spacer(minLength: 0)
                Button(action: dismiss) {
                    Text("不再显示").font(.caption.weight(.medium))
                        .padding(.horizontal, 4).frame(minWidth: 44, minHeight: 44)
                        .contentShape(Rectangle())
                }
                .foregroundStyle(Theme.muted).buttonStyle(.plain).accessibilityLabel("不再显示入门清单")
            }
            .padding(.horizontal, 4)
            Capsule().fill(Theme.progressTrack)
                .overlay {
                    Capsule().fill(Theme.brand)
                        .scaleEffect(x: CGFloat(completed) / CGFloat(total), anchor: .leading)
                        .animation(reduceMotion ? nil : .spring(duration: 0.36), value: completed)
                }
                .frame(height: 3).padding(.horizontal, 4).padding(.bottom, 6).accessibilityHidden(true)
            ForEach(displayed, id: \.self) { step in
                row(for: step)
                    .transition(.opacity)
            }
        }
        .padding(.horizontal, 12).padding(.top, 6).padding(.bottom, 10)
        .foregroundStyle(Theme.ink)
        .frame(maxWidth: 430)
        .background(Theme.dynamic(light: 0xF5F7FB, dark: 0x1D1E23), in: RoundedRectangle(cornerRadius: 20))
    }

    @ViewBuilder private func row(for step: OnboardingStep) -> some View {
        let done = !steps.contains(step)
        switch step {
        case .model:
            row("连接模型", done: done, detail: "选好模型服务，填入密钥。", action: "去连接") { nav.openSettings(.model) }
        case .firstMessage:
            row("和它说第一句话", done: done, detail: "问个问题，或告诉它你的偏好。", action: "写一句", run: write)
        case .computer:
            row("接入电脑", done: done, detail: "在 Agent 页查看电脑上的会话。", optional: true, action: "去接入") { nav.openDevices() }
        case .feishu:
            row("连接飞书", done: done, detail: "在飞书里也能找到你的助手。", optional: true, action: "去连接") { nav.openConnectors() }
        }
    }

    private func checkmark(_ done: Bool) -> some View {
        ZStack {
            Circle().fill(Theme.canvas).overlay(Circle().strokeBorder(Theme.borderStrong, lineWidth: 1.5))
            Circle().fill(colors == .dark ? Theme.success : Theme.primary)
                .scaleEffect(done ? 1.04 : 0)
                .animation(reduceMotion ? nil : .spring(duration: 0.28, bounce: 0.18), value: done)
            Path { path in
                path.move(to: CGPoint(x: 6, y: 11))
                path.addLine(to: CGPoint(x: 10, y: 15))
                path.addLine(to: CGPoint(x: 16, y: 7.5))
            }
            .trim(from: 0, to: done ? 1 : 0)
            .stroke(Theme.canvas, style: StrokeStyle(lineWidth: 2, lineCap: .round, lineJoin: .round))
            .animation(reduceMotion ? nil : .easeOut(duration: 0.28).delay(0.06), value: done)
        }
        .frame(width: 22, height: 22)
        .accessibilityHidden(true)
    }

    private func row(_ title: String, done: Bool, detail: String, optional: Bool = false, action: String, run: @escaping () -> Void) -> some View {
        Button(action: run) {
            HStack(spacing: 10) {
                checkmark(done)
                VStack(alignment: .leading, spacing: 3) {
                    HStack(spacing: 6) {
                        Text(title).font(.subheadline.weight(.medium)).strikethrough(done)
                        if optional { Text("可选").font(.caption).foregroundStyle(Theme.muted) }
                    }
                    Text(detail).font(.caption).foregroundStyle(Theme.muted)
                }
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
                if !typeSize.isAccessibilitySize {
                    Text(action).font(.caption.weight(.medium))
                        .padding(.horizontal, 10).frame(minHeight: 32)
                        .background(Theme.canvas, in: Capsule())
                        .fixedSize().opacity(done ? 0 : 1)
                        .accessibilityHidden(true)
                }
            }
            .padding(.horizontal, 6).padding(.vertical, 8).frame(minHeight: 52)
            .contentShape(Rectangle())
        }
        .chatPress(.row)
        .disabled(done)
        .opacity(done ? 0.6 : 1)
        .accessibilityHint(action)
    }
}

/// Keep partial-text reads out of the history builder. The observer stays mounted on the
/// scroll view even when no streaming row is visible.
private struct ChatStreamingRows<Row: View>: View {
    let conversation: ConversationStore
    let row: (StreamingText) -> Row

    var body: some View {
        ForEach(conversation.streaming, id: \.taskId, content: row)
    }
}

/// Identifies the loaded range whose replies are parsed ahead of scrolling.
private struct PrepareKey: Equatable {
    let first: Int?, last: Int?
}

/// Rows whose look depends on a message after them: a job report that was answered, an ask card that was settled.
private struct LaterReplies {
    /// Highest `seq` of the user's replies to each background job.
    var lastJobReply: [String: Int] = [:]
    /// The user's next message after each reply with ask cards.
    var askAnswers: [String: String] = [:]

    init(messages: [AgentMessage], optimistic: [OptimisticMessage]) {
        var nextUser = optimistic.first?.text
        for message in messages.reversed() {
            if message.isFromUser {
                nextUser = message.content
                if let jobID = message.jobID, lastJobReply[jobID] == nil { lastJobReply[jobID] = message.seq }
            } else if let nextUser, !message.asks.isEmpty {
                askAnswers[message.id] = nextUser
            }
        }
    }
}

private struct ChatFollowChanges: ViewModifier {
    let conversation: ConversationStore
    let bottomBar: String
    let plans: String
    let processing: Bool
    let follow: () -> Void

    private struct Trigger: Equatable {
        let lastSeq: Int?
        let optimisticCount: Int
        let bottomBar: String
        let plans: String
        let processing: Bool
        /// Which replies are streaming. Their growing text is followed by height in `transcriptScroll`, not per token.
        let streaming: [String]
    }

    func body(content: Content) -> some View {
        let change = Trigger(lastSeq: conversation.messages.last?.seq,
                             optimisticCount: conversation.optimisticMessages.count,
                             bottomBar: bottomBar, plans: plans, processing: processing,
                             streaming: conversation.streaming.map(\.taskId))
        content.onChange(of: change) { follow() }
    }
}

private struct IOSWaitingPlanSummary: View {
    let plan: NexBotPlan
    let open: @MainActor () -> Void

    var body: some View {
        Button { open() } label: {
            HStack(spacing: 10) {
                Image(systemName: "checklist")
                    .font(.system(size: 15, weight: .medium))
                    .foregroundStyle(Theme.brand)
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 2) {
                    Text(plan.title)
                        .font(Theme.font(14.5, weight: .semibold))
                        .foregroundStyle(Theme.foreground)
                        .lineLimit(2)
                        .multilineTextAlignment(.leading)
                    Text("\(plan.steps.count) 步 · 点按查看并批准")
                        .font(Theme.font(12.5).monospacedDigit())
                        .foregroundStyle(Theme.muted)
                }
                Spacer(minLength: 8)
                Text("等你批准")
                    .font(Theme.font(12, weight: .medium))
                    .foregroundStyle(Theme.brandInk)
                Image(systemName: "chevron.right")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(Theme.muted)
            }
            .padding(14)
            .frame(maxWidth: .infinity, alignment: .leading)
            .cardStyle(radius: IOSToneRadius.lg)
            .contentShape(RoundedRectangle(cornerRadius: IOSToneRadius.lg, style: .continuous))
        }
        .iosTonePress(.row)
        .accessibilityLabel("\(plan.title)，等你批准，点按查看")
    }
}

private struct UnreadDivider: View {
    var body: some View {
        HStack(spacing: 10) {
            Rectangle().fill(Theme.hairline).frame(height: 0.5)
            Text("以下为未读消息")
                .font(Theme.font(12, weight: .medium))
                .foregroundStyle(Theme.muted)
            Rectangle().fill(Theme.hairline).frame(height: 0.5)
        }
        .padding(.top, 16).padding(.bottom, 4)
        .accessibilityLabel("以下为未读消息")
    }
}

private struct OptionalFloatingCapsule: ViewModifier {
    let floating: Bool
    @ViewBuilder func body(content: Content) -> some View {
        if floating {
            content.iosToneFloatingSurface(Capsule())
        } else {
            content
                .background(Theme.primary, in: Capsule())
                .shadow(color: Theme.shadowInk.opacity(0.16), radius: 10, y: 4)
        }
    }
}

private extension String {
    /// Self, or nil when blank.
    var nonEmpty: String? { trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : self }
}
