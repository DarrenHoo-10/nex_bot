import SwiftUI
import AppKit
import NexClientKit

/// Pending tool approval shown above the composer (`request-cards.css`):
/// paper card with 0.5pt hairline and soft shadow; buttons ordered 拒绝 · 始终允许 · 允许一次 (ink).
/// Responds to Esc (deny) and Return/Enter (allow once) when not actively composing text.
struct ApprovalCard: View {
    let workspace: WorkspaceStore
    let approval: Approval
    var jobTitle: String? = nil
    /// Caller-scoped keyboard ownership within the currently visible approval list (defaults to main-chat first non-plan approval).
    var isKeyboardPrimary: Bool? = nil
    @State private var busyChoice: String? = nil
    @State private var error: String?
    @State private var showArguments = false
    @State private var keyMonitor = ToneRequestKeyMonitor()
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private var busy: Bool { busyChoice != nil }

    /// Pretty arguments; memory.forget also lists the 清理范围 from the authorization snapshot.
    private var argumentsText: String {
        guard approval.toolName == "memory.forget",
              let raw = approval.row.string("authorization_snapshot_json"), let data = raw.data(using: .utf8),
              let snapshot = try? JSONDecoder().decode(JSONValue.self, from: data), let counts = snapshot["forgetCounts"] else { return approval.argumentsText }
        var object: [String: JSONValue] = [:]
        if let args = approval.row.string("arguments_json").flatMap({ $0.data(using: .utf8) }).flatMap({ try? JSONDecoder().decode(JSONValue.self, from: $0) })?.objectValue { object = args }
        object["清理范围"] = counts
        return prettyJSON(.object(object)) ?? approval.argumentsText
    }

    private var botName: String { workspace.bot(approval.botID)?.name ?? "Agent" }

    var body: some View {
        if approval.isPlanProposal, let plan = workspace.state?.plan(for: approval) ?? NexBotPlan.fromApproval(approval) {
            NexBotPlanCard(
                plan: plan,
                onDecide: { allow in
                    try await workspace.decide(approval, allow: allow, remember: false)
                }
            )
            .accessibilityIdentifier("approval-card")
        } else {
            standardCard
        }
    }

    private var standardCard: some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous)
        return VStack(alignment: .leading, spacing: 6) {
            Text("\(botName) 需要你的批准" + (jobTitle.map { " · 后台任务「\($0)」" } ?? ""))
                .font(Theme.font(14, weight: .semibold))
                .foregroundStyle(Theme.foreground)
            Text(approval.rememberLabel ?? approval.title)
                .font(Theme.font(13))
                .foregroundStyle(Theme.muted)
            if let reason = approval.reviewReason {
                Text("转人工：\(reason)").font(Theme.font(13)).foregroundStyle(Theme.muted)
            }
            Button {
                withAnimation(ToneAnimation.standard(reduceMotion: reduceMotion)) {
                    showArguments.toggle()
                }
            } label: {
                HStack(spacing: 4) {
                    Image(systemName: "chevron.right").font(.system(size: 8, weight: .semibold)).rotationEffect(.degrees(showArguments ? 90 : 0))
                    Text("查看具体操作").font(Theme.font(12.5))
                }
                .foregroundStyle(Theme.muted).contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .padding(.top, 2)
            if showArguments {
                ScrollView([.vertical, .horizontal]) {
                    Text(argumentsText.isEmpty ? "无参数" : argumentsText)
                        .font(.system(size: 12, design: .monospaced)).textSelection(.enabled)
                        .foregroundStyle(Theme.foreground)
                        .padding(10).frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(maxHeight: 160)
                .background(Theme.secondary, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
                .padding(.top, 2)
            }
            HStack(spacing: 6) {
                Spacer(minLength: 0)
                Button { decide(false, key: "deny") } label: {
                    actionLabel("拒绝", hint: "Esc", spinning: busyChoice == "deny")
                }
                .buttonStyle(ConversationActionButtonStyle(tone: .dark))
                if approval.canRemember {
                    Button { decide(true, remember: true, key: "always") } label: {
                        actionLabel("始终允许", hint: nil, spinning: busyChoice == "always")
                    }
                    .buttonStyle(ConversationActionButtonStyle(tone: .light))
                }
                Button { decide(true, key: "once") } label: {
                    actionLabel("允许一次", hint: "↩", spinning: busyChoice == "once")
                }
                .buttonStyle(ConversationActionButtonStyle(tone: .ink))
            }
            .disabled(busy)
            .padding(.top, 6)
            if let error { Text(error).font(Theme.font(12)).foregroundStyle(Theme.danger).textSelection(.enabled) }
        }
        .padding(.horizontal, 16).padding(.top, 14).padding(.bottom, 12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .cardSurface(shape, fill: Theme.card)
        .background(ToneRequestKeyWindow(monitor: keyMonitor))
        .onAppear {
            keyMonitor.install { code in handleKey(code) }
        }
        .onChange(of: approval.id) { _, _ in
            keyMonitor.install { code in handleKey(code) }
        }
        .onChange(of: isKeyboardPrimary) { _, _ in
            keyMonitor.install { code in handleKey(code) }
        }
        .onDisappear {
            keyMonitor.remove()
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("approval-card")
    }

    private func actionLabel(_ title: String, hint: String?, spinning: Bool) -> some View {
        HStack(spacing: 5) {
            Text(title)
            if let hint {
                Text(hint)
                    .font(Theme.font(11.5))
                    .opacity(0.55)
            }
        }
        .opacity(spinning ? 0 : 1)
        .overlay {
            if spinning {
                ProgressView().controlSize(.small).scaleEffect(0.72)
            }
        }
    }

    /// The monitor has already checked the window, the focus and that this card is the only one listening there.
    private func handleKey(_ code: UInt16) -> Bool {
        guard !busy else { return false }
        let primary = isKeyboardPrimary
            ?? (workspace.approvals.first(where: { $0.botID == approval.botID && !$0.isPlanProposal && !$0.isExternalGroup })?.id == approval.id)
        guard primary else {
            return false
        }
        if code == 53 {
            decide(false, key: "deny")
            return true
        }
        if code == 36 || code == 76 {
            decide(true, key: "once")
            return true
        }
        return false
    }

    private func decide(_ allow: Bool, remember: Bool = false, key: String) {
        guard !busy else { return }
        busyChoice = key; error = nil
        Task {
            do { try await workspace.decide(approval, allow: allow, remember: remember) }
            catch { self.error = CoreError.wrap(error).message }
            busyChoice = nil
        }
    }
}
