import SwiftUI
import UniformTypeIdentifiers
#if os(macOS)
import AppKit
#endif
import NexClientKit

private struct GroupDownload: Decodable, Sendable { let data: Data }

/// A picture is shown in the conversation; one that cannot be read stays a file to save.
private struct NativeGroupPicture: View {
    #if os(macOS)
    typealias Picture = NSImage
    typealias Opened = ChatImagePreview
    #else
    typealias Picture = UIImage
    typealias Opened = ImagePreview
    #endif

    private final class Loaded { let image: Picture, data: Data; init(_ image: Picture, _ data: Data) { self.image = image; self.data = data } }
    /// Rows leave a lazy stack while scrolling; coming back should not download again.
    @MainActor private static let cache: NSCache<NSString, Loaded> = {
        let cache = NSCache<NSString, Loaded>()
        cache.totalCostLimit = 48 * 1024 * 1024
        return cache
    }()
    static func shows(_ name: String) -> Bool {
        ["png", "jpg", "jpeg", "gif", "webp", "heic", "avif"].contains((name as NSString).pathExtension.lowercased())
    }

    let workspace: WorkspaceStore
    let groupID: String
    let file: NativeGroupFile
    let open: (Opened) -> Void
    let save: () -> Void
    @State private var loaded: Loaded?
    @State private var failed = false

    var body: some View {
        if failed {
            Button(action: save) { Label(file.name, systemImage: "paperclip").lineLimit(1) }.buttonStyle(.plain)
        } else {
            Button { if let loaded { show(loaded) } } label: {
                Group {
                    if let loaded {
                        let size = fitted(loaded.image.size)
                        image(loaded.image).resizable().frame(width: size.width, height: size.height)
                    } else { Theme.inset.frame(width: 220, height: 150) }
                }
                .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous)).contentShape(Rectangle())
            }
            .buttonStyle(.plain).disabled(loaded == nil).accessibilityLabel("查看图片 \(file.name)")
            .task(id: file.id) {
                if let hit = Self.cache.object(forKey: file.id as NSString) { loaded = hit; return }
                do {
                    let data = try await groupRequest(workspace, "file", ["groupId": .string(groupID), "attachmentId": .string(file.id)], as: GroupDownload.self).data
                    guard let picture = Picture(data: data) else { failed = true; return }
                    let next = Loaded(picture, data)
                    Self.cache.setObject(next, forKey: file.id as NSString, cost: data.count)
                    loaded = next
                } catch { if !Task.isCancelled { failed = true } }
            }
        }
    }

    private func image(_ picture: Picture) -> Image {
        #if os(macOS)
        Image(nsImage: picture)
        #else
        Image(uiImage: picture)
        #endif
    }

    private func fitted(_ size: CGSize) -> CGSize {
        guard size.width > 0, size.height > 0 else { return CGSize(width: 220, height: 150) }
        let scale = min(1, 240 / size.width, 280 / size.height)
        return CGSize(width: max(44, size.width * scale), height: max(44, size.height * scale))
    }

    private func show(_ loaded: Loaded) {
        let data = loaded.data, name = file.name
        let animation = data.starts(with: [0x47, 0x49, 0x46]) ? data : nil
        #if os(macOS)
        open(ChatImagePreview(image: loaded.image, animationData: animation, copyData: { data }, save: { save() }))
        #else
        open(ImagePreview(image: loaded.image, animationData: animation, copyData: { data }, prepareSave: { try TempFiles.write(data, name: name) }))
        #endif
    }
}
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
    let target: NativeGroupTarget

    private struct Identity: Hashable {
        let workspace: ObjectIdentifier
        let generation: Int
        let groupID: String
    }

    var body: some View {
        // The same group ID can occur in two workspaces. Recreate the composer,
        // outgoing queue and board together when the sheet changes context.
        NativeGroupConversation(workspace: workspace, target: target)
            .id(Identity(workspace: ObjectIdentifier(workspace), generation: workspace.workspaceGeneration, groupID: target.id))
    }
}

private struct NativeGroupConversation: View {
    let workspace: WorkspaceStore
    let generation: Int
    @Environment(\.dismiss) private var dismiss
    #if os(macOS)
    @Environment(MacGroupPresentation.self) private var groupPresentation
    #endif
    @State private var groupID: String
    @State private var before: Int?
    @State private var history: NativeGroupHistory?
    @State private var messageSelection: Set<String>?
    @State private var actionMessageID: String?
    @State private var editing: NativeGroup?
    @State private var boardOpen = false
    @State private var workSelection = GroupWorkSelection()
    private var nextWork: GroupBoardWork? { workSelection.next(in: groupID) }
    @State private var pendingJumpMessageID: String?
    @State private var draft = ""
    @State private var composerFocused = false
    @State private var caret = 0
    @State private var draftHeight: CGFloat = 24
    @State private var composing = false
    @State private var mentionIndex = 0
    @State private var dismissedMention: GroupMentions.Query?
    @StateObject private var dictation = DictationController()
    private var dictating: Bool { dictation.isActive }
    @State private var picked: [String] = []
    @State private var reply: NativeGroupMessage?
    @State private var answer = GroupAnswer.automatic
    @State private var actedSummary: String?
    @State private var summaryMutation = NativeGroupMutation()
    @State private var expandedRounds: Set<String> = []
    @State private var attachments: [NativeGroupFile] = []
    @State private var importing = false
    @State private var exporting = false
    @State private var document: GroupDocument?
    @State private var filename = ""
    @State private var picture: NativeGroupPicture.Opened?
    @State private var busy = false
    @State private var mutation = NativeGroupMutation()
    @State private var errorText = ""
    @State private var loadError = ""
    @State private var revision = 0
    @State private var outgoing: [Outgoing] = []
    @State private var delivering: Task<Void, Never>?
    @State private var scrollToBottomTick = 0
    @State private var following = true
    @Environment(\.scenePhase) private var phase

    /// A message on its way to Core. The copy goes away when the history holds the accepted one.
    private struct Outgoing: Identifiable {
        let id: String
        let message: NativeGroupMessage
        let fields: GroupFields
        let workTitle: String?
        var sentID: String?
        var error: String?
    }

    init(workspace: WorkspaceStore, target: NativeGroupTarget) {
        self.workspace = workspace
        self.generation = workspace.workspaceGeneration
        _groupID = State(initialValue: target.id)
        _before = State(initialValue: target.seq.map { $0 + 1 })
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Button(editing == nil && !boardOpen ? "关闭" : "返回") {
                    if editing != nil { editing = nil }
                    else if boardOpen { boardOpen = false }
                    else { dismiss() }
                }
                Spacer()
                if let group = history?.group {
                    NativeGroupAvatar(workspace: workspace, members: group.memberIds, size: 30)
                    Button {
                        boardOpen = false
                        editing = group
                    } label: {
                        VStack(alignment: .leading) {
                            Text(group.name).font(.headline).lineLimit(1)
                            Text(boardOpen ? GroupBoardLabels.zh.title : "\(group.memberIds.count + 1) 位成员")
                                .font(Theme.font(12)).foregroundStyle(Theme.muted)
                        }
                    }.buttonStyle(.plain)
                } else if groupID.isEmpty { Text("新建群组").font(.headline) }
                Spacer()
                if let group = history?.group, editing == nil {
                    HStack(spacing: 10) {
                        Button {
                            boardOpen.toggle()
                        } label: {
                            Image(systemName: "list.bullet.clipboard")
                                .foregroundStyle(boardOpen ? Theme.brandInk : Theme.foreground)
                                .padding(6)
                                .background(boardOpen ? Theme.brandSoft : Color.clear, in: Circle())
                                .chatHitTarget()
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel(boardOpen ? GroupBoardLabels.zh.closeBoard : GroupBoardLabels.zh.openBoard)
                        .help(GroupBoardLabels.zh.title)
                        Button {
                            boardOpen = false
                            editing = group
                        } label: {
                            Image(systemName: "ellipsis.circle")
                                .chatHitTarget()
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("群资料")
                        .help("群资料")
                    }
                }
            }.padding()
            Divider()
            if groupID.isEmpty || editing != nil {
                NativeGroupEditor(workspace: workspace, group: editing) { id in
                    guard let id else { dismiss(); return }
                    editing = nil
                    boardOpen = false
                    if id != groupID {
                        history = nil
                        workSelection = GroupWorkSelection()
                    }
                    groupID = id
                    revision += 1
                }
            } else if boardOpen, let history {
                NativeGroupBoardView(
                    workspace: workspace,
                    group: history.group,
                    revision: boardRevision(history),
                    active: history.deliveries.contains(where: \.working)
                        || !workspace.collaborations.open(.group(groupID)).isEmpty,
                    onContinueWork: { continueWork($0, in: history.group.id) }
                ) { messageID in
                    jumpFromBoard(to: messageID)
                }
            } else if let history {
                messages(history)
                Divider()
                if messageSelection != nil {
                    ChatSelectionBar(workspace: workspace, groupID: groupID, selection: $messageSelection) { ids in
                        self.history?.messages.removeAll { ids.contains($0.id) }
                        if let reply, ids.contains(reply.id) { self.reply = nil }
                        revision += 1
                    }
                } else if history.group.archived { Text("已归档").padding() } else { dock(history); composer(history) }
            } else if loadError.isEmpty {
                ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            if !boardOpen && (!errorText.isEmpty || !loadError.isEmpty) {
                Text(errorText.isEmpty ? loadError : errorText).font(.footnote).foregroundStyle(Theme.danger).padding(8)
            }
        }
        .modifier(CollaborationHost(workspace: workspace, groupID: groupID, history: history, open: openSession))
        #if os(macOS)
        .frame(minWidth: 540, idealWidth: 680, minHeight: 480, idealHeight: 670)
        .onAppear { groupPresentation.isPresented = true }
        .onDisappear { groupPresentation.isPresented = false }
        #endif
        .onChange(of: workspace.pendingGeneration ?? workspace.sync) { previous, next in
            guard let previous, let next, previous.privacyEpoch != next.privacyEpoch else { return }
            let removed = next.removedMessages(after: previous)
            if !removed.isEmpty {
                history?.messages.removeAll { removed.contains($0.id) }
                if let reply, removed.contains(reply.id) { self.reply = nil }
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
                    if history != page {
                        history = page
                        if page.group.archived { workSelection = GroupWorkSelection() }
                        answer = answer.resolved(canDiscuss: page.canDiscuss)
                        expandedRounds.formIntersection(page.activeRounds().map(\.id))
                    }
                    if !outgoing.isEmpty {
                        let held = Set(page.messages.map(\.id))
                        outgoing.removeAll { $0.sentID.map(held.contains) == true }
                    }
                    loadError = ""
                    if before == nil, let last = page.messages.last?.seq, page.group.readSeq < last {
                        try await workspace.client.post("/api/groups/read", body: ["groupId": .string(groupID), "seq": .number(Double(last))] as GroupFields)
                    }
                } catch {
                    if Task.isCancelled { return }
                    if [401, 403, 404].contains((error as? CoreError)?.status ?? 0) {
                        history = nil; editing = nil; boardOpen = false
                        workSelection = GroupWorkSelection()
                    }
                    loadError = error.localizedDescription
                }
                let live = history?.deliveries.contains(where: \.working) == true
                try? await Task.sleep(for: .seconds(live ? 1.5 : 4))
            } while !Task.isCancelled
        }
        #if os(macOS)
        .overlay { if let picture { ChatImageViewer(preview: picture) { self.picture = nil } } }
        #else
        .fullScreenCover(item: $picture) { NativeImageViewer(preview: $0) }
        #endif
        .task(id: "\(groupID)|\(workspace.sync?.cursor ?? 0)|\(phase == .active)") {
            guard !groupID.isEmpty, phase == .active else { return }
            await workspace.collaborations.follow(.group(groupID), client: workspace.client)
        }
        .fileImporter(isPresented: $importing, allowedContentTypes: [.data]) { result in
            do { upload(try result.get()) } catch { errorText = error.localizedDescription }
        }
        .fileExporter(isPresented: $exporting, document: document, contentType: .data, defaultFilename: filename) { result in
            if case .failure(let error) = result { errorText = error.localizedDescription }
        }
    }

    private func name(_ id: String) -> String { workspace.bots.first { $0.id == id }?.name ?? "已离群助手" }

    private func bot(_ id: String?) -> Bot? { id.flatMap { id in workspace.bots.first { $0.id == id } } }

    private func members(_ group: NativeGroup) -> [Bot] {
        let list = group.memberIds.compactMap { bot($0) }
        return list.filter { $0.id == group.leadId } + list.filter { $0.id != group.leadId }
    }

    private func displayedMessages(_ page: NativeGroupHistory) -> [NativeGroupMessage] {
        guard !outgoing.isEmpty else { return page.messages }
        let held = Set(page.messages.map(\.id))
        return page.messages + outgoing.filter { $0.sentID.map(held.contains) != true }.map(\.message)
    }

    private func joins(_ previous: NativeGroupMessage?, _ message: NativeGroupMessage) -> Bool {
        guard let previous, previous.part == nil, message.part == nil, previous.discuss == nil, message.discuss == nil,
              previous.senderId == message.senderId, let from = previous.date, let to = message.date else { return false }
        return to.timeIntervalSince(from) <= 300 && Calendar.current.isDate(from, inSameDayAs: to)
    }

    private func messages(_ page: NativeGroupHistory) -> some View {
        let items = displayedMessages(page)
        let open = before == nil ? page.deliveries.filter(\.open) : []
        let rounds = before == nil ? page.activeRounds() : []
        let roots = Set(rounds.map(\.id))
        let summary = before == nil && messageSelection == nil && outgoing.isEmpty ? page.latestSummary() : nil
        return ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 0) {
                    if page.hasMore, let seq = page.messages.first?.seq {
                        Button("更早的消息") { before = seq }.frame(maxWidth: .infinity)
                    }
                    if before != nil { Button("返回最新消息") { before = nil; following = true }.frame(maxWidth: .infinity) }
                    if items.isEmpty && open.isEmpty && !page.hasMore { start(page.group) }
                    ForEach(Array(items.enumerated()), id: \.element.id) { index, message in
                        let previous = index > 0 ? items[index - 1] : nil
                        let next = index + 1 < items.count ? items[index + 1] : nil
                        VStack(alignment: .leading, spacing: 4) {
                            if message.discuss == .respond {
                                Text("互相回应").font(Theme.font(13)).foregroundStyle(Theme.muted)
                                    .frame(maxWidth: .infinity).padding(.vertical, 4)
                                    .chatSelectable(message.id, selection: $messageSelection)
                            } else {
                                row(message, previous: previous, next: next, items: items, page: page, proxy: proxy)
                            }
                            if !roots.contains(message.rootId ?? "") {
                                ForEach(page.deliveries.filter { $0.messageId == message.id && $0.status == "failed" }) {
                                    failure($0, archived: page.group.archived)
                                }
                            }
                            if let summary, message.id == summary.id, actedSummary != message.id {
                                summaryActions(page.group, id: message.id, canRespond: summary.canRespond)
                                    .padding(.leading, avatarColumnWidth + 8).padding(.top, 4)
                            }
                        }
                        .padding(.top, joins(previous, message) ? 4 : 14)
                        .id(message.id)
                    }
                    ForEach(rounds) { round in
                        discussionStatus(round, page: page).padding(.top, 8)
                    }
                    ForEach(open.filter { !roots.contains($0.rootId) }) { delivery in
                        working(delivery, since: items.first { $0.id == delivery.messageId }?.date).padding(.top, 14)
                    }
                    Color.clear.frame(height: 1).id("group-bottom")
                        .onAppear { following = true }
                        .onDisappear { following = false }
                }.padding().frame(maxWidth: 760).frame(maxWidth: .infinity)
            }
            .defaultScrollAnchor(.bottom)
            .onTapGesture {
                actionMessageID = nil
                dismissedMention = mentionQuery(members(page.group))
            }
            .onChange(of: messageSelection != nil) { actionMessageID = nil }
            .onChange(of: groupID) { actionMessageID = nil }
            .modifier(CollaborationJump { target in
                following = false
                proxy.scrollTo(target, anchor: .center)
            })
            .onAppear {
                guard let target = pendingJumpMessageID else { return }
                pendingJumpMessageID = nil
                following = false
                proxy.scrollTo(target, anchor: .center)
            }
            .onChange(of: pendingJumpMessageID) { _, target in
                guard let target else { return }
                pendingJumpMessageID = nil
                following = false
                proxy.scrollTo(target, anchor: .center)
            }
            .onChange(of: scrollToBottomTick) { _, _ in
                following = true
                proxy.scrollTo("group-bottom", anchor: .bottom)
            }
            .onChange(of: [items.last?.id ?? "", "\(open.count)"]) { _, _ in
                if following { proxy.scrollTo("group-bottom", anchor: .bottom) }
            }
        }
    }

    private func row(_ m: NativeGroupMessage, previous: NativeGroupMessage?, next: NativeGroupMessage?, items: [NativeGroupMessage],
                     page: NativeGroupHistory, proxy: ScrollViewProxy) -> some View {
        let mine = m.senderId == nil, joined = joins(previous, m), last = next.map { !joins(m, $0) } ?? true
        let pending = outgoing.first { $0.message.id == m.id }
        let work = mine ? nil : workspace.collaborations.byID.values.first { $0.group?.messageId == m.id }
        let bubble = VStack(alignment: mine ? .trailing : .leading, spacing: 4) {
            if !mine && !joined {
                HStack(spacing: 6) {
                    if let part = m.part {
                        Text(m.author).font(Theme.font(13, weight: .semibold)).foregroundStyle(Theme.foreground).lineLimit(1)
                        if part == .summary { Text("收尾").font(Theme.font(13)).foregroundStyle(Theme.muted) }
                    } else {
                        Text(m.author).font(Theme.font(12, weight: .medium)).foregroundStyle(Theme.muted)
                        if m.senderId == page.group.leadId { leadBadge }
                    }
                }
            }
            // Core quotes the message being answered; repeat it only when something came in between.
            if m.part == nil, let quote = m.quoteId, quote != previous?.id {
                Button {
                    if items.contains(where: { $0.id == quote }) { following = false; proxy.scrollTo(quote, anchor: .center) }
                    else { jump(to: quote) }
                } label: {
                    Label(items.first { $0.id == quote }.map { ($0.senderId == nil ? "我" : $0.author) + "：" + $0.content } ?? "查看引用",
                          systemImage: "arrowshape.turn.up.left")
                        .lineLimit(1).font(Theme.font(12)).foregroundStyle(Theme.muted)
                }.buttonStyle(.plain)
            }
            if let work { card(work, message: m) } else { VStack(alignment: .leading, spacing: 8) {
                let unwritten = m.mentions.filter { !m.content.contains("@" + name($0)) }
                if !unwritten.isEmpty { Text(unwritten.map { "@" + name($0) }.joined(separator: " ")).font(Theme.font(14, weight: .medium)) }
                if !m.content.isEmpty { MarkdownText(source: m.content, fontSize: 15, hug: true) }
                ForEach(m.files) { file in
                    if pending == nil, NativeGroupPicture.shows(file.name) {
                        NativeGroupPicture(workspace: workspace, groupID: groupID, file: file, open: { picture = $0 }, save: { download(file) })
                    } else {
                        Button { download(file) } label: { Label(file.name, systemImage: "paperclip").lineLimit(1) }.buttonStyle(.plain).disabled(pending != nil)
                    }
                }
            }
            .foregroundStyle(mine ? Theme.onUserBubble : Theme.foreground)
            .padding(.horizontal, 14).padding(.vertical, 9)
            .background(mine ? Theme.userBubble : Theme.assistantBubble, in: RoundedRectangle(cornerRadius: 16, style: .continuous)) }
            if let pending, pending.sentID == nil, let title = pending.workTitle {
                Label(title, systemImage: "list.bullet.clipboard")
                    .lineLimit(1).font(Theme.font(12)).foregroundStyle(Theme.muted)
            }
            if let pending, let error = pending.error {
                HStack(spacing: 10) {
                    Text(error).foregroundStyle(Theme.danger)
                    Button { retry(pending) } label: { Text("重试").chatHitTarget() }
                    Button { outgoing.removeAll { $0.id == pending.id } } label: { Text("删除").chatHitTarget() }
                }.font(Theme.font(12)).buttonStyle(.plain)
            }
            if !m.note.isEmpty { Text(m.note).font(Theme.font(12)).foregroundStyle(Theme.muted) }
            if (last && m.part == nil) || actionMessageID == m.id {
                HStack(spacing: 10) {
                    if let date = m.date { Text(date, style: .time) }
                    if actionMessageID == m.id && !page.group.archived {
                        Button { quote(m) } label: { Text("引用").chatHitTarget() }
                    }
                }.font(Theme.font(12)).foregroundStyle(Theme.muted).buttonStyle(.plain)
            }
        }
        return HStack(alignment: .top, spacing: 8) {
            if mine { Spacer(minLength: 44) } else {
                if joined { Color.clear.frame(width: avatarColumnWidth, height: 1) }
                else if let sender = bot(m.senderId), !page.group.archived {
                    Button { mention(sender) } label: { avatar(sender).chatHitTarget() }
                        .plainActionFeedback().accessibilityLabel("@\(sender.name)")
                } else { avatar(bot(m.senderId)).frame(width: avatarColumnWidth) }
            }
            if work != nil { bubble } else if pending == nil {
                bubble.chatActionTrigger(m.id, active: $actionMessageID).chatSelectable(m.id, selection: $messageSelection)
            } else { bubble }
            if !mine { Spacer(minLength: 24) }
        }
    }

    private func summaryActions(_ group: NativeGroup, id: String, canRespond: Bool) -> some View {
        let roster = members(group)
        return CollaborationFlow {
            if !roster.isEmpty {
                Text("交给").foregroundStyle(Theme.muted).frame(minHeight: 34).chatHitTarget()
                ForEach(roster.prefix(5)) { member in
                    Button { followUp(id, member: member.id) } label: {
                        HStack(spacing: 6) {
                            faces([member.id], size: 22)
                            Text(member.name).lineLimit(1).truncationMode(.middle)
                        }
                        .padding(.leading, 8).padding(.trailing, 12).frame(minHeight: 34)
                        .background(Theme.brandSoft, in: Capsule()).chatHitTarget()
                    }
                    .accessibilityLabel("交给\(member.name)")
                }
                if roster.count > 5 {
                    Menu {
                        ForEach(roster.dropFirst(5)) { member in
                            Button(member.name) { followUp(id, member: member.id) }
                        }
                    } label: { Text("更多").chatHitTarget() }
                    #if os(macOS)
                    .menuStyle(.borderlessButton).menuIndicator(.hidden)
                    #endif
                    .accessibilityLabel("交给更多成员")
                }
            }
            if canRespond {
                Button { followUp(id, member: nil) } label: {
                    Text("再碰一轮").foregroundStyle(Theme.muted).padding(.horizontal, 8).frame(minHeight: 32).chatHitTarget()
                }
            }
        }
        .font(Theme.font(13, weight: .medium)).foregroundStyle(Theme.foreground)
        .buttonStyle(TonePressStyle(.button))
    }

    /// Do not consume text, attachments or a quote already being composed. Keep the
    /// same receipt on a retry and hide the controls until history catches up.
    private func followUp(_ id: String, member: String?) {
        guard !busy, before == nil, outgoing.isEmpty, actedSummary != id,
              let summary = history?.latestSummary(), summary.id == id else { return }
        var fields: GroupFields = ["groupId": .string(groupID), "quoteId": .string(id)]
        if let member {
            guard history?.group.memberIds.contains(member) == true else {
                errorText = "成员已离群，请重新选择"
                return
            }
            fields["mentions"] = .array([.string(member)])
            fields["content"] = .string("@\(name(member)) 就按这个做，做完告诉我")
            fields["assign"] = true
        } else {
            guard summary.canRespond else { return }
            fields["discuss"] = .string(GroupDiscuss.respond.rawValue)
            fields["content"] = "再碰一轮"
        }
        let request = summaryMutation.body("send", fields)
        actedSummary = id
        busy = true
        errorText = ""
        Task {
            defer { busy = false; revision += 1 }
            do {
                _ = try await groupRequest(workspace, "send", request, as: NativeGroupAck.self)
                scrollToBottomTick += 1
            } catch {
                actedSummary = nil
                errorText = CoreError.wrap(error).message
            }
        }
    }

    private func failure(_ delivery: NativeGroupDelivery, archived: Bool) -> some View {
        HStack(spacing: 10) {
            Text(name(delivery.botId) + (delivery.detail.isEmpty ? " 没有回复" : "：" + delivery.detail))
                .foregroundStyle(Theme.danger)
            if !archived {
                Button { action("retry", delivery.messageId, delivery) } label: { Text("重试").chatHitTarget() }
                    .disabled(busy)
            }
        }.font(Theme.font(12)).buttonStyle(.plain)
    }

    private func discussionStatus(_ round: NativeGroupHistory.Round, page: NativeGroupHistory) -> some View {
        let thinking = round.thinking.map(\.botId)
        let failed = round.deliveries.contains { $0.status == "failed" }
        let expanded = expandedRounds.contains(round.id)
        let label = round.summarizing ? "在收尾" : "在想"
        return VStack(alignment: .leading, spacing: 4) {
            if !thinking.isEmpty {
                Button {
                    if expanded { expandedRounds.remove(round.id) } else { expandedRounds.insert(round.id) }
                } label: {
                    HStack(spacing: 8) {
                        faces(thinking, size: 26)
                        Text(label)
                        Image(systemName: "ellipsis")
                        if failed { Text("有成员未回复").foregroundStyle(Theme.danger) }
                        Image(systemName: expanded ? "chevron.up" : "chevron.down").font(.system(size: 10))
                    }
                    .font(Theme.font(13)).foregroundStyle(Theme.muted).frame(minHeight: 32).chatHitTarget()
                }
                .buttonStyle(.plain)
                .accessibilityLabel(thinking.map(name).joined(separator: "、") + label + (failed ? "，有成员未回复" : ""))
                .accessibilityValue(expanded ? "已展开" : "已收起")
            }
            if expanded || thinking.isEmpty {
                ForEach(round.deliveries) { delivery in
                    if delivery.status == "failed" { failure(delivery, archived: page.group.archived) }
                    else { working(delivery, since: page.messages.first { $0.id == delivery.messageId }?.date) }
                }
            }
        }
    }

    private func openSession(_ key: String) {
        dismiss()
        AgentNotifier.shared.onOpenCliSession?(key)
    }

    private func card(_ item: BotCollaboration, message: NativeGroupMessage) -> some View {
        BotCollaborationCard(item: item, workspace: workspace, reply: { item in
            quote(message.quoting(item.quoteText))
        }, open: openSession)
        .modifier(ReportsVisibility { workspace.collaborations.setVisible(item.id, $0) })
    }

    @ViewBuilder private func dock(_ page: NativeGroupHistory) -> some View {
        if let consent = page.dispatchConsent {
            VStack(alignment: .leading, spacing: 8) {
                Text("允许在这个群干活？").font(Theme.font(14, weight: .semibold)).foregroundStyle(Theme.foreground)
                Text(consent.externalIds.map(name).joined(separator: "、") + " 能看到群里的消息").font(Theme.font(13)).foregroundStyle(Theme.muted)
                HStack(spacing: 8) {
                    CollaborationChoice(title: "允许", primary: true) { decideWork(true) }
                    CollaborationChoice(title: "不允许") { decideWork(false) }
                }
            }
            .padding(12).frame(maxWidth: .infinity, alignment: .leading)
            .background(Theme.approval.opacity(0.12), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            .padding(.horizontal).padding(.top, 8).disabled(busy)
        }
        CollaborationDock(workspace: workspace, scope: .group(groupID), loaded: true) { item in
            workspace.collaborations.jump = item
        }
        .padding(.horizontal).padding(.top, 6)
    }

    private func decideWork(_ allow: Bool) {
        guard !busy else { return }
        busy = true
        errorText = ""
        Task {
            defer { busy = false; revision += 1 }
            do { _ = try await request("dispatch-consent", ["allow": .bool(allow)]); mutation = NativeGroupMutation() }
            catch { errorText = CoreError.wrap(error).message }
        }
    }

    private var leadBadge: some View {
        Text("负责").font(Theme.font(12, weight: .medium)).foregroundStyle(Theme.muted)
            .padding(.horizontal, 6).padding(.vertical, 1).background(Theme.inset, in: Capsule())
    }

    private var avatarColumnWidth: CGFloat {
        #if os(iOS)
        44
        #else
        28
        #endif
    }

    @ViewBuilder private func avatar(_ bot: Bot?) -> some View {
        if let bot { AgentAvatar(appearance: .of(bot, firstID: workspace.firstCreatedBotID), size: 28) }
        else { Color.clear.frame(width: 28, height: 28) }
    }

    private func working(_ delivery: NativeGroupDelivery, since: Date?) -> some View {
        let bot = bot(delivery.botId)
        let label = ["paused": "已暂停", "needs_reconciliation": "结果待核对", "awaiting_approval": "等你批准", "waiting": "等待汇总"][delivery.status]
            ?? (bot?.isExternalBot == true ? "等待回复" : delivery.status == "queued" ? "排队中" : "正在回复")
        return HStack(spacing: 8) {
            avatar(bot).frame(width: avatarColumnWidth)
            VStack(alignment: .leading, spacing: 2) {
                Text(name(delivery.botId)).font(Theme.font(13, weight: .medium)).lineLimit(1)
                TimelineView(.periodic(from: .now, by: 15)) { context in
                    Text(label + (delivery.working ? Self.waited(since, at: context.date) : ""))
                        .font(Theme.font(12)).foregroundStyle(Theme.muted)
                }
            }
            if delivery.working { ProgressView().controlSize(.mini) }
            if delivery.status == "paused" {
                Button { action("resume", delivery.messageId, delivery) } label: { Text("继续").chatHitTarget() }
            }
            if delivery.stage == "summary" && delivery.status == "waiting" {
                Button { action("summarize", delivery.messageId) } label: { Text("汇总已有回复").chatHitTarget() }
            }
            Button { action("stop", delivery.messageId, delivery) } label: { Text("停止").chatHitTarget() }
                .accessibilityLabel("停止 \(name(delivery.botId))")
        }
        .font(Theme.font(13)).buttonStyle(.plain).disabled(busy || history?.group.archived == true)
    }

    /// Short waits need no number.
    private static func waited(_ since: Date?, at now: Date) -> String {
        guard let since else { return "" }
        let minutes = Int(now.timeIntervalSince(since) / 60)
        return minutes < 1 ? "" : " · 已等 " + (minutes >= 60 ? "\(minutes / 60) 小时" : "\(minutes) 分钟")
    }

    private var dictationDraft: Binding<String> {
        Binding(get: { draft }, set: { next in
            draft = next
            caret = next.utf16.count
        })
    }

    private func continueWork(_ work: GroupBoardWork, in sourceGroupID: String) {
        guard workspace.workspaceGeneration == generation, sourceGroupID == groupID,
              history?.group.id == groupID, history?.group.archived == false, work.status != nil else { return }
        workSelection.select(work, groupID: groupID)
        answer = answer.resolved(canDiscuss: false)
        messageSelection = nil
        boardOpen = false
        composerFocused = true
    }

    private func workBanner(_ work: GroupBoardWork) -> some View {
        HStack(spacing: 8) {
            Label("下一条消息继续", systemImage: "list.bullet.clipboard").fixedSize()
            Text(work.displayTitle()).lineLimit(1).frame(maxWidth: .infinity, alignment: .leading)
            Button { workSelection = GroupWorkSelection() } label: {
                Image(systemName: "xmark").chatHitTarget()
            }
            .buttonStyle(.plain).accessibilityLabel("取消续接，恢复自动识别")
        }
        .font(Theme.font(13, weight: .medium)).foregroundStyle(Theme.brandInk)
        .padding(.horizontal, 10).frame(minHeight: 34)
        .background(Theme.brandSoft, in: RoundedRectangle(cornerRadius: ToneRadius.md))
    }

    private func composer(_ page: NativeGroupHistory) -> some View {
        let roster = members(page.group)
        let query = mentionQuery(roster)
        let matches = mentionMatches(query, roster: roster)
        let open = page.deliveries.filter(\.open)
        let empty = draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && attachments.isEmpty
        let canSend = !empty && !dictating && !busy && !composing
        return VStack(alignment: .leading, spacing: 8) {
            if let query, !matches.isEmpty { mentionMenu(matches, query: query, lead: page.group.leadId) }
            if let nextWork { workBanner(nextWork) }
            if let reply {
                HStack(spacing: 8) {
                    Text("引用 \(reply.senderId == nil ? "我" : reply.author)：\(reply.content)").lineLimit(1).foregroundStyle(Theme.muted)
                    Spacer(minLength: 0)
                    Button { self.reply = nil } label: { Image(systemName: "xmark").chatHitTarget() }
                        .buttonStyle(.plain).accessibilityLabel("取消引用")
                }.font(Theme.font(12.5))
            }
            DictationComposerMorph(controller: dictation, accent: Theme.brand, canSend: !busy) {
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(attachments) { file in
                        Button { attachments.removeAll { $0.id == file.id } } label: { Label(file.name, systemImage: "xmark.circle.fill").lineLimit(1) }
                            .buttonStyle(.plain).font(Theme.font(13)).accessibilityLabel("移除 \(file.name)")
                    }
                    GroupDraftField(text: $draft, caret: $caret, focused: $composerFocused, composing: $composing,
                                    height: $draftHeight, menuOpen: !matches.isEmpty, onKey: { handleKey($0, roster: roster) })
                        #if os(macOS)
                        .frame(height: min(120, max(24, draftHeight)))
                        #endif
                        .overlay(alignment: .leading) {
                            if draft.isEmpty && !composing {
                                Text("给 \(page.group.name) 发消息…").font(Theme.font(15)).foregroundStyle(Theme.muted)
                                    .lineLimit(1).allowsHitTesting(false)
                            }
                        }
                        .accessibilityLabel("给 \(page.group.name) 发消息")
                        .onChange(of: query) { _, next in
                            mentionIndex = 0
                            if dismissedMention != next { dismissedMention = nil }
                        }
                        .dictationHoldField(
                            controller: dictation,
                            client: workspace.client,
                            draft: dictationDraft,
                            focused: composerFocused,
                            disabled: busy,
                            onTapToType: { composerFocused = true },
                            onSend: send,
                            onError: { errorText = $0 }
                        )
                        .padding(.horizontal, 6).padding(.top, 6)
                    HStack(spacing: 2) {
                        Button { importing = true } label: { ComposerAddIcon() }
                            .buttonStyle(.plain).disabled(attachments.count >= 5 || busy).accessibilityLabel("添加附件")
                        if !roster.isEmpty {
                            Button { mention(nil) } label: { Image(systemName: "at").font(.system(size: 15, weight: .medium)).chatHitTarget() }
                                .buttonStyle(.plain).accessibilityLabel("提及成员")
                        }
                        Spacer(minLength: 0)
                        if !roster.isEmpty { answerMenu(roster, page: page).id(page.canDiscuss && nextWork == nil) }
                        DictationButton(controller: dictation, client: workspace.client, draft: dictationDraft, disabled: busy, onSend: send) { errorText = $0 }.id(groupID)
                        ComposerSendButton(mode: empty && !open.isEmpty ? .stop : canSend ? .ready : .disabled) {
                            if empty { stopAll(open) } else { send() }
                        }
                    }
                }.padding(8)
            }
            .messageComposerSurface(focused: composerFocused, dictation: dictation)
            .onChange(of: groupID) { dictation.cancel() }
        }.padding()
    }

    private func mentionQuery(_ roster: [Bot]) -> GroupMentions.Query? {
        guard composerFocused, !composing, !dictating else { return nil }
        return GroupMentions.query(in: draft, caret: caret, members: roster.map { .init(id: $0.id, name: $0.name) })
    }

    private func mentionMatches(_ query: GroupMentions.Query?, roster: [Bot]) -> [Bot] {
        guard let query, query != dismissedMention else { return [] }
        return roster.filter { query.text.isEmpty || $0.name.localizedCaseInsensitiveContains(query.text) }
    }

    private func mentionMenu(_ matches: [Bot], query: GroupMentions.Query, lead: String?) -> some View {
        let selected = matches[min(mentionIndex, matches.count - 1)].id
        return ScrollViewReader { proxy in
            ScrollView {
                VStack(alignment: .leading, spacing: 2) {
                    ForEach(matches) { bot in
                        Button { mention(bot, replacing: query) } label: {
                            HStack(spacing: 10) {
                                avatar(bot)
                                Text(bot.name).font(Theme.font(14, weight: .medium))
                                if bot.id == lead { leadBadge }
                                Spacer(minLength: 0)
                            }
                            .padding(.horizontal, 10).frame(minHeight: 44).contentShape(Rectangle())
                            .background(bot.id == selected ? Theme.brandSoft : .clear, in: RoundedRectangle(cornerRadius: 10))
                        }
                        .buttonStyle(TonePressStyle(.row))
                        .accessibilityAddTraits(bot.id == selected ? .isSelected : [])
                        .id(bot.id)
                    }
                }.padding(4)
            }
            .onChange(of: selected) { _, id in proxy.scrollTo(id) }
        }
        .frame(maxHeight: min(CGFloat(matches.count) * 46 + 8, 240))
        .background(Theme.popover, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))
    }

    private func handleKey(_ key: KeyEquivalent, roster: [Bot]) -> Bool {
        guard !composing else { return false }
        let query = mentionQuery(roster)
        let matches = mentionMatches(query, roster: roster)
        guard let query, !matches.isEmpty else {
            guard key == .return else { return false }
            send()
            return true
        }
        let index = min(mentionIndex, matches.count - 1)
        switch key {
        case .upArrow: mentionIndex = (index + matches.count - 1) % matches.count
        case .downArrow: mentionIndex = (index + 1) % matches.count
        case .return, .tab: mention(matches[index], replacing: query)
        case .escape: dismissedMention = query
        default: return false
        }
        return true
    }

    private func mention(_ bot: Bot?, replacing query: GroupMentions.Query? = nil) {
        let range = query?.range ?? NSRange(location: caret, length: 0)
        guard !composing, let next = GroupMentions.insert(bot?.name, in: draft, range: range) else { return }
        draft = next.text
        caret = next.caret
        composerFocused = true
        dismissedMention = nil
        if let bot {
            picked.append(bot.id)
            // A short name can still be the prefix of another member's name.
            if let group = history?.group { dismissedMention = mentionQuery(members(group)) }
        }
    }

    private func quote(_ message: NativeGroupMessage) {
        actionMessageID = nil
        answer = .automatic
        reply = message
        composerFocused = true
    }

    private func plan(_ roster: [Bot], group: NativeGroup) -> GroupAnswer.Plan {
        let written = GroupMentions.mentioned(in: draft.trimmingCharacters(in: .whitespacesAndNewlines),
                                              members: roster.map { .init(id: $0.id, name: $0.name) }, picked: picked)
        return answer.plan(members: roster.map(\.id), lead: group.leadId, written: written, quoted: reply?.senderId)
    }

    private func answerMenu(_ roster: [Bot], page: NativeGroupHistory) -> some View {
        let plan = plan(roster, group: page.group)
        let everyone = plan.discuss == .opinion
        let all = everyone && plan.mentions.isEmpty
        let ids = all ? roster.map(\.id) : plan.responders
        let label = all ? "大家都说说" : ids.isEmpty ? "谁来答" :
            (ids.count > 2 ? "\(ids.count) 位成员" : ids.map(name).joined(separator: "、")) + (everyone ? "各说一条" : "来答")
        return Menu {
            if page.canDiscuss && nextWork == nil {
                Toggle(isOn: choice(.everyone, selected: everyone)) {
                    Text("大家都说说")
                    Text("各说一条，\(bot(page.group.leadId)?.name ?? "负责 Bot")收尾")
                }
            }
            ForEach(roster) { member in
                Toggle(member.name, isOn: choice(.member(member.id), selected: !everyone && ids.contains(member.id)))
            }
        } label: {
            HStack(spacing: 4) {
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: 5) {
                        faces(ids, size: 20)
                        Text(label).fixedSize()
                    }
                    Text(label).lineLimit(1).truncationMode(.middle)
                }
                Image(systemName: "chevron.down").font(.system(size: 10, weight: .medium))
            }
            .font(Theme.font(13, weight: .medium))
            .foregroundStyle(everyone ? Theme.foreground : Theme.muted)
            .frame(minHeight: 32).padding(.horizontal, 4)
            .background(everyone ? Theme.wash : .clear, in: Capsule()).chatHitTarget()
        }
        #if os(macOS)
        .menuStyle(.borderlessButton).menuIndicator(.hidden)
        #endif
        .accessibilityLabel("谁来答").accessibilityValue(label)
    }

    private func choice(_ value: GroupAnswer, selected: Bool) -> Binding<Bool> {
        Binding(get: { selected }, set: { _ in
            // An open native menu can deliver a selection from an older snapshot.
            answer = value.resolved(canDiscuss: history?.canDiscuss == true && nextWork == nil)
            composerFocused = true
        })
    }

    private func faces(_ ids: [String], size: CGFloat) -> some View {
        HStack(spacing: -size * 0.28) {
            ForEach(ids.prefix(4), id: \.self) { id in
                if let member = bot(id) {
                    AgentAvatar(appearance: .of(member, firstID: workspace.firstCreatedBotID), size: size)
                }
            }
        }.accessibilityHidden(true)
    }

    private func start(_ group: NativeGroup) -> some View {
        let roster = members(group)
        return VStack(spacing: 18) {
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 84), spacing: 12)], spacing: 18) {
                ForEach(roster) { bot in
                    Button { mention(bot) } label: {
                        VStack(spacing: 6) {
                            AgentAvatar(appearance: .of(bot, firstID: workspace.firstCreatedBotID), size: 52)
                            Text(bot.name).font(Theme.font(13, weight: .medium)).foregroundStyle(Theme.foreground).lineLimit(1)
                            if bot.id == group.leadId { leadBadge }
                        }.frame(maxWidth: .infinity, alignment: .top).contentShape(Rectangle())
                    }
                    .plainActionFeedback().disabled(group.archived).accessibilityLabel("@\(bot.name)")
                }
            }
            .frame(maxWidth: CGFloat(max(1, min(roster.count, 4))) * 108)
            if roster.isEmpty { Button("添加成员") { editing = group }.buttonStyle(.plain).font(Theme.font(14, weight: .medium)).foregroundStyle(Theme.brand) }
        }
        .frame(maxWidth: .infinity).padding(.vertical, 56)
    }

    private func boardRevision(_ page: NativeGroupHistory) -> String {
        let deliveries = page.deliveries.map { "\($0.id):\($0.status)" }.joined(separator: ",")
        let collabs = workspace.collaborations.open(.group(groupID)).map { "\($0.id):\($0.status)" }.joined(separator: ",")
        let sync = workspace.pendingGeneration ?? workspace.sync
        let syncKey = "\(sync?.coreId ?? ""):\(sync?.privacyEpoch ?? 0)"
        return "\(page.group.version):\(page.group.archived ? 1 : 0):\(page.messages.count):\(page.messages.last?.seq ?? 0):\(deliveries):\(collabs):\(syncKey)"
    }

    private func jumpFromBoard(to id: String) {
        boardOpen = false
        if history?.messages.contains(where: { $0.id == id }) == true {
            pendingJumpMessageID = id
        } else {
            jump(to: id)
        }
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
        guard !dictating, !busy, !composing, !boardOpen, workspace.workspaceGeneration == generation,
              let group = history?.group, group.id == groupID, !group.archived else { return }
        let roster = members(group)
        let content = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !content.isEmpty || !attachments.isEmpty else { return }
        let plan = plan(roster, group: group)
        if plan.discuss != nil && (history?.canDiscuss != true || nextWork != nil) {
            errorText = "当前群无法讨论，请重新选择谁来答"
            return
        }
        if case .member(let id) = answer, !roster.contains(where: { $0.id == id }), plan.mentions.isEmpty {
            errorText = "成员已离群，请重新选择谁来答"
            return
        }
        let mentions = plan.mentions
        let clientID = UUID().uuidString
        var fields: GroupFields = [
            "groupId": .string(groupID), "clientId": .string(clientID), "content": .string(content),
            "mentions": .array(mentions.map(JSONValue.string)), "fileIds": .array(attachments.map { .string($0.id) }),
        ]
        if let reply { fields["quoteId"] = .string(reply.id) }
        if let discuss = plan.discuss { fields["discuss"] = .string(discuss.rawValue) }
        let work = workSelection.reserve(in: &fields)
        let message = NativeGroupMessage(sending: clientID, content: content, quoteId: reply?.id,
                                         mentions: mentions, files: attachments, discuss: plan.discuss)
        let item = Outgoing(id: clientID, message: message, fields: fields, workTitle: work?.displayTitle())
        outgoing.append(item)
        answer = .automatic
        caret = 0; dismissedMention = nil
        draft = ""; picked = []; reply = nil; attachments = []; before = nil; errorText = ""
        scrollToBottomTick += 1
        deliver(item)
    }

    /// Messages leave in the order they were written; a retry repeats the same operation ID.
    private func deliver(_ item: Outgoing) {
        let previous = delivering
        delivering = Task {
            await previous?.value
            guard workspace.workspaceGeneration == generation, item.fields["groupId"] == .string(groupID) else { return }
            if item.message.discuss != nil && history?.canDiscuss != true {
                if let index = outgoing.firstIndex(where: { $0.id == item.id }) {
                    outgoing[index].error = "当前群无法讨论"
                }
                return
            }
            do {
                let ack = try await groupRequest(workspace, "send", item.fields, as: NativeGroupAck.self)
                workSelection.acknowledge(clientID: item.id)
                if let index = outgoing.firstIndex(where: { $0.id == item.id }) { outgoing[index].sentID = ack.id }
                revision += 1
            } catch {
                workSelection.setSending(false, clientID: item.id)
                if nextWork != nil { answer = answer.resolved(canDiscuss: false) }
                if let index = outgoing.firstIndex(where: { $0.id == item.id }) { outgoing[index].error = CoreError.wrap(error).message }
            }
        }
    }

    private func retry(_ item: Outgoing) {
        guard let index = outgoing.firstIndex(where: { $0.id == item.id }) else { return }
        workSelection.setSending(true, clientID: item.id)
        outgoing[index].error = nil
        deliver(outgoing[index])
    }

    private func stopAll(_ open: [NativeGroupDelivery]) {
        var roots = Set<String>()
        let messages = open.filter { roots.insert($0.rootId).inserted }.map(\.messageId)
        guard !busy, !messages.isEmpty else { return }
        busy = true
        Task {
            defer { busy = false; revision += 1 }
            for id in messages {
                do { _ = try await request("stop", ["messageId": .string(id)]) } catch { errorText = CoreError.wrap(error).message }
            }
        }
    }

    private func action(_ op: String, _ messageID: String, _ delivery: NativeGroupDelivery? = nil) {
        guard !busy else { return }
        var fields: GroupFields = ["messageId": .string(messageID)]
        if let delivery { fields["deliveryId"] = .string(delivery.id) }
        busy = true
        errorText = ""
        Task {
            defer { busy = false; revision += 1 }
            do { _ = try await request(op, fields); mutation = NativeGroupMutation() } catch { errorText = CoreError.wrap(error).message }
        }
    }

    private func request(_ op: String, _ fields: GroupFields) async throws -> NativeGroupAck {
        let body = mutation.body(op, fields.merging(["groupId": .string(groupID)]) { _, value in value })
        return try await groupRequest(workspace, op, body, as: NativeGroupAck.self)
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

/// TextField selection bindings require iOS 18 / macOS 15. Keep native selection,
/// undo and marked text intact by writing back only edits made outside the field.
@MainActor
private struct GroupDraftField {
    @Binding var text: String
    @Binding var caret: Int
    @Binding var focused: Bool
    @Binding var composing: Bool
    @Binding var height: CGFloat
    let menuOpen: Bool
    let onKey: (KeyEquivalent) -> Bool

    private var selection: NSRange {
        NSRange(location: min(caret, text.utf16.count), length: 0)
    }

    #if os(macOS)
    func makeCoordinator() -> Coordinator { Coordinator(self) }

    @MainActor final class Coordinator: NSObject {
        var field: GroupDraftField
        var updating = false
        init(_ field: GroupDraftField) { self.field = field }
    }
    #endif
}

#if os(macOS)
extension GroupDraftField: NSViewRepresentable {
    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSScrollView()
        scroll.drawsBackground = false
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        let editor = ComposerNSTextView()
        editor.isRichText = false
        editor.drawsBackground = false
        editor.font = AppFonts.platformFont(15)
        editor.textColor = NSColor(Theme.foreground)
        editor.isVerticallyResizable = true
        editor.isHorizontallyResizable = false
        editor.autoresizingMask = [.width]
        editor.textContainer?.widthTracksTextView = true
        editor.textContainer?.containerSize = NSSize(width: 0, height: CGFloat.greatestFiniteMagnitude)
        editor.textContainer?.lineFragmentPadding = 0
        editor.delegate = context.coordinator
        scroll.documentView = editor
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        guard let editor = scroll.documentView as? ComposerNSTextView else { return }
        context.coordinator.field = self
        editor.onFocus = { focused = $0 }
        editor.onComposing = { composing = $0 }
        editor.onContentHeight = { height = $0 }
        editor.onKey = { code in
            if let flags = NSApp.currentEvent?.modifierFlags,
               !flags.intersection([.command, .control, .option, .shift]).isEmpty { return false }
            switch code {
            case 125: return onKey(.downArrow)
            case 126: return onKey(.upArrow)
            case 48: return onKey(.tab)
            case 53: return onKey(.escape)
            case 36, 76: return onKey(.return)
            default: return false
            }
        }
        if !editor.hasMarkedText(), editor.string != text {
            context.coordinator.updating = true
            editor.string = text
            editor.setSelectedRange(selection)
            editor.scrollRangeToVisible(selection)
            context.coordinator.updating = false
            DispatchQueue.main.async { [weak editor] in editor?.reportContentHeight() }
        }
        if focused, editor.window?.firstResponder !== editor {
            DispatchQueue.main.async { [weak editor] in
                guard let editor, focused else { return }
                editor.window?.makeFirstResponder(editor)
            }
        }
    }
}

extension GroupDraftField.Coordinator: NSTextViewDelegate {
    func textDidChange(_ notification: Notification) {
        guard !updating, let editor = notification.object as? ComposerNSTextView else { return }
        field.text = editor.string
        field.caret = editor.selectedRange().location
        editor.reportContentHeight()
    }

    func textViewDidChangeSelection(_ notification: Notification) {
        guard !updating, let editor = notification.object as? NSTextView else { return }
        field.caret = editor.selectedRange().location
    }
}
#else
// iPhone and iPad keep the system field: input methods, dictation and autocorrect behave as everywhere else.
// It does not report the caret, so a mention is matched at the end of the draft.
extension GroupDraftField: View {
    var body: some View { GroupDraftTextField(field: self) }
}

private struct GroupDraftTextField: View {
    let field: GroupDraftField
    @FocusState private var active: Bool

    var body: some View {
        TextField("", text: field.$text, axis: .vertical)
            .textFieldStyle(.plain).font(Theme.font(15)).lineLimit(1...6)
            .focused($active)
            .onSubmit { _ = field.onKey(.return) }
            .onKeyPress(keys: [.upArrow, .downArrow, .tab, .escape], phases: .down) { press in
                field.menuOpen && press.modifiers.isEmpty && field.onKey(press.key) ? .handled : .ignored
            }
            .onChange(of: field.text) { _, next in field.caret = next.utf16.count }
            .onChange(of: active) { _, next in field.focused = next }
            .onChange(of: field.focused, initial: true) { _, next in if active != next { active = next } }
    }
}
#endif
