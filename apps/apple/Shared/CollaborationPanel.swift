import SwiftUI
import Observation
import NexClientKit

/// The chat or its window owns the presentation. Scrolling the source card out of a lazy stack
/// must not dismiss a member or discard an unsent message.
@MainActor @Observable
final class CollaborationPresentation {
    struct Target: Identifiable {
        let item: BotCollaboration
        var name: String
        var id: String { item.id }
    }
    var target: Target?
    var scrollID: String?
    var restored: String?
    private var source: String?
    private var afterDismiss: (() -> Void)?
    private var closing = false

    func show(_ item: BotCollaboration, member: BotCollaboration.Member? = nil, from button: String? = nil) {
        guard !closing else { return }
        guard let current = member ?? item.activeMember else { return }
        restored = nil
        source = button
        target = Target(item: item, name: current.name)
    }

    func close(then action: (() -> Void)? = nil) {
        guard target != nil, !closing else { return }
        closing = true
        afterDismiss = action
        target = nil
        #if os(macOS)
        dismissed()
        #endif
    }

    func dismissed() {
        closing = false
        let action = afterDismiss
        afterDismiss = nil
        if action == nil { restored = source }
        source = nil
        action?()
    }
}

struct CollaborationHost: ViewModifier {
    let workspace: WorkspaceStore
    let scope: BotCollaborationFeed.Scope
    let loaded: Bool
    let messageID: (BotCollaboration) -> String?
    let open: (String) -> Void
    @State private var presentation: CollaborationPresentation
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    init(workspace: WorkspaceStore, conversation: ConversationStore, presentation: CollaborationPresentation = CollaborationPresentation()) {
        _presentation = State(initialValue: presentation)
        self.workspace = workspace
        scope = .bot(conversation.botID)
        loaded = conversation.isLoaded
        messageID = { item in
            conversation.messages.last { $0.cliDispatchID == item.id && $0.cliDispatchEvent == "start" }.map { "msg:" + $0.id }
        }
        open = { AgentNotifier.shared.onOpenCliSession?($0) }
    }

    init(workspace: WorkspaceStore, groupID: String, history: NativeGroupHistory?, open: @escaping (String) -> Void) {
        self.workspace = workspace
        _presentation = State(initialValue: CollaborationPresentation())
        scope = .group(groupID)
        loaded = history != nil
        messageID = { item in
            guard let id = item.group?.messageId, history?.messages.contains(where: { $0.id == id }) == true else { return nil }
            return id
        }
        self.open = open
    }

    func body(content: Content) -> some View {
        let jump = workspace.collaborations.jump
        #if os(iOS)
        let presented = Binding(get: { presentation.target != nil }, set: { if !$0 { presentation.close() } })
        #else
        // Group chats have their own sheet, outside the window's detail column.
        let groupPanel = presentation.target?.item.group != nil
        #endif
        content.environment(presentation)
            #if os(iOS)
            .sheet(isPresented: presented, onDismiss: presentation.dismissed) {
                panel.presentationDetents([.fraction(0.72), .large]).presentationCornerRadius(26)
                    .presentationDragIndicator(.visible)
            }
            #else
            .padding(.trailing, groupPanel ? InspectorView.columnWidth : 0)
            .overlay(alignment: .trailing) {
                if groupPanel { panel.macInspectorColumn() }
            }
            #endif
            .onChange(of: scope) { presentation.close() }
            .task(id: loaded && jump?.scope == scope ? jump?.id : nil) {
                guard loaded, let jump, jump.scope == scope else { return }
                // Let initial unread/bottom positioning finish before an explicit jump.
                try? await Task.sleep(for: .milliseconds(250))
                guard !Task.isCancelled, workspace.collaborations.jump?.id == jump.id else { return }
                workspace.collaborations.jump = nil
                if let id = messageID(jump) {
                    presentation.scrollID = id
                } else {
                    presentation.show(workspace.collaborations.byID[jump.id] ?? jump)
                }
            }
    }

    @ViewBuilder private var panel: some View {
        if let target = presentation.target {
            CollaborationPanel(workspace: workspace, presentation: presentation, target: target, open: open)
                .id(target.id).transaction { if reduceMotion { $0.animation = nil } }
        }
    }
}

struct CollaborationJump: ViewModifier {
    @Environment(CollaborationPresentation.self) private var presentation
    let scroll: (String) -> Void

    func body(content: Content) -> some View {
        content.onChange(of: presentation.scrollID, initial: true) { _, target in
            guard let target else { return }
            presentation.scrollID = nil
            scroll(target)
        }
    }
}

private struct CollaborationEcho: Identifiable {
    let id = UUID().uuidString
    let at = Int(Date().timeIntervalSince1970 * 1000)
    let key, text: String
    let working: Bool
}

struct CollaborationPanel: View {
    let workspace: WorkspaceStore
    let presentation: CollaborationPresentation
    let target: CollaborationPresentation.Target
    let open: (String) -> Void
    @ScaledMetric private var scale: CGFloat = 1
    @State private var drafts: [String: String] = [:]
    @State private var sending: Set<String> = []
    @State private var receipts: [String: String] = [:]
    @State private var failures: [String: String] = [:]
    @State private var echoes: [CollaborationEcho] = []
    @State private var reload = 0
    @State private var retry: [String: CollaborationEcho] = [:]
    @AccessibilityFocusState private var headingFocused: Bool

    private var item: BotCollaboration { workspace.collaborations.byID[target.id] ?? target.item }
    private var member: BotCollaboration.Member? {
        item.members.first { $0.name == target.name } ?? item.members.first
    }

    private var liveKey: String? {
        guard let member, let current = workspace.collaborations.byID[target.id] else { return nil }
        return current.liveSessionKey(for: member)
    }

    var body: some View {
        VStack(spacing: 0) {
            header
            if let member {
                if let key = liveKey {
                    MemberTranscript(workspace: workspace, item: item, member: member, key: key,
                                     reload: reload, echoes: echoes.filter { $0.key == key },
                                     open: openSession, presentation: presentation)
                        .id(key)
                    composer(member, key: key)
                } else {
                    ScrollView {
                        VStack(alignment: .leading, spacing: 10) {
                            Text(member.activity.isEmpty ? item.title : member.activity).textSelection(.enabled)
                            if !member.openIssues.isEmpty { CliReviewIssueList(issues: member.openIssues) }
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding()
                    }
                }
            }
        }
        .padding(.top, AgentSessionLayout.isPhone ? 12 : 6)
        #if os(iOS)
        .background(Theme.canvas)
        #endif
        .privacySensitive()
        .accessibilityAction(.escape) { presentation.close() }
        .onAppear { headingFocused = true }
    }

    private var header: some View {
        HStack(spacing: 0) {
            ScrollViewReader { proxy in
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 4) {
                        ForEach(item.members) { person in
                            let active = person.name == member?.name
                            Button { presentation.target?.name = person.name } label: {
                                HStack(spacing: 6) {
                                    CollaborationIcon(engine: person.engine, size: 20)
                                    Text(person.label).font(Theme.font(13 * scale, weight: .medium))
                                    if item.members.contains(where: { $0.engine == person.engine && $0.name != person.name }) {
                                        Text(person.name).font(Theme.font(12 * scale))
                                    }
                                }
                                .foregroundStyle(active ? Theme.foreground : Theme.muted)
                                .padding(.horizontal, 9).frame(minHeight: 36)
                                .background(active ? Theme.inset : Color.clear, in: Capsule())
                                .frame(minHeight: 44).contentShape(Rectangle())
                            }
                            .buttonStyle(.plain).id(person.name).disabled(person.sessionKey == nil)
                            .accessibilityLabel("\(person.label)，\(person.role)，\(person.name)")
                            .accessibilityAddTraits(active ? .isSelected : [])
                        }
                    }
                }
                .onChange(of: member?.name, initial: true) { _, name in
                    if let name { proxy.scrollTo(name, anchor: .center) }
                }
            }
            #if os(macOS)
            if let key = liveKey {
                RoundIconButton(symbol: "arrow.up.right", help: "打开会话") { openSession(key) }
            }
            RoundIconButton(symbol: "xmark", help: "关闭") { presentation.close() }
                .keyboardShortcut(.cancelAction).accessibilityFocused($headingFocused)
            #else
            if let key = liveKey {
                Button { openSession(key) } label: {
                    Image(systemName: "arrow.up.right").frame(width: 44, height: 44).contentShape(Rectangle())
                }.accessibilityLabel("打开会话").help("打开会话")
            }
            Button { presentation.close() } label: {
                Image(systemName: "xmark").frame(width: 44, height: 44).contentShape(Rectangle())
            }.accessibilityLabel("关闭").keyboardShortcut(.cancelAction).accessibilityFocused($headingFocused)
            #endif
        }
        .buttonStyle(.plain).foregroundStyle(Theme.muted).padding(.leading, 10)
        #if os(macOS)
        .padding(.trailing, 14)
        #else
        .padding(.trailing, 4)
        #endif
    }

    private func openSession(_ key: String) {
        guard liveKey == key else { return }
        presentation.close { open(key) }
    }

    private func composer(_ member: BotCollaboration.Member, key: String) -> some View {
        let text = (drafts[key] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        return VStack(alignment: .leading, spacing: 6) {
            if let error = failures[key] { Text(error).foregroundStyle(Theme.danger) }
            if let notice = receipts[key] { Text(notice).foregroundStyle(Theme.muted) }
            HStack(alignment: .bottom, spacing: 4) {
                TextField("直接跟 \(member.label) 说…", text: Binding(
                    get: { drafts[key] ?? "" }, set: { drafts[key] = $0 }
                ), axis: .vertical)
                .textFieldStyle(.plain).lineLimit(1...5).padding(.leading, 12).padding(.vertical, 12)
                .id(key).disabled(sending.contains(key))
                Button { send(text, to: key, member: member) } label: {
                    Image(systemName: "arrow.up").foregroundStyle(Theme.primaryForeground)
                        .frame(width: 36, height: 36).background(Theme.primary, in: RoundedRectangle(cornerRadius: 11))
                        .frame(width: 44, height: 44).contentShape(Rectangle())
                }
                .buttonStyle(.plain).accessibilityLabel("发送").disabled(sending.contains(key) || text.isEmpty)
            }
            .padding(3).font(Theme.font(14 * scale))
            .background(Theme.inset, in: RoundedRectangle(cornerRadius: 16))
        }.font(Theme.font(13 * scale)).padding(12)
    }

    private func send(_ text: String, to key: String, member: BotCollaboration.Member) {
        guard presentation.target?.id == item.id, !text.isEmpty, sending.insert(key).inserted else { return }
        let echo = retry[key].flatMap { $0.text == text ? $0 : nil }
            ?? CollaborationEcho(key: key, text: text, working: ["running", "waiting"].contains(member.status))
        receipts[key] = nil
        failures[key] = nil
        Task {
            defer { sending.remove(key) }
            guard liveKey == key else { return }
            do {
                receipts[key] = try await workspace.client.cliInterject(key: key, text: text, working: echo.working, id: echo.id)
                retry[key] = nil
                drafts[key] = nil
                echoes.append(echo)
                reload += 1
            } catch {
                failures[key] = CoreError.wrap(error).message
                retry[key] = echo
            }
        }
    }
}

private struct MemberTranscript: View {
    let workspace: WorkspaceStore
    let item: BotCollaboration
    let member: BotCollaboration.Member
    let key: String
    let reload: Int
    let echoes: [CollaborationEcho]
    let open: (String) -> Void
    let presentation: CollaborationPresentation
    @Environment(\.scenePhase) private var phase
    @State private var rows: [CliItem]?
    @State private var entries: [Entry] = []
    @State private var error = ""
    @State private var following = true
    @ScaledMetric private var scale: CGFloat = 1

    private struct Entry: Identifiable {
        let id: String
        var text = ""
        var user = false
        var event = false
        var tools: [CliItem] = []

        static func parse(_ items: [CliItem]) -> [Entry] {
            var out: [Entry] = []
            for row in items {
                switch row.kind {
                case .tool:
                    if out.last?.tools.isEmpty == false { out[out.count - 1].tools.append(row) }
                    else { out.append(Entry(id: row.id, tools: [row])) }
                case .user:
                    let clean = CliTranscript.stripLeadingMemoryContext(CliTranscript.unwrapPastedContent(row.text))
                    if let card = CliTeamCard.parse(clean) {
                        let detail = card.brief ?? card.goal ?? card.body ?? card.subtitle ?? ""
                        out.append(Entry(id: row.id, text: card.heading + (detail.isEmpty ? "" : " · " + String(detail.prefix(400))), event: true))
                    } else {
                        let text = CliTranscript.summarizeUserMessage(clean)
                            .replacingOccurrences(of: #"^\s*\[来自 Bot「[^」\r\n]+」，不是用户本人\]\s*"#, with: "", options: .regularExpression)
                            .replacingOccurrences(of: #"\n+你负责带队和把关。[\s\S]*$"#, with: "", options: .regularExpression)
                            .trimmingCharacters(in: .whitespacesAndNewlines)
                        if !text.isEmpty && !text.hasPrefix("<!-- nexagent-team:") && !text.hasPrefix("[NexAgent team]") {
                            out.append(Entry(id: row.id, text: text, user: true))
                        }
                    }
                case .assistant where !row.text.isEmpty: out.append(Entry(id: row.id, text: row.text))
                case .notice where row.level != .info: out.append(Entry(id: row.id, text: row.text, event: true))
                default: break
                }
            }
            return out
        }
    }

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 12) {
                    if rows == nil, error.isEmpty { ProgressView() }
                    ForEach(entries) { row in
                        if !row.tools.isEmpty { MemberTools(tools: row.tools) }
                        else if row.user { bubble(row.text) }
                        else if row.event { Text(row.text).foregroundStyle(Theme.muted) }
                        else { MarkdownText(source: row.text).equatable() }
                    }
                    ForEach(echoes) { echo in
                        if rows?.contains(where: { $0.kind == .user && $0.ts >= echo.at - 5000 && $0.text.contains(echo.text) }) != true {
                            bubble(echo.text)
                        }
                    }
                    if !member.openIssues.isEmpty { CliReviewIssueList(issues: member.openIssues) }
                    if !member.activity.isEmpty {
                        HStack(alignment: .firstTextBaseline, spacing: 8) {
                            if member.status == "running" {
                                Circle().fill(Theme.brand.opacity(0.55)).frame(width: 7, height: 7)
                            }
                            Text(member.activity).fontWeight(.medium)
                        }
                    }
                    ForEach(item.requests.filter { $0.key == key }) { request in
                        BotCollaborationAsk(request: request, who: nil, workspace: workspace, answered: {
                            await workspace.collaborations.load(item.scope, client: workspace.client)
                        }, open: open, panel: presentation)
                    }
                    if !error.isEmpty { Text(error).foregroundStyle(Theme.danger) }
                    Color.clear.frame(height: 1).id("tail")
                        .modifier(ReportsVisibility { following = $0 })
                }
                .padding(.horizontal, 16).padding(.top, 10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .font(Theme.font(14 * scale))
            }
            #if os(iOS)
            .scrollDismissesKeyboard(.interactively)
            #endif
            .onChange(of: rows) { prior, _ in
                if prior == nil || following { proxy.scrollTo("tail", anchor: .bottom) }
            }
            .onChange(of: echoes.last?.id) { proxy.scrollTo("tail", anchor: .bottom) }
            .overlay(alignment: .bottomTrailing) {
                if !following {
                    Button { proxy.scrollTo("tail", anchor: .bottom) } label: {
                        Image(systemName: "arrow.down").frame(width: 44, height: 44).background(Theme.inset, in: Circle())
                    }.buttonStyle(.plain).padding(8).accessibilityLabel("回到底部")
                }
            }
        }
        .task(id: "\(phase == .active)-\(reload)") {
            guard phase == .active else { return }
            repeat {
                do {
                    let page = try await workspace.client.cliItems(key: key)
                    guard !Task.isCancelled else { return }
                    if rows != page.items {
                        entries = Entry.parse(page.items)
                        rows = page.items
                    }
                    error = ""
                } catch {
                    guard !Task.isCancelled else { return }
                    self.error = CoreError.wrap(error).message
                }
                do { try await Task.sleep(for: .seconds(2)) } catch { return }
            } while !Task.isCancelled && presentation.target?.id == item.id
        }
    }

    private func bubble(_ text: String) -> some View {
        Text(text).padding(.horizontal, 12).padding(.vertical, 9)
            .background(Theme.brandSoft, in: RoundedRectangle(cornerRadius: 14))
            .frame(maxWidth: .infinity, alignment: .trailing).padding(.leading, 22)
    }
}

private struct MemberTools: View {
    let tools: [CliItem]
    @State private var expanded = false
    @ScaledMetric private var size: CGFloat = 13

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if tools.count > 1 {
                Button { expanded.toggle() } label: {
                    HStack {
                        if !expanded, let last = tools.last { step(last) }
                        Spacer(minLength: 0)
                        Text("\(tools.count) 步")
                        Image(systemName: expanded ? "chevron.up" : "chevron.down")
                    }.frame(minHeight: 44).contentShape(Rectangle())
                }.buttonStyle(.plain)
            }
            if expanded || tools.count == 1 {
                ForEach(tools) { step($0) }
            }
        }.font(Theme.font(size)).foregroundStyle(Theme.muted)
    }

    private func step(_ tool: CliItem) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Image(systemName: tool.status == .running ? "ellipsis" : tool.status == .ok ? "checkmark" : "xmark")
            Text(tool.name).fontWeight(.medium)
            Text(tool.input).lineLimit(expanded ? nil : 1)
        }
        .foregroundStyle(tool.status == .error ? Theme.danger : tool.status == .running ? Theme.foreground : Theme.muted)
    }
}
