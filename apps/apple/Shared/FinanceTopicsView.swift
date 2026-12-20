import SwiftUI
import NexClientKit
#if os(macOS)
import AppKit
#else
import UIKit
import QuickLook
#endif

/// Inline Feishu / private topic card rendered chronologically inside a chat transcript,
/// matching Windows/Web `TopicBubble` (`src/personal/FinanceTopics.tsx`).
struct InlineTopicBubble: View {
    let topic: FinanceTopic
    var fontSize: CGFloat = 14
    var highlighted = false
    let onOpen: () -> Void
    @Environment(\.colorScheme) private var scheme

    private var previewText: String {
        guard let last = topic.messages.last(where: { $0.role == "assistant" }) else { return "" }
        let raw = AttachmentLink.preview(last.content)
        return raw.replacingOccurrences(of: #"\s+"#, with: " ", options: .regularExpression)
            .trimmingCharacters(in: .whitespacesAndNewlines)
    }

    var body: some View {
        HStack {
            Spacer(minLength: 56)
            Button(action: onOpen) {
                VStack(alignment: .leading, spacing: 5) {
                    Text(topic.title)
                        .font(Theme.font(fontSize, weight: .semibold))
                        .foregroundStyle(Theme.onUserBubble)
                        .multilineTextAlignment(.leading)
                    if !previewText.isEmpty {
                        Text(previewText)
                            .font(Theme.font(max(12, fontSize - 1)))
                            .foregroundStyle(Theme.onUserBubble.opacity(0.84))
                            .lineLimit(1)
                            .truncationMode(.tail)
                    }
                    HStack(spacing: 6) {
                        Text("\(topic.sourceLabel) · \(topic.replyCount) 条消息")
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.onUserBubble.opacity(0.84))
                            .lineLimit(1)
                        if topic.unread > 0 {
                            Text("\(topic.unread) 未读")
                                .font(Theme.font(11, weight: .semibold))
                                .monospacedDigit()
                                .foregroundStyle(Theme.onUserBubble)
                                .padding(.horizontal, 7).padding(.vertical, 1.5)
                                .background(Theme.onUserBubble.opacity(0.18), in: Capsule())
                        }
                        if topic.activeTask != nil {
                            ProgressView().controlSize(.mini).tint(Theme.onUserBubble)
                        }
                        Spacer(minLength: 4)
                        Image(systemName: "chevron.right")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(Theme.onUserBubble.opacity(0.78))
                    }
                }
                .padding(.horizontal, 16).padding(.vertical, 10)
                #if os(macOS)
                .frame(maxWidth: 460, alignment: .leading)
                #else
                .frame(maxWidth: .infinity, alignment: .leading)
                #endif
                .background(Theme.userBubble, in: Bubble.user)
                .overlay {
                    if highlighted {
                        Bubble.user.strokeBorder(Theme.onUserBubble.opacity(0.55), lineWidth: 1.5)
                            .allowsHitTesting(false)
                    }
                }
                .contentShape(Bubble.user)
            }
            .buttonStyle(.plain)
            .accessibilityLabel("\(topic.title)，\(topic.sourceLabel)，\(topic.replyCount) 条消息\(topic.unread > 0 ? "，\(topic.unread) 条未读" : "")")
        }
        .frame(maxWidth: .infinity, alignment: .trailing)
    }
}

/// Both Apple apps address the same Core topic; a late feed never replaces a different open topic.
/// Mirrors `src/personal/FinanceTopics.tsx` & `AgentDesktop.tsx` topic mode: isolates the opened topic,
/// supports GFM Markdown/charts/HTML previews/images/attachments/tool steps, pending-edit banner and glass composer.
struct FinanceTopicsView: View {
    let workspace: WorkspaceStore
    let botID: String
    let conversationID: String?
    let focusedMessageID: String?
    let embeddedInChat: Bool
    let onOpenDetail: (() -> Void)?
    let onClose: (() -> Void)?
    let onBackToChat: (() -> Void)?
    let onSelectTopic: ((String) -> Void)?

    init(
        workspace: WorkspaceStore,
        botID: String,
        conversationID: String? = nil,
        focusedMessageID: String? = nil,
        embeddedInChat: Bool = false,
        onOpenDetail: (() -> Void)? = nil,
        onClose: (() -> Void)? = nil,
        onBackToChat: (() -> Void)? = nil,
        onSelectTopic: ((String) -> Void)? = nil
    ) {
        self.workspace = workspace
        self.botID = botID
        self.conversationID = conversationID
        self.focusedMessageID = focusedMessageID
        self.embeddedInChat = embeddedInChat
        self.onOpenDetail = onOpenDetail
        self.onClose = onClose
        self.onBackToChat = onBackToChat
        self.onSelectTopic = onSelectTopic
        _selected = State(initialValue: conversationID)
        _pendingTopicScroll = State(initialValue: conversationID != nil)
    }

    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.colorScheme) private var scheme
    @State private var topics: [FinanceTopic] = []
    @State private var selected: String?
    @State private var messages: [AgentMessage] = []
    @State private var messageSelection: Set<String>?
    @State private var hasOlder = false
    private var streaming: String { workspace.topicLiveReplies.map(\.text).joined(separator: "\n") }
    @StateObject private var dictation = DictationController()
    @FocusState private var composerFocused: Bool
    private var dictating: Bool { dictation.isActive }
    @State private var sending = false
    private var pending: TopicInput? { workspace.pendingTopicInput(botID: botID, topicID: selected) }
    private var switchBlocked: Bool { sending || workspace.isTopicSending(botID: botID) }
    @State private var errorText: String?
    @State private var generation = 0
    @State private var readSeq: [String: Int] = [:]
    @State private var taskRows: [AgentTask] = []
    @State private var modelOpen = false
    private var editingMessageID: String? { workspace.editingTopicMessageID(botID: botID, topicID: selected) }
    @State private var taskRetryIDs: [String: String] = [:]
    @State private var unreadTopicAnchor: String?
    @State private var didAutoScrollTopics = false
    @State private var pendingTopicReadSeq: Int?
    @State private var unreadMessageAnchor: String?
    @State private var pendingTopicScroll = false
    @State private var videoPreview: ChatVideoPreview?
    @State private var computerPreviewTarget: TopicComputerPreviewTarget?
    @State private var topicScrollRevision = 0
    @State private var scrolledFocusedID: String?
    @State private var atBottom = true
    #if os(iOS)
    @State private var previewFile: TopicPreviewFile?
    @State private var keyboardDismissBridge = IOSKeyboardDismissBridge()
    @Environment(Navigation.self) private var phoneNavigation: Navigation?

    private var standaloneNavigation: Navigation? {
        guard !embeddedInChat, onClose == nil, let phoneNavigation, !phoneNavigation.regularWidth else { return nil }
        return phoneNavigation
    }
    #endif

    private var bot: Bot? { workspace.bot(botID) }
    private var current: FinanceTopic? {
        topics.first { $0.id == selected }
            ?? selected.flatMap { id in workspace.conversation(for: botID).topics.first { $0.id == id } }
    }
    private var visibleTopics: [FinanceTopic] {
        topics.filter { !$0.isExternalGroup }
    }
    private var activeExternalGroup: ExternalGroupChat? {
        guard let current, current.isExternalGroup else { return nil }
        let convTopics = workspace.conversation(for: botID).topics
        let source = convTopics.contains(where: { $0.id == current.id }) ? convTopics : topics
        return FinanceTopic.groupExternalTopics(source).first { group in
            group.topics.contains { $0.id == current.id }
        }
    }
    private var activeTopicComputerTask: AgentTask? {
        guard let topicID = selected else { return nil }
        return workspace.state?.activeComputerTask(botID: botID, conversationID: topicID)
    }
    private var draft: Binding<String> {
        let topicKey = selected
        return Binding(
            get: { workspace.topicDraft(botID: botID, topicID: topicKey) },
            set: { workspace.setTopicDraft($0, botID: botID, topicID: topicKey) }
        )
    }
    private var canSend: Bool {
        !dictating && !sending && (pending != nil || !draft.wrappedValue.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
    }

    var body: some View {
        VStack(spacing: 0) {
            if embeddedInChat {
                embeddedContextBar
            } else if showsTopicHeader {
                topHeader
                Divider().overlay(Theme.border)
            }
            if workspace.connection != .connected && topics.isEmpty && messages.isEmpty {
                VStack(spacing: 10) {
                    Spacer()
                    ProgressView("正在重新同步…")
                    Spacer()
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                #if os(iOS)
                .contentShape(Rectangle())
                .iosDismissKeyboardOnTapAndSwipeDown(
                    bridge: keyboardDismissBridge,
                    enabled: previewFile == nil && messageSelection == nil
                ) {
                    composerFocused = false
                }
                #endif
            } else {
                ScrollViewReader { proxy in
                    let topicContent = LazyVStack(alignment: .leading, spacing: 12) {
                        if let current {
                            // Isolate opened topic: only render this topic's thread (matching Web).
                            openTopicThread(current)
                        } else if conversationID != nil {
                            HStack { Spacer(); ProgressView(); Spacer() }.padding(.vertical, 32)
                        } else {
                            ForEach(visibleTopics) { topic in
                                topicSummaryCard(topic).id(topic.id)
                            }
                            if visibleTopics.isEmpty {
                                VStack(spacing: 8) {
                                    if let bot {
                                        AgentAvatar(appearance: AgentAppearance.of(bot, in: workspace.bots), size: 64)
                                    }
                                    Text("新建一段话题").font(.headline)
                                    Text("输入消息开始一个新的私人话题。").font(.caption).foregroundStyle(Theme.muted)
                                }
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 48)
                            }
                        }
                        Color.clear.frame(height: 1).id("topic-bottom")
                            .onAppear { atBottom = true }
                            .onDisappear { atBottom = false }
                    }
                    .frame(maxWidth: Theme.readingWidth)
                    .padding(.horizontal, 14).padding(.vertical, 14)

                    Group {
                        #if os(iOS)
                        GeometryReader { area in
                            ScrollView {
                                topicContent
                                    .frame(maxWidth: .infinity, minHeight: area.size.height, alignment: selected != nil ? .bottom : .top)
                                    .contentShape(Rectangle())
                            }
                            .defaultScrollAnchor(.bottom)
                            .scrollDismissesKeyboard(.interactively)
                            .iosDismissKeyboardOnTapAndSwipeDown(
                                bridge: keyboardDismissBridge,
                                enabled: previewFile == nil && messageSelection == nil
                            ) {
                                composerFocused = false
                            }
                        }
                        #else
                        ScrollView {
                            topicContent
                                .frame(maxWidth: .infinity)
                        }
                        .defaultScrollAnchor(.bottom)
                        #endif
                    }
                    .overlay(alignment: .bottomTrailing) {
                        if selected != nil && !atBottom && !messages.isEmpty {
                            Button {
                                atBottom = true
                                withAnimation(.easeOut(duration: 0.2)) { proxy.scrollTo("topic-bottom", anchor: .bottom) }
                            } label: {
                                HStack(spacing: 5) {
                                    Image(systemName: "arrow.down").font(.system(size: 12.5, weight: .semibold))
                                        .foregroundStyle(Theme.brand)
                                    Text("回到底部").font(Theme.font(12.5, weight: .medium))
                                        .foregroundStyle(Theme.foreground)
                                }
                                .padding(.horizontal, 12).frame(height: 34)
                                .glass(Capsule(), strong: true, lift: .card)
                            }
                            .buttonStyle(.plain).accessibilityLabel("回到底部")
                            .padding(.trailing, 14).padding(.bottom, 10)
                        }
                    }
                    .modifier(ChatTextSelection(scope: selected ?? botID, selectingMessages: messageSelection != nil,
                                                canQuote: !sending && pending == nil) { id, text in
                        guard let message = messages.first(where: { $0.id == id }) else { return }
                        let quote = QuoteDraft(author: senderLabel(message, bot: bot, workspace: workspace), text: text, isSelection: true)
                        draft.wrappedValue = quote.prefix + draft.wrappedValue
                        composerFocused = true
                    })
                    .onChange(of: unreadTopicAnchor) { _, target in
                        guard selected == nil, let target else { return }
                        DispatchQueue.main.async { proxy.scrollTo(target, anchor: .top) }
                    }
                    .task(id: "\(selected ?? "")|\(topicScrollRevision)") {
                        guard selected != nil, topicScrollRevision > 0, focusedMessageID == nil else { return }
                        if let target = unreadMessageAnchor, messages.contains(where: { $0.id == target }) {
                            atBottom = false
                            await Task.yield()
                            guard !Task.isCancelled else { return }
                            proxy.scrollTo(target, anchor: .top)
                        } else if !messages.isEmpty {
                            atBottom = true
                            await Task.yield()
                            guard !Task.isCancelled, atBottom else { return }
                            proxy.scrollTo("topic-bottom", anchor: .bottom)
                        }
                    }
                    .onChange(of: messages.count) { _, _ in
                        if let focus = focusedMessageID, scrolledFocusedID != focus, messages.contains(where: { $0.id == focus }) {
                            scrolledFocusedID = focus
                            atBottom = false
                            DispatchQueue.main.async { proxy.scrollTo(focus, anchor: .center) }
                        } else if atBottom && selected != nil {
                            proxy.scrollTo("topic-bottom", anchor: .bottom)
                        }
                    }
                    .onChange(of: streaming) { _, next in
                        if !next.isEmpty && atBottom && selected != nil && focusedMessageID == nil {
                            proxy.scrollTo("topic-bottom", anchor: .bottom)
                        }
                    }
                }

                if let errorText {
                    Label(errorText, systemImage: "exclamationmark.triangle.fill")
                        .font(.caption)
                        .foregroundStyle(Theme.danger)
                        .textSelection(.enabled)
                        .frame(maxWidth: Theme.readingWidth, alignment: .leading)
                        .padding(.horizontal, 16).padding(.bottom, 4)
                }

                if messageSelection != nil {
                    ChatSelectionBar(workspace: workspace, botID: botID, selection: $messageSelection) { ids in
                        messages.removeAll { ids.contains($0.id) }
                    }
                } else if onClose == nil || current != nil {
                    composerDock
                        #if os(iOS)
                        .iosKeyboardDismissScope(bridge: keyboardDismissBridge)
                        #endif
                }
            }
        }
        .background(Theme.background)
        .environment(\.openURL, OpenURLAction { url in
            if let link = ChatLinks.attachment(from: url) {
                Task { await downloadAttachment(link) }
                return .handled
            }
            guard Markdown.isOpenable(url) else { return .discarded }
            #if os(macOS)
            NSWorkspace.shared.open(url)
            return .handled
            #else
            return .systemAction
            #endif
        })
        .task(id: workspace.sync) { await reload() }
        .task(id: selected) { workspace.watchTopic(botID: botID, conversationID: selected); await loadSelected() }
        .onChange(of: selected) {
            messageSelection = nil
            computerPreviewTarget = nil
        }
        .onChange(of: botID) {
            computerPreviewTarget = nil
        }
        .onChange(of: workspace.pendingGeneration ?? workspace.sync) { previous, next in
            guard let previous else { return }
            guard let next, next.canKeepWorkspace(after: previous) else {
                generation += 1
                messages = []; taskRows = []; topics = []; computerPreviewTarget = nil
                return
            }
            if previous.privacyEpoch != next.privacyEpoch {
                messages = messages.map { $0.removingExpiredCallDetails(from: previous, to: next) }
            }
        }
        .task(id: workspace.topicRecovery) { await loadSelected() }
        .task(id: scenePhase) { if scenePhase == .active { await reload() } }
        .onChange(of: workspace.connection) { _, value in
            if value == .connected {
                Task { await reload(); await loadSelected() }
            }
        }
        .onDisappear { generation += 1; workspace.leaveTopics(botID: botID) }
        #if os(macOS)
        .popover(isPresented: $modelOpen) {
            ChatModelMenu(workspace: workspace, botID: botID, close: { modelOpen = false }, onError: { errorText = $0 })
        }
        .sheet(item: $videoPreview) { preview in
            ChatVideoViewer(preview: preview) { videoPreview = nil }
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
        #else
        .sheet(isPresented: $modelOpen) {
            ChatModelSheet(workspace: workspace, botID: botID, onError: { errorText = $0 })
        }
        .sheet(item: $previewFile) { file in
            TopicQuickLookSheet(url: file.url).ignoresSafeArea()
        }
        .fullScreenCover(item: $videoPreview) { preview in
            ChatVideoViewer(preview: preview) { videoPreview = nil }
        }
        .fullScreenCover(item: $computerPreviewTarget) { target in
            ComputerPreviewViewer(
                workspace: workspace,
                taskID: target.taskID,
                deviceID: target.deviceID,
                deviceName: target.deviceName,
                devicePlatform: target.devicePlatform
            ) {
                computerPreviewTarget = nil
            }
            .id(target.id)
        }
        .modifier(StandaloneTopicToolbar(enabled: !embeddedInChat, nav: standaloneNavigation, workspace: workspace, botID: botID, onOpenDetail: onOpenDetail, openModel: showsTopicHeader ? nil : { modelOpen = true }))
        #endif
    }

    /// Context strip matching Windows/Web `.topic-context` when a topic is opened in-place inside a chat.
    private var embeddedContextBar: some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                Button {
                    onBackToChat?()
                } label: {
                    HStack(spacing: 3) {
                        Image(systemName: "chevron.left").font(.system(size: 12, weight: .semibold))
                        Text("返回聊天").font(Theme.font(13, weight: .medium))
                    }
                    .foregroundStyle(Theme.brand)
                    .padding(.horizontal, 10).frame(height: 28)
                    .background(Theme.brandSoft, in: Capsule())
                    .contentShape(Capsule())
                }
                .buttonStyle(.plain)
                .disabled(switchBlocked)

                if let current {
                    Text(current.displayTitle(in: activeExternalGroup))
                        .font(Theme.font(13.5, weight: .semibold))
                        .foregroundStyle(Theme.foreground)
                        .lineLimit(1)
                    Text(current.contextBarSubtitle(in: activeExternalGroup))
                        .font(Theme.font(12))
                        .foregroundStyle(Theme.muted)
                        .lineLimit(1)
                }
                Spacer(minLength: 0)
            }
            .frame(maxWidth: Theme.readingWidth, alignment: .leading)
            .padding(.horizontal, 12).padding(.top, 8).padding(.bottom, 4)
            .frame(maxWidth: .infinity)

            if let current, let group = activeExternalGroup, group.topics.count > 1 {
                GroupTopicSwitcherBar(group: group, currentTopicID: current.id) { nextID in
                    guard !switchBlocked else { return }
                    if let onSelectTopic {
                        onSelectTopic(nextID)
                    } else {
                        selectTopic(nextID)
                    }
                }
                .disabled(switchBlocked)
            }
        }
    }

    private var showsTopicHeader: Bool {
        #if os(iOS)
        return standaloneNavigation == nil || selected != nil
        #else
        return true
        #endif
    }

    private var topHeader: some View {
        HStack(spacing: 10) {
            if let current {
                if conversationID == nil {
                    Button {
                        resetToTopicList()
                    } label: {
                        HStack(spacing: 3) {
                            Image(systemName: "chevron.left").font(.system(size: 12, weight: .semibold))
                            Text("返回").font(Theme.font(13, weight: .medium))
                        }
                        .foregroundStyle(Theme.brand)
                        .padding(.horizontal, 8).frame(height: 30)
                        .background(Theme.brandSoft, in: Capsule())
                    }
                    .buttonStyle(.plain)
                    .disabled(switchBlocked)
                }
                VStack(alignment: .leading, spacing: 1) {
                    Text(current.title).font(Theme.font(14.5, weight: .semibold)).lineLimit(1)
                    Text(current.contextSubtitle).font(.caption2).foregroundStyle(Theme.muted).lineLimit(1)
                }
            } else {
                Text(bot?.name ?? "话题").font(Theme.font(15, weight: .semibold)).lineLimit(1)
                if let bot {
                    AgentAvatar(appearance: AgentAppearance.of(bot, in: workspace.bots), size: 26)
                }
            }
            Spacer(minLength: 8)
            Button("模型") { modelOpen = true }
                .font(Theme.font(12.5, weight: .medium))
                .foregroundStyle(Theme.foreground)
                .padding(.horizontal, 10).frame(height: 28)
                .background(Theme.secondary, in: Capsule())
                .buttonStyle(.plain)
            if let onClose {
                Button("关闭", action: onClose)
                    .font(Theme.font(12.5, weight: .medium))
                    .foregroundStyle(Theme.muted)
                    .buttonStyle(.plain)
            } else if selected != nil {
                Button {
                    resetToTopicList()
                } label: {
                    Label("新话题", systemImage: "plus")
                        .font(Theme.font(12.5, weight: .medium))
                        .foregroundStyle(Theme.brand)
                }
                .buttonStyle(.plain)
                .disabled(switchBlocked)
            }
        }
        #if os(macOS)
        .workspaceHeaderRow()
        #else
        .padding(.horizontal, 16).padding(.vertical, 11)
        #endif
        .background(Theme.card)
    }

    private func topicSummaryCard(_ topic: FinanceTopic) -> some View {
        InlineTopicBubble(topic: topic, highlighted: topic.id == unreadTopicAnchor) {
            guard !switchBlocked else { return }
            selectTopic(topic.id)
        }
    }

    @ViewBuilder private func openTopicThread(_ topic: FinanceTopic) -> some View {
        if hasOlder {
            HStack {
                Spacer()
                Button("加载更早的消息") { Task { await loadOlder(topic.id) } }
                    .font(.footnote.weight(.medium))
                    .foregroundStyle(Theme.brand)
                    .buttonStyle(.plain)
                Spacer()
            }
            .padding(.bottom, 4)
        }
        ForEach(messages) { message in
            topicMessageRow(message, topicID: topic.id)
                .chatSelectable(message.id, selection: $messageSelection)
                .id(message.id)
        }
        let topicApprovals = workspace.approvals.filter { approval in
            taskRows.contains { $0.id == approval.taskID } || approval.rootConversationID == topic.id
        }
        let primaryKeyboardApprovalID = topicApprovals.first(where: { !$0.isPlanProposal })?.id
        ForEach(topicApprovals) { approval in
            let jobTitle = workspace.state?.jobs.first(where: { $0.taskID == approval.taskID })?.title
            #if os(macOS)
            ApprovalCard(
                workspace: workspace,
                approval: approval,
                jobTitle: jobTitle,
                isKeyboardPrimary: approval.id == primaryKeyboardApprovalID
            )
            #else
            let executingBotName = workspace.bot(approval.botID)?.name ?? (approval.botID == botID ? (bot?.name ?? "Agent") : "Agent")
            ApprovalCard(approval: approval, botName: executingBotName, jobTitle: jobTitle) { decision in
                do {
                    try await workspace.decide(approval, decision: decision)
                    if decision == .discuss { composerFocused = true }
                } catch { errorText = error.localizedDescription }
            }
            #endif
        }
        ForEach(taskRows.filter { $0.status == "failed" || $0.status == "cancelled" }) { task in
            Button("重试本题任务") { Task { await retry(topic.id, taskID: task.id) } }
                .buttonStyle(ConversationActionButtonStyle(size: .compact))
        }
        if !streaming.isEmpty {
            HStack(alignment: .bottom, spacing: 8) {
                if let bot {
                    AgentAvatar(appearance: AgentAppearance.of(bot, in: workspace.bots), state: .working, size: 26)
                }
                MarkdownText(source: streaming, pending: true, hug: true)
                    .padding(.horizontal, 15).padding(.vertical, 10)
                    .cardSurface(Bubble.assistant(tail: true))
            }
            .padding(.trailing, 28)
        }
    }

    @ViewBuilder private func topicMessageRow(_ message: AgentMessage, topicID: String) -> some View {
        let parsed = AttachmentLink.parse(message.content)
        let embedded = AttachmentLink.embeddedImages(message.content)
        let body = AttachmentLink.stripped(parsed.body)
        let media = embedded + parsed.links.filter(\.isMedia)
        let files = parsed.links.filter { !$0.isMedia }
        let isFocused = message.id == focusedMessageID

        VStack(alignment: message.isFromUser ? .trailing : .leading, spacing: 6) {
            if message.id == unreadMessageAnchor {
                HStack(spacing: 8) {
                    Rectangle().fill(Theme.brand.opacity(0.24)).frame(height: 1)
                    Text("以下为未读消息")
                        .font(Theme.font(11, weight: .medium))
                        .foregroundStyle(Theme.brand)
                        .padding(.horizontal, 8).padding(.vertical, 2)
                        .background(Theme.brandSoft, in: Capsule())
                    Rectangle().fill(Theme.brand.opacity(0.24)).frame(height: 1)
                }
                .padding(.vertical, 4)
            }
            if !message.isFromUser && (!message.streamProgress.isEmpty || !message.toolSteps.isEmpty) {
                MoreContent(durationMs: workDurationMs(steps: message.toolSteps, endedAt: message.createdAt)) {
                    if !message.streamProgress.isEmpty { MarkdownText(source: message.streamProgress) }
                    if !message.toolSteps.isEmpty {
                        InlineToolStepsList(workspace: workspace, steps: message.toolSteps)
                    }
                }
                .padding(.leading, 34)
            }
            if !media.isEmpty {
                VStack(alignment: message.isFromUser ? .trailing : .leading, spacing: 8) {
                    ForEach(Array(media.enumerated()), id: \.offset) { _, link in
                        if link.isVideo {
                            TopicVideoThumbnail(workspace: workspace, link: link, onOpen: { url, contentType in
                                videoPreview = ChatVideoPreview(url: url, name: link.name, contentType: contentType)
                            }, onSave: {
                                Task { await downloadAttachment(link) }
                            })
                        } else {
                            TopicImageThumbnail(workspace: workspace, link: link) {
                                Task { await downloadAttachment(link) }
                            }
                        }
                    }
                }
                .padding(.leading, message.isFromUser ? 0 : 34)
            }
            if message.isFromUser {
                if !body.isEmpty {
                    MarkdownText(source: body, hug: true)
                        .environment(\.agentAnnotationMessageID, message.id)
                        .environment(\.chatInk, Theme.onUserBubble)
                        .environment(\.chatOnAccent, true)
                        .padding(.horizontal, 15).padding(.vertical, 9)
                        .background(Theme.userBubble, in: Bubble.user)
                }
                if message.row.string("input_status") == "pending" && pending == nil {
                    Button("编辑待运行消息") {
                        workspace.setEditingTopicMessageID(message.id, botID: botID, topicID: topicID)
                        workspace.setTopicDraft(message.content, botID: botID, topicID: topicID)
                    }
                    .font(.caption)
                    .foregroundStyle(Theme.brand)
                    .buttonStyle(.plain)
                }
            } else {
                HStack(alignment: .bottom, spacing: 8) {
                    if let bot {
                        AgentAvatar(appearance: AgentAppearance.of(bot, in: workspace.bots), size: 26)
                            .padding(.bottom, 16)
                    }
                    VStack(alignment: .leading, spacing: 4) {
                        if !body.isEmpty {
                            MarkdownText(source: body, hug: true)
                                .environment(\.agentAnnotationMessageID, message.id)
                                .padding(.horizontal, 15).padding(.vertical, 10)
                                .background(Theme.assistantBubble, in: Bubble.assistant(tail: true))
                        }
                        if let at = message.createdAt {
                            Text(TimeFormat.formatShortTime(at))
                                .font(Theme.font(10.5).monospacedDigit())
                                .foregroundStyle(Theme.muted)
                                .padding(.horizontal, 4)
                        }
                    }
                }
                .padding(.trailing, 28)
            }
            if !message.todos.isEmpty {
                TodoCardView(workspace: workspace, entries: message.todos).padding(.leading, 34)
            }
            ForEach(files) { link in
                Button { Task { await downloadAttachment(link) } } label: {
                    HStack(spacing: 8) {
                        Image(systemName: "doc.text").foregroundStyle(Theme.brand)
                        Text(link.name).font(Theme.font(13)).foregroundStyle(Theme.foreground).lineLimit(1).truncationMode(.middle)
                        Image(systemName: "arrow.down.to.line").font(.caption).foregroundStyle(Theme.muted)
                    }
                    .padding(.horizontal, 12).padding(.vertical, 8)
                    .background(Theme.card, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.border))
                }
                .buttonStyle(.plain)
                .padding(.leading, message.isFromUser ? 0 : 34)
            }
        }
        .padding(.leading, message.isFromUser ? 48 : 0)
        .frame(maxWidth: .infinity, alignment: message.isFromUser ? .trailing : .leading)
        .overlay {
            if isFocused {
                RoundedRectangle(cornerRadius: 12, style: .continuous)
                    .strokeBorder(Theme.primary, lineWidth: 2)
                    .padding(-6)
                    .allowsHitTesting(false)
            }
        }
    }

    private var composerDock: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let task = activeTopicComputerTask, let deviceID = task.computerDeviceId {
                let deviceName = task.computerDeviceName ?? workspace.state?.deviceName(for: deviceID) ?? "电脑"
                let devicePlatform = task.computerDevicePlatform ?? workspace.state?.devicePlatform(for: deviceID)
                let phrase = task.phrase.trimmingCharacters(in: .whitespacesAndNewlines)
                ComputerPreviewEntryBar(
                    deviceName: deviceName,
                    subtitle: phrase.isEmpty ? "点按查看实时画面" : phrase
                ) {
                    computerPreviewTarget = TopicComputerPreviewTarget(
                        taskID: task.id,
                        deviceID: deviceID,
                        deviceName: deviceName,
                        devicePlatform: devicePlatform
                    )
                }
            }
            if editingMessageID != nil {
                HStack(spacing: 8) {
                    Image(systemName: "pencil").font(.caption).foregroundStyle(Theme.brand)
                    Text("正在编辑待运行消息").font(.caption.weight(.semibold)).foregroundStyle(Theme.brand)
                    Spacer()
                    Button("取消编辑") {
                        workspace.cancelTopicEdit(botID: botID, topicID: selected)
                        errorText = nil
                    }
                    .font(.caption.weight(.medium))
                    .foregroundStyle(Theme.muted)
                    .buttonStyle(.plain)
                    .disabled(sending)
                }
                .padding(.horizontal, 12).padding(.vertical, 6)
                .background(Theme.brandSoft, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            }
            if pending != nil && !sending {
                HStack(spacing: 8) {
                    Image(systemName: "exclamationmark.triangle").font(.caption).foregroundStyle(Theme.approval)
                    Text("上次发送结果待确认，可重试或放弃").font(.caption.weight(.medium)).foregroundStyle(Theme.foreground)
                    Spacer()
                    Button("放弃重试") {
                        workspace.setPendingTopicInput(nil, botID: botID, topicID: selected)
                        errorText = nil
                    }
                    .font(.caption.weight(.medium))
                    .foregroundStyle(Theme.muted)
                    .buttonStyle(.plain)
                    .disabled(sending)
                }
                .padding(.horizontal, 12).padding(.vertical, 6)
                .background(Theme.approvalSoft, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            }
            DictationComposerMorph(controller: dictation, accent: Theme.brand, canSend: !sending && pending == nil && workspace.connection == .connected) {
                HStack(alignment: .bottom, spacing: 8) {
                    TextField(
                        current.map { "回复「\($0.displayTitle(in: activeExternalGroup))」…" } ?? "开始新话题…",
                        text: draft,
                        axis: .vertical
                    )
                    .focused($composerFocused)
                    .lineLimit(1...5)
                    .textFieldStyle(.plain)
                    .font(Theme.font(14))
                    .disabled(sending || pending != nil)
                    .padding(.horizontal, 10).padding(.vertical, 8)
                    .dictationHoldField(
                        controller: dictation,
                        client: workspace.client,
                        draft: draft,
                        focused: composerFocused,
                        disabled: sending || pending != nil || workspace.connection != .connected,
                        onTapToType: { composerFocused = true },
                        onSend: { Task { await send() } },
                        onError: { errorText = $0 }
                    )
                    .onSubmit {
                        #if os(macOS)
                        if canSend { Task { await send() } }
                        #endif
                    }
                    DictationButton(controller: dictation, client: workspace.client, draft: draft,
                                    disabled: sending || pending != nil || workspace.connection != .connected,
                                    onSend: { Task { await send() } }) { errorText = $0 }
                        .id([botID, selected ?? "", editingMessageID ?? ""])
                    if let current, current.activeTask != nil {
                        Button { Task { await stop(current.id) } } label: {
                            Image(systemName: "stop.fill").font(.system(size: 12, weight: .bold))
                                .foregroundStyle(Theme.primaryForeground)
                                .frame(width: 34, height: 34)
                                .background(Theme.danger, in: Circle())
                        }
                        .buttonStyle(.plain)
                        .help("停止本题").accessibilityLabel("停止本题")
                    }
                    Button { Task { await send() } } label: {
                        Group {
                            if sending { ProgressView().controlSize(.small) }
                            else { Image(systemName: pending == nil ? "arrow.up" : "arrow.clockwise").font(.system(size: 14, weight: .bold)) }
                        }
                        .foregroundStyle(canSend ? Theme.primaryForeground : Theme.muted)
                        .frame(width: 34, height: 34)
                        .background(canSend ? Theme.primary : Theme.wash, in: Circle())
                    }
                    .buttonStyle(.plain)
                    .disabled(!canSend)
                    .help(pending == nil ? "发送" : "重试原消息")
                    .accessibilityLabel(pending == nil ? "发送" : "重试原消息")
                }
            }
            .padding(.leading, 8).padding(.trailing, 6).padding(.vertical, 6)
            .cardSurface(RoundedRectangle(cornerRadius: ToneRadius.xl, style: .continuous))
            .dictationComposerChrome(controller: dictation, accent: Theme.brand, cornerRadius: ToneRadius.xl)
            .onChange(of: [botID, selected ?? "", editingMessageID ?? ""]) { dictation.cancel() }
        }
        .frame(maxWidth: Theme.readingWidth)
        .padding(.horizontal, 14).padding(.vertical, 10)
        .frame(maxWidth: .infinity)
    }

    private func resetToTopicList() {
        selected = nil
        messages = []
        hasOlder = false
        taskRows = []
        pendingTopicReadSeq = nil
        unreadMessageAnchor = nil
        pendingTopicScroll = false
        atBottom = true
        generation += 1
    }

    private func selectTopic(_ id: String) {
        guard selected != id else { return }
        let chosen = topics.first { $0.id == id }
        pendingTopicReadSeq = (chosen?.unread ?? 0) > 0 ? (chosen?.readSeq ?? 0) : nil
        unreadMessageAnchor = nil
        pendingTopicScroll = true
        selected = id; taskRows = []; hasOlder = false
        messages = workspace.cachedTopicMessages(botID: botID, topicID: id)
        generation += 1
    }

    private func reload() async {
        guard workspace.connection == .connected else { return }
        let epoch = generation
        do {
            let result = try await workspace.client.financeTopics(botID: botID, conversationID: conversationID)
            guard epoch == generation, workspace.connection == .connected, !Task.isCancelled else { return }
            topics = result
            if conversationID == nil {
                workspace.conversation(for: botID).setTopics(result)
            }
            if let conversationID, !result.contains(where: { $0.id == conversationID }) {
                onBackToChat?()
                return
            }
            if selected == nil && !didAutoScrollTopics {
                didAutoScrollTopics = true
                unreadTopicAnchor = result.last(where: { !$0.isExternalGroup && $0.unread > 0 })?.id
            }
            await loadSelected()
        } catch { if epoch == generation { errorText = error.localizedDescription } }
    }

    private func loadSelected() async {
        guard let id = selected, workspace.connection == .connected else { return }
        let epoch = generation
        do {
            let feed = try await workspace.cachedTopicFeed(botID: botID, conversationID: id)
            guard epoch == generation, id == selected, workspace.connection == .connected, !Task.isCancelled else { return }
            let history = feed.messages
            let tasks = try await workspace.client.topicTasks(botID: botID, conversationID: id)
            guard epoch == generation, id == selected, workspace.connection == .connected,
                  workspace.pendingGeneration == nil, workspace.sync?.sameGeneration(as: feed.sync) == true, !Task.isCancelled else { return }
            if pendingTopicReadSeq == nil, unreadMessageAnchor == nil, let topic = topics.first(where: { $0.id == id }), topic.unread > 0 {
                pendingTopicReadSeq = topic.readSeq
            }
            if let baseline = pendingTopicReadSeq {
                pendingTopicReadSeq = nil
                unreadMessageAnchor = history.first {
                    $0.seq > baseline && $0.role != "user" && !($0.row.string("source_key")?.hasPrefix("stock-history:") ?? false)
                }?.id
            }
            messages = history; taskRows = tasks; hasOlder = feed.hasOlder ?? false
            if pendingTopicScroll {
                pendingTopicScroll = false
                topicScrollRevision += 1
            }
            workspace.updateTopicLiveReplies(feed.streaming, botID: botID, conversationID: id)
            workspace.rememberTopicMessages(history, botID: botID, topicID: id, generation: feed.sync)
            if scenePhase == .active, let seq = messages.last?.seq, seq > (readSeq[id] ?? 0) {
                let previous = readSeq[id]
                readSeq[id] = seq
                do { try await workspace.client.readTopic(botID: botID, conversationID: id, seq: seq) }
                catch { if readSeq[id] == seq { readSeq[id] = previous }; throw error }
            }
        } catch is CancellationError { return }
        catch { if epoch == generation, id == selected { errorText = error.localizedDescription } }
    }

    private func send() async {
        guard !dictating, !sending, !workspace.isTopicSending(botID: botID), workspace.connection == .connected else { return }
        let targetTopicID = selected
        let submittedDraft = workspace.topicDraft(botID: botID, topicID: targetTopicID)
        let targetEditID = workspace.editingTopicMessageID(botID: botID, topicID: targetTopicID)
        let input = workspace.pendingTopicInput(botID: botID, topicID: targetTopicID)
            ?? TopicInput(botID: botID, text: submittedDraft, conversationID: targetTopicID, editingMessageID: targetEditID)
        workspace.setPendingTopicInput(input, botID: botID, topicID: targetTopicID)
        sending = true
        workspace.setTopicSending(true, botID: botID)
        errorText = nil
        defer {
            sending = false
            workspace.setTopicSending(false, botID: botID)
        }
        do {
            let result = try await workspace.client.sendTopic(input)
            workspace.setPendingTopicInput(nil, botID: botID, topicID: targetTopicID)
            workspace.setEditingTopicMessageID(nil, botID: botID, topicID: targetTopicID)
            if workspace.topicDraft(botID: botID, topicID: targetTopicID) == submittedDraft {
                workspace.setTopicDraft("", botID: botID, topicID: targetTopicID)
            }
            selected = result.conversationId; generation += 1
            await reload()
        } catch {
            let wrapped = CoreError.wrap(error)
            errorText = wrapped.message
            let definiteRejection = wrapped.kind == .http
                && wrapped.status.map { (400..<500).contains($0) && $0 != 408 && $0 != 429 } == true
            if definiteRejection {
                workspace.setPendingTopicInput(nil, botID: botID, topicID: targetTopicID)
                if input.messageId != nil {
                    workspace.setEditingTopicMessageID(nil, botID: botID, topicID: targetTopicID)
                }
            }
        }
    }

    private func loadOlder(_ id: String) async {
        guard let before = messages.first?.seq else { return }
        do {
            let feed = try await workspace.cachedTopicFeed(botID: botID, conversationID: id, before: before, at: messages.first?.row.int("created_at"))
            guard selected == id, workspace.connection == .connected, workspace.pendingGeneration == nil,
                  workspace.sync?.sameGeneration(as: feed.sync) == true else { return }
            hasOlder = feed.hasOlder ?? false
            let existing = Set(messages.map(\.id))
            messages = feed.messages.filter { !existing.contains($0.id) } + messages
            workspace.rememberTopicMessages(messages, botID: botID, topicID: id, generation: feed.sync)
        } catch { errorText = error.localizedDescription }
    }

    private func retry(_ id: String, taskID: String) async {
        let clientID = taskRetryIDs[taskID] ?? UUID().uuidString; taskRetryIDs[taskID] = clientID
        do {
            let _: TopicInputResult = try await workspace.client.retryTopic(botID: botID, conversationID: id, taskID: taskID, clientID: clientID)
            taskRetryIDs.removeValue(forKey: taskID)
            await reload()
        } catch { errorText = error.localizedDescription }
    }

    private func stop(_ id: String) async {
        do { try await workspace.client.cancelTopic(botID: botID, conversationID: id); await reload() }
        catch { errorText = error.localizedDescription }
    }

    private func downloadAttachment(_ link: AttachmentLink) async {
        errorText = nil
        do {
            let file = try await workspace.downloadAttachment(id: link.id)
            let name = file.filename == "attachment" ? (link.picture ? link.name + ".png" : link.name) : file.filename
            #if os(macOS)
            let panel = NSSavePanel()
            panel.nameFieldStringValue = name
            panel.canCreateDirectories = true
            if panel.runModal() == .OK, let url = panel.url {
                try file.data.write(to: url, options: .atomic)
            }
            #else
            let cleaned = name.map { "\\/:*?\"<>|".contains($0) ? "_" : $0 }.map(String.init).joined().trimmingCharacters(in: .whitespacesAndNewlines)
            let dir = FileManager.default.temporaryDirectory
                .appendingPathComponent("NexBotTopicShare", isDirectory: true)
                .appendingPathComponent(UUID().uuidString, isDirectory: true)
            try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
            let fileURL = dir.appendingPathComponent(cleaned.isEmpty || cleaned == "." || cleaned == ".." ? "附件" : cleaned)
            try file.data.write(to: fileURL, options: .atomic)
            previewFile = TopicPreviewFile(url: fileURL)
            #endif
        } catch {
            errorText = (error as? CoreError)?.message ?? error.localizedDescription
        }
    }
}

private struct TopicVideoThumbnail: View {
    let workspace: WorkspaceStore
    let link: AttachmentLink
    let onOpen: (URL, String?) -> Void
    let onSave: () -> Void
    @State private var fileURL: URL?
    @State private var contentType: String?
    @State private var info: VideoPreviewInfo?
    @State private var failed = false

    var body: some View {
        Group {
            if let fileURL {
                ZStack {
                    if let cgImage = info?.thumbnail {
                        Image(cgImage, scale: 1, label: Text(link.name))
                            .resizable()
                            .scaledToFill()
                    } else {
                        Color.black.opacity(0.85)
                            .overlay { Image(systemName: "film").foregroundStyle(.white.opacity(0.75)) }
                    }
                    VideoThumbnailBadge(durationText: info?.durationText)
                }
                .frame(width: 220, height: 150)
                .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                .contentShape(Rectangle())
                .onTapGesture { onOpen(fileURL, contentType) }
                .contextMenu {
                    #if os(macOS)
                    Button("存储视频…", action: onSave)
                    #else
                    Button("存储视频", action: onSave)
                    #endif
                }
            } else if failed {
                Button(action: onSave) {
                    Label(link.name, systemImage: "film").font(.caption).foregroundStyle(Theme.muted)
                        .padding(.horizontal, 10).padding(.vertical, 6)
                        .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 8))
                }
                .buttonStyle(.plain)
            } else {
                RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Theme.card)
                    .frame(width: 220, height: 150)
                    .overlay(ProgressView().controlSize(.small))
            }
        }
        .task(id: link.id) {
            do {
                let loaded = try await workspace.attachmentVideo(id: link.id, name: link.name)
                guard !Task.isCancelled else { return }
                fileURL = loaded.url
                contentType = loaded.contentType
                let previewInfo = await VideoPreviewInfo.load(url: loaded.url, maxDimension: 440)
                if !Task.isCancelled { info = previewInfo }
            } catch {
                if !Task.isCancelled { failed = true }
            }
        }
    }
}

private struct TopicImageThumbnail: View {
    let workspace: WorkspaceStore
    let link: AttachmentLink
    let onSave: () -> Void
    @State private var bytes: Data?
    @State private var failed = false

    var body: some View {
        Group {
            if let bytes {
                #if os(macOS)
                if let ns = NSImage(data: bytes) {
                    Image(nsImage: ns).resizable().scaledToFill()
                        .frame(width: 220, height: 150)
                        .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .contextMenu {
                            Button { copy() } label: { Label("复制图片", systemImage: "doc.on.doc") }
                            Button { onSave() } label: { Label("下载图片…", systemImage: "arrow.down.to.line") }
                        }
                }
                #else
                if let ui = UIImage(data: bytes) {
                    Image(uiImage: ui).resizable().scaledToFill()
                        .frame(width: 220, height: 150)
                        .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .contextMenu {
                            Button { copy() } label: { Label("复制图片", systemImage: "doc.on.doc") }
                            Button { onSave() } label: { Label("下载图片", systemImage: "square.and.arrow.down") }
                        }
                }
                #endif
            } else if failed {
                Button(action: onSave) {
                    Label(link.name, systemImage: "photo").font(.caption).foregroundStyle(Theme.muted)
                        .padding(.horizontal, 10).padding(.vertical, 6)
                        .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 8))
                }
                .buttonStyle(.plain)
            } else {
                RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Theme.card)
                    .frame(width: 220, height: 150)
                    .overlay(ProgressView().controlSize(.small))
            }
        }
        .task(id: link.id) {
            do { bytes = try await workspace.attachmentImage(id: link.id) }
            catch { failed = true }
        }
    }

    private func copy() {
        Task { @MainActor in
            if let file = try? await workspace.downloadAttachment(id: link.id), ImageClipboard.copy(data: file.data) {
                return
            }
            if let bytes { _ = ImageClipboard.copy(data: bytes) }
        }
    }
}

#if os(iOS)
private struct StandaloneTopicToolbar: ViewModifier {
    let enabled: Bool
    let nav: Navigation?
    let workspace: WorkspaceStore
    let botID: String
    let onOpenDetail: (() -> Void)?
    let openModel: (() -> Void)?
    @State private var switchingAssistant = false

    @ViewBuilder func body(content: Content) -> some View {
        if enabled {
            content
                .modifier(PhoneAssistantMenu(workspace: workspace, botID: botID, nav: nav, isPresented: $switchingAssistant))
                .toolbar(.visible, for: .navigationBar)
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    if let nav {
                        ToolbarItem(placement: .principal) {
                            AssistantTitleButton(workspace: workspace, botID: botID, nav: nav, isPhone: true, switchingAssistant: $switchingAssistant)
                        }
                    }
                    ToolbarItemGroup(placement: .topBarTrailing) {
                        if let openModel { Button("模型") { switchingAssistant = false; openModel() } }
                        if let onOpenDetail {
                            if nav != nil {
                                BotDetailButton(workspace: workspace, botID: botID) {
                                    switchingAssistant = false
                                    onOpenDetail()
                                }
                            } else {
                                let hasJobs = !(workspace.state?.badgeOpenJobs(botID: botID).isEmpty ?? true)
                                RoundGlassButton(symbol: "sidebar.right", label: "助手详情", badgeDot: hasJobs, size: 32, action: onOpenDetail)
                            }
                        }
                    }
                }
        } else {
            content
        }
    }
}

private struct TopicPreviewFile: Identifiable {
    let id = UUID()
    let url: URL
}

private struct TopicQuickLookSheet: UIViewControllerRepresentable {
    let url: URL
    func makeCoordinator() -> Coordinator { Coordinator(url) }
    func makeUIViewController(context: Context) -> UINavigationController {
        let controller = QLPreviewController()
        controller.dataSource = context.coordinator
        return UINavigationController(rootViewController: controller)
    }
    func updateUIViewController(_ controller: UINavigationController, context: Context) {}

    final class Coordinator: NSObject, QLPreviewControllerDataSource {
        let url: URL
        init(_ url: URL) { self.url = url }
        func numberOfPreviewItems(in controller: QLPreviewController) -> Int { 1 }
        func previewController(_ controller: QLPreviewController, previewItemAt index: Int) -> QLPreviewItem { url as NSURL }
    }
}
#endif

private struct TopicComputerPreviewTarget: Identifiable, Equatable {
    let taskID: String
    let deviceID: String
    let deviceName: String
    let devicePlatform: String?
    var id: String { taskID }
}
