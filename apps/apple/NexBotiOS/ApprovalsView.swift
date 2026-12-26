import SwiftUI
import NexClientKit

/// Pending approvals, reached from the banner on the contacts list.
struct ApprovalsView: View {
    let workspace: WorkspaceStore
    @Environment(Navigation.self) private var nav
    @Environment(\.horizontalSizeClass) private var sizeClass
    @State private var selectedApproval: Approval?
    @State private var sheetError: String?
    @State private var errorText: String?

    private var isPhone: Bool { sizeClass != .regular }

    var body: some View {
        List(workspace.approvals) { approval in
            let botName = workspace.bot(approval.botID)?.name ?? ""
            let jobTitle = workspace.state?.jobs.first(where: { $0.taskID == approval.taskID })?.title
            Group {
                if isPhone {
                    Button {
                        if AgentSessionLayout.isPhone {
                            let item = WaitingItem(approval)
                            if nav.inbox.later.contains(item) { nav.inbox.restore(item.id) }
                            nav.inbox.current = item
                        } else {
                            sheetError = nil
                            selectedApproval = approval
                        }
                    } label: {
                        summaryRow(approval, botName: botName, jobTitle: jobTitle)
                    }
                    .iosTonePress(.row)
                } else {
                    ApprovalCard(approval: approval, botName: botName, jobTitle: jobTitle) { decision in
                        await decide(approval, decision, inSheet: false)
                    }
                }
            }
            .listRowBackground(Color.clear).listRowSeparator(.hidden)
            .listRowInsets(EdgeInsets(top: 6, leading: 16, bottom: 6, trailing: 16))
            .swipeActions(edge: .trailing) {
                if !AgentSessionLayout.isPhone {
                    Button("拒绝", role: .destructive) { Task { await decide(approval, .deny, inSheet: false) } }
                }
            }
            .swipeActions(edge: .leading) {
                if !AgentSessionLayout.isPhone {
                    Button(approval.isPlanProposal ? "批准" : "允许一次") { Task { await decide(approval, .allowOnce, inSheet: false) } }.tint(Theme.primary).foregroundStyle(Theme.primaryForeground)
                    if approval.canRemember && !approval.isPlanProposal {
                        Button("始终允许") { Task { await decide(approval, .allowAlways, inSheet: false) } }.tint(Theme.primary).foregroundStyle(Theme.primaryForeground)
                    }
                }
            }
        }
        .listStyle(.plain)
        .scrollContentBackground(.hidden)
        .background(Theme.canvas)
        .overlay {
            if workspace.state != nil && workspace.approvals.isEmpty {
                ContentUnavailableView("没有待审批事项", systemImage: "checkmark.shield")
            }
        }
        .refreshable { await workspace.refresh() }
        .navigationTitle("待你批准")
        .navigationBarTitleDisplayMode(.inline)
        .toolbarRole(.editor)
        .toolbarBackground(Theme.canvas, for: .navigationBar)
        .sheet(item: $selectedApproval) { item in
            let current = workspace.approvals.first(where: { $0.id == item.id }) ?? item
            let botName = workspace.bot(current.botID)?.name ?? ""
            let jobTitle = workspace.state?.jobs.first(where: { $0.taskID == current.taskID })?.title
            IOSTonePromptSheet(
                title: current.isPlanProposal ? "计划审批" : "待你批准",
                subtitle: botName.isEmpty ? nil : botName,
                errorText: sheetError
            ) {
                ApprovalCard(approval: current, botName: botName, jobTitle: jobTitle, embeddedInSheet: true) { decision in
                    await decide(current, decision, inSheet: true)
                }
            }
        }
        .onChange(of: workspace.approvals.map(\.id)) { _, ids in
            if let current = selectedApproval, !ids.contains(current.id) {
                selectedApproval = nil
                sheetError = nil
            }
        }
        .errorAlert($errorText)
    }

    private func summaryRow(_ approval: Approval, botName: String, jobTitle: String?) -> some View {
        let title = approval.isPlanProposal
            ? (NexBotPlan.fromApproval(approval)?.title ?? approval.title)
            : (approval.rememberLabel ?? approval.title)
        let meta = [botName.isEmpty ? nil : botName, jobTitle.map { "后台任务「\($0)」" }].compactMap { $0 }.joined(separator: " · ")
        return HStack(spacing: 12) {
            Image(systemName: approval.isPlanProposal ? "checklist" : "checkmark.shield")
                .font(.system(size: 16, weight: .medium))
                .foregroundStyle(Theme.brand)
                .frame(width: 34, height: 34)
                .background(Theme.brandSoft, in: RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous))
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 3) {
                Text(title)
                    .font(Theme.font(14.5, weight: .semibold))
                    .foregroundStyle(Theme.foreground)
                    .lineLimit(2)
                    .multilineTextAlignment(.leading)
                if !meta.isEmpty {
                    Text(meta)
                        .font(Theme.font(12.5))
                        .foregroundStyle(Theme.muted)
                        .lineLimit(1)
                }
            }
            Spacer(minLength: 8)
            Text("等你批准")
                .font(Theme.font(12, weight: .medium))
                .foregroundStyle(Theme.brandInk)
            Image(systemName: "chevron.right")
                .font(.caption.weight(.semibold))
                .foregroundStyle(Theme.muted)
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .cardStyle(radius: IOSToneRadius.lg)
        .contentShape(RoundedRectangle(cornerRadius: IOSToneRadius.lg, style: .continuous))
    }

    private func decide(_ approval: Approval, _ decision: ToolApprovalDecision, inSheet: Bool) async {
        do {
            try await workspace.decide(approval, decision: decision)
            if inSheet {
                sheetError = nil
                selectedApproval = nil
            }
            if decision == .discuss {
                if approval.isExternalGroup, let rootID = approval.rootConversationID {
                    let targetBotID = approval.rootBotID
                    workspace.select(targetBotID)
                    nav.openTopic(botID: targetBotID, topicID: rootID)
                } else {
                    workspace.select(approval.botID)
                    nav.composerFocusBotID = approval.botID
                    nav.openChat(approval.botID)
                }
            }
        } catch {
            let text = (error as? CoreError)?.message ?? error.localizedDescription
            if inSheet { sheetError = text } else { errorText = text }
        }
    }
}
