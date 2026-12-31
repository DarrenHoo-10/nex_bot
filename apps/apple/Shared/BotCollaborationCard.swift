import SwiftUI
import NexClientKit

/// A dispatch in a Bot chat: one card per collaboration, updated in place. Without data (an older Core) it is the plain marker.
struct BotDispatchRow: View {
    let message: AgentMessage
    let workspace: WorkspaceStore
    /// Answers the Bot's own question from the composer.
    let reply: (BotCollaboration) -> Void
    var inputFocus: ((Bool) -> Void)? = nil
    let open: (String) -> Void

    var body: some View {
        let feed = workspace.collaborations
        let item = message.cliDispatchID.flatMap { feed.byID[$0] }
        if let item, message.cliDispatchEvent == "start" {
            BotCollaborationCard(item: item, workspace: workspace, reply: reply, open: open, inputFocus: inputFocus)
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
    init(workspace: WorkspaceStore, conversation: ConversationStore) {
        self.init(workspace: workspace, scope: .bot(conversation.botID), loaded: conversation.isLoaded) { item in
            workspace.collaborations.jump = item
        }
    }
}

struct CollaborationIcon: View {
    let engine: CliEngine?
    let size: CGFloat
    var body: some View {
        if let engine {
            AgentEngineIcon(engine: engine, size: size, showStatusDot: false)
        } else {
            Image(systemName: "person.crop.circle").resizable().scaledToFit()
                .frame(width: size, height: size).foregroundStyle(Theme.muted)
        }
    }
}

/// Who is on it, overlapping, without names.
private struct CollaborationMarks: View {
    let members: ArraySlice<BotCollaboration.Member>
    var body: some View {
        HStack(spacing: -7) {
            ForEach(members) { member in
                CollaborationIcon(engine: member.engine, size: 18)
                    .padding(3).background(Theme.card, in: Circle())
            }
        }.accessibilityHidden(true)
    }
}

extension WorkspaceStore {
    func collaborationLine(_ scope: BotCollaborationFeed.Scope) -> String? {
        guard let item = collaborations.open(scope).first, item.state.tone == .waiting else { return nil }
        return "等你定：" + item.currentStep
    }
}

struct CollaborationJobs: View {
    let workspace: WorkspaceStore
    let scope: BotCollaborationFeed.Scope
    let select: () -> Void
    @State private var all = false
    @ScaledMetric private var size: CGFloat = 13

    var body: some View {
        let jobs = workspace.collaborations.open(scope)
        if !jobs.isEmpty {
            VStack(alignment: .leading, spacing: 0) {
                ForEach(jobs.prefix(all ? jobs.count : 2)) { job in
                    Button {
                        workspace.collaborations.jump = job
                        select()
                    } label: {
                        HStack(spacing: 7) {
                            CollaborationMarks(members: job.members.prefix(2))
                            Text(job.title).lineLimit(1).frame(maxWidth: .infinity, alignment: .leading)
                            Text(job.state.label).fontWeight(.medium).lineLimit(1).layoutPriority(1)
                                .foregroundStyle(job.state.tone.color)
                        }
                        .frame(minHeight: AgentSessionLayout.isPhone ? 40 : 32)
                        .contentShape(Rectangle())
                    }
                    .accessibilityLabel("\(job.title)，\(job.state.label)")
                }
                if !all && jobs.count > 2 {
                    Button { all = true } label: {
                        Text("还有 \(jobs.count - 2) 件").foregroundStyle(Theme.muted)
                            .frame(maxWidth: .infinity, minHeight: AgentSessionLayout.isPhone ? 40 : 32, alignment: .leading)
                            .contentShape(Rectangle())
                    }
                }
            }
            .buttonStyle(.plain).font(Theme.font(size)).foregroundStyle(Theme.foreground)
            .padding(.leading, 52).padding(.trailing, 10)
        }
    }
}

struct BotCollaborationCard: View {
    let item: BotCollaboration
    let workspace: WorkspaceStore
    let reply: (BotCollaboration) -> Void
    let open: (String) -> Void
    var inputFocus: ((Bool) -> Void)? = nil
    @State private var toggled: Bool?
    @State private var showAll = false
    @State private var conflict: BotCollaboration.Question.Key?
    @ScaledMetric private var scale: CGFloat = 1

    private var expanded: Bool { toggled ?? item.open }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Button { toggled = !expanded } label: {
                VStack(alignment: .leading, spacing: 4) {
                    ViewThatFits(in: .horizontal) {
                        HStack(spacing: 10) { title; status }
                        VStack(alignment: .leading, spacing: 5) { title; status }
                    }
                    if !expanded {
                        if item.open {
                            Text(item.currentStep).font(Theme.font(13 * scale)).foregroundStyle(Theme.muted).lineLimit(1)
                        } else { facts }
                    }
                }
                .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading).contentShape(Rectangle())
            }
            .buttonStyle(.plain).accessibilityHint(expanded ? "收起" : "展开")
            if expanded {
                if !item.steps.isEmpty { relay }
                else {
                    ForEach(item.members) { member in
                        row(member)
                        if !member.openIssues.isEmpty { CliReviewIssueList(issues: member.openIssues).padding(.leading, 36) }
                    }
                }
                if let answer = item.visibleAnswer { CollaborationAnswer(text: answer.text) }
                if !item.open { facts }
            }
            ForEach(item.requests) { request in
                BotCollaborationAsk(request: request, who: item.members.first { $0.sessionKey == request.key }?.label, workspace: workspace,
                                    answered: { await workspace.collaborations.load(item.scope, client: workspace.client) }, open: open)
            }
            if let question = item.decision {
                CollaborationDecision(question: question, workspace: workspace, inputFocus: inputFocus).id(question.key)
            } else if item.needsDecision, item.requests.isEmpty, let question = item.question {
                VStack(alignment: .leading, spacing: 10) {
                    Text(question).font(Theme.font(15 * scale, weight: .semibold)).foregroundStyle(Theme.foreground)
                    CollaborationChoice(title: "回复", primary: true) { reply(item) }
                }
                .padding(14).frame(maxWidth: .infinity, alignment: .leading)
                .background(Theme.approval.opacity(0.12), in: RoundedRectangle(cornerRadius: 14))
            }
            if let conflict, item.decision?.key != conflict,
               case .conflict(let message) = workspace.collaborations.submissions[conflict] {
                Text(message).font(Theme.font(13 * scale)).foregroundStyle(Theme.muted)
            }
            if expanded && item.open { StopCollaboration(item: item, workspace: workspace) }
            if !item.shots.isEmpty, expanded || !item.open {
                CollaborationShots(shots: item.shots, workspace: workspace).padding(.top, 6)
                if !item.open {
                    CollaborationChoice(title: "再改改") { reply(item) }.padding(.top, 8).padding(.bottom, 5)
                }
            }
        }
        .padding(.horizontal, AgentSessionLayout.isPhone ? 13 : 16)
        .padding(.top, 3).padding(.bottom, expanded ? (item.open ? 3 : 13) : 8)
        .frame(maxWidth: 600, alignment: .leading)
        .background(Theme.inset, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.vertical, 6)
        .onChange(of: item.open) { toggled = nil; showAll = false }
        .onChange(of: workspace.collaborations.lastConflict) { _, key in
            if key?.dispatchID == item.id { conflict = key }
        }
        .task(id: conflict) {
            if conflict != nil {
                try? await Task.sleep(for: .seconds(4))
                if !Task.isCancelled { conflict = nil }
            }
        }
    }

    private var title: some View {
        Text(item.title).font(Theme.font(15 * scale, weight: .semibold)).foregroundStyle(Theme.foreground)
            .multilineTextAlignment(.leading).fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var status: some View {
        HStack(spacing: 9) {
            Text(item.state.label).font(Theme.font(13 * scale, weight: .medium)).foregroundStyle(item.state.tone.color)
            Group {
                if let end = item.endedAt {
                    Text(item.elapsed(now: end))
                } else {
                    TimelineView(.periodic(from: .now, by: 30)) { context in
                        Text(item.elapsed(now: context.date.timeIntervalSince1970 * 1000))
                    }
                }
            }.font(Theme.font(13 * scale).monospacedDigit()).foregroundStyle(Theme.muted)
        }
    }

    private var relay: some View {
        let visible = item.relay(showAll: showAll)
        return CollaborationFlow {
            if visible.hidden > 0 {
                Button { showAll = true } label: {
                    Text("前 \(visible.hidden) 步").font(Theme.font(13 * scale, weight: .medium))
                        .foregroundStyle(Theme.muted).padding(.horizontal, 12).frame(minHeight: 34)
                        .background(Theme.muted.opacity(0.09), in: Capsule())
                        .frame(minHeight: AgentSessionLayout.isPhone ? 44 : 34).contentShape(Rectangle())
                }.buttonStyle(.plain).accessibilityHint("展开全部步骤")
            }
            ForEach(visible.steps) { step in
                let member = item.members.first { $0.name == step.member }
                HStack(spacing: 3) {
                    if step.id != item.steps.first?.id && step.parallel != true {
                        Image(systemName: "chevron.right").font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(Theme.muted.opacity(0.6)).frame(width: 13).accessibilityHidden(true)
                    }
                    // Completed steps only carry a short name which may now name another worker.
                    MemberLink(item: item, member: step.state == "active" || step.state == "waiting" ? member : nil,
                               source: step.id, label: step.label) {
                        chip(step, member: member)
                    }
                }
            }
        }.padding(.horizontal, -5)
    }

    private func chip(_ step: BotCollaboration.Step, member: BotCollaboration.Member?) -> some View {
        let active = step.state == "active", waiting = step.state == "waiting"
        let engine = step.engine.flatMap(CliEngine.init(rawValue:)) ?? member?.engine
        return HStack(spacing: 6) {
            CollaborationIcon(engine: engine, size: 21)
            Text(step.label).font(Theme.font(13 * scale, weight: .medium)).multilineTextAlignment(.leading)
                .fixedSize(horizontal: false, vertical: true)
                .foregroundStyle(step.state == "failed" ? Theme.danger : active || waiting ? Theme.foreground : Theme.muted)
        }
        .padding(.leading, 6).padding(.trailing, 11).frame(minHeight: 34)
        .background(waiting ? Theme.approval.opacity(0.12) : active ? Theme.brandSoft : Color.clear, in: Capsule())
        .frame(minHeight: AgentSessionLayout.isPhone ? 44 : 34)
        .contentShape(Rectangle())
    }

    @ViewBuilder private var facts: some View {
        let facts = item.facts
        let changes = item.changes
        let diff = (changes?.additions ?? 0) > 0 || (changes?.deletions ?? 0) > 0
        if diff || !facts.isEmpty {
            let prefix = facts + (diff && !facts.isEmpty ? " · " : "")
            let added = diff ? "+\(changes?.additions ?? 0) " : ""
            let removed = diff ? "−\(changes?.deletions ?? 0)" : ""
            (Text(prefix).foregroundColor(Theme.muted) + Text(added).foregroundColor(Theme.success) + Text(removed).foregroundColor(Theme.danger))
                .font(Theme.font(14 * scale)).multilineTextAlignment(.leading)
        } else if let result = item.steps.last?.label ?? item.members.first?.activity, !result.isEmpty {
            Text(result).font(Theme.font(14 * scale)).foregroundStyle(Theme.muted).lineLimit(1)
        }
    }

    private func row(_ member: BotCollaboration.Member) -> some View {
        let state = item.state(of: member)
        return MemberLink(item: item, member: member, source: member.name, label: "\(member.role)，\(member.activity)，\(state.label)") {
            HStack(spacing: 10) {
                CollaborationIcon(engine: member.engine, size: 28)
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 7) {
                        Text(member.label).font(Theme.font(14 * scale, weight: .semibold)).foregroundStyle(Theme.foreground)
                        if !item.alone { Text(member.role).font(Theme.font(13 * scale)).foregroundStyle(Theme.muted) }
                    }
                    Text(member.activity).font(Theme.font(13 * scale)).foregroundStyle(Theme.muted).lineLimit(1)
                }
                Spacer(minLength: 0)
                Text(state.label).font(Theme.font(13 * scale, weight: .medium)).foregroundStyle(state.tone.color)
                if member.sessionKey != nil {
                    Image(systemName: "chevron.right").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.muted)
                }
            }.frame(minHeight: 56).contentShape(Rectangle())
        }
    }
}

private extension BotCollaboration.Tone {
    var color: Color {
        switch self {
        case .running: Theme.brandInk
        case .idle: Theme.muted
        case .waiting: Theme.approval
        case .done: Theme.success
        case .failed: Theme.danger
        }
    }
}

private struct MemberLink<Content: View>: View {
    let item: BotCollaboration
    let member: BotCollaboration.Member?
    let source: String
    let label: String
    @ViewBuilder let content: () -> Content
    @Environment(CollaborationPresentation.self) private var presentation
    @AccessibilityFocusState private var voiceFocus: Bool
    @FocusState private var keyFocus: Bool

    var body: some View {
        if let member, member.sessionKey != nil {
            let button = item.id + ":" + source
            Button { presentation.show(item, member: member, from: button) } label: { content() }
                .buttonStyle(.plain).accessibilityLabel("\(member.label)，\(label)").accessibilityHint("查看成员进展")
                .accessibilityFocused($voiceFocus).focused($keyFocus)
                .onChange(of: presentation.restored) { _, id in
                    if id == button { keyFocus = true; voiceFocus = true }
                }
        } else {
            content().accessibilityElement(children: .combine)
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
    @ScaledMetric private var size: CGFloat = 14
    @State private var asking = false
    @State private var busy = false
    @State private var error = ""

    var body: some View {
        HStack(spacing: 4) {
            if !asking && error.isEmpty, let progress = item.progressLine {
                Text(progress).font(Theme.font(size)).foregroundStyle(Theme.muted).lineLimit(2)
                    .fixedSize(horizontal: false, vertical: true)
            } else {
                Text(asking ? (item.alone ? "停下来？" : "停下所有成员？") : error).font(Theme.font(13))
                    .foregroundStyle(asking ? Theme.muted : Theme.danger)
            }
            Spacer(minLength: 8)
            if asking {
                action("不停", Theme.foreground) { asking = false }
                action(busy ? "正在停止…" : "停止", Theme.danger, run: stop)
            } else {
                action("停止", Theme.muted) { error = ""; asking = true }
            }
        }
        .disabled(busy)
    }

    private func action(_ title: String, _ color: Color, run: @escaping () -> Void) -> some View {
        Button(action: run) {
            Text(title).font(Theme.font(13, weight: .medium)).foregroundStyle(color)
                .frame(minWidth: 44, minHeight: 44).contentShape(Rectangle())
        }.plainActionFeedback()
    }

    private func stop() {
        guard !busy else { return }
        busy = true
        Task {
            defer { busy = false; asking = false }
            do { try await workspace.collaborations.stop(item, client: workspace.client) }
            catch { self.error = CoreError.wrap(error).message }
        }
    }
}

struct BotCollaborationAsk: View {
    #if os(iOS)
    @Environment(Navigation.self) private var nav: Navigation?
    #endif
    let request: CliRequest
    let who: String?
    let workspace: WorkspaceStore
    let answered: () async -> Void
    let open: (String) -> Void
    var panel: CollaborationPresentation? = nil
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
                    if let panel {
                        panel.close {
                            nav.inbox.showPermission(key: request.key, id: request.id, nav: nav) { AgentNotifier.shared.onOpenCliSession?($0) }
                        }
                    } else {
                        nav.inbox.showPermission(key: request.key, id: request.id, nav: nav, fallback: open)
                    }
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
        guard chosen == nil else { return }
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
