import SwiftUI
import NexClientKit

/// Shared look of the iOS screens, following the narrow layout of the web UI.
extension WorkspaceStore {
    func appearance(of bot: Bot) -> AgentAppearance { AgentAppearance.of(bot, in: bots) }

    func companionState(of botID: String) -> CompanionState {
        CompanionState(task: state?.avatarTask(botID: botID), approval: approvals.contains { $0.botID == botID }, connected: connection != .resyncing)
    }

    /// `animated: nil` follows the web sidebar: move only while thinking or working. Detail passes `true`.
    func avatar(of bot: Bot, size: CGFloat, animated: Bool? = nil) -> some View {
        WorkspaceAgentAvatar(workspace: self, bot: bot, size: size, animated: animated)
    }
}

private struct WorkspaceAgentAvatar: View {
    let workspace: WorkspaceStore, bot: Bot, size: CGFloat, animated: Bool?
    @Environment(ContactPreferences.self) private var preferences
    var body: some View {
        let state = workspace.companionState(of: bot.id)
        AgentAvatar(appearance: workspace.appearance(of: bot), state: state, size: size,
                    animated: preferences.motionEnabled && (animated ?? [.thinking, .working].contains(state)))
    }
}

/// The account initial and connection indicator in the current mode's colors.
struct AccountAvatar: View {
    var size: CGFloat = 32
    var initial = "N"
    var agentMode = false
    var connected = true
    var body: some View {
        ZStack(alignment: .bottomTrailing) {
            Circle()
                .fill(agentMode ? Theme.nexAgentSolid : Theme.ink)
                .overlay(
                    Text(initial)
                        .font(Theme.font(size * 0.45, weight: .semibold))
                        .foregroundStyle(Theme.onInk)
                )
            Circle()
                .fill(connected ? Theme.success : Theme.approval)
                .frame(width: max(8, size * 0.28), height: max(8, size * 0.28))
                .overlay(Circle().stroke(agentMode ? Theme.nexAgentCanvas : Theme.canvas, lineWidth: 2))
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
    }
}

/// The avatar letter of the signed-in account (`AccountStatus.initial`).
@MainActor func accountInitial(_ workspace: WorkspaceStore?) -> String {
    (workspace?.account ?? AccountStatus(authenticated: false)).initial
}

/// The signed-in account's display name from Core (`/api/auth/status`).
@MainActor func accountName(_ workspace: WorkspaceStore) -> String {
    workspace.account?.displayName ?? "NexorAI 账号"
}

extension View {
    func cardStyle(radius: CGFloat = IOSToneRadius.lg, stroke: Color = Theme.hairline) -> some View {
        modifier(IOSToneCardSurface(shape: RoundedRectangle(cornerRadius: radius, style: .continuous), stroke: stroke))
    }
}

/// Pill button of the web UI: ink primary, quiet secondary, or danger.
struct PillButtonStyle: ButtonStyle {
    var primary = false
    var danger = false
    /// Kept for call-site compatibility; primary actions use ink per Tone UI.
    var brand = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.isEnabled) private var isEnabled

    func makeBody(configuration: Configuration) -> some View {
        let shape = RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous)
        let pressed = configuration.isPressed && isEnabled
        configuration.label
            .font(.footnote.weight(.semibold))
            .foregroundStyle(primary ? Theme.onInk : danger ? Theme.danger : Theme.foreground)
            .padding(.horizontal, 16).padding(.vertical, 8)
            .background(
                primary ? Theme.ink : danger ? Theme.danger.opacity(0.10) : Theme.secondary,
                in: shape
            )
            .overlay {
                if !primary {
                    shape
                        .strokeBorder(danger ? Theme.danger.opacity(0.28) : Theme.hairline, lineWidth: 0.5)
                        .allowsHitTesting(false)
                }
            }
            .scaleEffect(reduceMotion || !pressed ? 1 : 0.96)
            .opacity(isEnabled ? (reduceMotion && pressed ? 0.72 : 1) : 0.45)
            .animation(
                reduceMotion ? IOSToneMotion.fade : (pressed ? IOSToneMotion.pressIn : IOSToneMotion.pressOut),
                value: pressed
            )
    }
}
