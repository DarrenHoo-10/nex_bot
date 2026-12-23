import SwiftUI
import NexClientKit

/// A dispatch in a Bot chat: one card per collaboration, updated in place. Without data (an older Core) it is the plain marker.
struct BotDispatchRow: View {
    let message: AgentMessage
    let workspace: WorkspaceStore
    let open: (String) -> Void
    @Environment(\.scenePhase) private var phase

    var body: some View {
        let feed = workspace.collaborations
        let item = message.cliDispatchID.flatMap { feed.byID[$0] }
        Group {
            if let item, message.cliDispatchEvent == "start" {
                BotCollaborationCard(item: item, workspace: workspace, open: open)
            } else if let item, feed.placed.contains(item.id) {
                EmptyView()
            } else if let key = message.cliSessionKey {
                CliDispatchMarkerView(message: message) { open(key) }
            }
        }
        .task(id: "\(message.id)|\(message.cliDispatchStatus ?? "")|\(phase == .active)") {
            guard message.cliDispatchEvent == "start", phase == .active else { return }
            repeat {
                await feed.load(message.botID, client: workspace.client)
                if let id = message.cliDispatchID, feed.byID[id] != nil { feed.place(id) }
                guard let id = message.cliDispatchID, feed.byID[id]?.open == true else { return }
                try? await Task.sleep(for: .seconds(3))
            } while !Task.isCancelled
        }
    }
}

struct BotCollaborationCard: View {
    let item: BotCollaboration
    let workspace: WorkspaceStore
    let open: (String) -> Void
    @State private var toggled: Bool?

    private var expanded: Bool { toggled ?? item.open }

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Button { toggled = !expanded } label: {
                HStack(spacing: 10) {
                    VStack(alignment: .leading, spacing: 1) {
                        Text(item.title).font(Theme.font(15, weight: .semibold)).foregroundStyle(Theme.foreground).lineLimit(1)
                        if !expanded { facts }
                    }
                    Spacer(minLength: 4)
                    Text(item.state.label).font(Theme.font(13, weight: .medium)).foregroundStyle(color(item.state.tone)).fixedSize()
                    clock
                    Image(systemName: "chevron.down").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.muted)
                        .rotationEffect(.degrees(expanded ? 180 : 0))
                }
                .padding(.horizontal, 10).frame(minHeight: 46).contentShape(Rectangle())
            }
            .buttonStyle(.plain).accessibilityLabel("\(item.title)，\(item.state.label)").accessibilityHint(expanded ? "收起" : "展开")
            if expanded { ForEach(item.members) { row($0) } }
            ForEach(item.requests) { request in
                BotCollaborationAsk(request: request, who: item.members.first { $0.sessionKey == request.key }?.label, workspace: workspace,
                                    answered: { await workspace.collaborations.load(item.botId, client: workspace.client) }, open: open)
            }
            if item.status == "needs_user", let question = item.question {
                Text(question).font(Theme.font(14, weight: .semibold)).padding(12).frame(maxWidth: .infinity, alignment: .leading)
                    .background(Theme.approval.opacity(0.12), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            }
            if expanded && !item.open { facts.padding(.horizontal, 10).padding(.bottom, 8) }
        }
        .padding(6)
        .frame(maxWidth: 600, alignment: .leading)
        .background(Theme.inset, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.vertical, 6)
    }

    @ViewBuilder private var facts: some View {
        if !item.facts.isEmpty {
            HStack(spacing: 5) {
                Text(item.facts).foregroundStyle(Theme.muted)
                if let changes = item.changes {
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
                        Text(member.role).font(Theme.font(13)).foregroundStyle(Theme.muted)
                    }
                    Text(member.activity).font(Theme.font(13)).foregroundStyle(Theme.muted).lineLimit(1)
                }
                Spacer(minLength: 4)
                Text(state.label).font(Theme.font(13, weight: .medium)).foregroundStyle(color(state.tone)).fixedSize()
                Image(systemName: "chevron.right").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.muted)
            }
            .padding(.horizontal, 10).frame(minHeight: 56)
            .background(state.tone == .waiting ? Theme.approval.opacity(0.12) : .clear, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain).disabled(member.sessionKey == nil)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(member.label)，\(member.role)，\(member.activity)，\(state.label)")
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

private struct BotCollaborationAsk: View {
    let request: CliRequest
    let who: String?
    let workspace: WorkspaceStore
    let answered: () async -> Void
    let open: (String) -> Void
    @State private var busy = false
    @State private var error = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            (Text(who.map { $0 + " " } ?? "").foregroundColor(Theme.approval) + Text(request.inlineTitle))
                .font(Theme.font(14, weight: .semibold))
            if request.kind == .permission, let detail = request.detail, !detail.isEmpty {
                Text(detail.prefix(600)).font(.system(size: 12, design: .monospaced)).foregroundStyle(Theme.muted).lineLimit(6)
            }
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 8) { buttons }
                VStack(alignment: .leading, spacing: 8) { buttons }
            }
            if !error.isEmpty { Text(error).font(Theme.font(13)).foregroundStyle(Theme.danger) }
        }
        .padding(12).frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.approval.opacity(0.12), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .disabled(busy)
    }

    @ViewBuilder private var buttons: some View {
        if let choices = request.inlineChoices {
            ForEach(Array(choices.enumerated()), id: \.offset) { index, choice in
                button(choice.label, primary: index == 0) { answer(choice) }
            }
        } else {
            button("去处理", primary: true) { open(request.key) }
        }
    }

    private func button(_ title: String, primary: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title).font(Theme.font(14, weight: .medium)).foregroundStyle(primary ? Theme.primaryForeground : Theme.foreground)
                .padding(.horizontal, 14).frame(minHeight: 44)
                .background(primary ? Theme.primary : Theme.card, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        }.buttonStyle(.plain)
    }

    private func answer(_ choice: CliRequest.Choice) {
        busy = true
        error = ""
        Task {
            defer { busy = false }
            do {
                try await workspace.client.cliAnswer(id: request.id, decision: choice.decision, answers: choice.answers)
                await answered()
            } catch { self.error = CoreError.wrap(error).message }
        }
    }
}
