import SwiftUI
import UniformTypeIdentifiers
import NexClientKit

private struct GroupDownload: Decodable, Sendable { let data: Data }
private struct GroupDocument: FileDocument {
    static var readableContentTypes: [UTType] { [.data] }
    var data: Data
    init(_ data: Data) { self.data = data }
    init(configuration: ReadConfiguration) throws {
        guard let data = configuration.file.regularFileContents else { throw CocoaError(.fileReadCorruptFile) }
        self.data = data
    }
    func fileWrapper(configuration: WriteConfiguration) throws -> FileWrapper { FileWrapper(regularFileWithContents: data) }
}

struct NativeGroupPanel: View {
    let workspace: WorkspaceStore
    @Environment(\.dismiss) private var dismiss
    @State private var groupID: String
    @State private var before: Int?
    @State private var history: NativeGroupHistory?
    @State private var messageSelection: Set<String>?
    @State private var actionMessageID: String?
    @State private var editing: NativeGroup?
    @State private var draft = ""
    @FocusState private var composerFocused: Bool
    @StateObject private var dictation = DictationController()
    private var dictating: Bool { dictation.isActive }
    @State private var targets: [String] = []
    @State private var reply: NativeGroupMessage?
    @State private var assigning: NativeGroupMessage?
    @State private var discussion = false
    @State private var summarizer = ""
    @State private var attachments: [NativeGroupFile] = []
    @State private var importing = false
    @State private var exporting = false
    @State private var document: GroupDocument?
    @State private var filename = ""
    @State private var busy = false
    @State private var mutation = NativeGroupMutation()
    @State private var errorText = ""
    @State private var lastSendFailed = false
    @State private var loadError = ""
    @State private var revision = 0
    @State private var optimisticMessages: [(afterSeq: Int, message: NativeGroupMessage)] = []
    @State private var scrollToBottomTick = 0
    @State private var following = true
    @Environment(\.scenePhase) private var phase

    init(workspace: WorkspaceStore, target: NativeGroupTarget) {
        self.workspace = workspace
        _groupID = State(initialValue: target.id)
        _before = State(initialValue: target.seq.map { $0 + 1 })
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Button(editing == nil ? "关闭" : "返回") { if editing == nil { dismiss() } else { editing = nil } }
                Spacer()
                if let group = history?.group {
                    NativeGroupAvatar(workspace: workspace, members: group.memberIds, size: 30)
                    Button { editing = group } label: {
                        VStack(alignment: .leading) {
                            Text(group.name).font(.headline).lineLimit(1)
                            Text("\(group.memberIds.count + 1) 位成员").font(.caption2).foregroundStyle(.secondary)
                        }
                    }.buttonStyle(.plain)
                } else if groupID.isEmpty { Text("新建群组").font(.headline) }
                Spacer()
                if let group = history?.group, editing == nil {
                    Button { editing = group } label: { Image(systemName: "ellipsis.circle") }.accessibilityLabel("群资料")
                }
            }.padding()
            Divider()
            if groupID.isEmpty || editing != nil {
                NativeGroupEditor(workspace: workspace, group: editing) { id in
                    guard let id else { dismiss(); return }
                    editing = nil
                    groupID = id
                    revision += 1
                }
            } else if let history {
                messages(history)
                Divider()
                if messageSelection != nil {
                    ChatSelectionBar(workspace: workspace, groupID: groupID, selection: $messageSelection) { ids in
                        self.history?.messages.removeAll { ids.contains($0.id) }
                        if let reply, ids.contains(reply.id) { self.reply = nil }
                        if let assigning, ids.contains(assigning.id) { self.assigning = nil }
                        revision += 1
                    }
                } else if history.group.archived { Text("已归档").padding() } else { composer(history) }
            } else if loadError.isEmpty {
                ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            if !errorText.isEmpty || !loadError.isEmpty {
                HStack(spacing: 8) {
                    Text(errorText.isEmpty ? loadError : errorText).font(.footnote).foregroundStyle(.red)
                    if lastSendFailed && !errorText.isEmpty && !busy && canSubmitSend {
                        Button("重试") { send() }
                            .font(.footnote.weight(.medium))
                            .buttonStyle(.plain)
                            .foregroundStyle(Theme.brand)
                    }
                }
                .padding(8)
            }
        }
        #if os(macOS)
        .frame(minWidth: 540, idealWidth: 680, minHeight: 480, idealHeight: 670)
        #endif
        .onChange(of: workspace.pendingGeneration ?? workspace.sync) { previous, next in
            guard let previous, let next, previous.privacyEpoch != next.privacyEpoch else { return }
            let removed = next.removedMessages(after: previous)
            if !removed.isEmpty {
                history?.messages.removeAll { removed.contains($0.id) }
                if let reply, removed.contains(reply.id) { self.reply = nil }
                if let assigning, removed.contains(assigning.id) { self.assigning = nil }
            }
            revision += 1
        }
        .task(id: "\(groupID)|\(before ?? 0)|\(revision)|\(phase == .active)") {
            guard !groupID.isEmpty, phase == .active else { return }
            repeat {
                do {
                    var fields: GroupFields = ["groupId": .string(groupID)]
                    if let before { fields["before"] = .number(Double(before)) }
                    let page = try await groupRequest(workspace, "history", fields, as: NativeGroupHistory.self)
                    try Task.checkCancellation()
                    if history != page { history = page }
                    if !optimisticMessages.isEmpty {
                        optimisticMessages.removeAll { opt in
                            page.messages.contains { $0.senderId == nil && $0.seq > opt.afterSeq && $0.content == opt.message.content }
                        }
                    }
                    loadError = ""
                    if before == nil, let last = page.messages.last?.seq, page.group.readSeq < last {
                        try await workspace.client.post("/api/groups/read", body: ["groupId": .string(groupID), "seq": .number(Double(last))] as GroupFields)
                    }
                } catch {
                    if Task.isCancelled { return }
                    if [401, 403, 404].contains((error as? CoreError)?.status ?? 0) { history = nil; editing = nil }
                    loadError = error.localizedDescription
                }
                try? await Task.sleep(for: .seconds(4))
            } while !Task.isCancelled
        }
        .fileImporter(isPresented: $importing, allowedContentTypes: [.data]) { result in
            do { upload(try result.get()) } catch { errorText = error.localizedDescription }
        }
        .fileExporter(isPresented: $exporting, document: document, contentType: .data, defaultFilename: filename) { result in
            if case .failure(let error) = result { errorText = error.localizedDescription }
        }
    }

    private func name(_ id: String) -> String { workspace.bots.first { $0.id == id }?.name ?? "已离群助手" }

    private func displayedMessages(_ page: NativeGroupHistory) -> [NativeGroupMessage] {
        guard !optimisticMessages.isEmpty else { return page.messages }
        let pending = optimisticMessages.compactMap { opt -> NativeGroupMessage? in
            page.messages.contains { $0.senderId == nil && $0.seq > opt.afterSeq && $0.content == opt.message.content } ? nil : opt.message
        }
        return pending.isEmpty ? page.messages : page.messages + pending
    }

    private func messages(_ page: NativeGroupHistory) -> some View {
        let items = displayedMessages(page)
        return ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 12) {
                    if page.hasMore, let seq = page.messages.first?.seq {
                        Button("较早消息") { before = seq }
                    }
                    if before != nil { Button("返回最新消息") { before = nil; following = true } }
                    ForEach(items) { message in
                        VStack(alignment: .leading, spacing: 4) {
                            HStack {
                                if let bot = workspace.bots.first(where: { $0.id == message.senderId }) {
                                    AgentAvatar(appearance: .of(bot, firstID: workspace.firstCreatedBotID), size: 22)
                                }
                                Text(message.author).font(.caption.weight(.bold))
                            }
                            if let quote = message.quoteId {
                                Button {
                                    if items.contains(where: { $0.id == quote }) { following = false; proxy.scrollTo(quote, anchor: .center) }
                                    else { jump(to: quote) }
                                } label: {
                                    Text("↩ " + (items.first { $0.id == quote }?.content ?? "查看引用原文"))
                                        .lineLimit(1).font(.caption)
                                }
                            }
                            if !message.mentions.isEmpty { Text(message.mentions.map { "@" + name($0) }.joined(separator: " ")).foregroundStyle(Theme.brand) }
                            if !message.content.isEmpty { Text(message.content).textSelection(.enabled) }
                            ForEach(message.files) { file in
                                Button { download(file) } label: { Label(file.name, systemImage: "paperclip") }
                            }
                            messageActions(message, page)
                        }
                        .chatActionTrigger(message.id, active: $actionMessageID)
                        .chatSelectable(message.id, selection: $messageSelection).id(message.id)
                    }
                    Color.clear.frame(height: 1).id("group-bottom")
                        .onAppear { following = true }
                        .onDisappear { following = false }
                }.padding().frame(maxWidth: .infinity, alignment: .leading)
            }
            .defaultScrollAnchor(.bottom)
            .onTapGesture { actionMessageID = nil }
            .onChange(of: messageSelection != nil) { actionMessageID = nil }
            .onChange(of: groupID) { actionMessageID = nil }
            .onChange(of: scrollToBottomTick) { _, _ in
                following = true
                proxy.scrollTo("group-bottom", anchor: .bottom)
            }
            .onChange(of: items.last?.id) { _, _ in
                if following { proxy.scrollTo("group-bottom", anchor: .bottom) }
            }
        }
    }

    @ViewBuilder private func messageActions(_ m: NativeGroupMessage, _ page: NativeGroupHistory) -> some View {
        HStack {
            let labels = ["pending": "Jev 正在选人", "choose": "请选择回复助手", "manual": "请 @ 助手", "stopped": "已停止"]
            if let note = m.note.isEmpty ? labels[m.route] : m.note { Text(note).foregroundStyle(.secondary) }
            if !page.group.archived {
                if actionMessageID == m.id {
                    Button("引用") { actionMessageID = nil; reply = m; assigning = nil }
                }
                if m.senderId == nil && ["manual", "quiet", "pending", "choose"].contains(m.route) {
                    Button("补 @") { assigning = m; reply = nil; targets = []; discussion = false }
                }
            }
        }.font(.caption)
        let deliveries = page.deliveries.filter { $0.messageId == m.id }
        ForEach(deliveries) { delivery in
            HStack {
                Text("\(name(delivery.botId)) · \(delivery.label) \(delivery.detail)").foregroundStyle(.secondary)
                if delivery.status == "failed" { Button("重试") { action("retry", m, delivery) } }
                if delivery.status == "paused" { Button("继续") { action("resume", m, delivery) } }
                if ["running", "paused", "queued", "awaiting_approval", "needs_reconciliation"].contains(delivery.status) {
                    Button("停止") { action("stop", m, delivery) }
                }
                if delivery.stage == "summary" && delivery.status == "waiting" {
                    Button("汇总已有回复") { action("summarize", m) }
                }
            }.font(.caption).disabled(busy || page.group.archived)
        }
        if m.route == "pending" || deliveries.contains(where: { ["running", "paused", "queued", "awaiting_approval", "needs_reconciliation", "waiting"].contains($0.status) }) {
            Button("停止本轮") { action("stop", m) }.font(.caption).disabled(busy || page.group.archived)
        }
    }

    private func composer(_ page: NativeGroupHistory) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            if let reference = assigning ?? reply {
                HStack {
                    Text((assigning == nil ? "引用 · " : "指定接手助手 · ") + reference.content).lineLimit(1)
                    Button("取消") { assigning = nil; reply = nil }
                }.font(.caption)
            }
            if !targets.isEmpty { Text(targets.map { "@" + name($0) }.joined(separator: " ")).font(.caption).foregroundStyle(Theme.brand) }
            ForEach(attachments) { file in Button(file.name + " ×") { attachments.removeAll { $0.id == file.id } } }
            DictationComposerMorph(controller: dictation, accent: Theme.brand, canSend: !busy && (!discussion || (!summarizer.isEmpty && !targets.isEmpty))) {
                VStack(alignment: .leading, spacing: 6) {
                    if assigning == nil {
                        TextField(page.manualOnly ? "自动分配暂不可用，请 @ 助手" : "发消息或 @ 助手", text: $draft, axis: .vertical)
                            .focused($composerFocused)
                            .lineLimit(1...5).textFieldStyle(.roundedBorder)
                            .dictationHoldField(
                                controller: dictation,
                                client: workspace.client,
                                draft: $draft,
                                focused: composerFocused,
                                disabled: busy,
                                onTapToType: { composerFocused = true },
                                onSend: send,
                                onError: { errorText = $0 }
                            )
                    }
                    if discussion {
                        Picker("汇总人", selection: $summarizer) {
                            Text("选择助手").tag("")
                            ForEach(page.group.memberIds, id: \.self) { Text(name($0)).tag($0) }
                        }
                    }
                    if draft.hasSuffix("@") || assigning != nil || discussion {
                        ScrollView(.horizontal) {
                            HStack { ForEach(page.group.memberIds, id: \.self) { id in Button(memberLabel(id)) { toggle(id) } } }
                        }
                    }
                    HStack {
                        Menu {
                            ForEach(page.group.memberIds, id: \.self) { id in Button(memberLabel(id)) { toggle(id) } }
                        } label: { Image(systemName: "at") }.accessibilityLabel("点名助手")
                        if assigning == nil {
                            Button { importing = true } label: { Image(systemName: "paperclip") }.accessibilityLabel("添加群文件")
                                .disabled(attachments.count >= 5)
                            Button(discussion ? "取消讨论" : "讨论一轮") { discussion.toggle() }
                        }
                        Spacer()
                        if assigning == nil {
                            DictationButton(controller: dictation, client: workspace.client, draft: $draft, disabled: busy, onSend: send) { errorText = $0 }.id(groupID)
                        }
                        Button("发送") { send() }
                            .disabled(dictating)
                            .disabled(assigning != nil ? targets.isEmpty : (draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && attachments.isEmpty) || (discussion && (summarizer.isEmpty || targets.isEmpty)))
                    }
                }
            }
            .dictationComposerChrome(controller: dictation, accent: Theme.brand, cornerRadius: 16)
            .onChange(of: groupID) { dictation.cancel() }
            .onChange(of: assigning?.id) { dictation.cancel() }
        }.padding().disabled(busy)
    }

    private func memberLabel(_ id: String) -> String {
        let label = name(id)
        let sameName = workspace.bots.filter { history?.group.memberIds.contains($0.id) == true && $0.name == label }
        let duties = sameName.first { $0.id == id }?.instructions ?? ""
        let suffix = sameName.count > 1 ? " · " + (duties.isEmpty ? String(id.suffix(6)) : String(duties.prefix(24))) : ""
        return (targets.contains(id) ? "✓ " : "") + label + suffix
    }
    private func toggle(_ id: String) {
        if targets.contains(id) { targets.removeAll { $0 == id } } else { targets.append(id) }
    }

    private func jump(to id: String) {
        Task {
            do {
                let page = try await groupRequest(workspace, "history", ["groupId": .string(groupID), "through": .string(id), "limit": .number(1)], as: NativeGroupHistory.self)
                if let seq = page.messages.last?.seq { before = seq + 1 }
            } catch { errorText = error.localizedDescription }
        }
    }

    private func send() {
        guard !dictating, !busy else { return }
        let fields: GroupFields = ["mentions": .array(targets.map(JSONValue.string))]
        if let assigning { submit("mention", fields.merging(["messageId": .string(assigning.id)]) { _, v in v }, clear: true); return }
        var body = fields
        let content = draft
        let chosenTargets = targets
        let chosenReply = reply
        let chosenFiles = attachments
        body["content"] = .string(content)
        body["fileIds"] = .array(chosenFiles.map { .string($0.id) })
        if let chosenReply { body["quoteId"] = .string(chosenReply.id) }
        if discussion { body["summaryBotId"] = .string(summarizer) }
        let afterSeq = history?.messages.last?.seq ?? 0
        let tempID = "optimistic:\(UUID().uuidString)"
        let optimistic = NativeGroupMessage(
            id: tempID,
            author: "我",
            content: content,
            route: "pending",
            note: "",
            seq: afterSeq + 1,
            senderId: nil,
            quoteId: chosenReply?.id,
            mentions: chosenTargets,
            files: chosenFiles
        )
        optimisticMessages.append((afterSeq: afterSeq, message: optimistic))
        scrollToBottomTick += 1
        submit("send", body, clear: true, optimisticID: tempID)
    }

    private func action(_ op: String, _ message: NativeGroupMessage, _ delivery: NativeGroupDelivery? = nil) {
        var fields: GroupFields = ["messageId": .string(message.id)]
        if let delivery { fields["deliveryId"] = .string(delivery.id) }
        submit(op, fields)
    }

    private var canSubmitSend: Bool {
        if assigning != nil { return !targets.isEmpty }
        let hasBody = !draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || !attachments.isEmpty
        return hasBody && (!discussion || (!summarizer.isEmpty && !targets.isEmpty))
    }

    private func submit(_ op: String, _ fields: GroupFields, clear: Bool = false, optimisticID: String? = nil) {
        guard !busy else { return }
        busy = true
        errorText = ""
        lastSendFailed = false
        let submittedDraft = draft
        let body = mutation.body(op, fields.merging(["groupId": .string(groupID)]) { _, value in value })
        Task {
            defer { busy = false }
            do {
                _ = try await groupRequest(workspace, op, body, as: NativeGroupAck.self)
                mutation = NativeGroupMutation()
                if clear {
                    if draft == submittedDraft { draft = "" }
                    targets = []; reply = nil; assigning = nil
                    discussion = false; summarizer = ""; attachments = []; before = nil
                }
                revision += 1
            } catch {
                if let optimisticID {
                    optimisticMessages.removeAll { $0.message.id == optimisticID }
                }
                if clear { lastSendFailed = true }
                errorText = CoreError.wrap(error).message
            }
        }
    }

    private func upload(_ url: URL) {
        busy = true
        Task {
            defer { busy = false }
            do {
                let scoped = url.startAccessingSecurityScopedResource()
                defer { if scoped { url.stopAccessingSecurityScopedResource() } }
                let byteCount = try url.resourceValues(forKeys: [.fileSizeKey]).fileSize ?? 0
                guard byteCount <= 25 * 1024 * 1024 else { throw CocoaError(.fileReadTooLarge) }
                let encoded = try Data(contentsOf: url).base64EncodedString()
                let file = try await groupRequest(workspace, "upload", ["groupId": .string(groupID), "name": .string(url.lastPathComponent), "data": .string(encoded)], as: NativeGroupFile.self)
                attachments.append(file)
            } catch { errorText = error.localizedDescription }
        }
    }

    private func download(_ file: NativeGroupFile) {
        Task {
            do {
                let download = try await groupRequest(workspace, "file", ["groupId": .string(groupID), "attachmentId": .string(file.id)], as: GroupDownload.self)
                document = GroupDocument(download.data); filename = file.name; exporting = true
            } catch { errorText = error.localizedDescription }
        }
    }
}
