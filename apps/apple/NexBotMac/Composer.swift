import SwiftUI
import NexClientKit

/// Return sends, Shift-Return inserts a newline, and typing `@` offers the other agents.
struct Composer: View {
    let workspace: WorkspaceStore
    @Bindable var conversation: ConversationStore
    let bot: Bot?
    let onOpenImage: (ChatImagePreview) -> Void
    let onOpenVideo: (ChatVideoPreview) -> Void
    var hideCompanions: Bool = false
    @Environment(UIState.self) private var ui
    @FocusState private var focused: Bool
    @State private var showSkills = false
    /// One send at a time: between a successful post and the draft clearing, the same text must not go out again.
    @State private var submitting = false
    @State private var menuError: String?
    @State private var revokingRule = false
    @State private var mentionIndex = 0
    @State private var mentionDismissed = false
    @State private var composing = false

    private var agentUI: AgentUI { AgentUI.shared }
    private var botID: String { conversation.botID }
    private var botName: String { bot?.name ?? "助手" }
    private var quote: QuoteDraft? { agentUI.quotes[botID] }
    private var pastedCards: [PastedTextCard] { agentUI.pastedTextCards[botID] ?? [] }
    private var notes: [CliNote] { agentUI.notes[botID] ?? [] }
    private var notesBinding: Binding<[CliNote]> {
        Binding(
            get: { agentUI.notes[botID] ?? [] },
            set: { agentUI.notes[botID] = $0.isEmpty ? nil : $0 }
        )
    }
    private var hasModel: Bool { workspace.state?.isModelReady(forBotID: botID) ?? false }
    private var canSend: Bool {
        let hasBody = conversation.canSend || (!conversation.isSending && !conversation.isUploadingAttachments && (!pastedCards.isEmpty || !notes.isEmpty))
        return !dictating && !submitting && hasBody && hasModel && !workspace.isSavingAgentModel(botID) && bot != nil
    }
    private var tasks: [AgentTask] { (workspace.state?.unfinishedTasks(botID: botID) ?? []).filter { !$0.isExternalGroup } }
    private var showStop: Bool {
        !tasks.isEmpty && conversation.draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && conversation.attachments.isEmpty && pastedCards.isEmpty && notes.isEmpty
    }
    @StateObject private var dictation = DictationController()
    private var dictating: Bool { dictation.isActive }
    private var canDictationSend: Bool { hasModel && !workspace.isSavingAgentModel(botID) && bot != nil && !conversation.isSending && !conversation.isUploadingAttachments }
    @State private var stopping = false

    private func stopAll() {
        guard !stopping else { return }
        stopping = true; menuError = nil
        Task {
            defer { stopping = false }
            for task in tasks where task.status != "cancelling" {
                do { try await workspace.cancelTask(task.id) } catch { menuError = message(of: error) }
            }
        }
    }
    @State private var contentHeight: CGFloat = 20
    private var height: CGFloat { min(120, max(34, contentHeight)) }

    /// Other agents whose name contains the text typed after a trailing `@`.
    private var mentions: [Bot] {
        guard !mentionDismissed, let fragment = Self.mentionFragment(conversation.draft) else { return [] }
        return workspace.bots.filter { $0.id != botID && (fragment.isEmpty || $0.name.localizedCaseInsensitiveContains(fragment)) }
    }

    var body: some View {
        VStack(spacing: 8) {
            if let job = conversation.replyJob { replyBar(job) }
            if let quote { quoteBar(quote) }
            if !mentions.isEmpty { mentionMenu }
            if let menuError { errorLine(menuError) }
            field
                .modifier(ChatComposerCompanions(state: workspace.companionState(botID), hidden: hideCompanions))
        }
        .onChange(of: ui.composerFocusTick) { focused = true }
        .onChange(of: ui.composerMenu) { old, new in if old != nil, new == nil { focused = true } }
        .onChange(of: conversation.draft) { mentionIndex = 0; mentionDismissed = false }
        .onAppear { focused = true }
    }

    private var field: some View {
        VStack(spacing: 4) {
            if !pastedCards.isEmpty {
                PastedTextCardStrip(
                    cards: pastedCards,
                    surface: .chat,
                    style: .compact,
                    selectedID: agentUI.pastedTextPreview?.botID == botID ? agentUI.pastedTextPreview?.cardID : nil,
                    disabled: conversation.isSending,
                    onPreview: { card in agentUI.previewPastedText(card.id, botID: botID) },
                    onShowInInput: { card in
                        conversation.draft = PastedTextCard.appendToDraft(conversation.draft, cardText: card.text)
                        agentUI.pastedTextCards[botID]?.removeAll { $0.id == card.id }
                        if agentUI.pastedTextPreview?.cardID == card.id { agentUI.pastedTextPreview = nil }
                        focused = true
                    },
                    onRemove: { card in
                        agentUI.pastedTextCards[botID]?.removeAll { $0.id == card.id }
                        if agentUI.pastedTextPreview?.cardID == card.id { agentUI.pastedTextPreview = nil }
                    }
                )
                .padding(.horizontal, 4).padding(.top, 2)
            }
            if !conversation.attachments.isEmpty {
                AttachmentChips(conversation: conversation, onOpenImage: onOpenImage, onOpenVideo: onOpenVideo)
                    .padding(.horizontal, 4).padding(.top, 2)
            }
            if !notes.isEmpty {
                HStack(spacing: 6) {
                    ChatComposerNotesChip(notes: notesBinding, disabled: conversation.isSending) { focused = true }
                    Spacer(minLength: 0)
                }
                .padding(.horizontal, 10).padding(.top, 4)
            }
            DictationComposerMorph(controller: dictation, accent: Theme.brand, canSend: canDictationSend) {
                VStack(spacing: 0) {
                    textInput.padding(.horizontal, 12).padding(.top, 10).padding(.bottom, 2)
                    HStack(spacing: 6) {
                        plusButton
                        if bot?.isExternalBot != true {
                            Button { toggle(.models) } label: { ComposerModelLabel(workspace: workspace, bot: bot) }
                                .buttonStyle(TonePressStyle(.button)).disabled(controlsDisabled)
                                .popover(isPresented: modelMenuOpen, arrowEdge: .bottom) { modelMenu }
                        }
                        Spacer(minLength: 8)
                        Button {
                            if conversation.replyJob != nil {
                                menuError = "回复后台任务时不能附带文件"
                                return
                            }
                            menuError = nil
                            FilePanels.pickImages { urls in
                                guard !urls.isEmpty else { return }
                                Task { await conversation.addFiles(urls) }
                            }
                        } label: {
                            Image(systemName: "photo")
                                .font(.system(size: 15, weight: .medium))
                                .foregroundStyle(Theme.muted)
                                .frame(width: 32, height: 32)
                                .contentShape(RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
                        }
                        .buttonStyle(TonePressStyle(.icon))
                        .disabled(controlsDisabled || conversation.isUploadingAttachments)
                        .help("选择图片")
                        .accessibilityLabel("选择图片")
                        if bot?.isExternalBot != true {
                            ComposerContextControl(workspace: workspace, conversation: conversation, bot: bot)
                        }
                        DictationButton(controller: dictation, client: workspace.client, draft: $conversation.draft,
                                        disabled: workspace.connection != .connected || conversation.isSending,
                                        onSend: send) { menuError = $0 }
                            .id([botID, conversation.replyJob?.id ?? ""])
                        sendButton
                    }
                    .padding(.horizontal, 10).padding(.bottom, 8)
                }
            }
        }
        .messageComposerSurface(focused: focused, dictation: dictation)
        .sheet(isPresented: $showSkills) {
            ChatSkillPicker(load: { try await workspace.skills() }) { conversation.draft = $0.adding(to: conversation.draft); focused = true }
        }
        .onChange(of: [botID, conversation.replyJob?.id ?? ""]) { dictation.cancel() }
    }

    private var textInput: some View {
        ComposerTextEditor(text: $conversation.draft, focused: $focused, font: AppFonts.platformFont(14), onPasteImage: { data, name in
            Task { await conversation.addAttachment(name: name, data: data) }
        }, onPasteFiles: { urls in
            Task { await conversation.addFiles(urls) }
        }, onPasteLongText: { longText in
            var list = agentUI.pastedTextCards[botID] ?? []
            list.append(PastedTextCard(text: longText))
            agentUI.pastedTextCards[botID] = list
            return true
        }, onContentHeight: { contentHeight = $0 }, onComposing: { composing = $0 }) { key in
            switch key {
            case 125: return moveMention(1) == .handled
            case 126: return moveMention(-1) == .handled
            case 48: return applyMention() == .handled
            case 53:
                guard !mentions.isEmpty else { return false }
                mentionDismissed = true
                return true
            case 36, 76:
                if !mentions.isEmpty { return applyMention() == .handled }
                send()
                return true
            default: return false
            }
        }
            .frame(height: height)
            .overlay(alignment: .topLeading) {
                if conversation.draft.isEmpty && !composing {
                    Text(conversation.replyJob.map { "回复后台任务：\($0.title)" } ?? "给 \(botName) 发消息…")
                        .font(Theme.font(14)).foregroundStyle(Theme.muted)
                        .padding(.leading, 5).allowsHitTesting(false)
                }
            }
            .accessibilityLabel("发送给助手的消息")
    }

    /// ＋ opens 添加 / 指令.
    private var plusButton: some View {
        Button { toggle(.add) } label: {
            ComposerAddIcon()
                .foregroundStyle(menu == .add ? Theme.foreground : Theme.muted)
                .background(menu == .add ? Theme.wash : .clear, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
        }
        .buttonStyle(TonePressStyle(.icon)).disabled(controlsDisabled)
        .help("添加文件或指令").accessibilityLabel("添加文件或指令")
        .popover(isPresented: addMenuOpen, arrowEdge: .bottom) { menuContent }
    }

    /// Three-state morphing send button: disabled (grey), ready (ink), stop (square).
    private var sendButton: some View {
        let stopDisabled = stopping || tasks.allSatisfy { $0.status == "cancelling" }
        let mode: ComposerSendButton.Mode = showStop
            ? (stopDisabled ? .disabled : .stop)
            : (canSend ? .ready : .disabled)
        return ComposerSendButton(
            mode: mode,
            helpText: showStop ? "停止任务" : "发送 (Return)",
            accessibilityLabelText: showStop ? "停止任务" : "发送消息"
        ) {
            if showStop { stopAll() } else { send() }
        }
    }

    // MARK: Menus

    private var mode: ApprovalMode { bot?.approvalMode ?? .full }
    private var full: Bool { mode == .full }
    private var menu: ComposerMenuKind? { ui.composerMenu }
    private var controlsDisabled: Bool { conversation.isSending || workspace.connection != .connected || bot == nil }

    private var addMenuOpen: Binding<Bool> {
        Binding(get: { menu == .add || menu == .permissions || menu == .routine }, set: { if !$0, menu != .models { ui.composerMenu = nil } })
    }
    private var modelMenuOpen: Binding<Bool> {
        Binding(get: { menu == .models }, set: { if !$0, menu == .models { close() } })
    }
    private func toggle(_ kind: ComposerMenuKind) { ui.composerMenu = ui.composerMenu == kind ? nil : kind }
    @ViewBuilder private var menuContent: some View {
        switch menu {
        case .add: addMenu
        case .permissions: permissionMenu
        case .routine:
            RoutineSentenceView(workspace: workspace, botID: botID) {
                if ui.composerMenu == .routine { close() }
            }
            .frame(width: 380)
        case .models, nil: EmptyView()
        }
    }
    private func close() { ui.composerMenu = nil; focused = true }

    private var addMenu: some View {
        let entries: [ComposerMenuEntry] = [
            .heading("添加"),
            .row(.init(id: "file", icon: "paperclip", title: "文件", key: "file", enabled: !conversation.isUploadingAttachments, action: { close(); chooseFiles() })),
            .row(.init(id: "skills", icon: "book", title: "技能", key: "skill", action: { close(); showSkills = true })),
            .row(.init(id: "routine", icon: "alarm", title: "定时任务", key: "routine", action: { ui.composerMenu = .routine })),
            .heading("指令"),
            .row(.init(id: "permission", icon: full ? "exclamationmark.shield" : "checkmark.shield", title: "权限", key: "permission", value: mode.title,
                       action: { ui.composerMenu = .permissions })),
            .row(.init(id: "topic", icon: "plus.bubble", title: "新话题", key: "topic",
                       enabled: !conversation.messages.isEmpty, action: { close(); startNewTopic() })),
            .row(.init(id: "export", icon: "arrow.down.to.line", title: "导出对话", key: "export", value: "Markdown",
                       enabled: !conversation.messages.isEmpty, action: { close(); exportConversation() })),
        ]
        return ComposerMenu(label: "添加与指令", entries: bot?.isExternalBot == true ? entries.filter { $0.id == "file" || $0.id == "export" } : entries,
                            initialID: "file", width: 340, close: close)
    }

    private var permissionMenu: some View {
        VStack(alignment: .leading, spacing: 0) {
            ComposerMenu(label: "选择操作权限", entries: ApprovalMode.allCases.map { option in
                .row(.init(id: option.rawValue, icon: option == .full ? "exclamationmark.shield" : "checkmark.shield", title: option.title,
                           checked: mode == option, radio: true, action: { close(); setMode(option) }))
            } + [.row(.init(id: "tools", icon: "shield", title: "工具权限",
                            action: { close(); agentUI.editPolicy(botID) }))], initialID: mode.rawValue, width: 300, close: close)
            let rules = workspace.approvalRules(botID: botID)
            if !rules.isEmpty {
                Divider()
                Text("始终允许").font(Theme.font(11)).foregroundStyle(Theme.muted).padding(12)
                PopoverAdaptiveScroll(maxHeight: 180) {
                    VStack(spacing: 10) {
                        ForEach(rules) { rule in
                            HStack(spacing: 8) {
                                Text(rule.label + (rule.isActive ? "" : " · 已失效")).font(Theme.font(12)).fixedSize(horizontal: false, vertical: true)
                                Spacer(minLength: 0)
                                Button("撤销") { revokeRule(rule) }
                                    .disabled(revokingRule).accessibilityLabel("撤销授权：\(rule.label)")
                            }
                        }
                    }.padding(.horizontal, 12).padding(.bottom, 12)
                }
            }
        }.frame(width: 300)
    }

    private func revokeRule(_ rule: ApprovalRule) {
        guard !revokingRule else { return }
        revokingRule = true; menuError = nil
        Task {
            defer { revokingRule = false }
            do { try await workspace.revokeApprovalRule(rule) }
            catch { menuError = message(of: error) }
        }
    }

    private var modelMenu: some View {
        ChatModelMenu(workspace: workspace, botID: botID, close: close, onError: { menuError = $0 }, composer: true)
    }

    private func setMode(_ next: ApprovalMode) {
        guard next != mode else { return }
        menuError = nil
        Task {
            do { try await workspace.setApprovalMode(botID: botID, mode: next) }
            catch { menuError = message(of: error) }
        }
    }

    private func chooseFiles() {
        FilePanels.pickFiles { urls in Task { await conversation.addFiles(urls) } }
    }

    private func startNewTopic() {
        menuError = nil
        Task {
            do { try await workspace.startNewTopic(botID: botID) }
            catch { menuError = message(of: error) }
        }
    }

    private func exportConversation() {
        menuError = nil
        Task {
            do {
                let result = try await workspace.exportMarkdown(botID: botID)
                _ = try FilePanels.save(Data(result.content.utf8), suggested: result.filename)
            } catch { menuError = message(of: error) }
        }
    }

    // MARK: Quote and mention

    private func quoteBar(_ quote: QuoteDraft) -> some View {
        HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                Text("引用 \(quote.author)").font(Theme.font(11, weight: .semibold))
                Text(quote.text).font(Theme.font(11)).foregroundStyle(Theme.muted).lineLimit(2)
            }
            Spacer(minLength: 0)
            Button { agentUI.quotes[botID] = nil } label: {
                Image(systemName: "xmark").font(.system(size: 10)).frame(width: 24, height: 24).contentShape(Rectangle())
            }
            .buttonStyle(.plain).help("取消引用").accessibilityLabel("取消引用")
        }
        .padding(.horizontal, 14).padding(.vertical, 8).frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.secondary, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
        .overlay(alignment: .leading) { Capsule().fill(Theme.identityAccent).frame(width: 3).padding(.vertical, 8) }
    }

    /// 回复后台任务: the next send goes to that job, not to the main chat.
    private func replyBar(_ job: JobReplyTarget) -> some View {
        HStack(spacing: 10) {
            Text("回复后台任务：\(job.title)").font(Theme.font(11, weight: .semibold)).foregroundStyle(Theme.identityAccent).lineLimit(1)
            Spacer(minLength: 0)
            Button { conversation.replyJob = nil } label: {
                Image(systemName: "xmark").font(.system(size: 10)).frame(width: 24, height: 24).contentShape(Rectangle())
            }
            .buttonStyle(.plain).help("取消回复").accessibilityLabel("取消回复")
        }
        .padding(.horizontal, 14).padding(.vertical, 8).frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.secondary, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
        .overlay(alignment: .leading) { Capsule().fill(Theme.identityAccent).frame(width: 3).padding(.vertical, 8) }
    }

    private func errorLine(_ text: String) -> some View {
        Label(text, systemImage: "exclamationmark.triangle.fill")
            .font(Theme.font(12)).foregroundStyle(Theme.danger).textSelection(.enabled)
            .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var mentionMenu: some View {
        let list = mentions
        let activeIndex = min(mentionIndex, max(0, list.count - 1))
        return VStack(spacing: 2) {
            ForEach(Array(list.enumerated()), id: \.element.id) { index, peer in
                Button { insertMention(peer) } label: {
                    HStack(spacing: 10) {
                        AgentAvatar(appearance: workspace.appearance(peer), size: 28)
                        VStack(alignment: .leading, spacing: 1) {
                            Text("@\(peer.name)").font(Theme.font(12, weight: .semibold)).foregroundStyle(Theme.foreground)
                            Text(peer.instructions.isEmpty ? "同伴 Agent" : peer.instructions).font(Theme.font(11)).foregroundStyle(Theme.muted).lineLimit(1)
                        }
                        Spacer(minLength: 0)
                    }
                    .padding(.horizontal, 10).padding(.vertical, 6).frame(maxWidth: .infinity, alignment: .leading)
                    .contentShape(Rectangle())
                }
                .buttonStyle(TonePressStyle(.row))
                .toneGlideItem(id: peer.id, isActive: index == activeIndex) { inside in
                    if inside && mentionIndex != index { mentionIndex = index }
                }
            }
        }
        .toneGlideContainer(fill: Theme.wash, cornerRadius: 8, clearsOnExit: false)
        .padding(6)
        .glass(RoundedRectangle(cornerRadius: 16, style: .continuous), strong: true)
        .accessibilityLabel("提及同伴 Agent")
    }

    /// The text after a trailing `@` that starts the draft or follows whitespace (`/(?:^|\s)@([^\s@]*)$/`).
    static func mentionFragment(_ draft: String) -> String? {
        guard let match = draft.firstMatch(of: /(?:^|\s)@([^\s@]*)$/) else { return nil }
        return String(match.1)
    }

    private func moveMention(_ delta: Int) -> KeyPress.Result {
        let list = mentions
        guard !list.isEmpty else { return .ignored }
        mentionIndex = (min(mentionIndex, list.count - 1) + delta + list.count) % list.count
        return .handled
    }

    private func applyMention() -> KeyPress.Result {
        let list = mentions
        guard !list.isEmpty else { return .ignored }
        insertMention(list[min(mentionIndex, list.count - 1)])
        return .handled
    }

    private func insertMention(_ peer: Bot) {
        guard let fragment = Self.mentionFragment(conversation.draft) else { return }
        conversation.draft = String(conversation.draft.dropLast(fragment.count + 1)) + "@\(peer.name) "
        focused = true
    }

    // MARK: Send

    private func send() {
        guard canSend else { return }
        let quoted = conversation.replyJob == nil ? quote : nil
        let submittedCards = pastedCards
        let submittedNotes = notes
        let submittedDraft = conversation.draft
        submitting = true
        Task {
            defer { submitting = false }
            if quoted != nil || !submittedCards.isEmpty || !submittedNotes.isEmpty {
                let body = PastedTextCard.combine(draft: submittedDraft, cards: submittedCards)
                let withNotes = CliNote.formatForSend(submittedNotes, body: body)
                let text = (quoted?.prefix ?? "") + withNotes
                let preserveWS = !submittedCards.isEmpty
                if await conversation.send(text: text, preserveWhitespace: preserveWS) {
                    if conversation.draft == submittedDraft { conversation.draft = "" }
                    if !submittedCards.isEmpty {
                        let sentIds = Set(submittedCards.map(\.id))
                        agentUI.pastedTextCards[botID]?.removeAll { sentIds.contains($0.id) }
                        if let previewId = agentUI.pastedTextPreview?.cardID, sentIds.contains(previewId) {
                            agentUI.pastedTextPreview = nil
                        }
                    }
                    if !submittedNotes.isEmpty {
                        let sentNoteIds = Set(submittedNotes.map(\.id))
                        agentUI.notes[botID]?.removeAll { sentNoteIds.contains($0.id) }
                        if agentUI.notes[botID]?.isEmpty == true { agentUI.notes[botID] = nil }
                        for id in sentNoteIds { AgentNoteAnchorCache.shared.remove(id) }
                    }
                    if quoted != nil { agentUI.quotes[botID] = nil }
                }
            } else {
                await conversation.send()
            }
        }
    }
}
