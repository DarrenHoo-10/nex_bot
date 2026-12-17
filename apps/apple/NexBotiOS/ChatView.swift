import SwiftUI
import NexClientKit

struct ChatView: View {
    let workspace: WorkspaceStore
    let botID: String
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.horizontalSizeClass) private var sizeClass
    @Environment(Navigation.self) private var nav
    @State private var errorText: String?
    @State private var quote: QuoteDraft?
    @State private var modelChooserOpen = false
    @State private var modelForm = ModelForm(config: nil)
    @State private var composerMenu: ComposerMenu?
    @State private var showMemory = false
    @State private var switchingAssistant = false
    @State private var atBottom = true
    @State private var unseenCount = 0
    @State private var lastObservedSeq = 0
    @State private var knownMemories: [String: String]?
    @State private var memoryNotice: String?
    @State private var jobSheet: JobSheetItem?
    /// iPad: the file open beside the chat, as on Web; iPhone pushes the file page.
    @State private var reader: ChatFileTarget?
    @State private var openTopicID: String?
    @State private var messageSelection: Set<String>?
    @State private var actionMessageID: String?
    @State private var imagePreview: ImagePreview?
    @State private var computerPreviewTarget: ComputerPreviewSessionTarget?
    #if DEBUG
    @State private var debugComputerPill = false
    #endif
    @State private var dismissedPromptIDs: Set<String> = []
    @State private var sheetError: String?
    private let bottomID = "bottom"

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

    private var isPhone: Bool { sizeClass != .regular }

    /// The search hit being viewed; the window around it replaces the latest messages.
    private var focusedID: String? { conversation.focusedMessageID }
    /// Changes when a search-result view finishes loading, so the target is scrolled to once per opening and not on each poll.
    private var focusKey: String { "\(focusedID ?? "")|\(conversation.isLoaded)" }
    /// Changes when a conversation finishes loading or resolves a fresh earliest-unread anchor.
    private var unreadKey: String { "\(botID)|\(conversation.isLoaded)|\(conversation.unreadJumpRevision)" }

    private var conversation: ConversationStore { workspace.conversation(for: botID) }
    private var bot: Bot? { workspace.bot(botID) }
    private var isMainChatActive: Bool { scenePhase == .active && openTopicID == nil }
    private var approvals: [Approval] { workspace.approvals.filter { $0.botID == botID && !$0.isPlanProposal } }
    private var botPlans: [NexBotPlan] { workspace.state?.plans(botID: botID) ?? [] }
    private var livePlans: [NexBotPlan] {
        var list = botPlans.filter(\.isLive)
        let covered = Set(list.compactMap(\.approvalID))
        for approval in workspace.approvals where approval.botID == botID && approval.isPlanProposal && !covered.contains(approval.id) {
            if let fallback = NexBotPlan.fromApproval(approval) { list.append(fallback) }
        }
        return list
    }
    private var livePlansKey: String {
        livePlans.map { "\($0.id):\($0.status.rawValue):\($0.doneCount):\($0.currentStepNumber)" }.joined(separator: ",")
    }
    private var pendingPrompts: [PendingPrompt] {
        livePlans.filter { $0.status == .waiting }.map { .plan($0.id) } + approvals.map { .approval($0.id) }
    }
    private var pendingPromptIDs: [String] { pendingPrompts.map(\.id) }
    private var activeSheetPrompt: PendingPrompt? {
        guard isPhone, openTopicID == nil, messageSelection == nil,
              !showMemory, jobSheet == nil, imagePreview == nil,
              computerPreviewTarget == nil, !switchingAssistant else { return nil }
        return pendingPrompts.first { !dismissedPromptIDs.contains($0.id) }
    }
    private var activeSheetPromptBinding: Binding<PendingPrompt?> {
        Binding(
            get: { activeSheetPrompt },
            set: { next in
                if next == nil, activeSheetPrompt != nil {
                    dismissedPromptIDs.formUnion(pendingPromptIDs)
                }
            }
        )
    }
    private var tasks: [AgentTask] {
        let excluded = conversation.topicActiveTaskIDs
        return (workspace.state?.unfinishedTasks(botID: botID) ?? []).filter { !excluded.contains($0.id) }
    }
    private var processing: Bool {
        workspace.connection == .connected && conversation.streaming.isEmpty && approvals.isEmpty && livePlans.isEmpty
            && (conversation.isSending || tasks.contains { ["queued", "running", "cancelling"].contains($0.status) })
    }
    private var hasModel: Bool { workspace.state?.config != nil }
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
            .sheet(item: $jobSheet) {
                JobDetailView(workspace: workspace, jobID: $0.id)
                    .presentationDetents([.medium, .large])
                    .presentationDragIndicator(.visible)
                    .presentationCornerRadius(IOSToneRadius.xl)
            }
            .fullScreenCover(item: $imagePreview) { preview in NativeImageViewer(preview: preview) }
            .onAppear {
                workspace.select(botID)
                conv.isActive = isMainChatActive
                if knownMemories == nil && workspace.state != nil { knownMemories = memorySignature }
            }
            .onDisappear {
                conv.isActive = false
                // Only clear selection when actually popping out of this chat on compact width, not in iPad split mode or when pushing AgentDetailView.
                if sizeClass != .regular && workspace.selectedBotID == botID && !nav.path.contains(.chat(botID)) && !nav.path.contains(.agentDetail(botID)) {
                    workspace.select(nil)
                }
            }
            .onChange(of: isMainChatActive) { conv.isActive = isMainChatActive }
            .onChange(of: conv.messages.last?.seq) { Task { await conv.markReadIfNeeded() } }
            .onChange(of: memorySignature) { _, signature in
                guard workspace.state != nil else { return }
                if let known = knownMemories,
                   let changed = workspace.state?.memories(botID: botID).first(where: { known[$0.id] != signature[$0.id] }) {
                    memoryNotice = "已更新记忆：\(changed.title)"
                }
                knownMemories = signature
            }
            .debugCommand { command, arg in
                switch command {
                case "quote": if let m = conv.messages.last(where: { ["assistant", "user", "peer"].contains($0.role) && !$0.content.isEmpty }) {
                    quote = QuoteDraft(author: m.role == "user" ? "我" : (bot?.name ?? "Agent"), text: m.content)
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

    private func chatShell(_ conv: ConversationStore) -> some View {
        Group {
            if let topicID = openTopicID {
                FinanceTopicsView(
                    workspace: workspace,
                    botID: botID,
                    conversationID: topicID,
                    embeddedInChat: true,
                    onBackToChat: { openTopicID = nil }
                )
                .id(topicID)
            } else {
                // Docked like Web and the NexAgent session: the list ends above the composer and the canvas fills
                // from the composer to the bottom edge. As a transparent safe-area inset, messages scrolled under it
                // and showed around the card and below it.
                HStack(spacing: 0) {
                    VStack(spacing: 0) {
                        transcriptReader(conv)
                            .frame(maxHeight: .infinity)
                            .safeAreaInset(edge: .top, spacing: 0) { topInsetBar }
                        bottomInsetBar(conv)
                            .background(Theme.canvas.ignoresSafeArea(edges: .bottom))
                    }
                    .chatFileLinks { openFileTarget($0) }
                    if sizeClass == .regular, let reader {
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
        .onChange(of: sizeClass) { _, size in
            // an iPhone-width window shows the open file as its own page
            if size != .regular, let open = reader {
                reader = nil
                nav.push(.file(bot: botID, target: open))
            }
        }
        .background(Theme.canvas.ignoresSafeArea())
        .navigationBarTitleDisplayMode(.inline)
        .toolbarRole(.editor)
        .toolbarBackground(Theme.canvas, for: .navigationBar)
        .toolbarBackground(.visible, for: .navigationBar)
        .sheet(item: activeSheetPromptBinding) { prompt in
            pendingPromptSheet(prompt)
        }
        .onChange(of: pendingPromptIDs) { _, ids in
            dismissedPromptIDs.formIntersection(ids)
        }
        .onChange(of: activeSheetPrompt) { _, _ in
            sheetError = nil
        }
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                let hasOpenJobs = !(workspace.state?.openJobs(botID: botID).isEmpty ?? true)
                Button { nav.openAgentDetail(botID) } label: {
                    Image(systemName: "sidebar.right")
                        .font(.system(size: 16, weight: .medium))
                        .foregroundStyle(Theme.foreground)
                        .frame(width: 34, height: 34)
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
                .iosTonePress(.icon)
                .accessibilityLabel("助手详情")
            }
            ToolbarItem(placement: .principal) { titleView }
        }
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
                    ApprovalCard(approval: approval, botName: bot?.name ?? "", jobTitle: jobTitle, embeddedInSheet: true) { allow, remember in
                        await decide(approval, allow: allow, remember: remember, inSheet: true)
                    }
                }
            }
        }
    }

    private var topInsetBar: some View {
        VStack(spacing: 0) {
            if let notice = workspace.notice { NoticeBanner(text: notice) }
            if workspace.state != nil && !hasModel { noModelBanner }
            if let title = memoryNotice { memoryPill(title) }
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
                            ApprovalCard(approval: approval, botName: bot?.name ?? "", jobTitle: jobTitle) { allow, remember in
                                await decide(approval, allow: allow, remember: remember, inSheet: false)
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
            } else {
                ComposerView(workspace: workspace, botID: botID, conversation: conv, botName: bot?.name ?? "Agent", quote: $quote, menu: $composerMenu)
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
        .onChange(of: botID) { messageSelection = nil; actionMessageID = nil; dismissedPromptIDs = []; sheetError = nil; computerPreviewTarget = nil }
        .onChange(of: workspace.state == nil) { _, isNil in if isNil { computerPreviewTarget = nil } }
        .onChange(of: openTopicID) { messageSelection = nil; actionMessageID = nil }
        .onChange(of: messageSelection != nil) { actionMessageID = nil }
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
                    .foregroundStyle(Theme.onInk)
                    .padding(.horizontal, 12)
                    .frame(height: 30)
                    .background(Theme.ink, in: RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous))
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
                    if let nextSeq {
                        if lastObservedSeq > 0 && nextSeq > lastObservedSeq && !atBottom && focusedID == nil {
                            let added = conv.messages.filter { $0.seq > lastObservedSeq && !$0.isFromUser }.count
                            if added > 0 { unseenCount += added }
                        }
                        lastObservedSeq = max(lastObservedSeq, nextSeq)
                    }
                    if focusedID == nil && atBottom { proxy.scrollTo(bottomID, anchor: .bottom) }
                }
                .onChange(of: conv.optimisticMessages.count) { if focusedID == nil && atBottom { proxy.scrollTo(bottomID, anchor: .bottom) } }
                .onChange(of: conv.streaming) { if focusedID == nil && atBottom { proxy.scrollTo(bottomID, anchor: .bottom) } }
                .onChange(of: bottomBarKey) { if focusedID == nil && atBottom { proxy.scrollTo(bottomID, anchor: .bottom) } }
                .onChange(of: livePlansKey) { if focusedID == nil && atBottom { proxy.scrollTo(bottomID, anchor: .bottom) } }
                .onChange(of: processing) { if focusedID == nil && atBottom { proxy.scrollTo(bottomID, anchor: .bottom) } }
                .onChange(of: conv.sendRevision) {
                    actionMessageID = nil
                    atBottom = true; unseenCount = 0; proxy.scrollTo(bottomID, anchor: .bottom)
                }
                .task(id: unreadKey) { await applyUnreadScroll(conv, proxy: proxy) }
                .task(id: focusKey) { await scrollToFocused(proxy) }
                .debugCommand { command, arg in
                    switch command {
                    case "scroll": if arg == "top", let first = conv.messages.first { proxy.scrollTo(conv.hasOlder ? "older" : "msg:\(first.id)", anchor: .top) } else { scrollToBottom(proxy) }
                    case "loadolder": Task { await loadOlder(conv, proxy) }
                    case "latest": workspace.showLatest(botID: botID)
                    default: break
                    }
                }
        }
    }

    private func transcriptScroll(_ conv: ConversationStore, proxy: ScrollViewProxy) -> some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 0) {
                transcriptHeader(conv, proxy: proxy)
                transcriptRows(conv)
                optimisticRows(conv)
                if conv.isLoaded && conv.timelineIsEmpty && conv.optimisticMessages.isEmpty && conv.streaming.isEmpty && livePlans.isEmpty && !processing { welcome }
                ForEach(conv.streaming, id: \.taskId) { part in
                    StreamingRow(text: part.text, replyingTo: replyingTo(taskID: part.taskId), workspace: workspace, bot: bot, showStatus: !livePlans.contains(where: { $0.taskID == part.taskId })).padding(.top, 14)
                }
                ForEach(livePlans) { plan in
                    if isPhone && plan.status == .waiting {
                        IOSWaitingPlanSummary(plan: plan) {
                            sheetError = nil
                            dismissedPromptIDs.remove(PendingPrompt.plan(plan.id).id)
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
                    ThinkingIndicator(name: bot?.name ?? "Agent", phrase: tasks.first?.phrase ?? "正在发送…", workspace: workspace, bot: bot).padding(.top, 14)
                }
                Color.clear.frame(height: 1).id(bottomID)
                    .onAppear { atBottom = true; unseenCount = 0 }
                    .onDisappear { atBottom = false }
            }
            .padding(.horizontal, 12).padding(.top, 4).padding(.bottom, 16)
        }
        .scrollDismissesKeyboard(.interactively)
        .defaultScrollAnchor(.bottom)
        .onTapGesture { actionMessageID = nil }
        .onChange(of: actionMessageID) {
            if actionMessageID != nil && atBottom && focusedID == nil { proxy.scrollTo(bottomID, anchor: .bottom) }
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
            .buttonStyle(.plain)
        } else if conv.hasOlder {
            Button { Task { await loadOlder(conv, proxy) } } label: {
                HStack(spacing: 6) {
                    if conv.isLoadingOlder { ProgressView().controlSize(.small) }
                    Text("加载更早的消息").font(.footnote.weight(.medium))
                }
                .foregroundStyle(Theme.muted).frame(maxWidth: .infinity).padding(.vertical, 6)
            }
            .buttonStyle(.plain).disabled(conv.isLoadingOlder).id("older")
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
            var result: [String: NexBotPlan] = [:]
            var placed: Set<String> = []
            for item in items {
                if case .message(let m) = item, m.role == "assistant", let taskID = m.taskID,
                   let plan = endedByTaskID[taskID], !placed.contains(taskID) {
                    placed.insert(taskID)
                    result[m.id] = plan
                }
            }
            return result
        }()
        ForEach(Array(items.enumerated()), id: \.element.id) { index, item in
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
            timelineRow(item, previous: previous, next: next, conv: conv, endedPlan: endedPlan)
        }
    }

    @ViewBuilder
    private func timelineRow(_ item: ChatTimelineItem, previous: ChatTimelineItem?, next: ChatTimelineItem?, conv: ConversationStore, endedPlan: NexBotPlan?) -> some View {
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
                guard message.isJobReport, let jobID = message.jobID else { return false }
                return conv.messages.contains { $0.seq > message.seq && $0.isFromUser && $0.jobID == jobID }
            }()
            let askAnswer = nextUserAnswer(after: message, in: conv.messages, optimistic: conv.optimisticMessages)
            VStack(alignment: .leading, spacing: 0) {
                if focusedID == nil && message.id == conv.unreadAnchorID {
                    UnreadDivider()
                }
                if let endedPlan {
                    NexBotPlanCard(plan: endedPlan)
                        .padding(.leading, 34).padding(.trailing, 28).padding(.top, 14)
                }
                MessageRow(message: message, workspace: workspace, botName: bot?.name ?? "Agent", actionMessageID: $actionMessageID, bot: bot,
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
                           onConnectAsk: { nav.openSettings(for: $0) },
                           onQuote: { author, text in quote = QuoteDraft(author: author, text: text) },
                           onOpenStep: { step in Task { await openStep(step) } },
                           onOpenFile: { path in openFile(path) },
                           onOpenPeer: { nav.openChat($0) },
                           onOpenJob: { jobSheet = JobSheetItem(id: $0) },
                           onReplyJob: { job in quote = nil; conv.replyJob = JobReplyTarget(id: job.id, title: job.title) })
                    .overlay {
                        if message.id == focusedID {
                            RoundedRectangle(cornerRadius: IOSToneRadius.lg, style: .continuous).strokeBorder(Theme.brand, lineWidth: 2)
                                .padding(-6).allowsHitTesting(false)
                        }
                    }
                    .chatSelectable(message.id, selection: $messageSelection)
                    .padding(.top, MessageGrouping.joins(previousMsg, message) ? 4 : 14)
            }
            .id(item.id)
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
                    openTopicID = topic.id
                }
                .padding(.top, 14)
            }
            .id(item.id)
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
        if (!atBottom && !conv.timelineIsEmpty) || focusedID != nil {
            let showBadge = focusedID == nil && unseenCount > 0
            Button {
                if focusedID != nil { workspace.showLatest(botID: botID) }
                else { scrollToBottom(proxy) }
            } label: {
                HStack(spacing: 5) {
                    Image(systemName: "arrow.down").font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(showBadge ? Theme.onInk : Theme.foreground)
                    Text(focusedID != nil ? "返回最新消息" : (showBadge ? "\(unseenCount) 条新消息" : "回到底部"))
                        .font(Theme.font(12.5, weight: showBadge ? .semibold : .medium).monospacedDigit())
                        .foregroundStyle(showBadge ? Theme.onInk : Theme.foreground)
                }
                .padding(.horizontal, 12).frame(height: 34)
                .modifier(OptionalFloatingCapsule(floating: !showBadge))
            }
            .iosTonePress(.button)
            .accessibilityLabel(focusedID != nil ? "返回最新消息" : (showBadge ? "\(unseenCount) 条新消息" : "回到底部"))
            .padding(.trailing, 14).padding(.bottom, 10)
            .transition(reduceMotion ? .opacity : .opacity.combined(with: .scale(scale: 0.94)))
        }
    }

    private func applyUnreadScroll(_ conv: ConversationStore, proxy: ScrollViewProxy) async {
        guard conv.isLoaded, focusedID == nil else { return }
        lastObservedSeq = conv.messages.last?.seq ?? 0
        unseenCount = 0
        if let unreadID = conv.unreadAnchorID, conv.messages.contains(where: { $0.id == unreadID }) {
            atBottom = false
            await Task.yield()
            guard !Task.isCancelled else { return }
            proxy.scrollTo("msg:\(unreadID)", anchor: .top)
        } else if let unreadTopicID = conv.unreadTopicAnchorID, conv.topics.contains(where: { $0.id == unreadTopicID }) {
            atBottom = false
            await Task.yield()
            guard !Task.isCancelled else { return }
            proxy.scrollTo("topic:\(unreadTopicID)", anchor: .top)
        } else {
            atBottom = true
            await Task.yield()
            guard !Task.isCancelled, atBottom else { return }
            proxy.scrollTo(bottomID, anchor: .bottom)
        }
    }

    /// Centers the searched message. Row heights are estimated until laid out, so the jump is repeated once they are known.
    private func scrollToFocused(_ proxy: ScrollViewProxy) async {
        guard let id = focusedID, conversation.isLoaded else { return }
        for delay in [50, 300] {
            try? await Task.sleep(for: .milliseconds(delay))
            guard !Task.isCancelled, conversation.messages.contains(where: { $0.id == id }) else { return }
            proxy.scrollTo("msg:\(id)", anchor: .center)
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
        .iosTonePress(.button)
        .accessibilityLabel("\(bot?.name ?? "Agent")，切换助手")
        .popover(isPresented: $switchingAssistant, arrowEdge: .top) {
            AssistantSwitcher(workspace: workspace, selectedID: botID) { id in
                switchingAssistant = false
                if id != botID { nav.openChat(id) }
            }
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

    private var noModelBanner: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 8) {
                Image(systemName: "exclamationmark.circle").foregroundStyle(Theme.approval)
                Text(ToolLabels.noModelBanner).font(.footnote).lineLimit(2)
                Spacer(minLength: 4)
                Button("选择模型") { modelChooserOpen.toggle() }.buttonStyle(PillButtonStyle(primary: true))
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

    private func memoryPill(_ title: String) -> some View {
        Button { memoryNotice = nil } label: {
            Label(title, systemImage: "sparkles").font(.footnote.weight(.medium)).lineLimit(1)
                .padding(.horizontal, 12).padding(.vertical, 6)
                .iosToneFloatingSurface(Capsule())
        }
        .iosTonePress(.button).foregroundStyle(Theme.brandInk)
        .accessibilityHint("点按关闭")
        .frame(maxWidth: .infinity).padding(.vertical, 6)
    }

    // MARK: Transcript parts

    private var welcome: some View {
        VStack(spacing: 10) {
            if let bot { workspace.avatar(of: bot, size: 88, animated: true) }
            Text("长期陪伴，随时开始").font(.caption2.weight(.semibold)).foregroundStyle(Theme.muted)
                .padding(.horizontal, 10).padding(.vertical, 3).background(Theme.secondary, in: Capsule())
            Text(bot?.name ?? "").font(.title3.weight(.semibold))
            Text(bot?.instructions.nonEmpty ?? "我是你的专属智能同伴。你可以直接向我提问、安排定时任务，或输入 @ 让我与团队其他成员协作。")
                .font(.subheadline).foregroundStyle(Theme.muted).multilineTextAlignment(.center)
            Text("直接发消息，让我帮你安排任务。").font(.footnote).foregroundStyle(Theme.muted)
            FlowLayout(spacing: 8) {
                Chip(title: "添加长期记忆", icon: "sparkles") { showMemory = true }
                if let peer = firstPeer {
                    Chip(title: "让 \(peer.name) 协作", icon: "person.2") { conversation.draft = "@\(peer.name) " }
                }
            }
            .frame(maxWidth: .infinity)
        }
        .frame(maxWidth: .infinity).padding(.vertical, 28).padding(.horizontal, 12)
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
        return workspace.bot(d.senderBotID)?.name ?? "同伴 Agent"
    }

    // MARK: Actions

    private func scrollToBottom(_ proxy: ScrollViewProxy) {
        atBottom = true
        unseenCount = 0
        if reduceMotion {
            proxy.scrollTo(bottomID, anchor: .bottom)
        } else {
            withAnimation(IOSToneMotion.standard) { proxy.scrollTo(bottomID, anchor: .bottom) }
        }
    }

    private func loadOlder(_ conv: ConversationStore, _ proxy: ScrollViewProxy) async {
        let anchor = conv.messages.first.map { "msg:\($0.id)" }
        await conv.loadOlder()
        if let anchor { proxy.scrollTo(anchor, anchor: .top) }
    }

    private func decide(_ approval: Approval, allow: Bool, remember: Bool = false, inSheet: Bool) async {
        do {
            try await workspace.decide(approval, allow: allow, remember: remember)
            if inSheet { sheetError = nil }
        } catch {
            let text = message(of: error)
            if inSheet { sheetError = text } else { errorText = text }
        }
    }

    private func openFile(_ path: String) {
        openFileTarget(.path(CliFileRefs.parse(path, loose: true) ?? CliFileRef(path: path)))
    }

    private func openFileTarget(_ target: ChatFileTarget) {
        if sizeClass == .regular { reader = target } else { nav.push(.file(bot: botID, target: target)) }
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
                .background(Theme.brand, in: Capsule())
                .shadow(color: Theme.shadowInk.opacity(0.16), radius: 10, y: 4)
        }
    }
}

private extension String {
    /// Self, or nil when blank.
    var nonEmpty: String? { trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : self }
}
