import SwiftUI
import PhotosUI
import UniformTypeIdentifiers
import NexClientKit

/// A message the next send quotes.
struct QuoteDraft: Equatable {
    var author: String
    var text: String
    /// `> {author}：{text, whitespace collapsed, first 140 characters}` followed by a blank line.
    var prefix: String {
        let flat = text.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        return "> \(author)：\(flat.prefix(140))\n\n"
    }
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
    @Binding var menu: ComposerMenu?
    @Environment(Navigation.self) private var nav
    @StateObject private var dictation = DictationController()
    private var dictating: Bool { dictation.isActive }
    private var canDictationSend: Bool { hasModel && !workspace.isSavingAgentModel(botID) && !conversation.isSending && !conversation.isUploadingAttachments }
    @State private var stopping = false
    @State private var showMentionsDismissed = false
    @State private var showFiles = false
    @State private var showPhotos = false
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
    @State private var suppressPasteDetect = false
    @State private var lastDraftBotID = ""
    @State private var revokingRule = false
    @FocusState private var composerFocused: Bool

    private var hasModel: Bool { workspace.state?.config != nil }
    private var canSend: Bool {
        let hasBody = conversation.canSend || (!conversation.isSending && !conversation.isUploadingAttachments && !textCards.isEmpty)
        return !dictating && hasBody && hasModel && !workspace.isSavingAgentModel(botID)
    }
    private var bot: Bot? { workspace.bot(botID) }
    /// The assistant's own model; empty while it follows the default.
    private var chatModel: String { bot?.selectedModel ?? "" }
    private var mode: ApprovalMode { bot?.approvalMode ?? .full }
    private var tasks: [AgentTask] { workspace.state?.unfinishedTasks(botID: botID) ?? [] }
    private var showStop: Bool {
        !tasks.isEmpty && conversation.draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && conversation.attachments.isEmpty && textCards.isEmpty
    }
    private var allCancelling: Bool { !tasks.isEmpty && tasks.allSatisfy { $0.status == "cancelling" } }
    private var errorText: String? { conversation.sendError ?? actionError }

    /// The `@fragment` at the end of the draft (`(?:^|\s)@([^\s@]*)$`).
    private var mentionFragment: String? {
        conversation.draft.firstMatch(of: /(?:^|\s)@([^\s@]*)$/).map { String($0.output.1) }
    }
    private var mentionCandidates: [Bot] {
        guard let fragment = mentionFragment, !showMentionsDismissed else { return [] }
        return workspace.bots.filter { $0.id != botID && (fragment.isEmpty || $0.name.localizedCaseInsensitiveContains(fragment)) }
    }

    var body: some View {
        VStack(spacing: 6) {
            if let error = errorText {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text(error).font(.footnote).foregroundStyle(Theme.danger).frame(maxWidth: .infinity, alignment: .leading)
                    if case .acceptedSyncFailed = conversation.sendStatus {
                        Button("重新同步") { Task { await workspace.refresh() } }
                            .font(.footnote.weight(.medium))
                            .buttonStyle(.plain)
                            .foregroundStyle(Theme.primary)
                    } else if conversation.sendStatus != nil && canSend {
                        Button("重试") { Task { await send() } }
                            .font(.footnote.weight(.medium))
                            .buttonStyle(.plain)
                            .foregroundStyle(Theme.primary)
                    }
                }
            }
            if !mentionCandidates.isEmpty { mentionList }
            if let job = conversation.replyJob { replyBar(job) }
            if let quote { quoteBar(quote) }
            if menu == .add { addMenu.transition(.opacity) }
            if menu == .permissions { permissionMenu.frame(maxWidth: .infinity, alignment: .leading).transition(.opacity) }
            VStack(spacing: 4) {
                if !textCards.isEmpty {
                    PastedTextCardStrip(
                        cards: textCards,
                        surface: .chat,
                        selectedID: previewingPastedCard?.id,
                        disabled: conversation.isSending,
                        onPreview: { previewingPastedCard = $0 },
                        onShowInInput: { card in
                            suppressPasteDetect = true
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
                DictationComposerMorph(controller: dictation, accent: Theme.brand, canSend: canDictationSend) {
                    VStack(spacing: 0) {
                        TextField(conversation.replyJob.map { "回复后台任务：\($0.title)" } ?? "给 \(botName) 发消息…", text: $conversation.draft, axis: .vertical)
                            .focused($composerFocused)
                            .lineLimit(2...6)
                            .textFieldStyle(.plain)
                            .font(.system(size: 14))
                            .frame(minHeight: 34, alignment: .topLeading)
                            .padding(.horizontal, 14).padding(.top, 10).padding(.bottom, 2)
                            .accessibilityLabel("发送给 Agent 的消息")
                            .onChange(of: conversation.draft) { oldText, newText in
                                showMentionsDismissed = false
                                menu = nil
                                if suppressPasteDetect {
                                    suppressPasteDetect = false
                                } else if lastDraftBotID == botID, !dictating,
                                          let pasted = PastedTextCard.detectInsertedPaste(old: oldText, new: newText) {
                                    suppressPasteDetect = true
                                    conversation.draft = oldText
                                    textCards.append(PastedTextCard(text: pasted))
                                }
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
                        HStack(spacing: 8) {
                            Button { toggle(.add) } label: {
                                ComposerAddIcon()
                                    .foregroundStyle(menu == .add ? Theme.foreground : Theme.muted)
                                    .background(menu == .add ? Theme.wash : .clear, in: Circle())
                            }
                            .buttonStyle(.plain)
                            .disabled(conversation.isSending || conversation.isUploadingAttachments)
                            .accessibilityLabel("添加文件或指令")
                            Spacer(minLength: 8)
                            Button { menu = nil; showModels = true } label: {
                                ComposerModelLabel(workspace: workspace, bot: bot)
                            }
                            .buttonStyle(.plain).disabled(bot == nil || conversation.isSending)
                            ComposerContextControl(workspace: workspace, conversation: conversation, bot: bot)
                            DictationButton(controller: dictation, client: workspace.client, draft: $conversation.draft,
                                            disabled: workspace.connection != .connected || conversation.isSending,
                                            onSend: { Task { await send() } }) { actionError = $0 }
                                .id([botID, conversation.replyJob?.id ?? ""])
                            // While the agent works and nothing is typed, the send key stops it (web composer).
                            if showStop {
                                Button { Task { await stopAll() } } label: {
                                    Image(systemName: "stop.circle.fill").font(.system(size: 26))
                                        .frame(width: 36, height: 36)
                                        .foregroundStyle(Theme.nexAgentInk)
                                }
                                .buttonStyle(.plain)
                                .disabled(stopping || allCancelling || workspace.connection == .resyncing)
                                .accessibilityLabel("停止任务")
                            } else {
                                Button { Task { await send() } } label: {
                                    Group {
                                        if conversation.isSending { ProgressView() }
                                        else { Image(systemName: "arrow.up.circle.fill").font(.system(size: 26)) }
                                    }
                                    .frame(width: 36, height: 36)
                                    .foregroundStyle(canSend ? Theme.nexAgentSolid : Theme.offline)
                                }
                                .buttonStyle(.plain).disabled(!canSend)
                                .accessibilityLabel("发送消息")
                            }
                        }
                        .padding(.horizontal, 10).padding(.bottom, 8)
                    }
                }
            }
            .messageComposerSurface(focused: composerFocused, dictation: dictation)
            .onChange(of: [botID, conversation.replyJob?.id ?? ""]) { dictation.cancel() }
            .modifier(ChatComposerCompanions(state: workspace.companionState(of: botID)))
        }
        .padding(.horizontal, 12).padding(.vertical, 8)
        .animation(.easeOut(duration: 0.12), value: menu)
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
                suppressPasteDetect = true
                conversation.draft = $0.adding(to: conversation.draft)
            }
        }
        .sheet(isPresented: $showRoutine) {
            NavigationStack {
                VStack(alignment: .leading, spacing: 0) {
                    RoutineSentenceView(workspace: workspace, botID: botID) { showRoutine = false }
                    Spacer(minLength: 0)
                }
                .background(Theme.background)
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
        }
        .sheet(item: $previewingPastedCard) { card in
            PastedTextPreviewPane(
                card: card,
                surface: .chat,
                onShowInInput: {
                    suppressPasteDetect = true
                    conversation.draft = PastedTextCard.appendToDraft(conversation.draft, cardText: card.text)
                    textCards.removeAll { $0.id == card.id }
                    previewingPastedCard = nil
                    composerFocused = true
                },
                onClose: { previewingPastedCard = nil }
            )
            .presentationDetents([.medium, .large])
            .presentationDragIndicator(.visible)
        }
        .onAppear {
            lastDraftBotID = botID
            textCards = IOSPastedTextDrafts.cards[botID] ?? []
        }
        .onChange(of: botID) { _, next in
            lastDraftBotID = next
            textCards = IOSPastedTextDrafts.cards[next] ?? []
            previewingPastedCard = nil
        }
        .onChange(of: textCards) { _, value in
            IOSPastedTextDrafts.cards[botID] = value.isEmpty ? nil : value
        }
        .sheet(isPresented: $showModels) {
            ChatModelSheet(workspace: workspace, botID: botID, onError: { actionError = $0 }, composer: true)
                .presentationDetents([.medium, .large]).presentationDragIndicator(.visible)
        }
        .sheet(isPresented: $showPolicy) { PolicyEditorSheet(workspace: workspace, botID: botID) }
        .sheet(item: $exportFile) { file in ShareSheet(url: file.url).presentationDetents([.medium, .large]) }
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


    /// 回复后台任务: the next send goes to that job, not to the main chat.
    private func replyBar(_ job: JobReplyTarget) -> some View {
        HStack(spacing: 8) {
            Rectangle().fill(Theme.identityAccent).frame(width: 3)
            Text("回复后台任务：\(job.title)").font(.caption.weight(.semibold)).foregroundStyle(Theme.identityAccent).lineLimit(1)
            Spacer(minLength: 4)
            Button { conversation.replyJob = nil } label: { Image(systemName: "xmark.circle.fill").foregroundStyle(Theme.muted).frame(width: 28, height: 28) }
                .buttonStyle(.plain).accessibilityLabel("取消回复")
        }
        .padding(.horizontal, 10).padding(.vertical, 6)
        .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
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
            Button { self.quote = nil } label: { Image(systemName: "xmark.circle.fill").foregroundStyle(Theme.muted).frame(width: 28, height: 28) }
                .buttonStyle(.plain).accessibilityLabel("取消引用")
        }
        .padding(.horizontal, 10).padding(.vertical, 6)
        .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .fixedSize(horizontal: false, vertical: true)
    }

    private var mentionList: some View {
        VStack(spacing: 0) {
            ForEach(mentionCandidates.prefix(5)) { bot in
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
                .buttonStyle(.plain)
            }
        }
        .cardStyle(radius: 12)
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
        .buttonStyle(.plain)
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
            heading("指令")
            menuRow("book", "技能", disabled: bot == nil) { menu = nil; showSkills = true }
            menuRow("alarm", "定时任务", "routine", disabled: bot == nil) { menu = nil; showRoutine = true }
            menuRow("cpu", "模型", "model", disabled: bot == nil || conversation.isSending) { menu = nil; showModels = true }
            menuRow(mode == .full ? "exclamationmark.shield" : "checkmark.shield", "权限", "permission", value: mode.title, disabled: bot == nil) { menu = .permissions }
            menuRow("plus.bubble", "新话题", "topic", disabled: conversation.messages.isEmpty || bot == nil) { menu = nil; Task { await startNewTopic() } }
            menuRow("square.and.arrow.down", "导出对话", "export", value: exporting ? "导出中…" : "Markdown", disabled: conversation.messages.isEmpty || exporting) { menu = nil; Task { await export() } }
        }
        .padding(.bottom, 4)
        .cardStyle(radius: 16)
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

    private func addPasted(_ providers: [NSItemProvider]) async {
        actionError = nil
        for (index, provider) in providers.enumerated() {
            guard let picture = await Self.pastedPicture(provider) else { actionError = "剪贴板里没有可用的图片"; continue }
            await conversation.addAttachment(name: "粘贴的图片-\(Int(Date().timeIntervalSince1970))-\(index + 1).\(picture.ext)", data: picture.data)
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
                    .background(option == mode ? Theme.secondary : .clear)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel(option.title).accessibilityAddTraits(option == mode ? .isSelected : [])
            }
            let rules = workspace.approvalRules(botID: conversation.botID)
            menuRow("shield", "工具权限", "", disabled: bot == nil) { menu = nil; showPolicy = true }
            if !rules.isEmpty {
                Divider()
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
        .cardStyle(radius: 16)
        .clipShape(RoundedRectangle(cornerRadius: 16, style: .continuous))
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
        ZStack(alignment: .topTrailing) {
            if let preview = file.preview, let image = UIImage(data: preview) {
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
                            draftImage = ImagePreview(image: image, animationData: preview, onDelete: { conversation.removeAttachment(file) })
                        }
                    }
                } label: {
                    ChatAnimatedImage(still: Image(uiImage: image), data: preview, contentMode: .fit, maxPixels: 192)
                        .frame(width: 96, height: 96).background(Theme.secondary)
                        .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).stroke(file.errorMessage != nil ? Theme.danger.opacity(0.6) : Theme.border))
                        .overlay {
                            if file.isUploading { ProgressView().controlSize(.small) }
                            else if file.errorMessage != nil {
                                VStack(spacing: 3) {
                                    Image(systemName: file.canRetry ? "arrow.clockwise.circle.fill" : "exclamationmark.circle.fill")
                                        .font(.system(size: 18)).foregroundStyle(.white)
                                    if file.canRetry { Text("重试").font(.caption2.weight(.semibold)).foregroundStyle(.white) }
                                }
                                .padding(8)
                                .background(Theme.danger.opacity(0.85), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                            }
                        }
                }
                .buttonStyle(.plain)
                .accessibilityLabel(file.canRetry ? "重试上传 \(file.name)" : "查看图片 \(file.name)")
            } else { ComposerImagePlaceholder(uploading: file.isUploading) }
            Button { conversation.removeAttachment(file) } label: {
                Image(systemName: "xmark").font(.system(size: 10, weight: .bold))
                    .foregroundStyle(.white).frame(width: 26, height: 26)
                    .background(Color(white: 0.13), in: Circle())
                    .overlay(Circle().strokeBorder(Theme.card, lineWidth: 2))
            }
            .buttonStyle(.plain).disabled(conversation.isSending).offset(x: 5, y: -5)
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
                Image(systemName: "xmark").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.muted).frame(width: 24, height: 24)
            }
            .buttonStyle(.plain).disabled(conversation.isSending)
            .accessibilityLabel("移除 \(file.name)")
        }
        .padding(.leading, 10).padding(.trailing, 4).padding(.vertical, 4)
        .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).stroke(file.errorMessage != nil ? Theme.danger.opacity(0.6) : .clear))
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
        let keepKeyboard = composerFocused
        menu = nil; actionError = nil
        let submittedDraft = conversation.draft
        let submittedCards = textCards
        let combined = PastedTextCard.combine(draft: submittedDraft, cards: submittedCards)
        let hasText = !combined.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        let replying = conversation.replyJob != nil
        let text = hasText ? (replying ? "" : quote?.prefix ?? "") + combined : ""
        let preserveWS = !submittedCards.isEmpty
        if await conversation.send(text: text, preserveWhitespace: preserveWS) {
            if conversation.draft == submittedDraft {
                suppressPasteDetect = true
                conversation.draft = ""
            }
            if !submittedCards.isEmpty {
                let sentIds = Set(submittedCards.map(\.id))
                textCards.removeAll { sentIds.contains($0.id) }
                if let previewId = previewingPastedCard?.id, sentIds.contains(previewId) {
                    previewingPastedCard = nil
                }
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
                .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).stroke(file.errorMessage != nil ? Theme.danger.opacity(0.6) : Theme.border))
                .overlay {
                    if file.isUploading {
                        ProgressView().controlSize(.small)
                    } else if file.errorMessage != nil {
                        VStack(spacing: 3) {
                            Image(systemName: file.canRetry ? "arrow.clockwise.circle.fill" : "exclamationmark.circle.fill")
                                .font(.system(size: 18)).foregroundStyle(.white)
                            if file.canRetry { Text("重试").font(.caption2.weight(.semibold)).foregroundStyle(.white) }
                        }
                        .padding(8)
                        .background(Theme.danger.opacity(0.85), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    }
                }
            }
            .buttonStyle(.plain)
            .accessibilityLabel(file.canRetry ? "重试上传 \(file.name)" : "预览视频 \(file.name)")

            Button { conversation.removeAttachment(file) } label: {
                Image(systemName: "xmark").font(.system(size: 10, weight: .bold))
                    .foregroundStyle(.white).frame(width: 26, height: 26)
                    .background(Color(white: 0.13), in: Circle())
                    .overlay(Circle().strokeBorder(Theme.card, lineWidth: 2))
            }
            .buttonStyle(.plain).disabled(conversation.isSending).offset(x: 5, y: -5)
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
    @State private var pulse = false

    var body: some View {
        RoundedRectangle(cornerRadius: 12, style: .continuous)
            .fill(Theme.secondary)
            .frame(width: 96, height: 96)
            .overlay {
                if uploading { ProgressView().controlSize(.small) }
                else { Image(systemName: "photo").font(.system(size: 16)).foregroundStyle(Theme.muted) }
            }
            .opacity(uploading && pulse ? 0.45 : 1)
            .animation(uploading ? .easeInOut(duration: 1.05).repeatForever(autoreverses: true) : nil, value: pulse)
            .onAppear { if uploading { pulse = true } }
    }
}
