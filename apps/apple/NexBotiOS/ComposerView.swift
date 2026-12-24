import SwiftUI
import PhotosUI
import UniformTypeIdentifiers
import NexClientKit

fileprivate enum PastedFileLoad: Sendable {
    case file(name: String, data: Data)
    case tooLarge(name: String)
    case directory
    case skip
}

fileprivate func readBoundedPastedFile(at url: URL, fallbackName: String) -> PastedFileLoad {
    let name = url.lastPathComponent.isEmpty ? fallbackName : url.lastPathComponent
    if (try? url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true { return .directory }
    let maxBytes = ChatAttachment.maxBytes(forFileName: name)
    guard let handle = try? FileHandle(forReadingFrom: url) else { return .skip }
    defer { try? handle.close() }
    guard let data = try? handle.read(upToCount: maxBytes + 1), !data.isEmpty else { return .skip }
    if data.count > maxBytes { return .tooLarge(name: name) }
    return .file(name: name, data: data)
}

/// Persists pasted text cards per assistant while switching conversations on iOS.
@MainActor
private enum IOSPastedTextDrafts {
    static var cards: [String: [PastedTextCard]] = [:]
}

/// Which composer popover is open: the ＋ menu (添加 / 指令) or the permission menu.
enum ComposerMenu: Equatable { case add, permissions }

struct ComposerView: View {
    let workspace: WorkspaceStore
    let botID: String
    @Bindable var conversation: ConversationStore
    let botName: String
    @Binding var quote: QuoteDraft?
    @Binding var notes: [CliNote]
    @Binding var menu: ComposerMenu?
    @Binding var composerFocused: Bool
    var hideCompanions: Bool = false
    @Environment(Navigation.self) private var nav
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @StateObject private var dictation = DictationController()
    private var dictating: Bool { dictation.isActive }
    private var canDictationSend: Bool { hasModel && !workspace.isSavingAgentModel(botID) && !conversation.isSending && !conversation.isUploadingAttachments }
    @State private var stopping = false
    @State private var showMentionsDismissed = false
    @State private var showFiles = false
    @State private var showPhotos = false
    @State private var showPhotoTray = false
    @State private var photoItems: [PhotosPickerItem] = []
    @State private var exportFile: SharedFile?
    @State private var exporting = false
    @State private var actionError: String?
    @State private var showSkills = false
    @State private var showRoutine = false
    @State private var showModels = false
    @State private var showPolicy = false
    @State private var draftImage: ImagePreview?
    @State private var draftVideo: ChatVideoPreview?
    @State private var textCards: [PastedTextCard] = []
    @State private var previewingPastedCard: PastedTextCard?
    /// One send at a time: between a successful post and the draft clearing, the same text must not go out again.
    @State private var submitting = false
    @State private var revokingRule = false
    @State private var composerInput = ComposerInput()

    private var hasModel: Bool { workspace.state?.isModelReady(forBotID: botID) ?? false }
    private var canSend: Bool {
        let hasBody = conversation.canSend || (!conversation.isSending && !conversation.isUploadingAttachments && (!textCards.isEmpty || !notes.isEmpty))
        return !dictating && !submitting && hasBody && hasModel && !workspace.isSavingAgentModel(botID)
    }
    private var bot: Bot? { workspace.bot(botID) }
    /// The assistant's own model; empty while it follows the default.
    private var chatModel: String { bot?.selectedModel ?? "" }
    private var mode: ApprovalMode { bot?.approvalMode ?? .full }
    private var tasks: [AgentTask] { (workspace.state?.unfinishedTasks(botID: botID) ?? []).filter { !$0.isExternalGroup } }
    private var showStop: Bool {
        !tasks.isEmpty && conversation.draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && conversation.attachments.isEmpty && textCards.isEmpty && notes.isEmpty
    }
    private var allCancelling: Bool { !tasks.isEmpty && tasks.allSatisfy { $0.status == "cancelling" } }
    private enum SendState: Equatable { case idle, ready, sending, stop }

    private var sendState: SendState {
        if showStop { return .stop }
        if conversation.isSending { return .sending }
        return canSend ? .ready : .idle
    }

    private var menuTransition: AnyTransition {
        if reduceMotion { return .opacity }
        return .opacity
            .combined(with: .scale(scale: 0.97, anchor: .bottomLeading))
            .combined(with: .offset(y: 6))
    }

    private var errorText: String? { conversation.sendError ?? actionError }

    /// The `@fragment` at the end of the draft (`(?:^|\s)@([^\s@]*)$`). Every keystroke asks, so read back from the end
    /// instead of matching a pattern against the whole text.
    private var mentionFragment: String? {
        let draft = conversation.draft
        var start = draft.endIndex
        while start > draft.startIndex {
            let index = draft.index(before: start)
            if draft[index] == "@" {
                guard index == draft.startIndex || draft[draft.index(before: index)].isWhitespace else { return nil }
                return String(draft[start...])
            }
            if draft[index].isWhitespace { return nil }
            start = index
        }
        return nil
    }
    private var mentionCandidates: [Bot] {
        guard let fragment = mentionFragment, !showMentionsDismissed else { return [] }
        return Array(workspace.bots.lazy.filter { $0.id != botID && (fragment.isEmpty || $0.name.localizedCaseInsensitiveContains(fragment)) }.prefix(5))
    }

    var body: some View {
        let mentions = mentionCandidates
        VStack(spacing: 6) {
            if let error = errorText {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text(error).font(.footnote).foregroundStyle(Theme.danger).frame(maxWidth: .infinity, alignment: .leading)
                    if case .acceptedSyncFailed = conversation.sendStatus {
                        Button("重新同步") { Task { await workspace.refresh() } }
                            .font(.footnote.weight(.medium))
                            .chatPress()
                            .foregroundStyle(Theme.brandInk)
                    } else if conversation.sendStatus != nil && canSend {
                        Button("重试") { Task { await send() } }
                            .font(.footnote.weight(.medium))
                            .chatPress()
                            .foregroundStyle(Theme.brandInk)
                    }
                }
            }
            if !mentions.isEmpty { mentionList(mentions) }
            if let job = conversation.replyJob { replyBar(job) }
            if let quote { quoteBar(quote) }
            if menu == .add { addMenu.transition(menuTransition) }
            if menu == .permissions { permissionMenu.frame(maxWidth: .infinity, alignment: .leading).transition(menuTransition) }
            VStack(spacing: 4) {
                if !textCards.isEmpty {
                    PastedTextCardStrip(
                        cards: textCards,
                        surface: .chat,
                        style: .compact,
                        selectedID: previewingPastedCard?.id,
                        disabled: conversation.isSending,
                        onPreview: { previewingPastedCard = $0 },
                        onShowInInput: { card in
                            conversation.draft = PastedTextCard.appendToDraft(conversation.draft, cardText: card.text)
                            textCards.removeAll { $0.id == card.id }
                            if previewingPastedCard?.id == card.id { previewingPastedCard = nil }
                            composerFocused = true
                        },
                        onRemove: { card in
                            textCards.removeAll { $0.id == card.id }
                            if previewingPastedCard?.id == card.id { previewingPastedCard = nil }
                        }
                    )
                    .padding(.horizontal, 4).padding(.top, 2)
                }
                if !conversation.attachments.isEmpty {
                    attachmentChips.padding(.horizontal, 4).padding(.top, 2)
                }
                if !notes.isEmpty {
                    HStack(spacing: 6) {
                        ChatComposerNotesChip(notes: $notes, disabled: conversation.isSending) { composerFocused = true }
                        Spacer(minLength: 0)
                    }
                    .padding(.horizontal, 10).padding(.top, 4)
                }
                DictationComposerMorph(controller: dictation, accent: Theme.brand, canSend: canDictationSend) {
                    VStack(spacing: 0) {
                        IOSComposerTextView(
                            prompt: conversation.replyJob.map { "回复后台任务：\($0.title)" } ?? "给 \(botName) 发消息…",
                            text: $conversation.draft,
                            isFocused: $composerFocused,
                            input: composerInput,
                            fontSize: 14,
                            lineLimitRange: 1...6,
                            minimumHeight: 24,
                            onSubmit: {
                                if !dictating && !composerInput.composing { Task { await send() } }
                            },
                            onPasteLongText: { longText in
                                textCards.append(PastedTextCard(text: longText))
                                return true
                            },
                            onPasteImage: { data, name in
                                Task { await conversation.addAttachment(name: name, data: data) }
                            },
                            onPasteFiles: { providers in
                                Task { await addPastedFiles(providers) }
                            }
                        )
                            .padding(.horizontal, 14).padding(.vertical, 10)
                            .layoutPriority(1)
                            .accessibilityLabel("发送给助手的消息")
                            .onChange(of: conversation.draft) { _, _ in
                                showMentionsDismissed = false
                                menu = nil
                            }
                            .dictationHoldField(
                                controller: dictation,
                                client: workspace.client,
                                draft: $conversation.draft,
                                focused: composerFocused,
                                disabled: workspace.connection != .connected || conversation.isSending,
                                onTapToType: { composerFocused = true },
                                onSend: { Task { await send() } },
                                onError: { actionError = $0 }
                            )
                        HStack(spacing: 2) {
                            Button { toggle(.add) } label: {
                                Image(systemName: "plus")
                                    .font(.system(size: 17, weight: .medium))
                                    .foregroundStyle(menu == .add ? Theme.foreground : Theme.muted)
                                    .frame(width: 34, height: 34).hitSlop()
                                    .background(
                                        menu == .add ? Theme.wash : Color.clear,
                                        in: RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous)
                                    )
                                    .contentShape(RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous))
                            }
                            .chatPress(.icon)
                            .disabled(conversation.isSending || conversation.isUploadingAttachments)
                            .accessibilityLabel("添加文件或指令")

                            if bot?.isExternalBot != true {
                                Button { menu = nil; showModels = true } label: {
                                    modelTriggerLabel
                                }
                                .chatPress()
                                .disabled(bot == nil || conversation.isSending)

                            }
                            Spacer(minLength: 4)

                            Button {
                                if conversation.replyJob != nil {
                                    actionError = "回复后台任务时不能附带文件"
                                    return
                                }
                                actionError = nil
                                menu = nil
                                if !showPhotoTray {
                                    composerFocused = false
                                }
                                withAnimation(IOSToneMotion.animation(IOSToneMotion.overlay, reduceMotion: reduceMotion)) {
                                    showPhotoTray.toggle()
                                }
                            } label: {
                                Image(systemName: "photo")
                                    .font(.system(size: 16, weight: .medium))
                                    .foregroundStyle(showPhotoTray ? Theme.brand : Theme.muted)
                                    .frame(width: 34, height: 34).hitSlop()
                                    .background(
                                        showPhotoTray ? Theme.brand.opacity(0.12) : Color.clear,
                                        in: RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous)
                                    )
                                    .contentShape(RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous))
                            }
                            .chatPress(.icon)
                            .disabled(conversation.isSending || conversation.isUploadingAttachments)
                            .accessibilityLabel("选择图片")

                            if bot?.isExternalBot != true {
                                ComposerContextControl(workspace: workspace, conversation: conversation, bot: bot)
                                    .fixedSize()
                            }
                            DictationButton(controller: dictation, client: workspace.client, draft: $conversation.draft,
                                            disabled: workspace.connection != .connected || conversation.isSending,
                                            onSend: { Task { await send() } }) { actionError = $0 }
                                .id([botID, conversation.replyJob?.id ?? ""])
                                .fixedSize()

                            sendActionButton
                        }
                        .padding(.horizontal, 5).padding(.bottom, 3)
                    }
                }
            }
            .messageComposerSurface(focused: composerFocused, dictation: dictation)
            .onChange(of: [botID, conversation.replyJob?.id ?? ""]) {
                dictation.cancel()
                showPhotoTray = false
            }
            .onChange(of: composerFocused) { _, focused in
                if focused { showPhotoTray = false }
            }
            .onChange(of: menu) { _, next in
                if next != nil { showPhotoTray = false }
            }
            .modifier(ChatComposerCompanions(state: workspace.companionState(of: botID), hidden: hideCompanions))
            if showPhotoTray {
                InlinePhotoTray(
                    maxCount: max(0, ChatAttachment.maxCount - conversation.attachments.count),
                    disabled: conversation.isSending || conversation.isUploadingAttachments,
                    onSend: { photos in
                        Task { await sendPickedPhotos(photos) }
                    },
                    onError: { actionError = $0 },
                    onClose: { showPhotoTray = false }
                )
                .transition(.move(edge: .bottom).combined(with: .opacity))
            }
        }
        .padding(.horizontal, 12).padding(.vertical, 8)
        .animation(IOSToneMotion.animation(IOSToneMotion.overlay, reduceMotion: reduceMotion), value: menu)
        .fileImporter(isPresented: $showFiles, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
            if case .success(let urls) = result { Task { await addFiles(urls) } }
            else if case .failure(let error) = result { actionError = coreMessage(error) }
        }
        .photosPicker(isPresented: $showPhotos, selection: $photoItems, maxSelectionCount: ChatAttachment.maxCount, matching: .any(of: [.images, .videos]))
        .onChange(of: photoItems) { _, items in
            guard !items.isEmpty else { return }
            photoItems = []
            Task { await addPhotos(items) }
        }
        .sheet(isPresented: $showSkills) {
            ChatSkillPicker(load: { try await workspace.skills() }) {
                conversation.draft = $0.adding(to: conversation.draft)
            }
        }
        .sheet(isPresented: $showRoutine) {
            NavigationStack {
                VStack(alignment: .leading, spacing: 0) {
                    RoutineSentenceView(workspace: workspace, botID: botID) { showRoutine = false }
                    Spacer(minLength: 0)
                }
                .background(Theme.canvas)
                .navigationTitle("定时任务")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("关闭") { showRoutine = false }
                    }
                }
            }
            .presentationDetents([.height(280), .medium])
            .presentationDragIndicator(.visible)
            .presentationCornerRadius(IOSToneRadius.xl)
        }
        .sheet(item: $previewingPastedCard) { card in
            PastedTextPreviewPane(
                card: card,
                surface: .chat,
                onShowInInput: {
                    conversation.draft = PastedTextCard.appendToDraft(conversation.draft, cardText: card.text)
                    textCards.removeAll { $0.id == card.id }
                    previewingPastedCard = nil
                    composerFocused = true
                },
                onRemove: {
                    textCards.removeAll { $0.id == card.id }
                    previewingPastedCard = nil
                },
                onClose: { previewingPastedCard = nil }
            )
            .presentationDetents([.medium, .large])
            .presentationDragIndicator(.visible)
            .presentationCornerRadius(IOSToneRadius.xl)
        }
        .onChange(of: nav.composerFocusBotID == botID, initial: true) { _, requested in
            if requested {
                nav.composerFocusBotID = nil
                composerFocused = true
            }
        }
        .onAppear {
            textCards = IOSPastedTextDrafts.cards[botID] ?? []
        }
        .onChange(of: botID) { _, next in
            textCards = IOSPastedTextDrafts.cards[next] ?? []
            previewingPastedCard = nil
        }
        .onChange(of: textCards) { _, value in
            IOSPastedTextDrafts.cards[botID] = value.isEmpty ? nil : value
        }
        .sheet(isPresented: $showModels) {
            ChatModelSheet(workspace: workspace, botID: botID, onError: { actionError = $0 }, composer: true)
                .presentationDetents([.medium, .large]).presentationDragIndicator(.visible)
                .presentationCornerRadius(IOSToneRadius.xl)
        }
        .sheet(isPresented: $showPolicy) { PolicyEditorSheet(workspace: workspace, botID: botID) }
        .sheet(item: $exportFile) { file in
            ShareSheet(url: file.url)
                .presentationDetents([.medium, .large])
                .presentationCornerRadius(IOSToneRadius.xl)
        }
        .fullScreenCover(item: $draftImage) { preview in NativeImageViewer(preview: preview) }
        .fullScreenCover(item: $draftVideo) { preview in ChatVideoViewer(preview: preview) { draftVideo = nil } }
        .debugCommand { command, arg in
            switch command {
            case "type": conversation.draft = arg
            case "composerplus": conversation.draft += " @"
            case "sendquoted", "sendnow": Task { await send() }
            case "addmenu": menu = .add
            case "permmenu": menu = .permissions
            case "modelmenu": menu = nil; showModels = true
            case "closemodels": showModels = false
            case "policy": showPolicy = true
            case "modelpick": setModel(arg == "-" ? "" : arg)
            case "closemenu": menu = nil
            case "exportui": Task { await export() }
            default: break
            }
        }
    }

    // MARK: Parts

    private var modelTriggerLabel: some View {
        let choice = bot.flatMap { workspace.agentModelChoice($0.id) }
        let connection = workspace.state?.connections.first { $0.id == choice?.connectionID }
        let model = (choice?.model.isEmpty == false ? choice?.model : connection?.defaultModel) ?? workspace.state?.config?.defaultModel ?? ""
        let name = model.isEmpty ? "未连接模型" : (connection?.displayName(model) ?? model)
        let effort = ReasoningLevel.chatLevel(choice?.reasoning).label
        return HStack(spacing: 4) {
            Text(name)
                .font(Theme.font(13, weight: .medium))
                .lineLimit(1)
                .truncationMode(.tail)
            if !model.isEmpty {
                Text(effort)
                    .font(Theme.font(12.5))
                    .foregroundStyle(Theme.muted)
                    .lineLimit(1)
                    .fixedSize(horizontal: true, vertical: false)
                    .layoutPriority(1)
            }
            Image(systemName: "chevron.down")
                .font(.system(size: 10, weight: .medium))
                .foregroundStyle(Theme.muted)
        }
        .foregroundStyle(Theme.foreground.opacity(model.isEmpty ? 0.55 : 0.84))
        .padding(.horizontal, 8)
        .frame(height: 34)
        .frame(maxWidth: 168, alignment: .leading)
        .contentShape(RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous))
        .accessibilityLabel("选择模型")
        .accessibilityValue(model.isEmpty ? name : "\(name) · \(effort)")
    }

    /// Three-state Tone send button: idle (muted gray), ready (brand blue), running (stop square).
    @ViewBuilder private var sendActionButton: some View {
        let shape = Circle()
        let isStop = sendState == .stop
        let isActive = sendState != .idle
        let stopDisabled = stopping || allCancelling || workspace.connection == .resyncing
        Button {
            if isStop {
                Task { await stopAll() }
            } else {
                Task { await send() }
            }
        } label: {
            ZStack {
                switch sendState {
                case .stop:
                    if stopping || allCancelling {
                        ProgressView().controlSize(.small).tint(Theme.primaryForeground)
                    } else {
                        RoundedRectangle(cornerRadius: 2.5, style: .continuous)
                            .fill(Theme.primaryForeground)
                            .frame(width: 11, height: 11)
                    }
                case .sending:
                    ProgressView().controlSize(.small).tint(Theme.primaryForeground)
                case .ready, .idle:
                    Image(systemName: "arrow.up")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(isActive ? Theme.primaryForeground : Theme.muted)
                }
            }
            .frame(width: 34, height: 34)
            .background(isActive ? Theme.primary : Theme.secondary, in: shape)
            .contentShape(shape)
        }
        .chatPress(.icon)
        .disabled(isStop ? stopDisabled : !canSend)
        .opacity(isStop && stopDisabled ? 0.55 : 1)
        .animation(IOSToneMotion.animation(IOSToneMotion.standard, reduceMotion: reduceMotion), value: sendState)
        .accessibilityLabel(isStop ? "停止任务" : "发送消息")
        .fixedSize()
    }


    /// 回复后台任务: the next send goes to that job, not to the main chat.
    private func replyBar(_ job: JobReplyTarget) -> some View {
        HStack(spacing: 8) {
            Rectangle().fill(Theme.identityAccent).frame(width: 3)
            Text("回复后台任务：\(job.title)").font(.caption.weight(.semibold)).foregroundStyle(Theme.identityAccent).lineLimit(1)
            Spacer(minLength: 4)
            Button { conversation.replyJob = nil } label: { Image(systemName: "xmark.circle.fill").foregroundStyle(Theme.muted).frame(width: 28, height: 28).hitSlop() }
                .chatPress(.icon).accessibilityLabel("取消回复")
        }
        .padding(.horizontal, 10).padding(.vertical, 6)
        .iosToneInset(radius: IOSToneRadius.md)
        .fixedSize(horizontal: false, vertical: true)
    }

    private func quoteBar(_ quote: QuoteDraft) -> some View {
        HStack(spacing: 8) {
            Rectangle().fill(Theme.brand).frame(width: 3)
            VStack(alignment: .leading, spacing: 1) {
                Text("引用 \(quote.author)").font(.caption.weight(.semibold))
                Text(quote.text.split(whereSeparator: \.isWhitespace).joined(separator: " ")).font(.caption).foregroundStyle(Theme.muted).lineLimit(2)
            }
            Spacer(minLength: 4)
            Button { self.quote = nil } label: { Image(systemName: "xmark.circle.fill").foregroundStyle(Theme.muted).frame(width: 28, height: 28).hitSlop() }
                .chatPress(.icon).accessibilityLabel("取消引用")
        }
        .padding(.horizontal, 10).padding(.vertical, 6)
        .iosToneInset(radius: IOSToneRadius.md)
        .fixedSize(horizontal: false, vertical: true)
    }

    private func mentionList(_ mentions: [Bot]) -> some View {
        VStack(spacing: 0) {
            ForEach(mentions) { bot in
                Button { insert(bot) } label: {
                    HStack(spacing: 10) {
                        workspace.avatar(of: bot, size: 26)
                        VStack(alignment: .leading, spacing: 1) {
                            Text("@\(bot.name)").font(.subheadline.weight(.semibold)).lineLimit(1)
                            Text(bot.instructions.isEmpty ? "同伴 Agent" : bot.instructions).font(.caption).foregroundStyle(Theme.muted).lineLimit(1)
                        }
                        Spacer()
                    }
                    .padding(.horizontal, 12).padding(.vertical, 8).contentShape(Rectangle())
                }
                .chatPress(.row)
            }
        }
        .iosToneFloatingSurface(radius: IOSToneRadius.lg)
        .transition(menuTransition)
        .accessibilityElement(children: .contain).accessibilityLabel("提及同伴 Agent")
    }

    private func heading(_ text: String) -> some View {
        Text(text).font(.caption).foregroundStyle(Theme.muted).padding(.horizontal, 12).padding(.top, 8).padding(.bottom, 2)
            .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func menuRow(_ icon: String, _ title: String, _ hint: String? = nil, value: String? = nil, disabled: Bool = false, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 12) {
                Image(systemName: icon).font(.system(size: 16)).frame(width: 22)
                Text(title).font(.subheadline.weight(.semibold))
                if let hint { Text(hint).font(.footnote).foregroundStyle(Theme.muted) }
                Spacer(minLength: 8)
                if let value { Text(value).font(.footnote).foregroundStyle(Theme.muted) }
            }
            .foregroundStyle(Theme.foreground)
            .padding(.horizontal, 12).padding(.vertical, 11)
            .contentShape(Rectangle())
        }
        .chatPress(.row)
        .disabled(disabled)
        .opacity(disabled ? 0.4 : 1)
    }

    /// 添加 / 指令 groups of the web's ＋ menu.
    private var addMenu: some View {
        VStack(spacing: 0) {
            heading("添加")
            menuRow("paperclip", "文件", "file", disabled: conversation.isUploadingAttachments) { menu = nil; showFiles = true }
            menuRow("photo", "照片与视频", "media", disabled: conversation.isUploadingAttachments) { menu = nil; showPhotos = true }
            pasteRow
            if bot?.isExternalBot != true {
                heading("指令")
                menuRow("book", "技能", disabled: bot == nil) { menu = nil; showSkills = true }
                menuRow("alarm", "定时任务", "routine", disabled: bot == nil) { menu = nil; showRoutine = true }
                menuRow("cpu", "模型", "model", disabled: bot == nil || conversation.isSending) { menu = nil; showModels = true }
                menuRow(mode == .full ? "exclamationmark.shield" : "checkmark.shield", "权限", "permission", value: mode.title, disabled: bot == nil) { menu = .permissions }
                menuRow("plus.bubble", "新话题", "topic", disabled: conversation.messages.isEmpty || bot == nil) { menu = nil; Task { await startNewTopic() } }
            }
            menuRow("square.and.arrow.down", "导出对话", "export", value: exporting ? "导出中…" : "Markdown", disabled: conversation.messages.isEmpty || exporting) { menu = nil; Task { await export() } }
        }
        .padding(.bottom, 4)
        .iosToneFloatingSurface(radius: IOSToneRadius.lg)
        .accessibilityElement(children: .contain).accessibilityLabel("添加与指令")
    }

    /// 粘贴图片: the system paste button reads a copied picture without the "允许粘贴" prompt.
    private var pasteRow: some View {
        HStack(spacing: 12) {
            Image(systemName: "doc.on.clipboard").font(.system(size: 16)).frame(width: 22)
            Text("粘贴图片").font(.subheadline.weight(.semibold))
            Spacer(minLength: 8)
            PasteButton(supportedContentTypes: [.png, .jpeg, .heic, .gif, .webP, .image]) { providers in
                Task { @MainActor in menu = nil; await addPasted(providers) }
            }
            .labelStyle(.titleOnly).buttonBorderShape(.capsule).controlSize(.small)
            .disabled(conversation.isUploadingAttachments)
        }
        .foregroundStyle(Theme.foreground)
        .padding(.horizontal, 12).padding(.vertical, 7)
        .accessibilityElement(children: .contain).accessibilityLabel("粘贴图片")
    }

    private func addPastedFiles(_ providers: [NSItemProvider]) async {
        actionError = nil
        for (index, provider) in providers.enumerated() {
            switch await Self.loadPastedFile(provider, index: index) {
            case .file(let name, let data):
                await conversation.addAttachment(name: name, data: data)
            case .tooLarge(let name):
                actionError = ChatAttachment.tooLargeMessage(forFileName: name)
            case .directory, .skip:
                continue
            }
        }
    }

    private static func suggestedPastedName(_ provider: NSItemProvider, type: UTType, index: Int) -> String {
        let base = provider.suggestedName?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let ext = type.preferredFilenameExtension
        if !base.isEmpty {
            if let ext, !ext.isEmpty, URL(fileURLWithPath: base).pathExtension.isEmpty {
                return "\(base).\(ext)"
            }
            return base
        }
        let stem = type.conforms(to: .image) ? "粘贴的图片" : (type.conforms(to: .movie) || type.conforms(to: .video)) ? "粘贴的视频" : "粘贴的文件"
        let stamped = "\(stem)-\(Int(Date().timeIntervalSince1970))-\(index + 1)"
        if let ext, !ext.isEmpty { return "\(stamped).\(ext)" }
        return stamped
    }

    private static func loadPastedFile(_ provider: NSItemProvider, index: Int) async -> PastedFileLoad {
        if provider.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier),
           let urlData = await load(provider, .fileURL),
           let url = URL(dataRepresentation: urlData, relativeTo: nil),
           url.isFileURL {
            let scoped = url.startAccessingSecurityScopedResource()
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            let loaded = readBoundedPastedFile(at: url, fallbackName: "粘贴的文件-\(Int(Date().timeIntervalSince1970))-\(index + 1)")
            if case .skip = loaded {
                // Fall through to the provider's file representation for sandboxed cross-app URLs.
            } else {
                return loaded
            }
        }
        let candidateTypes = provider.registeredTypeIdentifiers
            .compactMap { UTType($0) }
            .filter { $0 != .fileURL && $0 != .item && $0 != .content && $0 != .data }
        let chosenType = candidateTypes.first(where: { $0.conforms(to: .movie) || $0.conforms(to: .video) || $0.conforms(to: .pdf) || $0.conforms(to: .archive) })
            ?? candidateTypes.first(where: { $0.conforms(to: .image) })
            ?? candidateTypes.first
            ?? .data
        if chosenType.conforms(to: .image), let picture = await pastedPicture(provider) {
            let base = provider.suggestedName?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let name = !base.isEmpty
                ? (URL(fileURLWithPath: base).pathExtension.isEmpty ? "\(base).\(picture.ext)" : base)
                : "粘贴的图片-\(Int(Date().timeIntervalSince1970))-\(index + 1).\(picture.ext)"
            let maxBytes = ChatAttachment.maxBytes(forFileName: name)
            return picture.data.count > maxBytes ? .tooLarge(name: name) : .file(name: name, data: picture.data)
        }
        let fallbackName = suggestedPastedName(provider, type: chosenType, index: index)
        return await withCheckedContinuation { done in
            _ = provider.loadFileRepresentation(forTypeIdentifier: chosenType.identifier) { url, _ in
                guard let url else { done.resume(returning: .skip); return }
                done.resume(returning: readBoundedPastedFile(at: url, fallbackName: fallbackName))
            }
        }
    }

    private func addPasted(_ providers: [NSItemProvider]) async {
        actionError = nil
        for (index, provider) in providers.enumerated() {
            guard let picture = await Self.pastedPicture(provider) else { actionError = "剪贴板里没有可用的图片"; continue }
            await conversation.addAttachment(name: "粘贴的图片-\(Int(Date().timeIntervalSince1970))-\(index + 1).\(picture.ext)", data: picture.data)
        }
    }

    private func sendPickedPhotos(_ photos: [InlinePickedPhoto]) async {
        guard !photos.isEmpty else { return }
        if conversation.replyJob != nil {
            actionError = "回复后台任务时不能附带文件"
            return
        }
        actionError = nil
        for photo in photos {
            await conversation.addAttachment(name: photo.name, data: photo.data)
        }
        if !conversation.isUploadingAttachments,
           conversation.attachments.allSatisfy({ $0.errorMessage == nil && !$0.isUploading }),
           canSend {
            await send()
        }
    }

    /// PNG and JPEG are kept as they are; other formats (HEIC, WebP, …) are converted to PNG.
    static func pastedPicture(_ provider: NSItemProvider) async -> (data: Data, ext: String)? {
        for (type, ext) in [(UTType.png, "png"), (UTType.jpeg, "jpg")] where provider.hasItemConformingToTypeIdentifier(type.identifier) {
            if let data = await load(provider, type) { return (data, ext) }
        }
        guard let data = await load(provider, .image), let png = UIImage(data: data)?.pngData() else { return nil }
        return (png, "png")
    }

    private static func load(_ provider: NSItemProvider, _ type: UTType) async -> Data? {
        await withCheckedContinuation { done in
            _ = provider.loadDataRepresentation(for: type) { data, _ in done.resume(returning: data) }
        }
    }

    private var permissionMenu: some View {
        VStack(spacing: 0) {
            ForEach(ApprovalMode.allCases) { option in
                Button { menu = nil; Task { await setMode(option) } } label: {
                    HStack(spacing: 12) {
                        Image(systemName: option == .full ? "exclamationmark.shield" : "checkmark.shield").font(.system(size: 16)).frame(width: 22)
                        Text(option.title).font(.subheadline.weight(.semibold))
                        Spacer(minLength: 8)
                        if option == mode { Image(systemName: "checkmark").font(.system(size: 14, weight: .semibold)) }
                    }
                    .foregroundStyle(Theme.foreground)
                    .padding(.horizontal, 12).padding(.vertical, 11)
                    .background(option == mode ? Theme.wash : Color.clear)
                    .contentShape(Rectangle())
                }
                .chatPress(.row)
                .accessibilityLabel(option.title).accessibilityAddTraits(option == mode ? .isSelected : [])
            }
            let rules = workspace.approvalRules(botID: conversation.botID)
            menuRow("shield", "工具权限", "", disabled: bot == nil) { menu = nil; showPolicy = true }
            if !rules.isEmpty {
                Divider().overlay(Theme.hairline)
                heading("始终允许")
                ScrollView {
                    VStack(spacing: 12) {
                        ForEach(rules) { rule in
                            HStack(spacing: 8) {
                                Text(rule.label + (rule.isActive ? "" : " · 已失效")).font(.footnote).fixedSize(horizontal: false, vertical: true)
                                Spacer(minLength: 0)
                                Button("撤销") { revokeRule(rule) }
                                    .disabled(revokingRule).accessibilityLabel("撤销授权：\(rule.label)")
                            }
                        }
                    }.padding(12)
                }.frame(maxHeight: 160)
            }
        }
        .frame(maxWidth: 300)
        .clipShape(RoundedRectangle(cornerRadius: IOSToneRadius.lg, style: .continuous))
        .iosToneFloatingSurface(radius: IOSToneRadius.lg)
        .accessibilityElement(children: .contain).accessibilityLabel("选择操作权限")
    }

    private func revokeRule(_ rule: ApprovalRule) {
        guard !revokingRule else { return }
        revokingRule = true; actionError = nil
        Task {
            defer { revokingRule = false }
            do { try await workspace.revokeApprovalRule(rule) }
            catch { actionError = coreMessage(error) }
        }
    }

    private var attachmentChips: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 8) {
                ForEach(conversation.attachments) { file in
                    if file.isVideo { IOSComposerVideoTile(file: file, conversation: conversation) { draftVideo = $0 } }
                    else if file.preview != nil { composerPicture(file) }
                    else { fileChip(file) }
                }
            }
            .padding(.horizontal, 2)
        }
    }

    private func composerPicture(_ file: PendingAttachment) -> some View {
        DraftThumbnail(id: file.id, data: file.preview) { image in pictureTile(file, image: image) }
    }

    private func pictureTile(_ file: PendingAttachment, image: UIImage?) -> some View {
        ZStack(alignment: .topTrailing) {
            if let preview = file.preview, let image {
                Button {
                    if file.canRetry {
                        Task { await conversation.retryAttachment(file) }
                    } else {
                        let imageDrafts = conversation.attachments.filter { !$0.isVideo && $0.preview != nil }
                        let items: [ImagePreviewItem] = imageDrafts.compactMap { draft in
                            guard let bytes = draft.preview, let uiImage = UIImage(data: bytes) else { return nil }
                            return ImagePreviewItem(
                                id: draft.id,
                                initialImage: uiImage,
                                initialAnimationData: bytes,
                                copyData: { bytes },
                                onDelete: { conversation.removeAttachment(draft) }
                            )
                        }
                        let idx = items.firstIndex { $0.id == file.id } ?? 0
                        if !items.isEmpty {
                            draftImage = ImagePreview(items: items, initialIndex: idx)
                        } else {
                            draftImage = ImagePreview(image: UIImage(data: preview) ?? image, animationData: preview, onDelete: { conversation.removeAttachment(file) })
                        }
                    }
                } label: {
                    ChatAnimatedImage(still: Image(uiImage: image), data: preview, contentMode: .fit, maxPixels: 192)
                        .frame(width: 96, height: 96).background(Theme.inset)
                        .clipShape(RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous).strokeBorder(file.errorMessage != nil ? Theme.danger.opacity(0.6) : Theme.hairline, lineWidth: 0.5))
                        .overlay {
                            if file.isUploading { ProgressView().controlSize(.small) }
                            else if file.errorMessage != nil {
                                VStack(spacing: 3) {
                                    Image(systemName: file.canRetry ? "arrow.clockwise.circle.fill" : "exclamationmark.circle.fill")
                                        .font(.system(size: 18)).foregroundStyle(Theme.onDanger)
                                    if file.canRetry { Text("重试").font(.caption2.weight(.semibold)).foregroundStyle(Theme.onDanger) }
                                }
                                .padding(8)
                                .background(Theme.danger.opacity(0.92), in: RoundedRectangle(cornerRadius: IOSToneRadius.sm, style: .continuous))
                            }
                        }
                }
                .chatPress()
                .accessibilityLabel(file.canRetry ? "重试上传 \(file.name)" : "查看图片 \(file.name)")
            } else { ComposerImagePlaceholder(uploading: file.isUploading) }
            Button { conversation.removeAttachment(file) } label: {
                Image(systemName: "xmark").font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(.white).frame(width: 26, height: 26)
                    .background(Color.black.opacity(0.75), in: Circle())
                    .overlay(Circle().strokeBorder(Theme.card, lineWidth: 2))
                    .frame(width: 44, height: 44, alignment: .topTrailing)
            }
            .chatPress(.icon).disabled(conversation.isSending).offset(x: 5, y: -5)
            .accessibilityLabel("移除 \(file.name)")
        }.padding(5)
    }

    private func fileChip(_ file: PendingAttachment) -> some View {
        HStack(spacing: 6) {
            if file.isUploading { ProgressView().controlSize(.small) }
            else if file.errorMessage != nil { Image(systemName: "exclamationmark.circle").foregroundStyle(Theme.danger) }
            else { Image(systemName: attachmentIcon(file.name)).foregroundStyle(Theme.muted) }
            VStack(alignment: .leading, spacing: 0) {
                Text(file.name).font(.footnote.weight(.medium)).lineLimit(1).truncationMode(.middle).frame(maxWidth: 160, alignment: .leading)
                if file.isUploading { Text("正在上传…").font(.caption2).foregroundStyle(Theme.muted) }
                else if let message = file.errorMessage {
                    if file.canRetry {
                        Button { Task { await conversation.retryAttachment(file) } } label: {
                            HStack(spacing: 3) {
                                Image(systemName: "arrow.clockwise").font(.system(size: 9))
                                Text("点击重试 · \(message)").lineLimit(1)
                            }
                            .font(.caption2).foregroundStyle(Theme.danger).frame(maxWidth: 160, alignment: .leading)
                        }
                        .buttonStyle(.plain)
                    } else {
                        Text(message).font(.caption2).foregroundStyle(Theme.danger).lineLimit(1).frame(maxWidth: 160, alignment: .leading)
                    }
                }
            }
            Button { conversation.removeAttachment(file) } label: {
                Image(systemName: "xmark").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.muted).frame(width: 24, height: 24).hitSlop()
            }
            .chatPress(.icon).disabled(conversation.isSending)
            .accessibilityLabel("移除 \(file.name)")
        }
        .padding(.leading, 10).padding(.trailing, 4).padding(.vertical, 4)
        .iosToneInset(radius: IOSToneRadius.md, stroke: file.errorMessage != nil ? Theme.danger.opacity(0.6) : nil)
    }

    // MARK: Actions

    private func toggle(_ target: ComposerMenu) { menu = menu == target ? nil : target }

    private func addFiles(_ urls: [URL]) async {
        actionError = nil
        for url in urls {
            let scoped = url.startAccessingSecurityScopedResource()
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            let name = url.lastPathComponent
            let size = (try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? 0
            if size > ChatAttachment.maxBytes(forFileName: name) {
                actionError = ChatAttachment.tooLargeMessage(forFileName: name)
                continue
            }
            guard let data = try? Data(contentsOf: url) else { actionError = "无法读取 \(name)"; continue }
            await conversation.addAttachment(name: name, data: data)
        }
    }

    private func addPhotos(_ items: [PhotosPickerItem]) async {
        actionError = nil
        for (index, item) in items.enumerated() {
            let isVideo = item.supportedContentTypes.contains { $0.conforms(to: .movie) || $0.conforms(to: .video) }
            if isVideo {
                guard let picked = try? await item.loadTransferable(type: PickedVideoMovie.self) else {
                    actionError = "无法读取所选视频"
                    continue
                }
                defer { try? FileManager.default.removeItem(at: picked.url) }
                let size = (try? picked.url.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? 0
                if size > ChatAttachment.maxVideoBytes {
                    actionError = ChatAttachment.videoTooLargeMessage
                    continue
                }
                guard let data = try? Data(contentsOf: picked.url), !data.isEmpty else {
                    actionError = "无法读取所选视频"
                    continue
                }
                let rawExt = picked.url.pathExtension.lowercased()
                let ext = ChatAttachment.videoExtensions.contains(rawExt) ? rawExt : "mov"
                await conversation.addAttachment(name: "视频-\(Int(Date().timeIntervalSince1970))-\(index + 1).\(ext)", data: data)
            } else {
                guard let data = try? await item.loadTransferable(type: Data.self) else { actionError = "无法读取所选照片"; continue }
                let ext = item.supportedContentTypes.first?.preferredFilenameExtension ?? "jpg"
                await conversation.addAttachment(name: "照片-\(Int(Date().timeIntervalSince1970))-\(index + 1).\(ext)", data: data)
            }
        }
    }

    private func setModel(_ next: String) {
        guard next != chatModel else { return }
        actionError = nil
        Task {
            do { try await workspace.setAgentModel(botID: botID, model: next) } catch { actionError = coreMessage(error) }
        }
    }

    private func setMode(_ next: ApprovalMode) async {
        guard next != mode else { return }
        actionError = nil
        do { try await workspace.setApprovalMode(botID: botID, mode: next) } catch { actionError = coreMessage(error) }
    }

    private func startNewTopic() async {
        actionError = nil
        do { try await workspace.startNewTopic(botID: botID) } catch { actionError = coreMessage(error) }
    }

    private func export() async {
        guard !exporting else { return }
        exporting = true; actionError = nil
        defer { exporting = false }
        do {
            let result = try await workspace.exportMarkdown(botID: botID)
            exportFile = SharedFile(url: try TempFiles.write(Data(result.content.utf8), name: result.filename, fallback: "NexBot-对话.md"))
        } catch { actionError = coreMessage(error) }
    }

    private func insert(_ bot: Bot) {
        guard let fragment = mentionFragment else { return }
        conversation.draft = String(conversation.draft.dropLast(fragment.count)) + bot.name + " "
    }

    private func send() async {
        guard canSend else { return }
        submitting = true
        defer { submitting = false }
        let keepKeyboard = composerFocused
        menu = nil; actionError = nil
        let submittedDraft = conversation.draft
        let submittedCards = textCards
        let submittedNotes = notes
        let combined = PastedTextCard.combine(draft: submittedDraft, cards: submittedCards)
        let withNotes = CliNote.formatForSend(submittedNotes, body: combined)
        let hasText = !withNotes.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        let replying = conversation.replyJob != nil
        let text = hasText ? (replying ? "" : quote?.prefix ?? "") + withNotes : ""
        let preserveWS = !submittedCards.isEmpty
        if await conversation.send(text: text, preserveWhitespace: preserveWS) {
            if conversation.draft == submittedDraft {
                conversation.draft = ""
            }
            if !submittedCards.isEmpty {
                let sentIds = Set(submittedCards.map(\.id))
                textCards.removeAll { sentIds.contains($0.id) }
                if let previewId = previewingPastedCard?.id, sentIds.contains(previewId) {
                    previewingPastedCard = nil
                }
            }
            if !submittedNotes.isEmpty {
                let sentNoteIds = Set(submittedNotes.map(\.id))
                notes.removeAll { sentNoteIds.contains($0.id) }
                for id in sentNoteIds { AgentNoteAnchorCache.shared.remove(id) }
            }
            if !replying { quote = nil }
        }
        if keepKeyboard { composerFocused = true }
    }

    private func stopAll() async {
        stopping = true
        defer { stopping = false }
        for task in tasks where task.status != "cancelling" { try? await workspace.cancelTask(task.id) }
    }
}

private struct IOSComposerVideoTile: View {
    let file: PendingAttachment
    let conversation: ConversationStore
    let onOpenVideo: (ChatVideoPreview) -> Void
    @State private var info: VideoPreviewInfo?

    var body: some View {
        ZStack(alignment: .topTrailing) {
            Button {
                if file.canRetry {
                    Task { await conversation.retryAttachment(file) }
                } else if let data = file.preview, let url = try? VideoPreviewInfo.writeTempVideo(data: data, name: file.name) {
                    onOpenVideo(ChatVideoPreview(url: url, name: file.name, cleanupURL: true, delete: {
                        conversation.removeAttachment(file)
                    }))
                }
            } label: {
                ZStack {
                    if let cgImage = info?.thumbnail {
                        Image(cgImage, scale: 1, label: Text(file.name))
                            .resizable()
                            .scaledToFill()
                    } else {
                        Color.black.opacity(0.85)
                            .overlay { Image(systemName: "film").font(.system(size: 18)).foregroundStyle(.white.opacity(0.7)) }
                    }
                    if !file.isUploading && file.errorMessage == nil {
                        VideoThumbnailBadge(compact: true)
                    }
                }
                .frame(width: 96, height: 96)
                .clipShape(RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous).strokeBorder(file.errorMessage != nil ? Theme.danger.opacity(0.6) : Theme.hairline, lineWidth: 0.5))
                .overlay {
                    if file.isUploading {
                        ProgressView().controlSize(.small)
                    } else if file.errorMessage != nil {
                        VStack(spacing: 3) {
                            Image(systemName: file.canRetry ? "arrow.clockwise.circle.fill" : "exclamationmark.circle.fill")
                                .font(.system(size: 18)).foregroundStyle(Theme.onDanger)
                            if file.canRetry { Text("重试").font(.caption2.weight(.semibold)).foregroundStyle(Theme.onDanger) }
                        }
                        .padding(8)
                        .background(Theme.danger.opacity(0.92), in: RoundedRectangle(cornerRadius: IOSToneRadius.sm, style: .continuous))
                    }
                }
            }
            .chatPress()
            .accessibilityLabel(file.canRetry ? "重试上传 \(file.name)" : "预览视频 \(file.name)")

            Button { conversation.removeAttachment(file) } label: {
                Image(systemName: "xmark").font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(.white).frame(width: 26, height: 26)
                    .background(Color.black.opacity(0.75), in: Circle())
                    .overlay(Circle().strokeBorder(Theme.card, lineWidth: 2))
                    .frame(width: 44, height: 44, alignment: .topTrailing)
            }
            .chatPress(.icon).disabled(conversation.isSending).offset(x: 5, y: -5)
            .accessibilityLabel("移除 \(file.name)")
        }
        .padding(5)
        .task(id: file.id) {
            guard let bytes = file.preview else { return }
            let result = await VideoPreviewInfo.load(data: bytes, name: file.name, maxDimension: 240)
            if !Task.isCancelled { info = result }
        }
    }
}

private struct ComposerImagePlaceholder: View {
    let uploading: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var pulse = false

    var body: some View {
        RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous)
            .fill(Theme.inset)
            .frame(width: 96, height: 96)
            .overlay {
                if uploading { ProgressView().controlSize(.small) }
                else { Image(systemName: "photo").font(.system(size: 16)).foregroundStyle(Theme.muted) }
            }
            .opacity(uploading && pulse && !reduceMotion ? 0.45 : 1)
            .animation(uploading && !reduceMotion ? .easeInOut(duration: 1.05).repeatForever(autoreverses: true) : nil, value: pulse)
            .onAppear { if uploading && !reduceMotion { pulse = true } }
    }
}

/// Decodes a draft picture once, at tile size and off the main thread. The composer is rebuilt for every typed character;
/// creating the picture from its bytes there decoded a full camera photo each time.
private struct DraftThumbnail<Content: View>: View {
    let id: String
    let data: Data?
    @ViewBuilder let content: (UIImage?) -> Content
    @State private var image: UIImage?

    var body: some View {
        content(image)
            .task(id: id) {
                guard image == nil, let data else { return }
                image = await DraftThumbnailDecoder.decode(data)
            }
    }
}

private enum DraftThumbnailDecoder {
    /// 96 pt at 3x.
    nonisolated static func decode(_ data: Data) async -> UIImage? {
        guard let source = CGImageSourceCreateWithData(data as CFData, nil),
              let image = CGImageSourceCreateThumbnailAtIndex(source, 0, [
                  kCGImageSourceCreateThumbnailFromImageAlways: true,
                  kCGImageSourceCreateThumbnailWithTransform: true,
                  kCGImageSourceThumbnailMaxPixelSize: 288,
                  kCGImageSourceShouldCacheImmediately: true,
              ] as CFDictionary) else { return nil }
        return UIImage(cgImage: image)
    }
}
