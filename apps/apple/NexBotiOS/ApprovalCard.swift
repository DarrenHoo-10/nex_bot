import SwiftUI
import NexClientKit

/// Tone-styled approval request card (used inline on iPad and inside a bottom sheet on phone).
/// Action order matches `request-cards.css`: 先聊两句 · 拒绝 · 始终允许 · 允许一次 (ink). No keyboard shortcut hints on iOS.
struct ApprovalCard: View {
    let approval: Approval
    var botName = ""
    var jobTitle: String? = nil
    var embeddedInSheet = false
    let decide: (ToolApprovalDecision) async -> Void
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var pendingAction: Action?
    @State private var showArguments = false

    private typealias Action = ToolApprovalDecision
    private var busy: Bool { pendingAction != nil }

    private var heading: String {
        let base = botName.isEmpty ? "需要你的批准" : "\(botName) 需要你的批准"
        return jobTitle.map { "\(base) · 后台任务「\($0)」" } ?? base
    }

    var body: some View {
        if approval.isPlanProposal, let plan = NexBotPlan.fromApproval(approval) {
            NexBotPlanCard(
                plan: plan,
                onDecide: { allow in
                    await decide(allow ? .allowOnce : .deny)
                }
            )
        } else {
            standardCard
        }
    }

    private var standardCard: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 8) {
                Image(systemName: "checkmark.shield")
                    .font(.system(size: 14, weight: .medium))
                    .foregroundStyle(Theme.muted)
                    .accessibilityHidden(true)
                Text(heading)
                    .font(Theme.font(14.5, weight: .semibold))
                    .foregroundStyle(Theme.foreground)
            }
            Text(approval.rememberLabel ?? approval.title)
                .font(Theme.font(13))
                .foregroundStyle(Theme.muted)
                .fixedSize(horizontal: false, vertical: true)
            if let reason = approval.reviewReason {
                Text("转人工：\(reason)").font(Theme.font(13)).foregroundStyle(Theme.muted)
            }
            if !details.isEmpty {
                Button {
                    withAnimation(IOSToneMotion.animation(.easeOut(duration: 0.15), reduceMotion: reduceMotion)) {
                        showArguments.toggle()
                    }
                } label: {
                    HStack(spacing: 4) {
                        Image(systemName: reduceMotion ? (showArguments ? "chevron.down" : "chevron.right") : "chevron.right")
                            .font(.system(size: 10, weight: .semibold))
                            .rotationEffect(reduceMotion ? .zero : .degrees(showArguments ? 90 : 0))
                        Text("查看具体操作")
                            .font(Theme.font(12.5))
                    }
                    .foregroundStyle(Theme.muted)
                    .padding(.vertical, 2)
                }
                .chatPress()
                if showArguments {
                    ScrollView([.vertical, .horizontal]) {
                        Text(details)
                            .font(.system(.caption2, design: .monospaced))
                            .textSelection(.enabled)
                            .padding(10)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .frame(maxHeight: embeddedInSheet ? 220 : 160)
                    .iosToneInset(radius: IOSToneRadius.md)
                    .transition(.opacity)
                }
            }
            OutlineFlow(spacing: 6, trailing: true) {
                actionButton("先聊两句", action: .discuss, style: .quiet)
                actionButton("拒绝", action: .deny, style: .quiet)
                if approval.canRemember {
                    actionButton("始终允许", action: .allowAlways, style: .secondary)
                }
                actionButton("允许一次", action: .allowOnce, style: .primary)
            }
            .disabled(busy)
            .chatFeedback(.confirmation, trigger: busy) { _, started in started }
            .padding(.top, 4)
        }
        .padding(embeddedInSheet ? 16 : 14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .cardStyle(radius: IOSToneRadius.lg)
    }

    private enum ButtonKind { case quiet, secondary, primary }

    private func actionButton(_ title: String, action: Action, style: ButtonKind) -> some View {
        let isThisBusy = pendingAction == action
        let shape = RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous)
        let fg: Color = switch style {
        case .quiet: Theme.muted
        case .secondary: Theme.foreground
        case .primary: Theme.primaryForeground
        }
        let bg: Color = switch style {
        case .quiet: Color.clear
        case .secondary: Theme.secondary
        case .primary: Theme.primary
        }
        return Button { run(action) } label: {
            ZStack {
                Text(title)
                    .font(Theme.font(13, weight: style == .primary ? .semibold : .medium))
                    .lineLimit(1)
                    .opacity(isThisBusy ? 0 : 1)
                if isThisBusy {
                    ProgressView().controlSize(.small).tint(fg)
                }
            }
            .foregroundStyle(fg)
            .padding(.horizontal, style == .primary ? 12 : 8)
            .frame(height: 36)
            .background(bg, in: shape)
            .overlay {
                if style == .secondary {
                    shape.strokeBorder(Theme.hairline, lineWidth: 0.5).allowsHitTesting(false)
                }
            }
            .contentShape(shape)
        }
        .chatPress()
        .opacity(busy && !isThisBusy ? 0.55 : 1)
    }

    /// Pretty arguments; `memory.forget` adds 清理范围 from the authorization snapshot.
    private var details: String {
        guard approval.toolName == "memory.forget" else { return approval.argumentsText }
        func parse(_ key: String) -> JSONValue? {
            approval.row.string(key).flatMap { $0.data(using: .utf8) }.flatMap { try? JSONDecoder().decode(JSONValue.self, from: $0) }
        }
        var object = parse("arguments_json")?.objectValue ?? [:]
        if let counts = parse("authorization_snapshot_json")?["forgetCounts"] { object["清理范围"] = counts }
        return prettyJSON(.object(object)) ?? approval.argumentsText
    }

    private func run(_ action: Action) {
        pendingAction = action
        Task {
            await decide(action)
            pendingAction = nil
        }
    }
}
