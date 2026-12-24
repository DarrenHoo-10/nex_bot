import SwiftUI
import NexClientKit

/// A dispatch in a Bot chat: one card per collaboration, updated in place. Without data (an older Core) it is the plain marker.
struct BotDispatchRow: View {
    let message: AgentMessage
    let workspace: WorkspaceStore
    /// Answers the Bot's own question from the composer.
    let reply: (BotCollaboration) -> Void
    let open: (String) -> Void

    var body: some View {
        let feed = workspace.collaborations
        let item = message.cliDispatchID.flatMap { feed.byID[$0] }
        if let item, message.cliDispatchEvent == "start" {
            BotCollaborationCard(item: item, workspace: workspace, reply: reply, open: open)
                .modifier(ReportsVisibility { feed.setVisible(item.id, $0) })
                .onAppear { feed.place(item.id) }
        } else if let item, feed.placed.contains(item.id) {
            EmptyView()
        } else if let key = message.cliSessionKey {
            CliDispatchMarkerView(message: message) { open(key) }
        }
    }
}

struct ReportsVisibility: ViewModifier {
    let change: (Bool) -> Void
    func body(content: Content) -> some View {
        if #available(iOS 18.0, macOS 15.0, *) {
            content.onScrollVisibilityChange(threshold: 0.35, change).onDisappear { change(false) }
        } else {
            content.onAppear { change(true) }.onDisappear { change(false) }
        }
    }
}

/// Keeps the collaborations fresh for the whole workspace. A view of its own, so a poll redraws nothing else.
struct CollaborationFollower: View {
    let workspace: WorkspaceStore
    @Environment(\.scenePhase) private var phase

    private struct Key: Equatable { let sync: SyncIdentity?, botID: String, active: Bool }

    var body: some View {
        let key = Key(sync: workspace.sync, botID: workspace.selectedBotID ?? "", active: phase != .background)
        Color.clear.frame(width: 0, height: 0).accessibilityHidden(true)
            .task(id: key) {
                guard key.active, key.sync != nil else { return }
                await workspace.collaborations.follow(.bot(key.botID), client: workspace.client)
            }
    }
}

/// What this Bot or group still has running, above the composer while its card is out of sight.
struct CollaborationDock: View {
    let workspace: WorkspaceStore
    let scope: BotCollaborationFeed.Scope
    /// The chat has its messages, so a card that belongs on screen is there.
    let loaded: Bool
    let show: (BotCollaboration) -> Void
    /// The first visibility report comes after layout; until then a card on screen would flash its bar.
    @State private var ready = false

    var body: some View {
        let feed = workspace.collaborations
        let items = feed.open(scope).filter { !feed.visible.contains($0.id) }
        VStack(spacing: 0) {
            if ready, let first = items.first { bar(first, more: items.count - 1) }
        }
        .task(id: "\(scope)|\(loaded)") {
            ready = false
            guard loaded else { return }
            try? await Task.sleep(for: .milliseconds(450))
            if !Task.isCancelled { ready = true }
        }
    }

    private func bar(_ item: BotCollaboration, more: Int) -> some View {
        let waiting = item.state.tone == .waiting
        let shape = RoundedRectangle(cornerRadius: 14, style: .continuous)
        return Button { show(item) } label: {
            HStack(spacing: 10) {
                CollaborationMarks(members: item.members.prefix(4))
                VStack(alignment: .leading, spacing: 1) {
                    Text(item.title).font(Theme.font(14, weight: .semibold)).foregroundStyle(Theme.foreground).lineLimit(1)
                    Text(item.currentStep).font(Theme.font(12.5)).foregroundStyle(Theme.muted).lineLimit(1)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                if more > 0 { Text("还有 \(more) 个").font(Theme.font(12.5)).foregroundStyle(Theme.muted).fixedSize() }
                Text(waiting ? "去决定" : item.state.label).font(Theme.font(13, weight: .semibold))
                    .foregroundStyle(waiting ? Theme.approval : Theme.foreground).fixedSize()
            }
            .padding(.horizontal, 12).padding(.vertical, 8).frame(minHeight: 50)
            .glass(shape, strong: true, lift: .card).contentShape(shape)
        }
        .plainActionFeedback()
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(item.title)，\(item.state.label)，\(item.currentStep)")
        .accessibilityAddTraits(.isButton)
    }

}

extension CollaborationDock {
    /// The dock of a private chat: to the card, or to the lead's session when the card is on an older page.
    init(workspace: WorkspaceStore, conversation: ConversationStore, open: @escaping (String) -> Void) {
        self.init(workspace: workspace, scope: .bot(conversation.botID), loaded: conversation.isLoaded) { item in
            if let message = conversation.messages.last(where: { $0.cliDispatchID == item.id && $0.cliDispatchEvent == "start" }) {
                workspace.collaborations.jump = .init(botID: conversation.botID, messageID: message.id)
            } else if let key = item.members.first?.sessionKey { open(key) }
        }
    }
}

/// Brings the card a bar points at into view.
struct CollaborationJump: ViewModifier {
    let workspace: WorkspaceStore
    let botID: String
    let scroll: (String) -> Void
    func body(content: Content) -> some View {
        content.onChange(of: workspace.collaborations.jump) { _, target in
            guard let target, target.botID == botID else { return }
            workspace.collaborations.jump = nil
            scroll("msg:\(target.messageID)")
        }
    }
}

/// Who is on it, overlapping, without names.
private struct CollaborationMarks: View {
    let members: ArraySlice<BotCollaboration.Member>
    var body: some View {
        HStack(spacing: -7) {
            ForEach(members) { member in
                AgentEngineIcon(engine: member.engine, size: 18, showStatusDot: false)
                    .padding(3).background(Theme.card, in: Circle())
            }
        }.accessibilityHidden(true)
    }
}

/// The contact list's second line while a Bot has work open.
extension WorkspaceStore {
    func collaborationLine(_ scope: BotCollaborationFeed.Scope) -> (text: String, waiting: Bool)? {
        guard let item = collaborations.open(scope).first else { return nil }
        return item.state.tone == .waiting ? ("等你决定：" + item.currentStep, true) : (item.currentStep, false)
    }
}

struct BotCollaborationCard: View {
    let item: BotCollaboration
    let workspace: WorkspaceStore
    let reply: (BotCollaboration) -> Void
    let open: (String) -> Void
    @State private var toggled: Bool?

    private var expanded: Bool { toggled ?? item.open }

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Button { toggled = !expanded } label: {
                HStack(spacing: 10) {
                    VStack(alignment: .leading, spacing: 1) {
                        Text(item.title).font(Theme.font(15, weight: .semibold)).foregroundStyle(Theme.foreground).lineLimit(1)
                        if !expanded {
                            if item.open { Text(item.currentStep).font(Theme.font(13)).foregroundStyle(Theme.muted).lineLimit(1) } else { facts }
                        }
                    }
                    Spacer(minLength: 4)
                    if !expanded { CollaborationMarks(members: item.members.prefix(3)) }
                    Text(item.state.label).font(Theme.font(13, weight: .medium)).foregroundStyle(color(item.state.tone)).fixedSize()
                    clock
                    Image(systemName: "chevron.down").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.muted)
                        .rotationEffect(.degrees(expanded ? 180 : 0))
                }
                .padding(.horizontal, 10).frame(minHeight: 46).contentShape(Rectangle())
            }
            .buttonStyle(.plain).accessibilityLabel("\(item.title)，\(item.state.label)").accessibilityHint(expanded ? "收起" : "展开")
            if expanded {
                ForEach(item.members) { member in
                    row(member)
                    if !member.openIssues.isEmpty {
                        CliReviewIssueList(issues: member.openIssues).padding(.leading, 49).padding(.trailing, 10).padding(.bottom, 6)
                    }
                }
            }
            ForEach(item.requests) { request in
                BotCollaborationAsk(request: request, who: item.members.first { $0.sessionKey == request.key }?.label, workspace: workspace,
                                    answered: { await workspace.collaborations.load(item.scope, client: workspace.client) }, open: open)
            }
            if item.status == "needs_user", item.requests.isEmpty, let question = item.question {
                VStack(alignment: .leading, spacing: 10) {
                    Text(question).font(Theme.font(14, weight: .semibold)).foregroundStyle(Theme.foreground)
                    CollaborationChoice(title: "回复", primary: true) { reply(item) }
                }
                .padding(12).frame(maxWidth: .infinity, alignment: .leading)
                .background(Theme.approval.opacity(0.12), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            }
            if expanded {
                if item.open { StopCollaboration(item: item, workspace: workspace) }
                else { facts.padding(.horizontal, 10).padding(.bottom, 8) }
            }
        }
        .padding(6)
        .frame(maxWidth: 600, alignment: .leading)
        .background(Theme.inset, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.vertical, 6)
        // Finishing folds the card, also for someone who had opened it by hand.
        .onChange(of: item.open) { toggled = nil }
    }

    @ViewBuilder private var facts: some View {
        if !item.facts.isEmpty {
            HStack(spacing: 5) {
                Text(item.facts).foregroundStyle(Theme.muted)
                if let changes = item.changes, changes.additions + changes.deletions > 0 {
                    Text("+\(changes.additions)").foregroundStyle(Theme.success)
                    Text("−\(changes.deletions)").foregroundStyle(Theme.danger)
                }
            }.font(Theme.font(13)).lineLimit(1)
        }
    }

    @ViewBuilder private var clock: some View {
        let start = Date(timeIntervalSince1970: item.createdAt / 1000)
        Group {
            if let end = item.endedAt {
                Text(Duration.milliseconds(end - item.createdAt).formatted(.time(pattern: .minuteSecond)))
            } else {
                Text(timerInterval: start...Date.distantFuture, countsDown: false, showsHours: false)
            }
        }
        .font(Theme.font(13).monospacedDigit()).foregroundStyle(Theme.muted).multilineTextAlignment(.trailing).frame(width: 46, alignment: .trailing)
    }

    private func row(_ member: BotCollaboration.Member) -> some View {
        let state = item.state(of: member)
        return Button { if let key = member.sessionKey { open(key) } } label: {
            HStack(spacing: 11) {
                AgentEngineIcon(engine: member.engine, size: 28, showStatusDot: false)
                VStack(alignment: .leading, spacing: 1) {
                    HStack(spacing: 7) {
                        Text(member.label).font(Theme.font(14, weight: .semibold)).foregroundStyle(Theme.foreground)
                        if !item.alone { Text(member.role).font(Theme.font(13)).foregroundStyle(Theme.muted) }
                    }
                    Text(member.activity).font(Theme.font(13)).foregroundStyle(Theme.muted).lineLimit(1)
                }
                Spacer(minLength: 4)
                Text(state.label).font(Theme.font(13, weight: .medium)).foregroundStyle(color(state.tone)).fixedSize()
                Image(systemName: "chevron.right").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.muted)
            }
            .padding(.horizontal, 10).frame(minHeight: 56)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain).disabled(member.sessionKey == nil)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(member.label)，\(item.alone ? "" : member.role + "，")\(member.activity)，\(state.label)")
        .accessibilityHint("查看会话")
        .accessibilityAddTraits(.isButton)
    }

    private func color(_ tone: BotCollaboration.Tone) -> Color {
        switch tone {
        case .running: Theme.foreground
        case .waiting: Theme.approval
        case .done: Theme.success
        case .failed: Theme.danger
        case .idle: Theme.muted
        }
    }
}

/// What the reviewer sent back, under the reviewer.
struct CliReviewIssueList: View {
    let issues: [CliReviewIssue]
    var size: CGFloat = 13
    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            ForEach(Array(issues.prefix(3).enumerated()), id: \.offset) { _, entry in
                (Text(entry.severe ? "严重 " : "").foregroundColor(Theme.danger).fontWeight(.semibold) + Text(entry.issue))
                    .lineLimit(2).fixedSize(horizontal: false, vertical: true)
            }
            if issues.count > 3 { Text("还有 \(issues.count - 3) 个").foregroundStyle(Theme.muted) }
        }
        .font(Theme.font(size)).foregroundStyle(Theme.foreground)
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

struct CollaborationChoice: View {
    let title: String
    var primary = false
    var chosen = false
    let action: () -> Void
    var body: some View {
        Button(action: action) {
            HStack(spacing: 6) {
                if chosen { Image(systemName: "checkmark").font(.system(size: 12, weight: .semibold)) }
                Text(title).font(Theme.font(14, weight: .medium)).multilineTextAlignment(.leading)
            }
            .foregroundStyle(primary ? Theme.primaryForeground : Theme.foreground)
            .padding(.horizontal, 14).padding(.vertical, 8).frame(minHeight: 44)
            .background(primary ? Theme.primary : Theme.card, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            .contentShape(Rectangle())
        }.plainActionFeedback()
    }
}

/// Asks once in place, then stops everyone on it.
private struct StopCollaboration: View {
    let item: BotCollaboration
    let workspace: WorkspaceStore
    @State private var asking = false
    @State private var busy = false
    @State private var error = ""

    var body: some View {
        HStack(spacing: 4) {
            Text(asking ? (item.alone ? "停下来？" : "停下所有成员？") : error).font(Theme.font(13))
                .foregroundStyle(asking ? Theme.muted : Theme.danger)
            Spacer(minLength: 8)
            if asking {
                action("不停", Theme.foreground) { asking = false }
                action(busy ? "正在停止…" : "停止", Theme.danger, run: stop)
            } else {
                action("停止", Theme.muted) { error = ""; asking = true }
            }
        }
        .padding(.leading, 10).disabled(busy)
    }

    private func action(_ title: String, _ color: Color, run: @escaping () -> Void) -> some View {
        Button(action: run) {
            Text(title).font(Theme.font(13, weight: .medium)).foregroundStyle(color)
                .padding(.horizontal, 10).frame(minHeight: 44).contentShape(Rectangle())
        }.plainActionFeedback()
    }

    private func stop() {
        busy = true
        Task {
            defer { busy = false; asking = false }
            do { try await workspace.collaborations.stop(item, client: workspace.client) }
            catch { self.error = CoreError.wrap(error).message }
        }
    }
}

private struct BotCollaborationAsk: View {
    #if os(iOS)
    @Environment(Navigation.self) private var nav: Navigation?
    #endif
    let request: CliRequest
    let who: String?
    let workspace: WorkspaceStore
    let answered: () async -> Void
    let open: (String) -> Void
    /// Stays marked until Core drops the request, so nothing jumps back between the tap and the next refresh.
    @State private var chosen: String?
    @State private var error = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            (Text(who.map { $0 + " " } ?? "").foregroundColor(Theme.approval) + Text(request.inlineTitle))
                .font(Theme.font(14, weight: .semibold))
            if request.kind == .permission && !AgentSessionLayout.isPhone {
                if let detail = request.detail {
                    Text(verbatim: detail).font(.caption.monospaced()).textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)
                }
            } else if let detail = request.inlineDetail {
                Text(detail).font(.system(size: 12, design: .monospaced)).foregroundStyle(Theme.muted).lineLimit(6)
            }
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 8) { buttons }
                VStack(alignment: .leading, spacing: 8) { buttons }
            }
            if !error.isEmpty { Text(error).font(Theme.font(13)).foregroundStyle(Theme.danger) }
        }
        .padding(12).frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.approval.opacity(0.12), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .disabled(chosen != nil)
    }

    @ViewBuilder private var buttons: some View {
        if AgentSessionLayout.isPhone && (request.kind == .permission || request.tool == "TerminalPrompt") {
            CollaborationChoice(title: "去处理", primary: true) {
                #if os(iOS)
                if let nav, request.kind == .permission {
                    nav.inbox.showPermission(key: request.key, id: request.id, nav: nav, fallback: open)
                } else { open(request.key) }
                #endif
            }
        } else if let choices = request.inlineChoices {
            ForEach(Array(choices.enumerated()), id: \.offset) { index, choice in
                if request.kind != .permission || choice.decision != .allow || request.permissionContent.canAllow(inConversation: false) {
                    CollaborationChoice(title: choice.label, primary: chosen.map { $0 == choice.label } ?? (index == request.primaryChoice), chosen: chosen == choice.label) { answer(choice) }
                }
            }
        } else {
            CollaborationChoice(title: "去处理", primary: true) { open(request.key) }
        }
    }

    private func answer(_ choice: CliRequest.Choice) {
        chosen = choice.label
        error = ""
        Task {
            do {
                try await workspace.client.cliAnswer(id: request.id, decision: choice.decision, answers: choice.answers)
                await answered()
            } catch { self.error = CoreError.wrap(error).message; chosen = nil }
        }
    }
}
