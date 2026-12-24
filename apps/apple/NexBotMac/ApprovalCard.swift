import SwiftUI
import AppKit
import NexClientKit

/// Pending tool approval shown above the composer.
/// Responds to Esc (deny) and Return/Enter (allow once) when not actively composing text.
struct ApprovalCard: View {
    let workspace: WorkspaceStore
    let approval: Approval
    var jobTitle: String? = nil
    let isKeyboardPrimary: Bool
    let onDiscuss: () -> Void
    @State private var busyChoice: ToolApprovalDecision?
    @State private var error: String?
    @State private var showArguments = false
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

    private var botName: String { workspace.bot(approval.botID)?.name ?? "助手" }

    var body: some View {
        if approval.isPlanProposal, let plan = workspace.state?.plan(for: approval) ?? NexBotPlan.fromApproval(approval) {
            NexBotPlanCard(
                plan: plan,
                onDecide: { allow in
                    try await workspace.decide(approval, allow: allow, remember: false)
                },
                isKeyboardPrimary: isKeyboardPrimary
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
                    Image(systemName: "chevron.right").font(.system(size: 12, weight: .semibold)).rotationEffect(.degrees(showArguments ? 90 : 0))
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
            OutlineFlow(spacing: 6, trailing: true) {
                Button { decide(.discuss) } label: {
                    actionLabel("先聊两句", hint: nil, spinning: busyChoice == .discuss)
                }
                .buttonStyle(ConversationActionButtonStyle(tone: .dark))
                Button { decide(.deny) } label: {
                    actionLabel("拒绝", hint: "Esc", spinning: busyChoice == .deny)
                }
                .buttonStyle(ConversationActionButtonStyle(tone: .dark))
                if approval.canRemember {
                    Button { decide(.allowAlways) } label: {
                        actionLabel("始终允许", hint: nil, spinning: busyChoice == .allowAlways)
                    }
                    .buttonStyle(ConversationActionButtonStyle(tone: .light))
                }
                Button { decide(.allowOnce) } label: {
                    actionLabel("允许一次", hint: "↩", spinning: busyChoice == .allowOnce)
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
        .background {
            if isKeyboardPrimary {
                ApprovalKeys { allow in
                    guard !busy else { return false }
                    decide(allow ? .allowOnce : .deny)
                    return true
                }
                .id(approval.argumentHash)
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("approval-card")
    }

    private func actionLabel(_ title: String, hint: String?, spinning: Bool) -> some View {
        HStack(spacing: 5) {
            Text(title)
            if isKeyboardPrimary, let hint {
                Text(hint)
                    .font(Theme.font(12))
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

    private func decide(_ decision: ToolApprovalDecision) {
        guard !busy else { return }
        busyChoice = decision
        error = nil
        Task {
            do {
                try await workspace.decide(approval, decision: decision)
                if decision == .discuss { onDiscuss() }
            } catch {
                self.error = CoreError.wrap(error).message
            }
            busyChoice = nil
        }
    }
}

/// Only mount this on the primary card. The monitor ignores windows with multiple listeners.
struct ApprovalKeys: View {
    let decide: (Bool) -> Bool
    @State private var monitor = ToneRequestKeyMonitor()

    var body: some View {
        ToneRequestKeyWindow(monitor: monitor)
            .onAppear {
                monitor.install { code in
                    switch code {
                    case 53: decide(false)
                    case 36, 76: decide(true)
                    default: false
                    }
                }
            }
            .onDisappear { monitor.remove() }
    }
}
